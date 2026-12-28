use crate::common::sift_host_pg_mcxt_reset;
use crate::consts::{F2_MAX_SCAN_BOUNDS, SIFT_MEM_MAX_BLOCK};
use crate::map::cohort_kmap::{bounds_date_range, sift_rs_two_whole_month_days};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::two::core::abi::{
    CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, PgList, SiftErrBuf, SiftStatus};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_list_free, pg_list_len, pg_list_nth, pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
unsafe fn hist_span_days(heap_oid: u32, attno: i16, err: &mut SiftErrBuf) -> f64 {
    let mut a = leaf::primitives::SearchSysCache3::new(heap_oid, i32::from(attno));
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0.0;
    }
    a.cost0
}
pub(crate) struct SiftF2pgTwoQualRangeDaysArgs<'a0> {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut sift_abi::HostRelOptInfo,
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) spec: *const CSiftAggSpec,
    pub(crate) quals: *const sift_abi::PgList,
    pub(crate) relid: u32,
    pub(crate) fd: *mut f64,
    pub(crate) wd: *mut f64,
    pub(crate) sd: *mut f64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_qual_range_days(
    SiftF2pgTwoQualRangeDaysArgs {
        root,
        rel,
        heap,
        index,
        spec,
        quals,
        relid,
        fd,
        wd,
        sd,
        err,
    }: SiftF2pgTwoQualRangeDaysArgs<'_>,
) -> bool {
    unsafe {
        *fd = 0.0;
        *wd = 0.0;
        *sd = 0.0;
        let mut hrm = leaf::primitives::RelationGetDescr::new(heap.cast());
        hrm.call(err);
        let heap_oid = hrm.oid0;
        if !spec.is_null() {
            if root.is_null() || rel.is_null() {
                return false;
            }
            let mut att = 0i16;
            let mut a = leaf::custom_scan::AggRangeJoinPeriods::new(
                root,
                rel.cast(),
                spec.cast_mut().cast(),
                (&raw mut att).cast(),
            );
            if a.call(err) != SiftStatus::Ok || !a.flag0 {
                return false;
            }
            *wd = a.cost0;
            *fd = a.cost1;
            *sd = hist_span_days(heap_oid, att, err);
            return true;
        }
        if quals.is_null() {
            return false;
        }
        let mut inp: CSiftAggInput = core::mem::zeroed();
        let mut ii = leaf::custom_scan::AggInputInitRel::new(
            !index.is_null(),
            (&raw mut inp).cast(),
            (if !index.is_null() { index } else { heap }).cast(),
        );
        if ii.call(err) != SiftStatus::Ok {
            return false;
        }
        let mut bounds = [CSiftAggBound::default(); F2_MAX_SCAN_BOUNDS];
        let mut nb = 0i32;
        let mut att = 0i16;
        let nq = pg_list_len(quals.cast());
        use sift_pg_agg_exec::filter::periodic::CSiftAggRangeSet;
        for qi in 0..nq {
            let clause = pg_list_nth(quals.cast(), qi);
            let mut bo = leaf::custom_scan::AggBoundsOf::new(
                nb,
                relid,
                clause.cast(),
                (&raw mut inp).cast(),
                bounds.as_mut_ptr().cast(),
            );
            if bo.call(err) != SiftStatus::Ok {
                return false;
            }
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
            if or_a.call(err) == SiftStatus::Ok && or_a.flag0 {
                for rng in sift_pg_base::guard::opt_slice(rset.range, rset.nranges.max(0) as usize)
                {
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
            return false;
        }
        let mut ia = leaf::custom_scan::AggInputAttno::new(i32::from(att), (&raw mut inp).cast());
        ia.call(err);
        *sd = hist_span_days(heap_oid, ia.index1 as i16, err);
        true
    }
}
pub(crate) struct SiftF2pgTwoDerivedMetaArgs<'a0, 'a1, 'a2> {
    pub(crate) drel: *mut c_void,
    pub(crate) meta_out: *mut sift_pg_f2_scope::preagg::api::abi::CColMetaPageData,
    pub(crate) syn_out: *mut c_void,
    pub(crate) has_syn_out: *mut bool,
    pub(crate) guarded_out: *mut bool,
    pub(crate) total_blocks_out: &'a0 mut f64,
    pub(crate) meta_slab_end_out: &'a1 mut f64,
    pub(crate) compat_flags_out: *mut u64,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_derived_meta(
    SiftF2pgTwoDerivedMetaArgs {
        drel,
        meta_out,
        syn_out,
        has_syn_out,
        guarded_out,
        total_blocks_out,
        meta_slab_end_out,
        compat_flags_out,
        err,
    }: SiftF2pgTwoDerivedMetaArgs<'_, '_, '_>,
) {
    if !syn_out.is_null() {
        let mut hg = leaf::preaggregate::HorizonReadGuard::new(drel.cast());
        if unsafe { hg.call(err) } != SiftStatus::Ok {
            return;
        }
        unsafe { *guarded_out = hg.flag0 };
    }
    let mut mr = leaf::custom_scan::PreaggCostSynopsisReadMeta::new(
        drel.cast(),
        meta_out.cast(),
        syn_out.cast(),
    );
    if unsafe { mr.call(err) } != SiftStatus::Ok {
        return;
    }
    if !syn_out.is_null() && !has_syn_out.is_null() {
        unsafe { *has_syn_out = mr.flag0 };
    }
    let mut rm = leaf::primitives::RelationGetDescr {
        arg0: drel.cast(),
        flag0: true,
        ..Default::default()
    };
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return;
    }
    let meta = unsafe { &*meta_out };
    let meta_slab_end = unsafe { ptr::read_unaligned(meta_out.byte_add(80).cast::<u32>()) };
    unsafe {
        *total_blocks_out = rm.value0 as f64;
        *meta_slab_end_out = f64::from(meta_slab_end);
        sift_pg_base::guard::write_opt(compat_flags_out, meta.compat_flags);
    }
}
pub(crate) unsafe fn sift_f2pg_two_quals_eval_pg(
    lctx: &mut CSiftDerivedListBindCtx,
    index: *mut HostRel,
    lookup_oid: u32,
    where_str: *const c_char,
    actual: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    let mut to = leaf::primitives::TableOpen {
        oid1: lookup_oid,
        index0: 0,
        ..Default::default()
    };
    if unsafe { to.call(err) } != SiftStatus::Ok {
        return false;
    }
    let lookup = to.arg0;
    let mut lp = leaf::custom_scan::ListLookupPredicate::new(
        index.cast(),
        lookup.cast(),
        where_str.cast_mut().cast(),
    );
    let mut matched = unsafe { lp.call(err) == SiftStatus::Ok && lp.flag0 };
    let expected = lp.arg3;
    if matched {
        let mut fx = leaf::primitives::FixOpfuncids::new(expected.cast());
        let _ = unsafe { fx.call(err) };
        let lr = &mut *lctx;
        if !lr.static_quals_ready {
            let old = unsafe { pg_mcxt_switch(lr.cache_cx) };
            let mut ev = leaf::primitives::EvalConstExpressions::new(true, actual.cast());
            let _ = unsafe { ev.call(err) };
            let mut sn = leaf::custom_scan::ListLookupSimplifyNotnullCoalesce::new(
                lookup.cast(),
                ev.arg0.cast(),
            );
            let _ = unsafe { sn.call(err) };
            let mut cn = leaf::primitives::MakeAndsImplicit::new(sn.arg0.cast());
            let _ = unsafe { cn.call(err) };
            lr.static_quals_canon = cn.arg0.cast();
            lr.static_quals_ready = true;
            unsafe { pg_mcxt_switch(old) };
        }
        let ne = unsafe { pg_list_len(expected.cast()) };
        for i in 0..ne {
            let c = unsafe { pg_list_nth(expected.cast(), i) };
            let mut nt =
                leaf::custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
            unsafe { nt.call(err) };
            if !nt.flag0 {
                let mut lm = leaf::primitives::ListMember::new(lr.static_quals_canon.cast(), c);
                unsafe { lm.call(err) };
                if !lm.flag0 {
                    matched = false;
                }
            }
        }
        let ns = unsafe { pg_list_len(lr.static_quals_canon.cast()) };
        for i in 0..ns {
            if !matched {
                break;
            }
            let c = unsafe { pg_list_nth(lr.static_quals_canon.cast(), i) };
            let mut nt =
                leaf::custom_scan::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
            unsafe { nt.call(err) };
            if !nt.flag0 {
                let mut lm = leaf::primitives::ListMember::new(expected, c);
                unsafe { lm.call(err) };
                if !lm.flag0 {
                    matched = false;
                }
            }
        }
    }
    let _cl = unsafe { leaf::primitives::TableClose::new(lookup.cast()).query() };
    matched
}
pub(crate) unsafe fn sift_f2pg_two_validation_open(
    index: *mut HostRel,
    o: &CSiftF2GranOffer,
    cx: *mut HostMemCtx,
    mem: *mut CSiftMemTracker,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut lo = leaf::custom_scan::ListLookupOption::new(index.cast());
    if unsafe { lo.call(err) } != SiftStatus::Ok || lo.arg0.is_null() {
        return ptr::null_mut();
    }
    let list_opt = lo.arg0;
    let mut we = leaf::primitives::MemWouldExceed::new(mem.cast(), SIFT_MEM_MAX_BLOCK);
    unsafe { we.call(err) };
    if we.flag0 {
        return ptr::null_mut();
    }
    let or = o;
    let old = unsafe { pg_mcxt_switch(cx) };
    let mut dc = leaf::custom_scan::DerivedCacheOpen::new(
        index.cast(),
        or.rel.cast(),
        or.schema.cast_mut().cast(),
        list_opt.cast(),
        or.snap.cast(),
        cx.cast(),
        mem.cast(),
    );
    let st = unsafe { dc.call(err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        ptr::null_mut()
    } else {
        dc.arg0.cast()
    }
}
pub(crate) unsafe fn sift_f2pg_two_rdep_check(
    lookup: *mut SiftDerivedListPart,
    slot: u32,
    cache: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    let mut a = leaf::custom_scan::DerivedListMatchesView::new(slot, lookup.cast(), cache.cast());
    let ok = unsafe { a.call(err) == SiftStatus::Ok && a.flag0 };
    ok
}
pub(crate) unsafe fn sift_f2pg_two_open_eev(
    kept: *mut PgList,
    mapped: *mut c_void,
    cols_out: &mut u64,
    err: &mut SiftErrBuf,
) -> *mut sift_abi::handles::SiftAggElemEval {
    let mut cc = leaf::primitives::ListConcatCopy::new(kept.cast(), mapped.cast());
    if unsafe { cc.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let res = if cc.arg0.is_null() {
        ptr::null_mut()
    } else {
        let mut eo = leaf::preaggregate::AggElemEvalOpen::new(cc.arg0);
        if unsafe { eo.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        eo.arg0
    };
    unsafe { *cols_out = super::two_level_storage::sift_f2pg_two_eev_cols(res.cast()) };
    res.cast()
}
pub(crate) unsafe fn sift_f2pg_two_drop_slot_cx(
    slot: *mut sift_abi::HostSlot,
    cx: *mut sift_abi::PgExprContext,
    pg: *mut c_void,
    err: &mut SiftErrBuf,
) {
    if !pg.is_null() {
        unsafe { super::map_candidates::sift_pg_map_close_owned_pgexpr(pg) };
    }
    if !slot.is_null() {
        let _ = unsafe {
            leaf::custom_scan::ExecDropSingleTupleTableSlot::new(slot.cast()).with_status(err)
        };
    }
    if !cx.is_null() {
        let _ = unsafe { leaf::custom_scan::FreeExprContext::new(cx.cast()).with_status(err) };
    }
}
#[inline]
fn two_exec_ps(ispec: &CSiftAggSpec) -> *mut c_void {
    if ispec.exec.is_null() {
        ptr::null_mut()
    } else {
        unsafe { *ispec.exec.cast::<*mut c_void>() }
    }
}
pub(crate) struct SiftF2pgTwoJexprPrepArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) ctx: &'a0 CTwoPreaggCtx,
    pub(crate) is_jx: bool,
    pub(crate) idx: c_int,
    pub(crate) ne: &'a1 mut bool,
    pub(crate) hei: &'a2 mut bool,
    pub(crate) nin: &'a3 mut c_int,
    pub(crate) ridxs: *mut c_int,
    pub(crate) vars_out: &'a4 mut *mut PgList,
    pub(crate) it_out: *mut CSiftAggPgItem,
    pub(crate) err: &'a5 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_jexpr_prep(
    SiftF2pgTwoJexprPrepArgs {
        ctx,
        is_jx,
        idx,
        ne,
        hei,
        nin,
        ridxs,
        vars_out,
        it_out,
        err,
    }: SiftF2pgTwoJexprPrepArgs<'_, '_, '_, '_, '_, '_>,
) -> bool {
    let cr = ctx;
    let ispec = unsafe { &*cr.inner_spec };
    let ps = two_exec_ps(ispec);
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr.cast(), idx) };
        let mut ex = leaf::custom_scan::AggPgexprExec::new(expr.cast());
        if unsafe { ex.call(err) } != SiftStatus::Ok {
            return false;
        }
        *ne = ex.flag0;
        let two_ext = unsafe { &*cr.ext };
        if ex.flag0 && (ps.is_null() || two_ext.jexpr_cache.is_null()) {
            return false;
        }
        let mut pv = leaf::preaggregate::AggPgexprVars::new(expr.cast());
        if unsafe { pv.call(err) } != SiftStatus::Ok || !pv.flag0 || pv.arg1.is_null() {
            return false;
        }
        let vars = pv.arg1;
        *vars_out = vars.cast();
        let n = unsafe { pg_list_len(vars.cast()) };
        *nin = n;
        for c in 0..n {
            let vu = unsafe { node_view(pg_list_nth(vars.cast(), c).cast(), false) };
            unsafe { *ridxs.add(c as usize) = vu.attno - 1 };
        }
        return true;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let mut pi = leaf::custom_scan::AggPgexprItem::new(
        cr.inner_spec.cast_mut().cast(),
        drv.cast_mut().cast(),
        it_out.cast(),
    );
    if unsafe { pi.call(err) } != SiftStatus::Ok {
        return false;
    }
    let aux = unsafe { (*drv).aux } as usize;
    let has_item = if !ispec.exec.is_null() {
        let items = unsafe { *ispec.exec.cast::<*mut *mut c_void>().add(3) };
        !items.is_null() && unsafe { !(*items.add(aux)).is_null() }
    } else {
        false
    };
    let mut ex = leaf::custom_scan::AggPgexprExec::new(unsafe { (*it_out).expr.cast() });
    if unsafe { ex.call(err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *hei = has_item;
        *ne = ex.flag0;
        *nin = (*it_out).nin;
    }
    !(ex.flag0 && (ps.is_null() || !has_item))
}
pub(crate) struct SiftF2pgTwoJexprFinishArgs<'a0> {
    pub(crate) ctx: *const CTwoPreaggCtx,
    pub(crate) is_jx: bool,
    pub(crate) idx: c_int,
    pub(crate) ne: bool,
    pub(crate) vars: *mut PgList,
    pub(crate) it: *const CSiftAggPgItem,
    pub(crate) nin: c_int,
    pub(crate) pin: *const CSiftAggPgIn,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_jexpr_finish(
    SiftF2pgTwoJexprFinishArgs {
        ctx,
        is_jx,
        idx,
        ne,
        vars,
        it,
        nin,
        pin,
        err,
    }: SiftF2pgTwoJexprFinishArgs<'_>,
) -> *mut c_void {
    let cr = unsafe { &*ctx };
    let ispec = unsafe { &*cr.inner_spec };
    let ps = two_exec_ps(ispec);
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr.cast(), idx) };
        let two_ext = unsafe { &*cr.ext };
        let cached = if ne {
            unsafe { *two_ext.jexpr_cache.add(idx as usize) }
        } else {
            ptr::null_mut()
        };
        let p = if ne && !cached.is_null() {
            let mut rc = leaf::custom_scan::AggPgexprResetCache::new(cached.cast());
            let _ = unsafe { rc.call(err) };
            cached
        } else {
            let cx = if ne {
                let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
                let mut ei = leaf::preaggregate::EsQueryCxt::new(estate.cast());
                unsafe { ei.call(err) };
                ei.arg0.cast::<HostMemCtx>()
            } else {
                unsafe { pg_mcxt_current() }
            };
            let old = unsafe { pg_mcxt_switch(cx) };
            let mut op = leaf::custom_scan::AggPgexprOpen::new(
                nin,
                cx.cast(),
                if ne { ps.cast() } else { ptr::null_mut() },
                expr.cast(),
                vars.cast(),
                pin.cast_mut().cast(),
            );
            let st = unsafe { op.call(err) };
            if st == SiftStatus::Ok && !op.arg0.is_null() {
                let mut et = leaf::primitives::ExprType::new(3, expr.cast());
                unsafe { et.call(err) };
                let mut bt = leaf::primitives::GetBaseType::new(et.oid0);
                unsafe { bt.call(err) };
                let pg = op
                    .arg0
                    .cast::<sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr>();
                unsafe { (*pg).restype = bt.oid0 };
            }
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                unsafe { pg_list_free(vars) };
                return ptr::null_mut();
            }
            if ne {
                unsafe { *two_ext.jexpr_cache.add(idx as usize) = op.arg0.cast() };
            }
            op.arg0.cast()
        };
        unsafe { pg_list_free(vars) };
        return p;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let (st, of) = unsafe {
        leaf::preaggregate::AggPgexprOf::new(
            cr.inner_spec.cast_mut().cast(),
            drv.cast_mut().cast(),
            it.cast_mut().cast(),
            pin.cast_mut().cast(),
        )
        .with_status(err)
    };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let aux = unsafe { (*drv).aux } as usize;
    if !ispec.exec.is_null() {
        let items = unsafe { *ispec.exec.cast::<*mut *mut c_void>().add(3) };
        if !items.is_null() && unsafe { !(*items.add(aux)).is_null() } {
            let mut rc = leaf::custom_scan::AggPgexprResetCache::new(of.arg0.cast());
            let _ = unsafe { rc.call(err) };
        }
    }
    of.arg0
}
pub(crate) unsafe fn sift_f2pg_two_bind_filter_clause(
    ctx: &mut CTwoPreaggCtx,
    j: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let cr = &mut *ctx;
    let fc = unsafe { (*cr.ext).agg_fclause[j as usize] };
    let Some(pi) = (unsafe {
        sift_pg_f2_storage::storage::leaf::pg_bind_single_pred(cr.inner_spec.cast(), fc - 1, err)
    }) else {
        return false;
    };
    let is_str = pi.oid1 == 2; // SPK_STR
    let ju = j as usize;
    cr.sp.filter_is_str[ju] = is_str;
    cr.sp.filter_str[ju] = if is_str { pi.arg1.cast() } else { ptr::null() };
    cr.sp.filter_len[ju] = if is_str { pi.oid3 } else { 0 };
    cr.sp.filter_int[ju] = if is_str { 0 } else { pi.number0 };
    true
}
pub(crate) struct SiftF2pgTwoEvalExprArgs<'a0> {
    pub(crate) ctx: *mut CTwoPreaggCtx,
    pub(crate) mode: c_int,
    pub(crate) i: c_int,
    pub(crate) arg: *mut c_void,
    pub(crate) pg: *mut CSiftAggPgExpr,
    pub(crate) in_p: *const *const CSiftVec,
    pub(crate) isnull_out: &'a0 mut bool,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) put_vec: *mut CSiftVec,
    pub(crate) put_n: u32,
    pub(crate) put_typid: u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_eval_expr(
    SiftF2pgTwoEvalExprArgs {
        ctx,
        mode,
        i,
        arg,
        pg,
        in_p,
        isnull_out,
        cx,
        put_vec,
        put_n,
        put_typid,
        err,
    }: SiftF2pgTwoEvalExprArgs<'_>,
) -> u64 {
    unsafe {
        let old = if !cx.is_null() {
            pg_mcxt_switch(cx)
        } else {
            ptr::null_mut()
        };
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
            if a.call(err) == SiftStatus::Ok {
                d = a.value0;
                *isnull_out = a.flag0;
            }
            let _rs = leaf::custom_scan::ResetExprContext::new(cr.sp.spine_cx.cast()).query();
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
            let mut ev =
                leaf::custom_scan::AggPgexprEvalOne::new(pg.cast(), in_p.cast_mut().cast());
            if ev.call(err) == SiftStatus::Ok {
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
                    if dc.call(err) == SiftStatus::Ok {
                        d = dc.value0;
                    }
                }
                if !pgr.result_cx.is_null() {
                    sift_host_pg_mcxt_reset(pgr.result_cx, err);
                }
                if !put_vec.is_null() && !nl {
                    sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(
                        put_vec, put_n, put_typid, d as usize,
                    );
                }
            }
        }
        if !cx.is_null() {
            pg_mcxt_switch(old);
        }
        d
    }
}
pub(crate) struct SiftF2pgTwoSlotOpArgs<'a0, 'a1> {
    pub(crate) ctx: &'a0 CTwoPreaggCtx,
    pub(crate) op: c_int,
    pub(crate) att: c_int,
    pub(crate) val: u64,
    pub(crate) isnull: bool,
    pub(crate) ptr_in: *const c_void,
    pub(crate) len: u32,
    pub(crate) cx_io: &'a1 mut *mut HostMemCtx,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_f2pg_two_slot_op(
    SiftF2pgTwoSlotOpArgs {
        ctx,
        op,
        att,
        val,
        isnull,
        ptr_in,
        len,
        cx_io,
        err,
    }: SiftF2pgTwoSlotOpArgs<'_, '_>,
) {
    let cr = ctx;
    let slot = cr.sp.probe_slot;
    match op {
        0 => {
            let per_tup: *mut HostMemCtx =
                unsafe { *cr.sp.spine_cx.cast::<*mut HostMemCtx>().add(5) };
            unsafe { *cx_io = pg_mcxt_switch(per_tup) };
            let mut cl = leaf::custom_scan::ExecClearTuple::new(slot.cast());
            unsafe { cl.call(err) };
            let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let n = sl.index0 as usize;
            unsafe {
                ptr::write_bytes(sl.arg1.cast::<bool>(), 1, n);
                ptr::write_bytes(sl.arg0.cast::<usize>(), 0, n);
            }
        }
        1 => {
            let nu = unsafe { node_view(ptr_in.cast_mut().cast(), false) };
            let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.arg1.cast::<bool>().add(idx) = nu.is_null };
            let v = if nu.is_null {
                0
            } else {
                let mut dc =
                    leaf::primitives::DatumGetSize::new(nu.value, nu.by_value, nu.const_len);
                unsafe { dc.call(err) };
                dc.value0 as usize
            };
            unsafe { *sl.arg0.cast::<usize>().add(idx) = v };
        }
        2 | 3 => {
            let mut sl = leaf::custom_scan::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.arg1.cast::<bool>().add(idx) = op == 2 && isnull };
            let v = if op == 2 {
                val as usize
            } else {
                let mut ct =
                    leaf::primitives::CstringToText::new(len as c_int, ptr_in.cast_mut().cast());
                unsafe { ct.call(err) };
                ct.value0 as usize
            };
            unsafe { *sl.arg0.cast::<usize>().add(idx) = v };
        }
        4 => {
            let mut sv = leaf::custom_scan::ExecStoreVirtualTuple::new(slot.cast());
            unsafe { sv.call(err) };
        }
        _ => {
            let mut rs = leaf::custom_scan::ResetExprContext::new(cr.sp.spine_cx.cast());
            unsafe {
                rs.call(err);
                pg_mcxt_switch(*cx_io);
            }
        }
    }
}
