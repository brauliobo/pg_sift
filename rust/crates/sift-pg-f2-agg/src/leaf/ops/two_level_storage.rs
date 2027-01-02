use crate::two::core::abi::{CSiftPartDict, CSiftPreaggCubeStats, CSiftPreaggStored};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggCall, CSiftAggScanStats};
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::decl::SiftColDef;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf::pg_list_nth;
use sift_pg_f2_storage::storage::leaf::{custom_scan, preaggregate, primitives};
pub(crate) use sift_pg_f2_storage::storage::leaf::{
    pg_chunk_cx as sift_f2pg_two_chunk_cx, pg_list_free as sift_f2pg_two_list_free,
    pg_mcxt_alloc as sift_f2pg_two_mcxt_alloc, pg_mcxt_current as sift_f2pg_two_mcxt_current,
    pg_pfree as sift_f2pg_two_pfree,
};
use sift_pg_f2_storage::storage::preagg::v2_wire::CPreaggPart;
pub(crate) unsafe fn sift_f2pg_two_list_copy(list: *const PgList, is_oid: bool, out: *mut u32, max_n: c_int) -> c_int {
    unsafe {
        let max_take = max_n.max(0) as usize;
        if is_oid {
            let iter = sift_pg_base::pg::ast::list_iter_oid(list.cast());
            let n = iter.len() as c_int;
            for (i, oid) in iter.take(max_take).enumerate() {
                sift_pg_base::guard::opt_slice_mut(out, i + 1)[i] = oid;
            }
            n
        } else {
            let iter = sift_pg_base::pg::ast::list_iter_ptr::<c_void>(list.cast());
            let n = iter.len() as c_int;
            for (i, elem) in iter.take(max_take).enumerate() {
                sift_pg_base::guard::opt_slice_mut(out.cast::<*mut c_void>(), i + 1)[i] = elem;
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
    unsafe {
        let _mcxt = (!cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx));
        let mut result = list.cast();
        pg_try(|eb| {
            if uniq {
                primitives::list_append_unique_ptr(&mut result, elem.cast(), eb)
            } else {
                let (status, appended) = primitives::Lappend::new(result, elem).with_status(eb);
                result = appended.arg0;
                status
            }
        })?;
        Ok(result.cast())
    }
}
pub(crate) fn sift_f2pg_two_list_expr_type(list: Option<&sift_abi::PgList>, idx: c_int) -> u32 {
    unsafe { primitives::ExprType::new(3, pg_list_nth(list, idx).as_ptr().cast()).query() }.oid0
}
pub(crate) fn sift_f2pg_two_list_nth_ptr(list: Option<&PgList>, idx: c_int) -> *mut c_void {
    unsafe { pg_list_nth(list, idx).as_ptr() }
}
pub(crate) fn sift_f2pg_two_tupdesc_atttypid(desc: &sift_abi::PgTupleDesc, att: c_int) -> u32 {
    unsafe { primitives::TupleDescAttr::new(9, att, ptr::from_ref(desc).cast_mut().cast()).query() }.oid0
}
pub(crate) fn sift_f2pg_two_rel_id(rel: Option<&HostRel>) -> u32 {
    rel.map_or(0, |r| unsafe { primitives::RelationGetDescr::new(r.as_ptr().cast()).query() }.oid0)
}
pub(crate) fn sift_f2pg_two_rel_open(oid: u32) -> Result<*mut HostRel, SiftError> {
    let mut a = primitives::RelationOpen::new(oid, 1);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_f2pg_two_rel_close(rel: &HostRel) -> Result<(), SiftError> {
    let mut a = primitives::RelationClose { index0: 1, arg0: rel.as_ptr().cast() };
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) fn sift_f2pg_two_rel_nblocks(rel: &HostRel) -> Result<f64, SiftError> {
    let mut a = primitives::RelationGetDescr { arg0: rel.as_ptr().cast(), flag0: true, ..Default::default() };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.value0 as f64)
}
pub(crate) fn sift_f2pg_two_rel_tuples(rel: &HostRel) -> f64 {
    unsafe { primitives::RelationGetDescr::new(rel.as_ptr().cast()).query() }.cost0
}
pub(crate) fn sift_f2pg_two_rel_index_heap_oid(rel: &HostRel) -> u32 {
    unsafe { primitives::RelationGetDescr::new(rel.as_ptr().cast()).query() }.oid2
}
pub(crate) fn sift_f2pg_two_rel_has_emb_preagg(rel: Option<&HostRel>) -> bool {
    rel.is_some_and(|r| unsafe { primitives::F2RelHasEmbeddedPreagg::new(r.as_ptr().cast()).query() }.flag0)
}
pub(crate) fn sift_f2pg_two_work_mem_budget() -> u64 {
    let a = unsafe { primitives::Catalog230::default().query() };
    a.value1.min(a.value3)
}
pub(crate) fn sift_f2pg_two_exact_float() -> bool {
    unsafe { primitives::Catalog230::default().query() }.flag5
}
pub(crate) fn sift_f2pg_two_agg_force() -> bool {
    unsafe { primitives::Catalog230::default().query() }.flag1
}
#[inline(always)]
pub(crate) fn sift_f2pg_two_rstat_inc(which: c_int, delta: u64) {
    #[cfg(feature = "testing")]
    {
        let _a = unsafe { primitives::Lengthof::new(which, delta).query() };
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
        let _a = unsafe { primitives::LeafAPhaseVisit::new(70).query() };
    }
}
pub(crate) fn sift_f2pg_two_type_info(
    typid: u32,
    base_out: &mut u32,
    typlen_out: &mut i16,
    typbyval_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let mut b = primitives::GetBaseType::new(typid);
        pg_try(|eb| b.call(eb))?;
        let bt = b.oid0;
        let mut ti = primitives::GetTyplenbyval::new(bt);
        pg_try(|eb| ti.call(eb))?;
        *base_out = bt;
        *typlen_out = ti.index0 as i16;
        *typbyval_out = ti.flag0;
        Ok(())
    }
}
pub(crate) fn sift_f2pg_two_agg_par_meta(
    a_call: &CSiftAggCall,
    is_gen: &mut bool,
    ext: &mut bool,
    ovf: &mut bool,
    op: &mut u8,
    nan: &mut u8,
) {
    let a_m = ptr::from_ref(a_call).cast_mut();
    let a = unsafe { custom_scan::AggFoldsOverflow::new(2, a_m.cast()).query() };
    *is_gen = a.flag0;
    *ext = a.flag1;
    *ovf = a.flag2;
    *op = a.oid0 as u8;
    *nan = a.oid1 as u8;
}
pub(crate) fn sift_f2pg_two_set_covers_i64(keys: &[i64], lo: i64, hi: i64) -> bool {
    let keys_m = keys.as_ptr().cast_mut();
    let a = unsafe { custom_scan::SetCoversI64::new(keys.len() as u32, lo, hi, keys_m.cast()).query() };
    a.flag0
}
pub(crate) fn sift_f2pg_two_col_def_is_wide(d: &SiftColDef) -> bool {
    let d_m = ptr::from_ref(d).cast_mut();
    let a = unsafe { preaggregate::ColDefIsWide::new(d_m.cast()).query() };
    a.flag0
}
pub(crate) fn sift_f2pg_two_part_cube_stats(pp: &CPreaggPart, k: c_int, out: &mut CSiftPreaggCubeStats) {
    let pp_m = ptr::from_ref(pp).cast_mut();
    let _a = unsafe { preaggregate::PreaggPartCubeStats::new(k, pp_m.cast(), ptr::from_mut(out).cast()).query() };
}
pub(crate) fn sift_f2pg_two_note_elem_hit(
    st: Option<&mut CSiftPreaggStored>,
    o: &GranuleOffer<'_>,
    cube: c_int,
    stats: Option<&mut CSiftAggScanStats>,
) {
    unsafe {
        super::preagg_direct::note_elem_hit(
            st.map(|s| &mut *ptr::from_mut(s).cast::<sift_pg_f2_scope::shared::CSiftPreaggStored>()),
            o,
            cube,
            stats,
        );
    }
}
pub(crate) fn sift_f2pg_two_eev_cols(eev: Option<&mut sift_abi::handles::SiftAggElemEval>) -> u64 {
    let Some(eev) = eev else { return 0 };
    unsafe {
        sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_cols(sift_pg_base::pg::borrow::PgRef::from_raw(
            ptr::from_mut(eev),
        ))
    }
}
pub(crate) fn sift_f2pg_two_make_slot<D>(d: &D) -> Result<*mut c_void, SiftError> {
    let mut a = custom_scan::MakeSingleTupleTableSlot::new(ptr::from_ref(d).cast_mut().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_f2pg_two_make_ecxt() -> Result<*mut c_void, SiftError> {
    let mut a = custom_scan::CreateStandaloneExprContext::new(true);
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_f2pg_two_init_expr(l: Option<&PgList>, idx: c_int) -> Result<*mut c_void, SiftError> {
    let mut a =
        custom_scan::ExecInitExpr { arg0: unsafe { pg_list_nth(l, idx).as_ptr().cast() }, ..Default::default() };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) fn sift_f2pg_two_cache_close<C>(c: Option<&mut C>) -> Result<(), SiftError> {
    let mut a = custom_scan::DerivedCacheClose::new(c.map_or(ptr::null_mut(), ptr::from_mut).cast());
    pg_try(|eb| unsafe { a.call(eb) })
}
pub(crate) unsafe fn sift_f2pg_two_stored_candidates(
    h: *mut c_void,
    p: u32,
    v: *const c_void,
) -> Result<*mut PgList, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::preagg::core::source::sift_preagg_stored_candidates(h.cast(), p, v.cast::<PgList>().cast_mut())
                .cast()
        })
    }
}
pub(crate) fn sift_f2pg_two_stored_open(
    s: &mut CSiftPreaggStored,
    h: &HostRel,
    b: &HostRel,
    o: u32,
    q: Option<&PgList>,
    gl: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::preagg::core::source::sift_preagg_stored_open(
                ptr::from_mut(s).cast(),
                h.as_ptr().cast(),
                b.as_ptr().cast(),
                o,
                q.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut()),
                gl,
            )
        })
    }
}
pub(crate) fn sift_f2pg_two_stored_open_shared(
    h: &HostRel,
    b: &HostRel,
    q: Option<&PgList>,
    gl: c_int,
    v: &[*const c_void],
) -> Result<*mut c_void, SiftError> {
    let mut a = custom_scan::PreaggStoredOpenShared::new(
        gl,
        v.len() as c_int,
        h.as_ptr().cast(),
        b.as_ptr().cast(),
        q.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut()).cast(),
        v.as_ptr().cast_mut().cast(),
    );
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
    let mut a = custom_scan::PreaggStoredCanOpen::new(gl, h.cast(), b.cast(), d.cast(), q_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_f2pg_two_stored_elem_record(
    s: &mut CSiftPreaggStored,
    o: &GranuleOffer<'_>,
) -> Result<*const SiftDerivedRecord, SiftError> {
    unsafe {
        Ok(super::preagg_direct::stored_elem_record(
            &mut *ptr::from_mut(s).cast::<sift_pg_f2_scope::shared::CSiftPreaggStored>(),
            o,
        )?
        .map_or(ptr::null(), ptr::from_ref))
    }
}
pub(crate) fn sift_f2pg_two_derived_open_query<P>(r: &HostRel, p: &P) -> Result<*mut SiftDerivedListPart, SiftError> {
    let mut a = custom_scan::DerivedListOpenQuery::new(r.as_ptr().cast(), ptr::from_ref(p).cast_mut().cast());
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
    let mut a = preaggregate::PartDictLoad::new(u32::from(k), l, r.cast(), p_m.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}
pub(crate) use super::map_expressions::sift_pg_map_record_open as sift_f2pg_two_preagg_record_open;
pub(crate) fn sift_f2pg_two_par_pool_wait() -> Result<(), SiftError> {
    let mut a = custom_scan::ParPoolWait::default();
    pg_try(|eb| unsafe { a.call(eb) })
}
