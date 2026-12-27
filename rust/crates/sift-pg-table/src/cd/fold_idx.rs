//! Thin C-ABI FFI shim for `src/table/f2/col_delta/fold_idx.c` and
//! `src/table/f2/col_delta/fold_place.c`.
//!
//! All fold bitsets, page blooms, patch counts, window sizing, and granule
//! digest finalization live in `#![forbid(unsafe_code)]`
//! `sift_table_f2::col_delta::fold_idx`.

use crate::types::SIFT_CDCOL_KIND_SHIFT;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_CELL_STR;
use sift_pg_base::abi::consts_shared::SIFT_CD_ATT_TID_REMAP;
use sift_pg_base::abi::consts_shared::SIFT_CDCOL_KIND_MASK;

use crate::host::sift_col_delta_recs_next;
use crate::host::{sift_col_delta_collector_set_cut, sift_col_delta_patches_all};
use crate::host::{sift_granule_state_digest_col_patch, sift_granule_state_digest_finish};
use crate::host_helpers::host_free;
use crate::types::{CSiftColDeltaCollector, CSiftColDeltaGranMap, CSiftColDeltaPatchIter};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::col_delta::SiftColDeltaEntryHdr;
use sift_f2_part::granule_state::GranuleColDigest;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch as FmPatch;
use sift_pg_base::c_host::sift_host_hash_bytes_ext;
use sift_table_f2::col_delta::watch_exec::{cd_cell_digest, cd_record_cut};
use sift_table_f2::col_delta::{FoldIdxState, FoldWinProbe, finalize_gran_col_digests};

use crate::common::{host_call, host_err, init_page_recs};
use crate::host::sift_col_delta_gran_map;
use crate::host::sift_rs_col_delta_part_map_take;
use sift_pg_base::abi::consts::{SIFT_CDCOL_IS_NULL, SIFT_CDENT_FLAG_LEAF_ADDR};
pub use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};

/// C-ABI layout matching `SiftColDeltaPatch` (`src/core/f2/col_delta/col_delta.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CPatchVal {
    pub i: i64,
    pub f: f64,
    pub s: *const c_char,
}

impl core::fmt::Debug for CPatchVal {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("CPatchVal(..)")
    }
}

const _: () = assert!(core::mem::size_of::<CSiftColDeltaPatch>() == 16);

/// Rust-owned backing state for `SiftColDeltaFoldIdx` (opaque to C callers).
#[derive(Debug)]
pub struct SiftRsFoldIdx {
    inner: FoldIdxState,
    pub wcx: *mut sift_abi::HostMemCtx,
    pub win_map: *mut c_void,
}

/// Computes the 64-bit cell digest payload for a column-delta patch.
///
/// # Safety
/// `p` must be a valid `SiftColDeltaPatch`; if string non-null, `p.val.s` must be readable for `p.vlen` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_delta_patch_bits(p: *const CSiftColDeltaPatch) -> i64 {
    // SAFETY: caller guarantees `p` is valid and `val.s` is readable for `vlen` bytes when string kind.
    unsafe {
        let Some(patch) = p.as_ref() else {
            return 0;
        };
        if (patch.flags & SIFT_CDCOL_IS_NULL) != 0 {
            return 0;
        }
        let kind = (patch.flags & SIFT_CDCOL_KIND_MASK) >> SIFT_CDCOL_KIND_SHIFT;
        if u32::from(kind) == SIFT_CELL_STR {
            sift_host_hash_bytes_ext(patch.val_bits as usize as *const u8, patch.vlen as usize, 0)
                as i64
        } else {
            patch.val_bits as i64
        }
    }
}

/// Allocates a new Rust-backed `SiftRsFoldIdx` handle.
///
/// # Safety
/// `gens` must have `ngens` readable `u64`s when `ngens > 0`; `wcx` is an opaque PG `MemoryContext`.
pub unsafe extern "C" fn sift_rs_fold_idx_new(
    gens: *const u64,
    ngens: c_int,
    npages: c_int,
    wcx: *mut sift_abi::HostMemCtx,
) -> *mut SiftRsFoldIdx {
    let ng = ngens.max(0) as usize;
    let np = npages.max(0) as usize;
    // SAFETY: caller guarantees `gens` has `ng` readable elements when non-null.
    let gen_slice = unsafe { opt_slice(gens, ng) };
    Box::into_raw(Box::new(SiftRsFoldIdx {
        inner: FoldIdxState::new(gen_slice, np),
        wcx,
        win_map: core::ptr::null_mut(),
    }))
}

/// Drops a `SiftRsFoldIdx` handle allocated by `sift_rs_fold_idx_new`.
///
/// # Safety
/// `ptr` must be null or returned by `sift_rs_fold_idx_new` and not yet dropped.
pub unsafe extern "C" fn sift_rs_fold_idx_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` was allocated with `Box::into_raw` in `sift_rs_fold_idx_new`.
        let _ = unsafe { Box::from_raw(ptr.cast::<SiftRsFoldIdx>()) };
    }
}

/// Records a folded delta record `(gen, page, seq, part_gen, granule_id, ncols)`.
///
/// # Safety
/// `x` must be a valid `SiftRsFoldIdx` handle.
pub unsafe extern "C" fn sift_rs_fold_idx_add(
    x: *mut SiftRsFoldIdx,
    gen_idx: c_int,
    page: c_int,
    seq: u32,
    part_gen: u64,
    granule_id: u32,
    ncols: u8,
) {
    // SAFETY: caller guarantees `x` is valid when non-null.
    if let Some(idx) = unsafe { x.as_mut() } {
        idx.inner.add(
            gen_idx as usize,
            page as usize,
            seq,
            part_gen,
            granule_id,
            ncols,
        );
    }
}

/// Returns true if part index `gen` has at least one folded delta record.
///
/// # Safety
/// `x` must be a valid `SiftRsFoldIdx` handle.
pub unsafe fn sift_col_delta_fold_idx_has_part(x: *const SiftRsFoldIdx, gen_idx: c_int) -> bool {
    // SAFETY: caller guarantees `x` is valid when non-null.
    unsafe { x.as_ref() }.is_some_and(|idx| idx.inner.has_part(gen_idx as usize))
}

/// Returns `ngranules[gen_idx]`, `npages`, and `gens[gen_idx]` for `x`.
///
/// # Safety
/// `x` must be valid; output pointers writable when non-null.
pub unsafe extern "C" fn sift_rs_fold_idx_info(
    x: *const SiftRsFoldIdx,
    gen_idx: c_int,
    ngranules_out: *mut u32,
    npages_out: *mut c_int,
    part_gen_out: *mut u64,
    wcx_out: *mut *mut c_void,
) {
    // SAFETY: caller guarantees `x` is valid and non-null output pointers are writable.
    unsafe {
        let Some(idx) = x.as_ref() else {
            return;
        };
        let g = gen_idx as usize;
        if !ngranules_out.is_null() {
            *ngranules_out = idx.inner.ngranules(g);
        }
        if !npages_out.is_null() {
            *npages_out = idx.inner.npages() as c_int;
        }
        if !part_gen_out.is_null() {
            *part_gen_out = idx.inner.part_gen(g);
        }
        if !wcx_out.is_null() {
            *wcx_out = idx.wcx.cast();
        }
    }
}

/// Checks if the current cached window covers `(gen, granule_id, tid_remap_only)`.
/// Returns: 0 = miss, 1 = hit (use `*win_map_out`), 2 = out of range or known empty (return NULL).
/// On miss, computes the new `[granule_id, *win_hi_out)` window bounds.
///
/// # Safety
/// `x` and output pointers must be valid.
pub unsafe extern "C" fn sift_rs_fold_idx_win_probe(
    x: *mut SiftRsFoldIdx,
    gen_idx: c_int,
    granule_id: u32,
    tid_remap_only: bool,
    win_hi_out: *mut u32,
    win_map_out: *mut *mut c_void,
) -> c_int {
    // SAFETY: caller guarantees `x` is valid and non-null output pointers are writable.
    unsafe {
        let Some(idx) = x.as_mut() else {
            return 2;
        };
        match idx
            .inner
            .win_probe(gen_idx, granule_id, tid_remap_only, idx.win_map.is_null())
        {
            FoldWinProbe::Empty => {
                if !idx.win_map.is_null()
                    && idx.inner.has_win
                    && idx.inner.win_gen == gen_idx
                    && granule_id >= idx.inner.win_lo
                    && granule_id < idx.inner.win_hi
                {
                    idx.win_map = core::ptr::null_mut();
                }
                2
            }
            FoldWinProbe::Hit => {
                if !win_map_out.is_null() {
                    *win_map_out = idx.win_map;
                }
                1
            }
            FoldWinProbe::Miss { win_hi } => {
                if !win_hi_out.is_null() {
                    *win_hi_out = win_hi;
                }
                0
            }
        }
    }
}

/// Installs or clears the cached window metadata on `x`.
///
/// # Safety
/// `x` must be valid.
pub unsafe extern "C" fn sift_rs_fold_idx_win_set(
    x: *mut SiftRsFoldIdx,
    has_win: bool,
    gen_idx: c_int,
    lo: u32,
    hi: u32,
    tid_only: bool,
    win_map: *mut c_void,
) {
    // SAFETY: caller guarantees `x` is valid when non-null.
    if let Some(idx) = unsafe { x.as_mut() } {
        idx.inner.win_set(has_win, gen_idx, lo, hi, tid_only);
        idx.win_map = win_map;
    }
}

#[inline]
fn next_patch_from_iter(it: &mut CSiftColDeltaPatchIter) -> Option<&FmPatch> {
    let n = it.n.max(0) as usize;
    if n == 0 {
        return None;
    }
    // SAFETY: `it.at[i]..it.end[i]` are valid patch pointers initialized by `sift_col_delta_patches_all`.
    unsafe {
        if n == 1 {
            if it.at[0] == it.end[0] {
                return None;
            }
            let p = &*it.at[0];
            it.at[0] = it.at[0].add(1);
            return Some(p);
        }
        let mut best: Option<(i16, u16, *const FmPatch)> = None;
        for i in 0..n {
            if it.at[i] != it.end[i] {
                let cur = &*it.at[i];
                let key = (cur.attnum, cur.row_ordinal);
                if best.is_none_or(|(ba, br, _)| key < (ba, br)) {
                    best = Some((key.0, key.1, it.at[i]));
                }
            }
        }
        let (ba, br, best_ptr) = best?;
        for i in 0..n {
            if it.at[i] != it.end[i] {
                let cur = &*it.at[i];
                if cur.attnum == ba && cur.row_ordinal == br {
                    it.at[i] = it.at[i].add(1);
                }
            }
        }
        Some(&*best_ptr)
    }
}

#[inline]
fn fm_patch_bits(p: &FmPatch) -> i64 {
    // SAFETY: `FmPatch` has identical C-ABI layout (16 bytes) to `CSiftColDeltaPatch`.
    unsafe { sift_col_delta_patch_bits(p as *const FmPatch) }
}

/// Callback reading fold page `page_idx` under `SIFT_HOST_TRY`.
pub type FoldPageReadTryFn = unsafe extern "C" fn(
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    page_idx: c_int,
    first_seq_out: *mut u32,
    nrec_out: *mut u32,
    pg_out: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Callback invoking `sift_col_delta_collect_record` under `SIFT_HOST_TRY`.
pub type FoldCollectRecTryFn = unsafe extern "C" fn(
    collector: *mut CSiftColDeltaCollector,
    rec: *const u8,
    hdr: *const SiftColDeltaEntryHdr,
    err: *mut SiftErrBuf,
) -> SiftStatus;

/// Collects all folded records for `(gen_idx, granule_id..win_hi)` into `collector`.
///
/// # Safety
/// All pointers must be valid per caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_fold_idx_gran_collect(
    x: *const SiftRsFoldIdx,
    gen_idx: c_int,
    granule_id: u32,
    win_hi: u32,
    npages: c_int,
    nrecords: u32,
    tid_remap_only: bool,
    collector: *mut CSiftColDeltaCollector,
    page_read_try: FoldPageReadTryFn,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    collect_rec_try: FoldCollectRecTryFn,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    {
        let _f = || {
            // SAFETY: `x` is valid when non-null.
            let Some(idx) = (unsafe { x.as_ref() }) else {
                return Ok(());
            };
            let g = gen_idx as usize;
            let limit = (npages.max(0) as usize).min(idx.inner.npages());
            let part_gen = idx.inner.part_gen(g);
            for i in 0..limit {
                if !idx.inner.page_hits(g, i, granule_id, win_hi) {
                    continue;
                }
                let (mut first_seq, mut nrec, mut pg): (u32, u32, *const c_char) =
                    (0, 0, ptr::null());
                // SAFETY: `page_read_try` wraps `page_fn` in `SIFT_HOST_TRY`.
                host_call(|eb| unsafe {
                    page_read_try(
                        page_fn,
                        page_ctx,
                        i as c_int,
                        &mut first_seq,
                        &mut nrec,
                        &mut pg,
                        eb,
                    )
                })?;
                let first_ptr = pg.cast::<u8>();
                // SAFETY: `pg` points to a valid 8192-byte column-delta page.
                let (page_bytes, mut recs) = unsafe { init_page_recs(pg, false) };
                let mut left = nrec;
                let mut rec_ptr = ptr::null();
                let mut h = SiftColDeltaEntryHdr::default();
                // SAFETY: iterates validated page records via `sift_col_delta_recs_next`.
                while left > 0
                    && unsafe { sift_col_delta_recs_next(&mut recs, &mut rec_ptr, &mut h) }
                {
                    let seq = first_seq;
                    first_seq = first_seq.wrapping_add(1);
                    left -= 1;
                    if seq >= nrecords {
                        break;
                    }
                    if idx.inner.bit_test(seq)
                        && h.part_gen == part_gen
                        && h.granule_id >= granule_id
                        && h.granule_id < win_hi
                        && (!tid_remap_only || (h.flags & SIFT_CDENT_FLAG_LEAF_ADDR) != 0)
                    {
                        let end_off = (recs.p as usize).saturating_sub(first_ptr as usize);
                        let cut = cd_record_cut(page_bytes, end_off);
                        // SAFETY: sets collector cut and collects record under `SIFT_HOST_TRY`.
                        host_call(|eb| unsafe {
                            sift_col_delta_collector_set_cut(collector, cut);
                            collect_rec_try(collector, rec_ptr, &h, eb)
                        })?;
                    }
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}

/// Accumulates the part cell digest across one granule map (`sift_col_delta_fold_idx_part_digest`).
///
/// # Safety
/// `gm` must be null or a valid `CSiftColDeltaGranMap`.
pub unsafe extern "C" fn sift_rs_fold_idx_gran_digest(
    granule_id: u32,
    gm: *const CSiftColDeltaGranMap,
) -> u64 {
    if gm.is_null() {
        return 0;
    }
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    // SAFETY: `gm` is valid and `it` is writable.
    unsafe { sift_col_delta_patches_all(&mut it, gm) };
    let mut digest = 0u64;
    while let Some(p) = next_patch_from_iter(&mut it) {
        if p.attnum != SIFT_CD_ATT_TID_REMAP {
            digest = digest.wrapping_add(cd_cell_digest(
                granule_id,
                p.row_ordinal,
                p.attnum,
                p.flags,
                fm_patch_bits(p),
            ));
        }
    }
    digest
}

/// Computes `(delta_cut, hash_lo, hash_hi, cols_out, ncols_out)` from `gm`
/// (`sift_col_delta_fold_idx_gran_state` in `pg_bridge.c`).
///
/// # Safety
/// `gm` may be null; output pointers must be valid when non-null.
pub unsafe extern "C" fn sift_rs_fold_idx_gran_state_from_gm(
    gm: *const CSiftColDeltaGranMap,
    delta_cut: *mut u64,
    hash_lo: *mut u64,
    hash_hi: *mut u64,
    cols_out: *mut *mut GranuleColDigest,
    ncols_out: *mut u32,
) -> bool {
    // SAFETY: initializes output pointers and inspects `gm` when non-null.
    unsafe {
        *delta_cut = 0;
        *hash_lo = 0;
        *hash_hi = 0;
        if !cols_out.is_null() {
            *cols_out = ptr::null_mut();
        }
        if !ncols_out.is_null() {
            *ncols_out = 0;
        }
        let Some(gm_ref) = gm.as_ref() else {
            return false;
        };
        let mut it = CSiftColDeltaPatchIter {
            n: 0,
            at: [ptr::null(); 4],
            end: [ptr::null(); 4],
        };
        sift_col_delta_patches_all(&mut it, gm);
        let mut cols = ptr::null_mut();
        let mut ncols = 0u32;
        let mut cap = 0u32;
        let mut any = false;
        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP {
                continue;
            }
            any = true;
            sift_granule_state_digest_col_patch(
                &mut cols,
                &mut ncols,
                &mut cap,
                p as *const FmPatch,
            );
        }
        if !any {
            if !cols.is_null() {
                host_free(cols);
            }
            return false;
        }
        let col_slice = opt_slice_mut(cols, ncols as usize);
        let (h0, h1) = finalize_gran_col_digests(
            col_slice,
            |c| {
                sift_granule_state_digest_finish(true, &mut c.hash_lo, &mut c.hash_hi);
                (c.hash_lo, c.hash_hi)
            },
            |c| c.attnum,
        );
        *delta_cut = gm_ref.delta_cut;
        *hash_lo = h0;
        *hash_hi = h1;
        if !cols_out.is_null() && !ncols_out.is_null() {
            *cols_out = cols;
            *ncols_out = ncols;
        } else if !cols.is_null() {
            host_free(cols);
        }
        true
    }
}

/// Applies all `SIFT_CD_ATT_TID_REMAP` patches from `gm` onto `tids[0..n]` (`fo_row_tids`).
///
/// # Safety
/// `gm` may be null; `tids` must have `n` writable `u64` elements.
pub unsafe fn sift_rs_fold_apply_row_tids(gm: *const CSiftColDeltaGranMap, tids: *mut u64, n: u32) {
    if gm.is_null() || tids.is_null() || n == 0 {
        return;
    }
    let mut it = CSiftColDeltaPatchIter {
        n: 0,
        at: [ptr::null(); 4],
        end: [ptr::null(); 4],
    };
    // SAFETY: `gm` is valid and `tids` has `n` writable `u64`s.
    unsafe {
        sift_col_delta_patches_all(&mut it, gm);
        let dst = opt_slice_mut(tids, n as usize);
        while let Some(p) = next_patch_from_iter(&mut it) {
            if p.attnum == SIFT_CD_ATT_TID_REMAP && usize::from(p.row_ordinal) < dst.len() {
                dst[usize::from(p.row_ordinal)] = p.val_bits;
            }
        }
    }
}

/// Builds the fold window part map inside the active `wcx` memory context using
/// `sift_rs_col_delta_collector_new`, `sift_rs_fold_idx_gran_collect`,
/// `sift_rs_col_delta_part_map_take`, and `sift_col_delta_collector_free`.
///
/// # Safety
/// All pointers must be valid per C caller contract.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_fold_idx_gran_build(
    x: *mut SiftRsFoldIdx,
    gen_idx: c_int,
    granule_id: u32,
    win_hi: u32,
    npages: c_int,
    nrecords: u32,
    tid_remap_only: bool,
    page_read_try: FoldPageReadTryFn,
    page_fn: *mut c_void,
    page_ctx: *mut c_void,
    collect_rec_try: FoldCollectRecTryFn,
    gm_out: *mut *const CSiftColDeltaGranMap,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    use crate::host::{sift_col_delta_collector_free, sift_rs_col_delta_collector_new};

    {
        let _f = || {
            // SAFETY: `x` is valid; `CurrentMemoryContext` is already switched to `wcx`.
            unsafe {
                *gm_out = ptr::null();
                let Some(idx) = x.as_mut() else {
                    return Ok(());
                };
                let part_gen = idx.inner.part_gen(gen_idx as usize);
                let mut c = ptr::null_mut();
                let mut eb = SiftErrBuf::zeroed();
                host_call(|eb| {
                    sift_pg_base::guard::run_ffi(eb, || sift_rs_col_delta_collector_new(&mut c))
                })?;
                let st2 = sift_rs_fold_idx_gran_collect(
                    x,
                    gen_idx,
                    granule_id,
                    win_hi,
                    npages,
                    nrecords,
                    tid_remap_only,
                    c,
                    page_read_try,
                    page_fn,
                    page_ctx,
                    collect_rec_try,
                    &mut eb,
                );
                if st2 != SiftStatus::Ok {
                    sift_col_delta_collector_free(c);
                    return Err(host_err(st2, &eb));
                }
                let mut win_map = ptr::null_mut();
                let st3 = sift_pg_base::guard::run_ffi(&mut eb, || {
                    sift_rs_col_delta_part_map_take(c, part_gen, win_hi, &mut win_map)
                });
                sift_col_delta_collector_free(c);
                if st3 != SiftStatus::Ok {
                    return Err(host_err(st3, &eb));
                }
                idx.inner
                    .win_set(true, gen_idx, granule_id, win_hi, tid_remap_only);
                idx.win_map = win_map.cast::<c_void>();
                if !win_map.is_null() {
                    *gm_out = sift_col_delta_gran_map(win_map, granule_id);
                }
            }
            Ok(())
        };
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
