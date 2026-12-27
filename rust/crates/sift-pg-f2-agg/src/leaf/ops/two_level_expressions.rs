use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};

use crate::common::sift_host_pg_mcxt_reset;
use crate::map::cohort_kmap::{bounds_date_range, sift_rs_two_whole_month_days};
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::two::core::abi::{
    CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx,
};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_agg_plan::plan::expr::lower::CSiftAggInput;
use sift_pg_f2_scope::preagg::lookup_deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_REL_OPEN_CLOSE, F2AggLeafArgs, call_a, pg_list_free, pg_list_len, pg_list_nth,
    pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};

use crate::consts::{F2_MAX_SCAN_BOUNDS, SIFT_MEM_MAX_BLOCK};

// PG NodeTag constants (verified in PG 17/18/19 `nodes/nodetags.h`? NEVER guess NodeTag values!
// Instead use a tiny tag helper OR match via `leaf_c`!).
// Wait: let's check `two_ps_inspect` — PG NodeTag numbers change across PG 17/18/19!
// So let's return small stable kind ints in `leaf_c` op 202 w=1 (`s[2]`: 1=Append/MergeAppend, 2=NestLoop, 3=Hash/MergeJoin, 4=Subquery/CteScan, 5=CustomScan, 6=IndexOnlyScan, 7=IndexScan, 8=BitmapHeapScan)!
// That is 100% PG-version-independent!

unsafe fn hist_span_days(heap_oid: u32, attno: i16, err: *mut SiftErrBuf) -> f64 {
    let mut a = leaf::primitives_pg::SearchSysCache3::new(heap_oid, i32::from(attno));
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return 0.0;
    }
    a.cost0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_qual_range_days(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CSiftAggSpec,
    quals: *const c_void,
    relid: u32,
    fd: *mut f64,
    wd: *mut f64,
    sd: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        *fd = 0.0;
        *wd = 0.0;
        *sd = 0.0;
    }
    let mut hrm = leaf::primitives_pg::RelationGetDescr::new(heap.cast());
    unsafe { hrm.call(err) };
    let heap_oid = hrm.oid0;
    if !spec.is_null() {
        if root.is_null() || rel.is_null() {
            return false;
        }
        let mut att = 0i16;
        let mut a = leaf::custom_scan_pg::AggRangeJoinPeriods::new(
            root.cast(),
            rel.cast(),
            spec.cast_mut().cast(),
            (&raw mut att).cast(),
        );
        if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
            return false;
        }
        unsafe {
            *wd = a.cost0;
            *fd = a.cost1;
            *sd = hist_span_days(heap_oid, att, err);
        }
        return true;
    }
    if quals.is_null() {
        return false;
    }
    let mut inp: CSiftAggInput = unsafe { core::mem::zeroed() };
    let mut ii = leaf::custom_scan_pg::AggInputInitRel::new(
        !index.is_null(),
        (&raw mut inp).cast(),
        (if !index.is_null() { index } else { heap }).cast(),
    );
    if unsafe { ii.call(err) } != SiftStatus::Ok {
        return false;
    }
    let mut bounds = [CSiftAggBound::default(); F2_MAX_SCAN_BOUNDS];
    let mut nb = 0i32;
    let mut att = 0i16;
    let nq = unsafe { pg_list_len(quals) };
    use sift_pg_agg_exec::filter::periodic::CSiftAggRangeSet;
    for qi in 0..nq {
        let clause = unsafe { pg_list_nth(quals, qi) };
        let mut bo = leaf::custom_scan_pg::AggBoundsOf::new(
            nb,
            relid,
            clause.cast(),
            (&raw mut inp).cast(),
            bounds.as_mut_ptr().cast(),
        );
        if unsafe { bo.call(err) } != SiftStatus::Ok {
            return false;
        }
        nb = bo.index1;
        let mut rset = CSiftAggRangeSet {
            nranges: 0,
            range: ptr::null_mut(),
            periodic: false,
        };
        let mut or_a = leaf::custom_scan_pg::AggOrRangesOf::new(
            relid,
            clause.cast(),
            (&raw mut inp).cast(),
            (&raw mut rset).cast(),
        );
        if unsafe { or_a.call(err) } == SiftStatus::Ok && or_a.flag0 {
            // SAFETY: `rset.range` covers the input range.
            for rng in
                unsafe { sift_pg_base::guard::opt_slice(rset.range, rset.nranges.max(0) as usize) }
            {
                if let Some((lo, hi, attr)) =
                    bounds_date_range(&inp, &rng.bound[..rng.nbounds as usize])
                {
                    att = attr;
                    unsafe {
                        *wd += hi - lo + 1.0;
                        *fd += sift_rs_two_whole_month_days(lo, hi);
                    }
                }
            }
            if !rset.range.is_null() {
                unsafe { pg_pfree(rset.range.cast()) };
            }
        }
    }
    if let Some((lo, hi, attr)) = bounds_date_range(&inp, &bounds[..nb as usize]) {
        att = attr;
        unsafe {
            *wd = hi - lo + 1.0;
            *fd = sift_rs_two_whole_month_days(lo, hi);
        }
    }
    if unsafe { *wd } <= 0.0 || att <= 0 {
        return false;
    }
    let mut ia = leaf::custom_scan_pg::AggInputAttno::new(i32::from(att), (&raw mut inp).cast());
    unsafe { ia.call(err) };
    unsafe { *sd = hist_span_days(heap_oid, ia.index1 as i16, err) };
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_derived_meta(
    drel: *mut c_void,
    meta_out: *mut c_void,
    syn_out: *mut c_void,
    has_syn_out: *mut bool,
    guarded_out: *mut bool,
    total_blocks_out: &mut f64,
    meta_slab_end_out: &mut f64,
    compat_flags_out: *mut u64,
    err: *mut SiftErrBuf,
) {
    if !syn_out.is_null() {
        let mut hg = leaf::preaggregate_pg::HorizonReadGuard::new(drel.cast());
        if unsafe { hg.call(err) } != SiftStatus::Ok {
            return;
        }
        unsafe { *guarded_out = hg.flag0 };
    }
    let mut mr = leaf::custom_scan_pg::PreaggCostSynopsisReadMeta::new(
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
    let mut rm = leaf::primitives_pg::RelationGetDescr {
        arg0: drel.cast(),
        flag0: true,
        ..Default::default()
    };
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return;
    }
    let meta = unsafe { &*meta_out.cast::<sift_pg_f2_scope::preagg::api::abi::CColMetaPageData>() };
    // `meta_slab_end` (`u32`) sits immediately after `high_water` (offset 76 + 4 = 80).
    let meta_slab_end = unsafe { ptr::read_unaligned(meta_out.byte_add(80).cast::<u32>()) };
    unsafe {
        *total_blocks_out = rm.value0 as f64;
        *meta_slab_end_out = f64::from(meta_slab_end);
        if !compat_flags_out.is_null() {
            *compat_flags_out = meta.compat_flags;
        }
    }
}

pub(crate) unsafe fn sift_f2pg_two_quals_eval_pg(
    lctx: *mut CSiftDerivedListBindCtx,
    index: *mut HostRel,
    lookup_oid: u32,
    where_str: *const c_char,
    actual: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut to = F2AggLeafArgs::default().ws_arr([0, lookup_oid]);
    to.s[0] = 0; // NoLock
    if unsafe { call_a(A_REL_OPEN_CLOSE, &mut to, err) } != SiftStatus::Ok {
        return false;
    }
    let lookup = to.p[0];
    let mut lp = leaf::custom_scan_pg::ListLookupPredicate::new(
        index.cast(),
        lookup.cast(),
        where_str.cast_mut().cast(),
    );
    let mut matched = unsafe { lp.call(err) == SiftStatus::Ok && lp.flag0 };
    let expected = lp.arg3;
    if matched {
        let mut fx = leaf::primitives_pg::FixOpfuncids::new(expected.cast());
        let _ = unsafe { fx.call(err) };
        let lr = unsafe { &mut *lctx };
        if !lr.static_quals_ready {
            let old = unsafe { pg_mcxt_switch(lr.cache_cx) };
            let mut ev = leaf::primitives_pg::EvalConstExpressions::new(true, actual.cast());
            let _ = unsafe { ev.call(err) };
            let mut sn = leaf::custom_scan_pg::ListLookupSimplifyNotnullCoalesce::new(
                lookup.cast(),
                (ev.arg0).cast(),
            );
            let _ = unsafe { sn.call(err) };
            let mut cn = leaf::primitives_pg::MakeAndsImplicit::new((sn.arg0).cast());
            let _ = unsafe { cn.call(err) };
            lr.static_quals_canon = cn.arg0;
            lr.static_quals_ready = true;
            unsafe { pg_mcxt_switch(old) };
        }
        let ne = unsafe { pg_list_len(expected) };
        for i in 0..ne {
            let c = unsafe { pg_list_nth(expected, i) };
            let mut nt =
                leaf::custom_scan_pg::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
            unsafe { nt.call(err) };
            if !nt.flag0 {
                let mut lm =
                    leaf::primitives_pg::ListMember::new(lr.static_quals_canon.cast(), c.cast());
                unsafe { lm.call(err) };
                if !lm.flag0 {
                    matched = false;
                }
            }
        }
        let ns = unsafe { pg_list_len(lr.static_quals_canon) };
        for i in 0..ns {
            if !matched {
                break;
            }
            let c = unsafe { pg_list_nth(lr.static_quals_canon, i) };
            let mut nt =
                leaf::custom_scan_pg::ListLookupNotnullTautology::new(lookup.cast(), c.cast());
            unsafe { nt.call(err) };
            if !nt.flag0 {
                let mut lm = leaf::primitives_pg::ListMember::new(expected.cast(), c.cast());
                unsafe { lm.call(err) };
                if !lm.flag0 {
                    matched = false;
                }
            }
        }
    }
    let _cl = unsafe { leaf::primitives_pg::TableClose::new(lookup.cast()).query() };
    matched
}

pub(crate) unsafe fn sift_f2pg_two_validation_open(
    index: *mut HostRel,
    o: *const CSiftF2GranOffer,
    cx: *mut HostMemCtx,
    mem: *mut CSiftMemTracker,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut lo = leaf::custom_scan_pg::ListLookupOption::new(index.cast());
    if unsafe { lo.call(err) } != SiftStatus::Ok || lo.arg0.is_null() {
        return ptr::null_mut();
    }
    let list_opt = lo.arg0;
    let mut we = leaf::primitives_pg::MemWouldExceed::new(mem.cast(), SIFT_MEM_MAX_BLOCK);
    unsafe { we.call(err) };
    if we.flag0 {
        return ptr::null_mut();
    }
    let or = unsafe { &*o };
    let old = unsafe { pg_mcxt_switch(cx) };
    let mut dc = leaf::custom_scan_pg::DerivedCacheOpen::new(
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
        dc.arg0
    }
}

pub(crate) unsafe fn sift_f2pg_two_rdep_check(
    lookup: *mut SiftDerivedListPart,
    slot: u32,
    cache: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::custom_scan_pg::DerivedListMatchesView::new(slot, lookup.cast(), cache.cast());
    let ok = unsafe { a.call(err) == SiftStatus::Ok && a.flag0 };
    // Reset `cache->scratch_cx` — done cleanly in C or via `cache`!
    ok
}

pub(crate) unsafe fn sift_f2pg_two_open_eev(
    kept: *mut c_void,
    mapped: *mut c_void,
    cols_out: &mut u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut cc = leaf::primitives_pg::ListConcatCopy::new(kept.cast(), mapped.cast());
    if unsafe { cc.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let res = if cc.arg0.is_null() {
        ptr::null_mut()
    } else {
        let mut eo = leaf::preaggregate_pg::AggElemEvalOpen::new((cc.arg0).cast());
        if unsafe { eo.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        eo.arg0
    };
    unsafe { *cols_out = super::two_level_storage::sift_f2pg_two_eev_cols(res) };
    res
}

pub(crate) unsafe fn sift_f2pg_two_drop_slot_cx(
    slot: *mut c_void,
    cx: *mut c_void,
    pg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    if !pg.is_null() {
        unsafe { super::map_candidates::sift_pg_map_close_owned_pgexpr(pg) };
    }
    if !slot.is_null() {
        let _ = unsafe {
            leaf::custom_scan_pg::ExecDropSingleTupleTableSlot::new(slot.cast()).with_status(err)
        };
    }
    if !cx.is_null() {
        let _ = unsafe { leaf::custom_scan_pg::FreeExprContext::new(cx.cast()).with_status(err) };
    }
}

#[inline]
unsafe fn two_exec_ps(ispec: &CSiftAggSpec) -> *mut c_void {
    if ispec.exec.is_null() {
        ptr::null_mut()
    } else {
        unsafe { *ispec.exec.cast::<*mut c_void>() }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_jexpr_prep(
    ctx: *const CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: &mut bool,
    hei: &mut bool,
    nin: &mut c_int,
    ridxs: *mut c_int,
    vars_out: *mut *mut c_void,
    it_out: *mut CSiftAggPgItem,
    err: *mut SiftErrBuf,
) -> bool {
    let cr = unsafe { &*ctx };
    let ispec = unsafe { &*cr.inner_spec };
    let ps = unsafe { two_exec_ps(ispec) };
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr, idx) };
        let mut ex = leaf::custom_scan_pg::AggPgexprExec::new(expr.cast());
        if unsafe { ex.call(err) } != SiftStatus::Ok {
            return false;
        }
        *ne = ex.flag0;
        let two_ext = unsafe { &*cr.ext };
        if ex.flag0 && (ps.is_null() || two_ext.jexpr_cache.is_null()) {
            return false;
        }
        let mut pv = leaf::preaggregate_pg::AggPgexprVars::new(expr.cast());
        if unsafe { pv.call(err) } != SiftStatus::Ok || !pv.flag0 || pv.arg1.is_null() {
            return false;
        }
        let vars = pv.arg1;
        unsafe { *vars_out = vars };
        let n = unsafe { pg_list_len(vars) };
        *nin = n;
        for c in 0..n {
            let vu = unsafe { node_view(pg_list_nth(vars, c), false) };
            unsafe { *ridxs.add(c as usize) = vu.attno - 1 };
        }
        return true;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let mut pi = leaf::custom_scan_pg::AggPgexprItem::new(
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
    let mut ex = leaf::custom_scan_pg::AggPgexprExec::new((unsafe { (*it_out).expr }).cast());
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_jexpr_finish(
    ctx: *const CTwoPreaggCtx,
    is_jx: bool,
    idx: c_int,
    ne: bool,
    vars: *mut c_void,
    it: *const CSiftAggPgItem,
    nin: c_int,
    pin: *const CSiftAggPgIn,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let cr = unsafe { &*ctx };
    let ispec = unsafe { &*cr.inner_spec };
    let ps = unsafe { two_exec_ps(ispec) };
    if is_jx {
        let ext = unsafe { &*ispec.ext };
        let expr = unsafe { pg_list_nth(ext.jexpr, idx) };
        let two_ext = unsafe { &*cr.ext };
        let cached = if ne {
            unsafe { *two_ext.jexpr_cache.add(idx as usize) }
        } else {
            ptr::null_mut()
        };
        let p = if ne && !cached.is_null() {
            let mut rc = leaf::custom_scan_pg::AggPgexprResetCache::new(cached.cast());
            let _ = unsafe { rc.call(err) };
            cached
        } else {
            let cx = if ne {
                let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
                let mut ei = leaf::preaggregate_pg::EsQueryCxt::new(estate.cast());
                unsafe { ei.call(err) };
                ei.arg0.cast::<HostMemCtx>()
            } else {
                unsafe { pg_mcxt_current() }
            };
            let old = unsafe { pg_mcxt_switch(cx) };
            let mut op = leaf::custom_scan_pg::AggPgexprOpen::new(
                nin,
                cx.cast(),
                (if ne { ps } else { ptr::null_mut() }).cast(),
                expr.cast(),
                vars.cast(),
                pin.cast_mut().cast(),
            );
            let st = unsafe { op.call(err) };
            if st == SiftStatus::Ok && !op.arg0.is_null() {
                let mut et = leaf::primitives_pg::ExprType::new(3, expr.cast());
                unsafe { et.call(err) };
                let mut bt = leaf::primitives_pg::GetBaseType::new(et.oid0);
                unsafe { bt.call(err) };
                // `pg->restype`: set via `CSiftAggPgExpr` mirror
                let pg = op
                    .arg0
                    .cast::<sift_pg_agg_exec::shared::sys_crt_expr_eval::CSiftAggPgExpr>();
                unsafe { (*pg).restype = bt.oid0 };
            }
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                unsafe { pg_list_free(vars) };
                return ptr::null_mut();
            }
            if ne {
                unsafe { *two_ext.jexpr_cache.add(idx as usize) = op.arg0 };
            }
            op.arg0
        };
        unsafe { pg_list_free(vars) };
        return p;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let (st, of) = unsafe {
        leaf::preaggregate_pg::AggPgexprOf::new(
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
            let mut rc = leaf::custom_scan_pg::AggPgexprResetCache::new((of.arg0).cast());
            let _ = unsafe { rc.call(err) };
        }
    }
    of.arg0
}

pub(crate) unsafe fn sift_f2pg_two_bind_filter_clause(
    ctx: *mut CTwoPreaggCtx,
    j: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let cr = unsafe { &mut *ctx };
    let fc = unsafe { (*cr.ext).agg_fclause[j as usize] };
    let Some(pi) = (unsafe {
        sift_pg_f2_storage::storage::leaf_bridge::pg_bind_single_pred(
            cr.inner_spec.cast(),
            fc - 1,
            err,
        )
    }) else {
        return false;
    };
    let is_str = pi.w[1] == 2; // SPK_STR
    let ju = j as usize;
    cr.sp.filter_is_str[ju] = is_str;
    cr.sp.filter_str[ju] = if is_str { pi.p[1].cast() } else { ptr::null() };
    cr.sp.filter_len[ju] = if is_str { pi.w[3] } else { 0 };
    cr.sp.filter_int[ju] = if is_str { 0 } else { pi.i[0] };
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_eval_expr(
    ctx: *mut CTwoPreaggCtx,
    mode: c_int,
    i: c_int,
    arg: *mut c_void,
    pg: *mut c_void,
    in_p: *const *const CSiftVec,
    isnull_out: *mut bool,
    cx: *mut HostMemCtx,
    put_vec: *mut CSiftVec,
    put_n: u32,
    put_typid: u32,
    err: *mut SiftErrBuf,
) -> u64 {
    let old = if !cx.is_null() {
        unsafe { pg_mcxt_switch(cx) }
    } else {
        ptr::null_mut()
    };
    let mut d = 0u64;
    if mode == 0 {
        let cr = unsafe { &*ctx };
        let mut a = leaf::custom_scan_pg::AggVecPutDatum::new(
            put_n,
            put_typid as c_int,
            cr.sp.spine_cx.cast(),
            arg.cast(),
            (cr.sp.spine_expr[i as usize]).cast(),
            put_vec.cast(),
        );
        if unsafe { a.call(err) } == SiftStatus::Ok {
            d = a.value0;
            unsafe { *isnull_out = a.flag0 };
        }
        let _rs = unsafe { leaf::custom_scan_pg::ResetExprContext::new(cr.sp.spine_cx).query() };
    } else if mode == 1 {
        let nu = unsafe { node_view(arg, false) };
        unsafe { *isnull_out = nu.is_null };
        if !nu.is_null {
            unsafe {
                sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(
                    put_vec,
                    0,
                    put_typid,
                    nu.value as usize,
                );
            }
        }
    } else {
        let mut ev = leaf::custom_scan_pg::AggPgexprEvalOne::new(pg.cast(), in_p.cast_mut().cast());
        if unsafe { ev.call(err) } == SiftStatus::Ok {
            let pgr = unsafe {
                &*pg.cast::<sift_pg_agg_exec::shared::sys_crt_expr_eval::CSiftAggPgExpr>()
            };
            let nl = pgr.isnull[0];
            unsafe { *isnull_out = nl };
            if !nl {
                let mut dc = leaf::primitives_pg::DatumGetSize::new(
                    pgr.vals[0] as u64,
                    pgr.eval_byval,
                    i32::from(pgr.eval_typlen),
                );
                if unsafe { dc.call(err) } == SiftStatus::Ok {
                    d = dc.value0;
                }
            }
            if !pgr.result_cx.is_null() {
                unsafe { sift_host_pg_mcxt_reset(pgr.result_cx.cast(), err) };
            }
            if !put_vec.is_null() && !nl {
                unsafe {
                    sift_pg_agg_plan::plan::node::datum::sift_agg_vec_put_datum(
                        put_vec, put_n, put_typid, d as usize,
                    );
                }
            }
        }
    }
    if !cx.is_null() {
        unsafe { pg_mcxt_switch(old) };
    }
    d
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_slot_op(
    ctx: *mut CTwoPreaggCtx,
    op: c_int,
    att: c_int,
    val: u64,
    isnull: bool,
    ptr_in: *const c_void,
    len: u32,
    cx_io: *mut *mut HostMemCtx,
    err: *mut SiftErrBuf,
) {
    let cr = unsafe { &*ctx };
    let slot = cr.sp.probe_slot;
    match op {
        0 => {
            // `spine_cx->ecxt_per_tuple_memory` (offset 40 of ExprContext: tag:4,pad:4,scan:8,inner:8,outer:8,per_query:8,per_tuple:8 -> index 5!).
            let per_tup: *mut HostMemCtx =
                unsafe { *cr.sp.spine_cx.cast::<*mut HostMemCtx>().add(5) };
            unsafe { *cx_io = pg_mcxt_switch(per_tup) };
            let mut cl = leaf::custom_scan_pg::ExecClearTuple::new(slot.cast());
            unsafe { cl.call(err) };
            let mut sl = leaf::custom_scan_pg::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let n = sl.index0 as usize;
            unsafe {
                ptr::write_bytes(sl.arg1.cast::<bool>(), 1, n);
                ptr::write_bytes(sl.arg0.cast::<usize>(), 0, n);
            }
        }
        1 => {
            let nu = unsafe { node_view(ptr_in.cast_mut(), false) };
            let mut sl = leaf::custom_scan_pg::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.arg1.cast::<bool>().add(idx) = nu.is_null };
            let v = if nu.is_null {
                0
            } else {
                let mut dc =
                    leaf::primitives_pg::DatumGetSize::new(nu.value, nu.by_value, nu.const_len);
                unsafe { dc.call(err) };
                dc.value0 as usize
            };
            unsafe { *sl.arg0.cast::<usize>().add(idx) = v };
        }
        2 | 3 => {
            let mut sl = leaf::custom_scan_pg::TtsValues::new(21, slot.cast());
            unsafe { sl.call(err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.arg1.cast::<bool>().add(idx) = op == 2 && isnull };
            let v = if op == 2 {
                val as usize
            } else {
                let mut ct =
                    leaf::primitives_pg::CstringToText::new(len as c_int, ptr_in.cast_mut().cast());
                unsafe { ct.call(err) };
                ct.value0 as usize
            };
            unsafe { *sl.arg0.cast::<usize>().add(idx) = v };
        }
        4 => {
            let mut sv = leaf::custom_scan_pg::ExecStoreVirtualTuple::new(slot.cast());
            unsafe { sv.call(err) };
        }
        _ => {
            let mut rs = leaf::custom_scan_pg::ResetExprContext::new(cr.sp.spine_cx.cast());
            unsafe { rs.call(err) };
            unsafe { pg_mcxt_switch(*cx_io) };
        }
    }
}
