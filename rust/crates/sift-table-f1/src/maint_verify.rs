#![forbid(unsafe_code)]

//! Net pre-aggregate refresh, auto-defrag policy, `verify_f1_table` (`sift.check`),
//! and shared extent/freelist/tombstone maintenance helpers (`src/table/f1/{verify.c, net.c, vacuum/maint.c}`).

use sift_abi::pg::FROZEN_XID;
use std::collections::HashSet;

use sift_abi::SIFT_RS_BLCKSZ;
use sift_col_api::{ColRow, ColSchema};
use sift_f1_store::dirchain::{ChainBelowMode, ChainCaps};
use sift_f1_store::freelist::{
    FreelistAllocator, freelist_stats, walk_freelist, write_freelist_chain,
};
use sift_f1_store::live::live1_bits;
use sift_f1_store::seg::F1SegmentReader;
use sift_f1_store::store::{
    publish_dir, read_dir, read_meta, read_seghdr, reserve_gen, verify_store,
};
use sift_f1_store::tomb::{SIFT_TOMB_CURRENT, SiftTomb, SiftTombChan, SiftTombKeys, TombLog};
use sift_f1_store::wire::{
    SIFT_FREELIST_CAP, SIFT_SB_PAGES, SIFT_SEG_DIRTY, SIFT_TBL_META_FLAG, SIFT_TBL_SEG_TOMB,
    SIFT_TBL_SEG_WBUF, SiftKey, SiftMetaPage, SiftPageType, SiftSegEntry, SiftSegKind,
    check_f1_page, corrupt_index, page_payload,
};
use sift_host::{BlockNo, ExtentRange, Host, RelHandle, SiftError};

use crate::am::F1TableRel;
use crate::gscan::{compute_seg_net, decode_unit_col, encode_net_payload, read_seg_net};
use crate::load::{BuiltTableSegment, TableSegBuildOpts, VersionedRow, build_table_column_segment};
use crate::maint::AUTO_DEFRAG_PASS_READS;
use crate::mvcc::read_seg_vers;
use crate::options::{F1OptId, F1TableOptions, seg_is_unfrozen};
use crate::wbuf::wbuf_verify;

/// Publishes `segs` using default `ChainCaps` and `ChainBelowMode::Defer`.
pub(crate) fn publish_dir_default<H: Host, A>(
    host: &H,
    rel: RelHandle,
    meta: &mut SiftMetaPage,
    segs: &[SiftSegEntry],
    alloc_block: &mut A,
) -> Result<(), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let _ = publish_dir(
        host,
        rel,
        meta,
        segs,
        &[],
        ChainCaps::default(),
        0,
        ChainBelowMode::Defer,
        |_| Ok(Some(alloc_block()?)),
    )?;
    Ok(())
}

/// Replaces `drop_gens` in the directory with `built_opt` (if any), releases
/// `old_extents` to the freelist, and publishes the updated directory.
#[allow(clippy::too_many_arguments)]
pub(crate) fn replace_segments_and_publish<H: Host, A>(
    host: &H,
    tbl: &F1TableRel,
    drop_gens: &HashSet<u64>,
    built_opt: Option<&BuiltTableSegment>,
    old_extents: &[ExtentRange],
    safexid: u64,
    alloc_block: &mut A,
) -> Result<(), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let mut cur_dir = read_dir(host, tbl.rel, None)?;
    cur_dir.segs.retain(|s| !drop_gens.contains(&s.generation));
    let mut meta = read_meta(host, tbl.rel)?;
    if let Some(built) = built_opt {
        meta.high_water = meta.high_water.max(built.max_blk.as_u32() + 1);
        cur_dir.segs.push(built.entry);
    }
    release_extents_to_freelist(
        host,
        tbl.rel,
        &mut meta,
        old_extents,
        if tbl.fresh { 0 } else { safexid },
        alloc_block,
    )?;
    publish_dir_default(host, tbl.rel, &mut meta, &cur_dir.segs, alloc_block)
}

/// Decodes every live row of immutable segment `entry`, passing `(tid, xmin, cmin, vals)`
/// to `on_row` where `(xmin, cmin)` defaults to `default_vers` for frozen segments.
pub(crate) fn visit_seg_live_rows<H: Host>(
    host: &H,
    rel: RelHandle,
    schema: &ColSchema,
    entry: SiftSegEntry,
    default_vers: (u32, u32),
    mut on_row: impl FnMut(SiftKey, u32, u32, Vec<sift_col_api::ColValue>),
) -> Result<(), SiftError> {
    let sv = read_seg_vers(host, rel, &entry)?;
    let mut reader = F1SegmentReader::open(host, rel, entry)?;
    for u in 0..reader.sbdir.len() {
        let sbref = reader.sbdir[u];
        let live_bm = live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
        let urec = reader.read_unit(u)?;
        let mut dcols = Vec::with_capacity(schema.ncols());
        for c in 0..schema.ncols() {
            dcols.push(decode_unit_col(host, rel, entry, schema, u, c)?);
        }
        for (ord, &tid) in urec.keys.iter().enumerate() {
            if ((live_bm[ord / 64] >> (ord % 64)) & 1) == 0 {
                continue;
            }
            let (xm, cm) = sv.as_ref().map_or(default_vers, |v| {
                (v.units_xmin[u][ord], v.units_cmin[u][ord])
            });
            let vals = dcols.iter().map(|d| d.value_at(ord)).collect();
            on_row(tid, xm, cm, vals);
        }
    }
    Ok(())
}

/// Refreshes `SIFT_SEG_NET` net-of-dead trailers on dirty immutable segments (`net.c`).
pub fn net_refresh<H: Host, A>(
    host: &H,
    tbl: &mut F1TableRel,
    mut alloc_block: A,
) -> Result<usize, SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    tbl.refresh(host)?;
    let Some(dir) = tbl.dir.clone() else {
        return Ok(0);
    };
    let mut refreshed = 0usize;
    let mut build_opts = TableSegBuildOpts::from_table_opts(&tbl.options, &tbl.schema);
    for e in &dir.segs {
        if e.seg_kind() != Some(SiftSegKind::Immutable) || (e.flags & SIFT_SEG_DIRTY) == 0 {
            continue;
        }
        let summaries = compute_seg_net(host, tbl.rel, &tbl.schema, e)?;
        if summaries.is_empty() {
            continue;
        }
        build_opts.net_payload = Some(encode_net_payload(&summaries));
        let mut rows = Vec::new();
        visit_seg_live_rows(
            host,
            tbl.rel,
            &tbl.schema,
            *e,
            (FROZEN_XID, 0),
            |tid, xm, cm, vals| {
                rows.push(VersionedRow {
                    row: ColRow::new(tid, vals),
                    xmin: xm,
                    cmin: cm,
                });
            },
        )?;
        let old_ext = immutable_seg_extents(host, tbl.rel, e)?;
        let built_opt = build_table_column_segment(
            host,
            tbl.rel,
            &tbl.schema,
            rows,
            &build_opts,
            &mut alloc_block,
        )?;
        if built_opt.is_some() {
            refreshed += 1;
        }
        let drop_gens = HashSet::from([e.generation]);
        replace_segments_and_publish(
            host,
            tbl,
            &drop_gens,
            built_opt.as_ref(),
            &old_ext,
            0,
            &mut alloc_block,
        )?;
    }
    if refreshed > 0 {
        tbl.refresh_full(host)?;
    }
    Ok(refreshed)
}

/// Decision produced by [`auto_defrag_decide`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct AutoDefragDecision {
    pub run_dead_pass: bool,
    pub run_space_pass: bool,
    pub run_settle: bool,
}

/// Evaluates whether auto-defrag or async settle should trigger (`auto_defrag_check`).
#[allow(clippy::too_many_arguments)]
pub fn auto_defrag_decide(
    opts: &F1TableOptions,
    next_vblock: u64,
    removable_tombs: u64,
    prev_tombs: u64,
    scans_since_pass: u64,
    free_blocks: u64,
    total_blocks: u64,
    prev_free_blocks: u64,
    writing_since_last: bool,
    has_sealed_wbuf: bool,
    horizon_moved: bool,
) -> AutoDefragDecision {
    if !opts.get_bool(F1OptId::AutoDefrag) {
        return AutoDefragDecision::default();
    }
    let nsb = (next_vblock / SIFT_SB_PAGES as u64 + 1) as f64;
    let dirty_share = 1.0 - (-(removable_tombs as f64) / nsb).exp();
    let dead_over =
        removable_tombs > 0 && (scans_since_pass as f64) * dirty_share >= AUTO_DEFRAG_PASS_READS;
    let run_dead_pass = removable_tombs > prev_tombs && dead_over;

    let free_pct = opts.get_int(F1OptId::AutoDefragFreePct).max(1) as u64;
    let run_space_pass = !writing_since_last
        && total_blocks > 0
        && free_blocks * 100 >= total_blocks * free_pct
        && free_blocks >= prev_free_blocks + total_blocks / 32;

    let run_settle = !run_dead_pass && !run_space_pass && has_sealed_wbuf && horizon_moved;
    AutoDefragDecision {
        run_dead_pass,
        run_space_pass,
        run_settle,
    }
}

/// Structural verification summary returned by [`verify_f1_table`].
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct F1TableVerifyReport {
    pub referenced_blocks: usize,
    pub immutable_segments: usize,
    pub unfrozen_segments: usize,
    pub wbuf_segments: usize,
    pub wide_wbuf_segments: usize,
    pub tomb_segments: usize,
    pub live_rows: u64,
    pub net_segments: usize,
}

/// Complete structural & wire verification of a Format 1 `sift_table` (`sift.check` / `verify.c`).
pub fn verify_f1_table<H: Host>(
    host: &H,
    rel: RelHandle,
    _schema: &ColSchema,
) -> Result<F1TableVerifyReport, SiftError> {
    let referenced = verify_store(host, rel)?;
    let dir = read_dir(host, rel, None)?;
    if (dir.meta.flags & SIFT_TBL_META_FLAG) == 0 {
        return Err(corrupt_index(
            "sift_table metapage lacks SIFT_TBL_META_FLAG",
        ));
    }

    let mut rep = F1TableVerifyReport {
        referenced_blocks: referenced.len(),
        ..F1TableVerifyReport::default()
    };
    let mut seen_tids: HashSet<SiftKey> = HashSet::new();

    for &entry in &dir.segs {
        match entry.seg_kind() {
            Some(SiftSegKind::Immutable) => {
                let mut reader = sift_f1_col::verify::open_verified_segment(host, rel, entry)?;
                rep.immutable_segments += 1;
                if seg_is_unfrozen(&entry) {
                    let _ = read_seg_vers(host, rel, &entry)?;
                    rep.unfrozen_segments += 1;
                }
                if read_seg_net(host, rel, &entry)?.is_some() {
                    rep.net_segments += 1;
                }
                for u in 0..reader.sbdir.len() {
                    let sbref = reader.sbdir[u];
                    let live_bm =
                        live1_bits(host, rel, &reader.live, sbref.rank_base, sbref.nrows)?;
                    let urec = reader.read_unit(u)?;
                    for (ord, &tid) in urec.keys.iter().enumerate() {
                        if ((live_bm[ord / 64] >> (ord % 64)) & 1) == 0 {
                            continue;
                        }
                        if !seen_tids.insert(tid) {
                            return Err(corrupt_index(format!(
                                "duplicate live TID 0x{tid:x} across F1 table segments"
                            )));
                        }
                        rep.live_rows += 1;
                    }
                }
            }
            Some(SiftSegKind::WbufOpen | SiftSegKind::WbufSealed)
                if (entry.flags & SIFT_TBL_SEG_WBUF) != 0 =>
            {
                let ws = wbuf_verify(host, rel, &entry)?;
                rep.wbuf_segments += 1;
                if ws.tail_pages > 0 {
                    rep.wide_wbuf_segments += 1;
                }
                rep.live_rows += ws.live_non_dead_rows;
            }
            Some(SiftSegKind::Tomb) => {
                let _ = TombLog::load(host, rel, entry.generation, BlockNo::new(entry.header_blk))?;
                rep.tomb_segments += 1;
            }
            _ => {}
        }
    }
    Ok(rep)
}

pub(crate) fn immutable_seg_extents<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<Vec<ExtentRange>, SiftError> {
    let hdr = read_seghdr(host, rel, entry)?;
    let mut blks = vec![BlockNo::new(entry.header_blk)];
    for ext in &hdr.extents {
        blks.extend(ext.blocks());
    }
    for i in 0..hdr.live_npages {
        blks.push(BlockNo::new(hdr.live_first + i));
    }
    sift_f1_store::dirchain::blocks_to_extents(&blks)
}

pub(crate) fn tomb_extents<H: Host>(
    host: &H,
    rel: RelHandle,
    entry: &SiftSegEntry,
) -> Result<Vec<ExtentRange>, SiftError> {
    let mut raw = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(rel, entry.header_blk, &mut raw)?;
    let _ = check_f1_page(
        BlockNo::new(entry.header_blk),
        &raw,
        SiftPageType::WbufHeader,
        entry.generation,
    )?;
    let wh = sift_f1_store::wire::SiftWbufHeader::decode(page_payload(&raw)?)?;
    let mut blks = vec![BlockNo::new(entry.header_blk)];
    let mut blk = wh.lanes[0].head;
    while blk != BlockNo::INVALID.as_u32() {
        let bno = BlockNo::new(blk);
        blks.push(bno);
        host.read_page(rel, blk, &mut raw)?;
        let _ = check_f1_page(bno, &raw, SiftPageType::WbufData, entry.generation)?;
        let head = sift_f1_store::wire::SiftLanePageHead::decode(page_payload(&raw)?)?;
        blk = head.next;
    }
    sift_f1_store::dirchain::blocks_to_extents(&blks)
}

pub(crate) fn release_extents_to_freelist<H: Host, A>(
    host: &H,
    rel: RelHandle,
    meta: &mut SiftMetaPage,
    extents: &[ExtentRange],
    safexid: u64,
    alloc_block: &mut A,
) -> Result<(), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    if extents.is_empty() {
        return Ok(());
    }
    let (old_fl_pages, old_records) = walk_freelist(host, rel, meta)?;
    let mut alloc = FreelistAllocator::new(old_records);
    for &ext in extents {
        alloc.release(ext, safexid, safexid == 0);
    }
    for b in old_fl_pages {
        alloc.release(ExtentRange::single(b)?, safexid, safexid == 0);
    }
    let _ = alloc.recycle(safexid);
    let needed = alloc.records.len().div_ceil(SIFT_FREELIST_CAP);
    let mut fl_blks = Vec::with_capacity(needed);
    for _ in 0..needed {
        let b = alloc_block()?;
        meta.high_water = meta.high_water.max(b.as_u32() + 1);
        fl_blks.push(b);
    }
    meta.freelist_head = write_freelist_chain(host, rel, &alloc.records, &fl_blks)?;
    let _ = freelist_stats(fl_blks.len(), &alloc.records, safexid, false);
    Ok(())
}

pub(crate) fn rewrite_tomb_log<H: Host, A>(
    host: &H,
    tbl: &mut F1TableRel,
    old_tomb: &TombLog,
    kept: &[SiftTomb],
    safexid: u64,
    alloc_block: &mut A,
) -> Result<(), SiftError>
where
    A: FnMut() -> Result<BlockNo, SiftError>,
{
    let new_gen = reserve_gen(host, tbl.rel)?;
    let hdr_blk = alloc_block()?;
    let data_blk = alloc_block()?;
    let mut fresh = TombLog::create(
        host,
        tbl.rel,
        new_gen,
        hdr_blk,
        data_blk,
        SiftTombChan {
            flags: SIFT_TOMB_CURRENT,
            ..SiftTombChan::default()
        },
        SiftTombKeys::default(),
    )?;
    let extra = fresh.append(host, tbl.rel, kept, &mut *alloc_block)?;

    let mut cur_dir = read_dir(host, tbl.rel, None)?;
    let old_entry = cur_dir
        .segs
        .iter()
        .find(|s| s.generation == old_tomb.generation)
        .copied();
    cur_dir.segs.retain(|s| s.generation != old_tomb.generation);
    cur_dir.segs.push(SiftSegEntry {
        generation: new_gen,
        kind: SiftSegKind::Tomb as u8,
        format: 0,
        flags: SIFT_TBL_SEG_TOMB,
        header_blk: hdr_blk.as_u32(),
        sb_lo: 0,
        sb_hi: 0,
        reserved: 0,
        pad: 0,
        ndocs: kept.len() as u64,
        sum_dl: 0,
        bytes: 0,
    });
    let mut meta = read_meta(host, tbl.rel)?;
    meta.high_water = meta
        .high_water
        .max(hdr_blk.as_u32() + 1)
        .max(data_blk.as_u32() + 1);
    for b in extra {
        meta.high_water = meta.high_water.max(b.as_u32() + 1);
    }
    if let Some(oe) = old_entry {
        let old_ext = tomb_extents(host, tbl.rel, &oe)?;
        release_extents_to_freelist(
            host,
            tbl.rel,
            &mut meta,
            &old_ext,
            if tbl.fresh { 0 } else { safexid },
            alloc_block,
        )?;
    }
    publish_dir_default(host, tbl.rel, &mut meta, &cur_dir.segs, alloc_block)?;
    tbl.refresh_full(host)?;
    Ok(())
}
