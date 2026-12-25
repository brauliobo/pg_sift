//! Rust replacements for `plan_agg2_shells.c` and `plan_agg2_spill_shells.c`:
//! Hybrid B-agg drivers, ASOF join stream driver, Star dim/probe/intersect shells,
//! Grace hash join shells, Star radix shells, and Unnest `jsonb_array_elements_text`
//! / array-length AST rewrites.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID, JSONBOID, TEXTOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg1_exec_ffi::par_wordsink::SAGG_SRC_ATTR;
use crate::agg1_exec_ffi::unnest_path_ffi::{
    sift_rs_un_resolve_length_leaf, sift_rs_un_select_elems_type,
};
use crate::agg2_planner_ffi::join_asof::{
    CSiftAsofHit, CSiftAsofSpec, CSiftAsofStream, SIFT_ASOF_ACT_DONE, SIFT_ASOF_ACT_ERR_DIM_ORDER,
    SIFT_ASOF_ACT_ERR_FACT_ORDER, SIFT_ASOF_ACT_NEED_RETAIN, sift_rs_asof_probe_begin,
    sift_rs_asof_probe_step,
};
use crate::agg2_planner_ffi::join_grace::{
    CSiftGraceStats, CSiftJoinPair, GraceJoinHandle, sift_rs_gjoin_build, sift_rs_gjoin_build_done,
    sift_rs_gjoin_create, sift_rs_gjoin_drop, sift_rs_gjoin_probe, sift_rs_gjoin_set_has_filter,
};
use crate::agg2_planner_ffi::join_grace_spill::{
    sift_rs_gjoin_next_step, sift_rs_gjoin_probe_confirm, sift_rs_gjoin_probe_step,
    sift_rs_gjoin_stats,
};
use crate::agg2_planner_ffi::star_abi::{
    CSiftStarDim, CSiftStarProbe, CSiftStarPush, CSiftStarRow, CSiftStarShape, SIFT_STAR_MAX_DIMS,
    SIFT_STAR_MAX_KEYS, SSP_NONE,
};
use crate::agg2_planner_ffi::star_exec::{
    sift_rs_star_dim_finish, sift_rs_star_dim_free_buffers, sift_star_dim_add, sift_star_dim_init,
};
use crate::agg2_planner_ffi::star_intersect::{
    CSiftStarIntersectOut, CSiftStarXDimMeta, sift_rs_star_intersect_empty,
    sift_rs_star_intersect_pushes,
};
use crate::agg2_planner_ffi::star_probe_batch::sift_rs_star_probe;
use crate::agg2_planner_ffi::star_radix::{
    CSiftStarRadix, sift_rs_star_radix_fit, sift_rs_star_radix_get, sift_rs_star_radix_load,
    sift_rs_star_radix_put, sift_rs_star_radix_spill_dim,
};
use crate::c_host::sift_host_free;
use crate::r3_aex_ffi::agg_abi::{CSiftAggExt, CSiftAggXDim};
use crate::r3_aex_ffi::unnest_leaf_ffi::{
    sift_agg_elems_leaf, sift_agg_leaf_holds, sift_agg_unnest_group_of,
};
use crate::r3_f2_pc_ffi::{pg_alloc_in, pg_mcxt_delete, pg_mcxt_reset, pg_rs_call};

use super::{
    SiftPmLeafArgs, err_internal, err_limit, leaf_op, leaf_op_st, leaf_q, list_len, list_nth,
    node_kind, sift_bytes_free, sift_rs_owned_drop,
};

pub(super) const F_ARRAY_LENGTH: u32 = 2176;
pub(super) const F_CARDINALITY: u32 = 3179;
pub(super) const SAGG_E_UNNEST: u32 = 0;
pub(super) const SAGG_E_ELEMS_TEXT: u32 = 3;
pub(super) const SIFT_AGG_JVIRT_VATT: i32 = 3 << 13;
pub(super) const SIFT_AGG_JVIRT_SPAN: i32 = 1024;
pub(super) const SIFT_AGG_JHELD_VATT: i32 = SIFT_AGG_JVIRT_VATT + 5 * SIFT_AGG_JVIRT_SPAN;
pub(super) const INDEX_MAX_KEYS: usize = 32;

/// Mirror of `SiftStarIntersectIn` (`src/agg/star/intersect.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStarIntersectIn {
    pub x: *const CSiftAggExt,
    pub dim: *const CSiftStarDim,
    pub have: *const bool,
    pub pushes: *const bool,
    pub found: *const *mut c_void,
    pub budget: u64,
}

/// Mirror of private `SiftGraceJoin` (`src/agg/join/grace.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftGraceJoin {
    pub rs: *mut GraceJoinHandle,
    pub owned: *mut c_void,
    pub match_fn: *const c_void,
    pub match_ctx: *mut c_void,
}

/// Mirror of `SiftAggLeaves` (`src/agg/unnest/jsonb.h` / `agg/leaves.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggLeaves {
    pub schema: *const CSiftColSchemaHead,
    pub first: *const c_int,
    pub nleaves: c_int,
    pub _pad: c_int,
    pub json: *const bool,
}

/// Minimal header of `SiftColSchema` (`cols` pointer is first field).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftColSchemaHead {
    pub cols: *const c_void,
}

/// Mirror of `SiftAggElemRte` (`src/agg/unnest/jsonb.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggElemRte {
    pub fn_kind: u32,
    pub _pad0: u32,
    pub array: *const c_void,
    pub base: *const c_void,
    pub key: *const c_char,
    pub elem: u32,
    pub ord_attno: c_int,
    pub names: *mut c_void,
    pub types: *mut c_void,
    pub kinds: *mut c_void,
}

/// Mirror of `SiftAggXElem` (`src/agg/ext.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggXElem {
    pub fn_kind: u32,
    pub attno: c_int,
    pub typ: u32,
    pub group_leaf: c_int,
    pub image: u32,
    pub _pad0: u32,
    pub key: *mut c_char,
    pub left: bool,
    pub semi: bool,
    pub _pad1: [u8; 2],
    pub vread: u32,
    pub ncols: c_int,
    pub col_leaf: [c_int; 16],
    pub col_type: [u32; 16],
    pub col_kind: [bool; 16],
    pub col_valid_type: [u32; 16],
}

/* ---- Direct Rust spill / gj_bits / numeric-wire leaf helpers (replaces host_spill externs) ---- */

pub(crate) unsafe fn spill_create(
    cx: *mut HostMemCtx,
    nparts: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 9;
    a.p[0] = cx.cast();
    a.u[0] = u64::from(nparts);
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if !out.is_null() {
        // SAFETY: `out` is writable.
        unsafe {
            *out = if st.is_ok() {
                a.u[0] as usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        };
    }
    st
}

pub(crate) unsafe fn spill_put(
    s: *mut c_void,
    part: u32,
    tag: u64,
    bytes: *const u8,
    len: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 3;
    a.p[0] = s;
    a.p[1] = bytes.cast_mut().cast();
    a.u[0] = u64::from(part);
    a.u[1] = tag;
    a.u[2] = u64::from(len);
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(2, &mut a, err) }
}

pub(crate) unsafe fn spill_rewind(s: *mut c_void, part: u32, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 4;
    a.p[0] = s;
    a.u[0] = u64::from(part);
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(2, &mut a, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn spill_get(
    s: *mut c_void,
    part: u32,
    tag: *mut u64,
    buf: *mut *mut u8,
    cap: *mut u32,
    len: *mut u32,
    got: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs {
        p: [
            s,
            tag.cast(),
            buf.cast(),
            cap.cast(),
            len.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
        ],
        u: [u64::from(part), 0, 0, 0, 0, 0, 0, 0],
        i: [6, 0, 0, 0],
    };
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if !got.is_null() {
        // SAFETY: `got` is writable.
        unsafe { *got = st.is_ok() && a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn spill_drop(s: *mut c_void, part: u32) {
    let mut a = SiftPmLeafArgs::default();
    let mut eb = SiftErrBuf::zeroed();
    a.i[0] = 5;
    a.p[0] = s;
    a.u[0] = u64::from(part);
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { leaf_op_st(2, &mut a, &mut eb) };
}

pub(crate) unsafe fn spill_free(s: *mut c_void) {
    let mut a = SiftPmLeafArgs::default();
    let mut eb = SiftErrBuf::zeroed();
    a.i[0] = 6;
    a.p[0] = s;
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { leaf_op_st(2, &mut a, &mut eb) };
}

pub(crate) unsafe fn gj_bits_open(
    cx: *mut HostMemCtx,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 10;
    a.p[0] = cx.cast();
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if !out.is_null() {
        // SAFETY: `out` is writable.
        unsafe {
            *out = if st.is_ok() {
                a.u[0] as usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        };
    }
    st
}

pub(crate) unsafe fn gj_bits_get(
    b: *mut c_void,
    ord: u64,
    val: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 7;
    a.p[0] = b;
    a.u[0] = ord;
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    let st = unsafe { leaf_op_st(1, &mut a, err) };
    if !val.is_null() {
        // SAFETY: `val` is writable.
        unsafe { *val = st.is_ok() && a.u[0] != 0 };
    }
    st
}

pub(crate) unsafe fn gj_bits_set(b: *mut c_void, ord: u64, err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 7;
    a.p[0] = b;
    a.u[0] = ord;
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    unsafe { leaf_op_st(2, &mut a, err) }
}

pub(crate) unsafe fn gj_bits_close(b: *mut c_void) {
    let mut a = SiftPmLeafArgs::default();
    let mut eb = SiftErrBuf::zeroed();
    a.i[0] = 8;
    a.p[0] = b;
    // SAFETY: best-effort cleanup inside `SIFT_HOST_TRY`.
    let _ = unsafe { leaf_op_st(2, &mut a, &mut eb) };
}

pub(crate) unsafe fn probe_numeric_wire(
    v: *const c_void,
    r: u32,
    is_nan: bool,
    p_out: *mut *const c_char,
    len_out: *mut u32,
    wire_out: *mut *mut c_void,
) -> bool {
    let mut a = SiftPmLeafArgs::default();
    let mut eb = SiftErrBuf::zeroed();
    a.p[0] = v.cast_mut();
    a.u[0] = u64::from(r);
    a.u[1] = u64::from(is_nan);
    // SAFETY: `leaf_op_st` runs under `SIFT_HOST_TRY`.
    let ok = unsafe { leaf_op_st(3, &mut a, &mut eb) }.is_ok();
    // SAFETY: caller provides writable out pointers.
    unsafe {
        *wire_out = if ok { a.p[1] } else { ptr::null_mut() };
        *p_out = if ok { a.p[2].cast() } else { ptr::null() };
        *len_out = if ok { a.u[2] as u32 } else { 0 };
    }
    ok
}

/* ---- Hybrid B-Agg drivers ---- */

pub(super) fn hybrid_b_loop(
    run: *mut c_void,
    chunk_sub: i64,
    src_fn: *const c_void,
    src_arg: *mut c_void,
    reads_score: bool,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> Result<u64, SiftError> {
    let mut chunks = 0u64;
    loop {
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = chunk_sub;
        a.p[0] = run;
        a.p[1] = src_fn.cast_mut();
        a.p[2] = src_arg;
        a.u[0] = u64::from(reads_score);
        leaf_op(1, &mut a)?;
        if a.u[0] == 0 {
            break;
        }
        let mut e = SiftPmLeafArgs::default();
        e.i[0] = 0;
        e.p[0] = run;
        e.p[1] = fold.cast_mut();
        e.p[2] = fold_arg;
        leaf_op(2, &mut e)?;
        chunks += 1;
    }
    Ok(chunks)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_agg_b(
    run: *mut c_void,
    hits: *const c_void,
    hits_arg: *mut c_void,
    reads_score: bool,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    super::pg_call(|| {
        out = hybrid_b_loop(run, 0, hits, hits_arg, reads_score, fold, fold_arg)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hybrid_agg_b_pages(
    run: *mut c_void,
    pages: *const c_void,
    pages_arg: *mut c_void,
    fold: *const c_void,
    fold_arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    super::pg_call(|| {
        out = hybrid_b_loop(run, 1, pages, pages_arg, false, fold, fold_arg)?;
        Ok(())
    });
    out
}

/* ---- ASOF join stream driver ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_asof_open(
    cx: *mut c_void,
    spec: CSiftAsofSpec,
    next: *const c_void,
    retain: *const c_void,
    ctx: *mut c_void,
) -> *mut CSiftAsofStream {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        let s = pg_alloc_in(cx, size_of::<CSiftAsofStream>(), true)?.cast::<CSiftAsofStream>();
        // SAFETY: `s` is freshly zero-allocated in `cx`.
        unsafe {
            (*s).spec = spec;
            (*s).next = next;
            (*s).retain = retain;
            (*s).ctx = ctx;
        }
        out = s;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_asof_probe(
    s: *mut CSiftAsofStream,
    key: i64,
    key_null: bool,
    ts: i64,
    ts_null: bool,
) -> CSiftAsofHit {
    let mut hit = CSiftAsofHit::default();
    super::pg_call(|| {
        // SAFETY: `s` and `&mut hit` are valid.
        let act = unsafe { sift_rs_asof_probe_begin(s, key, key_null, ts, ts_null, &mut hit) };
        if act == SIFT_ASOF_ACT_ERR_FACT_ORDER {
            return Err(err_internal(
                "asof join: the fact rows are not in the order of (k, ts); use sift_asof_match_arrays",
            ));
        }
        if act == SIFT_ASOF_ACT_DONE {
            return Ok(());
        }
        loop {
            let mut retain_tag = 0u64;
            // SAFETY: `s`, `&mut hit`, and `&mut retain_tag` are valid.
            let step = unsafe { sift_rs_asof_probe_step(s, key, ts, &mut hit, &mut retain_tag) };
            if step == SIFT_ASOF_ACT_DONE {
                return Ok(());
            }
            if step == SIFT_ASOF_ACT_ERR_DIM_ORDER {
                return Err(err_internal(
                    "asof join: the dim rows are not in the order of (k, ts)",
                ));
            }
            if step == SIFT_ASOF_ACT_NEED_RETAIN {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 1;
                // SAFETY: `s` is valid.
                unsafe {
                    a.p[0] = (*s).retain.cast_mut();
                    a.p[1] = (*s).ctx;
                }
                a.u[0] = retain_tag;
                leaf_op(2, &mut a)?;
                continue;
            }
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 2;
            // SAFETY: `s` is valid.
            unsafe {
                a.p[0] = (*s).next.cast_mut();
                a.p[1] = (*s).ctx;
                a.p[2] = (&raw mut (*s).b).cast();
            }
            leaf_op(1, &mut a)?;
            // SAFETY: `s` is valid.
            unsafe {
                if a.u[0] == 0 {
                    (*s).eof = true;
                    (*s).b.n = 0;
                }
                (*s).pos = 0;
            }
        }
    });
    hit
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_asof_close(s: *mut CSiftAsofStream) {
    // SAFETY: `s` was allocated in PG MemoryContext.
    unsafe { sift_host_free(s.cast()) };
}

/* ---- Star join engine shells ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_finish(d: *mut CSiftStarDim) {
    // SAFETY: `pg_rs_call` catches non-Ok status and raises in PG.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_star_dim_finish(d, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_dim_free(d: *mut CSiftStarDim) {
    // SAFETY: `d` is valid.
    let lazy = unsafe { (*d).lazy };
    if !lazy.is_null() {
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 2;
                a.p[0] = lazy;
                leaf_op_st(2, &mut a, eb)
            });
            (*d).lazy = ptr::null_mut();
        }
    }
    // SAFETY: `d` is valid.
    unsafe { sift_rs_star_dim_free_buffers(d) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_probe(
    d: *const CSiftStarDim,
    p: *const CSiftStarProbe,
    match_out: *mut u32,
) -> u32 {
    // SAFETY: `d` is valid.
    if !unsafe { (*d).lazy }.is_null() {
        let mut n = 0u32;
        // SAFETY: no Drop locals live across `pg_rs_call`.
        unsafe {
            pg_rs_call(ptr::null_mut(), |eb| {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = 3;
                a.p[0] = d.cast_mut().cast();
                a.p[1] = p.cast_mut().cast();
                a.p[2] = match_out.cast();
                let st = leaf_op_st(1, &mut a, eb);
                if st.is_ok() {
                    n = a.u[0] as u32;
                }
                st
            });
        }
        return n;
    }
    // SAFETY: `d`, `p`, `match_out` are valid.
    unsafe { sift_rs_star_probe(d, p, match_out) }
}

pub(super) unsafe fn extract_xdim_meta(
    in_p: *const CSiftStarIntersectIn,
    meta: &mut [CSiftStarXDimMeta; SIFT_STAR_MAX_DIMS],
    has_found: &mut [bool; SIFT_STAR_MAX_DIMS],
) -> c_int {
    // SAFETY: `in_p` and `(*in_p).x` are valid.
    let (x, found) = unsafe { (&*(*in_p).x, (*in_p).found) };
    let ndims = (x.ndims as usize).min(SIFT_STAR_MAX_DIMS);
    for d in 0..ndims {
        let xd = &x.dim[d];
        // SAFETY: `found` has `ndims` entries.
        has_found[d] = !unsafe { *found.add(d) }.is_null();
        meta[d].mode = xd.mode;
        meta[d].nkeys = xd.nkeys;
        let nk = (xd.nkeys as usize).min(SIFT_STAR_MAX_KEYS);
        for k in 0..nk {
            meta[d].kx[k] = xd.kx[k];
            meta[d].fsrc[k] = xd.fsrc[k];
            meta[d].fatt[k] = xd.fatt[k];
            meta[d].fdim[k] = xd.fdim[k];
            meta[d].fslot[k] = xd.fslot[k];
            meta[d].ftype[k] = xd.ftype[k];
            meta[d].ktype[k] = xd.ktype[k];
        }
    }
    ndims as c_int
}

pub(super) unsafe fn collect_xdim_meta(
    in_p: *const CSiftStarIntersectIn,
) -> (
    c_int,
    [CSiftStarXDimMeta; SIFT_STAR_MAX_DIMS],
    [bool; SIFT_STAR_MAX_DIMS],
) {
    let mut meta = [CSiftStarXDimMeta {
        mode: 0,
        nkeys: 0,
        kx: [0; SIFT_STAR_MAX_KEYS],
        fsrc: [0; SIFT_STAR_MAX_KEYS],
        fatt: [0; SIFT_STAR_MAX_KEYS],
        fdim: [0; SIFT_STAR_MAX_KEYS],
        fslot: [0; SIFT_STAR_MAX_KEYS],
        ftype: [0; SIFT_STAR_MAX_KEYS],
        ktype: [0; SIFT_STAR_MAX_KEYS],
    }; SIFT_STAR_MAX_DIMS];
    let mut has_found = [false; SIFT_STAR_MAX_DIMS];
    // SAFETY: `in_p` is valid.
    let ndims = unsafe { extract_xdim_meta(in_p, &mut meta, &mut has_found) };
    (ndims, meta, has_found)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_star_intersect_empty(in_p: *const CSiftStarIntersectIn) -> bool {
    // SAFETY: `in_p` is valid.
    let (ndims, meta, has_found) = unsafe { collect_xdim_meta(in_p) };
    // SAFETY: `in_p` fields are valid for `ndims`.
    unsafe {
        let inp = &*in_p;
        sift_rs_star_intersect_empty(
            ndims,
            meta.as_ptr(),
            inp.dim,
            inp.have,
            inp.pushes,
            has_found.as_ptr(),
            inp.budget,
        )
    }
}

#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_star_intersect_pushes(
    in_p: *const CSiftStarIntersectIn,
    src: u32,
    fit: bool,
    slot: *mut c_int,
    xdim: *mut *const CSiftAggXDim,
    dim: *mut *const CSiftStarDim,
    key: *mut c_int,
    push: *mut CSiftStarPush,
) -> c_int {
    let mut count = 0 as c_int;
    super::pg_call(|| {
        // SAFETY: `in_p` is valid.
        let (ndims, meta, has_found) = unsafe { collect_xdim_meta(in_p) };
        // SAFETY: `CSiftStarIntersectOut` is POD.
        let mut raw: [CSiftStarIntersectOut; SIFT_STAR_MAX_DIMS * SIFT_STAR_MAX_KEYS] =
            unsafe { core::mem::zeroed() };
        // SAFETY: `in_p` is valid.
        let inp = unsafe { &*in_p };
        // SAFETY: buffers are properly sized.
        let nraw = unsafe {
            sift_rs_star_intersect_pushes(
                ndims,
                meta.as_ptr(),
                inp.dim,
                inp.have,
                inp.pushes,
                has_found.as_ptr(),
                inp.budget,
                src,
                fit,
                raw.as_mut_ptr(),
            )
        };
        let mut n = 0usize;
        for item in raw.iter().take(nraw.max(0) as usize) {
            let di = item.dim_idx as usize;
            let k = item.key_idx as usize;
            // SAFETY: `di < ndims`.
            let xd = unsafe { &(*inp.x).dim[di] };
            // SAFETY: `di < ndims`.
            let dm = unsafe { inp.dim.add(di) };
            let mut out_p = item.push;
            if fit {
                let mut a = SiftPmLeafArgs::default();
                a.i[0] = if item.used { 4 } else { 5 };
                a.i[1] = item.key_idx as i64;
                a.p[0] = (xd as *const CSiftAggXDim).cast_mut().cast();
                a.p[1] = dm.cast_mut().cast();
                if item.used {
                    a.p[2] = (&raw const item.push).cast_mut().cast();
                    a.p[3] = (&raw mut out_p).cast();
                } else {
                    a.p[2] = (&raw mut out_p).cast();
                }
                leaf_op(1, &mut a)?;
                if a.u[0] == 0 {
                    continue;
                }
            } else if out_p.kind == SSP_NONE {
                continue;
            }
            // SAFETY: caller provides output arrays of sufficient size.
            unsafe {
                *slot.add(n) = if src == SAGG_SRC_ATTR {
                    xd.fatt[k]
                } else {
                    xd.fslot[k]
                };
                if !xdim.is_null() {
                    *xdim.add(n) = xd;
                }
                *dim.add(n) = dm;
                *key.add(n) = item.key_idx;
                *push.add(n) = out_p;
            }
            n += 1;
        }
        count = n as c_int;
        Ok(())
    });
    count
}

pub use super::agg2_shells_spill::*;
