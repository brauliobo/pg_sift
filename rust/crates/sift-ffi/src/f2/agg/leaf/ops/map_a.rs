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

pub(crate) unsafe fn sift_pg_map_my_pid() -> u32 {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.w[5]
}

pub(crate) unsafe fn sift_pg_map_force_agg() -> bool {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.b[1]
}

pub(crate) unsafe fn sift_pg_map_granule_rows() -> u32 {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.w[3]
}

pub(crate) unsafe fn sift_pg_map_chunk_cx(p: *const c_void) -> *mut HostMemCtx {
    unsafe { pg_chunk_cx(p) }
}

pub(crate) unsafe fn sift_pg_map_list_len(l: *const c_void) -> c_int {
    unsafe { pg_list_len(l) }
}

pub(crate) unsafe fn sift_pg_map_list_nth(l: *const c_void, idx: c_int) -> *mut c_void {
    unsafe { pg_list_nth(l, idx) }
}

pub(crate) unsafe fn sift_pg_map_list_append(
    l: *mut c_void,
    item: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(5, 0).ps([l, item]);
    if unsafe { call_a(A_LIST_OP, &mut a, err) } != SiftStatus::Ok {
        return l;
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_var_attno(v: *const c_void) -> c_int {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ps([v.cast_mut()])
            .qa(A_NODE_UNPACK)
    };
    a.s[2]
}

pub(crate) unsafe fn sift_pg_map_base_type(typid: u32) -> u32 {
    let a = unsafe { F2AggLeafArgs::default().ws_arr([0, typid]).qa(A_TYPE_OP) };
    a.w[0]
}

pub(crate) unsafe fn sift_pg_map_index_has_pred(idx: *mut c_void) -> bool {
    let a = unsafe { F2AggLeafArgs::ws(1, 0).ps([idx]).qa(A_REL_META) };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_sink_is_scope(sink: *const c_void) -> bool {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(104, 5, 0, &[sink.cast_mut()]) };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_float_overflow(err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(1, 0);
    unsafe { call_a(A_ERR_OP, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_span_unref(s: *mut c_void) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(103, 5, 0, &[s]) };
}

pub(crate) unsafe fn sift_pg_map_span_ref(s: *mut c_void) {
    let _a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(103, 5, 1, &[s]) };
}

pub(crate) unsafe fn sift_pg_map_note_elem_hit(
    s: *const c_void,
    o: *const CSiftF2GranOffer,
    cube: c_int,
    stats: *mut c_void,
) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([5])
            .ss_arr([2, cube])
            .ps([s.cast_mut(), o.cast_mut().cast(), stats])
            .qb(103)
    };
}

pub(crate) unsafe fn sift_pg_map_cell_count_get<T>(
    c: *const c_void,
    k: c_int,
    slot: u32,
    out: *mut T,
) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([5, slot])
            .ss_arr([3, k])
            .ps([c.cast_mut(), out.cast()])
            .qb(103)
    };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_record_covers_offer(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> bool {
    let a = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::qb(
            103,
            5,
            4,
            &[st.cast_mut(), rec.cast_mut().cast(), o.cast_mut().cast()],
        )
    };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_part_cube_stats<O>(cubes: *const c_void, k: c_int, out: *mut O) {
    let _a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([1, k])
            .ps([cubes.cast_mut().cast(), out.cast()])
            .qb(103)
    };
}

pub(crate) unsafe fn sift_pg_map_rel_has_embedded_preagg(rel: *mut c_void) -> bool {
    let a = unsafe { F2AggLeafArgs::ws(1, 0).ps([rel]).qa(A_STORE_META) };
    a.b[0]
}

pub(crate) unsafe fn sift_pg_map_elem_eval(
    eev: *mut c_void,
    ev: *const CSiftVec,
    n: u32,
    keep: *mut u64,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ws_arr([1, n]).ss_arr([1]).ps([
        eev,
        ev.cast_mut().cast(),
        keep.cast(),
    ]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_un_emit_derive_all(
    em: *const c_void,
    n: u32,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ws_arr([2, n]).ps([em.cast_mut()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_un_emit_derive(
    em: *const c_void,
    k: c_int,
    is_pg: bool,
    n: u32,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([2, n])
        .ss_arr([if is_pg { 1 } else { 2 }, k])
        .ps([em.cast_mut()]);
    unsafe { call_b(104, &mut a, err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_map_group_update_dist<B>(
    g: *mut c_void,
    da: *const c_int,
    nd: c_int,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    af: bool,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ss_arr([5, nd]).bs_arr([af]).ps([
        g,
        da.cast_mut().cast(),
        bs.cast_mut().cast(),
        kv.cast_mut().cast(),
        av.cast_mut().cast(),
    ]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_group_update_cells<B>(
    g: *mut c_void,
    bs: *const B,
    kv: *const *mut CSiftVec,
    av: *const *mut CSiftVec,
    acc: *const c_void,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::ws(0, 1).ps([
        g,
        bs.cast_mut().cast(),
        kv.cast_mut().cast(),
        av.cast_mut().cast(),
        acc.cast_mut().cast(),
    ]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_dist_read<G, R>(
    g: *const G,
    r: *const R,
    err: *mut SiftErrBuf,
) -> *const u8 {
    let mut a = F2AggLeafArgs::ws(4, 0).ps([g.cast_mut().cast(), r.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}

pub(crate) unsafe fn sift_pg_map_dist_values<R>(
    r: *const R,
    b: *const u8,
    dv: *mut i64,
    cap: u32,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a = F2AggLeafArgs::default().ws_arr([4, cap]).ss_arr([2]).ps([
        r.cast_mut().cast(),
        b.cast_mut().cast(),
        dv.cast(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.w[0]
}

pub(crate) unsafe fn sift_pg_map_dist_batch_read<G, R>(
    g: *const G,
    refs: *const *const R,
    n: c_int,
    bufs: *mut *const u8,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ws_arr([4]).ss_arr([1, n]).ps([
        g.cast_mut().cast(),
        refs.cast_mut().cast(),
        bufs.cast(),
    ]);
    unsafe { call_b(103, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_eval_jexpr<B, O>(
    pg: *mut c_void,
    ins: *const *const CSiftVec,
    bs: *const B,
    out: *mut O,
    err: *mut SiftErrBuf,
) {
    let mut a =
        F2AggLeafArgs::ws(2, 3).ps([pg, ins.cast_mut().cast(), bs.cast_mut().cast(), out.cast()]);
    unsafe { call_b(104, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_gran_wire_len(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([5, cube])
        .ps([rel, pp.cast_mut()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.u[0]
}

pub(crate) unsafe fn sift_pg_map_gran_live_dirty(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    bloom: u64,
    inputs: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(5, 6).us_arr([bloom]).ps([
        st.cast_mut(),
        rec.cast_mut().cast(),
        o.cast_mut().cast(),
        inputs.cast_mut(),
    ]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_part_open_desc(
    rel: *mut c_void,
    desc: *const c_void,
    err: *mut SiftErrBuf,
) -> *const c_void {
    let mut a = F2AggLeafArgs::ws(4, 0)
        .bs_arr([true])
        .ps([rel, desc.cast_mut()]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_cell_counts_read(
    idx: *mut c_void,
    part: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(5, 7).ps([idx, part.cast_mut()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_stored_implied_preds(
    st: *const c_void,
    rel: *mut c_void,
    sch: *const c_void,
    preds: *const c_void,
    npred: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default().ws_arr([5]).ss_arr([8, npred]).ps([
        st.cast_mut(),
        rel,
        sch.cast_mut(),
        preds.cast_mut(),
    ]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}

pub(crate) unsafe fn sift_pg_map_stored_sort<Q>(
    list: *mut c_void,
    pref: u32,
    heap: *mut c_void,
    base: *mut c_void,
    req: *const Q,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default().ws_arr([5, pref]).ss_arr([9]).ps([
        list,
        heap,
        base,
        req.cast_mut().cast(),
    ]);
    unsafe { call_b(103, &mut a, err) };
}

pub(crate) unsafe fn sift_pg_map_derived_list_gran_ok(
    d: *const c_void,
    pb: *const c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 0).ps([d.cast_mut(), pb.cast_mut(), o.cast_mut().cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_derived_list_granule_current(
    lb: *mut c_void,
    d: *const c_void,
    o: *const CSiftF2GranOffer,
    rec: *const c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 1).ps([lb, d.cast_mut(), o.cast_mut().cast(), rec.cast_mut()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_rows_known(
    vet: *mut c_void,
    vis: *mut c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(6, 3).ps([vet, vis, o.cast_mut().cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_dead_baked(
    st: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        F2AggLeafArgs::ws(5, 10).ps([st.cast_mut(), rec.cast_mut().cast(), o.cast_mut().cast()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_map_vqual_absence(
    vq: *const c_void,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> ZoneVerdict {
    let mut a = F2AggLeafArgs::ws(6, 4).ps([vq.cast_mut(), o.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ZoneVerdict::ZMaybe;
    }
    match a.w[0] {
        0 => ZoneVerdict::ZNone,
        1 => ZoneVerdict::ZAll,
        _ => ZoneVerdict::ZMaybe,
    }
}

pub(crate) unsafe fn sift_pg_map_gran_read_view<O>(
    rel: *mut c_void,
    pp: *const c_void,
    cube: c_int,
    slot: u32,
    out: *mut O,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, slot])
        .ss_arr([11, cube])
        .ps([rel, pp.cast_mut().cast(), out.cast()]);
    unsafe { call_b(103, &mut a, err) };
}
