//! Rust scope pairs-matching driver backed by `#![forbid(unsafe_code)]`
//! `sift_scope_plan::{match_core, scope_drivers}` and `scope_match_rt`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_scope_plan::match_core::{
    check_union_arms_why, check_union_header_why, decide_union_arms,
};
use sift_scope_plan::scope_drivers::{ScopeMatchHost, drive_scope_matches};

use crate::agg::plan::abi::scope::{CScopePlan, CSiftScopeLeg, CSiftScopeOpsPrefix};
use crate::agg::plan::scope::matching::pairs::{
    joined_by_member, match_covers, match_folded_semi_target, match_is_semi_or_written,
    match_left_paths, match_pairs_joined_flags, match_pairs_ok_eval, match_pairs_table_oid,
    match_planned, match_refuse_flags, match_set_join_why,
};
use crate::agg::plan::scope::matching::{
    match_union_build_one_path, match_union_eval_arms, match_union_inspect,
};
use crate::agg::plan::scope::periods::cover::{
    attach_cover_semi, match_mat_cte, nested_arm, reads_rel,
};
use crate::agg::plan::scope::pg_leaf::{bms_next, cat, expr_eq, list_len, p2u, pg, rel_at, u2p};
use crate::agg::plan::scope::plan_path::fact_attno;
use crate::agg::plan::scope::refusals::sift_rs_scope_match_why;
use crate::ffi_guard;

struct DirectMatchHost {
    p: *mut CScopePlan,
    legs: [CSiftScopeLeg; 2],
}

impl ScopeMatchHost for DirectMatchHost {
    fn load_legs_and_reset(&mut self, ord: i32) -> (i32, bool, bool) {
        unsafe {
            let pl = &mut *self.p;
            let owner = if pl.summary.is_null() {
                pl.irel
            } else {
                pl.summary
            };
            let nlegs = crate::agg::plan::pb::core_bridge::scope_legs_rs(
                owner,
                ord,
                self.legs.as_mut_ptr().cast(),
            )
            .unwrap_or(0);
            pl.once = pl.written_once;
            pl.pairs_member_att = 0;
            pl.member_cover_path = ptr::null_mut();
            pl.spec.has_member_rel = false;
            pl.spec.has_cover_probe = false;
            (nlegs, !pl.pairs_raw.is_null(), pl.written_once)
        }
    }

    fn try_match_raw(&mut self, nlegs: i32) {
        unsafe {
            let pl = &mut *self.p;
            pl.pairs_query = if nlegs == 2 {
                match_planned(self.p, self.legs.as_ptr()).unwrap_or(ptr::null_mut())
            } else {
                ptr::null_mut()
            };
            if pl.pairs_query.is_null() {
                let _ = match_mat_cte(self.p, self.legs.as_ptr(), nlegs, &mut pl.pairs_query);
            }
        }
    }

    fn shape_inputs(&self) -> (bool, bool, bool, bool, i32) {
        unsafe {
            let pl = &*self.p;
            let pairs_tbl = match_pairs_table_oid(self.p).unwrap_or(0);
            let raw_len = if pl.pairs_raw.is_null() {
                0
            } else {
                pg(8, p2u(pl.pairs_raw), 0, 0)
                    .and_then(|r| list_len(r[3]))
                    .unwrap_or(0)
            };
            (
                !pl.pairs_query.is_null(),
                pl.spec.has_member_rel,
                self.legs[0].rel == pairs_tbl,
                pl.outer,
                raw_len,
            )
        }
    }

    fn set_once(&mut self, once: bool) {
        unsafe { (*self.p).once = once };
    }

    fn set_outer_refusal(&mut self) {
        unsafe {
            if (*self.p).why.is_null() {
                (*self.p).why = sift_rs_scope_match_why(6);
            }
        }
    }

    fn refuse_form_inputs(&self) -> (bool, bool, bool) {
        let rel = self.legs[0].rel;
        let (rel_eq, only_bad) = match_refuse_flags(self.p, rel).unwrap_or((false, false));
        let raw = unsafe { (*self.p).pairs_raw };
        let reads = !raw.is_null() && reads_rel(raw, rel).unwrap_or(false);
        (rel_eq, only_bad, reads)
    }

    fn set_refuse_form(&mut self, code: u8) {
        unsafe {
            if !(*self.p).why.is_null() {
                return;
            }
            if code == 1 {
                (*self.p).why = sift_rs_scope_match_why(4);
            } else if code == 2 {
                (*self.p).why = sift_rs_scope_match_why(5);
            } else if code == 3 {
                (*self.p).why = u2p(cat(5, 0, 9, 3, &[]).map_or(0, |r| r[0]));
            }
        }
    }

    fn check_layout_and_key_codes(&mut self, ord: i32) -> bool {
        unsafe {
            let pl = &mut *self.p;
            let owner = if pl.summary.is_null() {
                pl.irel
            } else {
                pl.summary
            };
            if cat(5, p2u(owner), 18, 4, &[ord as u64]).map_or(true, |r| r[0] != 0) {
                return false;
            }
            let ops = &*pl.scope.cast::<CSiftScopeOpsPrefix>();
            let lay_ok = if !pl.summary.is_null() {
                ops.derived_layout
                    .is_some_and(|f| f(pl.irel, pl.summary, &mut pl.layout))
            } else {
                ops.layout.is_some_and(|f| f(pl.irel, ord, &mut pl.layout))
            };
            if !lay_ok {
                return false;
            }
            pl.spec.summary_gen = pl.layout.summary_gen;
            pl.leg = self.legs[0];
            pl.spec.key_type = cat(3, u64::from(pl.leg.rel), 2, 1, &[pl.leg.key as u64])
                .map_or(0, |r| r[0] as u32);
            ops.key_codes
                .is_some_and(|f| f(pl.spec.key_type, pl.spec.key_type))
        }
    }

    fn check_joined_and_cover(&mut self) -> bool {
        let mc = unsafe { (*self.p).layout.member_col };
        let Ok(fk) = fact_attno(self.p, mc) else {
            return false;
        };
        joined_by_member(self.p, fk).unwrap_or(false) && attach_cover_semi(self.p).unwrap_or(false)
    }

    fn set_join_mismatch_why(&mut self) {
        let mc = unsafe { (*self.p).layout.member_col };
        if let Ok(fk) = fact_attno(self.p, mc) {
            let _ = match_set_join_why(self.p, fk);
        }
    }
}

/// Runs scope pairs matching on `p` for scope ordinal `ord`.
///
/// # Safety
/// `p` must be a valid writable `CScopePlan`.
pub(crate) unsafe fn sift_agg_scope_matches(p: *mut CScopePlan, ord: c_int) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        let legs: [CSiftScopeLeg; 2] = unsafe { MaybeUninit::zeroed().assume_init() };
        let mut host = DirectMatchHost { p, legs };
        ok = drive_scope_matches(&mut host, ord);
        Ok(())
    });
    ok
}

pub(crate) unsafe fn sift_agg_scope_rel_is_semi(root: *mut c_void, rti: u32) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        ok = match_is_semi_or_written(p2u(root), rti)?;
        Ok(())
    });
    ok
}

pub(crate) unsafe fn sift_agg_scope_folded_semi(root: *mut c_void, rels: *mut c_void) -> u32 {
    let mut found = 0u32;
    let _ = ffi_guard!(ptr::null_mut(), {
        let (semi, m) = match_folded_semi_target(p2u(root), p2u(rels))?;
        if semi == 0 {
            return Ok(());
        }
        let mut g = bms_next(p2u(rels), -1)?;
        while g >= 0 {
            if g != m {
                let grel = rel_at(p2u(root), g)?;
                if grel != 0 && match_covers(p2u(root), semi, grel)? {
                    found = m as u32;
                    break;
                }
            }
            g = bms_next(p2u(rels), g)?;
        }
        Ok(())
    });
    found
}

fn match_why_cstr(s: &'static str) -> *const c_char {
    use sift_scope_plan::match_core::*;
    match s {
        x if x == WHY_COLUMNS => sift_rs_scope_match_why(0),
        x if x == WHY_JOIN => sift_rs_scope_match_why(1),
        x if x == WHY_NOT_PLAIN_ARM => sift_rs_scope_match_why(2),
        x if x == WHY_ARM_KEY_TWICE => sift_rs_scope_match_why(3),
        x if x == WHY_NOT_TWO_PATHS => c"the union is not the two paths of a scope: one select reads only the pairs relation, the other its joined relation and the relation that lists the member of each group".as_ptr(),
        x if x == WHY_NOT_UNION_TWO => c"the sub-select is not a union of two selects".as_ptr(),
        x if x == WHY_UNION_ALL_TWICE => c"a join to a UNION ALL of the two paths of the scope counts a member that both paths reach twice: the pairs are the distinct rows of a UNION".as_ptr(),
        x if x == WHY_ARM_NO_KEY => c"an arm of the union does not bind the scope key".as_ptr(),
        x if x == WHY_ARMS_DIFF_KEYS => c"the arms of the union bind different keys".as_ptr(),
        _ => c"the scope key is not bound by an equality or an IN list of constants or parameters".as_ptr(),
    }
}

pub(crate) unsafe fn sift_agg_scope_match_two_paths(
    q: *const c_void,
    legs: *const CSiftScopeLeg,
    once: bool,
    why: *mut *const c_char,
) -> *mut c_void {
    let mut res = ptr::null_mut();
    let _ = ffi_guard!(ptr::null_mut(), {
        if let Some(wslot) = unsafe { why.as_mut() } {
            *wslot = ptr::null();
        }
        let legs_arr = unsafe { [*legs, *legs.add(1)] };
        if pg(8, p2u(q), 0, 1)?[0] == 0 {
            res = u2p(match_left_paths(p2u(q), &legs_arr)?);
            return Ok(());
        }
        let (ok_u, both_rt, no_ex, is_all, mut arm_ctx, pa, pb, af, bf, a2, b2) =
            match_union_inspect(p2u(q), &legs_arr)?;
        if let Some(w) = check_union_header_why(ok_u, both_rt, no_ex, is_all, once) {
            if let Some(wslot) = unsafe { why.as_mut() } {
                *wslot = match_why_cstr(w);
            }
            return Ok(());
        }
        let dec = decide_union_arms(pa, pb, af, bf, a2, b2);
        if !dec.ok {
            if let Some(wslot) = unsafe { why.as_mut() } {
                *wslot = dec.why.map_or(ptr::null(), match_why_cstr);
            }
            return Ok(());
        }
        let (mut ra, mut rb, mut ka, mut kb, mut bq, mut w_eval) =
            (0u8, 0u8, 0u64, 0u64, 0u64, ptr::null());
        if !match_union_eval_arms(
            &mut arm_ctx,
            &legs_arr,
            dec.swapped,
            dec.nested,
            &mut ra,
            &mut rb,
            &mut ka,
            &mut kb,
            &mut bq,
            &mut w_eval,
        )? {
            if let Some(wslot) = unsafe { why.as_mut() } {
                *wslot = w_eval;
            }
            return Ok(());
        }
        if dec.nested {
            let mut kb_ptr: *mut c_void = ptr::null_mut();
            let mut nw: *const c_char = ptr::null();
            if !nested_arm(u2p(bq), &legs_arr[1], &mut kb_ptr, &mut nw)? {
                if let Some(wslot) = unsafe { why.as_mut() } {
                    *wslot = sift_rs_scope_match_why(2);
                }
                return Ok(());
            }
            kb = p2u(kb_ptr);
            rb = 1;
        }
        let keq = ka != 0 && kb != 0 && expr_eq(ka, kb)?;
        if let Some(w) = check_union_arms_why(ra, rb, ka != 0, kb != 0, keq) {
            if let Some(wslot) = unsafe { why.as_mut() } {
                *wslot = match_why_cstr(w);
            }
            return Ok(());
        }
        res = u2p(match_union_build_one_path(&arm_ctx, &legs_arr)?);
        Ok(())
    });
    res
}

pub(crate) unsafe fn sift_agg_scope_pairs_joined(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let (has_semi, has_outer, written) = match_pairs_joined_flags(p)?;
        plan.semi = has_semi;
        plan.written_once = has_semi || written;
        plan.once = plan.written_once;
        plan.outer = has_outer;
        ok = true;
        Ok(())
    });
    ok
}

pub(crate) unsafe fn sift_agg_scope_pairs_ok(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _ = ffi_guard!(ptr::null_mut(), {
        let Some(plan) = (unsafe { p.as_mut() }) else {
            return Ok(());
        };
        let Some((plain, pq, pr)) = match_pairs_ok_eval(p)? else {
            return Ok(());
        };
        if plain {
            ok = true;
            return Ok(());
        }
        plan.pairs_query = u2p(pq);
        plan.pairs_raw = u2p(pr);
        ok = pq != 0 || pr != 0;
        Ok(())
    });
    ok
}
