pub use crate::abi::consts::COL_STRAT_NE;
use crate::c::sift_host_free;
use crate::hooks::pg_alloc_in;
use crate::plan::bridge::pg::planner;
use crate::plan::bridge::support::{
    arm_has_marker, bms_member, estate_query_context, fuse_cohort_arms_offset, has_many_members,
    list_len, sift_agg_scope_route_same, sift_agg_spec_part_info, two_input_states,
};
pub use crate::plan::consts::{AGG_CMP_NE_LONG as AGG_CMP_NE, SIFT_SLDIM_DICT, SIFT_SLDIM_INT};
pub use crate::plan::consts::{F_JSONB_ARRAY_LENGTH, INTEGER_BTREE_FAM_OID};
use crate::plan::fuse::api::sift_agg_fuse_cursor_exec;
use crate::plan::fuse::planner::{
    SiftRsFuseArmDesc, SiftRsFuseUnionKeysArgs, SiftRsFuseUnionTimeArgs, sift_rs_fuse_arm_excluded,
    sift_rs_fuse_arms_may_fuse, sift_rs_fuse_union_keys, sift_rs_fuse_union_time,
};
use core::cell::{Cell, RefCell};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::PgList;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_host::SiftError;
pub use sift_pg_agg_abi::consts::SIFT_FUSE_MAX_SPANS;
pub use sift_pg_agg_abi::fuse_scope::SIFT_SCAN_TIME_COLS;
pub use sift_pg_agg_abi::fuse_scope::{
    CSiftAggFuseArm, CSiftAggFuseCohort, CSiftF2TimeWin, CSiftScanSpan, CSiftScanSpans,
};
use std::collections::HashMap;
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAggFuseReg {
    pub arms: *mut PgList,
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
sift_pg_base::pg_backend_local! {
    static FUSE_ACTIVE_RUNS: Cell<*mut CSiftAggFuseRunScope> = const { Cell::new(ptr::null_mut()) };
    static FUSE_REGS: RefCell<Vec<(*mut sift_abi::PgNode, *mut CSiftAggFuseReg)>> = const { RefCell::new(Vec::new()) };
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
    if !unsafe {
        sift_rs_fuse_union_keys(SiftRsFuseUnionKeysArgs {
            a_lo: alo.as_ptr(),
            a_hi: ahi.as_ptr(),
            na: an as u32,
            b_lo: blo.as_ptr(),
            b_hi: bhi.as_ptr(),
            nb: bn as u32,
            max_spans: SIFT_FUSE_MAX_SPANS as u32,
            out_lo: olo.as_mut_ptr(),
            out_hi: ohi.as_mut_ptr(),
            out_n: &mut on,
        })
    } {
        return None;
    }
    let mut out = CSiftScanSpans {
        n: on as i32,
        _pad: 0,
        span: [sift_pg_agg_abi::fuse_scope::CSiftScanSpan::default(); SIFT_FUSE_MAX_SPANS],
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
    let mut out = sift_pg_agg_abi::fuse_scope::CSiftF2TimeWin::default();
    if unsafe {
        sift_rs_fuse_union_time(SiftRsFuseUnionTimeArgs {
            a_use: a.use_col.as_ptr(),
            a_lo: a.lo.as_ptr(),
            a_hi: a.hi.as_ptr(),
            b_use: b.use_col.as_ptr(),
            b_lo: b.lo.as_ptr(),
            b_hi: b.hi.as_ptr(),
            ncols: SIFT_SCAN_TIME_COLS as u32,
            out_use: out.use_col.as_mut_ptr(),
            out_lo: out.lo.as_mut_ptr(),
            out_hi: out.hi.as_mut_ptr(),
        })
    } {
        Some(out)
    } else {
        None
    }
}
pub fn sift_agg_fuse_parts_sig(spec: *const sift_abi::PgNode, nsources: c_int) -> u64 {
    let mut sig = 0u64;
    crate::plan::bridge::support::pg_call(|| {
        for k in 0..nsources {
            let (oid, is_tbl) = sift_agg_spec_part_info(spec, k);
            let mut part = [u64::from(oid), u64::from(is_tbl), 0];
            planner::hash_part(&mut part, k as u64 + 1)?;
            sig ^= part[2];
        }
        Ok(())
    });
    sig
}
pub fn sift_agg_fuse_same_parts(
    a: *const sift_abi::PgNode,
    na: c_int,
    b: *const sift_abi::PgNode,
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
pub extern "C" fn sift_agg_fuse_run_active() -> bool {
    !FUSE_ACTIVE_RUNS.with(Cell::get).is_null()
}
pub unsafe extern "C" fn sift_agg_fuse_run_enter(
    scope: *mut CSiftAggFuseRunScope,
    estate: *const sift_abi::PgExecutorState,
    bounded: bool,
) {
    unsafe {
        let scope = &mut *scope;
        scope.prev = FUSE_ACTIVE_RUNS.with(Cell::get);
        scope.estate = estate;
        scope.bounded = bounded;
    }
    FUSE_ACTIVE_RUNS.with(|c| c.set(scope));
}
pub unsafe extern "C" fn sift_agg_fuse_run_leave(scope: *const CSiftAggFuseRunScope) {
    let prev = unsafe { (&*scope).prev };
    FUSE_ACTIVE_RUNS.with(|c| c.set(prev));
}
pub unsafe fn sift_agg_fuse_run_bounded(estate: *const sift_abi::PgExecutorState) -> bool {
    let mut s = FUSE_ACTIVE_RUNS.with(Cell::get);
    while !s.is_null() {
        let r = unsafe { &*s };
        if r.estate == estate {
            return r.bounded;
        }
        s = r.prev;
    }
    false
}
pub unsafe extern "C" fn sift_rs_plan_fuse_reg_gone(estate: *mut sift_abi::PgExecutorState) {
    FUSE_REGS.with(|r| r.borrow_mut().retain(|(e, _)| *e != estate.cast()));
}
pub fn fuse_reg_get_or_create(
    estate: *mut sift_abi::PgExecutorState,
) -> Result<*mut CSiftAggFuseReg, SiftError> {
    if let Some(reg) = fuse_find_reg(estate) {
        return Ok(reg);
    }
    let mut reg_p = ptr::null_mut();
    planner::call_host(|e| unsafe {
        planner::sift_pg_plan_memory_context_alloc_zero(estate.cast(), &raw mut reg_p, e)
    })?;
    let reg = reg_p.cast::<CSiftAggFuseReg>();
    FUSE_REGS.with(|r| r.borrow_mut().push((estate.cast(), reg)));
    Ok(reg)
}
pub unsafe extern "C" fn sift_agg_fuse_reg(
    estate: *mut sift_abi::PgExecutorState,
) -> *mut CSiftAggFuseReg {
    let mut out = ptr::null_mut();
    crate::plan::bridge::support::pg_call(|| {
        out = fuse_reg_get_or_create(estate)?;
        Ok(())
    });
    out
}
pub unsafe extern "C" fn sift_agg_fuse_arm_add(
    estate: *mut sift_abi::PgExecutorState,
    arm: *mut CSiftAggFuseArm,
) {
    crate::plan::bridge::support::pg_call(|| {
        let r = fuse_reg_get_or_create(estate)?;
        planner::call_host(|e| unsafe {
            planner::sift_pg_plan_memory_context_switch_to_24_1(
                estate.cast(),
                r.cast(),
                arm.cast(),
                e,
            )
        })?;
        unsafe {
            let arm = &mut *arm;
            arm.started = false;
            arm.detached = false;
            arm.cohort = ptr::null_mut();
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
impl FuseDepsCtx {
    fn set_scope(&mut self, scope: usize, nested: bool) {
        self.scope = scope;
        self.nested = nested;
    }
}
unsafe extern "C" {
    fn sift_pg_plan_query_state(
        qd: *const c_void,
        plan: *mut *mut c_void,
    ) -> *mut sift_abi::PgExecutorState;
}
pub unsafe fn fuse_dependencies(qd: *mut sift_abi::PgNode) {
    unsafe {
        let mut plan = ptr::null_mut();
        let estate = sift_pg_plan_query_state(qd.cast_const().cast(), &raw mut plan);
        let Some(reg) = fuse_find_reg(estate) else {
            return;
        };
        let arms = (&*reg).arms;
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
        for arm in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggFuseArm>(arms.cast()) {
            let arm = &mut *arm;
            arm.dependency = walk
                .visited
                .get(&(arm.owner as usize))
                .is_some_and(|&(_, dep)| dep);
        }
    }
}
pub unsafe extern "C" fn sift_rs_plan_fuse_visit_deps_node(
    ps: *mut c_void,
    ctx: *mut c_void,
) -> bool {
    let mut ret = false;
    crate::plan::bridge::support::pg_call(|| {
        unsafe {
            let walk_ptr = ctx.cast::<FuseDepsCtx>();
            let walk = &mut *walk_ptr;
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
            let mut psi = [ptr::null_mut::<PgList>(); 4];
            let _ = two_input_states(ps.cast_const().cast(), psi.as_mut_ptr().cast());
            if !psi[0].is_null() {
                let inputs = psi[1].cast_const();
                for input in crate::plan::node::pg_list_ptrs(inputs.cast()) {
                    (&mut *walk_ptr).set_scope(key, child_nested);
                    let _ = sift_rs_plan_fuse_visit_deps_node(input.cast(), ctx);
                }
            }
            if !psi[2].is_null() {
                child_nested = true;
            }
            let cte_ps = psi[3].cast::<c_void>();
            if !cte_ps.is_null() {
                (&mut *walk_ptr).set_scope(saved_scope, child_nested || saved_scope != 0);
                let _ = sift_rs_plan_fuse_visit_deps_node(cte_ps, ctx);
            }
            (&mut *walk_ptr).set_scope(saved_scope, child_nested);
            let mut out = 0;
            let r = planner::call_host(|e| {
                planner::sift_pg_plan_check_stack_depth(ps.cast(), ctx.cast(), &raw mut out, e)
            });
            (&mut *walk_ptr).set_scope(saved_scope, saved_nested);
            r?;
            ret = out != 0;
        }
        Ok(())
    });
    ret
}
#[inline]
pub unsafe fn cohort_arms_ptr(c: *mut CSiftAggFuseCohort) -> *mut *mut CSiftAggFuseArm {
    let off = fuse_cohort_arms_offset() as usize;
    unsafe { c.byte_add(off).cast::<*mut CSiftAggFuseArm>() }
}
pub unsafe extern "C" fn sift_agg_fuse_lead(
    estate: *mut sift_abi::PgExecutorState,
    arm: *mut CSiftAggFuseArm,
    shared_keys_only: bool,
    explain_only: bool,
) -> *mut CSiftAggFuseCohort {
    unsafe {
        let mut out = ptr::null_mut();
        crate::plan::bridge::support::pg_call(|| {
            let r = fuse_reg_get_or_create(estate)?;
            let cursor_exec =
                sift_agg_fuse_cursor_exec(estate, 0) || sift_agg_fuse_run_bounded(estate);
            let lead = &*arm;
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
                (&mut *arm).started = true;
                return Ok(());
            }
            let arms_list = (&*r).arms;
            let nlist = list_len(arms_list.cast()) as usize;
            let hdr_off = fuse_cohort_arms_offset() as usize;
            let qcxt = crate::pg::node_ptr(estate_query_context(estate.cast()));
            let c = pg_alloc_in(
                qcxt.cast(),
                hdr_off + nlist * size_of::<*mut CSiftAggFuseArm>(),
                true,
            )?
            .cast::<CSiftAggFuseCohort>();
            {
                let ap = cohort_arms_ptr(c);
                *ap = arm;
                let c = &mut *c;
                c.narms = 1;
                c.same_keys = true;
                c.union_keys = lead.key_set;
                c.union_time = lead.time_win;
            }
            let (jsonqual, spec, scan_sig, unnest) =
                (lead.jsonqual, lead.spec, lead.scan_sig, lead.unnest);
            let lead_has_marker = arm_has_marker(arm.cast()) != 0;
            for b_ptr in sift_pg_base::pg::ast::list_iter_ptr::<CSiftAggFuseArm>(arms_list.cast()) {
                if b_ptr == arm {
                    continue;
                }
                let b = &*b_ptr;
                let b_rs = fuse_arm_to_rs(b, 2);
                if b.started
                    || b.detached
                    || !sift_rs_fuse_arms_may_fuse(&lead_rs, &b_rs, cursor_exec)
                    || lead_has_marker
                    || arm_has_marker(b_ptr.cast()) != 0
                {
                    continue;
                }
                let b = &*b_ptr;
                let eq_ok = planner::pg_try(|| {
                    sift_pg_base::pg::server::equal(b.jsonqual.cast(), jsonqual.cast())
                })?;
                let route_ok = {
                    let route = |plan: *const sift_pg_agg_abi::agg::CSiftAggSpec| {
                        plan.as_ref().map_or(ptr::null(), |plan| plan.route)
                    };
                    let (lr, br) = (route(spec.cast()), route(b.spec.cast()));
                    sift_agg_scope_route_same(lr.cast(), br.cast())
                };
                if !route_ok || !eq_ok {
                    continue;
                }
                let different = b.scan_sig != scan_sig;
                let mut merged_keys = None;
                let mut merged_time = None;
                if different && !unnest {
                    if shared_keys_only {
                        continue;
                    }
                    let mut ok = 0;
                    planner::call_host(|e| {
                        planner::sift_pg_plan_may_union(arm.cast(), b_ptr.cast(), &raw mut ok, e)
                    })?;
                    if ok == 0 {
                        continue;
                    }
                    let cohort = &*c;
                    let b = &*b_ptr;
                    let (Some(uk), Some(ut)) = (
                        fuse_union_keys_rs(&cohort.union_keys, &b.key_set),
                        fuse_union_time_rs(&cohort.union_time, &b.time_win),
                    ) else {
                        continue;
                    };
                    merged_keys = Some(uk);
                    merged_time = Some(ut);
                }
                let arms = sift_pg_base::guard::opt_slice_mut(cohort_arms_ptr(c), nlist);
                let cohort = &mut *c;
                arms[cohort.narms as usize] = b_ptr;
                cohort.narms += 1;
                let same_now = cohort.same_keys;
                if !unnest && (!same_now || different) {
                    let ga_ok = planner::pg_try(|| {
                        crate::plan::pb::exports::join::sift_agg_fuse_gates_fit(c.cast())
                    })?;
                    if !ga_ok {
                        (&mut *c).narms -= 1;
                        continue;
                    }
                }
                let c = &mut *c;
                if let (Some(uk), Some(ut)) = (merged_keys, merged_time) {
                    c.union_keys = uk;
                    c.union_time = ut;
                }
                c.same_keys &= !different;
            }
            (&mut *arm).started = true;
            let narms = (&*c).narms;
            if narms == 1 {
                sift_host_free(c);
                return Ok(());
            }
            let c2 = sift_pg_base::pg::repalloc_checked(
                c.cast(),
                hdr_off + (narms as usize) * size_of::<*mut CSiftAggFuseArm>(),
            )?
            .cast::<CSiftAggFuseCohort>();
            {
                let ap = cohort_arms_ptr(c2);
                for &a_p in sift_pg_base::guard::opt_slice(ap, narms.max(0) as usize) {
                    let member = &mut *a_p;
                    member.started = true;
                    member.cohort = c2;
                }
            }
            out = c2;
            Ok(())
        });
        out
    }
}
pub unsafe extern "C" fn sift_agg_fuse_keep(
    c: *mut CSiftAggFuseCohort,
    mut keep: *const c_void,
) -> bool {
    if has_many_members(keep.cast()) == 0 {
        keep = ptr::null();
    }
    unsafe {
        let narms = (&*c).narms;
        let arms = sift_pg_base::guard::opt_slice_mut(cohort_arms_ptr(c), narms as usize);
        let mut n = 0usize;
        for i in 0..arms.len() {
            if bms_member(keep.cast(), i as i32) {
                arms[n] = arms[i];
                n += 1;
            } else {
                let arm = &mut *arms[i];
                arm.cohort = ptr::null_mut();
                arm.detached = true;
            }
        }
        if n == 0 {
            sift_host_free(c);
            false
        } else {
            (&mut *c).narms = n as i32;
            true
        }
    }
}
pub unsafe fn sift_agg_fuse_detach(arm: *mut CSiftAggFuseArm) {
    unsafe {
        let arm = &mut *arm;
        if !arm.started {
            arm.detached = true;
        }
    }
}
pub fn explain_text(
    lbl: &'static core::ffi::CStr,
    val: *const c_char,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    planner::pg_try(|| unsafe {
        sift_pg_base::pg::server::ExplainPropertyText(lbl.as_ptr(), val, es)
    })
}
pub fn explain_int(
    lbl: &'static core::ffi::CStr,
    val: i64,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    planner::pg_try(|| unsafe {
        sift_pg_base::pg::server::ExplainPropertyInteger(lbl.as_ptr(), ptr::null(), val, es)
    })
}
pub fn explain_uint(
    lbl: &'static core::ffi::CStr,
    val: u64,
    es: *mut sift_abi::PgExplainState,
) -> Result<(), SiftError> {
    planner::pg_try(|| unsafe {
        sift_pg_base::pg::server::ExplainPropertyUInteger(lbl.as_ptr(), ptr::null(), val, es)
    })
}
pub unsafe extern "C" fn sift_agg_fuse_explain(
    arm: *const CSiftAggFuseArm,
    es: *mut sift_abi::PgExplainState,
) {
    unsafe {
        let c = (&*arm).cohort;
        if c.is_null() {
            return;
        }
        crate::plan::bridge::support::pg_call(|| {
            let cohort = &*c;
            let (narms, is_lead, same_keys, vetted) = (
                i64::from(cohort.narms),
                *cohort_arms_ptr(c) == arm.cast_mut(),
                cohort.same_keys,
                cohort.rows_shared_vetted as i64,
            );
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
}
pub unsafe extern "C" fn sift_agg_fuse_dispatch(
    c: *mut CSiftAggFuseCohort,
    ops: *const c_void,
    ctx: *mut c_void,
    live: *const u64,
    n_live: u16,
) -> c_int {
    if n_live == 0 {
        unsafe { (&mut *c).granules_pruned += 1 };
        return 0;
    }
    let mut consumed = 0;
    crate::plan::bridge::support::pg_call(|| {
        let narms = unsafe {
            let c = &mut *c;
            c.granules_scanned += 1;
            c.rows_shared_vetted += u64::from(n_live);
            c.narms
        };
        let mut mask = [0u64; SIFT_VEC_WORDS];
        for i in 0..narms {
            let mut n_u64 = 0;
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_arm_mask(
                    ops as *mut sift_abi::PgNode,
                    ctx.cast(),
                    live as *mut sift_abi::PgNode,
                    mask.as_mut_ptr().cast(),
                    i64::from(i),
                    &raw mut n_u64,
                    e,
                )
            })?;
            let n = n_u64 as u16;
            if n == 0 {
                continue;
            }
            planner::call_host(|e| unsafe {
                planner::sift_pg_plan_consume(
                    ops as *mut sift_abi::PgNode,
                    ctx.cast(),
                    mask.as_mut_ptr().cast(),
                    i64::from(i),
                    u64::from(n),
                    e,
                )
            })?;
            consumed += 1;
        }
        Ok(())
    });
    consumed
}
pub use crate::plan::fuse::show::*;
pub fn fuse_find_reg(estate: *mut sift_abi::PgExecutorState) -> Option<*mut CSiftAggFuseReg> {
    FUSE_REGS.with(|r| {
        r.borrow()
            .iter()
            .find(|(e, _)| *e == estate.cast())
            .map(|(_, reg)| *reg)
    })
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
        snap_id: (a.snap.cast_mut()) as usize as u64,
        raise_mask: u64::from(a.raise_mask),
        route_sig: 0,
        jsonqual_sig: 0,
    }
}
