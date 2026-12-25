//! Live C-ABI cutover for `src/table/f2/col_delta/point.c`.

use crate::flip4_table_f2::cd_dir_cov::{sift_cddir_cov_granule_dirty, sift_cddir_cov_mark_pages};
use crate::flip4_table_f2::cd_exec_ffi::sift_rs_cdp_scan_page_postings;
use crate::r3_core_ffi::cachebudget_evict::{sift_cache_limit_bytes, sift_cache_scan_bytes};
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::hash::SIFT_FIB64;
use std::collections::{HashMap, VecDeque};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

use crate::c_host::sift_host_check_interrupts;
use crate::ffi_guard;
use crate::r3_tbl2_ffi::INVALID_BLOCK_NUMBER;
use crate::r3_tbl2_ffi::SIFT_CDLA_INDEXED_DIR;
use crate::r3_tbl2_ffi::cd_dir_cov::{
    BLCKSZ, CSiftCdCoverage, CSiftColDeltaDirEntry, CSiftColDeltaPageReader, CSiftColDeltaPrune,
    sift_cddir_entry_wanted, sift_cddir_page_span,
};
use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;

const SIFT_CDDIR_FLAT_PAGES: u16 = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColDeltaTarget {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub tid: u64,
}

#[derive(Copy, Clone, Debug, Default)]
struct PointCursor {
    page_gen: u64,
    blk: u32,
    prev: u32,
    left: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
struct Posting {
    hash: u32,
    depth: u32,
    blk: u32,
}

#[derive(Clone, Debug)]
struct PointRun {
    next: PointCursor,
    items: Vec<Posting>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
struct RunKey {
    loc: RelFileLocator,
    page_gen: u64,
    blk: u32,
    left: u32,
}

#[derive(Debug, Default)]
struct RunCache {
    map: HashMap<RunKey, PointRun>,
    order: VecDeque<RunKey>,
    bytes: usize,
}

impl RunCache {
    fn get(&mut self, key: &RunKey) -> Option<&PointRun> {
        if self.map.contains_key(key) {
            self.map.get(key)
        } else {
            None
        }
    }

    fn remove(&mut self, key: &RunKey) -> Option<PointRun> {
        let removed = self.map.remove(key)?;
        self.bytes = self
            .bytes
            .saturating_sub(removed.items.len() * core::mem::size_of::<Posting>() + 64);
        Some(removed)
    }

    fn insert(&mut self, key: RunKey, run: PointRun, max_bytes: usize) {
        let sz = run.items.len() * core::mem::size_of::<Posting>() + 64;
        if sz > max_bytes || max_bytes == 0 {
            return;
        }
        if let Some(old) = self.map.insert(key, run) {
            self.bytes = self
                .bytes
                .saturating_sub(old.items.len() * core::mem::size_of::<Posting>() + 64);
        }
        self.bytes += sz;
        self.order.push_back(key);
        while self.bytes > max_bytes {
            let Some(k) = self.order.pop_front() else {
                break;
            };
            let _ = self.remove(&k);
        }
    }
}

thread_local! {
    static RUN_CACHE: RefCell<RunCache> = RefCell::new(RunCache::default());
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPointRecInfo {
    pub part_gen: u64,
    pub granule_id: u32,
    pub row_ordinal: u16,
    pub move_tid: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPointTailView {
    pub anchor: CSiftColDeltaAnchor,
    pub cd_entries: *const CSiftColDeltaDirEntry,
    pub cd_cov: *const CSiftCdCoverage,
    pub ncd_cov: u32,
    pub cd_cov_complete: bool,
}

use crate::r3_tbl2_ffi::pg_leaf::cd_exec::{
    cdp_inc_v2_neg as sift_r3_cdp_inc_v2_neg,
    cdp_load_dir_entries_try as sift_r3_cdp_load_dir_entries_try,
    cdp_note_build_run as sift_r3_cdp_note_build_run, cdp_note_matches as sift_r3_cdp_note_matches,
    cdp_read_data_try as sift_r3_cdp_read_data_try,
    cdp_read_dir_head_try as sift_r3_cdp_read_dir_head_try, cdp_rel_loc as sift_r3_cdp_rel_loc,
    cdp_tv_info as sift_r3_cdp_tv_info, cdp_visit_page_try as sift_r3_cdp_visit_page_try,
    cdp_work_mem_kb as sift_r3_cdp_work_mem_kb,
};

#[inline]
const fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

#[inline]
const fn tid_hash(tid: u64) -> u32 {
    fmix64(tid >> 16) as u32
}

#[inline]
fn row_hash(part_gen: u64, granule: u32, row: u16) -> u32 {
    fmix64(
        part_gen
            .wrapping_mul(SIFT_FIB64)
            .wrapping_add((u64::from(granule) << 16) | u64::from(row / 64)),
    ) as u32
}

#[inline]
fn answered(reverse: bool, collector: *mut c_void, target: &CSiftColDeltaTarget) -> bool {
    if !collector.is_null() {
        return false;
    }
    if reverse {
        target.part_gen != 0
    } else {
        target.tid != 0
    }
}

fn read_data(
    rel: *mut c_void,
    part_id: u32,
    ver: u64,
    blk: u32,
    depth: u32,
    page: &mut [u8],
) -> Result<PointCursor, sift_host::SiftError> {
    let mut page_gen = 0u64;
    let mut prev = INVALID_BLOCK_NUMBER;
    let mut left = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: host callback reads and validates delta data page inside `SIFT_HOST_TRY`.
        unsafe {
            sift_r3_cdp_read_data_try(
                rel,
                part_id,
                ver,
                blk,
                depth,
                page.as_mut_ptr().cast::<c_char>(),
                &mut page_gen,
                &mut prev,
                &mut left,
                eb,
            )
        }
    })?;
    Ok(PointCursor {
        page_gen,
        blk,
        prev,
        left,
    })
}

fn build_run(
    rel: *mut c_void,
    loc: RelFileLocator,
    part_id: u32,
    ver: u64,
    mut cur: PointCursor,
    key: RunKey,
    page: &mut [u8],
) -> Result<PointRun, sift_host::SiftError> {
    // SAFETY: records phase visit counter without longjmp.
    unsafe { sift_r3_cdp_note_build_run() };
    let stop = cur.left & cur.left.saturating_sub(1);
    // SAFETY: reads PG `work_mem`.
    let wm_bytes = unsafe { sift_r3_cdp_work_mem_kb() }.saturating_mul(1024);
    let limit = (wm_bytes / 4).min(1024 * 1024);
    let max_items = limit.saturating_sub(64) / core::mem::size_of::<Posting>();
    let mut items: Vec<Posting> = Vec::with_capacity(256);
    let mut run_next = cur;

    'outer: while cur.left > stop {
        crate::guard::host_try(|eb| {
            // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
            unsafe { sift_host_check_interrupts(eb) }
        })?;
        let start = items.len();
        let next = read_data(rel, part_id, ver, cur.prev, cur.left, page)?;
        let mut recs: *mut CPointRecInfo = ptr::null_mut();
        let mut n = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: extracts postings from `page` inside `SIFT_HOST_TRY`.
            unsafe {
                sift_rs_cdp_scan_page_postings(
                    page.as_ptr().cast::<c_char>(),
                    (&raw mut recs).cast(),
                    &mut n,
                    eb,
                )
            }
        })?;
        let mut last_row = 0u32;
        let mut last_tid = 0u32;
        let mut have_tid = false;
        let mut overflow = false;
        if !recs.is_null() && n > 0 {
            // SAFETY: `recs` has `n` elements.
            let slice = unsafe { core::slice::from_raw_parts(recs, n as usize) };
            for rec in slice {
                let rh = row_hash(rec.part_gen, rec.granule_id, rec.row_ordinal);
                let bh = tid_hash(rec.move_tid);
                let add_row = items.len() == start || rh != last_row;
                let add_tid = rec.move_tid != 0 && (!have_tid || bh != last_tid);
                if items.len() + usize::from(add_row) + usize::from(add_tid) > max_items {
                    items.truncate(start);
                    overflow = true;
                    break;
                }
                if add_row {
                    items.push(Posting {
                        hash: rh,
                        depth: cur.left,
                        blk: cur.prev,
                    });
                }
                if add_tid {
                    items.push(Posting {
                        hash: bh,
                        depth: cur.left,
                        blk: cur.prev,
                    });
                    have_tid = true;
                    last_tid = bh;
                }
                last_row = rh;
            }
            // SAFETY: frees host-allocated buffer.
            unsafe { crate::c_host::sift_host_free(recs.cast()) };
        }
        if overflow {
            break 'outer;
        }
        cur = next;
        run_next = cur;
        while cur.left > stop {
            let older_key = RunKey {
                loc,
                page_gen: cur.page_gen,
                blk: cur.blk,
                left: cur.left,
            };
            let merged = RUN_CACHE.with(|cell| {
                let mut cache = cell.borrow_mut();
                let part = cache.get(&older_key)?;
                if items.len() + part.items.len() > max_items {
                    return Some(None);
                }
                let taken = cache.remove(&older_key)?;
                Some(Some(taken))
            });
            match merged {
                None => break,
                Some(None) => break 'outer,
                Some(Some(part)) => {
                    items.extend_from_slice(&part.items);
                    cur = part.next;
                    run_next = cur;
                }
            }
        }
    }

    items.sort_unstable_by(|a, b| a.hash.cmp(&b.hash).then_with(|| b.depth.cmp(&a.depth)));
    let run = PointRun {
        next: run_next,
        items,
    };
    if !run.items.is_empty() {
        let max_bytes = sift_cache_scan_bytes();
        RUN_CACHE.with(|cell| cell.borrow_mut().insert(key, run.clone(), max_bytes));
    }
    Ok(run)
}

#[allow(clippy::too_many_arguments)]
fn match_run(
    rel: *mut c_void,
    part_id: u32,
    ver: u64,
    run: &PointRun,
    q_hash: u32,
    reverse: bool,
    target: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    collector: *mut c_void,
    page: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    // SAFETY: records phase visit counter without longjmp.
    unsafe { sift_r3_cdp_note_matches() };
    let mut lo = run.items.partition_point(|p| p.hash < q_hash);
    let mut last_blk = INVALID_BLOCK_NUMBER;
    while lo < run.items.len() && run.items[lo].hash == q_hash {
        // SAFETY: `target` is valid non-null pointer.
        if answered(reverse, collector, unsafe { &*target }) {
            break;
        }
        let item = run.items[lo];
        if item.blk != last_blk {
            crate::guard::host_try(|eb| {
                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                unsafe { sift_host_check_interrupts(eb) }
            })?;
            let _ = read_data(rel, part_id, ver, item.blk, item.depth, page)?;
            crate::guard::host_try(|eb| {
                // SAFETY: visits records on `page` inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_r3_cdp_visit_page_try(
                        page.as_ptr().cast::<c_char>(),
                        reverse,
                        target,
                        ops,
                        collector,
                        eb,
                    )
                }
            })?;
            last_blk = item.blk;
        }
        lo += 1;
    }
    Ok(())
}

/// Entrypoint for `sift_col_delta_index_pages`.
///
/// # Safety
/// `rel` and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_col_delta_index_pages(
    rel: *mut c_void,
    part_id: u32,
    head: u32,
    added: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if sift_cache_limit_bytes() == 0 {
            return Ok(());
        }
        // SAFETY: reads relation locator.
        let loc = unsafe { sift_r3_cdp_rel_loc(rel) };
        let mut page = vec![0u8; BLCKSZ];
        let mut cur = read_data(rel, part_id, 0, head, 0, &mut page)?;
        let stop = (cur.left as c_int - added).max(0) as u32;
        while cur.left > stop {
            let key = RunKey {
                loc,
                page_gen: cur.page_gen,
                blk: cur.blk,
                left: cur.left,
            };
            let cached = RUN_CACHE.with(|c| c.borrow_mut().get(&key).map(|r| r.next));
            let next = match cached {
                Some(n) => n,
                None => build_run(rel, loc, part_id, 0, cur, key, &mut page)?.next,
            };
            if next.left == cur.left {
                break;
            }
            cur = next;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_data_head`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_col_delta_data_head(
    rel: *mut c_void,
    part_id: u32,
    ver: u64,
    tv: *const c_void,
    blk_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: reads newest data block from tail view / directory head inside `SIFT_HOST_TRY`.
            unsafe { sift_r3_cdp_read_dir_head_try(rel, part_id, ver, tv, blk_out, eb) }
        })?;
        let _ = (
            sift_cddir_page_span as *const () as usize,
            core::mem::size_of::<CSiftColDeltaPageReader>(),
        );
        Ok(())
    })
}

/// Entrypoint for `sift_col_delta_point`.
///
/// # Safety
/// All pointers must match `sift_col_delta_point` ABI.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_col_delta_point(
    rel: *mut c_void,
    part_id: u32,
    tv: *const c_void,
    ver: u64,
    target_ptr: *mut CSiftColDeltaTarget,
    ops: *const c_void,
    collector: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut tvi = CPointTailView {
            anchor: CSiftColDeltaAnchor::default(),
            cd_entries: ptr::null(),
            cd_cov: ptr::null(),
            ncd_cov: 0,
            cd_cov_complete: false,
        };
        // SAFETY: extracts tail view fields.
        unsafe { sift_r3_cdp_tv_info(tv, &mut tvi) };
        // SAFETY: `target_ptr` is valid non-null pointer.
        let target = unsafe { *target_ptr };
        let reverse = target.part_gen == 0;
        // SAFETY: reads backend cache limit.
        let indexed = tvi.anchor.npages > SIFT_CDDIR_FLAT_PAGES && sift_cache_limit_bytes() > 0;
        let mut head_blk = INVALID_BLOCK_NUMBER;

        if !reverse
            && tvi.anchor.npages > 0
            && (!tvi.cd_entries.is_null() || (tvi.anchor.flags & SIFT_CDLA_INDEXED_DIR) != 0)
        {
            let mut ent = tvi.cd_entries;
            let mut cov = tvi.cd_cov;
            let mut ncov = tvi.ncd_cov;
            let mut cov_complete = tvi.cd_cov_complete;
            let mut owned_ent: *mut CSiftColDeltaDirEntry = ptr::null_mut();
            let mut owned_cov: *mut CSiftCdCoverage = ptr::null_mut();
            let nent = c_int::from(tvi.anchor.npages);
            let mut handled = false;

            if ent.is_null() {
                crate::guard::host_try(|eb| {
                    // SAFETY: loads directory entries and coverage inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_cdp_load_dir_entries_try(
                            rel,
                            part_id,
                            ver,
                            &tvi.anchor,
                            &mut owned_ent,
                            &mut owned_cov,
                            &mut ncov,
                            &mut cov_complete,
                            eb,
                        )
                    }
                })?;
                ent = owned_ent.cast_const();
                cov = owned_cov.cast_const();
            }
            struct OwnedGuard(*mut CSiftColDeltaDirEntry, *mut CSiftCdCoverage);
            impl Drop for OwnedGuard {
                fn drop(&mut self) {
                    // SAFETY: frees temporary PG allocations.
                    unsafe {
                        crate::c_host::sift_host_free(self.0.cast());
                        crate::c_host::sift_host_free(self.1.cast());
                    }
                }
            }
            let _og = OwnedGuard(owned_ent, owned_cov);

            // SAFETY: `nent >= 1` and `ent` has `nent` entries.
            head_blk = unsafe { (*ent.add((nent - 1) as usize)).blkno };
            if cov_complete {
                // SAFETY: tests sparse coverage bit for `(part_gen, granule_id)`.
                if !unsafe {
                    sift_cddir_cov_granule_dirty(cov, ncov, target.part_gen, target.granule_id)
                } {
                    // SAFETY: increments test counter.
                    unsafe { sift_r3_cdp_inc_v2_neg() };
                    handled = true;
                } else {
                    let prune = CSiftColDeltaPrune {
                        part_gen: target.part_gen,
                        by_granule: true,
                        granule_lo: target.granule_id,
                        granule_hi: target.granule_id,
                        attnum_bloom: if !collector.is_null() { 0 } else { 1 },
                    };
                    let mut wanted = vec![0u8; nent as usize];
                    // SAFETY: marks wanted pages from coverage.
                    unsafe {
                        let _ = sift_cddir_cov_mark_pages(
                            cov,
                            ncov,
                            target.part_gen,
                            true,
                            target.granule_id,
                            target.granule_id,
                            wanted.as_mut_ptr(),
                            nent,
                        );
                    }
                    let mut keep = 0;
                    for (i, w) in wanted.iter_mut().enumerate() {
                        // SAFETY: `ent` has `nent` entries.
                        if *w != 0 && unsafe { sift_cddir_entry_wanted(ent.add(i), &prune) } {
                            keep += 1;
                        } else {
                            *w = 0;
                        }
                    }
                    if keep == 0 {
                        // SAFETY: increments test counter.
                        unsafe { sift_r3_cdp_inc_v2_neg() };
                        handled = true;
                    } else if !indexed || keep <= c_int::from(SIFT_CDDIR_FLAT_PAGES) {
                        let mut page = vec![0u8; BLCKSZ];
                        for i in (0..nent).rev() {
                            // SAFETY: `target_ptr` is valid.
                            if answered(reverse, collector, unsafe { &*target_ptr }) {
                                break;
                            }
                            if wanted[i as usize] == 0 {
                                continue;
                            }
                            crate::guard::host_try(|eb| {
                                // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                                unsafe { sift_host_check_interrupts(eb) }
                            })?;
                            // SAFETY: `ent` has `nent` entries.
                            let blk = unsafe { (*ent.add(i as usize)).blkno };
                            let _ = read_data(rel, part_id, ver, blk, (i + 1) as u32, &mut page)?;
                            crate::guard::host_try(|eb| {
                                // SAFETY: visits page inside `SIFT_HOST_TRY`.
                                unsafe {
                                    sift_r3_cdp_visit_page_try(
                                        page.as_ptr().cast::<c_char>(),
                                        reverse,
                                        target_ptr,
                                        ops,
                                        collector,
                                        eb,
                                    )
                                }
                            })?;
                        }
                        handled = true;
                    }
                }
            }
            if handled {
                return Ok(());
            }
        }

        let q_hash = if reverse {
            tid_hash(target.tid)
        } else {
            row_hash(target.part_gen, target.granule_id, target.row_ordinal)
        };
        if head_blk == INVALID_BLOCK_NUMBER {
            crate::guard::host_try(|eb| {
                // SAFETY: reads data head block inside `SIFT_HOST_TRY`.
                unsafe { sift_r3_cdp_read_dir_head_try(rel, part_id, ver, tv, &mut head_blk, eb) }
            })?;
        }
        // SAFETY: reads relation locator.
        let loc = unsafe { sift_r3_cdp_rel_loc(rel) };
        let mut page = vec![0u8; BLCKSZ];
        let mut cur = read_data(
            rel,
            part_id,
            ver,
            head_blk,
            u32::from(tvi.anchor.npages),
            &mut page,
        )?;
        crate::guard::host_try(|eb| {
            // SAFETY: visits head page inside `SIFT_HOST_TRY`.
            unsafe {
                sift_r3_cdp_visit_page_try(
                    page.as_ptr().cast::<c_char>(),
                    reverse,
                    target_ptr,
                    ops,
                    collector,
                    eb,
                )
            }
        })?;
        while cur.left != 0 {
            // SAFETY: `target_ptr` is valid.
            if answered(reverse, collector, unsafe { &*target_ptr }) {
                break;
            }
            let next = if indexed {
                let key = RunKey {
                    loc,
                    page_gen: cur.page_gen,
                    blk: cur.blk,
                    left: cur.left,
                };
                let cached = RUN_CACHE.with(|c| c.borrow_mut().get(&key).cloned());
                let run = match cached {
                    Some(r) => r,
                    None => build_run(rel, loc, part_id, ver, cur, key, &mut page)?,
                };
                let n = run.next;
                match_run(
                    rel, part_id, ver, &run, q_hash, reverse, target_ptr, ops, collector, &mut page,
                )?;
                n
            } else {
                cur
            };
            if next.left == cur.left {
                crate::guard::host_try(|eb| {
                    // SAFETY: checks interrupts inside `SIFT_HOST_TRY`.
                    unsafe { sift_host_check_interrupts(eb) }
                })?;
                let n2 = read_data(rel, part_id, ver, cur.prev, cur.left, &mut page)?;
                crate::guard::host_try(|eb| {
                    // SAFETY: visits page inside `SIFT_HOST_TRY`.
                    unsafe {
                        sift_r3_cdp_visit_page_try(
                            page.as_ptr().cast::<c_char>(),
                            reverse,
                            target_ptr,
                            ops,
                            collector,
                            eb,
                        )
                    }
                })?;
                cur = n2;
            } else {
                cur = next;
            }
        }
        Ok(())
    })
}
