//! Safe `#![forbid(unsafe_code)]` column-delta disk directory & page writer
//! state machine drained from `src/table/f2/col_delta/dir_pg_ext.c` and `dir_pg.c`.

use sift_abi::bytes::u16_at;
use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_host::SiftError;

use crate::col_delta::chain::DirAddMode;
use crate::col_delta::chain::cddir_cow_xid_bounds;
use crate::col_delta::chain::cddir_entry_flags_of_batch;
use crate::col_delta::chain::cddir_plan_add_mode;
use crate::col_delta::chain::cddir_widen_mask;
use crate::col_delta::dir_cov::{DirHdr, SIFT_CDDIR_MAX_ENTRIES};

pub const SIFT_XL_CDDIR_NEW_PAGE: u16 = 1 << 0;
pub const SIFT_XL_CDDIR_HAS_TAIL: u16 = 1 << 1;
pub const SIFT_XL_CDDIR_PREFIX: u16 = 1 << 7;
pub const SIFT_XL_CDDIR_V2_COV: u16 = 1 << 8;

/// Summary of one `SiftColDeltaBatch` passed to `disk_dir_add`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct BatchDirSummary {
    pub blkno: u32,
    pub nentries: u16,
    pub dir_flags: u16,
    pub page_flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub attnum_bloom: u64,
}

/// Constructed 32-byte directory entry fields matching `SiftColDeltaDirEntry`.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirEntryItem {
    pub blkno: u32,
    pub nrecs: u16,
    pub flags: u16,
    pub part_gen: u64,
    pub granule_lo: u32,
    pub granule_hi: u32,
    pub attnum_bloom: u64,
}

impl DirEntryItem {
    #[inline]
    pub const fn from_batch(b: &BatchDirSummary) -> Self {
        Self {
            blkno: b.blkno,
            nrecs: b.nentries,
            flags: cddir_entry_flags_of_batch(b.dir_flags, b.page_flags),
            part_gen: b.part_gen,
            granule_lo: b.granule_lo,
            granule_hi: b.granule_hi,
            attnum_bloom: b.attnum_bloom,
        }
    }

    #[inline]
    pub fn decode_le(b: &[u8]) -> Self {
        let blkno = u32_at(b, 0);
        let nrecs = u16_at(b, 4);
        let flags = u16_at(b, 6);
        let part_gen = u64_at(b, 8);
        let granule_lo = u32_at(b, 16);
        let granule_hi = u32_at(b, 20);
        let attnum_bloom = u64_at(b, 24);
        Self {
            blkno,
            nrecs,
            flags,
            part_gen,
            granule_lo,
            granule_hi,
            attnum_bloom,
        }
    }
}

/// WAL append payload matching `SiftXlCddirAppend` (24 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct XlCddirAppendRec {
    pub min_xid: u64,
    pub max_xid: u64,
    pub prev_total_delta_pages: u32,
    pub nentries: u16,
    pub flags: u16,
}

/// WAL new-page header matching `SiftXlCddirNewHdr` (24 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct XlCddirNewHdrRec {
    pub gen_id: u64,
    pub part_id: u32,
    pub next_dir_blk: u32,
    pub prefix: u64,
}

/// Snapshot of the existing directory head page read under buffer lock.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DirHeadSnapshot {
    pub hdr: DirHdr,
    pub is_v2: bool,
    pub prefix: u32,
    pub room_ok: bool,
}

/// Host I/O operations for `disk_dir_add` (implemented by thin PG buffer/FSM/WAL hooks).
pub trait DiskDirHost {
    fn index_pages(&mut self, head_blk: u32, n: usize) -> Result<(), SiftError>;
    fn lock_and_check_head(
        &mut self,
        dh: u32,
        share_lock: bool,
        n: usize,
    ) -> Result<(DirHeadSnapshot, bool), SiftError>;
    fn check_v2_room(&mut self, fit: usize, total_delta: u32) -> Result<bool, SiftError>;
    fn unlock_head(&mut self);
    fn parts_summary(&mut self, at: usize, len: usize) -> (u64, u64, u16);
    fn test_fault_commit(&mut self) -> Result<(), SiftError>;
    fn test_fault_ovf_split(&mut self) -> Result<(), SiftError>;
    fn append_inpl_fast(
        &mut self,
        xl: &XlCddirAppendRec,
        ents: &[DirEntryItem],
        v2: bool,
    ) -> Result<(), SiftError>;
    fn append_unpub_head(
        &mut self,
        ents: &[DirEntryItem],
        v2: bool,
        prev_total: u32,
        lo: u64,
        hi: u64,
    ) -> Result<(), SiftError>;
    fn copy_cow_entries(
        &mut self,
        old_nentries: usize,
        add_ents: &[DirEntryItem],
    ) -> Result<Vec<DirEntryItem>, SiftError>;
    fn cov_chunk_take(&mut self, at: usize, rem: usize, first_ord: u32)
    -> Result<usize, SiftError>;
    fn alloc_meta_page(&mut self) -> Result<u32, SiftError>;
    fn reserve_gens(&mut self, count: u32) -> Result<u64, SiftError>;
    fn lock_tail(&mut self) -> Result<(), SiftError>;
    fn unlock_tail(&mut self);
    #[allow(clippy::too_many_arguments)]
    fn write_ovf_tail_commit(
        &mut self,
        blk: u32,
        xl: &XlCddirAppendRec,
        nh: &XlCddirNewHdrRec,
        ents: &[DirEntryItem],
        at: usize,
        v2: bool,
    ) -> Result<(), SiftError>;
    #[allow(clippy::too_many_arguments)]
    fn format_dir_page(
        &mut self,
        blk: u32,
        gen_id: u64,
        next_dir_blk: u32,
        pages_before: u32,
        prefix: u32,
        ents: &[DirEntryItem],
        at: usize,
        v2: bool,
        lo: u64,
        hi: u64,
    ) -> Result<(), SiftError>;
    fn cleanup_on_error(&mut self, created: &[u32]);
}

/// Output of [`run_disk_dir_add`].
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DiskDirAddResult {
    pub new_head: u32,
    pub tail_committed: bool,
    pub replaced_head: bool,
    pub created_blks: Vec<u32>,
}

/// Executes the full `disk_dir_add` state machine (`dir_pg_ext.c`) under `#![forbid(unsafe_code)]`.
#[allow(clippy::too_many_arguments)]
pub fn run_disk_dir_add<H: DiskDirHost>(
    host: &mut H,
    part_id: u32,
    is_index: bool,
    dh: u32,
    batches: &[BatchDirSummary],
    alloc_blks: &[u32],
    has_capture: bool,
    tail_blk: u32,
) -> Result<DiskDirAddResult, SiftError> {
    let n = batches.len();
    if is_index && n > 0 {
        host.index_pages(batches[n - 1].blkno, n)?;
    }

    let mode = cddir_plan_add_mode(alloc_blks.contains(&dh), has_capture, tail_blk);
    let inpl = mode == DirAddMode::PublishedTailInPlace;
    let cow = mode == DirAddMode::PublishedCow;

    let (snap, _locked) = host.lock_and_check_head(dh, cow, n)?;
    let oh = snap.hdr;
    let v2 = snap.is_v2;
    let mut pfx = snap.prefix;
    let max_room = (SIFT_CDDIR_MAX_ENTRIES as usize).saturating_sub(oh.nentries as usize);
    let mut fit = n.min(max_room);

    let ents: Vec<DirEntryItem> = batches.iter().map(DirEntryItem::from_batch).collect();
    if v2 {
        let v2_ok = if cow || fit < n {
            false
        } else {
            host.check_v2_room(fit, oh.total_delta_pages)?
        };
        if !v2_ok {
            fit = 0;
        }
    }

    // Fast path: published tail-backed directory page has room for all `n` entries.
    if inpl && fit == n {
        if let Err(e) = host.test_fault_commit() {
            host.unlock_head();
            return Err(e);
        }
        let (lo, hi, tb) = host.parts_summary(0, n);
        let xl = XlCddirAppendRec {
            min_xid: lo,
            max_xid: hi,
            prev_total_delta_pages: oh.total_delta_pages,
            nentries: n as u16,
            flags: SIFT_XL_CDDIR_HAS_TAIL | tb | if v2 { SIFT_XL_CDDIR_V2_COV } else { 0 },
        };
        host.append_inpl_fast(&xl, &ents, v2)?;
        return Ok(DiskDirAddResult {
            new_head: dh,
            tail_committed: true,
            replaced_head: false,
            created_blks: Vec::new(),
        });
    }

    let mut cow_e: Vec<DirEntryItem> = Vec::new();
    let mut replaced_head = false;
    if inpl {
        host.unlock_head();
    } else if fit > 0 && !cow {
        let (lo, hi, _) = host.parts_summary(0, fit);
        host.append_unpub_head(&ents[..fit], v2, oh.total_delta_pages, lo, hi)?;
    } else {
        if fit > 0 {
            cow_e = host.copy_cow_entries(oh.nentries as usize, &ents[..fit])?;
            replaced_head = true;
        }
        host.unlock_head();
    }

    if !inpl && fit > 0 {
        let blooms: Vec<u64> = ents[..fit].iter().map(|e| e.attnum_bloom).collect();
        pfx = cddir_widen_mask(pfx, &blooms);
    }
    let mut total = oh.total_delta_pages
        + if fit > 0 && !cow && !inpl {
            fit as u32
        } else {
            0
        };
    let mut head = dh;
    let mut created: Vec<u32> = Vec::new();
    let mut tail_committed = false;

    let res: Result<(), SiftError> = (|| {
        if inpl {
            let (_, _, tb) = host.parts_summary(0, n);
            let mut tks: Vec<usize> = Vec::new();
            let mut at = 0usize;
            while at < n {
                let tk = if v2 {
                    host.cov_chunk_take(at, n - at, total + at as u32)?
                } else {
                    (n - at).min(SIFT_CDDIR_MAX_ENTRIES as usize)
                };
                tks.push(tk);
                at += tk;
            }
            let novf = tks.len();
            let mut ob: Vec<u32> = Vec::with_capacity(novf);
            for _ in 0..novf {
                let blk = host.alloc_meta_page()?;
                ob.push(blk);
                created.push(blk);
            }
            host.lock_tail()?;
            let g0 = host.reserve_gens(novf as u32)?;
            host.test_fault_ovf_split()?;
            host.test_fault_commit()?;
            let mut pos = 0usize;
            for (k, &tk) in tks.iter().enumerate() {
                let (lo, hi, _) = host.parts_summary(pos, tk);
                if k + 1 == novf {
                    let nh = XlCddirNewHdrRec {
                        gen_id: g0 + k as u64,
                        part_id,
                        next_dir_blk: head,
                        prefix: u64::from(pfx),
                    };
                    let xl = XlCddirAppendRec {
                        min_xid: lo,
                        max_xid: hi,
                        prev_total_delta_pages: total,
                        nentries: tk as u16,
                        flags: SIFT_XL_CDDIR_NEW_PAGE
                            | SIFT_XL_CDDIR_PREFIX
                            | SIFT_XL_CDDIR_HAS_TAIL
                            | tb
                            | if v2 { SIFT_XL_CDDIR_V2_COV } else { 0 },
                    };
                    host.write_ovf_tail_commit(ob[k], &xl, &nh, &ents[pos..pos + tk], pos, v2)?;
                    tail_committed = true;
                } else {
                    host.format_dir_page(
                        ob[k],
                        g0 + k as u64,
                        head,
                        total,
                        pfx,
                        &ents[pos..pos + tk],
                        pos,
                        v2,
                        lo,
                        hi,
                    )?;
                }
                let blooms: Vec<u64> = ents[pos..pos + tk].iter().map(|e| e.attnum_bloom).collect();
                pfx = cddir_widen_mask(pfx, &blooms);
                head = ob[k];
                total += tk as u32;
                pos += tk;
            }
        } else {
            if fit > 0 && cow {
                let (add_lo, add_hi, _) = host.parts_summary(0, fit);
                let (lo, hi) = cddir_cow_xid_bounds(oh.min_xid, oh.max_xid, add_lo, add_hi);
                let cblk = host.alloc_meta_page()?;
                created.push(cblk);
                let gen_id = host.reserve_gens(1)?;
                host.format_dir_page(
                    cblk,
                    gen_id,
                    oh.next_dir_blk,
                    oh.total_delta_pages - oh.nentries,
                    pfx,
                    &cow_e,
                    0,
                    false,
                    lo,
                    hi,
                )?;
                head = cblk;
                total += fit as u32;
            }
            let mut at = fit;
            while at < n {
                let tk = if v2 {
                    host.cov_chunk_take(at, n - at, total)?
                } else {
                    (n - at).min(SIFT_CDDIR_MAX_ENTRIES as usize)
                };
                let (lo, hi, _) = host.parts_summary(at, tk);
                let oblk = host.alloc_meta_page()?;
                created.push(oblk);
                let gen_id = host.reserve_gens(1)?;
                host.format_dir_page(
                    oblk,
                    gen_id,
                    head,
                    total,
                    pfx,
                    &ents[at..at + tk],
                    at,
                    v2,
                    lo,
                    hi,
                )?;
                let blooms: Vec<u64> = ents[at..at + tk].iter().map(|e| e.attnum_bloom).collect();
                pfx = cddir_widen_mask(pfx, &blooms);
                head = oblk;
                total += tk as u32;
                at += tk;
            }
        }
        Ok(())
    })();

    if let Err(e) = res {
        host.unlock_tail();
        host.cleanup_on_error(&created);
        return Err(e);
    }

    Ok(DiskDirAddResult {
        new_head: head,
        tail_committed,
        replaced_head,
        created_blks: created,
    })
}

/// Computes whether a promoted directory page fits CDDIR v2 format (`disk_dir_promote`).
#[inline]
pub const fn promote_fits_v2(npages: usize, ncov: usize) -> bool {
    let need = crate::col_delta::dir_cov::DIR_HDR_SIZE
        + npages * crate::col_delta::dir_cov::DIR_ENTRY_SIZE
        + crate::col_delta::dir_cov::COV_HDR_SIZE
        + ncov * crate::col_delta::dir_cov::COV_ITEM_SIZE;
    need <= crate::col_delta::dir_cov::PAGE_PAYLOAD
}

/// Formats a brand-new empty CDDIR v2 page payload (header + empty `SiftCdCovHdr` + `pd_lower`)
/// in safe Rust (caller runs `sift_page_init_part` before and `sift_page_seal` after).
pub fn init_v2_dir_page_payload(
    page: &mut [u8],
    next_dir_blk: u32,
    pages_before: u32,
    part_id: u32,
) {
    use crate::col_delta::dir_cov::{
        COV_HDR_SIZE, CovHdr, DIR_HDR_SIZE, DirHdr, PAGE_DATA_OFF, SIFT_CDCOV_MAGIC,
        SIFT_CDDIR_HAS_COV, SIFT_CDDIR_VER_V2, page_set_used,
    };
    const SIFT_CDDIR_MAGIC: u32 = 0x4344_4452;
    if page.len() < PAGE_DATA_OFF + DIR_HDR_SIZE + COV_HDR_SIZE {
        return;
    }
    let h = DirHdr {
        magic: SIFT_CDDIR_MAGIC,
        version: SIFT_CDDIR_VER_V2,
        flags: SIFT_CDDIR_HAS_COV,
        crc32c: 0,
        part_id,
        nentries: 0,
        total_delta_pages: pages_before,
        next_dir_blk,
        chain_mask: INVALID_BLOCK_NUMBER,
        min_xid: 0,
        max_xid: 0,
    };
    h.encode_le(&mut page[PAGE_DATA_OFF..PAGE_DATA_OFF + DIR_HDR_SIZE]);
    let ch = CovHdr {
        magic: SIFT_CDCOV_MAGIC,
        ncov: 0,
        cov_crc: 0,
        flags: 0,
    };
    ch.encode_le(
        &mut page[PAGE_DATA_OFF + DIR_HDR_SIZE..PAGE_DATA_OFF + DIR_HDR_SIZE + COV_HDR_SIZE],
    );
    page_set_used(page, DIR_HDR_SIZE + COV_HDR_SIZE);
}
