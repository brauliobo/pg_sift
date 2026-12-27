//! Rust verification driver replacing `ColVerify`, `step_*`, `heap_cb`, and `VfyHostCbs`

use crate::abi::pg_req::{
    RootArgument, RootDirectory, RootMemory, RootOpen, RootOptions, RootOwner, RootStats,
    RootVerify,
};
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg_leaf;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::bm::{SIFT_COL_MAX_COLS, SIFT_SCOPE_MAX};

use crate::bm25::SiftSegEntry;
use crate::core::SiftColBatchC;
use crate::core::batch::SiftColRowC;
use crate::root::pg_callbacks::{
    ACCESS_SHARE_LOCK, dir_read_snap, mcxt_create, mcxt_reset, pg_corrupt,
};
use crate::root::verify::{RowHashC, vfy_row_hash_impl};
use crate::root::verify_orch::{
    SiftDirPartC, VfyHostCbs, vfy_collect_all_keys_impl, vfy_step_part_bounds_impl,
    vfy_step_scope_impl, vfy_step_segment_impl,
};
use crate::seg::SiftColSegmentC;
use crate::table::col::api::{SiftColDef, SiftColSchema};
use crate::table::col::dict::SiftColValueC;
use crate::track::tid_to_key;
use sift_pg_core::sys::root::range::SiftBound;

use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::scan::SIFT_COL_META_FLAG;
use sift_pg_core::sys::root::col::abi::SIFT_COL_MAX_LANES;

struct ColVerifyRs {
    owner: *mut c_void,
    index: *mut HostRel,
    rel: *mut HostRel,
    schema: *const SiftColSchema,
    nscope: c_int,
    ncut: c_int,
    scope_leaf: *const c_int,
    scope_cols: *const bool,
    segcx: *mut HostMemCtx,
    batch: *mut SiftColBatchC,
    parts: *mut SiftDirPartC,
    nparts: c_int,
    keys: *mut c_void,
    rows: *mut c_void,
    put: *mut c_void,
    get: *mut c_void,
    img: *mut c_void,
    nscope_rows: u64,
    ndocs: u64,
    hashes: bool,
    scoped: bool,
    heapallindexed: bool,
    sorted: bool,
}

struct HeapCheckRs {
    cv: *mut ColVerifyRs,
    tmp: *mut HostMemCtx,
    winblk: u32,
    win: Vec<RowHashC>,
    ahead: RowHashC,
    have_ahead: bool,
    eof: bool,
    checked: i64,
}

struct ShellInfo {
    cv: *mut ColVerifyRs,
    snap: *mut sift_abi::HostSnap,
    seg: *const SiftSegEntry,
    cxt: *mut HostMemCtx,
    snapshot: *mut sift_abi::HostSnap,
    owner: *mut c_void,
}

unsafe fn read_shell(sh: *mut c_void) -> Result<ShellInfo, SiftError> {
    let mut r = pg_leaf!(RootVerify; i32s_0: 1, p0: sh);
    // SAFETY: `sh` is a valid stack `VfyShell *` owned by the verification callback.
    unsafe { r.try_call()? };
    Ok(ShellInfo {
        cv: r.p1.cast(),
        snap: r.p2.cast(),
        seg: r.p3.cast(),
        cxt: r.p4.cast(),
        snapshot: r.p5.cast(),
        owner: r.p6,
    })
}

unsafe fn snap_details(
    snap: *mut sift_abi::HostSnap,
) -> Result<(*const SiftSegEntry, c_int, u32, u32, u64, c_int, u32), SiftError> {
    let mut r = pg_leaf!(RootDirectory; i32s_0: 5, p0: snap);
    // SAFETY: `snap` is a valid `SiftDirSnapshot *`.
    unsafe { r.try_call()? };
    Ok((
        r.p2.cast(),
        r.i32s_2,
        r.u32s_0,
        r.u32s_1,
        r.u64s_0,
        r.i32s_3,
        r.u32s_2,
    ))
}

unsafe fn keys_begin(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 0, p0: cv.owner);
    // SAFETY: allocates tuplesort for int8 keys.
    unsafe { r.try_call()? };
    cv.keys = r.p1;
    Ok(())
}

unsafe fn keys_end(cv: &mut ColVerifyRs) {
    if !cv.keys.is_null() {
        let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.keys, b1: true);
        // SAFETY: frees tuplesort.
        unsafe {
            let _ = r.try_call();
        };
        cv.keys = ptr::null_mut();
    }
}

unsafe fn rows_begin(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 4, p0: cv.owner, u64s_0: size_of::<RowHashC>() as u64, b0: cv.heapallindexed && cv.scoped);
    // SAFETY: initializes 4-column heap tuplesort.
    unsafe { r.try_call()? };
    cv.rows = r.p1;
    cv.put = r.p2;
    cv.get = r.p3;
    cv.img = r.p4;
    Ok(())
}

unsafe fn sort_rows(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    if !cv.sorted {
        let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows);
        // SAFETY: performs tuplesort on `cv.rows`.
        unsafe { r.try_call()? };
        cv.sorted = true;
    }
    Ok(())
}

unsafe fn next_row_raw(cv: &ColVerifyRs, rh: *mut RowHashC) -> Result<bool, SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 6, p0: cv.owner, p1: cv.rows, p2: cv.get, p3: rh, u64s_0: size_of::<RowHashC>() as u64);
    // SAFETY: reads next `RowHashC` tuple from sorted `cv.rows`.
    unsafe { r.try_call()? };
    Ok(r.b0)
}

unsafe fn dup_key(cv: &ColVerifyRs) -> Result<Option<i64>, SiftError> {
    let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.keys);
    // SAFETY: sorts `cv.keys`.
    unsafe { r.try_call()? };
    let mut prev = 0i64;
    let mut first = true;
    loop {
        let mut g = pg_leaf!(RootOwner; i32s_0: 3, p0: cv.owner, p1: cv.keys);
        // SAFETY: fetches next sorted key.
        unsafe { g.try_call()? };
        if !g.b0 {
            return Ok(None);
        }
        if !first && g.i64s_0 == prev {
            return Ok(Some(g.i64s_0));
        }
        prev = g.i64s_0;
        first = false;
    }
}

unsafe extern "C" fn cb_put_key(cv_p: *mut c_void, key: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let _f = || {
        // SAFETY: `cv_p` is valid `*mut ColVerifyRs`.
        let cv = unsafe { &*(cv_p.cast::<ColVerifyRs>()) };
        let mut r = RootOwner {
            i32s_0: 1,
            p0: cv.owner,
            p1: cv.keys,
            i64s_0: key as i64,
            ..Default::default()
        };
        // SAFETY: pushes key into PG tuplesort.
        unsafe { r.try_call() }
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

unsafe extern "C" fn cb_put_row(
    cv_p: *mut c_void,
    rh: *const RowHashC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: `cv_p` and `rh` are valid.
        let (cv, h) = unsafe { (&*(cv_p.cast::<ColVerifyRs>()), &*rh) };
        let mut r = RootOwner {
            i32s_0: 5,
            p0: cv.owner,
            p1: cv.rows,
            p2: cv.put,
            p3: cv.img,
            p4: rh.cast_mut().cast(),
            i64s_0: h.key as i64,
            i64s_1: h.skey,
            i32s_2: h.sleaf,
            u64s_0: size_of::<RowHashC>() as u64,
            ..Default::default()
        };
        // SAFETY: inserts `RowHashC` tuple into PG tuplesort.
        unsafe { r.try_call() }
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

unsafe extern "C" fn cb_next_row(
    cv_p: *mut c_void,
    rh: *mut RowHashC,
    more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: `cv_p`, `rh`, `more` are valid.
        let m = unsafe { next_row_raw(&*(cv_p.cast::<ColVerifyRs>()), rh)? };
        // SAFETY: `more` is non-null.
        unsafe { *more = m };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

unsafe extern "C" fn cb_check_shape_wide(
    idx: *mut HostRel,
    def: *const SiftColDef,
    row: *const SiftColRowC,
    col: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: `def` and `row` are valid pointers.
        let (d, rr) = unsafe { (&*def, &*row) };
        // SAFETY: `col` is within `0..rr.ncols`.
        let v = unsafe { &*rr.val.add(col as usize) };
        let lanes = d.lanes as usize;
        if !v.isnull {
            let mut lane = [MaybeUninit::<SiftColValueC>::zeroed(); SIFT_COL_MAX_LANES];
            let mut r = RootVerify {
                i32s_0: 4,
                p0: def.cast_mut().cast(),
                p1: lane.as_mut_ptr().cast(),
                p2: v.v as *mut c_void,
                u64s_0: u64::from(v.len),
                ..Default::default()
            };
            // SAFETY: decodes shape lanes via PG leaf.
            unsafe { r.try_call()? };
            for j in 1..lanes {
                // SAFETY: `col + j < rr.ncols` and `lane[j]` initialized by `sift_col_shape_values`.
                let (rv, lj) = unsafe { (&*rr.val.add(col as usize + j), lane[j].assume_init()) };
                if rv.isnull != lj.isnull
                    || rv.overflow != lj.overflow
                    || (!lj.isnull && (rv.v as i64) != (lj.v as i64))
                {
                    let msg = format!("Lane {j} of leaf {col} is not what the value gives.");
                    // SAFETY: reports corruption on `idx`.
                    return unsafe { pg_corrupt(idx, &msg) };
                }
            }
        } else {
            for j in 1..lanes {
                // SAFETY: `col + j < rr.ncols`.
                let rv = unsafe { &*rr.val.add(col as usize + j) };
                if !rv.isnull {
                    let msg = format!("Lane {j} of leaf {col} holds a value for a NULL.");
                    // SAFETY: reports corruption on `idx`.
                    return unsafe { pg_corrupt(idx, &msg) };
                }
            }
        }
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

unsafe extern "C" fn cb_check_interval_wide(hi: i64, lo: i64, months: i64, ok_out: *mut bool) {
    let mut r = pg_leaf!(RootVerify; i32s_0: 5, i64s_0: hi, i64s_1: lo, i64s_2: months);
    // SAFETY: checks interval round-trip via C inline helper.
    unsafe {
        let _ = r.try_call();
    };
    // SAFETY: `ok_out` is non-null.
    unsafe { *ok_out = r.b0 };
}

unsafe extern "C" fn cb_rows_within(
    seg: *mut SiftColSegmentC,
    lo: *const SiftBound,
    hi: *const SiftBound,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _f = || {
        // SAFETY: `sift_colk_rows_within` is a direct Rust function.
        let ok = unsafe { crate::store::eng::sift_colk_rows_within(seg.cast(), lo, hi) };
        // SAFETY: `ok_out` is non-null.
        unsafe { *ok_out = ok };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

unsafe extern "C" fn cb_arrlen_head(def: *const SiftColDef) -> bool {
    // SAFETY: `def` is valid.
    let d = unsafe { &*def };
    d.col_type == sift_abi::col::SIFT_COLT_VARLENA
        && d.lanes == 3
        && (d.flags & sift_abi::col::SIFT_COLD_SHAPE) == 0
}

unsafe extern "C" fn cb_is_shape(def: *const SiftColDef) -> bool {
    // SAFETY: `def` is valid.
    let d = unsafe { &*def };
    d.lane == 0
        && d.col_type == sift_abi::col::SIFT_COLT_VARLENA
        && (d.flags & sift_abi::col::SIFT_COLD_SHAPE) != 0
        && ((d.flags & sift_abi::col::SIFT_COLD_NET) != 0 || d.lanes == 3)
}

const VFY_CBS: VfyHostCbs = VfyHostCbs {
    put_key: cb_put_key,
    put_row: cb_put_row,
    next_row: cb_next_row,
    check_shape_wide: cb_check_shape_wide,
    check_interval_wide: cb_check_interval_wide,
    rows_within: cb_rows_within,
    def_arrlen_head: cb_arrlen_head,
    def_is_shape: cb_is_shape,
};

pub(super) unsafe fn vfy_step_store(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid `VfyShell *`.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    cv.owner = info.owner;
    let mut r_rel = pg_leaf!(RootOptions; i32s_0: 2, p0: cv.index, p1: info.cxt, b0: true);
    // SAFETY: opens private `SiftColRel` in `info.cxt`.
    unsafe { r_rel.try_call()? };
    cv.rel = r_rel.p2.cast();
    cv.schema = r_rel.p3.cast();
    cv.nscope = r_rel.i32s_3;
    cv.ncut = r_rel.u32s_0 as c_int;
    cv.scope_leaf = r_rel.p9.cast();
    cv.scope_cols = r_rel.p10.cast();
    // SAFETY: `sift_cbatch_create` is a direct Rust function in `f1::batch`.
    cv.batch = unsafe { crate::core::batch::sift_cbatch_create(info.cxt, cv.schema) };
    let mut r_v = pg_leaf!(RootStats; i32s_0: 2, p0: cv.index, b0: true);
    // SAFETY: runs `sift_store_verify`.
    unsafe { r_v.try_call()? };
    let (snap, _, _, ver, flags, _, nchain, chain0, _) =
        // SAFETY: reads directory snapshot for `cv.index`.
        unsafe { dir_read_snap(cv.index, 0, false, false)? };
    // Store `snap` back into `sh->snap`? Wait: `sift_f1_verify_run` expects `step_store` to set `*snap_p`!
    // Let's write `sh->snap` via a tiny field or note: in `f1_pg_root_hooks.c`, `sh->snap` is passed to `sift_f1_verify_run`!
    // SAFETY: `sh` has `snap` at `VfyShell.snap`; let's set it via `op 19 k 7` or write `r_set`!
    let mut r_set = pg_leaf!(RootVerify; i32s_0: 7, p0: sh, p1: snap);
    // SAFETY: updates `sh->snap`.
    unsafe { r_set.try_call()? };
    // SAFETY: reads schema hash.
    let hash = unsafe { (*cv.schema).hash };
    let mut r_ld = pg_leaf!(RootStats; i32s_0: 3, p0: snap, u32s_0: hash, b1: false);
    // SAFETY: checks `sift_dir_layout_differs`.
    unsafe { r_ld.try_call()? };
    if (flags & SIFT_COL_META_FLAG) == 0 || r_ld.b0 {
        // SAFETY: reports corruption.
        return unsafe {
            pg_corrupt(
                cv.index,
                "The metapage does not describe this column layout.",
            )
        };
    }
    if nchain > 0 {
        let mut r_dc = pg_leaf!(RootStats; i32s_0: 4, p0: cv.index, u32s_0: chain0, u32s_1: ver);
        // SAFETY: reads dirchain parts.
        unsafe { r_dc.try_call()? };
        cv.parts = r_dc.p1.cast();
        cv.nparts = r_dc.i32s_2;
    }
    Ok(())
}

pub(super) unsafe fn vfy_after_store(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid `VfyShell *`.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    let mut r_scx = pg_leaf!(RootMemory; i32s_0: 0, p0: info.cxt, p1: c"sift_col verify segment".as_ptr().cast_mut(), b1: true);
    unsafe { r_scx.try_call()? };
    cv.segcx = r_scx.p2.cast();
    // SAFETY: reads snapshot segments.
    let (segs, nsegs, _, _, _, _, _) = unsafe { snap_details(info.snap)? };
    // SAFETY: `segs` has `nsegs` items.
    let slice = unsafe { crate::guard::opt_slice(segs, nsegs.max(0) as usize) };
    cv.scoped = slice.iter().any(|e| (e.flags & SIFT_SEG_SCOPE) != 0);
    cv.hashes = cv.heapallindexed || cv.scoped;
    // SAFETY: starts key tuplesort.
    unsafe { keys_begin(cv)? };
    if cv.hashes {
        // SAFETY: starts row-hash tuplesort.
        unsafe { rows_begin(cv)? };
    }
    Ok(())
}

pub(super) unsafe fn vfy_step_segment(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    // SAFETY: reads snapshot segment array base.
    let (segs, _, _, _, _, _, _) = unsafe { snap_details(info.snap)? };
    // SAFETY: `info.seg` points within `segs`.
    let seg_at = unsafe { info.seg.offset_from(segs) } as c_int;
    let mut scols = [ptr::null::<bool>(); SIFT_SCOPE_MAX];
    for s in 0..(cv.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
        // SAFETY: `cv.scope_cols` is a flat `[SIFT_SCOPE_MAX][SIFT_COL_MAX_COLS]` matrix.
        scols[s] = unsafe { cv.scope_cols.add(s * SIFT_COL_MAX_COLS) };
    }
    // SAFETY: delegates to Rust segment verification orchestration.
    unsafe {
        vfy_step_segment_impl(
            core::ptr::from_mut(cv).cast(),
            cv.index,
            cv.schema,
            cv.nscope,
            cv.scope_leaf,
            scols.as_ptr(),
            cv.segcx,
            cv.batch,
            info.seg,
            seg_at,
            cv.parts,
            cv.nparts,
            cv.hashes,
            &mut cv.ndocs,
            &mut cv.nscope_rows,
            &VFY_CBS,
        )
    }
}

pub(super) unsafe fn vfy_step_totals(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &*info.cv };
    // SAFETY: reads `snap->meta.ndocs`.
    let (_, _, _, _, meta_ndocs, _, _) = unsafe { snap_details(info.snap)? };
    if cv.ndocs != meta_ndocs {
        let msg = format!("Metapage totals {meta_ndocs} rows, segments {}.", cv.ndocs);
        // SAFETY: reports corruption.
        return unsafe { pg_corrupt(cv.index, &msg) };
    }
    Ok(())
}

pub(super) unsafe fn vfy_step_part_bounds(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &*info.cv };
    // SAFETY: calls direct Rust part-bounds check.
    unsafe { vfy_step_part_bounds_impl(cv.parts, cv.nparts, cv.ncut) }
}

pub(super) unsafe fn vfy_step_duplicates(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    // SAFETY: scans sorted keys for duplicates.
    if unsafe { dup_key(cv)? }.is_none() {
        return Ok(());
    }
    // SAFETY: restarts key tuplesort under page lock.
    unsafe {
        keys_end(cv);
        keys_begin(cv)?;
    }
    let mut r_lk = pg_leaf!(RootOpen; i32s_0: 9, p0: cv.index, b0: true);
    // SAFETY: acquires `SIFT_MAINT_LOCK_BLKNO` ShareLock.
    unsafe { r_lk.try_call()? };
    let res = (|| -> Result<(), SiftError> {
        let (view, segs, nsegs, _, _, _, _, _, _) =
            // SAFETY: reads fresh directory under lock.
            unsafe { dir_read_snap(cv.index, 0, false, false)? };
        let col_res = unsafe {
            vfy_collect_all_keys_impl(
                core::ptr::from_mut(cv).cast(),
                cv.index,
                cv.schema,
                cv.segcx,
                cv.batch,
                segs,
                nsegs,
                &VFY_CBS,
            )
        };
        // SAFETY: releases directory snapshot.
        unsafe { crate::execution_kernels::sift_dir_free(view) };
        col_res
    })();
    let mut r_unlk = pg_leaf!(RootOpen; i32s_0: 9, p0: cv.index, b0: false);
    // SAFETY: always releases page lock.
    unsafe {
        let _ = r_unlk.try_call();
    };
    res?;
    if let Some(dup) = unsafe { dup_key(cv)? } {
        let blk = ((dup as u64) >> 16) as u32;
        let off = (dup as u64) & 0xFFFF;
        let msg = format!("Row ({blk},{off}) is live in the index twice.");
        // SAFETY: reports corruption.
        return unsafe { pg_corrupt(cv.index, &msg) };
    }
    Ok(())
}

pub(super) unsafe fn vfy_step_scope(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    let mut scols = [ptr::null::<bool>(); SIFT_SCOPE_MAX];
    for s in 0..(cv.nscope.max(0) as usize).min(SIFT_SCOPE_MAX) {
        // SAFETY: `cv.scope_cols` is a flat `[SIFT_SCOPE_MAX][SIFT_COL_MAX_COLS]` matrix.
        scols[s] = unsafe { cv.scope_cols.add(s * SIFT_COL_MAX_COLS) };
    }
    // SAFETY: sorts rows before scope check.
    unsafe { sort_rows(cv)? };
    // SAFETY: calls direct Rust scope verification.
    unsafe {
        vfy_step_scope_impl(
            core::ptr::from_mut(cv).cast(),
            cv.schema,
            cv.nscope,
            cv.scope_leaf,
            scols.as_ptr(),
            &VFY_CBS,
        )
    }
}

pub(super) unsafe fn vfy_step_extra(ck: *mut c_void, sh: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &*info.cv };
    let mut r = pg_leaf!(RootVerify; i32s_0: 2, p0: ck, p1: sh, i32s_2: 0);
    // SAFETY: invokes `sift_check_step` for part_bounds.
    unsafe { r.try_call()? };
    let mut ok = r.b0;
    if ok {
        let mut r2 = pg_leaf!(RootVerify; i32s_0: 2, p0: ck, p1: sh, i32s_2: 1);
        // SAFETY: invokes `sift_check_step` for duplicates.
        unsafe { r2.try_call()? };
        ok = r2.b0;
    }
    if ok && cv.nscope_rows > 0 {
        let mut r3 = pg_leaf!(RootVerify; i32s_0: 2, p0: ck, p1: sh, i32s_2: 2);
        // SAFETY: invokes `sift_check_step` for scope.
        unsafe { r3.try_call()? };
        ok = r3.b0;
    }
    Ok(ok)
}

unsafe fn heap_window(hc: &mut HeapCheckRs, blk: u32) -> Result<(), SiftError> {
    hc.win.clear();
    hc.winblk = blk;
    // SAFETY: `hc.cv` is valid.
    let cv = unsafe { &*hc.cv };
    while !hc.eof {
        if !hc.have_ahead {
            // SAFETY: reads next row hash from tuplesort.
            if !unsafe { next_row_raw(cv, &mut hc.ahead)? } {
                hc.eof = true;
                break;
            }
            hc.have_ahead = true;
        }
        let ablk = (hc.ahead.key >> 16) as u32;
        if ablk > blk {
            break;
        }
        hc.have_ahead = false;
        if ablk < blk || hc.ahead.sleaf >= 0 {
            continue;
        }
        hc.win.push(hc.ahead);
    }
    Ok(())
}

pub(super) unsafe fn vfy_heap_cb(
    hc_p: *mut c_void,
    tid_p: *mut c_void,
    values: *mut c_void,
    isnull: *mut c_void,
) -> Result<(), SiftError> {
    // SAFETY: `hc_p` and `tid_p` are valid pointers.
    let (hc, tid) = unsafe {
        (
            &mut *(hc_p.cast::<HeapCheckRs>()),
            *(tid_p.cast::<CItemPointerData>()),
        )
    };
    // SAFETY: `hc.cv` is valid.
    let cv = unsafe { &*hc.cv };
    let blk = (u32::from(tid.bi_hi) << 16) | u32::from(tid.bi_lo);
    let off = tid.ip_posid;
    let key = tid_to_key(blk, off);
    if blk != hc.winblk {
        if hc.winblk != u32::MAX && blk <= hc.winblk {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift_col: the heap scan of a verification went back from block {} to {blk}",
                    hc.winblk
                ),
            });
        }
        // SAFETY: advances sorted row window to `blk`.
        unsafe { heap_window(hc, blk)? };
    }
    let found = match hc.win.binary_search_by_key(&key, |h| h.key) {
        Ok(i) => hc.win[i],
        Err(_) => {
            let msg = format!("Heap tuple ({blk},{off}) is not in the index.");
            // SAFETY: reports missing heap tuple corruption.
            return unsafe { pg_corrupt(cv.index, &msg) };
        }
    };
    let mut row = MaybeUninit::<SiftColRowC>::zeroed();
    let mut r_mr = pg_leaf!(RootVerify; i32s_0: 6, p0: cv.index, p1: cv.rel, p2: tid_p, p3: values, p4: isnull, p5: row.as_mut_ptr(), p6: hc.tmp);
    // SAFETY: materializes `SiftColRowC` via `sift_col_make_row`.
    unsafe { r_mr.try_call()? };
    let mut heap_rh = RowHashC::default();
    // SAFETY: computes row hash in Rust.
    unsafe {
        vfy_row_hash_impl(
            cv.schema,
            row.as_ptr().cast(),
            key,
            ptr::null(),
            &mut heap_rh,
        )
    };
    let diff = if found.strovf {
        found.rest != heap_rh.rest
    } else {
        found.hash != heap_rh.hash
    };
    if diff {
        let msg = format!("The values of heap tuple ({blk},{off}) differ from the index's.");
        // SAFETY: reports corruption.
        return unsafe { pg_corrupt(cv.index, &msg) };
    }
    if found.known && found.tags != heap_rh.tags {
        let msg = format!(
            "The types of the overflow values of heap tuple ({blk},{off}) differ from the index's."
        );
        // SAFETY: reports corruption.
        return unsafe { pg_corrupt(cv.index, &msg) };
    }
    hc.checked += 1;
    // SAFETY: resets per-tuple memory context.
    unsafe { mcxt_reset(hc.tmp) };
    Ok(())
}

pub(super) unsafe fn vfy_step_heap(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    let rel = unsafe { super::pg_callbacks::rel_meta_info(cv.index)? };
    let mut r_op = pg_leaf!(RootOpen; i32s_0: 2, u32s_0: rel.indrelid, i32s_2: ACCESS_SHARE_LOCK);
    // SAFETY: opens heap relation.
    unsafe { r_op.try_call()? };
    let heap = r_op.p0;
    let res = (|| -> Result<(), SiftError> {
        let tmp = unsafe { mcxt_create(info.cxt, c"sift_col verify tuple", false)? };
        // SAFETY: ensures `cv.rows` is sorted.
        unsafe { sort_rows(cv)? };
        if cv.nscope_rows > 0 {
            let mut r_rs = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows, b0: true);
            // SAFETY: rescans tuplesort for heap scan.
            unsafe { r_rs.try_call()? };
        }
        let mut hc = HeapCheckRs {
            cv,
            tmp,
            winblk: u32::MAX,
            win: Vec::new(),
            ahead: RowHashC::default(),
            have_ahead: false,
            eof: false,
            checked: 0,
        };
        let mut r_sc = pg_leaf!(RootVerify; i32s_0: 3, p0: heap, p1: cv.index, p2: info.snapshot, p3: (&raw mut hc));
        // SAFETY: scans heap calling `f1a3_vfy_heap_cb`.
        unsafe { r_sc.try_call() }
    })();
    let mut r_cl = pg_leaf!(RootOpen; i32s_0: 7, p0: heap, i32s_2: ACCESS_SHARE_LOCK);
    // SAFETY: always closes heap relation.
    unsafe {
        let _ = r_cl.try_call();
    };
    res
}

pub(super) unsafe fn vfy_cleanup(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    // SAFETY: frees tuplesorts.
    unsafe { keys_end(cv) };
    if !cv.rows.is_null() {
        let mut r = pg_leaf!(RootOwner; i32s_0: 2, p0: cv.owner, p1: cv.rows, b1: true);
        // SAFETY: ends `cv.rows` tuplesort.
        unsafe {
            let _ = r.try_call();
        };
        cv.rows = ptr::null_mut();
    }
    Ok(())
}

pub(crate) unsafe fn run_col_f1_verify(
    ck: *mut c_void,
    index: *mut HostRel,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut cv = ColVerifyRs {
        owner: ptr::null_mut(),
        index,
        rel: ptr::null_mut(),
        schema: ptr::null(),
        nscope: 0,
        ncut: 0,
        scope_leaf: ptr::null(),
        scope_cols: ptr::null(),
        segcx: ptr::null_mut(),
        batch: ptr::null_mut(),
        parts: ptr::null_mut(),
        nparts: 0,
        keys: ptr::null_mut(),
        rows: ptr::null_mut(),
        put: ptr::null_mut(),
        get: ptr::null_mut(),
        img: ptr::null_mut(),
        nscope_rows: 0,
        ndocs: 0,
        hashes: false,
        scoped: false,
        heapallindexed,
        sorted: false,
    };
    let mut r =
        pg_leaf!(RootVerify; i32s_0: 0, p0: ck, p1: index, p2: (&raw mut cv), b0: heapallindexed);
    // SAFETY: drives `sift_f1_verify_run` under `SIFT_HOST_TRY`.
    unsafe { r.try_call() }
}

unsafe fn verify_open_and_run(
    ck: *mut c_void,
    indexoid: u32,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut r_op = pg_leaf!(RootOpen; i32s_0: 0, u32s_0: indexoid);
    // SAFETY: opens index for inspect.
    unsafe { r_op.try_call()? };
    let index = r_op.p0;
    let res = (|| -> Result<(), SiftError> {
        let mut r_m = pg_leaf!(RootOpen; i32s_0: 8, u32s_0: indexoid);
        // SAFETY: calls `sift_check_maintain`.
        unsafe { r_m.try_call()? };
        // SAFETY: runs full F1 verification.
        unsafe { run_col_f1_verify(ck, index.cast(), heapallindexed) }
    })();
    let mut r_cl = pg_leaf!(RootOpen; i32s_0: 6, p0: index, i32s_2: ACCESS_SHARE_LOCK);
    // SAFETY: closes index relation.
    unsafe {
        let _ = r_cl.try_call();
    };
    res
}

/// Public C entrypoint `sift_col_f1_verify(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` values on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_verify(fcinfo: *mut sift_abi::HostCallInfo) -> u64 {
    // SAFETY: `pg_rs_call` runs inner closure and raises only after dropping all Rust locals.
    unsafe {
        pg_result(ptr::null_mut(), || {
            let mut r = pg_leaf!(RootArgument; i32s_0: 0, p0: fcinfo, b0: true, b3: true);
            r.try_call()?;
            verify_open_and_run(ptr::null_mut(), r.u32s_0, r.b4)
        });
    }
    0
}

/// Public C entrypoint `sift_col_f1_check`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` values on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_check(ck: *mut c_void, indexoid: u32, heapallindexed: bool) {
    // SAFETY: `pg_rs_call` runs inner closure and raises only after dropping all Rust locals.
    unsafe {
        pg_result(ptr::null_mut(), || {
            verify_open_and_run(ck, indexoid, heapallindexed)
        });
    }
}
