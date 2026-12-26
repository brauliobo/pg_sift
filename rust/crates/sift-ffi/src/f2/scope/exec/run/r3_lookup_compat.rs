//! Direct Rust-to-Rust replacements for former `r3_pg_lookup_*` PG hooks.

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::pg::TEXTOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::r3_exec::{SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY, SCOPE_LKEY_MEMBER};
use sift_f2_agg::two_scope::ScopeMonthWindowC;

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::f2::scope::exec::lookup_prep::{R3LookupGroupSpec, R3LookupJoinSpec};
use crate::f2::scope::legacy_r3::{Datum, Oid, ScopeAggAccC};
use crate::f2_storage::cube::{SiftMeasMaskC, SiftScopeCubeAccC};

use super::abi::{CSiftScopeDimExt, read_lookup_group_spec, read_lookup_join_spec};
use super::core_bridge::switch_cx;
use super::exec_bridge::{emit_lookup_bucket, emit_zero_row};
use super::pg_leaf::{
    child_next, css_meta, cstring_to_text, datum_copy, eq2_coll, f2s_pg_plan_op, hash1_coll,
    init_and_eval_expr, list_nth, list_str, pg_mcxt_create, pg_mcxt_delete, scope_dict_text,
    scope_view, slot_col, type_ops,
};
use super::time_member::read_member;

// ---- Lookup PG context & replacements (100% Rust-owned, replaces `pg_lookup.c`) ----

struct LookupGrpType {
    coll: Oid,
    typlen: i16,
    typbyval: bool,
    eq: *mut c_void,
    hash: *mut c_void,
}

struct LookupPgCtx {
    lcx: *mut c_void,
    layout: sift_vec::scope_plan_ops::spec_codec::ScopeInputLayout,
    text_eq: *mut c_void,
    text_hash: *mut c_void,
    text_ok: bool,
    groups: Vec<LookupGrpType>,
    cur_lps: *mut c_void,
    out_len: Vec<i16>,
    out_byval: Vec<bool>,
    expr_at: i32,
}

pub(crate) unsafe fn r3_pg_lookup_ctx_new(
    css: *mut c_void,
    sp: *const c_void,
    budget: *mut usize,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cm = unsafe { css_meta(css) };
    let lcx =
        match unsafe { pg_mcxt_create(ptr::null_mut(), c"sift agg scope lookup".as_ptr(), err) } {
            Ok(c) => c,
            Err(st) => return st,
        };
    let (eq, hash, _, _, ok) = match unsafe { type_ops(TEXTOID, err) } {
        Ok(v) => v,
        Err(st) => {
            unsafe { pg_mcxt_delete(lcx) };
            return st;
        }
    };
    let layout =
        unsafe { super::abi::scope_input_layout(&*sp.cast::<CScopeSpec>(), cm.nps, cm.nexprs) };
    let expr_at = layout.expr_lookup_nulls.0;
    let ctx = Box::new(LookupPgCtx {
        lcx,
        layout,
        text_eq: eq,
        text_hash: hash,
        text_ok: ok,
        groups: Vec::new(),
        cur_lps: ptr::null_mut(),
        out_len: Vec::new(),
        out_byval: Vec::new(),
        expr_at,
    });
    unsafe {
        *budget = crate::c_host::sift_host_mem_budget_bytes(0, 1, 2);
        *out = Box::into_raw(ctx).cast();
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn r3_pg_lookup_ctx_free(ptr: *mut c_void) {
    if !ptr.is_null() {
        let ctx = unsafe { Box::from_raw(ptr.cast::<LookupPgCtx>()) };
        unsafe { pg_mcxt_delete(ctx.lcx) };
    }
}

#[inline]
pub(crate) unsafe fn r3_pg_lookup_join_spec(sp: *const c_void, k: i32, out: *mut R3LookupJoinSpec) {
    unsafe { read_lookup_join_spec(sp, k, &mut *out) };
}

#[inline]
pub(crate) unsafe fn r3_pg_lookup_group_spec(
    sp: *const c_void,
    s: i32,
    out: *mut R3LookupGroupSpec,
) {
    unsafe { read_lookup_group_spec(sp, s, &mut *out) };
}

pub(crate) unsafe fn r3_pg_lookup_map_keys_init(
    ptr: *mut c_void,
    sp_p: *const c_void,
    out: *mut Datum,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &*ptr.cast::<LookupPgCtx>() };
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let old = unsafe { switch_cx(ctx.lcx) };
    let mut st = SiftStatus::Ok;
    for s in 0..(sp.nmap_active.max(0) as usize) {
        let entry = unsafe { list_nth(sp.map_meas, s as i32) };
        let (s_p, s_len) = unsafe { list_str(entry, 2) };
        match unsafe { cstring_to_text(s_p, s_len as i32, err) } {
            Ok(d) => unsafe { *out.add(s) = d },
            Err(e) => {
                st = e;
                break;
            }
        }
    }
    unsafe { switch_cx(old) };
    st
}

pub(crate) unsafe fn r3_pg_lookup_begin_table(
    ptr: *mut c_void,
    css: *mut c_void,
    sp_p: *const c_void,
    k: i32,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &mut *ptr.cast::<LookupPgCtx>() };
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let lk = unsafe { &*sp.lookups.add(k as usize) };
    let cm = unsafe { css_meta(css) };
    let lps = unsafe { list_nth(cm.ps_list, ctx.layout.ps_lookups.0 + k) };
    let nout = lk.nout.max(0) as usize;
    ctx.out_len.resize(nout, 0);
    ctx.out_byval.resize(nout, false);
    let mut natts_oid = 0u32;
    let st = unsafe {
        f2s_pg_plan_op(
            2,
            lps,
            if nout > 0 {
                ctx.out_len.as_mut_ptr().cast()
            } else {
                ptr::null_mut()
            },
            if nout > 0 {
                ctx.out_byval.as_mut_ptr().cast()
            } else {
                ptr::null_mut()
            },
            lk.nkeys,
            lk.nout,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut natts_oid,
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    };
    if st != SiftStatus::Ok {
        return st;
    }
    let mut ok = (natts_oid as i32) >= lk.nkeys + lk.nout;
    if ok {
        for j in 0..(lk.nkeys.max(0) as usize) {
            let kind = lk.keys[j].kind;
            if kind != SCOPE_LKEY_DIM_INT && kind != SCOPE_LKEY_MEMBER && !ctx.text_ok {
                ok = false;
                break;
            }
        }
    }
    if ok {
        ctx.cur_lps = lps;
    }
    unsafe { *ok_out = ok };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_lookup_next_row(
    ptr: *mut c_void,
    sp_p: *const c_void,
    k: i32,
    map_keys: *const Datum,
    nmap: i32,
    ik: *mut i64,
    tk: *mut Datum,
    ov: *mut Datum,
    on: *mut bool,
    used_bytes: *mut usize,
    budget: usize,
    status_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &*ptr.cast::<LookupPgCtx>() };
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let lk = unsafe { &*sp.lookups.add(k as usize) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let res = (|| -> Result<i32, SiftStatus> {
        let sl = unsafe { child_next(ctx.cur_lps, err)? };
        if sl.is_null() {
            return Ok(0);
        }
        let nkeys = lk.nkeys.max(0) as usize;
        for j in 0..nkeys {
            let (d, isnull, typid, _, _) = unsafe { slot_col(sl, (1 + j) as i32, err)? };
            if isnull {
                return Ok(2);
            }
            let kind = lk.keys[j].kind;
            if kind == SCOPE_LKEY_DIM_INT || kind == SCOPE_LKEY_MEMBER {
                let mut v = 0i64;
                if !unsafe {
                    crate::flip7_core_root::col_types::sift_col_int_datum(typid, d, &mut v)
                } {
                    return Ok(-1);
                }
                unsafe { *ik.add(j) = v };
            } else {
                if kind == SCOPE_LKEY_MAP_KEY && sp.map_each {
                    let mut hit = false;
                    for s in 0..(nmap.max(0) as usize) {
                        if unsafe {
                            eq2_coll(ctx.text_eq, lk.keys[j].coll, d, *map_keys.add(s), err)?
                        } {
                            hit = true;
                            break;
                        }
                    }
                    if !hit {
                        return Ok(2);
                    }
                }
                let (copied, ksz) = unsafe { datum_copy(d, false, -1, err)? };
                if unsafe { *used_bytes } + ksz > budget {
                    return Ok(-1);
                }
                unsafe {
                    *used_bytes += ksz;
                    *tk.add(j) = copied;
                }
            }
        }
        let nout = lk.nout.max(0) as usize;
        for c in 0..nout {
            let (od, onull, _, _, _) = unsafe { slot_col(sl, (1 + nkeys + c) as i32, err)? };
            unsafe { *on.add(c) = onull };
            if onull {
                unsafe { *ov.add(c) = 0 };
            } else {
                let (copied, osz) =
                    unsafe { datum_copy(od, ctx.out_byval[c], ctx.out_len[c], err)? };
                if !ctx.out_byval[c] {
                    if unsafe { *used_bytes } + osz > budget {
                        return Ok(-1);
                    }
                    unsafe { *used_bytes += osz };
                }
                unsafe { *ov.add(c) = copied };
            }
        }
        Ok(1)
    })();
    unsafe { switch_cx(old) };
    match res {
        Ok(st_i) => {
            unsafe { *status_out = st_i };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_init_groups(
    ptr: *mut c_void,
    css: *mut c_void,
    sp_p: *const c_void,
    nv_out: *mut Datum,
    nn_out: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &mut *ptr.cast::<LookupPgCtx>() };
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let cm = unsafe { css_meta(css) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let res = (|| -> Result<bool, SiftStatus> {
        let ng = sp.nlookup_groups.max(0) as usize;
        ctx.groups.clear();
        for s in 0..ng {
            let lg = unsafe { &*sp.lookup_groups.add(s) };
            let (eq, hash, typlen, typbyval, ok) = unsafe { type_ops(lg.r#type, err)? };
            if lg.is_key && !ok {
                return Ok(false);
            }
            ctx.groups.push(LookupGrpType {
                coll: lg.coll,
                typlen,
                typbyval,
                eq,
                hash,
            });
        }
        for s in 0..ng {
            let lg = unsafe { &*sp.lookup_groups.add(s) };
            if !unsafe { (*sp.lookups.add(lg.lookup as usize)).left } || lg.has_map_key {
                continue;
            }
            let ne = unsafe { list_nth(cm.expr_list, ctx.expr_at) };
            ctx.expr_at += 1;
            let (val, isnull, _) = unsafe { init_and_eval_expr(cm.ps, ne, cm.ec, err)? };
            unsafe {
                *nn_out.add(s) = isnull;
                *nv_out.add(s) = if isnull {
                    0
                } else {
                    datum_copy(val, ctx.groups[s].typbyval, ctx.groups[s].typlen, err)?.0
                };
            }
        }
        Ok(true)
    })();
    unsafe { switch_cx(old) };
    match res {
        Ok(ok) => {
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_lookup_eval_map_null(
    ptr: *mut c_void,
    css: *mut c_void,
    _sp: *const c_void,
    s: i32,
    _ms: i32,
    v_out: *mut Datum,
    n_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &mut *ptr.cast::<LookupPgCtx>() };
    let cm = unsafe { css_meta(css) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let ne = unsafe { list_nth(cm.expr_list, ctx.expr_at) };
    ctx.expr_at += 1;
    let res = unsafe { init_and_eval_expr(cm.ps, ne, cm.ec, err) }.and_then(|(val, isnull, _)| {
        let g = &ctx.groups[s as usize];
        let v = if isnull {
            0
        } else {
            unsafe { datum_copy(val, g.typbyval, g.typlen, err)?.0 }
        };
        Ok((v, isnull))
    });
    unsafe { switch_cx(old) };
    match res {
        Ok((v, n)) => {
            unsafe {
                *v_out = v;
                *n_out = n;
            }
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_text_hash(
    ptr: *const c_void,
    coll: Oid,
    v: Datum,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &*ptr.cast::<LookupPgCtx>() };
    match unsafe { hash1_coll(ctx.text_hash, coll, v, err) } {
        Ok(h) => {
            unsafe { *out = h };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_text_eq(
    ptr: *const c_void,
    coll: Oid,
    a: Datum,
    b: Datum,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ctx = unsafe { &*ptr.cast::<LookupPgCtx>() };
    match unsafe { eq2_coll(ctx.text_eq, coll, a, b, err) } {
        Ok(eq) => {
            unsafe { *out = eq };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_group_hash(
    ptr: *const c_void,
    s: i32,
    v: Datum,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = &unsafe { &*ptr.cast::<LookupPgCtx>() }.groups[s as usize];
    match unsafe { hash1_coll(g.hash, g.coll, v, err) } {
        Ok(h) => {
            unsafe { *out = h };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_group_eq(
    ptr: *const c_void,
    s: i32,
    a: Datum,
    b: Datum,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let g = &unsafe { &*ptr.cast::<LookupPgCtx>() }.groups[s as usize];
    match unsafe { eq2_coll(g.eq, g.coll, a, b, err) } {
        Ok(eq) => {
            unsafe { *out = eq };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_dict_text(
    sc: *const c_void,
    code: u32,
    out: *mut Datum,
    found: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sv = unsafe { scope_view(sc) };
    match unsafe { scope_dict_text(sv.meta, code, err) } {
        Ok(Some(d)) => {
            unsafe {
                *out = d;
                *found = true;
            }
            SiftStatus::Ok
        }
        Ok(None) => {
            unsafe { *found = false };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}

pub(crate) unsafe fn r3_pg_lookup_emit_zero(
    sp: *const c_void,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { emit_zero_row(arg, &*sp.cast::<CScopeSpec>(), key, false, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_lookup_emit_bucket(
    sp_p: *const c_void,
    ext_p: *const c_void,
    key: Datum,
    grain: u32,
    float_meas: SiftMeasMaskC,
    grp_rep: i32,
    bucket: i32,
    member_id: i64,
    dv: *const Datum,
    dn: *const bool,
    lv: *const Datum,
    ln: *const bool,
    aggs: *const ScopeAggAccC,
    _emit_fn: *const c_void,
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let sp = unsafe { &*sp_p.cast::<CScopeSpec>() };
    let ext = unsafe { ext_p.cast::<CSiftScopeDimExt>().as_ref() };
    let dv_sl = unsafe { crate::guard::opt_slice(dv, sp.ngroup_dims.max(0) as usize) };
    let dn_sl = unsafe { crate::guard::opt_slice(dn, sp.ngroup_dims.max(0) as usize) };
    let lv_sl = unsafe { crate::guard::opt_slice(lv, sp.nlookup_groups.max(0) as usize) };
    let ln_sl = unsafe { crate::guard::opt_slice(ln, sp.nlookup_groups.max(0) as usize) };
    let aggs_sl = unsafe { crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize) };
    match unsafe {
        emit_lookup_bucket(
            arg, sp, ext, key, grain, float_meas, grp_rep, bucket, member_id, dv_sl, dn_sl, lv_sl,
            ln_sl, aggs_sl, err,
        )
    } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_pg_scope_read_member_cb(
    sc: *mut c_void,
    sp: *const c_void,
    grain: u32,
    w: *const ScopeMonthWindowC,
    key: i64,
    cb_fn: unsafe extern "C" fn(*mut c_void, *const SiftScopeCubeAccC, i64, i32),
    cb_arg: *mut c_void,
    keys_read: *mut u64,
    inexact: *mut bool,
    fallback: *mut *const c_char,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut kr = unsafe { *keys_read };
    let mut inex = unsafe { *inexact };
    let mut cb = |c: &SiftScopeCubeAccC, eid: i64, mo: i32, _eb: *mut SiftErrBuf| {
        unsafe { cb_fn(cb_arg, c, eid, mo) };
        Ok(())
    };
    let res = unsafe {
        read_member(
            sc,
            &*sp.cast::<CScopeSpec>(),
            grain,
            &*w,
            key,
            None,
            None,
            &mut kr,
            &mut inex,
            fallback,
            &mut cb,
            err,
        )
    };
    unsafe {
        *keys_read = kr;
        *inexact |= inex;
    }
    match res {
        Ok(ok) => {
            unsafe { *ok_out = ok };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
