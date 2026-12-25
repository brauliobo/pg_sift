//! Rust replacement for `plan_fuse_scope.c`:
//! Cohort fusion registry/dependencies/lead/keep/explain/dispatch, scope dim-set &
//! EXPLAIN show shims, and JSONB array-length quals.

use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::collections::HashMap;

use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::{BTEQUAL_STRATEGY_NUMBER, INT2OID, INT4OID, INT8OID, TEXTOID};
use sift_host::SiftError;

use crate::c_host::{sift_host_free, sift_host_realloc};
use crate::planner_ir_ffi::cost_scope_ffi::{
    sift_rs_scope_dim_set_elem_ok, sift_rs_scope_repair_reason,
};
use crate::planner_ir_ffi::fuse_ffi::{
    SiftRsFuseArmDesc, sift_rs_fuse_arm_excluded, sift_rs_fuse_arms_may_fuse,
    sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};
use crate::planner_ir_ffi::qual_jsonb_ffi::sift_rs_json_len_int4_const;
use crate::r3_aex_ffi::unnest_leaf_ffi::sift_agg_unnest_group_of;
use crate::r3_f2_pc_ffi::pg_alloc_in;

use super::agg2_shells::CSiftAggLeaves;
use super::{
    SiftPmLeafArgs, bms_member, err_internal, leaf_op, leaf_q, list_len, list_nth, node_kind,
    sift_agg_fuse_cursor_exec, sift_agg_scope_route_same, sift_agg_spec_part_info,
    sift_explain_wanted, strip_relabel_node,
};

pub(super) const SIFT_FUSE_MAX_SPANS: usize = 32;
pub(super) const SIFT_SCAN_TIME_COLS: usize = 2;
pub(super) const AGG_OP_NE: i64 = 6;
pub(super) const SIFT_SLDIM_INT: u32 = 0;
pub(super) const SIFT_SLDIM_DICT: u32 = 1;
pub(super) const INTEGER_BTREE_FAM_OID: u32 = 1976;
pub(super) const COL_STRAT_NE: i32 = 6;
pub(super) const F_JSONB_ARRAY_LENGTH: u32 = 3207;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScanSpan {
    pub lo: i64,
    pub hi: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScanSpans {
    pub n: c_int,
    pub _pad: c_int,
    pub span: [CSiftScanSpan; SIFT_FUSE_MAX_SPANS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2TimeWin {
    pub use_col: [bool; SIFT_SCAN_TIME_COLS],
    pub _pad: [u8; 6],
    pub lo: [i64; SIFT_SCAN_TIME_COLS],
    pub hi: [i64; SIFT_SCAN_TIME_COLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseArm {
    pub owner: *mut c_void,
    pub indexoid: u32,
    pub is_table: bool,
    pub _pad0: [u8; 3],
    pub nparts: c_int,
    pub _pad1: c_int,
    pub parts_sig: u64,
    pub snap: *const c_void,
    pub scan_sig: u64,
    pub ordered: bool,
    pub unnest: bool,
    pub parallel: bool,
    pub param_exec: bool,
    pub cube_served: bool,
    pub dependency: bool,
    pub started: bool,
    pub detached: bool,
    pub raise_mask: u8,
    pub _pad2: [u8; 7],
    pub key_set: CSiftScanSpans,
    pub time_win: CSiftF2TimeWin,
    pub lead_att: c_int,
    pub _pad3: c_int,
    pub quals: *mut c_void,
    pub jsonqual: *mut c_void,
    pub qset: *mut c_void,
    pub spec: *const c_void,
    pub may_union: *const c_void,
    pub cohort: *mut CSiftAggFuseCohort,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseCohort {
    pub narms: c_int,
    pub same_keys: bool,
    pub _pad0: [u8; 3],
    pub union_keys: CSiftScanSpans,
    pub union_time: CSiftF2TimeWin,
    pub granules_scanned: u64,
    pub granules_pruned: u64,
    pub rows_shared_vetted: u64,
    pub budget: crate::agg1_exec_ffi::CSiftAggBudget,
    pub ran: bool,
    pub _pad1: [u8; 7],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseReg {
    pub arms: *mut c_void,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseRunScope {
    pub prev: *mut CSiftAggFuseRunScope,
    pub estate: *const c_void,
    pub bounded: bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CScopeSpecsHead {
    pub(super) n: c_int,
    pub(super) _pad: c_int,
    pub(super) s: [*const CScopeSpecHead; 64],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CScopeSpecHead {
    pub(super) key_name: *const c_char,
}

thread_local! {
    static FUSE_ACTIVE_RUNS: Cell<*mut CSiftAggFuseRunScope> = const { Cell::new(ptr::null_mut()) };
    static FUSE_REGS: RefCell<Vec<(*mut c_void, *mut CSiftAggFuseReg)>> = const { RefCell::new(Vec::new()) };
}

/* ---- 1. Cohort Fusion Registry & Eligibility ---- */

pub(super) fn fuse_union_keys_rs(a: &CSiftScanSpans, b: &CSiftScanSpans) -> Option<CSiftScanSpans> {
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
        span: [CSiftScanSpan::default(); SIFT_FUSE_MAX_SPANS],
    };
    for i in 0..(on as usize) {
        out.span[i] = CSiftScanSpan {
            lo: olo[i],
            hi: ohi[i],
        };
    }
    Some(out)
}

pub(super) fn fuse_union_time_rs(a: &CSiftF2TimeWin, b: &CSiftF2TimeWin) -> Option<CSiftF2TimeWin> {
    let mut out = CSiftF2TimeWin::default();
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_parts_sig(spec: *const c_void, nsources: c_int) -> u64 {
    let mut sig = 0u64;
    super::pg_call(|| {
        for k in 0..nsources {
            let (oid, is_tbl) = sift_agg_spec_part_info(spec, k);
            let mut a = SiftPmLeafArgs::default();
            a.i[0] = 5;
            a.u[0] = u64::from(oid);
            a.u[1] = u64::from(is_tbl);
            a.u[3] = (k as u64) + 1;
            leaf_op(23, &mut a)?;
            sig ^= a.u[2];
        }
        Ok(())
    });
    sig
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_same_parts(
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
    estate: *const c_void,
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

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_run_bounded(estate: *const c_void) -> bool {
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
pub unsafe extern "C" fn sift_rs_plan_fuse_reg_gone(estate: *mut c_void) {
    FUSE_REGS.with(|r| r.borrow_mut().retain(|(e, _)| *e != estate));
}

pub(super) fn fuse_find_reg(estate: *mut c_void) -> Option<*mut CSiftAggFuseReg> {
    FUSE_REGS.with(|r| {
        r.borrow()
            .iter()
            .find(|(e, _)| *e == estate)
            .map(|(_, reg)| *reg)
    })
}

pub(super) fn fuse_reg_get_or_create(
    estate: *mut c_void,
) -> Result<*mut CSiftAggFuseReg, SiftError> {
    if let Some(reg) = fuse_find_reg(estate) {
        return Ok(reg);
    }
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 0;
    a.p[0] = estate;
    leaf_op(24, &mut a)?;
    let reg = a.p[1].cast::<CSiftAggFuseReg>();
    FUSE_REGS.with(|r| r.borrow_mut().push((estate, reg)));
    Ok(reg)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_reg(estate: *mut c_void) -> *mut CSiftAggFuseReg {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
        out = fuse_reg_get_or_create(estate)?;
        Ok(())
    });
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_arm_add(estate: *mut c_void, arm: *mut CSiftAggFuseArm) {
    super::pg_call(|| {
        let r = fuse_reg_get_or_create(estate)?;
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 1;
        a.p[0] = estate;
        a.p[1] = r.cast();
        a.p[2] = arm.cast();
        leaf_op(24, &mut a)?;
        // SAFETY: `arm` is valid.
        unsafe {
            (*arm).started = false;
            (*arm).detached = false;
            (*arm).cohort = ptr::null_mut();
        }
        Ok(())
    });
}

pub(super) struct FuseDepsCtx {
    pub(super) visited: HashMap<usize, (usize, bool)>,
    pub(super) scope: usize,
    pub(super) nested: bool,
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_plan_fuse_visit_deps_node(
    ps: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    let mut ret = false;
    super::pg_call(|| {
        // SAFETY: `ctx` points to `FuseDepsCtx`.
        let walk = unsafe { &mut *ctx.cast::<FuseDepsCtx>() };
        let key = ps as usize;
        let (saved_scope, saved_nested) = (walk.scope, walk.nested);
        let mut child_nested = saved_nested;
        if let Some(&(v_scope, v_dep)) = walk.visited.get(&key) {
            if v_dep || (!saved_nested && v_scope == saved_scope) {
                return Ok(());
            }
            child_nested = true;
        }
        walk.visited.insert(key, (saved_scope, child_nested));
        let mut psi = [0u64; 4];
        let _ = leaf_q(6, ps, psi.as_mut_ptr().cast(), 3);
        if psi[0] != 0 {
            let inputs = psi[1] as usize as *const c_void;
            let n = list_len(inputs);
            for i in 0..n {
                walk.scope = key;
                walk.nested = child_nested;
                // SAFETY: recursive visit.
                let _ = unsafe { sift_rs_plan_fuse_visit_deps_node(list_nth(inputs, i), ctx) };
            }
        }
        if psi[2] != 0 {
            child_nested = true;
        }
        let cte_ps = psi[3] as usize as *mut c_void;
        if !cte_ps.is_null() {
            walk.scope = saved_scope;
            walk.nested = child_nested || saved_scope != 0;
            // SAFETY: recursive visit.
            let _ = unsafe { sift_rs_plan_fuse_visit_deps_node(cte_ps, ctx) };
        }
        walk.scope = saved_scope;
        walk.nested = child_nested;
        let mut a = SiftPmLeafArgs::default();
        a.i[0] = 4;
        a.p[0] = ps;
        a.p[1] = ctx;
        let r = leaf_op(23, &mut a);
        walk.scope = saved_scope;
        walk.nested = saved_nested;
        r?;
        ret = a.u[0] != 0;
        Ok(())
    });
    ret
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_dependencies(estate: *mut c_void, root: *mut c_void) {
    let Some(reg) = fuse_find_reg(estate) else {
        return;
    };
    // SAFETY: `reg` is valid.
    let arms = unsafe { (*reg).arms };
    if list_len(arms) < 2 {
        return;
    }
    let mut ctx = FuseDepsCtx {
        visited: HashMap::with_capacity(32),
        scope: 0,
        nested: false,
    };
    // SAFETY: `root` and `&mut ctx` are valid.
    let _ = unsafe { sift_rs_plan_fuse_visit_deps_node(root, (&raw mut ctx).cast()) };
    for i in 0..list_len(arms) {
        let arm = list_nth(arms, i).cast::<CSiftAggFuseArm>();
        // SAFETY: `arm` is valid.
        let owner = unsafe { (*arm).owner } as usize;
        let dep = ctx.visited.get(&owner).is_some_and(|&(_, d)| d);
        // SAFETY: `arm` is writable.
        unsafe { (*arm).dependency = dep };
    }
}

pub(super) fn fuse_arm_to_rs(a: &CSiftAggFuseArm, id: u32) -> SiftRsFuseArmDesc {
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
pub(super) unsafe fn cohort_arms_ptr(c: *mut CSiftAggFuseCohort) -> *mut *mut CSiftAggFuseArm {
    let off = leaf_q(1, ptr::null(), ptr::null(), 16) as usize;
    // SAFETY: `off == offsetof(SiftAggFuseCohort, arms)`.
    unsafe { c.cast::<u8>().add(off).cast::<*mut CSiftAggFuseArm>() }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_lead(
    estate: *mut c_void,
    arm: *mut CSiftAggFuseArm,
    shared_keys_only: bool,
    explain_only: bool,
) -> *mut CSiftAggFuseCohort {
    let mut out = ptr::null_mut();
    super::pg_call(|| {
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
        let nlist = list_len(arms_list) as usize;
        let hdr_off = leaf_q(1, ptr::null(), ptr::null(), 16) as usize;
        let qcxt = leaf_q(1, estate, ptr::null(), 4) as usize as *mut c_void;
        let c = pg_alloc_in(
            qcxt,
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
            let b_ptr = list_nth(arms_list, i as c_int).cast::<CSiftAggFuseArm>();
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
            let mut eq_a = SiftPmLeafArgs::default();
            eq_a.i[0] = 2;
            eq_a.p[0] = b.jsonqual;
            eq_a.p[1] = lead.jsonqual;
            leaf_op(24, &mut eq_a)?;
            // SAFETY: pure route comparison.
            let route_ok = unsafe {
                let ls = lead.spec;
                let bs = b.spec;
                let lr = if ls.is_null() {
                    ptr::null()
                } else {
                    (*ls.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>()).route
                };
                let br = if bs.is_null() {
                    ptr::null()
                } else {
                    (*bs.cast::<crate::r3_aex_ffi::agg_abi::CSiftAggSpec>()).route
                };
                sift_agg_scope_route_same(lr, br)
            };
            if !route_ok || eq_a.u[0] == 0 {
                continue;
            }
            let different = b.scan_sig != lead.scan_sig;
            let mut merged_keys = None;
            let mut merged_time = None;
            if different && !lead.unnest {
                if shared_keys_only {
                    continue;
                }
                let mut mu = SiftPmLeafArgs::default();
                mu.i[0] = 3;
                mu.p[0] = arm.cast();
                mu.p[1] = b_ptr.cast();
                leaf_op(24, &mut mu)?;
                if mu.u[0] == 0 {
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
                let mut ga = SiftPmLeafArgs::default();
                ga.i[0] = 4;
                ga.p[0] = c.cast();
                leaf_op(24, &mut ga)?;
                if ga.u[0] == 0 {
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
            unsafe { sift_host_free(c.cast()) };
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
            for i in 0..(narms as usize) {
                let a_p = *ap.add(i);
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
            if bms_member(keep, i) {
                *ap.add(n) = arm;
                n += 1;
            } else {
                (*arm).cohort = ptr::null_mut();
                (*arm).detached = true;
            }
        }
        if n == 0 {
            sift_host_free(c.cast());
            false
        } else {
            (*c).narms = n as c_int;
            true
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_detach(arm: *mut CSiftAggFuseArm) {
    // SAFETY: `arm` is valid.
    unsafe {
        if !(*arm).started {
            (*arm).detached = true;
        }
    }
}

pub(super) fn explain_text(
    lbl: &'static core::ffi::CStr,
    val: *const c_char,
    es: *mut c_void,
) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 10;
    a.p[0] = lbl.as_ptr().cast_mut().cast();
    a.p[1] = val.cast_mut().cast();
    a.p[2] = es;
    leaf_op(24, &mut a)
}

pub(super) fn explain_int(
    lbl: &'static core::ffi::CStr,
    val: i64,
    es: *mut c_void,
) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 11;
    a.i[1] = val;
    a.p[0] = lbl.as_ptr().cast_mut().cast();
    a.p[2] = es;
    leaf_op(24, &mut a)
}

pub(super) fn explain_uint(
    lbl: &'static core::ffi::CStr,
    val: u64,
    es: *mut c_void,
) -> Result<(), SiftError> {
    let mut a = SiftPmLeafArgs::default();
    a.i[0] = 12;
    a.u[0] = val;
    a.p[0] = lbl.as_ptr().cast_mut().cast();
    a.p[2] = es;
    leaf_op(24, &mut a)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_fuse_explain(arm: *const CSiftAggFuseArm, es: *mut c_void) {
    // SAFETY: `arm` is valid.
    let c = unsafe { (*arm).cohort };
    if c.is_null() {
        return;
    }
    super::pg_call(|| {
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
    let mut consumed = 0 as c_int;
    super::pg_call(|| {
        // SAFETY: `c` is valid.
        let narms = unsafe {
            (*c).granules_scanned += 1;
            (*c).rows_shared_vetted += u64::from(n_live);
            (*c).narms
        };
        let mut mask = [0u64; SIFT_VEC_WORDS];
        for i in 0..narms {
            let mut ma = SiftPmLeafArgs::default();
            ma.i[0] = 5;
            ma.i[1] = i64::from(i);
            ma.p[0] = ops.cast_mut();
            ma.p[1] = ctx;
            ma.p[2] = live.cast_mut().cast();
            ma.p[3] = mask.as_mut_ptr().cast();
            leaf_op(24, &mut ma)?;
            let n = ma.u[0] as u16;
            if n == 0 {
                continue;
            }
            let mut ca = SiftPmLeafArgs::default();
            ca.i[0] = 9;
            ca.i[1] = i64::from(i);
            ca.p[0] = ops.cast_mut();
            ca.p[1] = ctx;
            ca.p[2] = mask.as_mut_ptr().cast();
            ca.u[0] = u64::from(n);
            leaf_op(24, &mut ca)?;
            consumed += 1;
        }
        Ok(())
    });
    consumed
}

pub use super::plan_fuse_show::*;
