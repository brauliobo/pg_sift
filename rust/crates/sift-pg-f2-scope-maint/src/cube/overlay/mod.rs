use crate::cube::object::node_at;
use crate::f2::cube::abi::{
    SIFT_L1_HAS_BLOOM, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PATCH_MEMBERS, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_NULL_FILTERED, SiftScopeCubeAccC, SiftScopeDeltaStatsC, SiftScopeEditC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeQueryNeedsC, SiftScopeRowsC, SiftScopeShapeC,
    SiftScopeSpanC, sift_f2a_derived_classify_leaf, sift_f2a_monthmap_granules, sift_f2a_monthmap_ngranules,
    sift_f2a_scope_cube_live, sift_f2a_scope_cube_patch, sift_f2a_scope_gidx_part, sift_f2a_scope_key_gross_cube,
    sift_f2a_scope_key_refs, sift_f2a_scope_l1_can_serve, sift_f2a_scope_node_gross_cube,
    sift_f2a_scope_node_has_member, sift_f2a_scope_node_hits_any, sift_f2a_scope_node_refs,
};
use crate::f2::cube::cube::{scope_month_of, scube_add_row_inner, scube_init_inner, scube_merge_inner};
use crate::f2::cube::dayblock::sift_rs_f2a_scube_merge_leaves;
use crate::f2::cube::{palloc, pfree};
use crate::scope::store::entity::{RowsAsked, ScopeEntity};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(super) fn merge_and_free_cubes(
    dst: &mut SiftScopeCubeAccC,
    mut cubes: MemberCubes,
) -> Result<(), sift_host::SiftError> {
    let merged = cubes.iter().flatten().try_for_each(|cube| scube_merge_inner(dst, cube));
    free_member_cubes(&mut cubes);
    merged
}
pub(crate) mod apply;
pub use apply::{sift_rs_f2a_scope_overlay_key_cube, sift_rs_f2a_scope_overlay_slice};
#[derive(Copy, Clone, Eq, PartialEq)]
enum OldMember {
    No,
    Yes,
    Maybe,
}
use crate::f2::cube::common::SIFT_COV_DIRECT;
#[inline]
fn span_empty(s: &SiftScopeSpanC) -> bool {
    !s.all && !s.hi_open && s.lo >= s.hi
}
#[inline]
pub(crate) fn span_meets(s: &SiftScopeSpanC, lo: i64, hi: i64) -> bool {
    if s.all {
        return true;
    }
    if hi < s.lo {
        return false;
    }
    s.hi_open || lo < s.hi
}
#[inline]
fn span_has(s: &SiftScopeSpanC, ts: i64, is_null: bool) -> bool {
    if s.all {
        return true;
    }
    if is_null {
        return false;
    }
    ts >= s.lo && (s.hi_open || ts < s.hi)
}
use crate::f2::cube::delta::{MemberCubes, fetch_member_cubes, free_member_cubes, span_month};
#[inline]
fn span_last_month(s: &SiftScopeSpanC) -> i32 {
    if s.hi_open { scope_month_of(i64::MAX) } else { scope_month_of(s.hi - 1) }
}
fn old_member(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: Option<&SiftScopeL2RootC>,
    e: ScopeEntity<'_>,
    key: i64,
    member: i64,
) -> Result<OldMember, sift_host::SiftError> {
    if let Some(r) = r {
        if let Some(owns) = e.old_owns(member, key)? {
            return Ok(if owns { OldMember::Yes } else { OldMember::No });
        }
        let rr = &*r;
        let mut seen = OldMember::No;
        for i in 0..rr.l1_count {
            let nd = node_at(m, rr.l1_first + i)?;
            let mut has = false;
            sift_f2a_scope_node_has_member(m, &nd, member, &mut has)?;
            if !has {
                continue;
            }
            if nd.bloom_len > 0 && (nd.flags & SIFT_L1_HAS_BLOOM) == 0 {
                return Ok(OldMember::Yes);
            }
            seen = OldMember::Maybe;
        }
        return Ok(seen);
    }
    Ok(OldMember::No)
}
pub unsafe fn sift_rs_f2a_scope_overlay_classify(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: Option<&SiftScopeL2RootC>,
    key: i64,
    e: ScopeEntity<'_>,
    changed: *const i64,
    kept: *const bool,
    n: u32,
    out: *mut SiftScopeEditC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let alloc_bytes = (n.max(1) as usize) * size_of::<i64>();
        let (ch_p, own_p, add_p, rem_p) = (
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
            palloc(alloc_bytes, false).cast::<i64>(),
        );
        let or = {
            *out = SiftScopeEditC {
                changed: ch_p,
                nchanged: 0,
                pad0: 0,
                own: own_p,
                nown: 0,
                pad1: 0,
                added: add_p,
                nadded: 0,
                pad2: 0,
                removed: rem_p,
                nremoved: 0,
                exact: true,
                pad3: [0; 3],
            };
            &mut *out
        };
        let n_u = n as usize;
        let kept_sl = if kept.is_null() { &[] } else { sift_pg_base::guard::opt_slice(kept, n_u) };
        let changed_in = sift_pg_base::guard::opt_slice(changed, n_u);
        let changed_out = sift_pg_base::guard::opt_slice_mut(or.changed, n_u);
        let own_out = sift_pg_base::guard::opt_slice_mut(or.own, n_u);
        let added_out = sift_pg_base::guard::opt_slice_mut(or.added, n_u);
        let removed_out = sift_pg_base::guard::opt_slice_mut(or.removed, n_u);
        for (i, &mem) in changed_in.iter().enumerate() {
            if !kept_sl.is_empty() && kept_sl[i] {
                continue;
            }
            let own = e.owns(mem, key)?;
            let was = old_member(m, r, e, key, mem)?;
            changed_out[or.nchanged as usize] = mem;
            or.nchanged += 1;
            if own {
                own_out[or.nown as usize] = mem;
                or.nown += 1;
            }
            if was == OldMember::Maybe {
                or.exact = false;
            } else if was == OldMember::No && own {
                added_out[or.nadded as usize] = mem;
                or.nadded += 1;
            } else if was == OldMember::Yes && !own {
                removed_out[or.nremoved as usize] = mem;
                or.nremoved += 1;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_scope_edit_free(ed: *mut SiftScopeEditC) {
    if ed.is_null() {
        return;
    }
    unsafe {
        let ed = &mut *ed;
        pfree(ed.changed);
        pfree(ed.own);
        pfree(ed.added);
        pfree(ed.removed);
        *ed = sift_pg_base::zero::FromZeros::new_zeroed();
    }
}
#[inline]
fn has_member(v: &[i64], n: u32, x: i64) -> bool {
    if n == 0 || v.is_empty() {
        return false;
    }
    let sl = v;
    sl.binary_search(&x).is_ok()
}
pub(in crate::cube) fn for_each_node_part_gen(
    m: &crate::cube::abi::SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    mut on_gen: impl FnMut(u32, u64) -> Result<bool, sift_host::SiftError>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut n = 0u32;
        sift_f2a_scope_node_refs(m, nd, refs.as_mut_ptr(), &mut n)?;
        for gr in &refs[..n as usize] {
            let (mut gen_val, mut id, mut found) = (0u64, 0u32, false);
            sift_f2a_scope_gidx_part(m, gr.global_granule_idx, &mut gen_val, &mut id, &mut found)?;
            if found && !on_gen(gr.global_granule_idx, gen_val)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}
fn node_has_dead(
    m: &crate::cube::abi::SiftScopeMetaC,
    nd: &SiftScopeL1NodeC,
    e: ScopeEntity<'_>,
) -> Result<bool, sift_host::SiftError> {
    let all_clean =
        { for_each_node_part_gen(m, nd, |gidx, gen_val| Ok(!e.part_dirty(gen_val)? || e.dead_count(gidx)?.1 == 0))? };
    Ok(!all_clean)
}
#[inline]
fn row_wanted(rows: &SiftScopeRowsC, i: usize, dead: &[u8], month: i32) -> bool {
    if !dead.is_empty() && dead[i] != 0 {
        return false;
    }
    unsafe {
        if !rows.excluded.is_null() {
            if sift_pg_base::guard::opt_slice(rows.excluded, rows.n as usize)[i] != 0 {
                return false;
            }
        }
        if !rows.member_null.is_null() {
            if sift_pg_base::guard::opt_slice(rows.member_null, rows.n as usize)[i] != 0 {
                return false;
            }
        }
        if month == SIFT_SCOPE_NO_MONTH {
            return true;
        }
        if rows.time.is_null() {
            return false;
        }
        if !rows.time_null.is_null() {
            if sift_pg_base::guard::opt_slice(rows.time_null, rows.n as usize)[i] != 0 {
                return false;
            }
        }
        scope_month_of(sift_pg_base::guard::opt_slice(rows.time, rows.n as usize)[i]) == month
    }
}
fn scan_node(
    m: &crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: &[[f64; 2]],
    r: &SiftScopeL2RootC,
    nd: &SiftScopeL1NodeC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    ed: &SiftScopeEditC,
    sum: &mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
        let mut n = 0u32;
        sift_f2a_scope_node_refs(m, nd, refs.as_mut_ptr(), &mut n)?;
        let want_filter = (meta_flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0 && !q.unfiltered_excl;
        for gr in &refs[..n as usize] {
            let asked = RowsAsked { filter: want_filter, need: q.has_need.then_some(q.need), span: None };
            let (rows, dead) = e.granule_rows(gr.global_granule_idx, asked)?;
            let rows = rows.as_rows();
            let dead_s = sift_pg_base::guard::opt_slice(dead, rows.n as usize);
            let member_s = sift_pg_base::guard::opt_slice(rows.member, (rows.n) as usize);
            for i in 0..rows.n {
                if !row_wanted(rows, i as usize, dead_s, q.month) {
                    continue;
                }
                let mem = member_s[i as usize];
                if !e.owns(mem, r.scope_key)? || has_member(opt_slice(ed.own, ed.nown as usize), ed.nown, mem) {
                    continue;
                }
                scube_add_row_inner(&mut *sum, rows, i, slot_cut)?;
            }
        }
        Ok(())
    }
}
fn nodes_cube(
    m: &crate::cube::abi::SiftScopeMetaC,
    meta_flags: u32,
    slot_cut: &[[f64; 2]],
    r: Option<&SiftScopeL2RootC>,
    shape: SiftScopeShapeC,
    q: &SiftScopeQueryNeedsC,
    e: ScopeEntity<'_>,
    ed: &SiftScopeEditC,
    out: &mut SiftScopeCubeAccC,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let l1_meas = (meta_flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let l1_ok = sift_f2a_scope_l1_can_serve(m, q);
        scube_init_inner(out, shape)?;
        if let Some(r) = r {
            let rr = &*r;
            for i in 0..rr.l1_count {
                let nd = node_at(m, rr.l1_first + i)?;
                let has_dv = if l1_ok { node_has_dead(m, &nd, e)? } else { false };
                let has_rel = if l1_ok {
                    sift_f2a_scope_node_hits_any(
                        m,
                        &nd,
                        sift_pg_base::guard::opt_slice(ed.changed, ed.nchanged as usize),
                        ed.nchanged,
                    )?
                } else {
                    false
                };
                let cov = sift_f2a_derived_classify_leaf(l1_ok, false, has_dv, has_rel);
                if cov != SIFT_COV_DIRECT {
                    scan_node(m, meta_flags, slot_cut, rr, &nd, q, e, ed, out)?;
                } else {
                    let mut c: SiftScopeCubeAccC = FromZeros::new_zeroed();
                    if sift_f2a_scope_node_gross_cube(m, &nd, q, &mut c)? {
                        let mres = if l1_meas {
                            sift_rs_f2a_scube_merge_leaves(&mut *out, &c)
                        } else {
                            scube_merge_inner(&mut *out, &c)
                        };
                        crate::f2::cube::cube::scube_free_inner(&mut c);
                        mres?;
                    }
                }
            }
        }
        if ed.nown > 0 {
            let own = opt_slice(ed.own, ed.nown as usize);
            merge_and_free_cubes(&mut *out, fetch_member_cubes(e, own, span_month(q.month))?)?;
        }
        Ok(true)
    }
}
