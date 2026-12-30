use crate::guard::opt_slice_mut;
use crate::plan::abi::scope::{
    CScopeLookupJoin, CScopeLookupKey, CScopeLookupRel, CScopePlan, CSiftScopeLeg,
    CSiftScopeOpsPrefix, SCOPE_LOOKUP_MAX_KEYS_C,
};
use crate::plan::scope::matching::pairs::{
    joined_by_member, match_covers, match_folded_semi_target, match_is_semi_or_written,
    match_left_paths, match_pairs_joined_flags, match_pairs_ok_eval, match_pairs_table_oid,
    match_planned, match_refuse_flags, match_set_join_why,
};
use crate::plan::scope::matching::{
    match_union_build_one_path, match_union_eval_arms, match_union_inspect,
};
use crate::plan::scope::periods::cover::{attach_cover_semi, match_mat_cte, nested_arm, reads_rel};
use crate::plan::scope::periods::is_int_type;
use crate::plan::scope::pg as scope_pg;
use crate::plan::scope::pg_leaf::{
    bms_is_member, expr_eq, list_len, pg_alloc_typed, rel_at, strip_relabel,
};
use crate::plan::scope::plan_path::fact_attno;
use crate::plan::scope::refusals::sift_rs_scope_match_why;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_scope_plan::match_core::{
    check_union_arms_why, check_union_header_why, decide_union_arms,
};
use sift_scope_plan::scope_drivers::{ScopeMatchHost, drive_scope_matches};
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
            let nlegs = crate::plan::pb::core::scope_legs_rs(
                owner.cast(),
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
                match_planned(self.p, self.legs.as_ptr())
                    .unwrap_or(ptr::null_mut())
                    .cast()
            } else {
                ptr::null_mut()
            };
            if pl.pairs_query.is_null() {
                let _ = match_mat_cte(
                    self.p,
                    self.legs.as_ptr(),
                    nlegs,
                    core::ptr::from_mut(&mut pl.pairs_query).cast(),
                );
            }
        }
    }
    fn shape_inputs(&self) -> (bool, bool, bool, bool, i32) {
        unsafe {
            let pl = &*self.p;
            let pairs_tbl = match_pairs_table_oid(&*self.p).unwrap_or(0);
            let raw_len = if pl.pairs_raw.is_null() {
                0
            } else {
                scope_pg::query_shape(pl.pairs_raw.cast())
                    .and_then(|r| list_len(r[3]))
                    .unwrap_or(0)
            };
            (
                !pl.pairs_query.is_null(),
                pl.spec.has_member_rel || pl.pairs_member_att != 0,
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
        let reads = !raw.is_null() && reads_rel(raw.cast(), rel).unwrap_or(false);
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
                (*self.p).why = crate::plan::host::scope::summary::why_subselect()
                    .map_or(core::ptr::null_mut::<sift_abi::PgNode>(), |r| r.cast())
                    .cast();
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
            if crate::plan::host::scope::summary::spec_pairs_multiset(owner.cast(), ord as u64)
                .map_or(true, |r| r != 0)
            {
                return false;
            }
            let ops = &*pl.scope.cast::<CSiftScopeOpsPrefix>();
            let lay_ok = if !pl.summary.is_null() {
                ops.derived_layout
                    .is_some_and(|f| f(pl.irel.cast(), pl.summary.cast(), &mut pl.layout))
            } else {
                ops.layout
                    .is_some_and(|f| f(pl.irel.cast(), ord, &mut pl.layout))
            };
            if !lay_ok {
                return false;
            }
            pl.spec.summary_gen = pl.layout.summary_gen;
            pl.leg = self.legs[0];
            pl.spec.key_type = crate::plan::scope::pg::cat::tail::attribute_type(
                u64::from(pl.leg.rel),
                pl.leg.key as u64,
            )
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
        if !joined_by_member(self.p, fk).unwrap_or(false)
            || !attach_cover_semi(self.p).unwrap_or(false)
        {
            return false;
        }
        unsafe {
            let pl = &mut *self.p;
            if pl.pairs_member_att != 0 && !pl.spec.has_member_rel {
                return attach_mat_cte_member_lookup(pl, fk).unwrap_or(false);
            }
        }
        true
    }
    fn set_join_mismatch_why(&mut self) {
        let mc = unsafe { (*self.p).layout.member_col };
        if let Ok(fk) = fact_attno(self.p, mc) {
            let _ = match_set_join_why(self.p, fk);
        }
    }
}
fn attach_mat_cte_member_lookup(
    pl: &mut CScopePlan,
    fk: i16,
) -> Result<bool, sift_host::SiftError> {
    if !pl.layout.has_entity_month
        || !pl.layout.has_dsets
        || !pl.leaf.is_null()
        || pl.pairs.is_null()
        || pl.pairs_raw.is_null()
    {
        return Ok(false);
    }
    let pr_id = scope_pg::relation_base(pl.pairs.cast())?.0;
    let ecs = scope_pg::planner_join_info(pl.root.cast())?.0;
    let mut typid = 0u32;
    for ec in crate::plan::scope::pg_leaf::list_ptrs(ecs) {
        let e0 = scope_pg::equivalence(ec, 0)?;
        if !bms_is_member(pr_id as i32, e0[2])? {
            continue;
        }
        let mems = scope_pg::equivalence(ec, 1)?[1];
        for item in crate::plan::scope::pg_leaf::list_ptrs(mems) {
            let em = scope_pg::equivalence(item, 3)?;
            if (em[1] & 3) != 0 {
                continue;
            }
            let (vt, v) = strip_relabel(em[0])?;
            if vt == 1 {
                let v0 = scope_pg::variable(v, 0)?;
                if v0[0] == pr_id && v0[1] as i16 == pl.pairs_member_att && v0[2] == 0 {
                    typid = scope_pg::variable(v, 1)?[0] as u32;
                    break;
                }
            }
        }
        if typid != 0 {
            break;
        }
    }
    if !is_int_type(typid) {
        return Ok(false);
    }
    let old_n = pl.nlookup_rels.max(0) as usize;
    let existing_2hop = unsafe {
        if old_n > 0 && !pl.lookup_rels.is_null() {
            crate::guard::opt_slice(pl.lookup_rels, old_n)
                .iter()
                .position(|lr| lr.nkeys == 0 && !lr.rel.is_null())
        } else {
            None
        }
    };
    let new_n = if existing_2hop.is_some() {
        old_n
    } else {
        old_n + 1
    };
    let new_rels = pg_alloc_typed::<CScopeLookupRel>(new_n, true)?;
    let new_lookups = pg_alloc_typed::<CScopeLookupJoin>(new_n, true)?;
    unsafe {
        if old_n > 0 && !pl.lookup_rels.is_null() {
            let src = crate::guard::opt_slice(pl.lookup_rels, old_n);
            opt_slice_mut(new_rels, new_n)[..old_n].copy_from_slice(src);
        }
        let mut keys = [CScopeLookupKey {
            kind: 0,
            dim: 0,
            r#type: 0,
            coll: 0,
            pk_att: 0,
            fk_att: 0,
            opno: 0,
            ec: ptr::null(),
        }; SCOPE_LOOKUP_MAX_KEYS_C];
        keys[0] = CScopeLookupKey {
            kind: 0,
            dim: -1,
            r#type: typid,
            coll: 0,
            pk_att: pl.pairs_member_att,
            fk_att: fk,
            opno: 0,
            ec: ptr::null(),
        };
        if let Some(slot) = existing_2hop {
            let dst = &mut opt_slice_mut(new_rels, new_n)[slot];
            dst.nkeys = 1;
            dst.keys = keys;
        } else {
            opt_slice_mut(new_rels, new_n)[old_n] = CScopeLookupRel {
                rel: pl.pairs,
                left: false,
                nkeys: 1,
                keys,
            };
        }
    }
    pl.lookup_rels = new_rels;
    pl.nlookup_rels = new_n as i32;
    pl.spec.lookups = new_lookups;
    Ok(true)
}
pub unsafe fn sift_agg_scope_matches(p: *mut CScopePlan, ord: c_int) -> bool {
    let legs: [CSiftScopeLeg; 2] = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut host = DirectMatchHost { p, legs };
    drive_scope_matches(&mut host, ord)
}
pub fn sift_agg_scope_rel_is_semi(root: *mut sift_abi::HostPlannerInfo, rti: u32) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
        ok = match_is_semi_or_written(root.cast(), rti)?;
        Ok(())
    })();
    ok
}
pub fn sift_agg_scope_folded_semi(
    root: *mut sift_abi::HostPlannerInfo,
    rels: *mut sift_abi::PgNode,
) -> u32 {
    let mut found = 0u32;
    let _: Result<(), sift_host::SiftError> = (|| {
        let (semi, m) = match_folded_semi_target(root, rels)?;
        if semi.is_null() {
            return Ok(());
        }
        for g in crate::plan::scope::pg_leaf::bms_members((rels) as usize as u64) {
            if g != m {
                let grel = rel_at(root.cast(), g)?;
                if !grel.is_null() && match_covers(root.cast(), semi, grel)? {
                    found = m as u32;
                    break;
                }
            }
        }
        Ok(())
    })();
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
pub unsafe fn sift_agg_scope_match_two_paths(
    q: *const sift_abi::handles::Query,
    legs: *const CSiftScopeLeg,
    once: bool,
    why: *mut *const c_char,
) -> *mut sift_abi::handles::Query {
    unsafe {
        let mut res = ptr::null_mut();
        let _: Result<(), sift_host::SiftError> = (|| {
            if let Some(wslot) = why.as_mut() {
                *wslot = ptr::null();
            }
            let legs_arr = [*legs, *legs.add(1)];
            if scope_pg::query_clauses(q as *mut sift_abi::PgNode)?
                .0
                .is_null()
            {
                res = match_left_paths(q as *mut sift_abi::PgNode, &legs_arr)?;
                return Ok(());
            }
            let (ok_u, both_rt, no_ex, is_all, mut arm_ctx, pa, pb, af, bf, a2, b2) =
                match_union_inspect(q as *mut sift_abi::PgNode, &legs_arr)?;
            if let Some(w) = check_union_header_why(ok_u, both_rt, no_ex, is_all, once) {
                if let Some(wslot) = why.as_mut() {
                    *wslot = match_why_cstr(w);
                }
                return Ok(());
            }
            let dec = decide_union_arms(pa, pb, af, bf, a2, b2);
            if !dec.ok {
                if let Some(wslot) = why.as_mut() {
                    *wslot = dec.why.map_or(ptr::null(), match_why_cstr);
                }
                return Ok(());
            }
            let (mut ra, mut rb, mut ka, mut kb, mut bq, mut w_eval) = (
                0u8,
                0u8,
                core::ptr::null_mut::<sift_abi::PgNode>(),
                core::ptr::null_mut::<sift_abi::PgNode>(),
                core::ptr::null_mut::<sift_abi::PgNode>(),
                ptr::null(),
            );
            if !match_union_eval_arms(
                &mut arm_ctx,
                &legs_arr,
                dec.swapped,
                dec.nested,
                &mut ra,
                &mut rb,
                &mut *(&raw mut ka).cast(),
                &mut *(&raw mut kb).cast(),
                &mut *(&raw mut bq).cast(),
                &mut w_eval,
            )? {
                if let Some(wslot) = why.as_mut() {
                    *wslot = w_eval;
                }
                return Ok(());
            }
            if dec.nested {
                let (mut kb_ptr, mut nw) = (ptr::null_mut(), ptr::null());
                if !nested_arm(bq.cast_const().cast(), &legs_arr[1], &mut kb_ptr, &mut nw)? {
                    if let Some(wslot) = why.as_mut() {
                        *wslot = sift_rs_scope_match_why(2);
                    }
                    return Ok(());
                }
                kb = kb_ptr.cast();
                rb = 1;
            }
            let keq = !ka.is_null() && !kb.is_null() && expr_eq(ka.cast(), kb.cast())?;
            if let Some(w) = check_union_arms_why(ra, rb, !ka.is_null(), !kb.is_null(), keq) {
                if let Some(wslot) = why.as_mut() {
                    *wslot = match_why_cstr(w);
                }
                return Ok(());
            }
            res = match_union_build_one_path(&arm_ctx, &legs_arr)?;
            Ok(())
        })();
        res.cast()
    }
}
pub unsafe fn sift_agg_scope_pairs_joined(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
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
    })();
    ok
}
pub unsafe fn sift_agg_scope_pairs_ok(p: *mut CScopePlan) -> bool {
    let mut ok = false;
    let _: Result<(), sift_host::SiftError> = (|| {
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
        plan.pairs_query = pq.cast();
        plan.pairs_raw = pr.cast();
        ok = !pq.is_null() || !pr.is_null();
        Ok(())
    })();
    ok
}
