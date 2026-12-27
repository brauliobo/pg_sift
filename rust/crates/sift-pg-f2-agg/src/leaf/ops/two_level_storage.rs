use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf;

use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};

use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CMemoryContextCallback, CSiftPartDict, CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPreaggCtx,
};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggCall, CSiftAggScanStats, CSiftAggSpec,
};
use sift_pg_f2_scope::preagg::decl::SiftColDef;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf::A_ERR_OP;
use sift_pg_f2_storage::storage::leaf::A_LIST_OP;
use sift_pg_f2_storage::storage::leaf::F2AggLeafArgs;
use sift_pg_f2_storage::storage::leaf::call_a;
use sift_pg_f2_storage::storage::leaf::call_b;
use sift_pg_f2_storage::storage::leaf::call_c;
use sift_pg_f2_storage::storage::leaf::pg_chunk_cx;
use sift_pg_f2_storage::storage::leaf::pg_list_free;
use sift_pg_f2_storage::storage::leaf::pg_list_len;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;
use sift_pg_f2_storage::storage::leaf::pg_list_nth_oid;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_current;
use sift_pg_f2_storage::storage::leaf::pg_mcxt_switch;
use sift_pg_f2_storage::storage::leaf::pg_pfree;
use sift_pg_f2_storage::storage::leaf::pg_register_reset;
use sift_pg_f2_storage::storage::leaf::pg_repalloc;
use sift_pg_f2_storage::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart};

pub(crate) fn sift_f2pg_two_mcxt_current() -> *mut HostMemCtx {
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
    unsafe { pg_register_reset(cx, cb.cast()) };
}
pub(crate) unsafe fn sift_f2pg_two_chunk_cx(p: *mut c_void) -> *mut HostMemCtx {
    unsafe { pg_chunk_cx(p) }
}
pub(crate) unsafe fn sift_f2pg_two_err_op(op: c_int, msg: *const c_char, err: *mut SiftErrBuf) {
    let mut a = F2AggLeafArgs::ws(op as u32, 0).ptrs((msg.cast_mut(),));
    unsafe { call_a(A_ERR_OP, &mut a, err) };
}
pub(crate) unsafe fn sift_f2pg_two_list_copy(
    list: *const PgList,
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
    list: *mut PgList,
    elem: *mut c_void,
    uniq: bool,
    err: *mut SiftErrBuf,
) -> *mut PgList {
    let old = if !cx.is_null() {
        unsafe { pg_mcxt_switch(cx) }
    } else {
        ptr::null_mut()
    };
    let mut a = F2AggLeafArgs::ws(if uniq { 8 } else { 5 }, 0).ptrs((list, elem));
    let st = unsafe { call_a(A_LIST_OP, &mut a, err) };
    if !cx.is_null() {
        unsafe { pg_mcxt_switch(old) };
    }
    if st != SiftStatus::Ok {
        list
    } else {
        a.p[0].cast()
    }
}
pub(crate) unsafe fn sift_f2pg_two_list_free(list: *mut PgList) {
    unsafe { pg_list_free(list) };
}
pub(crate) unsafe fn sift_f2pg_two_list_expr_type(list: *const c_void, idx: c_int) -> u32 {
    let a = unsafe { leaf::primitives::ExprType::new(3, pg_list_nth(list.cast(), idx)).query() };
    a.oid0
}
pub(crate) unsafe fn sift_f2pg_two_list_nth_ptr(list: *const PgList, idx: c_int) -> *mut c_void {
    unsafe { pg_list_nth(list, idx) }
}
pub(crate) unsafe fn sift_f2pg_two_tupdesc_atttypid(
    desc: *mut sift_abi::PgTupleDesc,
    att: c_int,
) -> u32 {
    let a = unsafe { leaf::primitives::TupleDescAttr::new(9, att, desc.cast()).query() };
    a.oid0
}
pub(crate) unsafe fn sift_f2pg_two_rel_id(rel: *mut HostRel) -> u32 {
    if rel.is_null() {
        return 0;
    }
    let a = unsafe { leaf::primitives::RelationGetDescr::new(rel.cast()).query() };
    a.oid0
}
pub(crate) unsafe fn sift_f2pg_two_rel_open(oid: u32, err: *mut SiftErrBuf) -> *mut HostRel {
    let mut a = leaf::primitives::RelationOpen::new(oid, 1);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_rel_close(rel: *mut HostRel, err: *mut SiftErrBuf) {
    let mut a = leaf::primitives::RelationClose {
        index0: 1,
        arg0: rel.cast(),
    };
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2pg_two_rel_nblocks(rel: *mut HostRel, err: *mut SiftErrBuf) -> f64 {
    let mut a = leaf::primitives::RelationGetDescr {
        arg0: rel.cast(),
        flag0: true,
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0.0;
    }
    a.value0 as f64
}
pub(crate) unsafe fn sift_f2pg_two_rel_tuples(rel: *mut HostRel) -> f64 {
    let a = unsafe { leaf::primitives::RelationGetDescr::new(rel.cast()).query() };
    a.cost0
}
pub(crate) unsafe fn sift_f2pg_two_rel_index_heap_oid(rel: *mut HostRel) -> u32 {
    let a = unsafe { leaf::primitives::RelationGetDescr::new(rel.cast()).query() };
    a.oid2
}
pub(crate) unsafe fn sift_f2pg_two_rel_has_emb_preagg(rel: *mut HostRel) -> bool {
    let a = unsafe { leaf::primitives::F2RelHasEmbeddedPreagg::new(rel.cast()).query() };
    a.flag0
}
pub(crate) fn sift_f2pg_two_work_mem_budget() -> u64 {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    a.value1.min(a.value3)
}
pub(crate) fn sift_f2pg_two_exact_float() -> bool {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    a.flag5
}
pub(crate) fn sift_f2pg_two_agg_force() -> bool {
    let a = unsafe { leaf::primitives::Catalog230::default().query() };
    a.flag1
}
#[inline(always)]
pub(crate) fn sift_f2pg_two_rstat_inc(which: c_int, delta: u64) {
    #[cfg(feature = "testing")]
    {
        let _a = unsafe { leaf::primitives::Lengthof::new(which, delta).query() };
    }
    #[cfg(not(feature = "testing"))]
    {
        let _ = (which, delta);
    }
}
pub(crate) fn sift_f2pg_two_validation_visit() {
    let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(70).query() };
}
pub(crate) unsafe fn sift_f2pg_two_type_info(
    typid: u32,
    base_out: &mut u32,
    typlen_out: &mut i16,
    typbyval_out: &mut bool,
    err: *mut SiftErrBuf,
) {
    let mut b = leaf::primitives::GetBaseType::new(typid);
    if unsafe { b.call(err) } != SiftStatus::Ok {
        return;
    }
    let bt = b.oid0;
    let mut ti = leaf::primitives::GetTyplenbyval::new(bt);
    if unsafe { ti.call(err) } != SiftStatus::Ok {
        return;
    }
    *base_out = bt;
    *typlen_out = ti.index0 as i16;
    *typbyval_out = ti.flag0;
}
pub(crate) unsafe fn sift_f2pg_two_acc_combine(
    op: u8,
    nan: u8,
    d: *mut CAggAcc,
    s: *const CAggAcc,
) {
    unsafe {
        sift_pg_agg_exec::compat::agg_pwt_ffi::inline_helpers::sift_agg_acc_combine(
            u32::from(op),
            u32::from(nan),
            d,
            s,
        )
    };
}
pub(crate) unsafe fn sift_f2pg_two_agg_par_meta(
    a_call: *const CSiftAggCall,
    is_gen: &mut bool,
    ext: &mut bool,
    ovf: &mut bool,
    op: &mut u8,
    nan: &mut u8,
) {
    let a =
        unsafe { leaf::custom_scan::AggFoldsOverflow::new(2, a_call.cast_mut().cast()).query() };
    *is_gen = a.flag0;
    *ext = a.flag1;
    *ovf = a.flag2;
    *op = a.oid0 as u8;
    *nan = a.oid1 as u8;
}
pub(crate) unsafe fn sift_f2pg_two_set_covers_i64(
    keys: *const i64,
    n: u32,
    lo: i64,
    hi: i64,
) -> bool {
    let a =
        unsafe { leaf::custom_scan::SetCoversI64::new(n, lo, hi, keys.cast_mut().cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2pg_two_col_def_is_wide(d: *const SiftColDef) -> bool {
    let a = unsafe { leaf::preaggregate::ColDefIsWide::new(d.cast_mut().cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2pg_two_part_cube_stats(
    pp: *const CPreaggPart,
    k: c_int,
    out: *mut CSiftPreaggCubeStats,
) {
    let _a = unsafe {
        leaf::preaggregate::PreaggPartCubeStats::new(k, pp.cast_mut().cast(), out.cast()).query()
    };
}
pub(crate) unsafe fn sift_f2pg_two_note_elem_hit(
    st: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    cube: c_int,
    stats: *mut CSiftAggScanStats,
) {
    let _a = unsafe {
        leaf::preaggregate::PreaggNoteElemHit::new(
            cube,
            st.cast(),
            o.cast_mut().cast(),
            stats.cast(),
        )
        .query()
    };
}
pub(crate) unsafe fn sift_f2pg_two_eev_cols(eev: *mut c_void) -> u64 {
    if eev.is_null() {
        0
    } else {
        unsafe { sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_cols(eev) }
    }
}
pub(crate) unsafe fn sift_f2pg_two_make_slot(d: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::custom_scan::MakeSingleTupleTableSlot::new(d);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}
pub(crate) unsafe fn sift_f2pg_two_make_ecxt(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::custom_scan::CreateStandaloneExprContext::new(true);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}
pub(crate) unsafe fn sift_f2pg_two_init_expr(
    l: *const c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = leaf::custom_scan::ExecInitExpr {
        arg0: (unsafe { pg_list_nth(l.cast(), idx) }),
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}
pub(crate) unsafe fn sift_f2pg_two_cache_close(c: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = leaf::custom_scan::DerivedCacheClose::new(c);
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2pg_two_stored_candidates(
    h: *mut c_void,
    p: u32,
    v: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut PgList {
    let mut a = leaf::preaggregate::PreaggStoredCandidates::new(p, h, v.cast_mut());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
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
    let mut a = leaf::preaggregate::PreaggStoredOpen::new(o, gl, s.cast(), h, b, q.cast_mut());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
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
    let mut a = leaf::custom_scan::PreaggStoredOpenShared::new(
        gl,
        nv,
        h,
        b,
        q.cast_mut(),
        v.cast_mut().cast(),
    );
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0
}
pub(crate) unsafe fn sift_f2pg_two_stored_can_open(
    h: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    q: *const c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::custom_scan::PreaggStoredCanOpen::new(gl, h, b, d, q.cast_mut());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2pg_two_stored_residual(
    s: *const CSiftPreaggStored,
    sp: *const CSiftAggSpec,
    _err: *mut SiftErrBuf,
) -> *const CSiftAggSpec {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_residual(s, sp) }
}
pub(crate) unsafe fn sift_f2pg_two_stored_elem_record(
    s: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) -> *const SiftDerivedRecord {
    let mut a = leaf::preaggregate::PreaggStoredElemRecord::new(s.cast(), o.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_derived_open_query(
    r: *mut c_void,
    p: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut SiftDerivedListPart {
    let mut a = leaf::custom_scan::DerivedListOpenQuery::new(r, p.cast_mut());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_part_dict_load(
    r: *mut c_void,
    p: *const c_void,
    l: c_int,
    k: u8,
    err: *mut SiftErrBuf,
) -> *const CSiftPartDict {
    let mut a = leaf::preaggregate::PartDictLoad::new(u32::from(k), l, r, p.cast_mut());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null();
    }
    a.arg0.cast()
}
pub(crate) use super::map_expressions::sift_pg_map_record_open as sift_f2pg_two_preagg_record_open;
pub(crate) unsafe fn sift_f2pg_two_gran_dist_read(
    _r: *mut c_void,
    g: *const CPreaggGran,
    rf: *const CSiftPreaggDistRef,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    let mut a =
        leaf::preaggregate::PreaggGranDistRead::new(g.cast_mut().cast(), rf.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_sort_stored(c: *mut CTwoPreaggCtx, err: *mut SiftErrBuf) {
    let mut a = leaf::custom_scan::TwoPreaggSortStored::new(c.cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2pg_two_par_pool_wait(err: *mut SiftErrBuf) {
    let mut a = leaf::custom_scan::ParPoolWait::default();
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2pg_two_gran_nulls_read<G>(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    o: *mut G,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::custom_scan::PreaggGranNullsRead::new(c, s, r, pp.cast_mut().cast(), o.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2pg_two_cube_skipped_grans(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a = leaf::preaggregate::PreaggCubeSkippedGrans::new(5, c, r, pp.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0;
    }
    a.oid0
}
pub(crate) unsafe fn sift_f2pg_two_dist_span_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
    err: *mut SiftErrBuf,
) -> *mut u8 {
    let mut a = leaf::custom_scan::PreaggDistSpanRead::new(off, len, r, pp.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_gran_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    b: bool,
    sp: *const crate::two::star_read::CSiftPreaggReadSpec,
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
    let mut a = F2AggLeafArgs::ws(0, 22 + op).ptrs((a0, b0));
    if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok {
        return false;
    }
    if op == 6 || op == 8 { a.b[0] } else { true }
}
