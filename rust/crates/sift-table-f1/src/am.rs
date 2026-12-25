#![forbid(unsafe_code)]

//! Format 1 `sift_table` Table Access Method state (`F1TableRel`) and DML
//! (`insert`, `speculative_insert`, `multi_insert`, `delete`, `update`, `lock_tuple`).
//!
//! Mirrors `src/table/f1/{am.c, ops.c, store.c, store_int.h, rel.c}`.

use sift_abi::pg::FROZEN_XID;
use sift_col_api::{ColSchema, ColValue};
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::enc::{
    SIFT_COL_FORMAT_WIDE_ROWS, SIFT_TBL_REC_DEAD, SIFT_TBL_REC_SPEC, SIFT_TBL_ROW_MAX_INLINE,
};
use sift_f1_store::store::{
    DirSnapshot, init_store, publish_dir, read_block1_dir, read_dir, read_meta, reserve_gen,
};
use sift_f1_store::tomb::{SIFT_TOMB_CURRENT, SiftTomb, SiftTombChan, SiftTombKeys, TombLog};
use sift_f1_store::wire::{
    SIFT_FORMAT_MINOR_BASE, SIFT_SB_PAGES, SIFT_TBL_META_FLAG, SIFT_TBL_SEG_TOMB,
    SIFT_TBL_SEG_WBUF, SiftKey, SiftMetaPage, SiftSegEntry, SiftSegKind, corrupt_index,
    sift_key_block, sift_key_offset,
};
use sift_host::{BlockNo, Host, RelHandle, SIFT_PAGE_PAYLOAD, SiftError};

use crate::gscan::F1GroupFetchCache;
use crate::mvcc::HotHopsCache;
use crate::options::{F1OptId, F1TableOptions};
use crate::wbuf::{
    TBL_PAGE_INIT, WbufSeg, create_wbuf_segment, encode_row_values, extend_wbuf_page,
    flag_wbuf_sealed_pages, make_dlta_rec, read_wbuf_header, rec_aligned_size, set_wbuf_rec_flags,
    try_append_rec_to_page, write_overflow_chain,
};

/// Result of a tuple DML or lock operation (`TM_Result`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TmResult {
    Ok,
    SelfModified,
    Deleted,
    Updated,
    BeingModified,
    WouldBlock,
}

/// Failure metadata populated when `TmResult != TmResult::Ok` (`TM_FailureData`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct TmFailureData {
    pub ctid: SiftKey,
    pub xmax: u32,
    pub cmax: u32,
    pub traversed: bool,
}

/// Lock wait policy (`LockWaitPolicy`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum LockWaitPolicy {
    Block,
    Skip,
    Error,
}

/// Index update directive returned by `update` (`TU_UpdateIndexes`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum TuUpdateIndexes {
    All,
    None,
}

/// Special moved-partitions sentinel TID (`ItemPointerSetMovedPartitions`).
pub const MOVED_PARTITIONS_TID: SiftKey = ((u32::MAX as u64) << 16) | 0xFFFF;

/// Auto-defrag per-relation tracking state (`defrag_*` fields of `SiftTblRel`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AutoDefragState {
    pub defrag_tombs: u64,
    pub defrag_scans: u64,
    pub defrag_free: u64,
    pub defrag_vblock: u64,
    pub settle_horizon: u32,
}

/// Per-relation Format 1 `sift_table` state (`SiftTblRel` in `src/table/f1/table.h`).
#[derive(Clone, Debug)]
pub struct F1TableRel {
    pub rel: RelHandle,
    pub schema: ColSchema,
    pub options: F1TableOptions,
    pub initialized: bool,
    pub dir: Option<DirSnapshot>,
    pub wbufs: Vec<WbufSeg>,
    pub wbuf_version: u32,
    pub tomb: Option<TombLog>,
    pub hops: HotHopsCache,
    pub tgt_gen: u64,
    pub tgt_blk: Option<BlockNo>,
    pub tgt_room: usize,
    pub fresh: bool,
    pub defrag: AutoDefragState,
    pub fetch_cache: F1GroupFetchCache,
}

impl F1TableRel {
    /// Creates an uninitialized per-relation handle (`sift_tbl_rel`).
    pub fn new(rel: RelHandle, schema: ColSchema, options: F1TableOptions) -> Self {
        Self {
            rel,
            schema,
            options,
            initialized: false,
            dir: None,
            wbufs: Vec::new(),
            wbuf_version: 0,
            tomb: None,
            hops: HotHopsCache::default(),
            tgt_gen: 0,
            tgt_blk: None,
            tgt_room: 0,
            fresh: false,
            defrag: AutoDefragState::default(),
            fetch_cache: F1GroupFetchCache::default(),
        }
    }

    /// Idempotently lays out Block 0 (metapage with `SIFT_TBL_META_FLAG`), Block 1
    /// (directory), and the initial `TombLog` segment (`sift_tbl_ensure_init`).
    pub fn ensure_init<H: Host, A>(&mut self, host: &H, mut alloc_block: A) -> Result<(), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        if self.initialized && self.tomb.is_some() {
            return Ok(());
        }
        // Check if Block 0/1 already exist on disk.
        let need_meta = read_meta(host, self.rel).is_err();
        if need_meta {
            let meta = SiftMetaPage {
                format_minor: SIFT_FORMAT_MINOR_BASE,
                analyzer_hash: self.schema.hash,
                flags: SIFT_TBL_META_FLAG,
                sum_dl: 0,
                ..SiftMetaPage::default()
            };
            let _proof = init_store(host, self.rel, &meta)?;
        }
        self.refresh_full(host)?;

        if self.tomb.is_none() {
            let tomb_gen = reserve_gen(host, self.rel)?;
            let hdr_blk = alloc_block()?;
            let data_blk = alloc_block()?;
            let tlog = TombLog::create(
                host,
                self.rel,
                tomb_gen,
                hdr_blk,
                data_blk,
                SiftTombChan {
                    flags: SIFT_TOMB_CURRENT,
                    ..SiftTombChan::default()
                },
                SiftTombKeys::default(),
            )?;
            let tomb_entry = SiftSegEntry {
                generation: tomb_gen,
                kind: SiftSegKind::Tomb as u8,
                format: 0,
                flags: SIFT_TBL_SEG_TOMB,
                header_blk: hdr_blk.as_u32(),
                sb_lo: 0,
                sb_hi: 0,
                reserved: 0,
                pad: 0,
                ndocs: 0,
                sum_dl: 0,
                bytes: 0,
            };
            let cur = read_dir(host, self.rel, None)?;
            let mut segs = cur.segs;
            segs.push(tomb_entry);
            let mut meta = read_meta(host, self.rel)?;
            meta.flags |= SIFT_TBL_META_FLAG;
            bump_hwm(&mut meta, hdr_blk, data_blk);
            let _ = publish_dir(
                host,
                self.rel,
                &mut meta,
                &segs,
                &[],
                ChainCaps::default(),
                0,
                ChainBelowMode::Defer,
                |_| Ok(Some(alloc_block()?)),
            )?;
            self.tomb = Some(tlog);
            self.refresh_full(host)?;
        }
        Ok(())
    }

    /// Re-reads the directory only when Block 1's version changed (`sift_tbl_refresh`).
    pub fn refresh<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        if self.initialized
            && let Ok(b1) = read_block1_dir(host, self.rel)
        {
            let ver = match b1 {
                sift_f1_store::dirchain::Block1Directory::Flat { version, .. }
                | sift_f1_store::dirchain::Block1Directory::Chained { version, .. } => version,
            };
            if ver == self.wbuf_version {
                return Ok(());
            }
        }
        self.refresh_full(host)
    }

    /// Unconditionally reloads metapage, directory, write buffer metadata, and tombstone log.
    pub fn refresh_full<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let Ok(dir) = read_dir(host, self.rel, None) else {
            self.initialized = false;
            self.dir = None;
            self.wbufs.clear();
            self.tomb = None;
            return Ok(());
        };
        if !dir.segs.is_empty() && (dir.meta.flags & SIFT_TBL_META_FLAG) == 0 {
            return Err(corrupt_index(format!(
                "metapage does not carry SIFT_TBL_META_FLAG (flags=0x{:x})",
                dir.meta.flags
            )));
        }
        let mut wbufs = Vec::new();
        let mut tomb = None;
        for e in &dir.segs {
            match e.seg_kind() {
                Some(SiftSegKind::Tomb) => {
                    tomb = Some(TombLog::load(
                        host,
                        self.rel,
                        e.generation,
                        BlockNo::new(e.header_blk),
                    )?);
                }
                Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed)
                    if (e.flags & SIFT_TBL_SEG_WBUF) != 0 =>
                {
                    let (_, dlta) = read_wbuf_header(host, self.rel, e.generation, e.header_blk)?;
                    wbufs.push(WbufSeg {
                        generation: e.generation,
                        hdr_blk: BlockNo::new(e.header_blk),
                        vbase: dlta.vbase,
                        vcap: dlta.vcap,
                        sealed: e.seg_kind() == Some(SiftSegKind::WbufSealed),
                        format_minor: e.format,
                        pages: dlta.pages,
                    });
                }
                _ => {}
            }
        }
        if let Some(t) = &tomb {
            self.hops.sync_gen(t.generation);
        }
        self.wbuf_version = dir.version;
        self.wbufs = wbufs;
        self.tomb = tomb;
        self.dir = Some(dir);
        self.initialized = true;
        self.fetch_cache.clear();
        Ok(())
    }

    /// Reloads the tombstone log from disk (`sift_tomb_sync`).
    pub fn sync_tomb<H: Host>(&mut self, host: &H) -> Result<(), SiftError> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        for e in &dir.segs {
            if e.seg_kind() == Some(SiftSegKind::Tomb) {
                let t = TombLog::load(host, self.rel, e.generation, BlockNo::new(e.header_blk))?;
                self.hops.sync_gen(t.generation);
                self.tomb = Some(t);
                break;
            }
        }
        Ok(())
    }

    /// Number of virtual blocks allocated so far (`sift_tbl_nvblocks`).
    pub fn nvblocks<H: Host>(&mut self, host: &H) -> Result<u64, SiftError> {
        self.refresh(host)?;
        Ok(self.dir.as_ref().map_or(0, |d| d.meta.sum_dl))
    }

    /// Closes the open write buffer if it has at least `min_pages` pages (`sift_tbl_close_wbuf`).
    pub fn close_wbuf<H: Host, A>(
        &mut self,
        host: &H,
        min_pages: usize,
        mut alloc_block: A,
    ) -> Result<bool, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.refresh(host)?;
        let Some(open) = self.wbufs.iter().find(|w| !w.sealed).cloned() else {
            return Ok(false);
        };
        if open.pages.len() < min_pages {
            return Ok(false);
        }
        // Seal current open write buffer in directory and flag its pages SEALED.
        let mut dir = read_dir(host, self.rel, None)?;
        for s in &mut dir.segs {
            if s.generation == open.generation {
                s.kind = SiftSegKind::WbufSealed as u8;
            }
        }
        let mut meta = dir.meta;
        crate::maint_verify::publish_dir_default(
            host,
            self.rel,
            &mut meta,
            &dir.segs,
            &mut alloc_block,
        )?;
        flag_wbuf_sealed_pages(host, self.rel, open.generation, open.hdr_blk)?;
        if self.tgt_gen == open.generation {
            self.tgt_blk = None;
            self.tgt_room = 0;
        }
        self.refresh_full(host)?;
        Ok(true)
    }

    /// Replaces any open write buffer with a fresh one and returns `(first_blk, vblock, new_gen)`.
    fn rotate_wbuf<H: Host, A>(
        &mut self,
        host: &H,
        first_flags: u16,
        mut alloc_block: A,
    ) -> Result<(BlockNo, u32, u64), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let mut dir = read_dir(host, self.rel, None)?;
        if dir.segs.len() >= self.options.max_segments.saturating_sub(2) {
            return Err(SiftError::limit(
                format!(
                    "sift_table reached {} segments (max {})",
                    dir.segs.len(),
                    self.options.max_segments
                ),
                "Run VACUUM or promote sealed write buffers before inserting more rows.",
            ));
        }

        let old_open = dir
            .segs
            .iter()
            .find(|s| {
                s.seg_kind() == Some(SiftSegKind::WbufOpen) && (s.flags & SIFT_TBL_SEG_WBUF) != 0
            })
            .copied();

        let vcap = self.options.wbuf_vcap();
        let raw_next = dir.meta.sum_dl.max(self.options.vblock_floor);
        let sb = SIFT_SB_PAGES as u64;
        let vbase = raw_next.div_ceil(sb) * sb;
        if vbase + u64::from(vcap) > u64::from(u32::MAX - 1) {
            return Err(SiftError::limit(
                "sift_table exhausted its virtual block TID space",
                "Run VACUUM FULL on the table.",
            ));
        }

        let new_gen = reserve_gen(host, self.rel)?;
        let (fresh_entry, fresh_seg, first_blk) = create_wbuf_segment(
            host,
            self.rel,
            new_gen,
            vbase,
            vcap,
            first_flags,
            &mut alloc_block,
        )?;

        if let Some(old) = old_open {
            for s in &mut dir.segs {
                if s.generation == old.generation {
                    s.kind = SiftSegKind::WbufSealed as u8;
                }
            }
        }
        dir.segs.push(fresh_entry);

        let mut meta = read_meta(host, self.rel)?;
        meta.flags |= SIFT_TBL_META_FLAG;
        meta.sum_dl = vbase + u64::from(vcap);
        bump_hwm(&mut meta, fresh_seg.hdr_blk, first_blk);
        let _ = publish_dir(
            host,
            self.rel,
            &mut meta,
            &dir.segs,
            &[],
            ChainCaps::default(),
            0,
            ChainBelowMode::Defer,
            |_| Ok(Some(alloc_block()?)),
        )?;

        if let Some(old) = old_open {
            flag_wbuf_sealed_pages(host, self.rel, old.generation, BlockNo::new(old.header_blk))?;
        }
        self.refresh_full(host)?;
        Ok((first_blk, vbase as u32, new_gen))
    }

    fn mark_wbuf_wide<H: Host, A>(
        &mut self,
        host: &H,
        generation: u64,
        mut alloc_block: A,
    ) -> Result<(), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let mut dir = read_dir(host, self.rel, None)?;
        let mut changed = false;
        for s in &mut dir.segs {
            if s.generation == generation && s.format < SIFT_COL_FORMAT_WIDE_ROWS {
                s.format = SIFT_COL_FORMAT_WIDE_ROWS;
                changed = true;
            }
        }
        if changed {
            let mut meta = dir.meta;
            crate::maint_verify::publish_dir_default(
                host,
                self.rel,
                &mut meta,
                &dir.segs,
                &mut alloc_block,
            )?;
            self.refresh_full(host)?;
        }
        Ok(())
    }

    fn claim_data_page<H: Host, A>(
        &mut self,
        host: &H,
        mut alloc_block: A,
    ) -> Result<(BlockNo, u64), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.refresh(host)?;
        if let Some(idx) = self.wbufs.iter().position(|w| !w.sealed) {
            let mut seg = self.wbufs[idx].clone();
            if let Some((blk, _)) =
                extend_wbuf_page(host, self.rel, &mut seg, 0, false, &mut alloc_block)?
            {
                let seg_gen = seg.generation;
                self.wbufs[idx] = seg;
                self.update_hwm(host, blk)?;
                return Ok((blk, seg_gen));
            }
        }
        let (blk, _, seg_gen) = self.rotate_wbuf(host, 0, alloc_block)?;
        Ok((blk, seg_gen))
    }

    fn update_hwm<H: Host>(&self, host: &H, blk: BlockNo) -> Result<(), SiftError> {
        let mut meta = read_meta(host, self.rel)?;
        if blk.as_u32() + 1 > meta.high_water {
            meta.high_water = blk.as_u32() + 1;
            let mut tx = sift_host::XlogGuard::start(host, self.rel)?;
            let s0 = tx.register_delta(BlockNo::new(sift_f1_store::wire::SIFT_METAPAGE_BLKNO))?;
            sift_f1_store::store::write_meta_page(tx.page_mut(s0), &meta)?;
            let _proof = tx.commit(&sift_host::SiftPageValidator)?;
        }
        Ok(())
    }

    /// Appends raw row bytes into the open `DLTA` write buffer (`sift_tbl_append`),
    /// handling inline, `OVFDATA`, and `TAIL` wide rows (minor 11), plus optional atomic
    /// `Update` tombstone append.
    #[allow(clippy::too_many_arguments)]
    pub fn append_raw<H: Host, A>(
        &mut self,
        host: &H,
        payload: &[u8],
        xmin: u32,
        cmin: u32,
        spec_token: u32,
        mut update_tomb: Option<SiftTomb>,
        mut alloc_block: A,
    ) -> Result<SiftKey, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        self.ensure_init(host, &mut alloc_block)?;
        let is_ovf = payload.len() > SIFT_TBL_ROW_MAX_INLINE;
        let need = rec_aligned_size(if is_ovf { 0 } else { payload.len() });

        let mut ovf_gen = 0u64;
        let mut ovf_blk: Option<BlockNo> = None;
        let mut used_tail = false;

        loop {
            if self.tgt_blk.is_none() || self.tgt_room < need {
                let (blk, seg_gen) = self.claim_data_page(host, &mut alloc_block)?;
                self.tgt_blk = Some(blk);
                self.tgt_gen = seg_gen;
                self.tgt_room = SIFT_PAGE_PAYLOAD - TBL_PAGE_INIT;
            }
            if is_ovf && ovf_gen != self.tgt_gen {
                let Some(idx) = self.wbufs.iter().position(|w| w.generation == self.tgt_gen) else {
                    self.tgt_blk = None;
                    continue;
                };
                let mut seg = self.wbufs[idx].clone();
                let npg = payload.len().div_ceil(crate::wbuf::OVF_PAYLOAD);
                if npg >= seg.vcap as usize {
                    if !self.options.get_bool(F1OptId::WideRows) {
                        return Err(SiftError::limit(
                            format!(
                                "row payload {} bytes exceeds write_buffer_limit",
                                payload.len()
                            ),
                            "Set wide_rows = on or raise write_buffer_limit.",
                        ));
                    }
                    // Mark WIDE_ROWS (minor 11) in directory BEFORE writing tail pages!
                    self.mark_wbuf_wide(host, seg.generation, &mut alloc_block)?;
                }
                let mut max_blk = BlockNo::new(0);
                let res =
                    write_overflow_chain(host, self.rel, &mut seg, &self.options, payload, || {
                        let b = alloc_block()?;
                        if b.as_u32() > max_blk.as_u32() {
                            max_blk = b;
                        }
                        Ok(b)
                    })?;
                if max_blk.as_u32() > 0 {
                    self.update_hwm(host, max_blk)?;
                }
                match res {
                    Some((first_ovf, wide)) => {
                        self.wbufs[idx] = seg;
                        ovf_blk = Some(first_ovf);
                        ovf_gen = self.tgt_gen;
                        used_tail = wide;
                    }
                    None => {
                        self.tgt_blk = None;
                        self.tgt_room = 0;
                        continue;
                    }
                }
            }

            let rec = make_dlta_rec(payload, xmin, cmin, spec_token, ovf_blk);
            let tgt = self.tgt_blk.ok_or_else(|| SiftError::Invariant {
                msg: "missing target wbuf block".to_owned(),
            })?;
            if let Some((tid, room)) =
                try_append_rec_to_page(host, self.rel, self.tgt_gen, tgt, &rec)?
            {
                self.tgt_room = room;
                if let Some(mut ut) = update_tomb.take() {
                    ut.succ = tid;
                    self.append_tomb(host, ut, &mut alloc_block)?;
                }
                if used_tail {
                    let _ = self.close_wbuf(host, 0, &mut alloc_block)?;
                }
                return Ok(tid);
            }
            self.tgt_blk = None;
            self.tgt_room = 0;
        }
    }

    pub(crate) fn append_tomb<H: Host, A>(
        &mut self,
        host: &H,
        entry: SiftTomb,
        mut alloc_block: A,
    ) -> Result<(), SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let tlog = self.tomb.as_mut().ok_or_else(|| SiftError::Invariant {
            msg: "sift_table tombstone log not initialized".to_owned(),
        })?;
        let new_blks = tlog.append(host, self.rel, &[entry], &mut alloc_block)?;
        if let Some(&max_b) = new_blks.iter().max_by_key(|b| b.as_u32()) {
            self.update_hwm(host, max_b)?;
        }
        Ok(())
    }

    /// Inserts a row into the open `DLTA` write buffer (`tbl_tuple_insert`).
    pub fn insert<H: Host, A>(
        &mut self,
        host: &H,
        vals: &[ColValue],
        xid: u32,
        cid: u32,
        frozen: bool,
        alloc_block: A,
    ) -> Result<SiftKey, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let payload = encode_row_values(vals);
        let xmin = if frozen { FROZEN_XID } else { xid };
        self.append_raw(host, &payload, xmin, cid, 0, None, alloc_block)
    }

    /// Inserts a speculative row (`tbl_tuple_insert_speculative`).
    pub fn speculative_insert<H: Host, A>(
        &mut self,
        host: &H,
        vals: &[ColValue],
        xid: u32,
        cid: u32,
        spec_token: u32,
        alloc_block: A,
    ) -> Result<SiftKey, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let payload = encode_row_values(vals);
        self.append_raw(host, &payload, xid, cid, spec_token, None, alloc_block)
    }

    /// Completes or kills a speculative insertion (`tbl_tuple_complete_speculative`).
    pub fn complete_speculative<H: Host>(
        &mut self,
        host: &H,
        tid: SiftKey,
        succeeded: bool,
    ) -> Result<bool, SiftError> {
        let (set_bits, clear_bits) = if succeeded {
            (0u16, SIFT_TBL_REC_SPEC)
        } else {
            (SIFT_TBL_REC_DEAD, 0u16)
        };
        self.set_rec_flags(host, tid, set_bits, clear_bits)
    }

    /// Sets/clears record flags on a write-buffer record at `tid` (`sift_tbl_rec_flag`).
    pub fn set_rec_flags<H: Host>(
        &mut self,
        host: &H,
        tid: SiftKey,
        set_bits: u16,
        clear_bits: u16,
    ) -> Result<bool, SiftError> {
        let vb = sift_key_block(tid);
        let off = sift_key_offset(tid);
        for seg in &mut self.wbufs {
            if u64::from(vb) >= seg.vbase && u64::from(vb) < seg.vbase + u64::from(seg.vcap) {
                return set_wbuf_rec_flags(host, self.rel, seg, vb, off, set_bits, clear_bits);
            }
        }
        Ok(false)
    }

    /// Multi-row insert (`tbl_multi_insert`).
    pub fn multi_insert<H: Host, A>(
        &mut self,
        host: &H,
        rows: &[Vec<ColValue>],
        xid: u32,
        cid: u32,
        frozen: bool,
        mut alloc_block: A,
    ) -> Result<Vec<SiftKey>, SiftError>
    where
        A: FnMut() -> Result<BlockNo, SiftError>,
    {
        let mut tids = Vec::with_capacity(rows.len());
        for vals in rows {
            tids.push(self.insert(host, vals, xid, cid, frozen, &mut alloc_block)?);
        }
        Ok(tids)
    }
}

fn bump_hwm(meta: &mut SiftMetaPage, b0: BlockNo, b1: BlockNo) {
    let hi = b0.as_u32().max(b1.as_u32()) + 1;
    if hi > meta.high_water {
        meta.high_water = hi;
    }
}
