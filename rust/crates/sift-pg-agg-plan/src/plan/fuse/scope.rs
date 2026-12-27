//! Rust replacement for `plan_fuse_scope.c`:
//! Cohort fusion registry/dependencies/lead/keep/explain/dispatch, scope dim-set &
//! EXPLAIN show shims, and JSONB array-length quals.

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
pub use sift_pg_agg_abi::plan_fuse_scope::SIFT_SCAN_TIME_COLS;
pub use sift_pg_agg_abi::plan_fuse_scope::{
    CSiftAggFuseArm, CSiftAggFuseCohort, CSiftF2TimeWin, CSiftScanSpan, CSiftScanSpans,
};
use std::collections::HashMap;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_host::SiftError;

use crate::c_host::{sift_host_free, sift_host_realloc};
use crate::hooks::pg_alloc_in;
use crate::plan::fuse::planner::{
    SiftRsFuseArmDesc, sift_rs_fuse_arm_excluded, sift_rs_fuse_arms_may_fuse,
    sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};

use crate::plan::bridge::pg_common::planner_pg::Request;
use crate::plan::bridge::pg_common::{
    bms_member, leaf_q, list_len, list_nth, planner_pg, sift_agg_scope_route_same,
    sift_agg_spec_part_info,
};
use crate::plan::fuse::api::sift_agg_fuse_cursor_exec;

pub use crate::plan::consts::{F_JSONB_ARRAY_LENGTH, INTEGER_BTREE_FAM_OID};
pub use sift_pg_agg_abi::plan_consts::SIFT_FUSE_MAX_SPANS;

#[allow(unused_imports)]
pub use crate::abi::consts::COL_STRAT_NE;
pub use crate::plan::consts::AGG_OP_NE_LONG as AGG_OP_NE;
pub use crate::plan::consts::SIFT_SLDIM_DICT;
pub use crate::plan::consts::SIFT_SLDIM_INT;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseReg {
    pub arms: *mut sift_abi::PgList,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseRunScope {
    pub prev: *mut CSiftAggFuseRunScope,
    pub estate: *const sift_abi::PgExecutorState,
    pub bounded: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSpecsHead {
    pub n: c_int,
    pub _pad: c_int,
    pub s: [*const CScopeSpecHead; 64],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeSpecHead {
    pub key_name: *const c_char,
}

thread_local! {
    static FUSE_ACTIVE_RUNS: Cell<*mut CSiftAggFuseRunScope> = const { Cell::new(ptr::null_mut()) };
    static FUSE_REGS: RefCell<Vec<(*mut c_void, *mut CSiftAggFuseReg)>> = const { RefCell::new(Vec::new()) };
}

/* ---- 1. Cohort Fusion Registry & Eligibility ---- */

pub fn fuse_union_keys_rs(a: &CSiftScanSpans, b: &CSiftScanSpans) -> Option<CSiftScanSpans> {
    let (mut alo, mut ahi) = ([0i64; SIFT_FUSE_MAX_SPANS], [0i64; SIFT_FUSE_MAX_SPANS]);
    let (mut blo, mut bhi) = ([0i64; SIFT_FUSE_MAX_SPANS], [0i64; SIFT_FUSE_MAX_SPANS]);
    let (mut olo, mut ohi) = ([0i64; SIFT_FUSE_MAX_SPANS], [0i64; SIFT_FUSE_MAX_SPANS]);
    let an = (a.n as usize).min(SIFT_FUSE_MAX_SPANS);
    let bn = (b.n as usize).min(SIFT_FUSE_MAX_SPANS);
    for i in 0..an {
        alo[i] = a.span[i].lo;
        ahi[i] = a.span[i].hi;
    }
    for i in 0..bn {
        blo[i] = b.span[i].lo;
        bhi[i] = b.span[i].hi;
    }
    let mut on = 0u32;
    // SAFETY: all arrays are properly sized.
    if !unsafe {
        sift_rs_fuse_union_keys(
            alo.as_ptr(),
            ahi.as_ptr(),
            an as u32,
            blo.as_ptr(),
            bhi.as_ptr(),
            bn as u32,
            SIFT_FUSE_MAX_SPANS as u32,
            olo.as_mut_ptr(),
            ohi.as_mut_ptr(),
            &mut on,
        )
    } {
        return None;
    }
    let mut out = CSiftScanSpans {
        n: on as c_int,
        _pad: 0,
        span: [sift_pg_agg_abi::plan_fuse_scope::CSiftScanSpan::default(); SIFT_FUSE_MAX_SPANS],
    };
    for i in 0..(on as usize) {
        out.span[i] = CSiftScanSpan {
            lo: olo[i],
            hi: ohi[i],
        };
    }
    Some(out)
}

pub fn fuse_union_time_rs(a: &CSiftF2TimeWin, b: &CSiftF2TimeWin) -> Option<CSiftF2TimeWin> {
    let mut out = sift_pg_agg_abi::plan_fuse_scope::CSiftF2TimeWin::default();
    // SAFETY: arrays have `SIFT_SCAN_TIME_COLS` elements.
    if unsafe {
        sift_rs_fuse_union_time(
            a.use_col.as_ptr(),
            a.lo.as_ptr(),
            a.hi.as_ptr(),
            b.use_col.as_ptr(),
            b.lo.as_ptr(),
            b.hi.as_ptr(),
            SIFT_SCAN_TIME_COLS as u32,
            out.use_col.as_mut_ptr(),
            out.lo.as_mut_ptr(),
            out.hi.as_mut_ptr(),
        )
    } {
        Some(out)
    } else {
        None
    }
}

pub unsafe fn sift_agg_fuse_parts_sig(spec: *const c_void, nsources: c_int) -> u64 {
    let mut sig = 0u64;
    crate::plan::bridge::pg_common::pg_call(|| {
        for k in 0..nsources {
            let (oid, is_tbl) = sift_agg_spec_part_info(spec, k);
            let mut part = [u64::from(oid), u64::from(is_tbl), 0];
            planner_pg::hash_part(&mut part, k as u64 + 1)?;
            sig ^= part[2];
        }
        Ok(())
    });
    sig
}

pub unsafe fn sift_agg_fuse_same_parts(
    a: *const c_void,
    na: c_int,
    b: *const c_void,
    nb: c_int,
) -> bool {
    if na != nb {
        return false;
    }
    for k in 0..na {
        if sift_agg_spec_part_info(a, k) != sift_agg_spec_part_info(b, k) {
            return false;
        }
    }
    true
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_agg_fuse_run_active() -> bool {
    !FUSE_ACTIVE_RUNS.with(Cell::get).is_null()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_run_enter(
    scope: *mut CSiftAggFuseRunScope,
    estate: *const sift_abi::PgExecutorState,
    bounded: bool,
) {
    // SAFETY: `scope` is stack-owned by caller until `sift_agg_fuse_run_leave`.
    unsafe {
        (*scope).prev = FUSE_ACTIVE_RUNS.with(Cell::get);
        (*scope).estate = estate;
        (*scope).bounded = bounded;
    }
    FUSE_ACTIVE_RUNS.with(|c| c.set(scope));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_run_leave(scope: *const CSiftAggFuseRunScope) {
    // SAFETY: `scope` is valid.
    let prev = unsafe { (*scope).prev };
    FUSE_ACTIVE_RUNS.with(|c| c.set(prev));
}

pub unsafe fn sift_agg_fuse_run_bounded(estate: *const sift_abi::PgExecutorState) -> bool {
    let mut s = FUSE_ACTIVE_RUNS.with(Cell::get);
    while !s.is_null() {
        // SAFETY: active run scopes form a valid linked list.
        let r = unsafe { &*s };
        if r.estate == estate {
            return r.bounded;
        }
        s = r.prev;
    }
    false
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_fuse_reg_gone(estate: *mut sift_abi::PgExecutorState) {
    FUSE_REGS.with(|r| r.borrow_mut().retain(|(e, _)| *e != estate.cast()));
}

pub fn fuse_find_reg(estate: *mut sift_abi::PgExecutorState) -> Option<*mut CSiftAggFuseReg> {
    FUSE_REGS.with(|r| {
        r.borrow()
            .iter()
            .find(|(e, _)| *e == estate.cast())
            .map(|(_, reg)| *reg)
    })
}

pub fn fuse_reg_get_or_create(
    estate: *mut sift_abi::PgExecutorState,
) -> Result<*mut CSiftAggFuseReg, SiftError> {
    if let Some(reg) = fuse_find_reg(estate) {
        return Ok(reg);
    }
    let mut a = planner_pg::MemoryContextAllocZero::default();

    a.arg0 = estate.cast();
    a.execute()?;
    let reg = a.arg1.cast::<CSiftAggFuseReg>();
    FUSE_REGS.with(|r| r.borrow_mut().push((estate.cast(), reg)));
    Ok(reg)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_reg(
    estate: *mut sift_abi::PgExecutorState,
) -> *mut CSiftAggFuseReg {
    let mut out = ptr::null_mut();
    crate::plan::bridge::pg_common::pg_call(|| {
        out = fuse_reg_get_or_create(estate)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_arm_add(
    estate: *mut sift_abi::PgExecutorState,
    arm: *mut CSiftAggFuseArm,
) {
    crate::plan::bridge::pg_common::pg_call(|| {
        let r = fuse_reg_get_or_create(estate)?;
        let mut a = planner_pg::MemoryContextSwitchTo241::default();

        a.arg0 = estate.cast();
        a.arg1 = r.cast();
        a.arg2 = arm.cast();
        a.execute()?;
        // SAFETY: `arm` is valid.
        unsafe {
            (*arm).started = false;
            (*arm).detached = false;
            (*arm).cohort = ptr::null_mut();
        }
        Ok(())
    });
}

#[derive(Debug)]
pub struct FuseDepsCtx {
    pub visited: HashMap<usize, (usize, bool)>,
    pub scope: usize,
    pub nested: bool,
}

unsafe extern "C" {
    fn sift_pg_plan_query_state(
        qd: *const c_void,
        plan: *mut *mut c_void,
    ) -> *mut sift_abi::PgExecutorState;
}

pub unsafe fn fuse_dependencies(qd: *mut c_void) {
    let mut plan = ptr::null_mut();
    let estate = unsafe { sift_pg_plan_query_state(qd, &raw mut plan) };
    let Some(reg) = fuse_find_reg(estate) else {
        return;
    };
    // SAFETY: the registry and its arms live in this executor's query context.
    unsafe {
        let arms = (*reg).arms;
        let count = list_len(arms.cast());
        if count < 2 {
            return;
        }
        let mut walk = FuseDepsCtx {
            visited: HashMap::new(),
            scope: 0,
            nested: false,
        };
        sift_rs_plan_fuse_visit_deps_node(plan, ptr::from_mut(&mut walk).cast());
        for i in 0..count {
            let arm = list_nth(arms.cast(), i).cast::<CSiftAggFuseArm>();
            (*arm).dependency = walk
                .visited
                .get(&((*arm).owner as usize))
                .is_some_and(|&(_, dep)| dep);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_fuse_visit_deps_node(
    ps: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    let mut ret = false;
    crate::plan::bridge::pg_common::pg_call(|| {
        // SAFETY: `ctx` points to `FuseDepsCtx`.
        unsafe {
            let walk = ctx.cast::<FuseDepsCtx>();
            let key = ps as usize;
            let (saved_scope, saved_nested) = ((*walk).scope, (*walk).nested);
            let mut child_nested = saved_nested;
            if let Some(&(v_scope, v_dep)) = (*walk).visited.get(&key) {
                if v_dep || (!saved_nested && v_scope == saved_scope) {
                    return Ok(());
                }
                child_nested = true;
            }
            (*walk).visited.insert(key, (saved_scope, child_nested));
            let mut psi = [0u64; 4];
            let _ = leaf_q(6, ps, psi.as_mut_ptr().cast(), 3);
            if psi[0] != 0 {
                let inputs = psi[1] as usize as *const sift_abi::PgList;
                let n = list_len(inputs.cast());
                for i in 0..n {
                    (*walk).scope = key;
                    (*walk).nested = child_nested;
                    // SAFETY: recursive visit.
                    let _ = sift_rs_plan_fuse_visit_deps_node(list_nth(inputs.cast(), i), ctx);
                }
            }
            if psi[2] != 0 {
                child_nested = true;
            }
            let cte_ps = psi[3] as usize as *mut c_void;
            if !cte_ps.is_null() {
                (*walk).scope = saved_scope;
                (*walk).nested = child_nested || saved_scope != 0;
                // SAFETY: recursive visit.
                let _ = sift_rs_plan_fuse_visit_deps_node(cte_ps, ctx);
            }
            (*walk).scope = saved_scope;
            (*walk).nested = child_nested;
            let mut a = planner_pg::CheckStackDepth::default();
            a.arg0 = ps;
            a.arg1 = ctx;
            let r = a.execute();
            (*walk).scope = saved_scope;
            (*walk).nested = saved_nested;
            r?;
            ret = a.value0 != 0;
        }
        Ok(())
    });
    ret
}

pub fn fuse_arm_to_rs(a: &CSiftAggFuseArm, id: u32) -> SiftRsFuseArmDesc {
    SiftRsFuseArmDesc {
        arm_id: id,
        index_oid: a.indexoid,
        is_table: a.is_table,
        parallel: a.parallel,
        ordered: a.ordered,
        unnest: a.unnest,
        param_exec: a.param_exec,
        cube_served: a.cube_served,
        dependency: a.dependency,
        session_dep: false,
        nparts: a.nparts as u32,
        parts_sig: a.parts_sig,
        snap_id: a.snap as usize as u64,
        raise_mask: u64::from(a.raise_mask),
        route_sig: 0,
        jsonqual_sig: 0,
    }
}

#[inline]
pub unsafe fn cohort_arms_ptr(c: *mut CSiftAggFuseCohort) -> *mut *mut CSiftAggFuseArm {
    let off = leaf_q(1, ptr::null(), ptr::null(), 16) as usize;
    // SAFETY: `off == offsetof(SiftAggFuseCohort, arms)`.
    unsafe { c.byte_add(off).cast::<*mut CSiftAggFuseArm>() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_lead(
    estate: *mut sift_abi::PgExecutorState,
    arm: *mut CSiftAggFuseArm,
    shared_keys_only: bool,
    explain_only: bool,
) -> *mut CSiftAggFuseCohort {
    let mut out = ptr::null_mut();
    crate::plan::bridge::pg_common::pg_call(|| {
        let r = fuse_reg_get_or_create(estate)?;
        // SAFETY: `estate` is valid.
        let cursor_exec = unsafe { sift_agg_fuse_cursor_exec(estate, 0) }
            || unsafe { sift_agg_fuse_run_bounded(estate) };
        // SAFETY: `arm` is valid.
        let lead = unsafe { &mut *arm };
        let lead_rs = fuse_arm_to_rs(lead, 1);
        if lead.started
            || lead.detached
            || explain_only
            || sift_rs_fuse_arm_excluded(
                lead.param_exec,
                lead.cube_served,
                lead.dependency,
                false,
                cursor_exec,
                u64::from(lead.raise_mask),
            )
        {
            lead.started = true;
            return Ok(());
        }
        // SAFETY: `r` is valid.
        let arms_list = unsafe { (*r).arms };
        let nlist = list_len(arms_list.cast()) as usize;
        let hdr_off = leaf_q(1, ptr::null(), ptr::null(), 16) as usize;
        let qcxt = leaf_q(1, estate.cast(), ptr::null(), 4) as usize as *mut c_void;
        let c = pg_alloc_in(
            qcxt.cast(),
            hdr_off + nlist * size_of::<*mut CSiftAggFuseArm>(),
            true,
        )?
        .cast::<CSiftAggFuseCohort>();
        // SAFETY: `c` is freshly zero-allocated with room for `nlist` arms.
        unsafe {
            let ap = cohort_arms_ptr(c);
            *ap = arm;
            (*c).narms = 1;
            (*c).same_keys = true;
            (*c).union_keys = lead.key_set;
            (*c).union_time = lead.time_win;
        }
        let lead_has_marker = leaf_q(1, arm.cast(), ptr::null(), 10) != 0;
        for i in 0..nlist {
            let b_ptr = list_nth(arms_list.cast(), i as c_int).cast::<CSiftAggFuseArm>();
            if b_ptr == arm {
                continue;
            }
            // SAFETY: `b_ptr` is valid.
            let b = unsafe { &*b_ptr };
            let b_rs = fuse_arm_to_rs(b, 2);
            // SAFETY: `lead_rs` and `b_rs` are valid.
            if b.started
                || b.detached
                || !unsafe { sift_rs_fuse_arms_may_fuse(&lead_rs, &b_rs, cursor_exec) }
                || lead_has_marker
                || leaf_q(1, b_ptr.cast(), ptr::null(), 10) != 0
            {
                continue;
            }
            let mut eq_a = planner_pg::Equal::default();

            eq_a.arg0 = b.jsonqual;
            eq_a.arg1 = lead.jsonqual;
            eq_a.execute()?;
            // SAFETY: pure route comparison.
            let route_ok = unsafe {
                let ls = lead.spec;
                let bs = b.spec;
                let lr = if ls.is_null() {
                    ptr::null()
                } else {
                    (*ls.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>()).route
                };
                let br = if bs.is_null() {
                    ptr::null()
                } else {
                    (*bs.cast::<sift_pg_agg_abi::agg::CSiftAggSpec>()).route
                };
                sift_agg_scope_route_same(lr, br)
            };
            if !route_ok || eq_a.value0 == 0 {
                continue;
            }
            let different = b.scan_sig != lead.scan_sig;
            let mut merged_keys = None;
            let mut merged_time = None;
            if different && !lead.unnest {
                if shared_keys_only {
                    continue;
                }
                let mut mu = planner_pg::MayUnion::default();

                mu.arg0 = arm.cast();
                mu.arg1 = b_ptr.cast();
                mu.execute()?;
                if mu.value0 == 0 {
                    continue;
                }
                // SAFETY: `c` is valid.
                let (ck, ct) = unsafe { (&(*c).union_keys, &(*c).union_time) };
                let (Some(uk), Some(ut)) = (
                    fuse_union_keys_rs(ck, &b.key_set),
                    fuse_union_time_rs(ct, &b.time_win),
                ) else {
                    continue;
                };
                merged_keys = Some(uk);
                merged_time = Some(ut);
            }
            // SAFETY: `c` has capacity `nlist`.
            unsafe {
                let idx = (*c).narms as usize;
                *cohort_arms_ptr(c).add(idx) = b_ptr;
                (*c).narms += 1;
            }
            // SAFETY: `c` is valid.
            let same_now = unsafe { (*c).same_keys };
            if !lead.unnest && (!same_now || different) {
                let mut ga = planner_pg::AggFuseGatesFit::default();

                ga.arg0 = c.cast();
                ga.execute()?;
                if ga.value0 == 0 {
                    // SAFETY: `c` is valid.
                    unsafe { (*c).narms -= 1 };
                    continue;
                }
            }
            if let (Some(uk), Some(ut)) = (merged_keys, merged_time) {
                // SAFETY: `c` is valid.
                unsafe {
                    (*c).union_keys = uk;
                    (*c).union_time = ut;
                }
            }
            // SAFETY: `c` is valid.
            unsafe { (*c).same_keys &= !different };
        }
        lead.started = true;
        // SAFETY: `c` is valid.
        let narms = unsafe { (*c).narms };
        if narms == 1 {
            // SAFETY: `c` was allocated in PG MemoryContext.
            unsafe { sift_host_free(c) };
            return Ok(());
        }
        let mut eb2 = sift_abi::SiftErrBuf::zeroed();
        // SAFETY: shrinks cohort allocation in PG MemoryContext under `SIFT_HOST_TRY`.
        let c2 = unsafe {
            sift_host_realloc(
                c.cast(),
                ptr::null_mut(),
                hdr_off + (narms as usize) * size_of::<*mut CSiftAggFuseArm>(),
                &mut eb2,
            )
        }
        .cast::<CSiftAggFuseCohort>();
        if c2.is_null() {
            return Err(crate::guard::err_from_buf(
                sift_abi::SiftStatus::ErrOom,
                &eb2,
            ));
        }
        // SAFETY: `c2` holds `narms` arm pointers.
        unsafe {
            let ap = cohort_arms_ptr(c2);
            for &a_p in sift_pg_base::guard::opt_slice(ap, narms as usize) {
                (*a_p).started = true;
                (*a_p).cohort = c2;
            }
        }
        out = c2;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_keep(
    c: *mut CSiftAggFuseCohort,
    mut keep: *const c_void,
) -> bool {
    if leaf_q(1, keep, ptr::null(), 8) == 0 {
        keep = ptr::null();
    }
    // SAFETY: `c` and its `arms` array are valid.
    unsafe {
        let narms = (*c).narms;
        let ap = cohort_arms_ptr(c);
        let mut n = 0usize;
        for i in 0..narms {
            let arm = *ap.add(i as usize);
            if bms_member(keep.cast(), i) {
                *ap.add(n) = arm;
                n += 1;
            } else {
                (*arm).cohort = ptr::null_mut();
                (*arm).detached = true;
            }
        }
        if n == 0 {
            sift_host_free(c);
            false
        } else {
            (*c).narms = n as c_int;
            true
        }
    }
}

pub unsafe extern "C" fn sift_agg_fuse_detach(arm: *mut CSiftAggFuseArm) {
    // SAFETY: `arm` is valid.
    unsafe {
        if !(*arm).started {
            (*arm).detached = true;
        }
    }
}

pub fn explain_text(
    lbl: &'static core::ffi::CStr,
    val: *const c_char,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    let mut a = planner_pg::ExplainPropertyText::default();

    a.arg0 = lbl.as_ptr().cast_mut().cast();
    a.arg1 = val.cast_mut().cast();
    a.arg2 = es;
    a.execute()
}

pub fn explain_int(
    lbl: &'static core::ffi::CStr,
    val: i64,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    let mut a = planner_pg::ExplainPropertyInteger::default();

    a.number1 = val;
    a.arg0 = lbl.as_ptr().cast_mut().cast();
    a.arg2 = es;
    a.execute()
}

pub fn explain_uint(
    lbl: &'static core::ffi::CStr,
    val: u64,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    let mut a = planner_pg::ExplainPropertyUinteger::default();

    a.value0 = val;
    a.arg0 = lbl.as_ptr().cast_mut().cast();
    a.arg2 = es;
    a.execute()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_explain(
    arm: *const CSiftAggFuseArm,
    es: *mut sift_abi::PgExplainState,
) {
    // SAFETY: `arm` is valid.
    let c = unsafe { (*arm).cohort };
    if c.is_null() {
        return;
    }
    crate::plan::bridge::pg_common::pg_call(|| {
        // SAFETY: `c` and `arms[0]` are valid.
        let (narms, is_lead, same_keys, vetted) = unsafe {
            (
                i64::from((*c).narms),
                *cohort_arms_ptr(c) == arm.cast_mut(),
                (*c).same_keys,
                (*c).rows_shared_vetted as i64,
            )
        };
        explain_int(c"Aggregates Sharing Scan", narms, es)?;
        explain_text(
            c"Shared Scan Role",
            if is_lead { c"Producer" } else { c"Consumer" }.as_ptr(),
            es,
        )?;
        explain_text(
            c"Shared Scan Keys",
            if same_keys {
                c"Same keys"
            } else {
                c"Union of keys"
            }
            .as_ptr(),
            es,
        )?;
        explain_int(c"Shared Rows Checked For Visibility", vetted, es)
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_dispatch(
    c: *mut CSiftAggFuseCohort,
    ops: *const c_void,
    ctx: *mut c_void,
    live: *const u64,
    n_live: u16,
) -> c_int {
    if n_live == 0 {
        // SAFETY: `c` is valid.
        unsafe { (*c).granules_pruned += 1 };
        return 0;
    }
    let mut consumed = 0;
    crate::plan::bridge::pg_common::pg_call(|| {
        // SAFETY: `c` is valid.
        let narms = unsafe {
            (*c).granules_scanned += 1;
            (*c).rows_shared_vetted += u64::from(n_live);
            (*c).narms
        };
        let mut mask = [0u64; SIFT_VEC_WORDS];
        for i in 0..narms {
            let mut ma = planner_pg::ArmMask::default();

            ma.number1 = i64::from(i);
            ma.arg0 = ops.cast_mut();
            ma.arg1 = ctx;
            ma.arg2 = live.cast_mut().cast();
            ma.arg3 = mask.as_mut_ptr().cast();
            ma.execute()?;
            let n = ma.value0 as u16;
            if n == 0 {
                continue;
            }
            let mut ca = planner_pg::Consume::default();

            ca.number1 = i64::from(i);
            ca.arg0 = ops.cast_mut();
            ca.arg1 = ctx;
            ca.arg2 = mask.as_mut_ptr().cast();
            ca.value0 = u64::from(n);
            ca.execute()?;
            consumed += 1;
        }
        Ok(())
    });
    consumed
}

pub use crate::plan::fuse::show::*;
