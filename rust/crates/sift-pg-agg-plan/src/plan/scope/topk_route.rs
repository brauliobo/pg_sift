//! Direct C-ABI driver exports for Top-N ring planning and key-route matching,
//! backed by `#![forbid(unsafe_code)]` `sift_scope_plan::{plan_core, scope_drivers}`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use crate::plan::abi::scope::CScopePlan;
use crate::plan::scope::keys_cube::keys::{
    key_bound, key_filter, pairs_col, route_find, route_match_query,
};
use crate::plan::scope::match_driver::{sift_agg_scope_matches, sift_agg_scope_pairs_ok};
use crate::plan::scope::periods::cover::semi_ok;
use crate::plan::scope::pg_leaf::{
    cat, list_len, list_nth, p2u, pg, pg_alloc_typed, pg_free, rel_at, scope_pg_call, u2p,
};
use crate::plan::scope::plan_driver::reset_plan_spec;
use crate::plan::scope::plan_path::{
    fact_attno, plan_int_keys_expr, plan_route_fact_ok, plan_topk_emit, plan_topk_pair_ok,
    plan_topk_precheck, plan_topk_step,
};
use crate::plan::scope::refusals::sift_rs_scope_plan_topk_why;
use sift_scope_plan::plan_core::{is_int_oid, topk_refusal_why};
use sift_scope_plan::scope_drivers::{ScopeTopkHost, drive_topk_paths};

use crate::plan::consts::AGG_REFUSE_SCOPE;

struct DirectTopkHost {
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    out: *mut c_void,
    rtis: Vec<i32>,
    brels: u64,
    target: u64,
    plan: *mut CScopePlan,
    why: *const c_char,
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
            unsafe { ptr::write_bytes(self.plan, 0, 1) };
            self.plan
        };
        let Ok(fact) = rel_at(p2u(self.root), self.rtis[fi as usize]) else {
            return false;
        };
        let Ok(pairs) = rel_at(p2u(self.root), self.rtis[pi as usize]) else {
            return false;
        };
        // SAFETY: `p` is valid writable `CScopePlan`.
        unsafe {
            let pl = &mut *p;
            pl.scope = self.scope;
            pl.root = self.root;
            pl.fact = u2p(fact);
            pl.pairs = u2p(pairs);
        }
        plan_topk_pair_ok(p, self.brels, self.target, nr).unwrap_or(false)
    }

    fn n_fact_indexes(&self) -> i32 {
        let fact = unsafe { (*self.plan).fact };
        pg(10, p2u(fact), 0, 4)
            .and_then(|r| list_len(r[2]))
            .unwrap_or(0)
    }

    fn try_table_usable(&mut self) -> bool {
        crate::plan::pb::scope::scope_table_usable_rs(self.plan.cast()).unwrap_or(false)
    }

    fn clear_table_opfamily(&mut self) {
        unsafe { (*self.plan).table_opfamily = ptr::null() };
    }

    fn try_fact_index_cand(&mut self, idx: i32) -> bool {
        let fact = unsafe { (*self.plan).fact };
        pg(10, p2u(fact), 0, 4)
            .and_then(|r| list_nth(r[2], idx))
            .and_then(|ix| Ok(cat(5, p2u(self.plan), 0, 3, &[p2u(fact), ix])?[0] != 0))
            .unwrap_or(false)
    }

    fn open_scope(&mut self) {
        let _ = crate::plan::pb::scope::scope_open_rs(self.plan.cast());
    }

    fn scope_count(&self) -> i32 {
        cat(5, p2u(self.plan), 2, 3, &[]).map_or(0, |r| r[0] as i32)
    }

    fn close_scope(&mut self) {
        let _ = cat(5, p2u(self.plan), 1, 4, &[]);
    }

    fn reset_topk_spec(&mut self, ord: i32) {
        unsafe {
            reset_plan_spec(self.plan, ord);
            (*self.plan).spec.topk = true;
            (*self.plan).fact_tlist = ptr::null_mut();
        }
    }

    fn match_and_key_bound(&mut self, ord: i32) -> bool {
        (unsafe { sift_agg_scope_matches(self.plan, ord) })
            && key_filter(self.plan).unwrap_or(false)
            && key_bound(self.plan).unwrap_or(false)
    }

    fn check_step(&mut self, step: u8) -> bool {
        plan_topk_step(self.plan, self.target, step).unwrap_or(false)
    }

    fn semi_ok(&mut self) -> bool {
        semi_ok(self.plan).unwrap_or(false)
    }

    fn set_why_if_unset(&mut self, why: &'static str) {
        let code = (0..6u8).find(|&c| topk_refusal_why(c) == why).unwrap_or(5);
        unsafe {
            if (*self.plan).why.is_null() {
                (*self.plan).why = sift_rs_scope_plan_topk_why(code);
            }
        }
    }

    fn finish_compile_topk(&mut self, ok: bool, limit: i32, offset: i32) {
        unsafe {
            (*self.plan).spec.topk = ok;
            (*self.plan).spec.limit = limit;
            (*self.plan).spec.offset = offset;
            (*self.plan).spec.ncols = (*self.plan).scan_spec.nkeys;
        }
    }

    fn emit_topk_path(&mut self) -> bool {
        plan_topk_emit(self.plan, self.root, self.out, u2p(self.target)).unwrap_or(false)
    }

    fn capture_why(&mut self) {
        if self.why.is_null() {
            self.why = unsafe { (*self.plan).why };
        }
    }

    fn refuse_why(&mut self) {
        if !self.why.is_null() {
            crate::plan::pb::refuse::arm_refused_cstr_rs(
                "scope",
                AGG_REFUSE_SCOPE,
                self.why,
                false,
            );
        }
    }
}

impl Drop for DirectTopkHost {
    fn drop(&mut self) {
        if !self.plan.is_null() {
            let _ = pg_free(p2u(self.plan));
        }
    }
}

/// Direct C-ABI export of `sift_agg_scope_topk_paths` (`src/agg/scope/ffi.h`).
///
/// # Safety
/// All pointers must be valid PG planner pointers.
pub unsafe extern "C" fn sift_agg_scope_topk_paths(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    input_rel: *mut sift_abi::HostRelOptInfo,
    output_rel: *mut sift_abi::HostRelOptInfo,
) {
    unsafe {
        scope_pg_call((), || {
            let mut host = DirectTopkHost {
                scope,
                root,
                input_rel,
                out: output_rel.cast(),
                rtis: Vec::new(),
                brels: 0,
                target: 0,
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
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = sift_pg_base::ffi_catch_or!(
        Ok(()),
        (|| {
            let k = unsafe { &*arg.cast::<KeyRouteArg>() };
            let _ = crate::plan::pb::scope::scope_open_rs(p.cast());
            let count = cat(5, p2u(p), 2, 3, &[])?[0] as i32;
            for o in 0..count {
                if ok {
                    break;
                }
                unsafe { reset_plan_spec(p, o) };
                let pl = unsafe { &*p };
                let direct = unsafe { sift_agg_scope_matches(p, o) }
                    && is_int_oid(pl.spec.key_type)
                    && fact_attno(p, pl.layout.member_col)? == k.fact_att
                    && pairs_col(p, k.pairs_att)? == pl.leg.member
                    && key_filter(p)?
                    && pl.spec.key_given
                    && plan_int_keys_expr(pl.key_expr)?;
                if direct {
                    unsafe {
                        *k.ord = o;
                        *k.keys = (*p).key_expr;
                    }
                    ok = true;
                } else if !pl.pairs_raw.is_null()
                    && route_match_query(p, o, k.fact_att, k.pairs_att, k.keys)?
                {
                    unsafe { *k.ord = o };
                    ok = true;
                }
            }
            let _ = cat(5, p2u(p), 1, 4, &[])?;
            Ok(())
        })()
    );
    ok
}

/// Direct C-ABI export of `sift_agg_scope_route_key` (`src/agg/scope/ffi.h`).
///
/// # Safety
/// All pointers must be valid PG planner pointers.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_agg_scope_route_key(
    scope: *const c_void,
    root: *mut sift_abi::HostPlannerInfo,
    fact: *mut c_void,
    pairs: *mut c_void,
    ix: *mut c_void,
    fact_att: i16,
    pairs_att: i16,
    ord: *mut c_int,
    keys: *mut *mut c_void,
    summary: *mut u32,
) -> bool {
    unsafe {
        scope_pg_call(false, || {
            if !plan_route_fact_ok(root, fact)? {
                return Ok(false);
            }
            let p = pg_alloc_typed::<CScopePlan>(1, true)?;
            let _sz = size_of::<CScopePlan>();
            let pl = &mut *p;
            pl.scope = scope;
            pl.root = root;
            pl.fact = fact;
            pl.pairs = pairs;
            pl.index = ix.cast();
            pl.route = true;
            let ok = if sift_agg_scope_pairs_ok(p) {
                let mut k = KeyRouteArg {
                    fact_att,
                    pairs_att,
                    ord,
                    keys,
                };
                route_find(
                    p,
                    ix,
                    fact_att,
                    summary,
                    key_route_match_cb,
                    (&raw mut k).cast(),
                )?
            } else {
                false
            };
            pg_free(p2u(p))?;
            Ok(ok)
        })
    }
}
