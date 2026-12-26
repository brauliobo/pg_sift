//! Rust migrated orchestration for `agg_two_core_ffi` (part B: cohort costing, quals, PlanState inspect, spine/jexpr/slot).
#![allow(unused_imports, dead_code)]

use core::ffi::{c_char, c_int, c_void};
use core::mem::zeroed;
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
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2e_f2agg_ffi::leaf_bridge::{
    A_DATUM_OP, A_EXPR_PRED, A_LIST_OP, A_MEM_TRACKER, A_NODE_UNPACK, A_REL_META, A_REL_OPEN_CLOSE,
    A_STR_NODE, A_SYSCACHE_OP, A_TYPE_OP, F2AggLeafArgs, call_a, call_b, call_c, pg_list_free,
    pg_list_len, pg_list_nth, pg_mcxt_current, pg_mcxt_switch, pg_pfree,
};
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::r3_aex_ffi::agg_abi::CSiftAggSpec;
use crate::r3_aex_ffi::group_abi::CSiftMemTracker;
use crate::r3_f2as_ffi::agg_cohort_kmap_ffi::sift_rs_two_whole_month_days;
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CSiftAggBound, CSiftAggPgIn, CSiftAggPgItem, CSiftDerivedListBindCtx, CTwoPreaggCtx, CTwoPsStep,
};
use crate::r3_f2as_ffi::sift_host_pg_mcxt_reset;

use crate::f2::agg::consts::INDEX_VAR;
use crate::f2::agg::consts::INNER_VAR;
use crate::f2::agg::consts::OUTER_VAR;
use crate::f2::agg::consts::SIFT_AGG_MAX_BOUNDS;
use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
use crate::f2::agg::consts::SIFT_MEM_MAX_BLOCK;
use crate::f2::storage::abi::consts::BTEQUAL_STRATEGY;

// PG NodeTag constants (verified in PG 17/18/19 `nodes/nodetags.h`? NEVER guess NodeTag values!
// Instead use a tiny tag helper OR match via `leaf_c`!).
// Wait: let's check `two_ps_inspect` — PG NodeTag numbers change across PG 17/18/19!
// So let's return small stable kind ints in `leaf_c` op 202 w=1 (`s[2]`: 1=Append/MergeAppend, 2=NestLoop, 3=Hash/MergeJoin, 4=Subquery/CteScan, 5=CustomScan, 6=IndexOnlyScan, 7=IndexScan, 8=BitmapHeapScan)!
// That is 100% PG-version-independent!

unsafe fn hist_span_days(heap_oid: u32, attno: i16, err: *mut SiftErrBuf) -> f64 {
    let mut a = F2AggLeafArgs::default()
        .ws_arr([0, heap_oid])
        .ss_arr([i32::from(attno)]);
    if unsafe { call_a(A_SYSCACHE_OP, &mut a, err) } != SiftStatus::Ok {
        return 0.0;
    }
    a.f[0]
}

#[repr(C)]
struct CSiftAggInputCol {
    attno: i16,
    _pad: u16,
    typid: u32,
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_qual_range_days(
    root: *mut c_void,
    rel: *mut c_void,
    heap: *mut c_void,
    index: *mut c_void,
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
    let mut hrm = F2AggLeafArgs::default().ps([heap]);
    unsafe { call_a(A_REL_META, &mut hrm, err) };
    let heap_oid = hrm.w[0];
    if !spec.is_null() {
        if root.is_null() || rel.is_null() {
            return false;
        }
        let mut att = 0i16;
        let mut a =
            F2AggLeafArgs::default().ps([root, rel, spec.cast_mut().cast(), (&raw mut att).cast()]);
        if unsafe { call_c(202, &mut a, err) } != SiftStatus::Ok || !a.b[0] {
            return false;
        }
        unsafe {
            *wd = a.f[0];
            *fd = a.f[1];
            *sd = hist_span_days(heap_oid, att, err);
        }
        return true;
    }
    if quals.is_null() {
        return false;
    }
    let mut typids = [0u32; SIFT_AGG_MAX_COLS];
    let mut attnos = [0i16; SIFT_AGG_MAX_COLS];
    let mut inp = [0u64; 1400];
    let mut ii = F2AggLeafArgs::ws(0, 1).bs_arr([!index.is_null()]).ps([
        inp.as_mut_ptr().cast(),
        if !index.is_null() { index } else { heap },
        typids.as_mut_ptr().cast(),
        attnos.as_mut_ptr().cast(),
    ]);
    if unsafe { call_c(202, &mut ii, err) } != SiftStatus::Ok {
        return false;
    }
    let ncols = ii.s[1];
    let mut bounds = [CSiftAggBound::default(); SIFT_AGG_MAX_BOUNDS];
    let mut nb = 0i32;
    let mut lo = 0.0f64;
    let mut hi = 0.0f64;
    let mut att = 0i16;
    let nq = unsafe { pg_list_len(quals) };
    #[repr(C)]
    struct CSiftAggRangeSet {
        nranges: c_int,
        range: *mut crate::r3_agv_ffi::periodic::CSiftAggRange,
        periodic: bool,
    }
    for qi in 0..nq {
        let clause = unsafe { pg_list_nth(quals, qi) };
        let mut bo = F2AggLeafArgs::default()
            .ss_arr([2, nb])
            .ws_arr([0, relid])
            .ps([clause, inp.as_mut_ptr().cast(), bounds.as_mut_ptr().cast()]);
        if unsafe { call_c(202, &mut bo, err) } != SiftStatus::Ok {
            return false;
        }
        nb = bo.s[1];
        let mut rset = CSiftAggRangeSet {
            nranges: 0,
            range: ptr::null_mut(),
            periodic: false,
        };
        let mut or_a = F2AggLeafArgs::ws(0, 3).ws_arr([0, relid]).ps([
            clause,
            inp.as_mut_ptr().cast(),
            (&raw mut rset).cast(),
        ]);
        if unsafe { call_c(202, &mut or_a, err) } == SiftStatus::Ok && or_a.b[0] {
            for r in 0..rset.nranges.max(0) as usize {
                let rng = unsafe { &*rset.range.add(r) };
                if unsafe {
                    crate::r3_f2as_ffi::agg_cohort_kmap_ffi::sift_rs_two_bounds_date_range(
                        typids.as_ptr(),
                        attnos.as_ptr(),
                        ncols,
                        rng.bound.as_ptr().cast(),
                        rng.nbounds,
                        &mut lo,
                        &mut hi,
                        &mut att,
                    )
                } {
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
    if unsafe {
        crate::r3_f2as_ffi::agg_cohort_kmap_ffi::sift_rs_two_bounds_date_range(
            typids.as_ptr(),
            attnos.as_ptr(),
            ncols,
            bounds.as_ptr(),
            nb,
            &mut lo,
            &mut hi,
            &mut att,
        )
    } {
        unsafe {
            *wd = hi - lo + 1.0;
            *fd = sift_rs_two_whole_month_days(lo, hi);
        }
    }
    if unsafe { *wd } <= 0.0 || att <= 0 {
        return false;
    }
    let mut ia = F2AggLeafArgs::default()
        .ss_arr([4, i32::from(att)])
        .ps([inp.as_mut_ptr().cast()]);
    unsafe { call_c(202, &mut ia, err) };
    unsafe { *sd = hist_span_days(heap_oid, ia.s[1] as i16, err) };
    true
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2pg_two_derived_meta(
    drel: *mut c_void,
    meta_out: *mut c_void,
    syn_out: *mut c_void,
    has_syn_out: *mut bool,
    guarded_out: *mut bool,
    total_blocks_out: *mut f64,
    meta_slab_end_out: *mut f64,
    compat_flags_out: *mut u64,
    err: *mut SiftErrBuf,
) {
    if !syn_out.is_null() {
        let mut hg = F2AggLeafArgs::ws(2, 6).ps([drel]);
        if unsafe { call_b(103, &mut hg, err) } != SiftStatus::Ok {
            return;
        }
        unsafe { *guarded_out = hg.b[0] };
    }
    let mut mr = F2AggLeafArgs::ws(0, 5).ps([drel, meta_out, syn_out]);
    if unsafe { call_c(202, &mut mr, err) } != SiftStatus::Ok {
        return;
    }
    if !syn_out.is_null() && !has_syn_out.is_null() {
        unsafe { *has_syn_out = mr.b[0] };
    }
    let mut rm = F2AggLeafArgs::default().ps([drel]).bs_arr([true]);
    if unsafe { call_a(A_REL_META, &mut rm, err) } != SiftStatus::Ok {
        return;
    }
    let meta = unsafe {
        &*meta_out.cast::<crate::f2c_preagg_derived_ffi::preagg_api::abi::CColMetaPageData>()
    };
    // `meta_slab_end` (`u32`) sits immediately after `high_water` (offset 76 + 4 = 80).
    let meta_slab_end = unsafe { ptr::read_unaligned(meta_out.cast::<u8>().add(80).cast::<u32>()) };
    unsafe {
        *total_blocks_out = rm.u[0] as f64;
        *meta_slab_end_out = f64::from(meta_slab_end);
        if !compat_flags_out.is_null() {
            *compat_flags_out = meta.compat_flags;
        }
    }
}

pub(crate) unsafe fn sift_f2pg_two_quals_eval_pg(
    lctx: *mut CSiftDerivedListBindCtx,
    index: *mut c_void,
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
    let mut lp = F2AggLeafArgs::ws(0, 6).ps([index, lookup, where_str.cast_mut().cast()]);
    let mut matched = unsafe { call_c(202, &mut lp, err) == SiftStatus::Ok && lp.b[0] };
    let expected = lp.p[3];
    if matched {
        let mut fx = F2AggLeafArgs::ws(2, 0).ps([expected]);
        let _ = unsafe { call_a(A_EXPR_PRED, &mut fx, err) };
        let lr = unsafe { &mut *lctx };
        if !lr.static_quals_ready {
            let old = unsafe { pg_mcxt_switch(lr.cache_cx) };
            let mut ev = F2AggLeafArgs::ws(1, 0).bs_arr([true]).ps([actual]);
            let _ = unsafe { call_a(A_EXPR_PRED, &mut ev, err) };
            let mut sn = F2AggLeafArgs::ws(0, 7).ps([lookup, ev.p[0]]);
            let _ = unsafe { call_c(202, &mut sn, err) };
            let mut cn = F2AggLeafArgs::ws(6, 0).ps([sn.p[0]]);
            let _ = unsafe { call_a(A_EXPR_PRED, &mut cn, err) };
            lr.static_quals_canon = cn.p[0];
            lr.static_quals_ready = true;
            unsafe { pg_mcxt_switch(old) };
        }
        let ne = unsafe { pg_list_len(expected) };
        for i in 0..ne {
            let c = unsafe { pg_list_nth(expected, i) };
            let mut nt = F2AggLeafArgs::ws(0, 8).ps([lookup, c]);
            unsafe { call_c(202, &mut nt, err) };
            if !nt.b[0] {
                let mut lm = F2AggLeafArgs::ws(11, 0).ps([lr.static_quals_canon, c]);
                unsafe { call_a(A_LIST_OP, &mut lm, err) };
                if !lm.b[0] {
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
            let mut nt = F2AggLeafArgs::ws(0, 8).ps([lookup, c]);
            unsafe { call_c(202, &mut nt, err) };
            if !nt.b[0] {
                let mut lm = F2AggLeafArgs::ws(11, 0).ps([expected, c]);
                unsafe { call_a(A_LIST_OP, &mut lm, err) };
                if !lm.b[0] {
                    matched = false;
                }
            }
        }
    }
    let _cl = unsafe { F2AggLeafArgs::ws(6, 0).ps([lookup]).qa(A_REL_OPEN_CLOSE) };
    matched
}

pub(crate) unsafe fn sift_f2pg_two_validation_open(
    index: *mut c_void,
    o: *const CSiftF2GranOffer,
    cx: *mut HostMemCtx,
    mem: *mut CSiftMemTracker,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut lo = F2AggLeafArgs::ws(0, 9).ps([index]);
    if unsafe { call_c(202, &mut lo, err) } != SiftStatus::Ok || lo.p[0].is_null() {
        return ptr::null_mut();
    }
    let list_opt = lo.p[0];
    let mut we = F2AggLeafArgs::ws(2, 0)
        .ps([mem.cast()])
        .us_arr([SIFT_MEM_MAX_BLOCK]);
    unsafe { call_a(A_MEM_TRACKER, &mut we, err) };
    if we.b[0] {
        return ptr::null_mut();
    }
    let or = unsafe { &*o };
    let old = unsafe { pg_mcxt_switch(cx) };
    let mut dc = F2AggLeafArgs::ws(0, 10).ps([
        index,
        or.rel,
        or.schema.cast_mut().cast(),
        list_opt,
        or.snap,
        cx.cast(),
        mem.cast(),
    ]);
    let st = unsafe { call_c(202, &mut dc, err) };
    unsafe { pg_mcxt_switch(old) };
    if st != SiftStatus::Ok {
        ptr::null_mut()
    } else {
        dc.p[0]
    }
}

pub(crate) unsafe fn sift_f2pg_two_rdep_check(
    lookup: *mut SiftDerivedListPart,
    slot: u32,
    cache: *mut c_void,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(0, 12)
        .ws_arr([0, slot])
        .ps([lookup.cast(), cache]);
    let ok = unsafe { call_c(202, &mut a, err) == SiftStatus::Ok && a.b[0] };
    // Reset `cache->scratch_cx` — done cleanly in C or via `cache`!
    ok
}

pub(crate) unsafe fn sift_f2pg_two_open_eev(
    kept: *mut c_void,
    mapped: *mut c_void,
    cols_out: *mut u64,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut cc = F2AggLeafArgs::ws(10, 0).ps([kept, mapped]);
    if unsafe { call_a(A_LIST_OP, &mut cc, err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let res = if cc.p[0].is_null() {
        ptr::null_mut()
    } else {
        let mut eo = F2AggLeafArgs::ws(1, 2).ps([cc.p[0]]);
        if unsafe { call_b(104, &mut eo, err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        eo.p[0]
    };
    unsafe { *cols_out = super::g3_two_a::sift_f2pg_two_eev_cols(res) };
    res
}

pub(crate) unsafe fn sift_f2pg_two_drop_slot_cx(
    slot: *mut c_void,
    cx: *mut c_void,
    pg: *mut c_void,
    err: *mut SiftErrBuf,
) {
    if !pg.is_null() {
        unsafe { super::map_c::sift_pg_map_close_owned_pgexpr(pg) };
    }
    if !slot.is_null() {
        let _ = unsafe { F2AggLeafArgs::ws(9, 16).ps([slot]).run_c(200, err) };
    }
    if !cx.is_null() {
        let _ = unsafe { F2AggLeafArgs::ws(2, 15).ps([cx]).run_c(201, err) };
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
    ne: *mut bool,
    hei: *mut bool,
    nin: *mut c_int,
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
        let mut ex = F2AggLeafArgs::ws(2, 0).ps([expr]);
        if unsafe { call_c(202, &mut ex, err) } != SiftStatus::Ok {
            return false;
        }
        unsafe { *ne = ex.b[0] };
        let two_ext = unsafe { &*cr.ext };
        if ex.b[0] && (ps.is_null() || two_ext.jexpr_cache.is_null()) {
            return false;
        }
        let mut pv = F2AggLeafArgs::ws(2, 4).ps([expr]);
        if unsafe { call_b(104, &mut pv, err) } != SiftStatus::Ok || !pv.b[0] || pv.p[1].is_null() {
            return false;
        }
        let vars = pv.p[1];
        unsafe { *vars_out = vars };
        let n = unsafe { pg_list_len(vars) };
        unsafe { *nin = n };
        for c in 0..n {
            let mut vu = F2AggLeafArgs::default().ps([unsafe { pg_list_nth(vars, c) }]);
            unsafe { call_a(A_NODE_UNPACK, &mut vu, err) };
            unsafe { *ridxs.add(c as usize) = vu.s[2] - 1 };
        }
        return true;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let mut pi = F2AggLeafArgs::ws(2, 1).ps([
        cr.inner_spec.cast_mut().cast(),
        drv.cast_mut().cast(),
        it_out.cast(),
    ]);
    if unsafe { call_c(202, &mut pi, err) } != SiftStatus::Ok {
        return false;
    }
    let aux = unsafe { (*drv).aux } as usize;
    let has_item = if !ispec.exec.is_null() {
        let items = unsafe { *ispec.exec.cast::<*mut *mut c_void>().add(3) };
        !items.is_null() && unsafe { !(*items.add(aux)).is_null() }
    } else {
        false
    };
    let mut ex = F2AggLeafArgs::ws(2, 0).ps([unsafe { (*it_out).expr }.cast_mut()]);
    if unsafe { call_c(202, &mut ex, err) } != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *hei = has_item;
        *ne = ex.b[0];
        *nin = (*it_out).nin;
    }
    !(ex.b[0] && (ps.is_null() || !has_item))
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
            let mut rc = F2AggLeafArgs::ws(2, 2).ps([cached]);
            let _ = unsafe { call_c(202, &mut rc, err) };
            cached
        } else {
            let cx = if ne {
                let estate = unsafe { *ps.cast::<*mut c_void>().add(2) };
                let mut ei = F2AggLeafArgs::ws(2, 22).ps([estate]);
                unsafe { call_b(108, &mut ei, err) };
                ei.p[0].cast::<HostMemCtx>()
            } else {
                unsafe { pg_mcxt_current() }
            };
            let old = unsafe { pg_mcxt_switch(cx) };
            let mut op = F2AggLeafArgs::default().ws_arr([2]).ss_arr([3, nin]).ps([
                cx.cast(),
                if ne { ps } else { ptr::null_mut() },
                expr,
                vars,
                pin.cast_mut().cast(),
            ]);
            let st = unsafe { call_c(202, &mut op, err) };
            if st == SiftStatus::Ok && !op.p[0].is_null() {
                let mut et = F2AggLeafArgs::ws(3, 0).ps([expr]);
                unsafe { call_a(A_NODE_UNPACK, &mut et, err) };
                let mut bt = F2AggLeafArgs::default().ws_arr([0, et.w[0]]);
                unsafe { call_a(A_TYPE_OP, &mut bt, err) };
                // `pg->restype`: set via `CSiftAggPgExpr` mirror
                let pg = op.p[0].cast::<crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr>();
                unsafe { (*pg).restype = bt.w[0] };
            }
            unsafe { pg_mcxt_switch(old) };
            if st != SiftStatus::Ok {
                unsafe { pg_list_free(vars) };
                return ptr::null_mut();
            }
            if ne {
                unsafe { *two_ext.jexpr_cache.add(idx as usize) = op.p[0] };
            }
            op.p[0]
        };
        unsafe { pg_list_free(vars) };
        return p;
    }
    let drv = &raw const ispec.derive[idx as usize];
    let (st, of) = unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::lb(
            104,
            2,
            5,
            &[
                cr.inner_spec.cast_mut().cast(),
                drv.cast_mut().cast(),
                it.cast_mut().cast(),
                pin.cast_mut().cast(),
            ],
            err,
        )
    };
    if st != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let aux = unsafe { (*drv).aux } as usize;
    if !ispec.exec.is_null() {
        let items = unsafe { *ispec.exec.cast::<*mut *mut c_void>().add(3) };
        if !items.is_null() && unsafe { !(*items.add(aux)).is_null() } {
            let mut rc = F2AggLeafArgs::ws(2, 2).ps([of.p[0]]);
            let _ = unsafe { call_c(202, &mut rc, err) };
        }
    }
    of.p[0]
}

pub(crate) unsafe fn sift_f2pg_two_bind_filter_clause(
    ctx: *mut CTwoPreaggCtx,
    j: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let cr = unsafe { &mut *ctx };
    let fc = unsafe { (*cr.ext).agg_fclause[j as usize] };
    let Some(pi) = (unsafe {
        crate::f2e_f2agg_ffi::leaf_bridge::pg_bind_single_pred(cr.inner_spec.cast(), fc - 1, err)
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
        let mut a = F2AggLeafArgs::default()
            .ws_arr([5, put_n])
            .ss_arr([10, put_typid as c_int])
            .ps([
                cr.sp.spine_cx,
                arg,
                cr.sp.spine_expr[i as usize],
                put_vec.cast(),
            ]);
        if unsafe { call_c(201, &mut a, err) } == SiftStatus::Ok {
            d = a.u[0];
            unsafe { *isnull_out = a.b[0] };
        }
        let _rs = unsafe { crate::f2e_f2agg_ffi::leaf_bridge::qc(200, 9, 20, &[cr.sp.spine_cx]) };
    } else if mode == 1 {
        let mut nu = F2AggLeafArgs::default().ps([arg]);
        unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
        unsafe { *isnull_out = nu.b[0] };
        if !nu.b[0] {
            unsafe {
                crate::r3_apv_ffi::core_a::datum::sift_agg_vec_put_datum(
                    put_vec.cast(),
                    0,
                    put_typid,
                    nu.u[0] as usize,
                );
            }
        }
    } else {
        let mut ev = F2AggLeafArgs::ws(2, 4).ps([pg, in_p.cast_mut().cast()]);
        if unsafe { call_c(202, &mut ev, err) } == SiftStatus::Ok {
            let pgr = unsafe { &*pg.cast::<crate::r3_core_ffi::expr_eval_ffi::CSiftAggPgExpr>() };
            let nl = pgr.isnull[0];
            unsafe { *isnull_out = nl };
            if !nl {
                let mut dc = F2AggLeafArgs::default()
                    .us_arr([pgr.vals[0] as u64])
                    .bs_arr([pgr.eval_byval])
                    .ss_arr([i32::from(pgr.eval_typlen)]);
                if unsafe { call_a(A_DATUM_OP, &mut dc, err) } == SiftStatus::Ok {
                    d = dc.u[0];
                }
            }
            if !pgr.result_cx.is_null() {
                unsafe { sift_host_pg_mcxt_reset(pgr.result_cx.cast(), err) };
            }
            if !put_vec.is_null() && !nl {
                unsafe {
                    crate::r3_apv_ffi::core_a::datum::sift_agg_vec_put_datum(
                        put_vec.cast(),
                        put_n,
                        put_typid,
                        d as usize,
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
            let mut cl = F2AggLeafArgs::ws(9, 22).ps([slot]);
            unsafe { call_c(200, &mut cl, err) };
            let mut sl = F2AggLeafArgs::ws(2, 21).ps([slot]);
            unsafe { call_c(201, &mut sl, err) };
            let n = sl.s[0] as usize;
            unsafe {
                ptr::write_bytes(sl.p[1].cast::<bool>(), 1, n);
                ptr::write_bytes(sl.p[0].cast::<usize>(), 0, n);
            }
        }
        1 => {
            let mut nu = F2AggLeafArgs::default().ps([ptr_in.cast_mut()]);
            unsafe { call_a(A_NODE_UNPACK, &mut nu, err) };
            let mut sl = F2AggLeafArgs::ws(2, 21).ps([slot]);
            unsafe { call_c(201, &mut sl, err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.p[1].cast::<bool>().add(idx) = nu.b[0] };
            let v = if nu.b[0] {
                0
            } else {
                let mut dc = F2AggLeafArgs::default()
                    .us_arr([nu.u[0]])
                    .bs_arr([nu.b[1]])
                    .ss_arr([nu.s[1]]);
                unsafe { call_a(A_DATUM_OP, &mut dc, err) };
                dc.u[0] as usize
            };
            unsafe { *sl.p[0].cast::<usize>().add(idx) = v };
        }
        2 | 3 => {
            let mut sl = F2AggLeafArgs::ws(2, 21).ps([slot]);
            unsafe { call_c(201, &mut sl, err) };
            let idx = (att - 1) as usize;
            unsafe { *sl.p[1].cast::<bool>().add(idx) = op == 2 && isnull };
            let v = if op == 2 {
                val as usize
            } else {
                let mut ct = F2AggLeafArgs::ws(2, len as c_int).ps([ptr_in.cast_mut()]);
                unsafe { call_a(A_DATUM_OP, &mut ct, err) };
                ct.u[0] as usize
            };
            unsafe { *sl.p[0].cast::<usize>().add(idx) = v };
        }
        4 => {
            let mut sv = F2AggLeafArgs::ws(9, 23).ps([slot]);
            unsafe { call_c(200, &mut sv, err) };
        }
        _ => {
            let mut rs = F2AggLeafArgs::ws(9, 20).ps([cr.sp.spine_cx]);
            unsafe { call_c(200, &mut rs, err) };
            unsafe { pg_mcxt_switch(*cx_io) };
        }
    }
}
