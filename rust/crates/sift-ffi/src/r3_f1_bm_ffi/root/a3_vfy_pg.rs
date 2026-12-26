//! Rust verification driver replacing `ColVerify`, `step_*`, `heap_cb`, and `VfyHostCbs`
//! from `src/host_pg/f1_pg_hooks_a.c`, backed by `sift_f1a3_op`.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::ffi::CItemPointerData;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::{SiftColDef, SiftColSchema};
use crate::am_table_ffi::f1_dict::SiftColValueC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::SiftColRowC;
use crate::flip7_core_root::range::SiftBound;
use crate::r3_f1_bm_ffi::abi::{SIFT_COL_MAX_COLS, SIFT_SCOPE_MAX};
use crate::r3_f1_bm_ffi::pg_req_a::{SiftF1APgReq, pg_rs_call};
use crate::r3_f1_bm_ffi::root::a3_ops::{
    ACCESS_SHARE_LOCK, call3, call3_infallible, dir_read_snap, mcxt_create, mcxt_reset, pg_corrupt,
};
use crate::r3_f1_bm_ffi::root::verify::{RowHashC, vfy_row_hash_impl};
use crate::r3_f1_bm_ffi::root::verify_orch::{
    SiftDirPartC, VfyHostCbs, vfy_collect_all_keys_impl, vfy_step_part_bounds_impl,
    vfy_step_scope_impl, vfy_step_segment_impl,
};
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::track::tid_to_key;

use crate::abi::consts::SIFT_SEG_SCOPE;
use crate::flip7_core_root::col_abi::SIFT_COL_MAX_LANES;
use crate::r3_f1_ws_ffi::scan::SIFT_COL_META_FLAG;
use sift_abi::col::SIFT_COLK_SCALAR;

struct ColVerifyRs {
    owner: *mut c_void,
    index: *mut c_void,
    rel: *mut c_void,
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
    snap: *mut c_void,
    seg: *const SiftSegEntry,
    cxt: *mut HostMemCtx,
    snapshot: *mut c_void,
    owner: *mut c_void,
}

unsafe fn read_shell(sh: *mut c_void) -> Result<ShellInfo, SiftError> {
    let mut r = SiftF1APgReq::sub(1).p(0, sh);
    // SAFETY: `sh` is a valid stack `VfyShell *` owned by `sift_f1a3_op`.
    unsafe { call3(19, &mut r)? };
    Ok(ShellInfo {
        cv: r.p[1].cast(),
        snap: r.p[2],
        seg: r.p[3].cast(),
        cxt: r.p[4].cast(),
        snapshot: r.p[5],
        owner: r.p[6],
    })
}

unsafe fn snap_details(
    snap: *mut c_void,
) -> Result<(*const SiftSegEntry, c_int, u32, u32, u64, c_int, u32), SiftError> {
    let mut r = SiftF1APgReq::sub(5).p(0, snap);
    // SAFETY: `snap` is a valid `SiftDirSnapshot *`.
    unsafe { call3(6, &mut r)? };
    Ok((
        r.p[2].cast(),
        r.i32s[2],
        r.u32s[0],
        r.u32s[1],
        r.u64s[0],
        r.i32s[3],
        r.u32s[2],
    ))
}

unsafe fn keys_begin(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(0).p(0, cv.owner);
    // SAFETY: allocates tuplesort for int8 keys.
    unsafe { call3(18, &mut r)? };
    cv.keys = r.p[1];
    Ok(())
}

unsafe fn keys_end(cv: &mut ColVerifyRs) {
    if !cv.keys.is_null() {
        let mut r = SiftF1APgReq::sub(2).p(0, cv.owner).p(1, cv.keys).b(1, true);
        // SAFETY: frees tuplesort.
        unsafe { call3_infallible(18, &mut r) };
        cv.keys = ptr::null_mut();
    }
}

unsafe fn rows_begin(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    let mut r = SiftF1APgReq::sub(4)
        .p(0, cv.owner)
        .u64v(0, size_of::<RowHashC>() as u64)
        .b(0, cv.heapallindexed && cv.scoped);
    // SAFETY: initializes 4-column heap tuplesort.
    unsafe { call3(18, &mut r)? };
    cv.rows = r.p[1];
    cv.put = r.p[2];
    cv.get = r.p[3];
    cv.img = r.p[4];
    Ok(())
}

unsafe fn sort_rows(cv: &mut ColVerifyRs) -> Result<(), SiftError> {
    if !cv.sorted {
        let mut r = SiftF1APgReq::sub(2).p(0, cv.owner).p(1, cv.rows);
        // SAFETY: performs tuplesort on `cv.rows`.
        unsafe { call3(18, &mut r)? };
        cv.sorted = true;
    }
    Ok(())
}

unsafe fn next_row_raw(cv: &ColVerifyRs, rh: *mut RowHashC) -> Result<bool, SiftError> {
    let mut r = SiftF1APgReq::sub(6)
        .p(0, cv.owner)
        .p(1, cv.rows)
        .p(2, cv.get)
        .p(3, rh.cast())
        .u64v(0, size_of::<RowHashC>() as u64);
    // SAFETY: reads next `RowHashC` tuple from sorted `cv.rows`.
    unsafe { call3(18, &mut r)? };
    Ok(r.b[0])
}

unsafe fn dup_key(cv: &ColVerifyRs) -> Result<Option<i64>, SiftError> {
    let mut r = SiftF1APgReq::sub(2).p(0, cv.owner).p(1, cv.keys);
    // SAFETY: sorts `cv.keys`.
    unsafe { call3(18, &mut r)? };
    let mut prev = 0i64;
    let mut first = true;
    loop {
        let mut g = SiftF1APgReq::sub(3).p(0, cv.owner).p(1, cv.keys);
        // SAFETY: fetches next sorted key.
        unsafe { call3(18, &mut g)? };
        if !g.b[0] {
            return Ok(None);
        }
        if !first && g.i64s[0] == prev {
            return Ok(Some(g.i64s[0]));
        }
        prev = g.i64s[0];
        first = false;
    }
}

unsafe extern "C" fn cb_put_key(cv_p: *mut c_void, key: u64, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `cv_p` is valid `*mut ColVerifyRs`.
        let cv = unsafe { &*(cv_p.cast::<ColVerifyRs>()) };
        let mut r = SiftF1APgReq::sub(1)
            .p(0, cv.owner)
            .p(1, cv.keys)
            .i64v(0, key as i64);
        // SAFETY: pushes key into PG tuplesort.
        unsafe { call3(18, &mut r) }
    })
}

unsafe extern "C" fn cb_put_row(
    cv_p: *mut c_void,
    rh: *const RowHashC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `cv_p` and `rh` are valid.
        let (cv, h) = unsafe { (&*(cv_p.cast::<ColVerifyRs>()), &*rh) };
        let mut r = SiftF1APgReq::sub(5)
            .p(0, cv.owner)
            .p(1, cv.rows)
            .p(2, cv.put)
            .p(3, cv.img)
            .p(4, rh.cast_mut().cast())
            .i64v(0, h.key as i64)
            .i64v(1, h.skey)
            .i(2, h.sleaf)
            .u64v(0, size_of::<RowHashC>() as u64);
        // SAFETY: inserts `RowHashC` tuple into PG tuplesort.
        unsafe { call3(18, &mut r) }
    })
}

unsafe extern "C" fn cb_next_row(
    cv_p: *mut c_void,
    rh: *mut RowHashC,
    more: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `cv_p`, `rh`, `more` are valid.
        let m = unsafe { next_row_raw(&*(cv_p.cast::<ColVerifyRs>()), rh)? };
        // SAFETY: `more` is non-null.
        unsafe { *more = m };
        Ok(())
    })
}

unsafe extern "C" fn cb_check_shape_wide(
    idx: *mut c_void,
    def: *const SiftColDef,
    row: *const SiftColRowC,
    col: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `def` and `row` are valid pointers.
        let (d, rr) = unsafe { (&*def, &*row) };
        // SAFETY: `col` is within `0..rr.ncols`.
        let v = unsafe { &*rr.val.add(col as usize) };
        let lanes = d.lanes as usize;
        if !v.isnull {
            let mut lane = [MaybeUninit::<SiftColValueC>::zeroed(); SIFT_COL_MAX_LANES];
            let mut r = SiftF1APgReq::sub(4)
                .p(0, def.cast_mut().cast())
                .p(1, lane.as_mut_ptr().cast())
                .p(2, v.v as *mut c_void)
                .u64v(0, u64::from(v.len));
            // SAFETY: decodes shape lanes via PG leaf.
            unsafe { call3(19, &mut r)? };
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
    })
}

unsafe extern "C" fn cb_check_interval_wide(hi: i64, lo: i64, months: i64, ok_out: *mut bool) {
    let mut r = SiftF1APgReq::sub(5).i64v(0, hi).i64v(1, lo).i64v(2, months);
    // SAFETY: checks interval round-trip via C inline helper.
    unsafe { call3_infallible(19, &mut r) };
    // SAFETY: `ok_out` is non-null.
    unsafe { *ok_out = r.b[0] };
}

unsafe extern "C" fn cb_rows_within(
    seg: *mut SiftColSegmentC,
    lo: *const SiftBound,
    hi: *const SiftBound,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `sift_colk_rows_within` is a direct Rust function in `r3_f1_ct_ffi`.
        let ok = unsafe {
            crate::r3_f1_ct_ffi::core_f1_eng::sift_colk_rows_within(
                seg.cast(),
                lo.cast(),
                hi.cast(),
            )
        };
        // SAFETY: `ok_out` is non-null.
        unsafe { *ok_out = ok };
        Ok(())
    })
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
    let mut r_rel = SiftF1APgReq::sub(2)
        .p(0, cv.index)
        .p(1, info.cxt.cast())
        .b(0, true);
    // SAFETY: opens private `SiftColRel` in `info.cxt`.
    unsafe { call3(5, &mut r_rel)? };
    cv.rel = r_rel.p[2];
    cv.schema = r_rel.p[3].cast();
    cv.nscope = r_rel.i32s[3];
    cv.ncut = r_rel.u32s[0] as c_int;
    cv.scope_leaf = r_rel.p[9].cast();
    cv.scope_cols = r_rel.p[10].cast();
    // SAFETY: `sift_cbatch_create` is a direct Rust function in `flip2_f1::batch`.
    cv.batch = unsafe { crate::flip2_f1::batch::sift_cbatch_create(info.cxt, cv.schema) };
    let mut r_v = SiftF1APgReq::sub(2).p(0, cv.index).b(0, true);
    // SAFETY: runs `sift_store_verify`.
    unsafe { call3(7, &mut r_v)? };
    let (snap, _, _, ver, flags, _, nchain, chain0, _) =
        // SAFETY: reads directory snapshot for `cv.index`.
        unsafe { dir_read_snap(cv.index, 0, false, false)? };
    // Store `snap` back into `sh->snap`? Wait: `sift_f1_verify_run` expects `step_store` to set `*snap_p`!
    // Let's write `sh->snap` via a tiny field or note: in `f1_leaf_a3.c`, `sh->snap` is passed to `sift_f1_verify_run`!
    // SAFETY: `sh` has `snap` at `VfyShell.snap`; let's set it via `op 19 k 7` or write `r_set`!
    let mut r_set = SiftF1APgReq::sub(7).p(0, sh).p(1, snap);
    // SAFETY: updates `sh->snap`.
    unsafe { call3(19, &mut r_set)? };
    // SAFETY: reads schema hash.
    let hash = unsafe { (*cv.schema).hash };
    let mut r_ld = SiftF1APgReq::sub(3).p(0, snap).u(0, hash).b(1, false);
    // SAFETY: checks `sift_dir_layout_differs`.
    unsafe { call3(7, &mut r_ld)? };
    if (flags & SIFT_COL_META_FLAG) == 0 || r_ld.b[0] {
        // SAFETY: reports corruption.
        return unsafe {
            pg_corrupt(
                cv.index,
                "The metapage does not describe this column layout.",
            )
        };
    }
    if nchain > 0 {
        let mut r_dc = SiftF1APgReq::sub(4).p(0, cv.index).u(0, chain0).u(1, ver);
        // SAFETY: reads dirchain parts.
        unsafe { call3(7, &mut r_dc)? };
        cv.parts = r_dc.p[1].cast();
        cv.nparts = r_dc.i32s[2];
    }
    Ok(())
}

pub(super) unsafe fn vfy_after_store(sh: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `sh` is valid `VfyShell *`.
    let info = unsafe { read_shell(sh)? };
    // SAFETY: `info.cv` is valid.
    let cv = unsafe { &mut *info.cv };
    let mut r_scx = SiftF1APgReq::sub(0)
        .p(0, info.cxt.cast())
        .p(1, c"sift_col verify segment".as_ptr().cast_mut().cast())
        .b(1, true);
    unsafe { call3(10, &mut r_scx)? };
    cv.segcx = r_scx.p[2].cast();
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
            (cv as *mut ColVerifyRs).cast(),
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
    let mut r_lk = SiftF1APgReq::sub(9).p(0, cv.index).b(0, true);
    // SAFETY: acquires `SIFT_MAINT_LOCK_BLKNO` ShareLock.
    unsafe { call3(8, &mut r_lk)? };
    let res = (|| -> Result<(), SiftError> {
        let (view, segs, nsegs, _, _, _, _, _, _) =
            // SAFETY: reads fresh directory under lock.
            unsafe { dir_read_snap(cv.index, 0, false, false)? };
        let col_res = unsafe {
            vfy_collect_all_keys_impl(
                (cv as *mut ColVerifyRs).cast(),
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
        unsafe { crate::r3_aex_ffi::sift_dir_free(view) };
        col_res
    })();
    let mut r_unlk = SiftF1APgReq::sub(9).p(0, cv.index).b(0, false);
    // SAFETY: always releases page lock.
    unsafe { call3_infallible(8, &mut r_unlk) };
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
            (cv as *mut ColVerifyRs).cast(),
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
    let mut r = SiftF1APgReq::sub(2).p(0, ck).p(1, sh).i(2, 0);
    // SAFETY: invokes `sift_check_step` for part_bounds.
    unsafe { call3(19, &mut r)? };
    let mut ok = r.b[0];
    if ok {
        let mut r2 = SiftF1APgReq::sub(2).p(0, ck).p(1, sh).i(2, 1);
        // SAFETY: invokes `sift_check_step` for duplicates.
        unsafe { call3(19, &mut r2)? };
        ok = r2.b[0];
    }
    if ok && cv.nscope_rows > 0 {
        let mut r3 = SiftF1APgReq::sub(2).p(0, ck).p(1, sh).i(2, 2);
        // SAFETY: invokes `sift_check_step` for scope.
        unsafe { call3(19, &mut r3)? };
        ok = r3.b[0];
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
    let mut r_mr = SiftF1APgReq::sub(6)
        .p(0, cv.index)
        .p(1, cv.rel)
        .p(2, tid_p)
        .p(3, values)
        .p(4, isnull)
        .p(5, row.as_mut_ptr().cast())
        .p(6, hc.tmp.cast());
    // SAFETY: materializes `SiftColRowC` via `sift_col_make_row`.
    unsafe { call3(19, &mut r_mr)? };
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
    let rel = unsafe { super::a3_ops::rel_meta_info(cv.index)? };
    let mut r_op = SiftF1APgReq::sub(2)
        .u(0, rel.indrelid)
        .i(2, ACCESS_SHARE_LOCK);
    // SAFETY: opens heap relation.
    unsafe { call3(8, &mut r_op)? };
    let heap = r_op.p[0];
    let res = (|| -> Result<(), SiftError> {
        let tmp = unsafe { mcxt_create(info.cxt, c"sift_col verify tuple", false)? };
        // SAFETY: ensures `cv.rows` is sorted.
        unsafe { sort_rows(cv)? };
        if cv.nscope_rows > 0 {
            let mut r_rs = SiftF1APgReq::sub(2).p(0, cv.owner).p(1, cv.rows).b(0, true);
            // SAFETY: rescans tuplesort for heap scan.
            unsafe { call3(18, &mut r_rs)? };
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
        let mut r_sc = SiftF1APgReq::sub(3)
            .p(0, heap)
            .p(1, cv.index)
            .p(2, info.snapshot)
            .p(3, (&raw mut hc).cast());
        // SAFETY: scans heap calling `f1a3_vfy_heap_cb`.
        unsafe { call3(19, &mut r_sc) }
    })();
    let mut r_cl = SiftF1APgReq::sub(7).p(0, heap).i(2, ACCESS_SHARE_LOCK);
    // SAFETY: always closes heap relation.
    unsafe { call3_infallible(8, &mut r_cl) };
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
        let mut r = SiftF1APgReq::sub(2).p(0, cv.owner).p(1, cv.rows).b(1, true);
        // SAFETY: ends `cv.rows` tuplesort.
        unsafe { call3_infallible(18, &mut r) };
        cv.rows = ptr::null_mut();
    }
    Ok(())
}

pub(crate) unsafe fn run_col_f1_verify(
    ck: *mut c_void,
    index: *mut c_void,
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
    let mut r = SiftF1APgReq::sub(0)
        .p(0, ck)
        .p(1, index)
        .p(2, (&raw mut cv).cast())
        .b(0, heapallindexed);
    // SAFETY: drives `sift_f1_verify_run` under `SIFT_HOST_TRY`.
    unsafe { call3(19, &mut r) }
}

unsafe fn verify_open_and_run(
    ck: *mut c_void,
    indexoid: u32,
    heapallindexed: bool,
) -> Result<(), SiftError> {
    let mut r_op = SiftF1APgReq::sub(0).u(0, indexoid);
    // SAFETY: opens index for inspect.
    unsafe { call3(8, &mut r_op)? };
    let index = r_op.p[0];
    let res = (|| -> Result<(), SiftError> {
        let mut r_m = SiftF1APgReq::sub(8).u(0, indexoid);
        // SAFETY: calls `sift_check_maintain`.
        unsafe { call3(8, &mut r_m)? };
        // SAFETY: runs full F1 verification.
        unsafe { run_col_f1_verify(ck, index, heapallindexed) }
    })();
    let mut r_cl = SiftF1APgReq::sub(6).p(0, index).i(2, ACCESS_SHARE_LOCK);
    // SAFETY: closes index relation.
    unsafe { call3_infallible(8, &mut r_cl) };
    res
}

/// Public C entrypoint `sift_col_f1_verify(PG_FUNCTION_ARGS)`.
///
/// # Safety
/// Must be called from PostgreSQL with zero live Rust `Drop` values on the stack.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_f1_verify(fcinfo: *mut c_void) -> u64 {
    // SAFETY: `pg_rs_call` runs inner closure and raises only after dropping all Rust locals.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, {
                let mut r = SiftF1APgReq::sub(0).p(0, fcinfo).b(0, true).b(3, true);
                call3(11, &mut r)?;
                verify_open_and_run(ptr::null_mut(), r.u32s[0], r.b[4])
            })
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
        pg_rs_call(ptr::null_mut(), |eb| {
            crate::ffi_guard!(eb, { verify_open_and_run(ck, indexoid, heapallindexed) })
        });
    }
}
