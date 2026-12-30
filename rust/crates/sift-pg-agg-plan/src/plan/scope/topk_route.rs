use crate::plan::abi::scope::CScopePlan;
use crate::plan::consts::AGG_REFUSE_SCOPE;
use crate::plan::pb::refuse;
use crate::plan::scope::keys_cube::keys::{
    key_bound, key_filter, pairs_col, route_find, route_match_query,
};
use crate::plan::scope::match_driver::{sift_agg_scope_matches, sift_agg_scope_pairs_ok};
use crate::plan::scope::periods::cover::semi_ok;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    list_len, list_nth, pg_alloc_typed, pg_free, rel_at, scope_pg_call,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{
    fact_attno, plan_int_keys_expr, plan_route_fact_ok, plan_topk_emit, plan_topk_pair_ok,
    plan_topk_precheck, plan_topk_step,
};
use crate::plan::scope::refusals::sift_rs_scope_plan_topk_why;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_scope_plan::plan_core::{is_int_oid, topk_refusal_why};
use sift_scope_plan::scope_drivers::{ScopeTopkHost, drive_topk_paths};
struct DirectTopkHost {
    scope: *const sift_abi::PgNode,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut sift_abi::PgNode,
    rtis: Vec<i32>,
    brels: *mut sift_abi::PgNode,
    target: *mut sift_abi::PgNode,
    plan: *mut CScopePlan,
    why: *const c_char,
}
impl DirectTopkHost {
    fn plan(&self) -> &CScopePlan {
        unsafe { &*self.plan }
    }
    fn plan_mut(&mut self) -> &mut CScopePlan {
        unsafe { &mut *self.plan }
    }
}
impl ScopeTopkHost for DirectTopkHost {
    fn topk_precheck(&mut self) -> (bool, i32, i32, i32) {
        match plan_topk_precheck(self.root, self.input_rel.cast()) {
            Ok(Some((rtis, brels, target, lim, off))) => {
                let nr = rtis.len() as i32;
                self.rtis = rtis;
                self.brels = brels;
                self.target = target;
                (true, nr, lim, off)
            }
            _ => (false, 0, 0, 0),
        }
    }
    fn setup_pair(&mut self, fi: i32, pi: i32, nr: i32) -> bool {
        let p: *mut CScopePlan = if self.plan.is_null() {
            let Ok(fresh) = pg_alloc_typed::<CScopePlan>(1, true) else {
                return false;
            };
            self.plan = fresh;
            fresh
        } else {
            unsafe { *self.plan = sift_pg_base::zero::FromZeros::new_zeroed() };
            self.plan
        };
        let Ok(fact) = rel_at(self.root.cast(), self.rtis[fi as usize]) else {
            return false;
        };
        let Ok(pairs) = rel_at(self.root.cast(), self.rtis[pi as usize]) else {
            return false;
        };
        unsafe {
            let pl = &mut *p;
            pl.scope = self.scope.cast();
            pl.root = self.root;
            pl.fact = fact.cast();
            pl.pairs = pairs.cast();
        }
        plan_topk_pair_ok(p, self.brels, self.target, nr).unwrap_or(false)
    }
    fn n_fact_indexes(&self) -> i32 {
        let fact = self.plan().fact;
        scope_pg::relation_size(fact.cast())
            .and_then(|r| list_len(r[2]))
            .unwrap_or(0)
    }
    fn clear_table_opfamily(&mut self) {
        self.plan_mut().table_opfamily = ptr::null();
    }
    fn try_fact_index_cand(&mut self, idx: i32) -> bool {
        let fact = self.plan().fact;
        scope_pg::relation_size(fact.cast())
            .and_then(|r| list_nth(r[2], idx))
            .and_then(|ix| {
                Ok(crate::plan::host::scope::summary::scope_candidate(
                    self.plan.cast(),
                    fact.cast(),
                    crate::pg::node_ptr(ix),
                )? != 0)
            })
            .unwrap_or(false)
    }
    fn open_scope(&mut self) {
        let _ = crate::plan::pb::scope::scope_open_rs(self.plan.cast());
    }
    fn close_scope(&mut self) {
        let _ = crate::plan::host::scope::summary::scope_close(self.plan.cast());
    }
    fn reset_topk_spec(&mut self, ord: i32) {
        unsafe {
            reset_plan_spec(self.plan, ord);
            let plan = &mut *self.plan;
            plan.spec.topk = true;
            plan.fact_tlist = ptr::null_mut();
        }
    }
    fn match_and_key_bound(&mut self, ord: i32) -> bool {
        (unsafe { sift_agg_scope_matches(self.plan, ord) })
            && key_filter(self.plan).unwrap_or(false)
            && key_bound(self.plan).unwrap_or(false)
    }
    fn set_why_if_unset(&mut self, why: &'static str) {
        let code = (0..6u8).find(|&c| topk_refusal_why(c) == why).unwrap_or(5);
        let plan = self.plan_mut();
        if plan.why.is_null() {
            plan.why = sift_rs_scope_plan_topk_why(code);
        }
    }
    fn finish_compile_topk(&mut self, ok: bool, limit: i32, offset: i32) {
        let plan = self.plan_mut();
        plan.spec.topk = ok;
        plan.spec.limit = limit;
        plan.spec.offset = offset;
        plan.spec.ncols = plan.scan_spec.nkeys;
    }
    fn capture_why(&mut self) {
        if self.why.is_null() {
            self.why = self.plan().why;
        }
    }
    fn refuse_why(&mut self) {
        if !self.why.is_null() {
            refuse::arm_refused_cstr_rs("scope", AGG_REFUSE_SCOPE, self.why, false);
        }
    }
    fn scope_count(&self) -> i32 {
        crate::plan::host::scope::summary::scope_count(self.plan.cast()).map_or(0, |r| r as i32)
    }
    fn try_table_usable(&mut self) -> bool {
        crate::plan::pb::scope::scope_table_usable_rs(self.plan.cast()).unwrap_or(false)
    }
    fn check_step(&mut self, step: u8) -> bool {
        plan_topk_step(self.plan, self.target, step).unwrap_or(false)
    }
    fn semi_ok(&mut self) -> bool {
        semi_ok(self.plan).unwrap_or(false)
    }
    fn emit_topk_path(&mut self) -> bool {
        plan_topk_emit(self.plan, self.root, self.out, self.target.cast()).unwrap_or(false)
    }
}
impl Drop for DirectTopkHost {
    fn drop(&mut self) {
        if !self.plan.is_null() {
            let _ = pg_free(self.plan.cast());
        }
    }
}
pub unsafe fn sift_agg_scope_topk_paths(
    scope: *const sift_abi::handles::SiftScopeOps,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    unsafe {
        scope_pg_call((), || {
            let mut host = DirectTopkHost {
                scope: scope.cast(),
                root,
                input_rel,
                out: output_rel.cast(),
                rtis: Vec::new(),
                brels: ptr::null_mut(),
                target: ptr::null_mut(),
                plan: ptr::null_mut(),
                why: ptr::null(),
            };
            drive_topk_paths(&mut host);
            Ok(())
        });
    }
}
#[repr(C)]
struct KeyRouteArg {
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    keys: *mut *mut c_void,
}
unsafe extern "C" fn key_route_match_cb(p: *mut CScopePlan, arg: *mut c_void) -> bool {
    unsafe {
        let mut ok = false;
        let _: Result<(), sift_host::SiftError> = sift_pg_base::ffi_catch_or!(
            Ok(()),
            (|| {
                let k = &*arg.cast::<KeyRouteArg>();
                let _ = crate::plan::pb::scope::scope_open_rs(p.cast());
                let count = crate::plan::host::scope::summary::scope_count(p.cast())? as i32;
                for o in 0..count {
                    if ok {
                        break;
                    }
                    reset_plan_spec(p, o);
                    let pl = &*p;
                    let direct = sift_agg_scope_matches(p, o)
                        && is_int_oid(pl.spec.key_type)
                        && fact_attno(p, pl.layout.member_col)? == k.fact_att
                        && pairs_col(p, k.pairs_att)? == pl.leg.member
                        && key_filter(p)?
                        && pl.spec.key_given
                        && plan_int_keys_expr(pl.key_expr.cast())?;
                    if direct {
                        *k.ord = o;
                        *k.keys = (*p).key_expr.cast();
                        ok = true;
                    } else if !pl.pairs_raw.is_null()
                        && route_match_query(p, o, k.fact_att, k.pairs_att, k.keys.cast())?
                    {
                        *k.ord = o;
                        ok = true;
                    }
                }
                let _ = crate::plan::host::scope::summary::scope_close(p.cast())?;
                Ok(())
            })()
        );
        ok
    }
}
#[derive(Debug)]
pub struct SiftAggScopeRouteKeyArgs {
    pub scope: *const sift_abi::handles::SiftScopeOps,
    pub root: *mut sift_abi::HostPlannerInfo,
    pub fact: *mut sift_abi::HostRelOptInfo,
    pub pairs: *mut sift_abi::HostRelOptInfo,
    pub ix: *mut sift_abi::HostIndexOptInfo,
    pub fact_att: i16,
    pub pairs_att: i16,
    pub ord: *mut c_int,
    pub keys: *mut *mut sift_abi::handles::Expr,
    pub summary: *mut u32,
}
pub unsafe fn sift_agg_scope_route_key(
    SiftAggScopeRouteKeyArgs {
        scope,
        root,
        fact,
        pairs,
        ix,
        fact_att,
        pairs_att,
        ord,
        keys,
        summary,
    }: SiftAggScopeRouteKeyArgs,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if !plan_route_fact_ok(root, fact.cast())? {
                return Ok(false);
            }
            let p = pg_alloc_typed::<CScopePlan>(1, true)?;
            let _sz = size_of::<CScopePlan>();
            let pl = &mut *p;
            pl.scope = scope.cast();
            pl.root = root;
            pl.fact = fact.cast();
            pl.pairs = pairs.cast();
            pl.index = ix.cast();
            pl.route = true;
            let ok = if sift_agg_scope_pairs_ok(p) {
                let mut k = KeyRouteArg {
                    fact_att,
                    pairs_att,
                    ord,
                    keys: keys.cast(),
                };
                route_find(
                    p,
                    ix.cast(),
                    fact_att,
                    summary,
                    key_route_match_cb,
                    (&raw mut k).cast(),
                )?
            } else {
                false
            };
            pg_free(p.cast())?;
            Ok(ok)
        })
    }
}
