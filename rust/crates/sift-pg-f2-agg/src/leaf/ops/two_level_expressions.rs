use crate::common::sift_host_pg_mcxt_reset;
use crate::consts::{F2_MAX_SCAN_BOUNDS, SIFT_MEM_MAX_BLOCK};
use crate::map::cohort_kmap::{bounds_date_range, sift_rs_two_whole_month_days};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::two::core::abi::{
    CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_list_free, pg_list_nth, pg_mcxt_current, pg_pfree,
};
fn hist_span_days(heap_oid: u32, attno: i16) -> Result<f64, SiftError> {
    let mut a = leaf::primitives::SearchSysCache3::new(heap_oid, i32::from(attno));
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.cost0)
}
pub(crate) unsafe fn sift_f2pg_two_qual_range_days(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRelOptInfo,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftAggSpec,
    quals: *const sift_abi::PgList,
    relid: u32,
    fd: *mut f64,
    wd: *mut f64,
    sd: *mut f64,
) -> Result<bool, SiftError> {
    unsafe {
        *fd = 0.0;
        *wd = 0.0;
        *sd = 0.0;
        let mut hrm = leaf::primitives::RelationGetDescr::new(heap.cast());
        pg_try(|eb| hrm.call(eb))?;
        let heap_oid = hrm.oid0;
        if !spec.is_null() {
            if root.is_null() || rel.is_null() {
                return Ok(false);
            }
            let mut att = 0i16;
            let spec_m = spec.cast_mut();
            let mut a = leaf::custom_scan::AggRangeJoinPeriods::new(
                root,
                rel.cast(),
                spec_m.cast(),
                (&raw mut att).cast(),
            );
            pg_try(|eb| a.call(eb))?;
            if !a.flag0 {
                return Ok(false);
            }
            *wd = a.cost0;
            *fd = a.cost1;
            *sd = hist_span_days(heap_oid, att)?;
            return Ok(true);
        }
        if quals.is_null() {
            return Ok(false);
        }
        let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ii = leaf::custom_scan::AggInputInitRel::new(
            !index.is_null(),
            (&raw mut inp).cast(),
            (if !index.is_null() { index } else { heap }).cast(),
        );
        pg_try(|eb| ii.call(eb))?;
        let mut bounds = [CSiftAggBound::default(); F2_MAX_SCAN_BOUNDS];
        let mut nb = 0i32;
        let mut att = 0i16;
        use sift_pg_agg_exec::filter::periodic::CSiftAggRangeSet;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(quals.cast()) {
            let mut bo = leaf::custom_scan::AggBoundsOf::new(
                nb,
                relid,
                clause.cast(),
                (&raw mut inp).cast(),
                bounds.as_mut_ptr().cast(),
            );
            pg_try(|eb| bo.call(eb))?;
            nb = bo.index1;
            let mut rset = CSiftAggRangeSet {
                nranges: 0,
                range: ptr::null_mut(),
                periodic: false,
            };
            let mut or_a = leaf::custom_scan::AggOrRangesOf::new(
                relid,
                clause.cast(),
                (&raw mut inp).cast(),
                (&raw mut rset).cast(),
            );
            pg_try(|eb| or_a.call(eb))?;
            if or_a.flag0 {
                for rng in opt_slice(rset.range, rset.nranges.max(0) as usize) {
                    if let Some((lo, hi, attr)) =
                        bounds_date_range(&inp, &rng.bound[..rng.nbounds as usize])
                    {
                        att = attr;
                        *wd += hi - lo + 1.0;
                        *fd += sift_rs_two_whole_month_days(lo, hi);
                    }
                }
                if !rset.range.is_null() {
                    pg_pfree(rset.range.cast());
                }
            }
        }
        if let Some((lo, hi, attr)) = bounds_date_range(&inp, &bounds[..nb as usize]) {
            att = attr;
            *wd = hi - lo + 1.0;
            *fd = sift_rs_two_whole_month_days(lo, hi);
        }
        if *wd <= 0.0 || att <= 0 {
            return Ok(false);
        }
        let mut ia = leaf::custom_scan::AggInputAttno::new(i32::from(att), (&raw mut inp).cast());
        pg_try(|eb| ia.call(eb))?;
        *sd = hist_span_days(heap_oid, ia.index1 as i16)?;
        Ok(true)
    }
}
pub(crate) unsafe fn sift_f2pg_two_derived_meta(
    drel: *mut c_void,
    meta_out: *mut sift_pg_f2_scope::preagg::api::abi::CColMetaPageData,
    syn_out: *mut c_void,
    has_syn_out: *mut bool,
    guarded_out: *mut bool,
    total_blocks_out: &mut f64,
    meta_slab_end_out: &mut f64,
    compat_flags_out: *mut u64,
) -> Result<(), SiftError> {
    if !syn_out.is_null() {
        let mut hg = leaf::preaggregate::HorizonReadGuard::new(drel.cast());
        pg_try(|eb| unsafe { hg.call(eb) })?;
        unsafe { *guarded_out = hg.flag0 };
    }
    let mut mr = leaf::custom_scan::PreaggCostSynopsisReadMeta::new(
        drel.cast(),
        meta_out.cast(),
        syn_out.cast(),
    );
    pg_try(|eb| unsafe { mr.call(eb) })?;
    if !syn_out.is_null() && !has_syn_out.is_null() {
        unsafe { *has_syn_out = mr.flag0 };
    }
    let mut rm = leaf::primitives::RelationGetDescr {
        arg0: drel.cast(),
        flag0: true,
        ..Default::default()
    };
    pg_try(|eb| unsafe { rm.call(eb) })?;
    #[repr(C)]
    struct CColMetaSlabEndView {
        _pad: [u8; 80],
        meta_slab_end: u32,
    }
    const _: () = assert!(core::mem::offset_of!(CColMetaSlabEndView, meta_slab_end) == 80);
    let meta = unsafe { &*meta_out };
    let meta_slab_end = unsafe {
        ptr::addr_of!((&*meta_out.cast::<CColMetaSlabEndView>()).meta_slab_end).read_unaligned()
    };
    unsafe {
        *total_blocks_out = rm.value0 as f64;
        *meta_slab_end_out = f64::from(meta_slab_end);
        sift_pg_base::guard::write_opt(compat_flags_out, meta.compat_flags);
    }
    Ok(())
}
pub(crate) unsafe fn sift_f2pg_two_quals_eval_pg(
    lctx: &mut CSiftDerivedListBindCtx,
    index: *mut HostRel,
    lookup_oid: u32,
    where_str: *const c_char,
    actual: *mut c_void,
) -> Result<bool, SiftError> {
    let mut to = leaf::primitives::TableOpen {
        oid1: lookup_oid,
        index0: 0,
        ..Default::default()
    };
    pg_try(|eb| unsafe { to.call(eb) })?;
    let lookup = to.arg0;
    let res = (|| -> Result<bool, SiftError> {
        let ws_m = where_str.cast_mut();
        let mut lp = leaf::custom_scan::ListLookupPredicate::new(index.cast(), lookup.cast(), ws_m.cast());
        pg_try(|eb| unsafe { lp.call(eb) })?;
        let mut matched = lp.flag0;
        let expected = lp.arg3;
        if matched {
            let mut fx = leaf::primitives::FixOpfuncids::new(expected.cast());
            pg_try(|eb| unsafe { fx.call(eb) })?;
            let lr = &mut *lctx;
            if !lr.static_quals_ready {
                let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(lr.cache_cx) };
                let mut ev = leaf::primitives::EvalConstExpressions::new(true, actual.cast());
                pg_try(|eb| unsafe { ev.call(eb) })?;
                let mut sn = leaf::custom_scan::ListLookupSimplifyNotnullCoalesce::new(
                    lookup.cast(),
                    ev.arg0.cast(),
                );
                pg_try(|eb| unsafe { sn.call(eb) })?;
                let mut cn = leaf::primitives::MakeAndsImplicit::new(sn.arg0.cast());
                pg_try(|eb| unsafe { cn.call(eb) })?;
                lr.static_quals_canon = cn.arg0.cast();
                lr.static_quals_ready = true;
                drop(_old_mcxt);
            }
            for c in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(expected.cast()) } {
                let mut nt =
                    leaf::custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
                pg_try(|eb| unsafe { nt.call(eb) })?;
                if !nt.flag0 {
                    let mut lm = leaf::primitives::ListMember::new(lr.static_quals_canon.cast(), c);
                    pg_try(|eb| unsafe { lm.call(eb) })?;
                    if !lm.flag0 {
                        matched = false;
                    }
                }
            }
            for c in unsafe {
                sift_pg_base::pg::ast::list_iter_ptr::<c_void>(lr.static_quals_canon.cast())
            } {
                if !matched {
                    break;
                }
                let mut nt =
                    leaf::custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
                pg_try(|eb| unsafe { nt.call(eb) })?;
                if !nt.flag0 {
                    let mut lm = leaf::primitives::ListMember::new(expected, c);
                    pg_try(|eb| unsafe { lm.call(eb) })?;
                    if !lm.flag0 {
                        matched = false;
                    }
                }
            }
        }
        Ok(matched)
    })();
    let _cl = unsafe { leaf::primitives::TableClose::new(lookup.cast()).query() };
    res
}
pub(crate) unsafe fn sift_f2pg_two_validation_open(
    index: *mut HostRel,
    o: &CSiftF2GranOffer,
    cx: *mut HostMemCtx,
    mem: *mut CSiftMemTracker,
) -> Result<*mut c_void, SiftError> {
    let mut lo = leaf::custom_scan::ListLookupOption::new(index.cast());
    pg_try(|eb| unsafe { lo.call(eb) })?;
    if lo.arg0.is_null() {
        return Ok(ptr::null_mut());
    }
    let list_opt = lo.arg0;
    let mut we = leaf::primitives::MemWouldExceed::new(mem.cast(), SIFT_MEM_MAX_BLOCK);
    pg_try(|eb| unsafe { we.call(eb) })?;
    if we.flag0 {
        return Ok(ptr::null_mut());
    }
    let or = o;
    let sch_m = or.schema.cast_mut();
    let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
    let mut dc = leaf::custom_scan::DerivedCacheOpen::new(
        index.cast(),
        or.rel.cast(),
        sch_m.cast(),
        list_opt.cast(),
        or.snap.cast(),
        cx.cast(),
        mem.cast(),
    );
    let res = pg_try(|eb| unsafe { dc.call(eb) });
    drop(_old_mcxt);
    res?;
    Ok(dc.arg0.cast())
}
pub(crate) unsafe fn sift_f2pg_two_rdep_check(
    lookup: *mut SiftDerivedListPart,
    slot: u32,
    cache: *mut c_void,
) -> Result<bool, SiftError> {
    let mut a = leaf::custom_scan::DerivedListMatchesView::new(slot, lookup.cast(), cache.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) unsafe fn sift_f2pg_two_open_eev(
    kept: *mut PgList,
    mapped: *mut c_void,
    cols_out: &mut u64,
) -> Result<*mut sift_abi::handles::SiftAggElemEval, SiftError> {
    let mut cc = leaf::primitives::ListConcatCopy::new(kept.cast(), mapped.cast());
    pg_try(|eb| unsafe { cc.call(eb) })?;
    let res = if cc.arg0.is_null() {
        ptr::null_mut()
    } else {
        let mut eo = leaf::preaggregate::AggElemEvalOpen::new(cc.arg0);
        pg_try(|eb| unsafe { eo.call(eb) })?;
        eo.arg0
    };
    unsafe { *cols_out = super::two_level_storage::sift_f2pg_two_eev_cols(res.cast()) };
    Ok(res.cast())
}
pub(crate) unsafe fn sift_f2pg_two_drop_slot_cx(
    slot: *mut sift_abi::HostSlot,
    cx: *mut sift_abi::PgExprContext,
    pg: *mut c_void,
) -> Result<(), SiftError> {
    if !pg.is_null() {
        unsafe { super::map_candidates::sift_pg_map_close_owned_pgexpr(pg) };
    }
    let mut res = Ok(());
    if !slot.is_null() {
        let mut a = leaf::custom_scan::ExecDropSingleTupleTableSlot::new(slot.cast());
        res = res.and(pg_try(|eb| unsafe { a.call(eb) }));
    }
    if !cx.is_null() {
        let mut a = leaf::custom_scan::FreeExprContext::new(cx.cast());
        res = res.and(pg_try(|eb| unsafe { a.call(eb) }));
    }
    res
}
#[inline]
fn two_exec_ps(ispec: &CSiftAggSpec) -> *mut c_void {
    if ispec.exec.is_null() {
        ptr::null_mut()
    } else {
        unsafe { *ispec.exec.cast::<*mut c_void>() }
    }
}
pub(crate) unsafe fn sift_f2pg_two_jexpr_prep(
    ctx: &CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: &mut bool,
    hei: &mut bool,
    nin: &mut c_int,
    ridxs: *mut c_int,
    vars_out: &mut *mut PgList,
    it_out: *mut CSiftAggPgItem,
) -> Result<bool, SiftError> {
    let cr = ctx;
    let ispec = unsafe { &*cr.inner_spec };
    let ps = two_exec_ps(ispec);
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr.cast(), idx) };
        let mut ex = leaf::custom_scan::AggPgexprExec::new(expr.cast());
        pg_try(|eb| unsafe { ex.call(eb) })?;
        *ne = ex.flag0;
        let two_ext = unsafe { &*cr.ext };
        if ex.flag0 && (ps.is_null() || two_ext.jexpr_cache.is_null()) {
            return Ok(false);
        }
        let mut pv = leaf::preaggregate::AggPgexprVars::new(expr.cast());
        pg_try(|eb| unsafe { pv.call(eb) })?;
        if !pv.flag0 || pv.arg1.is_null() {
            return Ok(false);
        }
        let vars = pv.arg1;
        *vars_out = vars.cast();
        let vars_iter = unsafe { sift_pg_base::pg::ast::list_iter_ptr::<c_void>(vars.cast()) };
        let n = vars_iter.len() as c_int;
        *nin = n;
        let rsl = unsafe { opt_slice_mut(ridxs, n.max(0) as usize) };
        for (slot, var) in rsl.iter_mut().zip(vars_iter) {
            let vu = unsafe { node_view(var.cast(), false) };
            *slot = vu.attno - 1;
        }
        return Ok(true);
    }
    let drv = &ispec.derive[idx as usize];
    let (spec_m, drv_m) = (cr.inner_spec.cast_mut(), ptr::from_ref(drv).cast_mut());
    let mut pi = leaf::custom_scan::AggPgexprItem::new(spec_m.cast(), drv_m.cast(), it_out.cast());
    pg_try(|eb| unsafe { pi.call(eb) })?;
    let aux = drv.aux as usize;
    let has_item = if !ispec.exec.is_null() {
        let items = unsafe { ptr::read_unaligned(ispec.exec.cast::<*mut *mut c_void>().add(3)) };
        !items.is_null() && unsafe { !opt_slice(items, aux + 1)[aux].is_null() }
    } else {
        false
    };
    let it_ref = unsafe { &*it_out };
    let mut ex = leaf::custom_scan::AggPgexprExec::new(it_ref.expr.cast());
    pg_try(|eb| unsafe { ex.call(eb) })?;
    *hei = has_item;
    *ne = ex.flag0;
    *nin = it_ref.nin;
    Ok(!(ex.flag0 && (ps.is_null() || !has_item)))
}
pub(crate) unsafe fn sift_f2pg_two_jexpr_finish(
    ctx: *const CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: bool,
    vars: *mut PgList,
    it: *const CSiftAggPgItem,
    nin: c_int,
    pin: *const CSiftAggPgIn,
) -> Result<*mut c_void, SiftError> {
    let cr = unsafe { &*ctx };
    let ispec = unsafe { &*cr.inner_spec };
    let ps = two_exec_ps(ispec);
    let pin_m = pin.cast_mut();
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr.cast(), idx) };
        let two_ext = unsafe { &*cr.ext };
        let iu = idx as usize;
        let cached = if ne {
            unsafe { opt_slice(two_ext.jexpr_cache, iu + 1)[iu] }
        } else {
            ptr::null_mut()
        };
        let p = if ne && !cached.is_null() {
            let mut rc = leaf::custom_scan::AggPgexprResetCache::new(cached.cast());
            pg_try(|eb| unsafe { rc.call(eb) })?;
            cached
        } else {
            let cx = if ne {
                let estate = unsafe { ptr::read_unaligned(ps.cast::<*mut c_void>().add(2)) };
                let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
                pg_try(|eb| unsafe { ei.call(eb) })?;
                ei.arg0.cast::<HostMemCtx>()
            } else {
                unsafe { pg_mcxt_current() }
            };
            let _old_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx) };
            let mut op = leaf::custom_scan::AggPgexprOpen::new(
                nin,
                cx.cast(),
                if ne { ps.cast() } else { ptr::null_mut() },
                expr.cast(),
                vars.cast(),
                pin_m.cast(),
            );
            let res = pg_try(|eb| unsafe { op.call(eb) });
            if res.is_ok() && !op.arg0.is_null() {
                let mut et = leaf::primitives::ExprType::new(3, expr.cast());
                pg_try(|eb| unsafe { et.call(eb) })?;
                let mut bt = leaf::primitives::GetBaseType::new(et.oid0);
                pg_try(|eb| unsafe { bt.call(eb) })?;
                let pg = unsafe {
                    &mut *op
                        .arg0
                        .cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>()
                };
                pg.restype = bt.oid0;
            }
            drop(_old_mcxt);
            if let Err(e) = res {
                unsafe { pg_list_free(vars) };
                return Err(e);
            }
            if ne {
                unsafe { opt_slice_mut(two_ext.jexpr_cache, iu + 1)[iu] = op.arg0.cast() };
            }
            op.arg0.cast()
        };
        unsafe { pg_list_free(vars) };
        return Ok(p);
    }
    let drv = &ispec.derive[idx as usize];
    let (spec_m, drv_m, it_m) = (
        cr.inner_spec.cast_mut(),
        ptr::from_ref(drv).cast_mut(),
        it.cast_mut(),
    );
    let mut of = leaf::preaggregate::AggPgexprOf::new(
        spec_m.cast(),
        drv_m.cast(),
        it_m.cast(),
        pin_m.cast(),
    );
    pg_try(|eb| unsafe { of.call(eb) })?;
    let aux = drv.aux as usize;
    if !ispec.exec.is_null() {
        let items = unsafe { ptr::read_unaligned(ispec.exec.cast::<*mut *mut c_void>().add(3)) };
        if !items.is_null() && unsafe { !opt_slice(items, aux + 1)[aux].is_null() } {
            let mut rc = leaf::custom_scan::AggPgexprResetCache::new(of.arg0.cast());
            pg_try(|eb| unsafe { rc.call(eb) })?;
        }
    }
    Ok(of.arg0)
}
pub(crate) unsafe fn sift_f2pg_two_bind_filter_clause(
    ctx: &mut CTwoPreaggCtx,
    j: c_int,
) -> Result<bool, SiftError> {
    let cr = &mut *ctx;
    let fc = unsafe { (&*cr.ext).agg_fclause[j as usize] };
    let mut pi_opt = None;
    pg_try(|eb| {
        pi_opt = unsafe {
            sift_pg_f2_storage::storage::leaf::pg_bind_single_pred(
                cr.inner_spec.cast(),
                fc - 1,
                eb,
            )
        };
        sift_abi::SiftStatus::Ok
    })?;
    let Some(pi) = pi_opt else {
        return Ok(false);
    };
    let is_str = pi.oid1 == 2; // SPK_STR
    let ju = j as usize;
    cr.sp.filter_is_str[ju] = is_str;
    cr.sp.filter_str[ju] = if is_str { pi.arg1.cast() } else { ptr::null() };
    cr.sp.filter_len[ju] = if is_str { pi.oid3 } else { 0 };
    cr.sp.filter_int[ju] = if is_str { 0 } else { pi.number0 };
    Ok(true)
}
pub(crate) unsafe fn sift_f2pg_two_eval_expr(
    ctx: *mut CTwoPreaggCtx,
    mode: c_int,
    i: c_int,
    arg: *mut c_void,
    pg: *mut CSiftAggPgExpr,
    in_p: *const *const CSiftVec,
    isnull_out: &mut bool,
    cx: *mut HostMemCtx,
    put_vec: *mut CSiftVec,
    put_n: u32,
    put_typid: u32,
) -> Result<u64, SiftError> {
    unsafe {
        let _mcxt = (!cx.is_null()).then(|| sift_pg_base::pg::PgMcxtGuard::switch(cx));
        let mut d = 0u64;
        if mode == 0 {
            let cr = &*ctx;
            let mut a = leaf::custom_scan::AggVecPutDatum::new(
                put_n,
                put_typid as c_int,
                cr.sp.spine_cx.cast(),
                arg.cast(),
                cr.sp.spine_expr[i as usize].cast(),
                put_vec.cast(),
            );
            let res = pg_try(|eb| a.call(eb));
            let _rs = leaf::custom_scan::ResetExprContext::new(cr.sp.spine_cx.cast()).query();
            res?;
            d = a.value0;
            *isnull_out = a.flag0;
        } else if mode == 1 {
            let nu = node_view(arg.cast(), false);
            *isnull_out = nu.is_null;
            if !nu.is_null {
                sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(
                    put_vec,
                    0,
                    put_typid,
                    nu.value as usize,
                );
            }
        } else {
            let in_m = in_p.cast_mut();
            let mut ev = leaf::custom_scan::AggPgexprEvalOne::new(pg.cast(), in_m.cast());
            pg_try(|eb| ev.call(eb))?;
            let pgr =
                &*pg.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
            let nl = pgr.isnull[0];
            *isnull_out = nl;
            if !nl {
                let mut dc = leaf::primitives::DatumGetSize::new(
                    pgr.vals[0] as u64,
                    pgr.eval_byval,
                    i32::from(pgr.eval_typlen),
                );
                pg_try(|eb| dc.call(eb))?;
                d = dc.value0;
            }
            if !pgr.result_cx.is_null() {
                pg_try(|eb| {
                    sift_host_pg_mcxt_reset(pgr.result_cx, eb);
                    sift_abi::SiftStatus::Ok
                })?;
            }
            if !put_vec.is_null() && !nl {
                sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(
                    put_vec, put_n, put_typid, d as usize,
                );
            }
        }
        Ok(d)
    }
}
pub(crate) unsafe fn two_slot_begin(ctx: &CTwoPreaggCtx) -> Result<sift_pg_base::pg::PgMcxtGuard, SiftError> {
    let slot = ctx.sp.probe_slot;
    let per_tup: *mut HostMemCtx =
        unsafe { ptr::read_unaligned(ctx.sp.spine_cx.cast::<*mut HostMemCtx>().add(5)) };
    let old = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(per_tup) };
    let mut cl = leaf::custom_scan::ExecClearTuple::new(slot.cast());
    pg_try(|eb| unsafe { cl.call(eb) })?;
    let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
    pg_try(|eb| unsafe { sl.call(eb) })?;
    let n = sl.index0.max(0) as usize;
    unsafe {
        opt_slice_mut(sl.arg1.cast::<bool>(), n).fill(true);
        let vals_p: *mut usize = sl.arg0.cast();
        opt_slice_mut(vals_p, n).fill(0);
    }
    Ok(old)
}

pub(crate) unsafe fn two_slot_set_const(ctx: &CTwoPreaggCtx, att: c_int, node: *const c_void) -> Result<(), SiftError> {
    let slot = ctx.sp.probe_slot;
    let node_m = node.cast_mut();
    let nu = unsafe { node_view(node_m.cast(), false) };
    let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
    pg_try(|eb| unsafe { sl.call(eb) })?;
    let idx = (att - 1) as usize;
    unsafe { opt_slice_mut(sl.arg1.cast::<bool>(), idx + 1)[idx] = nu.is_null };
    let v = if nu.is_null {
        0
    } else {
        let mut dc = leaf::primitives::DatumGetSize::new(nu.value, nu.by_value, nu.const_len);
        pg_try(|eb| unsafe { dc.call(eb) })?;
        dc.value0 as usize
    };
    unsafe { ptr::write_unaligned(sl.arg0.cast::<usize>().add(idx), v) };
    Ok(())
}

pub(crate) unsafe fn two_slot_set_datum(
    ctx: &CTwoPreaggCtx,
    att: c_int,
    val: u64,
    isnull: bool,
) -> Result<(), SiftError> {
    let slot = ctx.sp.probe_slot;
    let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
    pg_try(|eb| unsafe { sl.call(eb) })?;
    let idx = (att - 1) as usize;
    unsafe {
        opt_slice_mut(sl.arg1.cast::<bool>(), idx + 1)[idx] = isnull;
        ptr::write_unaligned(sl.arg0.cast::<usize>().add(idx), val as usize);
    }
    Ok(())
}

pub(crate) unsafe fn two_slot_set_str(
    ctx: &CTwoPreaggCtx,
    att: c_int,
    ptr_in: *const c_void,
    len: u32,
) -> Result<(), SiftError> {
    let slot = ctx.sp.probe_slot;
    let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
    pg_try(|eb| unsafe { sl.call(eb) })?;
    let idx = (att - 1) as usize;
    unsafe { opt_slice_mut(sl.arg1.cast::<bool>(), idx + 1)[idx] = false };
    let p_m = ptr_in.cast_mut();
    let mut ct = leaf::primitives::CstringToText::new(len as c_int, p_m.cast());
    pg_try(|eb| unsafe { ct.call(eb) })?;
    unsafe { ptr::write_unaligned(sl.arg0.cast::<usize>().add(idx), ct.value0 as usize) };
    Ok(())
}

pub(crate) unsafe fn two_slot_store_virtual(ctx: &CTwoPreaggCtx) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::ExecStoreVirtualTuple::new(ctx.sp.probe_slot.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn two_slot_end(
    ctx: &CTwoPreaggCtx,
    old_cx: sift_pg_base::pg::PgMcxtGuard,
) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::ResetExprContext::new(ctx.sp.spine_cx.cast());
    let res = pg_try(|eb| unsafe { a.call(eb) });
    drop(old_cx);
    res
}
