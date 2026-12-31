use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeNewestC};
use crate::f2::scope::common::SiftScopeDimSetC;
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::scope::exec::run::abi::{CSiftScopeDimExec, SDFLT_IN_SET, SIFT_L2_HAS_TOPK, SIFT_L2_TOPK_PARTIAL};
pub(crate) use crate::scope::exec::run::pg::PfreeGuard;
use crate::scope::exec::run::pg::{
    child_next, css_meta, deconstruct_array_raw, eval_expr, init_and_eval_expr, list_nth, pg_alloc, scope_dict_count,
    scope_dict_find, scope_dict_get_raw, scope_l2_find, scube_free, sift_f2e_pg_varlena_bytes, slot_col,
};
pub use crate::scope::exec::run::window::*;
use crate::scope::leaf::call_host_init;
use crate::scope::store::open::KeyCodes;
use crate::scope::store::structs::ScopeHandle;
use crate::scope::store::twohop_rt::live_members;
use crate::shared::{CScopeSpec, CSiftScopeUnionProbe, SiftScopeCubeAccC};
use core::ffi::{CStr, c_char, c_int};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::sorted::sort_dedup;
use sift_abi::{HostRel, HostSnap, PgCustomScanState, PgExprContext, PgNode};
use sift_f2_agg::scope::exec::{subset_sorted_i64, topk_month_rows_above, topk_reach_max_req};
use sift_f2_cube::shape::scope_month_of;
use sift_host::SiftError;
use sift_pg_agg_plan::plan::scope::keymap::{sift_scope_key_code, sift_scope_key_datum};
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::exprs::in_parallel_mode;
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_base::pg::{LockMode, OpenRel, RegisteredSnap, RelFields, guard};
use sift_pg_f2_storage::storage::leaf::custom_scan::{agg_route_keys, scope_legs};
use sift_pg_sys::pg::{ExprState, PlanState};

struct UnionProbeGuard(CSiftScopeUnionProbe);
impl Drop for UnionProbeGuard {
    fn drop(&mut self) {
        unsafe { crate::host::sift_agg_scope_union_probe_close(&mut self.0) };
    }
}

#[inline]
pub fn int_key_of(typid: Oid, d: Datum) -> i64 {
    match typid {
        INT2OID => i64::from(d as i16),
        INT4OID => i64::from(d as i32),
        _ => d as i64,
    }
}

pub fn sort_dedup_key_idx(keys: &[i64]) -> (Vec<i64>, Vec<u32>) {
    let mut pairs: Vec<(i64, u32)> = keys.iter().enumerate().map(|(i, &k)| (k, i as u32)).collect();
    sift_host::sort::sort_by_key(&mut pairs[..], |&(k, _)| k);
    let mut out_k = Vec::with_capacity(pairs.len());
    let mut out_i = Vec::with_capacity(pairs.len());
    for (k, idx) in pairs {
        if out_k.last() != Some(&k) {
            out_k.push(k);
            out_i.push(idx);
        }
    }
    (out_k, out_i)
}

pub unsafe fn scope_key_code(typid: Oid, km: Option<&mut CSiftKeyMap>, d: Datum) -> Result<i64, SiftError> {
    let km_p = km.map_or(ptr::null_mut(), |k| ptr::from_mut(k).cast());
    Ok(guard(|| unsafe { sift_scope_key_code(typid, km_p, d) })?)
}

pub unsafe fn scope_key_datum(typid: Oid, km: Option<&mut CSiftKeyMap>, code: i64) -> Result<Datum, SiftError> {
    let km_p = km.map_or(ptr::null_mut(), |k| ptr::from_mut(k).cast());
    Ok(guard(|| unsafe { sift_scope_key_datum(typid, km_p, code) })?)
}

unsafe fn prepare_set(
    ps: Option<&mut PlanState>,
    expr: &mut PgNode,
    ec: &mut PgExprContext,
    sc: &ScopeHandle,
    funcid: Oid,
    collid: Oid,
    set: &mut SiftScopeDimSetC,
) -> Result<(), SiftError> {
    unsafe {
        let ps_p = ps.map_or(ptr::null_mut(), ptr::from_mut);
        let (arr, isnull, _) = init_and_eval_expr(ps_p, ptr::from_mut(expr), ptr::from_mut(ec).cast())?;
        set.has_null = isnull;
        if isnull {
            return Ok(());
        }
        let (elem_type, elems, nulls, n) = deconstruct_array_raw(arr)?;
        set.empty = n == 0;
        if funcid == 0 {
            let mut vals = Vec::with_capacity(n);
            for i in 0..n {
                if *nulls.add(i) {
                    set.has_null = true;
                } else {
                    let d = *elems.add(i);
                    match elem_type {
                        INT2OID => vals.push(i64::from(d as i16)),
                        INT4OID => vals.push(i64::from(d as i32)),
                        INT8OID => vals.push(d as i64),
                        _ => {
                            let mut len = 0u32;
                            let p = sift_f2e_pg_varlena_bytes(d as *const c_char, &mut len);
                            let v = scope_dict_find(sc.meta(), crate::guard::opt_slice(p.cast::<u8>(), len as usize))?;
                            if v >= 0 {
                                vals.push(v);
                            } else {
                                set.missing = true;
                            }
                        }
                    }
                }
            }
            let u = sort_dedup(&mut vals);
            let out = pg_alloc(u.max(1) * size_of::<i64>(), false)?.cast::<i64>();
            sift_pg_base::guard::write_slice(out, &vals[..u]);
            set.vals = out;
            set.n = u as i32;
            return Ok(());
        }
        if n == 0 {
            return Ok(());
        }
        let mut targets: Vec<Vec<u8>> = Vec::with_capacity(n);
        for i in 0..n {
            if *nulls.add(i) {
                set.has_null = true;
            } else {
                let d = *elems.add(i);
                let mut len = 0u32;
                let p = sift_f2e_pg_varlena_bytes(d as *const c_char, &mut len);
                let sl = crate::guard::opt_slice(p.cast::<u8>(), len as usize);
                targets.push(sl.to_vec());
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        targets.sort();
        targets.dedup();
        set.missing = true;
        let ndict = scope_dict_count(sc.meta())?;
        let mut matched = Vec::new();
        for code in 0..ndict {
            let Some(s) = crate::f2::cube::sdict::sift_rs_f2a_scope_dict_get(sc.meta(), code)? else {
                continue;
            };
            let result = call_host_init(
                sift_pg_f2_storage::storage::leaf::primitives::TransformText::new(
                    s.as_ptr().cast_mut().cast(),
                    funcid,
                    collid,
                    s.len() as i32,
                ),
                |r, err| r.call(err),
            )?;
            if !result.is_null {
                let rsl = crate::guard::opt_slice(result.text.cast::<u8>(), result.length as usize);
                if targets.binary_search_by(|t| t.as_slice().cmp(rsl)).is_ok() {
                    matched.push(i64::from(code));
                }
            }
        }
        let out = pg_alloc(matched.len().max(1) * size_of::<i64>(), false)?.cast::<i64>();
        sift_pg_base::guard::write_slice(out, matched.as_ref());
        set.vals = out;
        set.n = matched.len() as i32;
        Ok(())
    }
}

pub unsafe fn dim_sets_prepare(
    css: &mut PgCustomScanState,
    sp: &CScopeSpec,
    sc: &ScopeHandle,
    dx: &mut CSiftScopeDimExec,
) -> Result<(), SiftError> {
    let cm = unsafe { css_meta(css) };
    let layout = unsafe { crate::scope::exec::run::abi::scope_input_layout(sp, -1, cm.nexprs) };
    for (f, flt) in
        unsafe { sift_pg_base::guard::opt_slice(sp.dim_filters, sp.ndim_filters.max(0) as usize) }.iter().enumerate()
    {
        if flt.op == SDFLT_IN_SET {
            let idx = flt.ival as i32;
            let expr = unsafe { list_nth(cm.expr_list.cast(), layout.expr_dim_sets.0 + idx) };
            let fe = unsafe { &mut *dx.filters.add(f) };
            unsafe {
                prepare_set(
                    cm.ps.cast::<PlanState>().as_mut(),
                    &mut *expr.cast::<PgNode>(),
                    &mut *cm.ec.cast::<PgExprContext>(),
                    sc,
                    flt.funcid,
                    flt.collid,
                    &mut fe.set,
                )?;
            }
        }
    }
    Ok(())
}


pub fn meta_topk_in_reach_impl(meta: &SiftScopeMetaC, keys: &[i64], hi: i64, want: i32) -> Result<bool, SiftError> {
    let hi_month = scope_month_of(hi);
    let max_req = topk_reach_max_req(want);
    for &key in keys {
        let Some(rr) = scope_l2_find(meta, key)? else {
            continue;
        };
        if (rr.flags & SIFT_L2_HAS_TOPK) == 0 {
            return Ok(false);
        }
        let mut ring = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
        let mut rk = 0u32;
        unsafe { crate::f2::cube::topk::sift_rs_f2a_scope_topk_get_ring(meta, &rr, 0, ring.as_mut_ptr(), &mut rk) }?;
        if rk == 0
            || ring[(rk - 1) as usize].time <= hi
            || ((rk as usize) < SIFT_SCOPE_TOPK_CAP && (rr.flags & SIFT_L2_TOPK_PARTIAL) == 0)
        {
            continue;
        }
        let mut nb = 0u32;
        unsafe { crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_nmonths(meta, &rr, &mut nb) }?;
        if nb == 0 {
            continue;
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); nb as usize];
        let mut got_nb = 0u32;
        unsafe {
            crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_buckets(meta, &rr, bk.as_mut_ptr(), nb, &mut got_nb)
        }?;
        let mut rows_above = 0u64;
        for b in &bk[..(got_nb as usize)] {
            if b.month_id < hi_month {
                break;
            }
            let (mut mc, mut has) = (SiftScopeCubeAccC::default(), false);
            unsafe {
                crate::f2::cube::object::sift_rs_f2a_scope_key_cube_mask_stored(
                    meta,
                    &rr,
                    b.month_id,
                    SiftScopeNeedMaskC::default(),
                    &raw mut mc,
                    &mut has,
                )
            }?;
            if !has {
                continue;
            }
            rows_above = rows_above.wrapping_add(topk_month_rows_above(
                b.month_id,
                hi_month,
                hi,
                mc.row_count,
                mc.has_time,
                mc.time_min,
                mc.time_max,
            ));
            unsafe { scube_free(&mut mc) };
        }
        if rows_above.saturating_add(want.max(1) as u64) > u64::from(max_req) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub unsafe fn sift_f2_scope_meta_topk_in_reach(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            let ks = crate::guard::opt_slice(keys, nkeys.max(0) as usize);
            meta_topk_in_reach_impl(&*meta, ks, hi, want).map(|v| *ok = v)
        })
    }
}

<<<<<<< HEAD
fn members_covered(base: Oid, summary: Oid, ord: i32, key: i64, members: &[i64]) -> Result<bool, SiftError> {
    let Some(base) = OpenRel::<sift_abi::HostRel>::existing(base, LockMode::ACCESS_SHARE)? else { return Ok(false) };
    let summary = if summary == 0 {
        None
    } else {
        Some(OpenRel::<sift_abi::HostRel>::existing(summary, LockMode::ACCESS_SHARE)?)
    };
    let snap = if in_parallel_mode()? { RegisteredSnap::transaction() } else { RegisteredSnap::latest() }?;
    let table = base
        .indexed_table()
        .map(|table| OpenRel::<sift_abi::HostRel>::open(table, LockMode::ACCESS_SHARE))
        .transpose()?;
    let covered = match &summary {
        Some(None) => false,
        summary => {
            let owner = summary.as_ref().and_then(Option::as_deref).unwrap_or(&base);
            let live = live_members(table.as_deref().unwrap_or(&base), owner, ord, &snap, None, key)?;
            live.is_some_and(|live| subset_sorted_i64(&live, members))
=======
unsafe fn members_covered_impl(
    base_oid: Oid,
    summary_oid: Oid,
    ord: i32,
    key: i64,
    vals: &[i64],
) -> Result<bool, SiftError> {
    unsafe {
        let base = rel_open(base_oid, true, true)?;
        let summary = if summary_oid != 0 {
            match rel_open(summary_oid, false, true) {
                Ok(s) => s,
                Err(e) => {
                    rel_close(base, true, false);
                    return Err(e);
                }
            }
        } else {
            ptr::null_mut()
        };
        let mut ok = false;
        let mut ret = Ok(());
        if let Some(base_ref) = base.as_ref()
            && (summary_oid == 0 || !summary.is_null())
        {
            let owner = if !summary.is_null() { summary } else { base };
            let is_tbl = rel_info(base_ref).0;
            let (mut live, mut nlive, mut got_live) = (ptr::null_mut(), 0i32, false);
            ret =
                f2s_pg_live_key_members(base.cast(), owner.cast(), is_tbl, ord, ptr::null_mut(), ptr::null_mut(), key)
                    .map(|opt| {
                        if let Some((p, n)) = opt {
                            live = p;
                            nlive = n;
                            got_live = true;
                        }
                    });
            let _live_guard = PfreeGuard(live);
            if ret.is_ok() && got_live {
                let lsl = crate::guard::opt_slice(live, nlive as usize);
                ok = subset_sorted_i64(lsl, vals);
            }
>>>>>>> 2ac1e116b8c (scope: exec: borrow expression states, slots and dimension inputs during evaluation)
        }
    };
    [table, summary.flatten(), Some(base)].into_iter().flatten().for_each(OpenRel::keep_lock);
    Ok(covered)
}

pub unsafe extern "C" fn sift_f2_scope_members_covered(
    base_oid: Oid,
    summary_oid: Oid,
    ord: c_int,
    key: i64,
    vals: *const i64,
    nvals: c_int,
) -> bool {
    unsafe {
        pg_global::result_out(false, |ok| {
            let members = crate::guard::opt_slice(vals, nvals.max(0) as usize);
            members_covered(base_oid, summary_oid, ord, key, members).map(|v| *ok = v)
        })
    }
}

pub unsafe fn verify_member_cover(
    css: &mut PgCustomScanState,
    sp: &CScopeSpec,
    sc: &ScopeHandle,
    codes: Option<KeyCodes<'_>>,
    member_cover: Option<&mut ExprState>,
    member_cover_type: Oid,
    keys: &[i64],
    fallback: &mut Option<&'static CStr>,
) -> Result<bool, SiftError> {
    unsafe {
        if !sp.has_member_cover && !sp.has_member_rel && !sp.has_cover_probe {
            return Ok(true);
        }
        if keys.len() != 1 {
            *fallback = Some(c"member coverage proof requires a single bound scope key");
            return Ok(false);
        }
        let owner_ref: &HostRel = sc.summary().map_or(&*sc.rel(), |s| &*s.as_ptr());
        let (cm, snap) = (css_meta(css), sc.snap());
        let load_live = |fallback: &mut Option<&'static CStr>| -> Result<Option<Vec<i64>>, SiftError> {
            let live = sc.live_members(codes, keys[0])?;
            if live.is_none() {
                *fallback = Some(c"live scope member set exceeds memory budget for coverage proof");
            }
            Ok(live)
        };
        if sp.has_cover_probe {
            let mut pr = CSiftScopeUnionProbe::default();
            if !crate::host::sift_agg_scope_union_probe_open(
                &mut pr,
                sp.cover_scope_ix,
                sp.cover_scope_ord,
                sp.cover_key,
            ) {
                *fallback = Some(c"covering scope probe indexes are unavailable");
                return Ok(false);
            }
            let mut pr = UnionProbeGuard(pr);
            let mut legs = [0u64; 16];
            let owner_p = ptr::from_ref(owner_ref).cast_mut();
            let leg_match = call_host_init(false, |matched, err| {
                scope_legs(owner_p, (&raw mut pr.0).cast(), legs.as_mut_ptr().cast(), i64::from(sp.ord), matched, err)
            })?;
            if leg_match && crate::host::sift_agg_scope_union_probe_has_via_key(&mut pr.0, keys[0], snap) {
                return Ok(true);
            }
            let Some(live) = load_live(fallback)? else {
                return Ok(false);
            };
            let ok = crate::host::sift_agg_scope_union_probe_covers_sorted(
                &mut pr.0,
                live.as_ptr(),
                live.len() as i32,
                cm.ec.cast(),
                snap,
            );
            if !ok {
                *fallback = Some(c"covering scope does not contain all live members of the scope key");
            }
            return Ok(ok);
        }
        let Some(live) = load_live(fallback)? else {
            return Ok(false);
        };
        let live_sl = &live;
        let mut ok = false;
        if sp.has_member_cover {
            let Some(cover_es) = member_cover else {
                *fallback = Some(c"missing member filter expression");
                return Ok(false);
            };
            let (d, isnull) = eval_expr(cover_es, &mut *cm.ec.cast::<PgExprContext>())?;
            if isnull {
                *fallback = Some(c"member filter is NULL");
            } else {
                let mut stack = [0i64; 64];
                let mut vals: *mut i64 = ptr::null_mut();
                let mut nvals_u = 0u32;
                let res = crate::call_host_ptr(|err| {
                    let room = ptr::without_provenance_mut(stack.len());
                    agg_route_keys(stack.as_mut_ptr(), room, &mut vals, d as i64, &mut nvals_u, member_cover_type, err)
                });
                let _vals =
                    PfreeGuard(if !vals.is_null() && vals != stack.as_mut_ptr() { vals } else { ptr::null_mut() });
                res?;
                let nvals = nvals_u as i32;
                let vsl = crate::guard::opt_slice(vals, nvals.max(0) as usize);
                if nvals >= 0 && subset_sorted_i64(live_sl, vsl) {
                    ok = true;
                } else {
                    *fallback = Some(c"member filter does not cover all live members of the scope key");
                }
            }
        } else if sp.has_member_rel {
            if sp.has_member_subset && live.is_empty() {
                ok = true;
            } else {
                let layout = crate::scope::exec::run::abi::scope_input_layout(sp, cm.nps, -1);
                let ps = &mut *list_nth(cm.ps_list.cast(), layout.ps_member_rel).cast::<PlanState>();
                let mut seen = vec![0u8; live.len().div_ceil(8)];
                let mut nseen = 0usize;
                let mut bad = false;
                while let Some(sl) = {
                    check_interrupts_rs()?;
                    child_next(ps)?
                } {
                    let (d, isnull, typid, _, _) = slot_col(sl, 1)?;
                    if isnull {
                        if sp.has_member_subset {
                            continue;
                        }
                        bad = true;
                        break;
                    }
                    let v = int_key_of(typid, d);
                    match live.binary_search(&v) {
                        Ok(pos) => {
                            let bit = 1u8 << (pos & 7);
                            let already = (seen[pos >> 3] & bit) != 0;
                            if sp.has_member_subset {
                                if !already {
                                    seen[pos >> 3] |= bit;
                                    nseen += 1;
                                    if nseen == live.len() {
                                        break;
                                    }
                                }
                            } else if already {
                                bad = true;
                                break;
                            } else {
                                seen[pos >> 3] |= bit;
                                nseen += 1;
                            }
                        }
                        Err(_) if !sp.has_member_subset => {
                            bad = true;
                            break;
                        }
                        Err(_) => {}
                    }
                }
                ok = if sp.has_member_subset { nseen == live.len() } else { !bad && nseen == live.len() };
                if !ok {
                    *fallback = Some(if sp.has_member_subset {
                        c"covering scope does not contain all live members of the scope key"
                    } else {
                        c"materialized scope does not match all live members of the scope key"
                    });
                }
            }
        }
        Ok(ok)
    }
}
<<<<<<< HEAD
=======

unsafe fn fetch_live_key_members(
    base: &HostRel,
    owner: &HostRel,
    sp: &CScopeSpec,
    snap: Option<&mut HostSnap>,
    km: Option<&mut CSiftKeyMap>,
    key: i64,
) -> Result<Option<(PfreeGuard<i64>, i32)>, SiftError> {
    let base_p = ptr::from_ref(base).cast_mut().cast();
    let owner_p = ptr::from_ref(owner).cast_mut().cast();
    let snap_p = snap.map_or(ptr::null_mut(), ptr::from_mut);
    let km_p = km.map_or(ptr::null_mut(), |k| ptr::from_mut(k).cast());
    unsafe {
        Ok(f2s_pg_live_key_members(base_p, owner_p, sp.is_table, sp.ord, snap_p, km_p, key)?
            .map(|(live, nlive)| (PfreeGuard(live), nlive)))
    }
}
>>>>>>> 2ac1e116b8c (scope: exec: borrow expression states, slots and dimension inputs during evaluation)
