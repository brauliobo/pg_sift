//! Complete Rust migration of `src/col/f2/agg/scope/pg_core_bridge.c`:
//! dim-set preparation, Top-N reachability, live member coverage proofs,
//! key-list & key-rel grouping, time windows, and bucket datums.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{
    sort_dedup_i64, subset_sorted_i64, topk_month_rows_above, topk_reach_max_req,
};
use sift_f2_cube::shape::scope_month_of;

use crate::agg_plan_ffi::scope_abi::{CScopeSpec, CSiftScopeUnionProbe};
use crate::f2_storage::cube::SiftScopeCubeAccC;
use crate::f2a_cube_ffi::abi::{
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeNewestC,
};
use crate::f2f_scope_unnest_ffi::scope_core::SiftScopeDimSetC;
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2su_ffi::{Datum, Oid, check_interrupts};

use super::abi::{CSiftScopeDimExec, SDFLT_IN_SET, SIFT_L2_HAS_TOPK, SIFT_L2_TOPK_PARTIAL};
use super::pg_leaf::{
    child_next, css_meta, deconstruct_array_raw, eval_expr, f2s_pg_entity_op,
    f2s_pg_live_key_members, f2s_pg_plan_op, f2s_pg_rel_op, init_and_eval_expr, list_nth, pg_alloc,
    pg_pfree, rel_close, rel_info, rel_open, scope_dict_count, scope_dict_find, scope_dict_get_raw,
    scope_l2_find, scope_view, scube_free, sift_f2e_pg_varlena_bytes, slot_col,
};

pub use super::window::*;

const SIFT_SCOPE_TOPK_CAP: usize = 64;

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

/// Sorts `(key, orig_idx)` ascending and deduplicates keeping first occurrence.
pub fn sort_dedup_key_idx(keys: &[i64]) -> (Vec<i64>, Vec<u32>) {
    let mut pairs: Vec<(i64, u32)> = keys
        .iter()
        .enumerate()
        .map(|(i, &k)| (k, i as u32))
        .collect();
    pairs.sort_by_key(|&(k, _)| k);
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

pub unsafe fn scope_key_code(
    typid: Oid,
    km: *mut c_void,
    d: Datum,
    err: *mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    let mut out = 0i64;
    let st = unsafe {
        f2s_pg_rel_op(
            4,
            typid,
            false,
            false,
            ptr::null_mut(),
            km,
            0,
            d,
            0,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}

pub unsafe fn scope_key_datum(
    typid: Oid,
    km: *mut c_void,
    code: i64,
    err: *mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    let mut out = 0usize;
    let st = unsafe {
        f2s_pg_rel_op(
            5,
            typid,
            false,
            false,
            ptr::null_mut(),
            km,
            0,
            0,
            code,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut out,
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}

// ---- 1. Dim-set preparation ----

unsafe fn prepare_set(
    ps: *mut c_void,
    expr: *mut c_void,
    ec: *mut c_void,
    sc: *const c_void,
    funcid: Oid,
    collid: Oid,
    set: &mut SiftScopeDimSetC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let (arr, isnull, _) = unsafe { init_and_eval_expr(ps, expr, ec, err)? };
    set.has_null = isnull;
    if isnull {
        return Ok(());
    }
    let (elem_type, elems, nulls, n) = unsafe { deconstruct_array_raw(arr, err)? };
    set.empty = n == 0;
    let sv = unsafe { scope_view(sc) };
    if funcid == 0 {
        let mut vals = Vec::with_capacity(n);
        for i in 0..n {
            // SAFETY: `elems` and `nulls` have `n` elements.
            if unsafe { *nulls.add(i) } {
                set.has_null = true;
            } else {
                let d = unsafe { *elems.add(i) };
                match elem_type {
                    INT2OID => vals.push(i64::from(d as i16)),
                    INT4OID => vals.push(i64::from(d as i32)),
                    INT8OID => vals.push(d as i64),
                    _ => {
                        let mut len = 0u32;
                        let p = unsafe { sift_f2e_pg_varlena_bytes(d as *const c_char, &mut len) };
                        let v = unsafe { scope_dict_find(sv.meta, p, len, err)? };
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
        let out = unsafe { pg_alloc(u.max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
        if u > 0 {
            unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), out, u) };
        }
        set.vals = out;
        set.n = u as i32;
        return Ok(());
    }
    if n == 0 {
        return Ok(());
    }
    let mut targets: Vec<Vec<u8>> = Vec::with_capacity(n);
    for i in 0..n {
        if unsafe { *nulls.add(i) } {
            set.has_null = true;
        } else {
            let d = unsafe { *elems.add(i) };
            let mut len = 0u32;
            let p = unsafe { sift_f2e_pg_varlena_bytes(d as *const c_char, &mut len) };
            let sl = unsafe { crate::guard::opt_slice(p.cast::<u8>(), len as usize) };
            targets.push(sl.to_vec());
        }
    }
    if targets.is_empty() {
        return Ok(());
    }
    targets.sort();
    targets.dedup();
    set.missing = true;
    let ndict = unsafe { scope_dict_count(sv.meta, err)? };
    let mut matched = Vec::new();
    for code in 0..ndict {
        let Some((s_ptr, len, owned)) = (unsafe { scope_dict_get_raw(sv.meta, code, err)? }) else {
            continue;
        };
        let mut r_ptr = ptr::null_mut();
        let mut r_len_d: Datum = 0;
        let mut r_null = false;
        let mut c_oid = collid;
        let st = unsafe {
            f2s_pg_plan_op(
                11,
                s_ptr.cast_mut().cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                funcid as i32,
                len as i32,
                &mut r_ptr,
                &mut r_len_d,
                &mut r_null,
                &mut c_oid,
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        };
        unsafe { pg_pfree(owned.cast()) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !r_null {
            let rsl = unsafe { crate::guard::opt_slice(r_ptr.cast::<u8>(), r_len_d) };
            if targets.binary_search_by(|t| t.as_slice().cmp(rsl)).is_ok() {
                matched.push(i64::from(code));
            }
        }
    }
    let out =
        unsafe { pg_alloc(matched.len().max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
    if !matched.is_empty() {
        unsafe { ptr::copy_nonoverlapping(matched.as_ptr(), out, matched.len()) };
    }
    set.vals = out;
    set.n = matched.len() as i32;
    Ok(())
}

pub unsafe fn dim_sets_prepare(
    css: *mut c_void,
    sp: &CScopeSpec,
    sc: *const c_void,
    dx: &mut CSiftScopeDimExec,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let cm = unsafe { css_meta(css) };
    let layout = unsafe { super::abi::scope_input_layout(sp, -1, cm.nexprs) };
    for f in 0..(sp.ndim_filters.max(0) as usize) {
        let flt = unsafe { &*sp.dim_filters.add(f) };
        if flt.op == SDFLT_IN_SET {
            let idx = flt.ival as i32;
            let expr = unsafe { list_nth(cm.expr_list, layout.expr_dim_sets.0 + idx) };
            let fe = unsafe { &mut *dx.filters.add(f) };
            unsafe {
                prepare_set(
                    cm.ps,
                    expr,
                    cm.ec,
                    sc,
                    flt.funcid,
                    flt.collid,
                    &mut fe.set,
                    err,
                )?;
            }
        }
    }
    Ok(())
}

pub unsafe fn dim_set_init_preds(
    pr: &crate::f2_part_l0_ffi::zone_verdict::SiftColPred,
    sc: *const c_void,
    is_str: bool,
    err: *mut SiftErrBuf,
) -> Result<SiftScopeDimSetC, SiftStatus> {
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
    let sv = unsafe { scope_view(sc) };
    let mut vals = Vec::with_capacity(pr.nvals as usize);
    for k in 0..(pr.nvals as usize) {
        let pv = unsafe { &*pr.vals.add(k) };
        let code = if is_str {
            unsafe { scope_dict_find(sv.meta, pv.v.s.cast(), pv.len, err)? }
        } else {
            unsafe { pv.v.i }
        };
        if is_str && code < 0 {
            out.missing = true;
        } else {
            vals.push(code);
        }
    }
    let u = sort_dedup_i64(&mut vals);
    let buf = unsafe { pg_alloc(u.max(1) * size_of::<i64>(), false, err)? }.cast::<i64>();
    if u > 0 {
        unsafe { ptr::copy_nonoverlapping(vals.as_ptr(), buf, u) };
    }
    out.vals = buf;
    out.n = u as i32;
    Ok(out)
}

// ---- 2. Top-N reachability & live member coverage ----

pub unsafe fn meta_topk_in_reach_impl(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: i32,
    hi: i64,
    want: i32,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let hi_month = scope_month_of(hi);
    let max_req = topk_reach_max_req(want);
    for i in 0..(nkeys.max(0) as usize) {
        let key = unsafe { *keys.add(i) };
        let mut scratch: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
        let r = unsafe { scope_l2_find(meta, key, &mut scratch, err)? };
        if r.is_null() {
            continue;
        }
        let rr = unsafe { &*r };
        if (rr.flags & SIFT_L2_HAS_TOPK) == 0 {
            return Ok(false);
        }
        let mut ring = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
        let mut rk = 0u32;
        let st = unsafe {
            crate::f2a_cube_ffi::topk::sift_rs_f2a_scope_topk_get_ring(
                meta.cast(),
                r,
                0,
                ring.as_mut_ptr(),
                &mut rk,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if rk == 0
            || ring[(rk - 1) as usize].time <= hi
            || ((rk as usize) < SIFT_SCOPE_TOPK_CAP && (rr.flags & SIFT_L2_TOPK_PARTIAL) == 0)
        {
            continue;
        }
        let mut nb = 0u32;
        let st = unsafe {
            crate::f2a_cube_ffi::topk::sift_rs_f2a_scope_monthmap_nmonths(
                meta.cast(),
                r,
                &mut nb,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if nb == 0 {
            continue;
        }
        let mut bk = vec![SiftScopeMonthBucketC::default(); nb as usize];
        let mut got_nb = 0u32;
        let st = unsafe {
            crate::f2a_cube_ffi::topk::sift_rs_f2a_scope_monthmap_buckets(
                meta.cast(),
                r,
                bk.as_mut_ptr(),
                nb,
                &mut got_nb,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut rows_above = 0u64;
        for b in &bk[..(got_nb as usize)] {
            if b.month_id < hi_month {
                break;
            }
            let mut mc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
            let mut has = false;
            let st = unsafe {
                crate::f2a_cube_ffi::object::sift_rs_f2a_scope_key_cube_mask_stored(
                    meta,
                    r,
                    b.month_id,
                    SiftScopeNeedMaskC::default(),
                    (&raw mut mc).cast(),
                    &mut has,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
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

/// Direct C-ABI export replacing `sift_f2_scope_meta_topk_in_reach` (`pg_core_bridge.c`).
///
/// # Safety
/// `meta` and `keys` must be valid pointers per C contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_meta_topk_in_reach(
    meta: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: c_int,
    hi: i64,
    want: c_int,
) -> bool {
    let mut ok = false;
    // SAFETY: `pg_rs_call` catches PG errors via `SiftErrBuf` and raises after Rust locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match meta_topk_in_reach_impl(meta, keys, nkeys, hi, want, eb) {
                Ok(v) => {
                    ok = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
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
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    let base = unsafe { rel_open(base_oid, true, true, err)? };
    let summary = if summary_oid != 0 {
        match unsafe { rel_open(summary_oid, false, true, err) } {
            Ok(s) => s,
            Err(st) => {
                unsafe { rel_close(base, true, false) };
                return Err(st);
            }
        }
    } else {
        ptr::null_mut()
    };
    let mut ok = false;
    let mut ret_st = SiftStatus::Ok;
    if !base.is_null() && (summary_oid == 0 || !summary.is_null()) {
        let owner = if !summary.is_null() { summary } else { base };
        let is_tbl = unsafe { rel_info(base).0 };
        let (mut live, mut nlive, mut got_live) = (ptr::null_mut(), 0i32, false);
        ret_st = unsafe {
            f2s_pg_live_key_members(
                base,
                owner,
                is_tbl,
                ord,
                ptr::null_mut(),
                ptr::null_mut(),
                key,
                &mut live,
                &mut nlive,
                &mut got_live,
                err,
            )
        };
        if ret_st == SiftStatus::Ok && got_live {
            let lsl = unsafe { crate::guard::opt_slice(live, nlive as usize) };
            let vsl = unsafe { crate::guard::opt_slice(vals, nvals as usize) };
            ok = subset_sorted_i64(lsl, vsl);
        }
        unsafe { pg_pfree(live.cast()) };
    }
    unsafe {
        rel_close(summary, false, false);
        rel_close(base, true, false);
    }
    if ret_st != SiftStatus::Ok {
        Err(ret_st)
    } else {
        Ok(ok)
    }
}

/// Direct C-ABI export replacing `sift_f2_scope_members_covered` (`pg_core_bridge.c`).
///
/// # Safety
/// `vals` must hold `nvals` readable `i64`s when `nvals > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_members_covered(
    base_oid: Oid,
    summary_oid: Oid,
    ord: c_int,
    key: i64,
    vals: *const i64,
    nvals: c_int,
) -> bool {
    let mut ok = false;
    // SAFETY: `pg_rs_call` catches PG errors and raises after locals drop.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            match members_covered_impl(base_oid, summary_oid, ord, key, vals, nvals, eb) {
                Ok(v) => {
                    ok = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn verify_member_cover(
    css: *mut c_void,
    sp: &CScopeSpec,
    base: *mut c_void,
    sc: *const c_void,
    km: *mut c_void,
    snap: *mut c_void,
    member_cover: *mut c_void,
    member_cover_type: Oid,
    keys: &[i64],
    fallback: *mut *const c_char,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if !sp.has_member_cover && !sp.has_member_rel && !sp.has_cover_probe {
        return Ok(true);
    }
    if keys.len() != 1 {
        unsafe {
            *fallback = c"member coverage proof requires a single bound scope key".as_ptr();
        }
        return Ok(false);
    }
    let sv = unsafe { scope_view(sc) };
    let owner = if !sv.summary.is_null() {
        sv.summary
    } else {
        base
    };
    let cm = unsafe { css_meta(css) };

    if sp.has_cover_probe {
        let mut pr: CSiftScopeUnionProbe = unsafe { core::mem::zeroed() };
        let opened = unsafe {
            crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_open(
                &mut pr,
                sp.cover_scope_ix,
                sp.cover_scope_ord,
                sp.cover_key,
            )
        };
        if !opened {
            unsafe {
                *fallback = c"covering scope probe indexes are unavailable".as_ptr();
            }
            return Ok(false);
        }
        let mut leg_match = false;
        let st = unsafe {
            f2s_pg_entity_op(
                ptr::null_mut(),
                15,
                i64::from(sp.ord),
                0,
                sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                owner,
                (&raw mut pr).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut leg_match,
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe {
                crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(&mut pr);
            }
            return Err(st);
        }
        if leg_match
            && unsafe {
                crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_has_via_key(
                    &mut pr, keys[0], snap,
                )
            }
        {
            unsafe {
                crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(&mut pr);
            }
            return Ok(true);
        }
        let (live, nlive, got_live) =
            match unsafe { fetch_live_key_members(base, owner, sp, snap, km, keys[0], err) } {
                Ok(v) => v,
                Err(st) => {
                    unsafe {
                        crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(
                            &mut pr,
                        );
                    }
                    return Err(st);
                }
            };
        if !got_live {
            unsafe {
                pg_pfree(live.cast());
                crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(&mut pr);
                *fallback =
                    c"live scope member set exceeds memory budget for coverage proof".as_ptr();
            }
            return Ok(false);
        }
        let mut ok = true;
        for i in 0..(nlive as usize) {
            if let Err(ist) = check_interrupts(err) {
                unsafe {
                    pg_pfree(live.cast());
                    crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(
                        &mut pr,
                    );
                }
                return Err(ist);
            }
            let mv = unsafe { *live.add(i) };
            if !unsafe {
                crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_has_member(
                    &mut pr, mv, cm.ec, snap,
                )
            } {
                ok = false;
                break;
            }
        }
        unsafe {
            pg_pfree(live.cast());
            crate::agg_plan_ffi::scope_union_probe::sift_agg_scope_union_probe_close(&mut pr);
        }
        if !ok {
            unsafe {
                *fallback =
                    c"covering scope does not contain all live members of the scope key".as_ptr();
            }
        }
        return Ok(ok);
    }

    let (live, nlive, got_live) =
        unsafe { fetch_live_key_members(base, owner, sp, snap, km, keys[0], err)? };
    if !got_live {
        unsafe {
            *fallback = c"live scope member set exceeds memory budget for coverage proof".as_ptr();
        }
        return Ok(false);
    }
    let live_sl = unsafe { crate::guard::opt_slice(live, nlive as usize) };
    let mut ok = false;
    if sp.has_member_cover {
        if member_cover.is_null() {
            unsafe { *fallback = c"missing member filter expression".as_ptr() };
        } else {
            let eval_res = unsafe { eval_expr(member_cover, cm.ec, err) };
            match eval_res {
                Err(st) => {
                    unsafe { pg_pfree(live.cast()) };
                    return Err(st);
                }
                Ok((_, true)) => unsafe { *fallback = c"member filter is NULL".as_ptr() },
                Ok((d, false)) => {
                    let mut stack = [0i64; 64];
                    let mut vals: *mut i64 = ptr::null_mut();
                    let mut nvals_u = 0u32;
                    let st = unsafe {
                        f2s_pg_entity_op(
                            ptr::null_mut(),
                            16,
                            d as i64,
                            member_cover_type,
                            sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                            stack.as_mut_ptr().cast(),
                            64usize as *mut c_void,
                            (&raw mut vals).cast(),
                            &mut nvals_u,
                            ptr::null_mut(),
                            err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        if !vals.is_null() && vals != stack.as_mut_ptr() {
                            unsafe { pg_pfree(vals.cast()) };
                        }
                        unsafe { pg_pfree(live.cast()) };
                        return Err(st);
                    }
                    let nvals = nvals_u as i32;
                    let vsl = unsafe { crate::guard::opt_slice(vals, nvals.max(0) as usize) };
                    if nvals >= 0 && subset_sorted_i64(live_sl, vsl) {
                        ok = true;
                    } else {
                        unsafe {
                            *fallback =
                                c"member filter does not cover all live members of the scope key"
                                    .as_ptr();
                        }
                    }
                    if !vals.is_null() && vals != stack.as_mut_ptr() {
                        unsafe { pg_pfree(vals.cast()) };
                    }
                }
            }
        }
    } else if sp.has_member_rel {
        if sp.has_member_subset && nlive == 0 {
            ok = true;
        } else {
            let layout = unsafe { super::abi::scope_input_layout(sp, cm.nps, -1) };
            let ps = unsafe { list_nth(cm.ps_list, layout.ps_member_rel) };
            let mut seen = vec![0u8; (nlive as usize).div_ceil(8)];
            let mut nseen = 0usize;
            let mut bad = false;
            loop {
                if let Err(ist) = check_interrupts(err) {
                    unsafe { pg_pfree(live.cast()) };
                    return Err(ist);
                }
                let sl = match unsafe { child_next(ps, err) } {
                    Ok(s) => s,
                    Err(st) => {
                        unsafe { pg_pfree(live.cast()) };
                        return Err(st);
                    }
                };
                if sl.is_null() {
                    break;
                }
                let (d, isnull, typid, _, _) = match unsafe { slot_col(sl, 1, err) } {
                    Ok(v) => v,
                    Err(st) => {
                        unsafe { pg_pfree(live.cast()) };
                        return Err(st);
                    }
                };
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
                unsafe {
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
    }
    unsafe { pg_pfree(live.cast()) };
    Ok(ok)
}

unsafe fn fetch_live_key_members(
    base: *mut c_void,
    owner: *mut c_void,
    sp: &CScopeSpec,
    snap: *mut c_void,
    km: *mut c_void,
    key: i64,
    err: *mut SiftErrBuf,
) -> Result<(*mut i64, i32, bool), SiftStatus> {
    let (mut live, mut nlive, mut got) = (ptr::null_mut::<i64>(), 0i32, false);
    let st = unsafe {
        f2s_pg_live_key_members(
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
            err,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { pg_pfree(live.cast()) };
        return Err(st);
    }
    Ok((live, nlive, got))
}
