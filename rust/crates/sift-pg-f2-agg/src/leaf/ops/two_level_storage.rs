use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CMemoryContextCallback, CSiftPartDict, CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPreaggCtx,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggCall, CSiftAggScanStats, CSiftAggSpec,
};
use sift_pg_f2_scope::preagg::decl::SiftColDef;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx, pg_list_free, pg_list_len, pg_list_nth, pg_list_nth_oid, pg_mcxt_alloc,
    pg_mcxt_current, pg_mcxt_switch, pg_pfree, pg_register_reset, pg_repalloc,
};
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
#[allow(dead_code)]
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
    unsafe {
        match op {
            0 => leaf::primitives::check_for_interrupts(err),
            1 => leaf::primitives::float_overflow_error(err),
            2 => leaf::primitives::sift_fail_corrupt(msg.cast_mut().cast(), err),
            3 => leaf::primitives::err_rethrow(msg.cast_mut().cast(), ptr::null_mut(), err),
            4 => leaf::primitives::ereport(msg.cast_mut().cast(), err),
            5 => leaf::primitives::ereport_25_5(err),
            _ => leaf::primitives::sift_invariant(msg.cast_mut().cast(), err),
        }
    };
}
pub(crate) unsafe fn sift_f2pg_two_list_copy(
    list: *const PgList,
    is_oid: bool,
    out: *mut c_void,
    max_n: c_int,
) -> c_int {
    unsafe {
        let n = pg_list_len(list);
        let take = n.min(max_n);
        for i in 0..take {
            if is_oid {
                *out.cast::<u32>().add(i as usize) = pg_list_nth_oid(list, i);
            } else {
                *out.cast::<*mut c_void>().add(i as usize) = pg_list_nth(list, i);
            }
        }
        n
    }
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
    let mut result = list.cast();
    let st = unsafe {
        if uniq {
            leaf::primitives::list_append_unique_ptr(&mut result, elem.cast(), err)
        } else {
            leaf::primitives::lappend(&mut result, elem.cast(), err)
        }
    };
    if !cx.is_null() {
        unsafe { pg_mcxt_switch(old) };
    }
    if st != SiftStatus::Ok {
        list
    } else {
        result.cast()
    }
}
pub(crate) unsafe fn sift_f2pg_two_list_free(list: *mut PgList) {
    unsafe { pg_list_free(list) };
}
pub(crate) unsafe fn sift_f2pg_two_list_expr_type(
    list: *const sift_abi::PgList,
    idx: c_int,
) -> u32 {
    let a =
        unsafe { leaf::primitives::ExprType::new(3, pg_list_nth(list.cast(), idx).cast()).query() };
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
    let mut a =
        sift_pg_base::req!(leaf::primitives::RelationGetDescr; arg0: rel.cast(), flag0: true);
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
#[inline(always)]
pub(crate) fn sift_f2pg_two_validation_visit() {
    #[cfg(feature = "testing")]
    {
        let _a = unsafe { leaf::primitives::LeafAPhaseVisit::new(70).query() };
    }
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
            &mut *d,
            &*s,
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
pub(crate) unsafe fn sift_f2pg_two_eev_cols(eev: *mut sift_abi::handles::SiftAggElemEval) -> u64 {
    if eev.is_null() {
        0
    } else {
        unsafe { sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_cols(eev) }
    }
}
pub(crate) unsafe fn sift_f2pg_two_make_slot(d: *mut c_void, err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::custom_scan::MakeSingleTupleTableSlot::new(d.cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_make_ecxt(err: *mut SiftErrBuf) -> *mut c_void {
    let mut a = leaf::custom_scan::CreateStandaloneExprContext::new(true);
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_init_expr(
    l: *const c_void,
    idx: c_int,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut a = leaf::custom_scan::ExecInitExpr {
        arg0: (unsafe { pg_list_nth(l.cast(), idx).cast() }),
        ..Default::default()
    };
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_cache_close(c: *mut c_void, err: *mut SiftErrBuf) {
    let mut a = leaf::custom_scan::DerivedCacheClose::new(c.cast());
    unsafe { a.call(err) };
}
pub(crate) unsafe fn sift_f2pg_two_stored_candidates(
    h: *mut c_void,
    p: u32,
    v: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut PgList {
    let mut a = leaf::preaggregate::PreaggStoredCandidates::new(p, h.cast(), v.cast_mut().cast());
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
    let mut a = leaf::preaggregate::PreaggStoredOpen::new(
        o,
        gl,
        s.cast(),
        h.cast(),
        b.cast(),
        q.cast_mut().cast(),
    );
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
        h.cast(),
        b.cast(),
        q.cast_mut().cast(),
        v.cast_mut().cast(),
    );
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) unsafe fn sift_f2pg_two_stored_can_open(
    h: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    q: *const c_void,
    gl: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::custom_scan::PreaggStoredCanOpen::new(
        gl,
        h.cast(),
        b.cast(),
        d.cast(),
        q.cast_mut().cast(),
    );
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
    let mut a = leaf::custom_scan::DerivedListOpenQuery::new(r.cast(), p.cast_mut().cast());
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
    let mut a =
        leaf::preaggregate::PartDictLoad::new(u32::from(k), l, r.cast(), p.cast_mut().cast());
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
        leaf::custom_scan::PreaggGranNullsRead::new(c, s, r.cast(), pp.cast_mut().cast(), o.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}
pub(crate) unsafe fn sift_f2pg_two_cube_skipped_grans(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    err: *mut SiftErrBuf,
) -> u32 {
    let mut a =
        leaf::preaggregate::PreaggCubeSkippedGrans::new(5, c, r.cast(), pp.cast_mut().cast());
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
    let mut a =
        leaf::custom_scan::PreaggDistSpanRead::new(off, len, r.cast(), pp.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    a.arg0.cast()
}
pub(crate) struct SiftF2pgTwoGranReadArgs {
    pub(crate) r: *mut c_void,
    pub(crate) pp: *const CPreaggPart,
    pub(crate) c: c_int,
    pub(crate) s: u32,
    pub(crate) b: bool,
    pub(crate) sp: *const crate::two::star_read::CSiftPreaggReadSpec,
    pub(crate) o: *mut CPreaggGran,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_gran_read(
    SiftF2pgTwoGranReadArgs {
        r,
        pp,
        c,
        s,
        b,
        sp,
        o,
        err,
    }: SiftF2pgTwoGranReadArgs,
) {
    if !b {
        let mut a = leaf::custom_scan::PreaggGranReadProjectedOwned::default();
        a.index1 = c;
        a.oid1 = s;
        a.arg0 = r.cast();
        a.arg1 = pp.cast_mut().cast();
        a.arg2 = sp.cast_mut().cast();
        a.arg3 = o.cast();
        unsafe { a.call(err) };
    } else if !sp.is_null() {
        let mut a = leaf::preaggregate::PreaggGranReadProjected::default();
        a.index1 = c;
        a.oid1 = s;
        a.arg0 = r.cast();
        a.arg1 = pp.cast_mut().cast();
        a.arg2 = sp.cast_mut().cast();
        a.arg3 = o.cast();
        unsafe { a.call(err) };
    } else {
        let mut a = leaf::preaggregate::PreaggGranReadView::default();
        a.index1 = c;
        a.oid1 = s;
        a.arg0 = r.cast();
        a.arg1 = pp.cast_mut().cast();
        a.arg2 = o.cast();
        unsafe { a.call(err) };
    }
}
pub(crate) unsafe fn sift_f2pg_two_misc_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut matched = false;
    let status = unsafe {
        match op {
            0 => leaf::custom_scan::preagg_stored_close(a0, err),
            1 => leaf::custom_scan::preagg_stored_close_list(a0.cast(), err),
            2 => leaf::custom_scan::derived_list_close(a0, err),
            3 => leaf::custom_scan::derived_list_unlock(a0, err),
            4 => leaf::custom_scan::derived_list_release(a0.cast(), err),
            5 => leaf::custom_scan::derived_list_load_deps(a0, err),
            6 => leaf::custom_scan::derived_list_mvcc_bypass(a0, b0.cast(), &mut matched, err),
            7 => leaf::custom_scan::agg_star_open_raw(a0, b0, err),
            8 => leaf::custom_scan::agg_star_next_raw(a0, &mut matched, err),
            _ => leaf::custom_scan::agg_star_attach(a0, b0, err),
        }
    };
    status.is_ok() && (!matches!(op, 6 | 8) || matched)
}
