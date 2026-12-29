use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;
use crate::f2::cube::abi::{
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeNewestC,
};
use crate::f2::scope::common::{Datum, Oid, check_interrupts_rs};
use crate::f2::scope::exec::core::SiftScopeDimSetC;
use crate::scope::exec::run::abi::{
    CSiftScopeDimExec, SDFLT_IN_SET, SIFT_L2_HAS_TOPK, SIFT_L2_TOPK_PARTIAL,
};
use crate::scope::exec::run::pg::{
    EntityOp, child_next, css_meta, decode_scope_key, deconstruct_array_raw, encode_scope_key,
    eval_expr, f2s_pg_entity_op, f2s_pg_live_key_members, init_and_eval_expr, list_nth, pg_alloc,
    pg_pfree, rel_close, rel_info, rel_open, scope_dict_count, scope_dict_find, scope_dict_get_raw,
    scope_l2_find, scope_view, scube_free, sift_f2e_pg_varlena_bytes, slot_col,
};
pub use crate::scope::exec::run::window::*;
use crate::scope::leaf::call_host_init;
use crate::shared::{CScopeSpec, CSiftScopeUnionProbe, SiftScopeCubeAccC};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_f2_agg::scope::exec::{
    sort_dedup_i64, subset_sorted_i64, topk_month_rows_above, topk_reach_max_req,
};
use sift_f2_cube::shape::scope_month_of;
use sift_host::SiftError;
use sift_pg_base::pg::frame::global as pg_global;

pub(crate) struct PfreeGuard<T>(pub(crate) *mut T);
impl<T> Drop for PfreeGuard<T> {
    fn drop(&mut self) {
        unsafe { pg_pfree(self.0) };
    }
}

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

#[inline]
pub fn int_key_datum(typid: Oid, v: i64) -> Datum {
    match typid {
        INT2OID => (v as i16 as u16) as Datum,
        INT4OID => (v as i32 as u32) as Datum,
        _ => v as Datum,
    }
}

pub fn sort_dedup_key_idx(keys: &[i64]) -> (Vec<i64>, Vec<u32>) {
    let mut pairs: Vec<(i64, u32)> = keys
        .iter()
        .enumerate()
        .map(|(i, &k)| (k, i as u32))
        .collect();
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

pub unsafe fn scope_key_code(typid: Oid, km: *mut u8, d: Datum) -> Result<i64, SiftError> {
    let mut out = 0i64;
    unsafe { encode_scope_key(typid, km, d, &mut out) }?;
    Ok(out)
}

pub unsafe fn scope_key_datum(typid: Oid, km: *mut u8, code: i64) -> Result<Datum, SiftError> {
    let mut out = 0usize;
    unsafe { decode_scope_key(typid, km, code, &mut out) }?;
    Ok(out)
}

unsafe fn prepare_set(
    ps: *mut u8,
    expr: *mut u8,
    ec: *mut u8,
    sc: *const sift_abi::HostScope,
    funcid: Oid,
    collid: Oid,
    set: &mut SiftScopeDimSetC,
) -> Result<(), SiftError> {
    unsafe {
        let (arr, isnull, _) = init_and_eval_expr(ps.cast(), expr.cast(), ec.cast())?;
        set.has_null = isnull;
        if isnull {
            return Ok(());
        }
        let (elem_type, elems, nulls, n) = deconstruct_array_raw(arr)?;
        set.empty = n == 0;
        let sv = scope_view(sc);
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
                            let v = scope_dict_find(sv.meta, p, len)?;
                            if v >= 0 {
                                vals.push(v);
                            } else {
                                set.missing = true;
                            }
                        }
                    }
                }
            }
            let u = sort_dedup_i64(&mut vals);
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
        let ndict = scope_dict_count(sv.meta)?;
        let mut matched = Vec::new();
        for code in 0..ndict {
            let Some((s_ptr, len, owned)) = scope_dict_get_raw(sv.meta, code)? else {
                continue;
            };
            let _owned = PfreeGuard(owned);
            let result = call_host_init(
                sift_pg_f2_storage::storage::leaf::primitives::TransformText::new(
                    s_ptr.cast_mut().cast(),
                    funcid,
                    collid,
                    len as i32,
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
    css: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    sc: *const sift_abi::HostScope,
    dx: &mut CSiftScopeDimExec,
) -> Result<(), SiftError> {
    let cm = unsafe { css_meta(css) };
    let layout = unsafe { crate::scope::exec::run::abi::scope_input_layout(sp, -1, cm.nexprs) };
    for (f, flt) in
        unsafe { sift_pg_base::guard::opt_slice(sp.dim_filters, sp.ndim_filters.max(0) as usize) }
            .iter()
            .enumerate()
    {
        if flt.op == SDFLT_IN_SET {
            let idx = flt.ival as i32;
            let expr = unsafe { list_nth(cm.expr_list.cast(), layout.expr_dim_sets.0 + idx) };
            let fe = unsafe { &mut *dx.filters.add(f) };
            unsafe {
                prepare_set(
                    cm.ps.cast(),
                    expr.cast(),
                    cm.ec.cast(),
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

pub unsafe fn dim_set_init_preds(
    pr: &crate::shared::SiftColPred,
    sc: *const sift_abi::HostScope,
    is_str: bool,
) -> Result<SiftScopeDimSetC, SiftError> {
    unsafe {
        let mut out = SiftScopeDimSetC {
            vals: ptr::null_mut(),
            n: 0,
            has_null: false,
            missing: false,
            empty: pr.nvals == 0,
        };
        if pr.nvals <= 0 {
            return Ok(out);
        }
        let sv = scope_view(sc);
        let mut vals = Vec::with_capacity(pr.nvals as usize);
        for pv in sift_pg_base::guard::opt_slice(pr.vals, pr.nvals as usize) {
            let code = if is_str {
                scope_dict_find(sv.meta, pv.v.s, pv.len)?
            } else {
                pv.v.i
            };
            if is_str && code < 0 {
                out.missing = true;
            } else {
                vals.push(code);
            }
        }
        let u = sort_dedup_i64(&mut vals);
        let buf = pg_alloc(u.max(1) * size_of::<i64>(), false)?.cast::<i64>();
        sift_pg_base::guard::write_slice(buf, &vals[..u]);
        out.vals = buf;
        out.n = u as i32;
        Ok(out)
    }
}

pub unsafe fn meta_topk_in_reach_impl(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: i32,
    hi: i64,
    want: i32,
) -> Result<bool, SiftError> {
    unsafe {
        let hi_month = scope_month_of(hi);
        let max_req = topk_reach_max_req(want);
        for i in 0..(nkeys.max(0) as usize) {
            let key = *keys.add(i);
            let mut scratch = SiftScopeL2RootC::default();
            let r = scope_l2_find(&*meta, key, &mut scratch)?;
            if r.is_null() {
                continue;
            }
            let rr = &*r;
            if (rr.flags & SIFT_L2_HAS_TOPK) == 0 {
                return Ok(false);
            }
            let mut ring = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut rk = 0u32;
            crate::f2::cube::topk::sift_rs_f2a_scope_topk_get_ring(
                meta,
                r,
                0,
                ring.as_mut_ptr(),
                &mut rk,
            )?;
            if rk == 0
                || ring[(rk - 1) as usize].time <= hi
                || ((rk as usize) < SIFT_SCOPE_TOPK_CAP && (rr.flags & SIFT_L2_TOPK_PARTIAL) == 0)
            {
                continue;
            }
            let mut nb = 0u32;
            crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_nmonths(meta, &*r, &mut nb)?;
            if nb == 0 {
                continue;
            }
            let mut bk = vec![SiftScopeMonthBucketC::default(); nb as usize];
            let mut got_nb = 0u32;
            crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_buckets(
                meta,
                &*r,
                bk.as_mut_ptr(),
                nb,
                &mut got_nb,
            )?;
            let mut rows_above = 0u64;
            for b in &bk[..(got_nb as usize)] {
                if b.month_id < hi_month {
                    break;
                }
                let (mut mc, mut has) = (SiftScopeCubeAccC::default(), false);
                crate::f2::cube::object::sift_rs_f2a_scope_key_cube_mask_stored(
                    meta,
                    r,
                    b.month_id,
                    SiftScopeNeedMaskC::default(),
                    &raw mut mc,
                    &mut has,
                )?;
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
                scube_free(&mut mc);
            }
            if rows_above.saturating_add(want.max(1) as u64) > u64::from(max_req) {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub unsafe fn sift_f2_scope_meta_topk_in_reach(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                meta_topk_in_reach_impl(meta, keys, nkeys, hi, want).map(|v| ok = v),
            )
        });
    }
    ok
}

unsafe fn members_covered_impl(
    base_oid: Oid,
    summary_oid: Oid,
    ord: i32,
    key: i64,
    vals: *const i64,
    nvals: i32,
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
        if !base.is_null() && (summary_oid == 0 || !summary.is_null()) {
            let owner = if !summary.is_null() { summary } else { base };
            let is_tbl = rel_info(base).0;
            let (mut live, mut nlive, mut got_live) = (ptr::null_mut(), 0i32, false);
            ret = f2s_pg_live_key_members(
                base.cast(),
                owner.cast(),
                is_tbl,
                ord,
                ptr::null_mut(),
                ptr::null_mut(),
                key,
                &mut live,
                &mut nlive,
                &mut got_live,
            );
            if ret.is_ok() && got_live {
                let lsl = crate::guard::opt_slice(live, nlive as usize);
                let vsl = crate::guard::opt_slice(vals, nvals as usize);
                ok = subset_sorted_i64(lsl, vsl);
            }
            pg_pfree(live);
        }
        rel_close(summary, false, false);
        rel_close(base, true, false);
        ret.map(|()| ok)
    }
}

pub unsafe extern "C" fn sift_f2_scope_members_covered(
    base_oid: Oid,
    summary_oid: Oid,
    ord: c_int,
    key: i64,
    vals: *const i64,
    nvals: c_int,
) -> bool {
    let mut ok = false;
    unsafe {
        pg_global::call(|eb| {
            crate::status_of(
                eb,
                members_covered_impl(base_oid, summary_oid, ord, key, vals, nvals).map(|v| ok = v),
            )
        });
    }
    ok
}

pub unsafe fn verify_member_cover(
    css: *mut sift_abi::PgCustomScanState,
    sp: &CScopeSpec,
    base: *mut u8,
    sc: *const sift_abi::HostScope,
    km: *mut u8,
    snap: *mut sift_abi::HostSnap,
    member_cover: *mut u8,
    member_cover_type: Oid,
    keys: &[i64],
    fallback: &mut *const c_char,
) -> Result<bool, SiftError> {
    unsafe {
        if !sp.has_member_cover && !sp.has_member_rel && !sp.has_cover_probe {
            return Ok(true);
        }
        if keys.len() != 1 {
            *fallback = c"member coverage proof requires a single bound scope key".as_ptr();
            return Ok(false);
        }
        let sv = scope_view(sc);
        let owner = if !sv.summary.is_null() {
            sv.summary
        } else {
            base.cast()
        };
        let cm = css_meta(css);
        let load_live =
            |fallback: &mut *const c_char| -> Result<Option<(PfreeGuard<i64>, i32)>, SiftError> {
                let (live, nlive, got_live) =
                    fetch_live_key_members(base, owner.cast(), sp, snap, km, keys[0])?;
                let guard = PfreeGuard(live);
                if !got_live {
                    *fallback =
                        c"live scope member set exceeds memory budget for coverage proof".as_ptr();
                    return Ok(None);
                }
                Ok(Some((guard, nlive)))
            };
        if sp.has_cover_probe {
            let mut pr = CSiftScopeUnionProbe::default();
            if !crate::host::sift_agg_scope_union_probe_open(
                &mut pr,
                sp.cover_scope_ix,
                sp.cover_scope_ord,
                sp.cover_key,
            ) {
                *fallback = c"covering scope probe indexes are unavailable".as_ptr();
                return Ok(false);
            }
            let mut pr = UnionProbeGuard(pr);
            let leg_match = call_host_init(false, |out, err| {
                f2s_pg_entity_op(
                    ptr::null_mut(),
                    EntityOp::CoverLegs,
                    i64::from(sp.ord),
                    0,
                    sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                    owner.cast(),
                    (&raw mut pr.0).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    out,
                    err,
                )
            })?;
            if leg_match
                && crate::host::sift_agg_scope_union_probe_has_via_key(&mut pr.0, keys[0], snap)
            {
                return Ok(true);
            }
            let Some((live, nlive)) = load_live(fallback)? else {
                return Ok(false);
            };
            let ok = crate::host::sift_agg_scope_union_probe_covers_sorted(
                &mut pr.0,
                live.0,
                nlive,
                cm.ec.cast(),
                snap,
            );
            if !ok {
                *fallback =
                    c"covering scope does not contain all live members of the scope key".as_ptr();
            }
            return Ok(ok);
        }
        let Some((live, nlive)) = load_live(fallback)? else {
            return Ok(false);
        };
        let live_sl = crate::guard::opt_slice(live.0, nlive as usize);
        let mut ok = false;
        if sp.has_member_cover {
            if member_cover.is_null() {
                *fallback = c"missing member filter expression".as_ptr();
            } else {
                let (d, isnull) = eval_expr(member_cover.cast(), cm.ec)?;
                if isnull {
                    *fallback = c"member filter is NULL".as_ptr();
                } else {
                    let mut stack = [0i64; 64];
                    let mut vals: *mut i64 = ptr::null_mut();
                    let mut nvals_u = 0u32;
                    let res = crate::call_host_ptr(|err| {
                        f2s_pg_entity_op(
                            ptr::null_mut(),
                            EntityOp::CoverValues,
                            d as i64,
                            member_cover_type,
                            sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                            stack.as_mut_ptr().cast(),
                            (64usize as *mut c_void).cast(),
                            (&raw mut vals).cast(),
                            &mut nvals_u,
                            ptr::null_mut(),
                            err,
                        )
                    });
                    let _vals = PfreeGuard(if !vals.is_null() && vals != stack.as_mut_ptr() {
                        vals
                    } else {
                        ptr::null_mut()
                    });
                    res?;
                    let nvals = nvals_u as i32;
                    let vsl = crate::guard::opt_slice(vals, nvals.max(0) as usize);
                    if nvals >= 0 && subset_sorted_i64(live_sl, vsl) {
                        ok = true;
                    } else {
                        *fallback =
                            c"member filter does not cover all live members of the scope key"
                                .as_ptr();
                    }
                }
            }
        } else if sp.has_member_rel {
            if sp.has_member_subset && nlive == 0 {
                ok = true;
            } else {
                let layout = crate::scope::exec::run::abi::scope_input_layout(sp, cm.nps, -1);
                let ps = list_nth(cm.ps_list.cast(), layout.ps_member_rel);
                let mut seen = vec![0u8; (nlive as usize).div_ceil(8)];
                let mut nseen = 0usize;
                let mut bad = false;
                loop {
                    check_interrupts_rs()?;
                    let sl = child_next(ps)?;
                    if sl.is_null() {
                        break;
                    }
                    let (d, isnull, typid, _, _) = slot_col(sl.cast(), 1)?;
                    if isnull {
                        if sp.has_member_subset {
                            continue;
                        }
                        bad = true;
                        break;
                    }
                    let v = int_key_of(typid, d);
                    match live_sl.binary_search(&v) {
                        Ok(pos) => {
                            let bit = 1u8 << (pos & 7);
                            let already = (seen[pos >> 3] & bit) != 0;
                            if sp.has_member_subset {
                                if !already {
                                    seen[pos >> 3] |= bit;
                                    nseen += 1;
                                    if nseen == live_sl.len() {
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
                ok = if sp.has_member_subset {
                    nseen == live_sl.len()
                } else {
                    !bad && nseen == live_sl.len()
                };
                if !ok {
                    *fallback = if sp.has_member_subset {
                        c"covering scope does not contain all live members of the scope key"
                            .as_ptr()
                    } else {
                        c"materialized scope does not match all live members of the scope key"
                            .as_ptr()
                    };
                }
            }
        }
        Ok(ok)
    }
}

unsafe fn fetch_live_key_members(
    base: *mut u8,
    owner: *mut u8,
    sp: &CScopeSpec,
    snap: *mut sift_abi::HostSnap,
    km: *mut u8,
    key: i64,
) -> Result<(*mut i64, i32, bool), SiftError> {
    unsafe {
        let (mut live, mut nlive, mut got) = (ptr::null_mut::<i64>(), 0i32, false);
        if let Err(e) = f2s_pg_live_key_members(
            base,
            owner,
            sp.is_table,
            sp.ord,
            snap,
            km,
            key,
            &mut live,
            &mut nlive,
            &mut got,
        ) {
            pg_pfree(live);
            return Err(e);
        }
        Ok((live, nlive, got))
    }
}
