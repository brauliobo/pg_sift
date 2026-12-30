use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::source::totals::CAggAcc;
use crate::two::core::abi::{
    CMemoryContextCallback, CSiftPartDict, CSiftPreaggCubeStats, CSiftPreaggStored, CTwoPreaggCtx,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{
    CSiftAggCall, CSiftAggScanStats, CSiftAggSpec,
};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::decl::SiftColDef;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf;
pub(crate) use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx as sift_f2pg_two_chunk_cx, pg_mcxt_alloc as sift_f2pg_two_mcxt_alloc,
    pg_mcxt_current as sift_f2pg_two_mcxt_current, pg_pfree as sift_f2pg_two_pfree,
};
use sift_pg_f2_storage::storage::leaf::{
    pg_list_free, pg_list_nth, pg_register_reset,
};
use sift_pg_f2_storage::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart};
pub(crate) unsafe fn sift_f2pg_two_mcxt_reg_cb(
    cx: *mut HostMemCtx,
    cb: *mut CMemoryContextCallback,
) {
    unsafe { pg_register_reset(cx, cb.cast()) };
}
pub(crate) unsafe fn sift_f2pg_two_list_copy(
    list: *const PgList,
    is_oid: bool,
    out: *mut c_void,
    max_n: c_int,
) -> c_int {
    unsafe {
        let max_take = max_n.max(0) as usize;
        if is_oid {
            let iter = sift_pg_base::pg::ast::list_iter_oid(list.cast());
            let n = iter.len() as c_int;
            for (i, oid) in iter.take(max_take).enumerate() {
                ptr::write_unaligned(out.cast::<u32>().add(i), oid);
            }
            n
        } else {
            let iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast());
            let n = iter.len() as c_int;
            for (i, elem) in iter.take(max_take).enumerate() {
                ptr::write_unaligned(out.cast::<*mut c_void>().add(i), elem);
            }
            n
        }
    }
}
pub(crate) unsafe fn sift_f2pg_two_list_lappend(
    cx: *mut HostMemCtx,
    list: *mut PgList,
    elem: *mut c_void,
    uniq: bool,
) -> Result<*mut PgList, SiftError> {
    let _mcxt = (!cx.is_null()).then(|| unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) });
    let mut result = list.cast();
    pg_try(|eb| unsafe {
        if uniq {
            leaf::primitives::list_append_unique_ptr(&mut result, elem.cast(), eb)
        } else {
            leaf::primitives::lappend(&mut result, elem.cast(), eb)
        }
    })?;
    Ok(result.cast())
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
pub(crate) fn sift_f2pg_two_rel_open(oid: u32) -> Result<*mut HostRel, SiftError> {
    let mut a = leaf::primitives::RelationOpen::new(oid, 1);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_rel_close(rel: *mut HostRel) -> Result<(), SiftError> {
    let mut a = leaf::primitives::RelationClose {
        index0: 1,
        arg0: rel.cast(),
    };
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_f2pg_two_rel_nblocks(rel: *mut HostRel) -> Result<f64, SiftError> {
    let mut a = leaf::primitives::RelationGetDescr {
        arg0: rel.cast(),
        flag0: true,
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.value0 as f64)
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
pub(crate) fn sift_f2pg_two_type_info(
    typid: u32,
    base_out: &mut u32,
    typlen_out: &mut i16,
    typbyval_out: &mut bool,
) -> Result<(), SiftError> {
    let mut b = leaf::primitives::GetBaseType::new(typid);
    pg_try(|eb| unsafe { b.call(eb) })?;
    let bt = b.oid0;
    let mut ti = leaf::primitives::GetTyplenbyval::new(bt);
    pg_try(|eb| unsafe { ti.call(eb) })?;
    *base_out = bt;
    *typlen_out = ti.index0 as i16;
    *typbyval_out = ti.flag0;
    Ok(())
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
    let a_m = a_call.cast_mut();
    let a = unsafe { leaf::custom_scan::AggFoldsOverflow::new(2, a_m.cast()).query() };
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
    let keys_m = keys.cast_mut();
    let a = unsafe { leaf::custom_scan::SetCoversI64::new(n, lo, hi, keys_m.cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2pg_two_col_def_is_wide(d: *const SiftColDef) -> bool {
    let d_m = d.cast_mut();
    let a = unsafe { leaf::preaggregate::ColDefIsWide::new(d_m.cast()).query() };
    a.flag0
}
pub(crate) unsafe fn sift_f2pg_two_part_cube_stats(
    pp: *const CPreaggPart,
    k: c_int,
    out: *mut CSiftPreaggCubeStats,
) {
    let pp_m = pp.cast_mut();
    let _a =
        unsafe { leaf::preaggregate::PreaggPartCubeStats::new(k, pp_m.cast(), out.cast()).query() };
}
pub(crate) unsafe fn sift_f2pg_two_note_elem_hit(
    st: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
    cube: c_int,
    stats: *mut CSiftAggScanStats,
) {
    let o_m = o.cast_mut();
    let _a = unsafe {
        leaf::preaggregate::PreaggNoteElemHit::new(cube, st.cast(), o_m.cast(), stats.cast())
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
pub(crate) unsafe fn sift_f2pg_two_make_slot(d: *mut c_void) -> Result<*mut c_void, SiftError> {
    let mut a = leaf::custom_scan::MakeSingleTupleTableSlot::new(d.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_f2pg_two_make_ecxt() -> Result<*mut c_void, SiftError> {
    let mut a = leaf::custom_scan::CreateStandaloneExprContext::new(true);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_init_expr(
    l: *const c_void,
    idx: c_int,
) -> Result<*mut c_void, SiftError> {
    let mut a = leaf::custom_scan::ExecInitExpr {
        arg0: unsafe { pg_list_nth(l.cast(), idx).cast() },
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_cache_close(c: *mut c_void) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::DerivedCacheClose::new(c.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_f2pg_two_stored_candidates(
    h: *mut c_void,
    p: u32,
    v: *const c_void,
) -> Result<*mut PgList, SiftError> {
    let v_m = v.cast_mut();
    let mut a = leaf::preaggregate::PreaggStoredCandidates::new(p, h.cast(), v_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_stored_open(
    s: *mut CSiftPreaggStored,
    h: *mut c_void,
    b: *mut c_void,
    o: u32,
    q: *const c_void,
    gl: c_int,
) -> Result<bool, SiftError> {
    let q_m = q.cast_mut();
    let mut a = leaf::preaggregate::PreaggStoredOpen::new(o, gl, s.cast(), h.cast(), b.cast(), q_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_f2pg_two_stored_open_shared(
    h: *mut c_void,
    b: *mut c_void,
    q: *const c_void,
    gl: c_int,
    v: *const *const c_void,
    nv: c_int,
) -> Result<*mut c_void, SiftError> {
    let (q_m, v_m) = (q.cast_mut(), v.cast_mut());
    let mut a = leaf::custom_scan::PreaggStoredOpenShared::new(gl, nv, h.cast(), b.cast(), q_m.cast(), v_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_stored_can_open(
    h: *mut c_void,
    b: *mut c_void,
    d: *mut c_void,
    q: *const c_void,
    gl: c_int,
) -> Result<bool, SiftError> {
    let q_m = q.cast_mut();
    let mut a =
        leaf::custom_scan::PreaggStoredCanOpen::new(gl, h.cast(), b.cast(), d.cast(), q_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_f2pg_two_stored_residual(
    s: *const CSiftPreaggStored,
    sp: *const CSiftAggSpec,
) -> *const CSiftAggSpec {
    unsafe { crate::preagg::core::source_ledger::sift_preagg_stored_residual(s, sp) }
}
pub(crate) unsafe fn sift_f2pg_two_stored_elem_record(
    s: *mut CSiftPreaggStored,
    o: *const CSiftF2GranOffer,
) -> Result<*const SiftDerivedRecord, SiftError> {
    let o_m = o.cast_mut();
    let mut a = leaf::preaggregate::PreaggStoredElemRecord::new(s.cast(), o_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_derived_open_query(
    r: *mut c_void,
    p: *const c_void,
) -> Result<*mut SiftDerivedListPart, SiftError> {
    let p_m = p.cast_mut();
    let mut a = leaf::custom_scan::DerivedListOpenQuery::new(r.cast(), p_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_part_dict_load(
    r: *mut c_void,
    p: *const c_void,
    l: c_int,
    k: u8,
) -> Result<*const CSiftPartDict, SiftError> {
    let p_m = p.cast_mut();
    let mut a = leaf::preaggregate::PartDictLoad::new(u32::from(k), l, r.cast(), p_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) use super::map_expressions::sift_pg_map_record_open as sift_f2pg_two_preagg_record_open;
pub(crate) unsafe fn sift_f2pg_two_gran_dist_read(
    _r: *mut c_void,
    g: *const CPreaggGran,
    rf: *const CSiftPreaggDistRef,
) -> Result<*mut u8, SiftError> {
    let (g_m, rf_m) = (g.cast_mut(), rf.cast_mut());
    let mut a = leaf::preaggregate::PreaggGranDistRead::new(g_m.cast(), rf_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_sort_stored(c: *mut CTwoPreaggCtx) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::TwoPreaggSortStored::new(c.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_f2pg_two_par_pool_wait() -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::ParPoolWait::default();
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_f2pg_two_gran_nulls_read<G>(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    o: *mut G,
) -> Result<bool, SiftError> {
    let pp_m = pp.cast_mut();
    let mut a =
        leaf::custom_scan::PreaggGranNullsRead::new(c, s, r.cast(), pp_m.cast(), o.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_f2pg_two_cube_skipped_grans(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
) -> Result<u32, SiftError> {
    let pp_m = pp.cast_mut();
    let mut a = leaf::preaggregate::PreaggCubeSkippedGrans::new(5, c, r.cast(), pp_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}
pub(crate) unsafe fn sift_f2pg_two_dist_span_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    off: u64,
    len: u64,
) -> Result<*mut u8, SiftError> {
    let pp_m = pp.cast_mut();
    let mut a = leaf::custom_scan::PreaggDistSpanRead::new(off, len, r.cast(), pp_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_gran_read(
    r: *mut c_void,
    pp: *const CPreaggPart,
    c: c_int,
    s: u32,
    b: bool,
    sp: *const crate::two::star_read::CSiftPreaggReadSpec,
    o: *mut CPreaggGran,
) -> Result<(), SiftError> {
    let (pp_m, sp_m) = (pp.cast_mut(), sp.cast_mut());
    macro_rules! read_proj {
        ($($req:ident)::+) => {{
            let mut _a = $($req)::+ {
                index1: c,
                oid1: s,
                arg0: r.cast(),
                arg1: pp_m.cast(),
                arg2: sp_m.cast(),
                arg3: o.cast(),
                ..Default::default()
            };
            pg_try(|eb| unsafe { _a.call(eb) })
        }};
    }
    if !b {
        read_proj!(leaf::custom_scan::PreaggGranReadProjectedOwned)
    } else if !sp.is_null() {
        read_proj!(leaf::preaggregate::PreaggGranReadProjected)
    } else {
        let mut _a = leaf::preaggregate::PreaggGranReadView {
            index1: c,
            oid1: s,
            arg0: r.cast(),
            arg1: pp_m.cast(),
            arg2: o.cast(),
            ..Default::default()
        };
        pg_try(|eb| unsafe { _a.call(eb) })
    }
}
