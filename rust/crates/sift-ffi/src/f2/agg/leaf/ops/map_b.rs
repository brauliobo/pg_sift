//! Rust leaf wrappers & migrated orchestration for `map_*` (replacing `f2_agg_pg_f2e_map.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{CStr, c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{
    SAGG_C_F64, SAGG_C_TEXT, SAGG_COUNT_STAR, SIFT_CELL_INT, SIFT_VEC_LEN, SIFT_VEC_WORDS,
    SVEC_DATUM, SVEC_STRVIEW,
};
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::pg::{
    BOOLOID, BYTEAOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, INVALID_BUFFER, JSONBOID, TEXTOID,
};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::am_table_ffi::col_api::SiftColSchema;
use crate::f2_part_l0_ffi::zone_verdict::{SiftColPred, ZoneVerdict};
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_BMS_OP, A_ENV_GLOBALS, A_ERR_OP, A_EXPR_PRED, A_LIST_OP, A_MEM_TRACKER, A_NODE_UNPACK,
    A_REL_META, A_REL_OPEN_CLOSE, A_STORE_META, A_STR_NODE, A_TYPE_OP, F2AggLeafArgs, call_a,
    call_b, pg_bms_free, pg_chunk_cx, pg_list_free, pg_list_len, pg_list_nth,
};
use crate::f2e_f2agg_ffi::map_contract_ffi::CMapPartDict;
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggDistRef;
use crate::f2e_f2agg_ffi::preagg_core_ffi::abi::CSiftPreaggIndexSpec;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_source_preds::CSiftPreaggBindLayout;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;

use crate::f2::agg::consts::FIRST_LOW_INVALID_HEAP_ATTNUM;
use crate::f2::agg::consts::INDEX_VAR;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_ELEM_VATT;
use crate::f2::agg::consts::SIFT_AM_PREAGG;
use crate::f2::agg::consts::SIFT_DICT_KIND_STR;
use crate::f2::agg::consts::SPK_STR;
use crate::f2::agg::consts::SPO_EQ;
const SIFT_BUDGET_WORK_MEM: i32 = 0;

pub(crate) unsafe fn sift_pg_map_pgexpr_vars(
    expr: *const c_void,
    vars_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(2, 4).ps([expr.cast_mut()]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe { *vars_out = a.p[1] };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_month_invariant_derive(
    spec: *const CSiftAggSpec,
    k: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([6, k])
        .ps([spec.cast_mut().cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_pgexpr_of<S, I, P>(
    spec: *const S,
    d: *const c_void,
    it: *const I,
    pin: *const P,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(2, 5).ps([
        spec.cast_mut().cast(),
        d.cast_mut().cast(),
        it.cast_mut().cast(),
        pin.cast_mut().cast(),
    ]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_month_expr_jexpr(
    spec: *const CSiftAggSpec,
    jslot: c_int,
    rdim: c_int,
    u: *mut u32,
    rc: *mut c_int,
    ivp: *mut c_int,
    civ: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([7, jslot, rdim])
        .ps([
            spec.cast_mut().cast(),
            u.cast(),
            rc.cast(),
            ivp.cast(),
            civ.cast(),
        ]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_month_expr_derive(
    spec: *const CSiftAggSpec,
    didx: c_int,
    rdim: c_int,
    u: *mut u32,
    ivp: *mut c_int,
    civ: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2])
        .ss_arr([8, didx, rdim])
        .ps([spec.cast_mut().cast(), u.cast(), ivp.cast(), civ.cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_elem_cells_ok_f2(
    spec: *const CSiftAggSpec,
    eev: *const c_void,
    dims: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(1, 3).ps([spec.cast_mut().cast(), eev.cast_mut(), dims.cast()]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_elem_eval_open(
    quals: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(1, 2).ps([quals]);
    if unsafe { call_b(104, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_family_meta_read<O>(
    idx: *mut c_void,
    part: *const c_void,
    out: *mut O,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(3, 3).ps([idx, part.cast_mut(), out.cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_read_projected<G>(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    rs: *const CSiftPreaggReadSpec,
    g: *mut G,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([12, cube])
        .ps([rel, pp.cast_mut().cast(), rs.cast_mut().cast(), g.cast()]);
    unsafe { call_b(103, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_exceeds_budget(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    ls: *const CSiftPreaggReadSpec,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([13, cube])
        .ps([rel, pp.cast_mut(), ls.cast_mut().cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_where_bin_mask<P, C>(
    eev: *const c_void,
    bcol: c_int,
    cb: unsafe extern "C" fn(*const P, *const C, *mut u8) -> bool,
    cd: *const CSiftPreaggCubeDesc,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default().ws_arr([1]).ss_arr([4, bcol]).ps([
        eev.cast_mut(),
        cb as usize as *mut c_void,
        cd.cast_mut().cast(),
        out.cast(),
    ]);
    unsafe { call_b(104, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_vqual_bind<E, S>(
    eb: *mut E,
    spec: *const S,
    o: *const CSiftF2GranOffer,
    rdim: *const c_void,
    rl: c_int,
    np: c_int,
    vqe: *mut c_void,
    bcx: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([6])
        .ss_arr([5, rl, np])
        .ps([
            eb.cast(),
            spec.cast_mut().cast(),
            o.cast_mut().cast(),
            rdim.cast_mut(),
            vqe,
            bcx,
        ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_cube_skipped_grans(
    rel: *mut c_void,
    cubes: *const c_void,
    k: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([14, k])
        .ps([rel, cubes.cast_mut()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.w[0]
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_injective(
    spec: *const CSiftAggSpec,
    em: *const c_void,
    eev: *const c_void,
    pipe: *const c_void,
    dict: *const c_void,
    bcx: *mut c_void,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 6).ps([
        spec.cast_mut().cast(),
        em.cast_mut(),
        eev.cast_mut(),
        pipe.cast_mut(),
        dict.cast_mut(),
        bcx,
        keep.cast(),
    ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_stored_open(
    st: *mut c_void,
    heap: *mut c_void,
    base: *mut c_void,
    oid: u32,
    fq: *mut c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, oid])
        .ss_arr([15, gl])
        .ps([st, heap, base, fq]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_derived_list_bind_part<O>(
    lb: *mut c_void,
    o: *const CSiftF2GranOffer,
    rel: *mut c_void,
    part: *const c_void,
    st: *mut c_void,
    rec: *const SiftDerivedRecord,
    err: *mut SiftErrBuf,
) -> *mut O {
    let mut a = F2AggLeafArgs::ws(6, 2).ps([
        lb.cast(),
        o.cast_mut().cast(),
        rel,
        part.cast_mut(),
        st.cast(),
        rec.cast_mut().cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_record_open<S, O>(
    st: *const S,
    rel: *mut c_void,
    part: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const O {
    let mut a = F2AggLeafArgs::ws(5, 16).ps([
        st.cast_mut().cast(),
        rel,
        part.cast_mut(),
        rec.cast_mut().cast(),
        o.cast_mut().cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_two_filter_dims_ok<S, X>(
    spec: *const S,
    ext: *mut X,
    ld: *mut u32,
    dl: *mut c_int,
    mr: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let _ = err;
    unsafe {
        crate::unnest_pg::cells_two_dead::sift_agg_two_filter_dims_ok(
            spec.cast(),
            -1,
            ext.cast(),
            ld,
            dl,
            mr,
        )
    }
}

pub(crate) unsafe fn sift_pg_map_stored_elem_record(
    st: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    let mut a = F2AggLeafArgs::ws(5, 17).ps([st, o.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_mem_init_validation(tr: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::default()
        .ps([tr, c"sift map lookup validation".as_ptr().cast_mut().cast()])
        .bs_arr([true])
        .ss_arr([SIFT_BUDGET_WORK_MEM, 1, 1]);
    unsafe { call_a(A_MEM_TRACKER, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_cover_parts<M>(
    heap: *mut c_void,
    host: *mut c_void,
    snap: *mut c_void,
    rtr: *const c_void,
    st: *mut c_void,
    sk: *mut *const u64,
    nsk: *mut c_int,
    m: *mut M,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut a = F2AggLeafArgs::ws(5, 18).ps([
        heap,
        host,
        snap,
        rtr.cast_mut(),
        st,
        sk.cast(),
        nsk.cast(),
        m.cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0]
}
