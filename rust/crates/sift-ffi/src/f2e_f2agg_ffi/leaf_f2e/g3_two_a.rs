//! Rust leaf wrappers & migrated orchestration for `agg_two_core_ffi` (part A, replacing `f2_agg_pg_two_preagg.c`).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2c_preagg_derived_ffi::preagg_decl::SiftColDef;
use crate::f2e_f2agg_ffi::agg_totals::CAggAcc;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_DATUM_OP, A_ENV_GLOBALS, A_ERR_OP, A_EXPR_PRED, A_LIST_OP, A_MEM_ALLOC, A_MEM_TRACKER,
    A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE, A_STAT_PHASE, A_STORE_META, A_STR_NODE,
    A_SYSCACHE_OP, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c, pg_chunk_cx, pg_list_free,
    pg_list_len, pg_list_nth, pg_list_nth_oid, pg_mcxt_alloc, pg_mcxt_current, pg_mcxt_switch,
    pg_pfree, pg_repalloc,
};
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggDistRef;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggScanStats, CSiftAggSpec};
use crate::r3_aex_ffi::group_abi::CSiftMemTracker;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart};
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CMemoryContextCallback, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CSiftPartDict,
    CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPreaggCtx, CTwoPsStep,
};

pub(crate) unsafe fn sift_f2pg_two_mcxt_current() -> *mut HostMemCtx {
    unsafe { pg_mcxt_current() }
}
pub(crate) unsafe fn sift_f2pg_two_mcxt_switch(cx: *mut HostMemCtx) -> *mut HostMemCtx {
    unsafe { pg_mcxt_switch(cx) }
}
pub(crate) unsafe fn sift_f2pg_two_mcxt_alloc(
    cx: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { pg_mcxt_alloc(cx, bytes, align, zero, err) }
}
pub(crate) unsafe fn sift_f2pg_two_repalloc(
    p: *mut c_void,
    bytes: usize,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    unsafe { pg_repalloc(p, bytes, err) }
}
pub(crate) unsafe fn sift_f2pg_two_pfree(p: *mut c_void) {
    unsafe { pg_pfree(p) };
}
pub(crate) unsafe fn sift_f2pg_two_mcxt_reg_cb(
    cx: *mut HostMemCtx,
    cb: *mut CMemoryContextCallback,
) {
    let a = unsafe {
        F2AggLeafArgs::ws(5, 0)
            .ps([cx.cast(), cb.cast()])
            .qa(A_MEM_ALLOC)
    };
}
pub(crate) unsafe fn sift_f2pg_two_chunk_cx(p: *mut c_void) -> *mut HostMemCtx {
    unsafe { pg_chunk_cx(p) }
}
pub(crate) unsafe fn sift_f2pg_two_err_op(op: c_int, msg: *const c_char, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(op as u32, 0).ps([msg.cast_mut().cast()]);
    unsafe { call_a(A_ERR_OP, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_list_copy(
    list: *const c_void,
    is_oid: bool,
    out: *mut c_void,
    max_n: c_int,
) -> c_int {
    let n = unsafe { pg_list_len(list) };
    let take = n.min(max_n);
    for i in 0..take {
        if is_oid {
            unsafe { *out.cast::<u32>().add(i as usize) = pg_list_nth_oid(list, i) };
        } else {
            unsafe { *out.cast::<*mut c_void>().add(i as usize) = pg_list_nth(list, i) };
        }
    }
    n
}
pub(crate) unsafe fn sift_f2pg_two_list_lappend(
    cx: *mut HostMemCtx,
    list: *mut c_void,
    elem: *mut c_void,
    uniq: bool,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let old = if !cx.is_null() {
        unsafe { pg_mcxt_switch(cx) }
    } else {
        ptr::null_mut()
    };
    let mut a = F2AggLeafArgs::ws(if uniq { 8 } else { 5 }, 0).ps([list, elem]);
    let st = unsafe { call_a(A_LIST_OP, &mut a, err) };
    if !cx.is_null() {
        unsafe { pg_mcxt_switch(old) };
    }
    if st != SiftStatus::Ok { list } else { a.p[0] }
}
pub(crate) unsafe fn sift_f2pg_two_list_free(list: *mut c_void) {
    unsafe { pg_list_free(list) };
}
pub(crate) unsafe fn sift_f2pg_two_list_expr_type(list: *const c_void, idx: c_int) -> u32 {
    let a = unsafe {
        F2AggLeafArgs::ws(3, 0)
            .ps([unsafe { pg_list_nth(list, idx) }])
            .qa(A_NODE_UNPACK)
    };
    a.w[0]
}
pub(crate) unsafe fn sift_f2pg_two_list_nth_ptr(list: *const c_void, idx: c_int) -> *mut c_void {
    unsafe { pg_list_nth(list, idx) }
}
pub(crate) unsafe fn sift_f2pg_two_tupdesc_atttypid(desc: *mut c_void, att: c_int) -> u32 {
    let a = unsafe { F2AggLeafArgs::ws(9, att).ps([desc]).qa(A_REL_META) };
    a.w[0]
}
pub(crate) unsafe fn sift_f2pg_two_rel_id(rel: *mut c_void) -> u32 {
    if rel.is_null() {
        return 0;
    }
    let a = unsafe { F2AggLeafArgs::default().ps([rel]).qa(A_REL_META) };
    a.w[0]
}
pub(crate) unsafe fn sift_f2pg_two_rel_open(oid: u32, err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = F2AggLeafArgs::default().ws_arr([2, oid]).ss_arr([1]);
    if unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_rel_close(rel: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(8, 1).ps([rel]);
    unsafe { call_a(A_REL_OPEN_CLOSE, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_rel_nblocks(rel: *mut c_void, err: *mut SiftErrBuf) -> f64 {
    let mut a = F2AggLeafArgs::default().ps([rel]).bs_arr([true]);
    if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
        return 0.0;
    }
    a.u[0] as f64
}
pub(crate) unsafe fn sift_f2pg_two_rel_tuples(rel: *mut c_void) -> f64 {
    let a = unsafe { F2AggLeafArgs::default().ps([rel]).qa(A_REL_META) };
    a.f[0]
}
pub(crate) unsafe fn sift_f2pg_two_rel_index_heap_oid(rel: *mut c_void) -> u32 {
    let a = unsafe { F2AggLeafArgs::default().ps([rel]).qa(A_REL_META) };
    a.w[2]
}
pub(crate) unsafe fn sift_f2pg_two_rel_has_emb_preagg(rel: *mut c_void) -> bool {
    let a = unsafe { F2AggLeafArgs::ws(1, 0).ps([rel]).qa(A_STORE_META) };
    a.b[0]
}
pub(crate) unsafe fn sift_f2pg_two_work_mem_budget() -> u64 {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.u[1].min(a.u[3])
}
pub(crate) unsafe fn sift_f2pg_two_exact_float() -> bool {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.b[5]
}
pub(crate) unsafe fn sift_f2pg_two_agg_force() -> bool {
    let a = unsafe { F2AggLeafArgs::default().qa(A_ENV_GLOBALS) };
    a.b[1]
}
pub(crate) unsafe fn sift_f2pg_two_rstat_inc(which: c_int, delta: u64) {
    let a = unsafe { F2AggLeafArgs::ws(4, which).us_arr([delta]).qa(A_STAT_PHASE) };
}
pub(crate) unsafe fn sift_f2pg_two_validation_visit() {
    let a = unsafe { F2AggLeafArgs::ws(0, 70).qa(A_STAT_PHASE) };
}
pub(crate) unsafe fn sift_f2pg_two_type_info(
    typid: u32,
    base_out: *mut u32,
    typlen_out: *mut i16,
    typbyval_out: *mut bool,
    err: *mut SiftErrBuf,
) {
    let mut b = F2AggLeafArgs::default().ws_arr([0, typid]);
    if unsafe { call_a(A_TYPE_OP, &mut b, err) } != SiftStatus::Ok {
        return;
    }
    let bt = b.w[0];
    let mut ti = F2AggLeafArgs::default().ws_arr([3, bt]);
    if unsafe { call_a(A_TYPE_OP, &mut ti, err) } != SiftStatus::Ok {
        return;
    }
    unsafe {
        *base_out = bt;
        *typlen_out = ti.s[0] as i16;
        *typbyval_out = ti.b[0];
    }
}
pub(crate) unsafe fn sift_f2pg_two_acc_combine(
    op: u8,
    nan: u8,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) {
    unsafe {
        crate::agg_pwt_ffi::inline_helpers::sift_agg_acc_combine(
            u32::from(op),
            u32::from(nan),
            d.cast(),
            s.cast(),
        )
    };
}
pub(crate) unsafe fn sift_f2pg_two_agg_par_meta(
    a_call: *const CSiftAggCall,
    is_gen: *mut bool,
    ext: *mut bool,
    ovf: *mut bool,
    op: *mut u8,
    nan: *mut u8,
) {
    let a =
        unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(202, 2, 5, &[a_call.cast_mut().cast()]) };
    unsafe {
        *is_gen = a.b[0];
        *ext = a.b[1];
        *ovf = a.b[2];
        *op = a.w[0] as u8;
        *nan = a.w[1] as u8;
    }
}
pub(crate) unsafe fn sift_f2pg_two_set_covers_i64(
    keys: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
) -> bool {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([2, n])
            .ss_arr([6])
            .is_arr([lo, hi])
            .ps([keys.cast_mut().cast()])
            .qc(202)
    };
    a.b[0]
}
pub(crate) unsafe fn sift_f2pg_two_col_def_is_wide(d: *const SiftColDef) -> bool {
    let a = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qb(106, 1, 4, &[d.cast_mut().cast()]) };
    a.b[0]
}
pub(crate) unsafe fn sift_f2pg_two_part_cube_stats(
    pp: *const CPreaggPart,
    k: c_int,
    out: *mut CSiftPreaggCubeStats,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([3])
            .ss_arr([1, k])
            .ps([pp.cast_mut().cast(), out.cast()])
            .qb(103)
    };
}
pub(crate) unsafe fn sift_f2pg_two_note_elem_hit(
    st: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    cube: c_int,
    stats: *mut CSiftAggScanStats,
) {
    let a = unsafe {
        F2AggLeafArgs::default()
            .ws_arr([5])
            .ss_arr([2, cube])
            .ps([st.cast(), o.cast_mut().cast(), stats.cast()])
            .qb(103)
    };
}
pub(crate) unsafe fn sift_f2pg_two_eev_cols(eev: *mut c_void) -> u64 {
    if eev.is_null() {
        0
    } else {
        unsafe { crate::unnest_pg::test_eval::sift_agg_elem_eval_cols(eev) }
    }
}
pub(crate) unsafe fn sift_f2pg_two_make_slot(d: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(9, 15).ps([d]);
    if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_make_ecxt(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(2, 14).bs_arr([true]);
    if unsafe { call_c(201, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_init_expr(
    l: *const c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::ws(2, 4).ps([unsafe { pg_list_nth(l, idx) }]);
    if unsafe { call_c(201, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_cache_close(c: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(0, 11).ps([c]);
    unsafe { call_c(202, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_stored_candidates(
    h: *mut c_void,
    p: u32,
    v: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, p])
        .ss_arr([19])
        .ps([h, v.cast_mut()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_stored_open(
    s: *mut CSiftPreaggStored,
    h: *mut c_void,
    b: *mut c_void,
    o: u32,
    q: *const c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, o])
        .ss_arr([15, gl])
        .ps([s.cast(), h, b, q.cast_mut()]);
    unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
}
pub(crate) unsafe fn sift_f2pg_two_stored_open_shared(
    h: *mut c_void,
    b: *mut c_void,
    q: *const c_void,
    gl: c_int,
    v: *const *const c_void,
    nv: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a =
        F2AggLeafArgs::default()
            .ss_arr([15, gl, nv])
            .ps([h, b, q.cast_mut(), v.cast_mut().cast()]);
    if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0]
}
pub(crate) unsafe fn sift_f2pg_two_stored_can_open(
    h: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    q: *const c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default()
        .ss_arr([16, gl])
        .ps([h, b, d, q.cast_mut()]);
    unsafe { call_c(202, &mut a, err) == SiftStatus::Ok && a.b[0] }
}
pub(crate) unsafe fn sift_f2pg_two_stored_residual(
    s: *const CSiftPreaggStored,
    sp: *const CSiftAggSpec,
    _err: *mut SiftErrBuf,
) -> *const CSiftAggSpec {
    unsafe {
        crate::f2e_f2agg_ffi::preagg_core_ffi::source_ledger::sift_preagg_stored_residual(
            s.cast(),
            sp,
        )
    }
}
pub(crate) unsafe fn sift_f2pg_two_stored_elem_record(
    s: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    let mut a = F2AggLeafArgs::ws(5, 17).ps([s.cast(), o.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}
pub(crate) unsafe fn sift_f2pg_two_derived_open_query(
    r: *mut c_void,
    p: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut SiftDerivedListPart {
    let mut a = F2AggLeafArgs::ws(0, 18).ps([r, p.cast_mut()]);
    if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}
pub(crate) unsafe fn sift_f2pg_two_part_dict_load(
    r: *mut c_void,
    p: *const c_void,
    l: c_int,
    k: u8,
    err: *mut SiftErrBuf,
) -> *const CSiftPartDict {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5, u32::from(k)])
        .ss_arr([l])
        .ps([r, p.cast_mut()]);
    if unsafe { call_b(102, &mut a, err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.p[0].cast()
}
pub(crate) unsafe fn sift_f2pg_two_preagg_record_open(
    s: *const CSiftPreaggStored,
    r: *mut c_void,
    p: *const c_void,
    rec: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const CPreaggPart {
    unsafe { super::map_b::sift_pg_map_record_open(s, r, p, rec, o, err) }
}
pub(crate) unsafe fn sift_f2pg_two_gran_dist_read(
    _r: *mut c_void,
    g: *const CPreaggGran,
    rf: *const CSiftPreaggDistRef,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    let mut a = F2AggLeafArgs::ws(4, 0).ps([g.cast_mut().cast(), rf.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}
pub(crate) unsafe fn sift_f2pg_two_sort_stored(c: *mut CTwoPreaggCtx, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(0, 13).ps([c.cast()]);
    unsafe { call_c(202, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_par_pool_wait(err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(0, 14);
    unsafe { call_c(202, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_gran_nulls_read<G>(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    o: *mut G,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default().ss_arr([19, c]).ws_arr([0, s]).ps([
        r,
        pp.cast_mut().cast(),
        o.cast(),
    ]);
    unsafe { call_c(202, &mut a, err) == SiftStatus::Ok && a.b[0] }
}
pub(crate) unsafe fn sift_f2pg_two_cube_skipped_grans(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([5])
        .ss_arr([14, c])
        .ps([r, pp.cast_mut().cast()]);
    if unsafe { call_b(103, &mut a, err) } != SiftStatus::Ok {
        return 0;
    }
    a.w[0]
}
pub(crate) unsafe fn sift_f2pg_two_dist_span_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    let mut a = F2AggLeafArgs::ws(0, 20)
        .us_arr([off, len])
        .ps([r, pp.cast_mut().cast()]);
    if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.p[0].cast()
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_gran_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    b: bool,
    sp: *const crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec,
    o: *mut CPreaggGran,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default();
    if !b {
        a.s[0] = 21;
        a.s[1] = c;
        a.w[1] = s;
        a.p[0] = r;
        a.p[1] = pp.cast_mut().cast();
        a.p[2] = sp.cast_mut().cast();
        a.p[3] = o.cast();
        unsafe { call_c(202, &mut a, err) };
    } else if !sp.is_null() {
        a.w[0] = 5;
        a.s[0] = 12;
        a.s[1] = c;
        a.w[1] = s;
        a.p[0] = r;
        a.p[1] = pp.cast_mut().cast();
        a.p[2] = sp.cast_mut().cast();
        a.p[3] = o.cast();
        unsafe { call_b(103, &mut a, err) };
    } else {
        a.w[0] = 5;
        a.s[0] = 11;
        a.s[1] = c;
        a.w[1] = s;
        a.p[0] = r;
        a.p[1] = pp.cast_mut().cast();
        a.p[2] = o.cast();
        unsafe { call_b(103, &mut a, err) };
    }
}
pub(crate) unsafe fn sift_f2pg_two_misc_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(0, 22 + op).ps([a0, b0]);
    if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok {
        return false;
    }
    if op == 6 || op == 8 { a.b[0] } else { true }
}
