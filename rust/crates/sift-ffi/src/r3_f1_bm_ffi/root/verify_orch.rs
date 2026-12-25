//! Rust verification orchestration replacing `check_wide`, `entity_hash`, `collect_batch`,
//! `heap_window`, `step_part_bounds`, `step_segment`, `step_duplicates`, and `step_scope`
//! from `src/col/f1/pg_hooks_v.c`.

use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::col::{SIFT_COLS_STR, SIFT_COLT_INTERVAL};
use sift_abi::format::{SIFT_BOUND_COMPS, SIFT_SEG_IMMUTABLE};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip2_f1::batch_copy::sift_cbatch_row;
use crate::flip2_f1::wide::sift_col_numimg_valid;
use crate::flip7_core_root::range::{SiftBound, sift_bound_cmp, sift_bound_unpack};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::{
    sift_cpg_lock_page, sift_cpg_unlock_page, sift_host_pg_mcxt_reset,
};
use crate::r3_f1_bm_ffi::abi::SIFT_SCOPE_MAX;
use crate::r3_f1_bm_ffi::root::verify::{
    RowHashC, sift_rs_vfy_row_hash, sift_rs_vfy_scope_leaf_of, sift_rs_vfy_scope_same,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::maint_ffi::sift_rs_cseg_decode_unit;
use crate::r3_f1_bm_ffi::seg::maint_verify::sift_rs_cseg_verify;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{
    sift_rs_cseg_close, sift_rs_cseg_live_rows, sift_rs_cseg_open,
};
use crate::r3_f1_ws_ffi::wbuf::batches::sift_rs_cwbuf_batches;
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_verify;

const SIFT_SEG_TOMB: u8 = 4;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_SEG_KEYED: u16 = 0x0800;
const SIFT_COL_FORMAT_KEYED: u8 = 17;
const SIFT_COL_MAX_COLS: usize = 128;
const SIFT_COL_MAX_LANES: usize = 3;
const SIFT_NIMG_DSCALE_MAX: i64 = 16383;

unsafe fn decode_unit_full(
    seg: *mut SiftColSegmentC,
    u: u32,
    batch: *mut SiftColBatchC,
) -> Result<(), SiftError> {
    host_try(|eb| unsafe {
        sift_rs_cseg_decode_unit(seg, u, batch, ptr::null(), ptr::null(), ptr::null_mut(), eb)
    })
}
const SIFT_MAINT_LOCK_BLKNO: u32 = 0;
const SHARE_LOCK: c_int = 5;

/// C-ABI mirror of `SiftDirPart` (`src/core/f1/dirchain/dirchain.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDirPartC {
    pub lineage: u64,
    pub first: u32,
    pub n: u32,
    pub lo: [u8; 40],
}

/// Callback table provided by thin PG tuplesort/shape/interval leaf helpers in `f1_pg_hooks_v.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct VfyHostCbs {
    pub put_key:
        unsafe extern "C" fn(cv: *mut c_void, key: u64, err: *mut SiftErrBuf) -> SiftStatus,
    pub put_row: unsafe extern "C" fn(
        cv: *mut c_void,
        rh: *const RowHashC,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub next_row: unsafe extern "C" fn(
        cv: *mut c_void,
        rh: *mut RowHashC,
        more: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub check_shape_wide: unsafe extern "C" fn(
        index: *mut c_void,
        def: *const SiftColDef,
        row: *const SiftColRowC,
        col: c_int,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub check_interval_wide: unsafe extern "C" fn(hi: i64, lo: i64, months: i64, ok_out: *mut bool),
    pub rows_within: unsafe extern "C" fn(
        seg: *mut SiftColSegmentC,
        lo: *const SiftBound,
        hi: *const SiftBound,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    pub def_arrlen_head: unsafe extern "C" fn(def: *const SiftColDef) -> bool,
    pub def_is_shape: unsafe extern "C" fn(def: *const SiftColDef) -> bool,
}

fn corrupt(msg: String) -> SiftError {
    SiftError::CorruptIndex {
        msg,
        detail: String::new(),
    }
}

fn scope_partial(scope_cols: *const *const bool, s: usize, ncols: usize) -> bool {
    // SAFETY: `scope_cols[s]` holds `ncols` booleans.
    let cols = unsafe { *scope_cols.add(s) };
    for c in 0..ncols {
        // SAFETY: `c < ncols`.
        if !unsafe { *cols.add(c) } {
            return true;
        }
    }
    false
}

fn entity_hash(
    sc: *const SiftColSchema,
    nscope: usize,
    scope_cols: *const *const bool,
    row: *const SiftColRowC,
    key: u64,
) -> RowHashC {
    let mut rh = RowHashC::default();
    // SAFETY: computes entity row hash in Rust.
    unsafe { sift_rs_vfy_row_hash(sc, row.cast(), key, ptr::null(), &mut rh) };
    // SAFETY: reads schema column count.
    let ncols = unsafe { (*sc).ncols as usize };
    for s in 0..nscope.min(SIFT_SCOPE_MAX) {
        if scope_partial(scope_cols, s, ncols) {
            let mut k = RowHashC::default();
            // SAFETY: computes partial scope row hash in Rust.
            unsafe { sift_rs_vfy_row_hash(sc, row.cast(), key, *scope_cols.add(s), &mut k) };
            rh.khash[s] = k.hash;
            rh.krest[s] = k.rest;
            if k.strovf {
                rh.kovf |= 1u8 << s;
            }
        }
    }
    rh
}

fn check_wide(
    index: *mut c_void,
    sc: *const SiftColSchema,
    row: *const SiftColRowC,
    cbs: &VfyHostCbs,
) -> Result<(), SiftError> {
    // SAFETY: reads `sc->ncols`.
    let ncols = unsafe { (*sc).ncols as usize };
    for c in 0..ncols {
        // SAFETY: reads `sc->cols[c]` and `row->val[c]`.
        let (def, v) = unsafe { (&*(*sc).cols.add(c), &*(*row).val.add(c)) };
        let lanes = def.lanes as usize;
        if lanes < 2 || unsafe { (cbs.def_arrlen_head)(def) } {
            continue;
        }
        if unsafe { (cbs.def_is_shape)(def) } {
            host_try(|eb| unsafe { (cbs.check_shape_wide)(index, def, row, c as c_int, eb) })?;
            continue;
        }
        for k in 1..lanes.min(SIFT_COL_MAX_LANES) {
            // SAFETY: `c + k < ncols`.
            let lk = unsafe { &*(*row).val.add(c + k) };
            if lk.isnull != v.isnull || lk.overflow != v.overflow {
                return Err(corrupt(format!(
                    "The lanes of leaf {c} disagree on whether a value is NULL."
                )));
            }
        }
        if v.isnull {
            continue;
        }
        if def.store == SIFT_COLS_STR {
            // SAFETY: checks canonical numeric image and display scale range.
            let valid = unsafe { sift_col_numimg_valid(v.v as *const u8, v.len) };
            if !valid {
                return Err(corrupt(format!(
                    "Leaf {c} holds a numeric image that is not canonical."
                )));
            }
            let dscale = unsafe { (*(*row).val.add(c + 1)).v as i64 };
            if !(0..=SIFT_NIMG_DSCALE_MAX).contains(&dscale) {
                return Err(corrupt(format!(
                    "Leaf {c} holds a display scale of {dscale}."
                )));
            }
        } else if def.col_type == SIFT_COLT_INTERVAL {
            let mut ok = false;
            // SAFETY: checks interval lane consistency via host helper.
            unsafe {
                (cbs.check_interval_wide)(
                    v.v as i64,
                    (*(*row).val.add(c + 1)).v as i64,
                    (*(*row).val.add(c + 2)).v as i64,
                    &mut ok,
                );
            }
            if !ok {
                return Err(corrupt(format!(
                    "Leaf {c} holds an interval whose total is not that of its month, day and time."
                )));
            }
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn collect_batch(
    cv: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    nscope: usize,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    b: *const SiftColBatchC,
    scope: bool,
    hashes: bool,
    nscope_out: &mut u64,
    cbs: &VfyHostCbs,
) -> Result<(), SiftError> {
    // SAFETY: reads `sc->ncols` and `b->nrows`.
    let (ncols, nrows) = unsafe { ((*sc).ncols as usize, (*b).nrows) };
    let mut nulls = [ptr::null::<u64>(); SIFT_COL_MAX_COLS];
    if scope {
        for (c, slot) in nulls.iter_mut().enumerate().take(ncols) {
            // SAFETY: `(*b).col` has `ncols` columns.
            *slot = unsafe { (*(*b).col.add(c)).nulls };
        }
    }
    let mut row = MaybeUninit::<SiftColRowC>::zeroed();
    for r in 0..nrows {
        // SAFETY: extracts row `r` from batch `b`.
        unsafe { sift_cbatch_row(b, r, row.as_mut_ptr()) };
        check_wide(index, sc, row.as_ptr(), cbs)?;
        // SAFETY: reads key for row `r`.
        let key = unsafe { *(*b).keys.add(r as usize) };
        if !scope {
            host_try(|eb| unsafe { (cbs.put_key)(cv, key, eb) })?;
            if !hashes {
                continue;
            }
            let rh = entity_hash(sc, nscope, scope_cols, row.as_ptr(), key);
            host_try(|eb| unsafe { (cbs.put_row)(cv, &rh, eb) })?;
        } else {
            // SAFETY: finds unique scope leaf for row `r`.
            let leaf = unsafe { sift_rs_vfy_scope_leaf_of(sc, nulls.as_ptr(), r) };
            let blk = (key >> 16) as u32;
            let off = (key & 0xffff) as u32;
            if leaf == -2 {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) of a scope segment holds the keys of two scopes."
                )));
            }
            if leaf < 0 {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) of a scope segment holds no scope key."
                )));
            }
            let mut s = 0usize;
            // SAFETY: locates scope index `s` matching `leaf`.
            while s < nscope && unsafe { *scope_leaf.add(s) } != leaf {
                s += 1;
            }
            let mut rh = RowHashC::default();
            // SAFETY: hashes scope row and reads scope key.
            unsafe {
                sift_rs_vfy_row_hash(sc, row.as_ptr().cast(), key, *scope_cols.add(s), &mut rh);
                rh.sleaf = leaf;
                rh.skey = *(*(*b).col.add(leaf as usize)).key.add(r as usize);
            }
            host_try(|eb| unsafe { (cbs.put_row)(cv, &rh, eb) })?;
            *nscope_out += 1;
        }
    }
    Ok(())
}

/// Rust implementation of `step_part_bounds`.
///
/// # Safety
/// `parts[..nparts]` and `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_vfy_step_part_bounds(
    parts: *const SiftDirPartC,
    nparts: c_int,
    ncut: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut prev = MaybeUninit::<SiftBound>::zeroed();
        let mut lo = MaybeUninit::<SiftBound>::zeroed();
        let cmp_lim = if ncut > (SIFT_BOUND_COMPS as c_int) {
            1
        } else {
            0
        };
        for k in 0..(nparts.max(0) as usize) {
            // SAFETY: `k < nparts`.
            let p = unsafe { &*parts.add(k) };
            if !unsafe { sift_bound_unpack(p.lo.as_ptr(), lo.as_mut_ptr()) } {
                return Err(corrupt(format!(
                    "The lower bound of the partition {} is no bound.",
                    p.lineage
                )));
            }
            if k > 0 && unsafe { sift_bound_cmp(prev.as_ptr(), lo.as_ptr()) } >= cmp_lim {
                return Err(corrupt(format!(
                    "The bounds of partitions {} and {k} do not ascend.",
                    k - 1
                )));
            }
            // SAFETY: `lo` initialized by `sift_bound_unpack`.
            prev.write(unsafe { lo.assume_init() });
        }
        Ok(())
    })
}

/// Rust implementation of `step_segment`.
///
/// # Safety
/// All pointers must be valid per C-ABI contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_vfy_step_segment(
    cv: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    nscope: c_int,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    segcx: *mut HostMemCtx,
    batch: *mut SiftColBatchC,
    e: *const SiftSegEntry,
    seg_at: c_int,
    parts: *const SiftDirPartC,
    nparts: c_int,
    hashes: bool,
    ndocs_io: *mut u64,
    nscope_io: *mut u64,
    cbs: *const VfyHostCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads entry and callbacks.
        let (ent, cb) = unsafe { (&*e, &*cbs) };
        host_try(|eb| unsafe { sift_cpg_lock_page(index, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK, eb) })?;
        let res = (|| -> Result<(), SiftError> {
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(segcx, eb) })?;
            let mut nscope_cnt = unsafe { *nscope_io };
            if ent.kind == SIFT_SEG_IMMUTABLE {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, e, segcx, &mut seg, eb) })?;
                let step = (|| -> Result<(), SiftError> {
                    let mut live = 0u64;
                    let mut live_rows = 0u64;
                    host_try(|eb| unsafe { sift_rs_cseg_verify(seg, &mut live, eb) })?;
                    host_try(|eb| unsafe { sift_rs_cseg_live_rows(seg, &mut live_rows, eb) })?;
                    if live != live_rows {
                        return Err(corrupt(format!(
                            "Segment {} holds {live} live rows, its liveness says {live_rows}.",
                            ent.seg_gen
                        )));
                    }
                    let is_sc = (ent.flags & SIFT_SEG_SCOPE) != 0;
                    let is_keyed =
                        (ent.flags & SIFT_SEG_KEYED) != 0 || ent.format == SIFT_COL_FORMAT_KEYED;
                    if is_sc && !is_keyed {
                        return Err(corrupt(format!(
                            "Scope segment {} is not cut by key.",
                            ent.seg_gen
                        )));
                    }
                    if !is_sc {
                        // SAFETY: `ndocs_io` is writable.
                        unsafe { *ndocs_io += ent.ndocs };
                    }
                    for k in 0..(nparts.max(0) as usize) {
                        // SAFETY: `k < nparts`.
                        let p = unsafe { &*parts.add(k) };
                        if seg_at < p.first as c_int || seg_at >= (p.first + p.n) as c_int {
                            continue;
                        }
                        let mut lo = MaybeUninit::<SiftBound>::zeroed();
                        let mut nxt = MaybeUninit::<SiftBound>::zeroed();
                        let has_nxt = k + 1 < nparts as usize;
                        let lo_ok = unsafe { sift_bound_unpack(p.lo.as_ptr(), lo.as_mut_ptr()) };
                        let nxt_ok = !has_nxt
                            || unsafe {
                                sift_bound_unpack((*parts.add(k + 1)).lo.as_ptr(), nxt.as_mut_ptr())
                            };
                        if !lo_ok || !nxt_ok {
                            return Err(corrupt(format!(
                                "The lower bound of the partition {} is no bound.",
                                p.lineage
                            )));
                        }
                        let mut within = false;
                        host_try(|eb| unsafe {
                            (cb.rows_within)(
                                seg,
                                lo.as_ptr(),
                                if has_nxt { nxt.as_ptr() } else { ptr::null() },
                                &mut within,
                                eb,
                            )
                        })?;
                        if !within {
                            return Err(corrupt(format!(
                                "Segment {} holds rows outside its partition {} of the key.",
                                ent.seg_gen, p.lineage
                            )));
                        }
                        break;
                    }
                    // SAFETY: reads `seg->nsb`.
                    let nsb = unsafe { (*seg).nsb };
                    for u in 0..nsb {
                        unsafe { decode_unit_full(seg, u, batch)? };
                        collect_batch(
                            cv,
                            index,
                            sc,
                            nscope.max(0) as usize,
                            scope_leaf,
                            scope_cols,
                            batch,
                            is_sc,
                            hashes,
                            &mut nscope_cnt,
                            cb,
                        )?;
                    }
                    Ok(())
                })();
                let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
                step?;
                cl?;
            } else if ent.kind != SIFT_SEG_TOMB {
                let mut verified = 0u64;
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_verify(index, e.cast(), sc, &mut verified, eb)
                })?;
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_batches(
                        index,
                        e.cast(),
                        sc,
                        segcx,
                        &mut n,
                        ptr::null_mut(),
                        &mut bs,
                        eb,
                    )
                })?;
                for j in 0..(n.max(0) as usize) {
                    // SAFETY: `j < n`.
                    let bj = unsafe { *bs.add(j) };
                    collect_batch(
                        cv,
                        index,
                        sc,
                        nscope.max(0) as usize,
                        scope_leaf,
                        scope_cols,
                        bj,
                        false,
                        hashes,
                        &mut nscope_cnt,
                        cb,
                    )?;
                }
            }
            // SAFETY: updates `nscope_io`.
            unsafe { *nscope_io = nscope_cnt };
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(segcx, eb) })
        })();
        // SAFETY: always releases share lock on maintenance page.
        unsafe { sift_cpg_unlock_page(index, SIFT_MAINT_LOCK_BLKNO, SHARE_LOCK) };
        res
    })
}

/// Rust implementation of `step_scope` (verifies sorted entity/scope `RowHash` stream).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_vfy_step_scope(
    cv: *mut c_void,
    sc: *const SiftColSchema,
    nscope: c_int,
    scope_leaf: *const c_int,
    scope_cols: *const *const bool,
    cbs: *const VfyHostCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `cbs` and `sc->ncols`.
        let (cb, ncols, ns) = unsafe { (&*cbs, (*sc).ncols as usize, nscope.max(0) as usize) };
        let mut e = RowHashC::default();
        let mut prev = RowHashC::default();
        loop {
            let mut s = RowHashC::default();
            let mut more = false;
            host_try(|eb| unsafe { (cb.next_row)(cv, &mut s, &mut more, eb) })?;
            if !more {
                break;
            }
            if s.sleaf < 0 {
                e = s;
                continue;
            }
            let blk = (s.key >> 16) as u32;
            let off = (s.key & 0xffff) as u32;
            if prev.sleaf >= 0 && prev.key == s.key && prev.sleaf == s.sleaf && prev.skey == s.skey
            {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) is live twice in the scope segments under the scope key {}.",
                    s.skey
                )));
            }
            if e.sleaf >= 0 || e.key != s.key {
                return Err(corrupt(format!(
                    "Row ({blk},{off}) of the scope segments is not in the segments of the entities."
                )));
            }
            let mut so = 0usize;
            while so < ns && unsafe { *scope_leaf.add(so) } != s.sleaf {
                so += 1;
            }
            let partial = scope_partial(scope_cols, so, ncols);
            // SAFETY: compares entity and scope row hashes.
            if !unsafe { sift_rs_vfy_scope_same(&e, &s, so as c_int, partial) } {
                return Err(corrupt(format!(
                    "The values of row ({blk},{off}) in the scope segments differ from those of the segments of the entities."
                )));
            }
            prev = s;
        }
        Ok(())
    })
}

/// Rust implementation of `step_duplicates` re-scan pass.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_vfy_collect_all_keys(
    cv: *mut c_void,
    index: *mut c_void,
    sc: *const SiftColSchema,
    segcx: *mut HostMemCtx,
    batch: *mut SiftColBatchC,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    cbs: *const VfyHostCbs,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads callbacks.
        let cb = unsafe { &*cbs };
        for i in 0..(nsegs.max(0) as usize) {
            // SAFETY: `i < nsegs`.
            let e = unsafe { &*segs.add(i) };
            if e.kind == SIFT_SEG_TOMB || (e.flags & SIFT_SEG_SCOPE) != 0 {
                continue;
            }
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(segcx, eb) })?;
            if e.kind == SIFT_SEG_IMMUTABLE {
                unsafe {
                    crate::r3_f1_bm_ffi::seg::with_open_seg(index, e, segcx, |seg| {
                        let nsb = (*seg).nsb;
                        for u in 0..nsb {
                            decode_unit_full(seg, u, batch)?;
                            let nrows = (*batch).nrows as usize;
                            for r in 0..nrows {
                                let k = *(*batch).keys.add(r);
                                host_try(|eb| (cb.put_key)(cv, k, eb))?;
                            }
                        }
                        Ok(())
                    })?;
                }
            } else {
                let mut n: c_int = 0;
                let mut bs = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_cwbuf_batches(
                        index,
                        e as *const _ as *const _,
                        sc,
                        segcx,
                        &mut n,
                        ptr::null_mut(),
                        &mut bs,
                        eb,
                    )
                })?;
                for j in 0..(n.max(0) as usize) {
                    let bj = unsafe { *bs.add(j) };
                    let nrows = unsafe { (*bj).nrows as usize };
                    for r in 0..nrows {
                        let k = unsafe { *(*bj).keys.add(r) };
                        host_try(|eb| unsafe { (cb.put_key)(cv, k, eb) })?;
                    }
                }
            }
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(segcx, eb) })?;
        }
        Ok(())
    })
}
