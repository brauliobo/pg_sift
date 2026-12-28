use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC};
use crate::scope::exec::run::abi::CSiftScopeDimExt;
use crate::scope::exec::run::core::switch_cx;
use crate::scope::exec::run::exec::{EmitLookupBucketArgs, emit_lookup_bucket, emit_zero_row};
use crate::scope::exec::run::pg::{
    child_next, css_meta, cstring_to_text, datum_copy, eq2_coll, hash1_coll, init_and_eval_expr,
    list_nth, list_str, pg_mcxt_create, pg_mcxt_delete, scope_dict_text, scope_view, slot_col,
    type_ops,
};
use crate::scope::exec::run::time_member::read_member;
use crate::shared::{CScopeSpec, SiftMeasMaskC, SiftScopeCubeAccC};
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::pg::TEXTOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::merge_lookup::{SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY, SCOPE_LKEY_MEMBER};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
struct LookupGrpType {
    coll: Oid,
    typlen: i16,
    typbyval: bool,
    eq: *mut c_void,
    hash: *mut c_void,
}
pub(crate) struct LookupPgCtx {
    lcx: *mut sift_abi::HostMemCtx,
    layout: sift_vec::scope_plan::spec_codec::ScopeInputLayout,
    text_eq: *mut c_void,
    text_hash: *mut c_void,
    text_ok: bool,
    groups: Vec<LookupGrpType>,
    cur_lps: *mut c_void,
    out_len: Vec<i16>,
    out_byval: Vec<bool>,
    expr_at: i32,
}
pub(crate) unsafe fn pg_lookup_ctx_new(
    css: *mut sift_abi::PgCustomScanState,
    sp: *const CScopeSpec,
    budget: &mut usize,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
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
        unsafe { crate::scope::exec::run::abi::scope_input_layout(&*sp, cm.nps, cm.nexprs) };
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
        *budget = crate::c::sift_host_mem_budget_bytes(0, 1, 2);
        *out = Box::into_raw(ctx).cast();
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn pg_lookup_ctx_free(ptr: *mut LookupPgCtx) {
    unsafe {
        if !ptr.is_null() {
            let ctx = Box::from_raw(ptr);
            pg_mcxt_delete(ctx.lcx);
        }
    }
}
pub(crate) unsafe fn pg_lookup_map_keys_init(
    ptr: *mut LookupPgCtx,
    sp_p: *const CScopeSpec,
    out: *mut Datum,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (ctx, sp) = unsafe { (&*ptr, &*sp_p) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let mut st = SiftStatus::Ok;
    for s in 0..(sp.nmap_active.max(0) as usize) {
        let entry = unsafe { list_nth(sp.map_meas.cast(), s as i32) };
        let (s_p, s_len) = unsafe { list_str(entry.cast(), 2) };
        match unsafe { cstring_to_text(s_p, s_len as i32, err) } {
            Ok(d) => unsafe { *out.add(s) = d },
            Err(e) => {
                st = e;
                break;
            }
        }
    }
    unsafe { switch_cx(old.cast()) };
    st
}
pub(crate) unsafe fn pg_lookup_begin_table(
    ptr: *mut LookupPgCtx,
    css: *mut sift_abi::PgCustomScanState,
    sp_p: *const CScopeSpec,
    k: i32,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (ctx, sp) = unsafe { (&mut *ptr, &*sp_p) };
    let lk = unsafe { &*sp.lookups.add(k as usize) };
    let cm = unsafe { css_meta(css) };
    let lps = unsafe { list_nth(cm.ps_list.cast(), ctx.layout.ps_lookups.0 + k) };
    let nout = lk.nout.max(0) as usize;
    ctx.out_len.resize(nout, 0);
    ctx.out_byval.resize(nout, false);
    let natts = match unsafe {
        crate::scope::exec::run::pg::output_attrs(
            lps.cast(),
            lk.nkeys,
            &mut ctx.out_len,
            &mut ctx.out_byval,
            err,
        )
    } {
        Ok(n) => n,
        Err(st) => return st,
    };
    let mut ok = natts >= lk.nkeys + lk.nout;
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
    *ok_out = ok;
    SiftStatus::Ok
}
pub(crate) struct PgLookupNextRowArgs<'a0, 'a1, 'a2> {
    pub(crate) ptr: *mut LookupPgCtx,
    pub(crate) sp_p: *const CScopeSpec,
    pub(crate) k: i32,
    pub(crate) map_keys: *const Datum,
    pub(crate) nmap: i32,
    pub(crate) ik: *mut i64,
    pub(crate) tk: *mut Datum,
    pub(crate) ov: *mut Datum,
    pub(crate) on: *mut bool,
    pub(crate) used_bytes: &'a0 mut usize,
    pub(crate) budget: usize,
    pub(crate) status_out: &'a1 mut i32,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_lookup_next_row(
    PgLookupNextRowArgs {
        ptr,
        sp_p,
        k,
        map_keys,
        nmap,
        ik,
        tk,
        ov,
        on,
        used_bytes,
        budget,
        status_out,
        err,
    }: PgLookupNextRowArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (ctx, sp) = (&*ptr, &*sp_p);
        let lk = &*sp.lookups.add(k as usize);
        let old = switch_cx(ctx.lcx);
        let res = (|| -> Result<i32, SiftStatus> {
            let sl = child_next(ctx.cur_lps, err)?;
            if sl.is_null() {
                return Ok(0);
            }
            let nkeys = lk.nkeys.max(0) as usize;
            for j in 0..nkeys {
                let (d, isnull, typid, _, _) = slot_col(sl.cast(), (1 + j) as i32, err)?;
                if isnull {
                    return Ok(2);
                }
                let kind = lk.keys[j].kind;
                if kind == SCOPE_LKEY_DIM_INT || kind == SCOPE_LKEY_MEMBER {
                    let mut v = 0i64;
                    if !crate::host::sift_col_int_datum(typid, d, &mut v) {
                        return Ok(-1);
                    }
                    *ik.add(j) = v;
                } else {
                    if kind == SCOPE_LKEY_MAP_KEY && sp.map_each {
                        let mut hit = false;
                        for s in 0..(nmap.max(0) as usize) {
                            if eq2_coll(ctx.text_eq, lk.keys[j].coll, d, *map_keys.add(s), err)? {
                                hit = true;
                                break;
                            }
                        }
                        if !hit {
                            return Ok(2);
                        }
                    }
                    let (copied, ksz) = datum_copy(d, false, -1, err)?;
                    if *used_bytes + ksz > budget {
                        return Ok(-1);
                    }
                    *used_bytes += ksz;
                    *tk.add(j) = copied;
                }
            }
            let nout = lk.nout.max(0) as usize;
            for c in 0..nout {
                let (od, onull, _, _, _) = slot_col(sl.cast(), (1 + nkeys + c) as i32, err)?;
                *on.add(c) = onull;
                if onull {
                    *ov.add(c) = 0;
                } else {
                    let (copied, osz) = datum_copy(od, ctx.out_byval[c], ctx.out_len[c], err)?;
                    if !ctx.out_byval[c] {
                        if *used_bytes + osz > budget {
                            return Ok(-1);
                        }
                        *used_bytes += osz;
                    }
                    *ov.add(c) = copied;
                }
            }
            Ok(1)
        })();
        switch_cx(old.cast());
        match res {
            Ok(st_i) => {
                *status_out = st_i;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_init_groups(
    ptr: *mut LookupPgCtx,
    css: *mut sift_abi::PgCustomScanState,
    sp_p: *const CScopeSpec,
    nv_out: *mut Datum,
    nn_out: *mut bool,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    let (ctx, sp) = unsafe { (&mut *ptr, &*sp_p) };
    let cm = unsafe { css_meta(css) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let res = (|| -> Result<bool, SiftStatus> {
        let ng = sp.nlookup_groups.max(0) as usize;
        ctx.groups.clear();
        for lg in unsafe { sift_pg_base::guard::opt_slice(sp.lookup_groups, ng) } {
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
        for (s, lg) in unsafe { sift_pg_base::guard::opt_slice(sp.lookup_groups, ng) }
            .iter()
            .enumerate()
        {
            if !unsafe { (*sp.lookups.add(lg.lookup as usize)).left } || lg.has_map_key {
                continue;
            }
            let ne = unsafe { list_nth(cm.expr_list.cast(), ctx.expr_at) };
            ctx.expr_at += 1;
            let (val, isnull, _) =
                unsafe { init_and_eval_expr(cm.ps.cast(), ne.cast(), cm.ec, err)? };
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
    unsafe { switch_cx(old.cast()) };
    match res {
        Ok(ok) => {
            *ok_out = ok;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) struct PgLookupEvalMapNullArgs<'a0, 'a1, 'a2> {
    pub(crate) ptr: *mut LookupPgCtx,
    pub(crate) css: *mut sift_abi::PgCustomScanState,
    pub(crate) _sp: *const c_void,
    pub(crate) s: i32,
    pub(crate) _ms: i32,
    pub(crate) v_out: &'a0 mut Datum,
    pub(crate) n_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn pg_lookup_eval_map_null(
    PgLookupEvalMapNullArgs {
        ptr,
        css,
        _sp,
        s,
        _ms,
        v_out,
        n_out,
        err,
    }: PgLookupEvalMapNullArgs<'_, '_, '_>,
) -> SiftStatus {
    let ctx = unsafe { &mut *ptr };
    let cm = unsafe { css_meta(css) };
    let old = unsafe { switch_cx(ctx.lcx) };
    let ne = unsafe { list_nth(cm.expr_list.cast(), ctx.expr_at) };
    ctx.expr_at += 1;
    let res = unsafe { init_and_eval_expr(cm.ps.cast(), ne.cast(), cm.ec, err) }.and_then(
        |(val, isnull, _)| {
            let g = &ctx.groups[s as usize];
            let v = if isnull {
                0
            } else {
                unsafe { datum_copy(val, g.typbyval, g.typlen, err)?.0 }
            };
            Ok((v, isnull))
        },
    );
    unsafe { switch_cx(old.cast()) };
    match res {
        Ok((v, n)) => {
            *v_out = v;
            *n_out = n;
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
pub(crate) unsafe fn pg_lookup_text_hash(
    ptr: *const LookupPgCtx,
    coll: Oid,
    v: Datum,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ctx = &*ptr;
        match hash1_coll(ctx.text_hash, coll, v, err) {
            Ok(h) => {
                *out = h;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_text_eq(
    ptr: *const LookupPgCtx,
    coll: Oid,
    a: Datum,
    b: Datum,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let ctx = &*ptr;
        match eq2_coll(ctx.text_eq, coll, a, b, err) {
            Ok(eq) => {
                *out = eq;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_group_hash(
    ptr: *const LookupPgCtx,
    s: i32,
    v: Datum,
    out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = &(&*ptr).groups[s as usize];
        match hash1_coll(g.hash, g.coll, v, err) {
            Ok(h) => {
                *out = h;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_group_eq(
    ptr: *const LookupPgCtx,
    s: i32,
    a: Datum,
    b: Datum,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g = &(&*ptr).groups[s as usize];
        match eq2_coll(g.eq, g.coll, a, b, err) {
            Ok(eq) => {
                *out = eq;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_dict_text(
    sc: *const sift_abi::HostScope,
    code: u32,
    out: &mut Datum,
    found: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let sv = scope_view(sc);
        match scope_dict_text(sv.meta, code, err) {
            Ok(Some(d)) => {
                *out = d;
                *found = true;
                SiftStatus::Ok
            }
            Ok(None) => {
                *found = false;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
pub(crate) unsafe fn pg_lookup_emit_zero(
    sp: *const CScopeSpec,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe { emit_zero_row(arg, &*sp, key, false, err) } {
        Ok(()) => SiftStatus::Ok,
        Err(st) => st,
    }
}
pub(crate) struct PgLookupEmitBucketArgs {
    pub(crate) bucket: i32,
    pub(crate) member_id: i64,
    pub(crate) dv: *const Datum,
    pub(crate) dn: *const bool,
    pub(crate) lv: *const Datum,
    pub(crate) ln: *const bool,
    pub(crate) aggs: *const ScopeAggAccC,
    pub(crate) _emit_fn: *const c_void,
    pub(crate) arg: *mut sift_abi::PgCustomScanState,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pg_lookup_emit_bucket(
    sp_p: *const CScopeSpec,
    ext_p: *const CSiftScopeDimExt,
    key: Datum,
    grain: u32,
    float_meas: SiftMeasMaskC,
    grp_rep: i32,
    PgLookupEmitBucketArgs {
        bucket,
        member_id,
        dv,
        dn,
        lv,
        ln,
        aggs,
        _emit_fn,
        arg,
        err,
    }: PgLookupEmitBucketArgs,
) -> SiftStatus {
    unsafe {
        let sp = &*sp_p;
        let ext = ext_p.as_ref();
        let dv_sl = crate::guard::opt_slice(dv, sp.ngroup_dims.max(0) as usize);
        let dn_sl = crate::guard::opt_slice(dn, sp.ngroup_dims.max(0) as usize);
        let lv_sl = crate::guard::opt_slice(lv, sp.nlookup_groups.max(0) as usize);
        let ln_sl = crate::guard::opt_slice(ln, sp.nlookup_groups.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);
        match emit_lookup_bucket(
            arg,
            sp,
            ext,
            key,
            grain,
            float_meas,
            EmitLookupBucketArgs {
                grp_rep,
                bucket,
                member_id,
                dv: dv_sl,
                dn: dn_sl,
                lv: lv_sl,
                ln: ln_sl,
                aggs: aggs_sl,
                err,
            },
        ) {
            Ok(()) => SiftStatus::Ok,
            Err(st) => st,
        }
    }
}
pub(crate) struct PgScopeReadMemberCbArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    pub(crate) sc: *mut sift_abi::HostScope,
    pub(crate) sp: *const CScopeSpec,
    pub(crate) grain: u32,
    pub(crate) w: &'a0 ScopeMonthWindowC,
    pub(crate) key: i64,
    pub(crate) cb_fn: unsafe extern "C" fn(*mut c_void, *const SiftScopeCubeAccC, i64, i32),
    pub(crate) cb_arg: *mut c_void,
    pub(crate) keys_read: &'a1 mut u64,
    pub(crate) inexact: &'a2 mut bool,
    pub(crate) fallback: &'a3 mut *const c_char,
    pub(crate) ok_out: &'a4 mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn pg_scope_read_member_cb(
    PgScopeReadMemberCbArgs {
        sc,
        sp,
        grain,
        w,
        key,
        cb_fn,
        cb_arg,
        keys_read,
        inexact,
        fallback,
        ok_out,
        err,
    }: PgScopeReadMemberCbArgs<'_, '_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (mut kr, mut inex) = (*keys_read, *inexact);
        let mut cb = |c: &SiftScopeCubeAccC, eid: i64, mo: i32, _eb: &mut sift_abi::SiftErrBuf| {
            cb_fn(cb_arg, c, eid, mo);
            Ok(())
        };
        let res = read_member(
            sc, &*sp, grain, w, key, None, None, &mut kr, &mut inex, fallback, &mut cb, err,
        );
        *keys_read = kr;
        *inexact |= inex;
        match res {
            Ok(ok) => {
                *ok_out = ok;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    }
}
