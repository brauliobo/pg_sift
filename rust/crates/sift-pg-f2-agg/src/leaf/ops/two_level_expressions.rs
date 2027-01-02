use crate::consts::{F2_MAX_SCAN_BOUNDS, SIFT_MEM_MAX_BLOCK};
use crate::leaf::preaggregate;
use crate::map::cohort_kmap::{bounds_date_range, sift_rs_two_whole_month_days};
use crate::two::core::abi::{CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::ast::list_iter_ptr;
use sift_pg_base::pg::borrow::PgRefOpt as _;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::leaf::{custom_scan, primitives};
use sift_pg_f2_storage::storage::leaf::{node_view, pg_list_free, pg_list_nth, pg_mcxt_current, pg_pfree};
fn hist_span_days(heap_oid: u32, attno: i16) -> Result<f64, SiftError> {
    let mut a = primitives::SearchSysCache3::new(heap_oid, i32::from(attno));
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
        let mut hrm = primitives::RelationGetDescr::new(heap.cast());
        pg_try(|eb| hrm.call(eb))?;
        let heap_oid = hrm.oid0;
        if !spec.is_null() {
            if root.is_null() || rel.is_null() {
                return Ok(false);
            }
            unsafe extern "C" fn wmd_cb(lo: f64, hi: f64, c: *mut c_void) -> f64 {
                if c as usize != 1 { sift_rs_two_whole_month_days(lo, hi) } else { 0.0 }
            }
            let mut att = 0i16;
            let mut w = 0.0f64;
            let mut f = 0.0f64;
            let ok = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_plan::plan::pb::exports::join::sift_agg_range_join_periods(
                    sift_pg_base::pg::borrow::PgRef::from_raw(root.cast()),
                    sift_pg_base::pg::borrow::PgRef::from_raw(rel.cast()),
                    Some(&*spec.cast()),
                    Some(&mut att),
                    wmd_cb,
                    None,
                    Some(&mut w),
                    Some(&mut f),
                )
            })?;
            if !ok {
                return Ok(false);
            }
            *wd = w;
            *fd = f;
            *sd = hist_span_days(heap_oid, att)?;
            return Ok(true);
        }
        if quals.is_null() {
            return Ok(false);
        }
        let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut ii = custom_scan::AggInputInitRel::new(
            !index.is_null(),
            (&raw mut inp).cast(),
            (if !index.is_null() { index } else { heap }).cast(),
        );
        pg_try(|eb| ii.call(eb))?;
        let mut bounds = [CSiftAggBound::default(); F2_MAX_SCAN_BOUNDS];
        let mut nb = 0i32;
        let mut att = 0i16;
        use sift_pg_agg_exec::filter::periodic::CSiftAggRangeSet;
        for clause in list_iter_ptr::<c_void>(quals.cast()) {
            let mut bo = custom_scan::AggBoundsOf::new(
                nb,
                relid,
                clause.cast(),
                (&raw mut inp).cast(),
                bounds.as_mut_ptr().cast(),
            );
            pg_try(|eb| bo.call(eb))?;
            nb = bo.index1;
            let mut rset = CSiftAggRangeSet { nranges: 0, range: ptr::null_mut(), periodic: false };
            let mut or_a =
                custom_scan::AggOrRangesOf::new(relid, clause.cast(), (&raw mut inp).cast(), (&raw mut rset).cast());
            pg_try(|eb| or_a.call(eb))?;
            if or_a.flag0 {
                for rng in opt_slice(rset.range, rset.nranges.max(0) as usize) {
                    if let Some((lo, hi, attr)) = bounds_date_range(&inp, &rng.bound[..rng.nbounds as usize]) {
                        att = attr;
                        *wd += hi - lo + 1.0;
                        *fd += sift_rs_two_whole_month_days(lo, hi);
                    }
                }
                if !rset.range.is_null() {
                    pg_pfree(rset.range);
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
        let mut ia = custom_scan::AggInputAttno::new(i32::from(att), (&raw mut inp).cast());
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
    unsafe {
        if !syn_out.is_null() {
            let mut hg = preaggregate::HorizonReadGuard::new(drel.cast());
            pg_try(|eb| hg.call(eb))?;
            *guarded_out = hg.flag0;
        }
        let mut mr = custom_scan::PreaggCostSynopsisReadMeta::new(drel.cast(), meta_out.cast(), syn_out.cast());
        pg_try(|eb| mr.call(eb))?;
        if !syn_out.is_null() && !has_syn_out.is_null() {
            *has_syn_out = mr.flag0;
        }
        let mut rm = primitives::RelationGetDescr { arg0: drel.cast(), flag0: true, ..Default::default() };
        pg_try(|eb| rm.call(eb))?;
        #[repr(C)]
        struct CColMetaSlabEndView {
            _pad: [u8; 80],
            meta_slab_end: u32,
        }
        const _: () = assert!(core::mem::offset_of!(CColMetaSlabEndView, meta_slab_end) == 80);
        let meta = &*meta_out;
        let meta_slab_end = ptr::addr_of!((&*meta_out.cast::<CColMetaSlabEndView>()).meta_slab_end).read_unaligned();

        *total_blocks_out = rm.value0 as f64;
        *meta_slab_end_out = f64::from(meta_slab_end);
        sift_pg_base::guard::write_opt(compat_flags_out, meta.compat_flags);

        Ok(())
    }
}
pub(crate) fn sift_f2pg_two_quals_eval_pg(
    lctx: &mut CSiftDerivedListBindCtx,
    index: &HostRel,
    lookup_oid: u32,
    where_str: Option<&core::ffi::CStr>,
    actual: Option<&PgList>,
) -> Result<bool, SiftError> {
    let index = index.as_ptr();
    let where_str = where_str.map_or(ptr::null(), |s| s.as_ptr());
    let actual = actual.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut());
    unsafe {
        let mut to = primitives::TableOpen { oid1: lookup_oid, index0: 0, ..Default::default() };
        pg_try(|eb| to.call(eb))?;
        let lookup = to.arg0;
        let res = (|| -> Result<bool, SiftError> {
            let ws_m = where_str.cast_mut();
            let mut lp = custom_scan::ListLookupPredicate::new(index.cast(), lookup.cast(), ws_m.cast());
            pg_try(|eb| lp.call(eb))?;
            let mut matched = lp.flag0;
            let expected = lp.arg3;
            if matched {
                let mut fx = primitives::FixOpfuncids::new(expected.cast());
                pg_try(|eb| fx.call(eb))?;
                let lr = &mut *lctx;
                if !lr.static_quals_ready {
                    let _old_mcxt = PgMcxtGuard::switch(lr.cache_cx);
                    let mut ev = primitives::EvalConstExpressions::new(true, actual.cast());
                    pg_try(|eb| ev.call(eb))?;
                    let mut sn = custom_scan::ListLookupSimplifyNotnullCoalesce::new(lookup.cast(), ev.arg0.cast());
                    pg_try(|eb| sn.call(eb))?;
                    let mut cn = primitives::MakeAndsImplicit::new(sn.arg0.cast());
                    pg_try(|eb| cn.call(eb))?;
                    lr.static_quals_canon = cn.arg0.cast();
                    lr.static_quals_ready = true;
                    drop(_old_mcxt);
                }
                for c in list_iter_ptr::<c_void>(expected.cast()) {
                    let mut nt = custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
                    pg_try(|eb| nt.call(eb))?;
                    if !nt.flag0 {
                        let mut lm = primitives::ListMember::new(lr.static_quals_canon.cast(), c);
                        pg_try(|eb| lm.call(eb))?;
                        if !lm.flag0 {
                            matched = false;
                        }
                    }
                }
                for c in list_iter_ptr::<c_void>(lr.static_quals_canon.cast()) {
                    if !matched {
                        break;
                    }
                    let mut nt = custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
                    pg_try(|eb| nt.call(eb))?;
                    if !nt.flag0 {
                        let mut lm = primitives::ListMember::new(expected, c);
                        pg_try(|eb| lm.call(eb))?;
                        if !lm.flag0 {
                            matched = false;
                        }
                    }
                }
            }
            Ok(matched)
        })();
        let _cl = primitives::TableClose::new(lookup.cast()).query();
        res
    }
}
pub(crate) unsafe fn sift_f2pg_two_validation_open(
    index: *mut HostRel,
    o: &GranuleOffer<'_>,
    cx: *mut HostMemCtx,
    mem: *mut CSiftMemTracker,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        let mut lo = custom_scan::ListLookupOption::new(index.cast());
        pg_try(|eb| lo.call(eb))?;
        if lo.arg0.is_null() {
            return Ok(ptr::null_mut());
        }
        let list_opt = lo.arg0;
        let mut we = primitives::MemWouldExceed::new(mem.cast(), SIFT_MEM_MAX_BLOCK);
        pg_try(|eb| we.call(eb))?;
        if we.flag0 {
            return Ok(ptr::null_mut());
        }
        let _old_mcxt = PgMcxtGuard::switch(cx);
        let mut dc = custom_scan::DerivedCacheOpen::new(
            index.cast(),
            o.record().rel.cast(),
            o.record().schema.cast::<c_void>().cast_mut().cast(),
            list_opt.cast(),
            o.record().snap.cast(),
            cx.cast(),
            mem.cast(),
        );
        let res = pg_try(|eb| dc.call(eb));
        drop(_old_mcxt);
        res?;
        Ok(dc.arg0.cast())
    }
}
pub(crate) fn sift_f2pg_two_rdep_check<C>(
    lookup: &mut SiftDerivedListPart,
    slot: u32,
    cache: &mut C,
) -> Result<bool, SiftError> {
    let mut a =
        custom_scan::DerivedListMatchesView::new(slot, ptr::from_mut(lookup).cast(), ptr::from_mut(cache).cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}
pub(crate) fn sift_f2pg_two_open_eev(
    kept: Option<&mut PgList>,
    mapped: Option<&PgList>,
    cols_out: &mut u64,
) -> Result<*mut sift_abi::handles::SiftAggElemEval, SiftError> {
    unsafe {
        let mut cc = primitives::ListConcatCopy::new(
            kept.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            mapped.map_or(ptr::null_mut(), |l| ptr::from_ref(l).cast_mut()).cast(),
        );
        pg_try(|eb| cc.call(eb))?;
        let res: *mut sift_abi::handles::SiftAggElemEval = if cc.arg0.is_null() {
            ptr::null_mut()
        } else {
            sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_eval_open(
                    sift_pg_base::pg::mcxt_current(),
                    cc.arg0.cast(),
                )
            })?
        };
        *cols_out = super::two_level_storage::sift_f2pg_two_eev_cols(res.as_mut());
        Ok(res.cast())
    }
}
pub(crate) fn sift_f2pg_two_drop_slot_cx(
    slot: Option<&mut sift_abi::HostSlot>,
    cx: Option<&mut sift_abi::PgExprContext>,
    pg: Option<&mut CSiftAggPgExpr>,
) -> Result<(), SiftError> {
    unsafe {
        if let Some(pg) = pg {
            super::map_candidates::sift_pg_map_close_owned_pgexpr(pg);
        }
        let mut res = Ok(());
        if let Some(slot) = slot {
            let mut a = custom_scan::ExecDropSingleTupleTableSlot::new(slot.as_ptr().cast());
            res = res.and(pg_try(|eb| a.call(eb)));
        }
        if let Some(cx) = cx {
            let mut a = custom_scan::FreeExprContext::new(ptr::from_mut(cx).cast());
            res = res.and(pg_try(|eb| a.call(eb)));
        }
        res
    }
}
#[inline]
fn two_exec_ps(ispec: &CSiftAggSpec) -> *mut c_void {
    if ispec.exec.is_null() { ptr::null_mut() } else { unsafe { *ispec.exec.cast::<*mut c_void>() } }
}
pub(crate) fn sift_f2pg_two_jexpr_prep(
    ctx: &CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: &mut bool,
    hei: &mut bool,
    nin: &mut c_int,
    ridxs: &mut [c_int],
    vars_out: &mut *mut PgList,
    it_out: &mut CSiftAggPgItem,
) -> Result<bool, SiftError> {
    unsafe {
        let cr = ctx;
        let ispec = &*cr.inner_spec;
        let ps = two_exec_ps(ispec);
        if is_jx {
            let ext = &*ispec.ext;
            let expr = pg_list_nth(ext.jexpr.cast::<sift_abi::PgList>().as_ref(), idx).as_ptr();
            let mut ex = custom_scan::AggPgexprExec::new(expr.cast());
            pg_try(|eb| ex.call(eb))?;
            *ne = ex.flag0;
            let two_ext = &*cr.ext;
            if ex.flag0 && (ps.is_null() || two_ext.jexpr_cache.is_null()) {
                return Ok(false);
            }
            let mut vars: *mut sift_abi::PgList = ptr::null_mut();
            let ok = sift_pg_base::pg::pg_try_call(|| {
                sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(expr.cast(), 1, 0, &raw mut vars)
            })?;
            if !ok || vars.is_null() {
                return Ok(false);
            }
            *vars_out = vars.cast();
            let vars_iter = list_iter_ptr::<c_void>(vars.cast());
            let n = vars_iter.len() as c_int;
            *nin = n;
            let rsl = &mut ridxs[..n.max(0) as usize];
            for (slot, var) in rsl.iter_mut().zip(vars_iter) {
                let vu = node_view(var.cast::<sift_abi::PgNode>().as_ref(), false);
                *slot = vu.attno - 1;
            }
            return Ok(true);
        }
        let drv = &ispec.derive[idx as usize];
        let (spec_m, drv_m) = (cr.inner_spec.cast_mut(), ptr::from_ref(drv).cast_mut());
        pg_try(|eb| {
            crate::leaf::pg_req::scan::sift_pg_f2scan_agg_pgexpr_item(
                spec_m.cast(),
                drv_m.cast(),
                ptr::from_mut(it_out).cast(),
                eb,
            )
        })?;
        let aux = drv.aux as usize;
        let has_item = if !ispec.exec.is_null() {
            let items = opt_slice(ispec.exec.cast::<*mut *mut c_void>(), 4)[3];
            !items.is_null() && (!opt_slice(items, aux + 1)[aux].is_null())
        } else {
            false
        };
        let it_ref = &*it_out;
        let mut ex = custom_scan::AggPgexprExec::new(it_ref.expr.cast());
        pg_try(|eb| ex.call(eb))?;
        *hei = has_item;
        *ne = ex.flag0;
        *nin = it_ref.nin;
        Ok(!(ex.flag0 && (ps.is_null() || !has_item)))
    }
}
pub(crate) fn sift_f2pg_two_jexpr_finish(
    ctx: &CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: bool,
    vars: Option<&mut PgList>,
    it: &CSiftAggPgItem,
    pin: &[CSiftAggPgIn],
) -> Result<*mut c_void, SiftError> {
    let vars = vars.map_or(ptr::null_mut(), ptr::from_mut);
    let nin = pin.len() as c_int;
    let pin_m = pin.as_ptr().cast_mut();
    unsafe {
        let cr = ctx;
        let ispec = &*cr.inner_spec;
        let ps = two_exec_ps(ispec);
        if is_jx {
            let ext = &*ispec.ext;
            let expr = pg_list_nth(ext.jexpr.cast::<sift_abi::PgList>().as_ref(), idx).as_ptr();
            let two_ext = &*cr.ext;
            let iu = idx as usize;
            let cached = if ne { opt_slice(two_ext.jexpr_cache, iu + 1)[iu] } else { ptr::null_mut() };
            let p = if ne && !cached.is_null() {
                let mut rc = custom_scan::AggPgexprResetCache::new(cached.cast());
                pg_try(|eb| rc.call(eb))?;
                cached
            } else {
                let cx = if ne {
                    let estate = opt_slice(ps.cast::<*mut c_void>(), 3)[2];
                    let mut ei = preaggregate::EsQueryCxt::new(estate.cast());
                    pg_try(|eb| ei.call(eb))?;
                    ei.arg0.cast::<HostMemCtx>()
                } else {
                    pg_mcxt_current()
                };
                let _old_mcxt = PgMcxtGuard::switch(cx);
                let mut op = custom_scan::AggPgexprOpen::new(
                    nin,
                    cx.cast(),
                    if ne { ps.cast() } else { ptr::null_mut() },
                    expr.cast(),
                    vars.cast(),
                    pin_m.cast(),
                );
                let res = pg_try(|eb| op.call(eb));
                if res.is_ok() && !op.arg0.is_null() {
                    let mut et = primitives::ExprType::new(3, expr.cast());
                    pg_try(|eb| et.call(eb))?;
                    let mut bt = primitives::GetBaseType::new(et.oid0);
                    pg_try(|eb| bt.call(eb))?;
                    let pg = &mut *op.arg0.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
                    pg.restype = bt.oid0;
                }
                drop(_old_mcxt);
                if let Err(e) = res {
                    pg_list_free(vars);
                    return Err(e);
                }
                if ne {
                    opt_slice_mut(two_ext.jexpr_cache, iu + 1)[iu] = op.arg0.cast();
                }
                op.arg0.cast()
            };
            pg_list_free(vars);
            return Ok(p);
        }
        let drv = &ispec.derive[idx as usize];
        let of_ptr = sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_of(
                sift_pg_base::pg::mcxt_current().cast(),
                cr.inner_spec.cast(),
                ptr::from_ref(drv).cast(),
                ptr::from_ref(it).cast(),
                pin_m.cast(),
            )
        })?;
        let aux = drv.aux as usize;
        if !ispec.exec.is_null() {
            let items = opt_slice(ispec.exec.cast::<*mut *mut c_void>(), 4)[3];
            if !items.is_null() && (!opt_slice(items, aux + 1)[aux].is_null()) {
                let mut rc = custom_scan::AggPgexprResetCache::new(of_ptr.cast());
                pg_try(|eb| rc.call(eb))?;
            }
        }
        Ok(of_ptr.cast())
    }
}
pub(crate) fn sift_f2pg_two_bind_filter_clause(ctx: &mut CTwoPreaggCtx, j: c_int) -> Result<bool, SiftError> {
    unsafe {
        let cr = &mut *ctx;
        let fc = (&*cr.ext).agg_fclause[j as usize];
        let Some(pi) = (super::preagg_direct::pg_bind_single_pred(
            &*cr.inner_spec.cast::<sift_abi::handles::SiftAggSpec>(),
            fc - 1,
        ))?
        else {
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
}
pub(crate) fn sift_f2pg_two_eval_expr(
    ctx: &CTwoPreaggCtx,
    mode: c_int,
    i: c_int,
    arg: Option<&c_void>,
    pg: Option<&mut CSiftAggPgExpr>,
    in_p: &[*const CSiftVec],
    isnull_out: &mut bool,
    cx: Option<&HostMemCtx>,
    put_vec: Option<&mut CSiftVec>,
    put_n: u32,
    put_typid: u32,
) -> Result<u64, SiftError> {
    let arg = arg.map_or(ptr::null_mut(), |a| ptr::from_ref(a).cast_mut());
    let put_vec = put_vec.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let _mcxt = cx.map(|c| PgMcxtGuard::switch(c.as_ptr()));
        let mut d = 0u64;
        if mode == 0 {
            let mut a = custom_scan::AggVecPutDatum::new(
                put_n,
                put_typid as c_int,
                ctx.sp.spine_cx.cast(),
                arg.cast(),
                ctx.sp.spine_expr[i as usize].cast(),
                put_vec.cast(),
            );
            let res = pg_try(|eb| a.call(eb));
            let _rs = custom_scan::ResetExprContext::new(ctx.sp.spine_cx.cast()).query();
            res?;
            d = a.value0;
            *isnull_out = a.flag0;
        } else if mode == 1 {
            let nu = node_view(arg.cast::<sift_abi::PgNode>().as_ref(), false);
            *isnull_out = nu.is_null;
            if !nu.is_null {
                sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(put_vec, 0, put_typid, nu.value as usize);
            }
        } else if let Some(pg) = pg {
            let pg_p = ptr::from_mut(pg);
            let mut ev = custom_scan::AggPgexprEvalOne::new(pg_p.cast(), in_p.as_ptr().cast_mut().cast());
            pg_try(|eb| ev.call(eb))?;
            let pgr = &*pg_p.cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
            let nl = pgr.isnull[0];
            *isnull_out = nl;
            if !nl {
                let mut dc =
                    primitives::DatumGetSize::new(pgr.vals[0] as u64, pgr.eval_byval, i32::from(pgr.eval_typlen));
                pg_try(|eb| dc.call(eb))?;
                d = dc.value0;
            }
            if !pgr.result_cx.is_null() {
                sift_pg_base::pg::mcxt::host_mcxt_reset(pgr.result_cx)?;
            }
            if !put_vec.is_null() && !nl {
                sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(put_vec, put_n, put_typid, d as usize);
            }
        }
        Ok(d)
    }
}
pub(crate) fn two_slot_begin(ctx: &CTwoPreaggCtx) -> Result<PgMcxtGuard, SiftError> {
    unsafe {
        let slot = ctx.sp.probe_slot;
        let per_tup = opt_slice(ctx.sp.spine_cx.cast::<*mut HostMemCtx>(), 6)[5];
        let old = PgMcxtGuard::switch(per_tup);
        let mut cl = custom_scan::ExecClearTuple::new(slot.cast());
        pg_try(|eb| cl.call(eb))?;
        let mut sl = custom_scan::TtsValues::new(21, slot.cast());
        pg_try(|eb| sl.call(eb))?;
        let n = sl.index0.max(0) as usize;
        {
            opt_slice_mut(sl.arg1.cast::<bool>(), n).fill(true);
            let vals_p: *mut usize = sl.arg0.cast();
            opt_slice_mut(vals_p, n).fill(0);
        }
        Ok(old)
    }
}

pub(crate) fn two_slot_set_const(
    ctx: &CTwoPreaggCtx,
    att: c_int,
    node: Option<&sift_abi::PgNode>,
) -> Result<(), SiftError> {
    let nu = node_view(node, false);
    let v = if nu.is_null {
        0
    } else {
        let mut dc = primitives::DatumGetSize::new(nu.value, nu.by_value, nu.const_len);
        pg_try(|eb| unsafe { dc.call(eb) })?;
        dc.value0
    };
    two_slot_set_datum(ctx, att, v, nu.is_null)
}

pub(crate) fn two_slot_set_datum(ctx: &CTwoPreaggCtx, att: c_int, val: u64, isnull: bool) -> Result<(), SiftError> {
    unsafe {
        let slot = ctx.sp.probe_slot;
        let mut sl = custom_scan::TtsValues::new(21, slot.cast());
        pg_try(|eb| sl.call(eb))?;
        let idx = (att - 1) as usize;

        opt_slice_mut(sl.arg1.cast::<bool>(), idx + 1)[idx] = isnull;
        opt_slice_mut(sl.arg0.cast::<usize>(), idx + 1)[idx] = val as usize;

        Ok(())
    }
}

pub(crate) fn two_slot_set_str(ctx: &CTwoPreaggCtx, att: c_int, bytes: &[u8]) -> Result<(), SiftError> {
    let mut ct = primitives::CstringToText::new(bytes.len() as c_int, bytes.as_ptr().cast_mut().cast());
    pg_try(|eb| unsafe { ct.call(eb) })?;
    two_slot_set_datum(ctx, att, ct.value0, false)
}

pub(crate) fn two_slot_store_virtual(ctx: &CTwoPreaggCtx) -> Result<(), SiftError> {
    let mut a = custom_scan::ExecStoreVirtualTuple::new(ctx.sp.probe_slot.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn two_slot_end(ctx: &CTwoPreaggCtx, old_cx: PgMcxtGuard) -> Result<(), SiftError> {
    let mut a = custom_scan::ResetExprContext::new(ctx.sp.spine_cx.cast());
    let res = pg_try(|eb| unsafe { a.call(eb) });
    drop(old_cx);
    res
}
