use crate::f2::scope::common::{Datum, Oid, ScopeAggAccC};
use crate::scope::exec::run::abi::CSiftScopeDimExt;
use crate::scope::exec::run::exec::{emit_lookup_bucket, emit_zero_row};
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
use sift_f2_agg::scope::merge_lookup::{SCOPE_LKEY_DIM_INT, SCOPE_LKEY_MAP_KEY, SCOPE_LKEY_MEMBER};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_host::SiftError;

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
) -> Result<(), SiftError> {
    unsafe {
        let cm = css_meta(css);
        let lcx = pg_mcxt_create(ptr::null_mut(), c"sift agg scope lookup".as_ptr())?;
        let (eq, hash, _, _, ok) = match type_ops(TEXTOID) {
            Ok(v) => v,
            Err(e) => {
                pg_mcxt_delete(lcx);
                return Err(e);
            }
        };
        let layout = crate::scope::exec::run::abi::scope_input_layout(&*sp, cm.nps, cm.nexprs);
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
        *budget = crate::c::sift_host_mem_budget_bytes(0, 1, 2);
        *out = Box::into_raw(ctx).cast();
        Ok(())
    }
}

pub(crate) unsafe fn pg_lookup_ctx_free(ptr: *mut LookupPgCtx) {
    unsafe {
        if let Some(ctx) = sift_pg_base::guard::take_raw_box(ptr) {
            pg_mcxt_delete(ctx.lcx);
        }
    }
}

pub(crate) unsafe fn pg_lookup_map_keys_init(
    ptr: *mut LookupPgCtx,
    sp_p: *const CScopeSpec,
    out: *mut Datum,
) -> Result<(), SiftError> {
    unsafe {
        let (ctx, sp) = (&*ptr, &*sp_p);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.lcx);
        let res = (|| {
            for s in 0..(sp.nmap_active.max(0) as usize) {
                let entry = list_nth(sp.map_meas.cast(), s as i32);
                let (s_p, s_len) = list_str(entry.cast(), 2);
                *out.add(s) = cstring_to_text(s_p, s_len as i32)?;
            }
            Ok(())
        })();
        drop(_mcxt);
        res
    }
}

pub(crate) unsafe fn pg_lookup_begin_table(
    ptr: *mut LookupPgCtx,
    css: *mut sift_abi::PgCustomScanState,
    sp_p: *const CScopeSpec,
    k: i32,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (ctx, sp) = (&mut *ptr, &*sp_p);
        let lk = &*sp.lookups.add(k as usize);
        let cm = css_meta(css);
        let lps = list_nth(cm.ps_list.cast(), ctx.layout.ps_lookups.0 + k);
        let nout = lk.nout.max(0) as usize;
        ctx.out_len.resize(nout, 0);
        ctx.out_byval.resize(nout, false);
        let natts = crate::scope::exec::run::pg::output_attrs(
            lps.cast(),
            lk.nkeys,
            &mut ctx.out_len,
            &mut ctx.out_byval,
        )?;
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
        Ok(())
    }
}

pub(crate) unsafe fn pg_lookup_next_row(
    ptr: *mut LookupPgCtx,
    sp_p: *const CScopeSpec,
    k: i32,
    map_keys: *const Datum,
    nmap: i32,
    ik: *mut i64,
    tk: *mut Datum,
    ov: *mut Datum,
    on: *mut bool,
    used_bytes: &mut usize,
    budget: usize,
    status_out: &mut i32,
) -> Result<(), SiftError> {
    unsafe {
        let (ctx, sp) = (&*ptr, &*sp_p);
        let lk = &*sp.lookups.add(k as usize);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.lcx);
        let res = (|| -> Result<i32, SiftError> {
            let sl = child_next(ctx.cur_lps)?;
            if sl.is_null() {
                return Ok(0);
            }
            let nkeys = lk.nkeys.max(0) as usize;
            for j in 0..nkeys {
                let (d, isnull, typid, _, _) = slot_col(sl.cast(), (1 + j) as i32)?;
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
                            if eq2_coll(ctx.text_eq, lk.keys[j].coll, d, *map_keys.add(s))? {
                                hit = true;
                                break;
                            }
                        }
                        if !hit {
                            return Ok(2);
                        }
                    }
                    let (copied, ksz) = datum_copy(d, false, -1)?;
                    if *used_bytes + ksz > budget {
                        return Ok(-1);
                    }
                    *used_bytes += ksz;
                    *tk.add(j) = copied;
                }
            }
            let nout = lk.nout.max(0) as usize;
            for c in 0..nout {
                let (od, onull, _, _, _) = slot_col(sl.cast(), (1 + nkeys + c) as i32)?;
                *on.add(c) = onull;
                if onull {
                    *ov.add(c) = 0;
                } else {
                    let (copied, osz) = datum_copy(od, ctx.out_byval[c], ctx.out_len[c])?;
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
        drop(_mcxt);
        *status_out = res?;
        Ok(())
    }
}

pub(crate) unsafe fn pg_lookup_init_groups(
    ptr: *mut LookupPgCtx,
    sp_p: *const CScopeSpec,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (ctx, sp) = (&mut *ptr, &*sp_p);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.lcx);
        let res = (|| -> Result<bool, SiftError> {
            let ng = sp.nlookup_groups.max(0) as usize;
            ctx.groups.clear();
            for lg in sift_pg_base::guard::opt_slice(sp.lookup_groups, ng) {
                let (eq, hash, typlen, typbyval, ok) = type_ops(lg.r#type)?;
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
            Ok(true)
        })();
        drop(_mcxt);
        *ok_out = res?;
        Ok(())
    }
}

pub(crate) unsafe fn pg_lookup_eval_null(
    ptr: *mut LookupPgCtx,
    css: *mut sift_abi::PgCustomScanState,
    s: i32,
    v_out: &mut Datum,
    n_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let ctx = &mut *ptr;
        let cm = css_meta(css);
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.lcx);
        let ne = list_nth(cm.expr_list.cast(), ctx.expr_at);
        ctx.expr_at += 1;
        let res =
            init_and_eval_expr(cm.ps.cast(), ne.cast(), cm.ec).and_then(|(val, isnull, _)| {
                let g = &ctx.groups[s as usize];
                let v = if isnull {
                    0
                } else {
                    datum_copy(val, g.typbyval, g.typlen)?.0
                };
                Ok((v, isnull))
            });
        drop(_mcxt);
        (*v_out, *n_out) = res?;
        Ok(())
    }
}

pub(crate) unsafe fn pg_lookup_text_hash(
    ptr: *const LookupPgCtx,
    coll: Oid,
    v: Datum,
    out: &mut u32,
) -> Result<(), SiftError> {
    *out = unsafe { hash1_coll((*ptr).text_hash, coll, v) }?;
    Ok(())
}

pub(crate) unsafe fn pg_lookup_text_eq(
    ptr: *const LookupPgCtx,
    coll: Oid,
    a: Datum,
    b: Datum,
    out: &mut bool,
) -> Result<(), SiftError> {
    *out = unsafe { eq2_coll((*ptr).text_eq, coll, a, b) }?;
    Ok(())
}

pub(crate) unsafe fn pg_lookup_group_hash(
    ptr: *const LookupPgCtx,
    s: i32,
    v: Datum,
    out: &mut u32,
) -> Result<(), SiftError> {
    let g = unsafe { &(&*ptr).groups[s as usize] };
    *out = unsafe { hash1_coll(g.hash, g.coll, v) }?;
    Ok(())
}

pub(crate) unsafe fn pg_lookup_group_eq(
    ptr: *const LookupPgCtx,
    s: i32,
    a: Datum,
    b: Datum,
    out: &mut bool,
) -> Result<(), SiftError> {
    let g = unsafe { &(&*ptr).groups[s as usize] };
    *out = unsafe { eq2_coll(g.eq, g.coll, a, b) }?;
    Ok(())
}

pub(crate) unsafe fn pg_lookup_dict_text(
    sc: *const sift_abi::HostScope,
    code: u32,
    out: &mut Datum,
    found: &mut bool,
) -> Result<(), SiftError> {
    let sv = unsafe { scope_view(sc) };
    match unsafe { scope_dict_text(sv.meta, code) }? {
        Some(d) => {
            *out = d;
            *found = true;
        }
        None => *found = false,
    }
    Ok(())
}

pub(crate) unsafe fn pg_lookup_emit_zero(
    sp: *const CScopeSpec,
    key: Datum,
    _emit_fn: *const c_void,
    arg: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe { emit_zero_row(arg, &*sp, key, false) }
}

pub(crate) unsafe fn pg_lookup_emit_bucket(
    sp_p: *const CScopeSpec,
    ext_p: *const CSiftScopeDimExt,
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
    arg: *mut sift_abi::PgCustomScanState,
) -> Result<(), SiftError> {
    unsafe {
        let sp = &*sp_p;
        let ext = ext_p.as_ref();
        let dv_sl = crate::guard::opt_slice(dv, sp.ngroup_dims.max(0) as usize);
        let dn_sl = crate::guard::opt_slice(dn, sp.ngroup_dims.max(0) as usize);
        let lv_sl = crate::guard::opt_slice(lv, sp.nlookup_groups.max(0) as usize);
        let ln_sl = crate::guard::opt_slice(ln, sp.nlookup_groups.max(0) as usize);
        let aggs_sl = crate::guard::opt_slice(aggs, sp.naggs.max(0) as usize);
        emit_lookup_bucket(
            arg, sp, ext, key, grain, float_meas, grp_rep, bucket, member_id, dv_sl, dn_sl, lv_sl,
            ln_sl, aggs_sl,
        )
    }
}

pub(crate) unsafe fn pg_scope_read_member_cb(
    sc: *mut sift_abi::HostScope,
    sp: *const CScopeSpec,
    grain: u32,
    w: &ScopeMonthWindowC,
    key: i64,
    filter_members: Option<&[i64]>,
    cb_fn: unsafe extern "C" fn(*mut c_void, *const SiftScopeCubeAccC, i64, i32),
    cb_arg: *mut c_void,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: &mut *const c_char,
    ok_out: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let (mut kr, mut inex) = (*keys_read, *inexact);
        let mut cb = |c: &SiftScopeCubeAccC, eid: i64, mo: i32| {
            cb_fn(cb_arg, c, eid, mo);
            Ok(())
        };
        let res = read_member(
            sc,
            &*sp,
            grain,
            w,
            key,
            filter_members,
            None,
            None,
            &mut kr,
            &mut inex,
            fallback,
            &mut cb,
        );
        *keys_read = kr;
        *inexact |= inex;
        *ok_out = res?;
        Ok(())
    }
}
