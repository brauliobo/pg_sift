use crate::f2::consts::SIFT_SCOPE_TOPK_CAP;
use crate::f2::cube::abi::{
    SiftScopeL2RootC, SiftScopeMetaC, SiftScopeMonthBucketC, SiftScopeNeedMaskC, SiftScopeNewestC,
};
use crate::f2::scope::common::{Datum, Oid, check_interrupts};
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
use crate::shared::{CScopeSpec, CSiftScopeUnionProbe, SiftScopeCubeAccC};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::{INT2OID, INT4OID, INT8OID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{
    sort_dedup_i64, subset_sorted_i64, topk_month_rows_above, topk_reach_max_req,
};
use sift_f2_cube::shape::scope_month_of;
use sift_pg_base::pg::frame::global as pg_global;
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
pub unsafe fn scope_key_code(
    typid: Oid,
    km: *mut u8,
    d: Datum,
    err: &mut SiftErrBuf,
) -> Result<i64, SiftStatus> {
    let mut out = 0i64;
    let st = unsafe { encode_scope_key(typid, km, d, &mut out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}
pub unsafe fn scope_key_datum(
    typid: Oid,
    km: *mut u8,
    code: i64,
    err: &mut SiftErrBuf,
) -> Result<Datum, SiftStatus> {
    let mut out = 0usize;
    let st = unsafe { decode_scope_key(typid, km, code, &mut out, err) };
    if st != SiftStatus::Ok {
        Err(st)
    } else {
        Ok(out)
    }
}
struct PrepareSetArgs<'a0, 'a1> {
    ps: *mut u8,
    expr: *mut u8,
    ec: *mut u8,
    sc: *const sift_abi::HostScope,
    funcid: Oid,
    collid: Oid,
    set: &'a0 mut SiftScopeDimSetC,
    err: &'a1 mut SiftErrBuf,
}
unsafe fn prepare_set(
    PrepareSetArgs {
        ps,
        expr,
        ec,
        sc,
        funcid,
        collid,
        set,
        err,
    }: PrepareSetArgs<'_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let (arr, isnull, _) = init_and_eval_expr(ps.cast(), expr.cast(), ec.cast(), err)?;
        set.has_null = isnull;
        if isnull {
            return Ok(());
        }
        let (elem_type, elems, nulls, n) = deconstruct_array_raw(arr, err)?;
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
                            let v = scope_dict_find(sv.meta, p, len, err)?;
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
            let out = pg_alloc(u.max(1) * size_of::<i64>(), false, err)?.cast::<i64>();
            if u > 0 {
                ptr::copy_nonoverlapping(vals.as_ptr(), out, u);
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
        let ndict = scope_dict_count(sv.meta, err)?;
        let mut matched = Vec::new();
        for code in 0..ndict {
            let Some((s_ptr, len, owned)) = scope_dict_get_raw(sv.meta, code, err)? else {
                continue;
            };
            let (status, result) =
                sift_pg_f2_storage::storage::leaf::primitives::TransformText::new(
                    s_ptr.cast_mut().cast(),
                    funcid,
                    collid,
                    len as i32,
                )
                .with_status(err);
            pg_pfree(owned);
            crate::check_status(status)?;
            if !result.is_null {
                let rsl = crate::guard::opt_slice(result.text.cast::<u8>(), result.length as usize);
                if targets.binary_search_by(|t| t.as_slice().cmp(rsl)).is_ok() {
                    matched.push(i64::from(code));
                }
            }
        }
        let out = pg_alloc(matched.len().max(1) * size_of::<i64>(), false, err)?.cast::<i64>();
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
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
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
                prepare_set(PrepareSetArgs {
                    ps: cm.ps.cast(),
                    expr: expr.cast(),
                    ec: cm.ec.cast(),
                    sc,
                    funcid: flt.funcid,
                    collid: flt.collid,
                    set: &mut fe.set,
                    err,
                })?;
            }
        }
    }
    Ok(())
}
pub unsafe fn dim_set_init_preds(
    pr: &crate::shared::SiftColPred,
    sc: *const sift_abi::HostScope,
    is_str: bool,
    err: &mut SiftErrBuf,
) -> Result<SiftScopeDimSetC, SiftStatus> {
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
                scope_dict_find(sv.meta, pv.v.s, pv.len, err)?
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
        let buf = (pg_alloc(u.max(1) * size_of::<i64>(), false, err)?).cast::<i64>();
        if u > 0 {
            ptr::copy_nonoverlapping(vals.as_ptr(), buf, u);
        }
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
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let hi_month = scope_month_of(hi);
        let max_req = topk_reach_max_req(want);
        for i in 0..(nkeys.max(0) as usize) {
            let key = *keys.add(i);
            let mut scratch = SiftScopeL2RootC::default();
            let r = scope_l2_find(&*meta, key, &mut scratch, err)?;
            if r.is_null() {
                continue;
            }
            let rr = &*r;
            if (rr.flags & SIFT_L2_HAS_TOPK) == 0 {
                return Ok(false);
            }
            let mut ring = [SiftScopeNewestC::default(); SIFT_SCOPE_TOPK_CAP];
            let mut rk = 0u32;
            crate::check_status(crate::f2::cube::topk::sift_rs_f2a_scope_topk_get_ring(
                meta,
                r,
                0,
                ring.as_mut_ptr(),
                &mut rk,
                err,
            ))?;
            if rk == 0
                || ring[(rk - 1) as usize].time <= hi
                || ((rk as usize) < SIFT_SCOPE_TOPK_CAP && (rr.flags & SIFT_L2_TOPK_PARTIAL) == 0)
            {
                continue;
            }
            let mut nb = 0u32;
            crate::check_status(crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_nmonths(
                meta, &*r, &mut nb, err,
            ))?;
            if nb == 0 {
                continue;
            }
            let mut bk = vec![SiftScopeMonthBucketC::default(); nb as usize];
            let mut got_nb = 0u32;
            crate::check_status(crate::f2::cube::topk::sift_rs_f2a_scope_monthmap_buckets(
                meta,
                &*r,
                bk.as_mut_ptr(),
                nb,
                &mut got_nb,
                err,
            ))?;
            let mut rows_above = 0u64;
            for b in &bk[..(got_nb as usize)] {
                if b.month_id < hi_month {
                    break;
                }
                let (mut mc, mut has) = (SiftScopeCubeAccC::default(), false);
                crate::check_status(
                    crate::f2::cube::object::sift_rs_f2a_scope_key_cube_mask_stored(
                        meta,
                        r,
                        b.month_id,
                        SiftScopeNeedMaskC::default(),
                        &raw mut mc,
                        &mut has,
                        err,
                    ),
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
        pg_global::call(
            |eb| match meta_topk_in_reach_impl(meta, keys, nkeys, hi, want, eb) {
                Ok(v) => {
                    ok = v;
                    SiftStatus::Ok
                }
                Err(st) => st,
            },
        );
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
    err: &mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        let base = rel_open(base_oid, true, true, err)?;
        let summary = if summary_oid != 0 {
            match rel_open(summary_oid, false, true, err) {
                Ok(s) => s,
                Err(st) => {
                    rel_close(base, true, false);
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
            let is_tbl = rel_info(base).0;
            let (mut live, mut nlive, mut got_live) = (ptr::null_mut(), 0i32, false);
            ret_st = f2s_pg_live_key_members(crate::scope::leaf::plan::F2sPgLiveKeyMembersArgs {
                base: base.cast(),
                owner: owner.cast(),
                is_table: is_tbl,
                ord,
                snap: ptr::null_mut(),
                km: ptr::null_mut(),
                key,
                out: &mut live,
                nout: &mut nlive,
                ok_out: &mut got_live,
                err,
            });
            if ret_st == SiftStatus::Ok && got_live {
                let lsl = crate::guard::opt_slice(live, nlive as usize);
                let vsl = crate::guard::opt_slice(vals, nvals as usize);
                ok = subset_sorted_i64(lsl, vsl);
            }
            pg_pfree(live);
        }
        rel_close(summary, false, false);
        rel_close(base, true, false);
        if ret_st != SiftStatus::Ok {
            Err(ret_st)
        } else {
            Ok(ok)
        }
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
#[derive(Debug)]
pub struct VerifyMemberCoverArgs<'a0, 'a1, 'a2, 'a3> {
    pub css: *mut sift_abi::PgCustomScanState,
    pub sp: &'a0 CScopeSpec,
    pub base: *mut u8,
    pub sc: *const sift_abi::HostScope,
    pub km: *mut u8,
    pub snap: *mut sift_abi::HostSnap,
    pub member_cover: *mut u8,
    pub member_cover_type: Oid,
    pub keys: &'a1 [i64],
    pub fallback: &'a2 mut *const c_char,
    pub err: &'a3 mut SiftErrBuf,
}
pub unsafe fn verify_member_cover(
    VerifyMemberCoverArgs {
        css,
        sp,
        base,
        sc,
        km,
        snap,
        member_cover,
        member_cover_type,
        keys,
        fallback,
        err,
    }: VerifyMemberCoverArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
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
        if sp.has_cover_probe {
            let mut pr = CSiftScopeUnionProbe::default();
            let opened = crate::host::sift_agg_scope_union_probe_open(
                &mut pr,
                sp.cover_scope_ix,
                sp.cover_scope_ord,
                sp.cover_key,
            );
            if !opened {
                *fallback = c"covering scope probe indexes are unavailable".as_ptr();
                return Ok(false);
            }
            let mut leg_match = false;
            let st = f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                sc: ptr::null_mut(),
                op: EntityOp::CoverLegs,
                a0: i64::from(sp.ord),
                a1: 0,
                span: sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                p0: owner.cast(),
                p1: (&raw mut pr).cast(),
                p2: ptr::null_mut(),
                u_out: ptr::null_mut(),
                b_out: &mut leg_match,
                err,
            });
            if st != SiftStatus::Ok {
                crate::host::sift_agg_scope_union_probe_close(&mut pr);
                return Err(st);
            }
            if leg_match
                && crate::host::sift_agg_scope_union_probe_has_via_key(&mut pr, keys[0], snap)
            {
                crate::host::sift_agg_scope_union_probe_close(&mut pr);
                return Ok(true);
            }
            let (live, nlive, got_live) =
                match fetch_live_key_members(base, owner.cast(), sp, snap, km, keys[0], err) {
                    Ok(v) => v,
                    Err(st) => {
                        crate::host::sift_agg_scope_union_probe_close(&mut pr);
                        return Err(st);
                    }
                };
            if !got_live {
                pg_pfree(live);
                crate::host::sift_agg_scope_union_probe_close(&mut pr);
                *fallback =
                    c"live scope member set exceeds memory budget for coverage proof".as_ptr();
                return Ok(false);
            }
            let mut ok = true;
            for i in 0..(nlive as usize) {
                if let Err(ist) = check_interrupts(err) {
                    pg_pfree(live);
                    crate::host::sift_agg_scope_union_probe_close(&mut pr);
                    return Err(ist);
                }
                let mv = *live.add(i);
                if !crate::host::sift_agg_scope_union_probe_has_member(
                    &mut pr,
                    mv,
                    cm.ec.cast(),
                    snap,
                ) {
                    ok = false;
                    break;
                }
            }
            pg_pfree(live);
            crate::host::sift_agg_scope_union_probe_close(&mut pr);
            if !ok {
                *fallback =
                    c"covering scope does not contain all live members of the scope key".as_ptr();
            }
            return Ok(ok);
        }
        let (live, nlive, got_live) =
            fetch_live_key_members(base, owner.cast(), sp, snap, km, keys[0], err)?;
        if !got_live {
            *fallback = c"live scope member set exceeds memory budget for coverage proof".as_ptr();
            return Ok(false);
        }
        let live_sl = crate::guard::opt_slice(live, nlive as usize);
        let mut ok = false;
        if sp.has_member_cover {
            if member_cover.is_null() {
                *fallback = c"missing member filter expression".as_ptr();
            } else {
                let eval_res = eval_expr(member_cover.cast(), cm.ec, err);
                match eval_res {
                    Err(st) => {
                        pg_pfree(live);
                        return Err(st);
                    }
                    Ok((_, true)) => *fallback = c"member filter is NULL".as_ptr(),
                    Ok((d, false)) => {
                        let mut stack = [0i64; 64];
                        let mut vals: *mut i64 = ptr::null_mut();
                        let mut nvals_u = 0u32;
                        let st =
                            f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                                sc: ptr::null_mut(),
                                op: EntityOp::CoverValues,
                                a0: d as i64,
                                a1: member_cover_type,
                                span: sift_f2_agg::scope::exec_ext::ScopeSpanC::ALL,
                                p0: stack.as_mut_ptr().cast(),
                                p1: (64usize as *mut c_void).cast(),
                                p2: (&raw mut vals).cast(),
                                u_out: &mut nvals_u,
                                b_out: ptr::null_mut(),
                                err,
                            });
                        if st != SiftStatus::Ok {
                            if !vals.is_null() && vals != stack.as_mut_ptr() {
                                pg_pfree(vals);
                            }
                            pg_pfree(live);
                            return Err(st);
                        }
                        let nvals = nvals_u as i32;
                        let vsl = crate::guard::opt_slice(vals, nvals.max(0) as usize);
                        if nvals >= 0 && subset_sorted_i64(live_sl, vsl) {
                            ok = true;
                        } else {
                            *fallback =
                                c"member filter does not cover all live members of the scope key"
                                    .as_ptr();
                        }
                        if !vals.is_null() && vals != stack.as_mut_ptr() {
                            pg_pfree(vals);
                        }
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
                    if let Err(ist) = check_interrupts(err) {
                        pg_pfree(live);
                        return Err(ist);
                    }
                    let sl = match child_next(ps, err) {
                        Ok(s) => s,
                        Err(st) => {
                            pg_pfree(live);
                            return Err(st);
                        }
                    };
                    if sl.is_null() {
                        break;
                    }
                    let (d, isnull, typid, _, _) = match slot_col(sl.cast(), 1, err) {
                        Ok(v) => v,
                        Err(st) => {
                            pg_pfree(live);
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
        pg_pfree(live);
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
    err: &mut SiftErrBuf,
) -> Result<(*mut i64, i32, bool), SiftStatus> {
    unsafe {
        let (mut live, mut nlive, mut got) = (ptr::null_mut::<i64>(), 0i32, false);
        let st = f2s_pg_live_key_members(crate::scope::leaf::plan::F2sPgLiveKeyMembersArgs {
            base,
            owner,
            is_table: sp.is_table,
            ord: sp.ord,
            snap,
            km,
            key,
            out: &mut live,
            nout: &mut nlive,
            ok_out: &mut got,
            err,
        });
        if st != SiftStatus::Ok {
            pg_pfree(live);
            return Err(st);
        }
        Ok((live, nlive, got))
    }
}
