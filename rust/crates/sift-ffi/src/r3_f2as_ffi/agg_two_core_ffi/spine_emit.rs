//! Two-level preagg key emission, jexpr evaluation, and spine probe helpers.

use super::spine::*;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;
use crate::agg2_planner_ffi::star_probe::{
    sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str,
};
use crate::f2d_storage_ffi::abi_structs::CSiftColSchema;
use crate::f2d_storage_ffi::hybrid_ops_ffi::CSiftZone;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2e_f2agg_ffi::preagg_dist::{
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_read_zones, sift_agg_preagg_zone_const_part_ok,
};
use crate::f2e_f2agg_ffi::preagg_elem::sift_agg_preagg_dict_str_vec;
use crate::f2e_f2agg_ffi::preagg_elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, sift_agg_preagg_range_set_period_row,
    sift_agg_preagg_star_vec_type,
};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::flip5_agg_exec::ht::sift_hash_bytes;
use crate::r3_aex_ffi::agg_tail_ffi::sift_agg_rdim_shift_interval;
use crate::r3_aex_ffi::two_hash::{CTwoHash, sift_rs_two_hash_collect, sift_rs_two_hash_probe};
use crate::r3_f2as_ffi::{err_failed, err_status, sift_host_pg_mcxt_reset};

use super::abi::{
    CInterval, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx, CTwoSpineProbeEntry, TWO_COLT_DATE,
    TWO_KEY_ATTR, TWO_KEY_CONST, TWO_KEY_DERIVE, TWO_KEY_DIM, TWO_KEY_ELEM, TWO_KEY_JEXPR,
    TWO_KEY_MONTH, TWO_KEY_RDIM_PAY, TWO_KEY_SHIFTED_MONTH, TWO_KEY_SPINE, TWO_MAX_COLS,
    TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_PG_FLOAT4OID, TWO_PG_INT2OID, TWO_STAR_MAX_KEYS,
    TWO_SVEC_BOOL, TWO_SVEC_DATUM, TWO_SVEC_F64, TWO_SVEC_I32, TWO_SVEC_STRVIEW, TWO_VEC_WORDS,
    cell_day, offer_leaf, vec_cell_size, vstr_bytes, vstr_make, zone_has_int_range,
};
use super::pg::{
    sift_agg_vec_type_of, sift_f2pg_two_eval_expr, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_slot_op, sift_f2pg_two_tupdesc_atttypid,
};

/// Writes an integer/bool value into `v` at index `n` and sets its validity bit (`sift_two_put_int`).
///
/// # Safety
/// `v` and its buffers must cover index `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_put_int(v: *mut CSiftVec, n: u32, x: i64) {
    if v.is_null() {
        return;
    }
    // SAFETY: caller guarantees `v` and buffers cover `n`.
    unsafe {
        let vr = &mut *v;
        let nu = n as usize;
        match vr.r#type {
            TWO_SVEC_I32 => *vr.data.cast::<i32>().add(nu) = x as i32,
            TWO_SVEC_BOOL => *vr.data.cast::<u8>().add(nu) = u8::from(x != 0),
            _ => *vr.data.cast::<i64>().add(nu) = x,
        }
        *vr.valid.add(nu >> 6) |= 1u64 << (n & 63);
    }
}

pub(crate) unsafe fn two_preagg_put_attr_val(
    o: &CSiftF2GranOffer,
    pb: &CTwoPartBind,
    grp: &CSiftPreaggGroupHdr,
    dim: c_int,
    zleaf: c_int,
    zones: *const CSiftZone,
    v: *mut CSiftVec,
    n: u32,
) {
    // SAFETY: `v`, `pb`, `zones`, and `o.gd` are valid when referenced.
    unsafe {
        if dim >= 0 {
            let du = dim as usize;
            if ((grp.dim_null_mask >> (du as u32)) & 1) != 0 {
                return;
            }
            if (*v).r#type == TWO_SVEC_STRVIEW {
                sift_agg_preagg_dict_str_vec(v, &pb.dict[du], grp.keys[du], n);
                *(*v).valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
            } else {
                let cd =
                    &*(&(*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc);
                let val = if cd.dim_kind[du] == TWO_PDIM_DATE_DAY {
                    i64::from(cell_day(cd, grp, du))
                } else {
                    grp.keys[du]
                };
                sift_two_put_int(v, n, val);
            }
        } else if zleaf >= 0 {
            let z = &*zones.add(o.g as usize);
            let nrows = crate::f2e_f2agg_ffi::abi_readers::gd_nrows(o.gd.cast::<c_void>());
            if z.nnull != nrows {
                sift_two_put_int(v, n, z.lo_bits as i64);
            }
        }
    }
}

/// Gathers one payload value from star dimension `dim` at 1-based row `row1` into `v[n]` (`sift_two_put_payload`).
///
/// # Safety
/// `dim` and `v` must be valid pointers covering `row1` and `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_put_payload(
    dim: *const CSiftStarDim,
    row1: u32,
    pay: c_int,
    v: *mut CSiftVec,
    n: u32,
) {
    if row1 == 0 || dim.is_null() || v.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `dim`, `v`, `pay`, `row1`, and `n`.
    unsafe {
        let vr = &mut *v;
        let nu = n as usize;
        let mut nn = [0u64; TWO_VEC_WORDS];
        if vr.r#type == TWO_SVEC_STRVIEW {
            let mut sv = CTwoKeyValue::default();
            sift_star_gather_str(
                dim,
                pay,
                &row1,
                1,
                (&mut sv as *mut CTwoKeyValue).cast(),
                nn.as_mut_ptr(),
            );
            if (nn[0] & 1) == 0 {
                return;
            }
            ptr::write_unaligned(vr.data.cast::<CTwoKeyValue>().add(nu), sv);
            *vr.valid.add(nu >> 6) |= 1u64 << (n & 63);
        } else {
            let mut val = 0u64;
            sift_star_gather_bits(dim, pay, &row1, 1, &mut val, nn.as_mut_ptr());
            if (nn[0] & 1) == 0 {
                return;
            }
            if vr.r#type == TWO_SVEC_F64 {
                *vr.data.cast::<f64>().add(nu) = f64::from_bits(val);
                *vr.valid.add(nu >> 6) |= 1u64 << (n & 63);
            } else if vr.r#type == TWO_SVEC_DATUM {
                if (*dim).shape.pcls[pay as usize] == SSC_STR {
                    sift_star_gather_datum(dim, pay, &row1, 1, &mut val, nn.as_mut_ptr());
                    if (nn[0] & 1) == 0 {
                        return;
                    }
                }
                *vr.data.cast::<usize>().add(nu) = val as usize;
                *vr.valid.add(nu >> 6) |= 1u64 << (n & 63);
            } else {
                sift_two_put_int(v, n, val as i64);
            }
        }
    }
}

pub(crate) unsafe fn two_preagg_bind_jexpr_part(
    ctx: &CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    cd: *const CSiftPreaggCubeDesc,
    pb: &mut CTwoPartBind,
    score_io: &mut c_int,
) -> bool {
    // SAFETY: `o`, `cd` are valid.
    unsafe {
        let offer = &*o;
        for i in 0..(ctx.sp.njattr.max(0) as usize) {
            let raw = ctx.sp.jattr[i].raw_leaf;
            let phys = offer_leaf(offer, raw);
            let is_str = ctx.sp.jattr[i].is_str;
            let kind = if is_str {
                SIFT_PDIM_DICT32
            } else {
                SIFT_PDIM_INT64
            };
            let mut d = sift_agg_preagg_find_dim_kind(cd, phys, u32::from(kind));
            if d < 0 && !is_str && ctx.sp.jattr[i].typid == TWO_PG_DATEOID && raw >= 0 {
                let sc = &*offer.schema.cast::<CSiftColSchema>();
                if (*sc.cols.add(raw as usize)).r#type == TWO_COLT_DATE {
                    d = sift_agg_preagg_find_dim_kind(cd, phys, u32::from(TWO_PDIM_DATE_DAY));
                }
            }
            pb.jattr_dim[i] = -1;
            pb.jattr_zleaf[i] = -1;
            if d >= 0 {
                pb.jattr_dim[i] = d;
            } else if !is_str && sift_agg_preagg_zone_const_part_ok(o, raw, phys) {
                pb.jattr_zleaf[i] = phys;
                *score_io += 50;
            } else {
                return false;
            }
        }
        true
    }
}

pub(crate) unsafe fn two_preagg_verify_jexpr_gran(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: `o` is valid.
    unsafe {
        let offer = &*o;
        for i in 0..(ctx.sp.njattr.max(0) as usize) {
            let phys = ctx.pb.jattr_zleaf[i];
            if phys < 0 {
                continue;
            }
            if offer.gd.is_null() {
                return false;
            }
            if sift_f2_exc_has(ctx.pb.pbind.exc.cast(), ctx.pb.pbind.nexc, offer.g, phys) {
                return false;
            }
            if !ctx.pb.jattr_zones_done[i] {
                ctx.pb.jattr_zones[i] =
                    sift_agg_preagg_read_zones(o, ctx.pcx, phys).cast::<CSiftZone>();
                ctx.pb.jattr_zones_done[i] = true;
            }
            if ctx.pb.jattr_zones[i].is_null() {
                return false;
            }
            let z = &*ctx.pb.jattr_zones[i].add(offer.g as usize);
            let nrows = crate::f2e_f2agg_ffi::abi_readers::gd_nrows(offer.gd.cast::<c_void>());
            if z.nnull != nrows
                && (z.nnull != 0 || !zone_has_int_range(z) || z.lo_bits != z.hi_bits)
            {
                return false;
            }
        }
        true
    }
}

unsafe fn eval_two_jexpr(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    jidx: usize,
    cx: *mut HostMemCtx,
    put_vec: *mut CSiftVec,
    put_n: u32,
    put_typid: u32,
    isnull: &mut bool,
    err: *mut SiftErrBuf,
) -> u64 {
    let nin = ctx.sp.jexpr[jidx].nin.max(0) as usize;
    let pg = ctx.sp.jexpr[jidx].pg;
    let mut in_v = [CSiftVec {
        data: ptr::null_mut(),
        valid: ptr::null_mut(),
        len: 0,
        r#type: 0,
        all_valid: false,
        dense: true,
        typbyval: false,
        typlen: 0,
        typid: 0,
        ..unsafe { core::mem::zeroed() }
    }; TWO_MAX_COLS];
    let mut in_p = [ptr::null::<CSiftVec>(); TWO_MAX_COLS];
    let mut valid = [[0u64; 1]; TWO_MAX_COLS];
    let mut buf = [CTwoKeyValue::default(); TWO_MAX_COLS];
    // SAFETY: `ctx.u->pipe` and `ctx.pb` are valid.
    unsafe {
        for c in 0..nin {
            in_v[c].data = (&raw mut buf[c]).cast::<c_void>();
            in_v[c].valid = valid[c].as_mut_ptr();
            in_v[c].len = 1;
            in_v[c].dense = true;
            in_v[c].r#type = sift_agg_vec_type_of(ctx.sp.jexpr[jidx].in_typid[c]);
            let dim = ctx.sp.jexpr[jidx].in_dim[c];
            let idx = ctx.sp.jexpr[jidx].in_idx[c];
            if dim < 0 {
                let a = idx as usize;
                two_preagg_put_attr_val(
                    o,
                    &ctx.pb,
                    grp,
                    ctx.pb.jattr_dim[a],
                    ctx.pb.jattr_zleaf[a],
                    ctx.pb.jattr_zones[a],
                    &raw mut in_v[c],
                    0,
                );
            } else {
                let du = dim as usize;
                sift_two_put_payload(
                    (*(*ctx.u).pipe).dim[du],
                    ctx.lookup_row[du],
                    idx,
                    &raw mut in_v[c],
                    0,
                );
            }
            in_p[c] = &raw const in_v[c];
        }
        sift_f2pg_two_eval_expr(
            ctx,
            2,
            0,
            ptr::null_mut(),
            pg,
            in_p.as_ptr(),
            isnull,
            cx,
            put_vec,
            put_n,
            put_typid,
            err,
        )
    }
}

pub(crate) unsafe fn two_preagg_put_month_key(
    ctx: &CTwoPreaggCtx,
    grp: &CSiftPreaggGroupHdr,
    v: *mut CSiftVec,
    n: u32,
) {
    // SAFETY: `ctx.ext` and `ctx.u->pipe` are valid when referenced.
    unsafe {
        let mut iv_buf = CInterval::default();
        let mut iv: *const CInterval = ptr::null();
        if !ctx.ext.is_null() && (*ctx.ext).month_shifted && (*ctx.ext).month_iv_pay >= 0 {
            if !sift_agg_rdim_shift_interval(
                (*(*ctx.u).pipe).dim[ctx.range_dim as usize],
                (*ctx.ext).month_iv_pay,
                ctx.period_row,
                (&mut iv_buf as *mut CInterval).cast(),
            ) {
                return;
            }
            iv = &iv_buf;
        }
        let mut val = 0i64;
        if !crate::r3_f2as_ffi::agg_two_fold_ffi::par::two_preagg_cal_key(
            &ctx.pb,
            grp,
            ctx.ext,
            ctx.has_const_month,
            ctx.const_month,
            iv,
            &mut val,
        ) {
            return;
        }
        sift_two_put_int(v, n, val);
    }
}

/// Evaluates constant outer keys once during ctx init (`two_preagg_const_keys`).
///
/// # Safety
/// `ctx` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_two_preagg_const_keys(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _ = crate::ffi_guard!(err, {
        if ctx.is_null() {
            return Ok(());
        }
        // SAFETY: `ctx` checked non-null.
        unsafe {
            let cr = &mut *ctx;
            if cr.ext.is_null() {
                return Ok(());
            }
            let nkeys = (*cr.outer_spec).nkeys as usize;
            for i in 0..nkeys {
                let kp = (*cr.ext).keys[i];
                if kp.kind == TWO_KEY_CONST {
                    let c = (*cr.ext).consts[kp.idx as usize];
                    let mut valid = 0u64;
                    let mut key = *cr.keyvec[i];
                    key.data = (&raw mut cr.sp.const_key[i]).cast::<c_void>();
                    key.valid = &raw mut valid;
                    let mut isnull = false;
                    let typid = (*(*cr.outer_spec).key.add(i)).typid;
                    sift_f2pg_two_eval_expr(
                        cr,
                        1,
                        0,
                        c as *mut c_void,
                        ptr::null_mut(),
                        ptr::null(),
                        &mut isnull,
                        ptr::null_mut(),
                        &raw mut key,
                        0,
                        typid,
                        err,
                    );
                    if err_failed(err) {
                        return Ok(());
                    }
                    if !isnull {
                        cr.sp.const_valid |= 1u32 << (i as u32);
                    }
                }
            }
        }
        Ok(())
    });
    err_status(err)
}

pub(crate) unsafe fn two_preagg_put_ext_keys(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    sp_slot: *mut c_void,
    n: u32,
    staged: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `ctx.ext`, `ctx.outer_spec`, `ctx.keyvec` are valid.
    unsafe {
        let ext = &*ctx.ext;
        let nkeys = (*ctx.outer_spec).nkeys as usize;
        for i in 0..nkeys {
            if ((staged >> (i as u32)) & 1) != 0 {
                continue;
            }
            let kp = ext.keys[i];
            let v = ctx.keyvec[i];
            match kp.kind {
                TWO_KEY_SPINE => {
                    if !sp_slot.is_null() {
                        let mut isnull = false;
                        let typid = (*(*ctx.outer_spec).key.add(i)).typid;
                        let bcx = ctx.sp.batch_cx;
                        sift_f2pg_two_eval_expr(
                            ctx,
                            0,
                            i as c_int,
                            sp_slot,
                            ptr::null_mut(),
                            ptr::null(),
                            &mut isnull,
                            bcx,
                            v,
                            n,
                            typid,
                            err,
                        );
                        if err_failed(err) {
                            return;
                        }
                    }
                }
                TWO_KEY_CONST => {
                    if ((ctx.sp.const_valid >> (i as u32)) & 1) != 0 {
                        let w = vec_cell_size((*v).r#type);
                        ptr::copy_nonoverlapping(
                            (&raw const ctx.sp.const_key[i]).cast::<u8>(),
                            (*v).data.cast::<u8>().add((n as usize) * w),
                            w,
                        );
                        *(*v).valid.add((n as usize) >> 6) |= 1u64 << (n & 63);
                    }
                }
                TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => {
                    two_preagg_put_month_key(ctx, grp, v, n);
                }
                TWO_KEY_ATTR => {
                    two_preagg_put_attr_val(
                        o,
                        &ctx.pb,
                        grp,
                        ctx.pb.attr_dim[i],
                        ctx.pb.attr_zleaf[i],
                        ctx.pb.attr_zones[i],
                        v,
                        n,
                    );
                }
                TWO_KEY_DIM => {
                    let du = kp.dim as usize;
                    sift_two_put_payload(
                        (*(*ctx.u).pipe).dim[du],
                        ctx.lookup_row[du],
                        kp.pay,
                        v,
                        n,
                    );
                }
                TWO_KEY_JEXPR | TWO_KEY_DERIVE => {
                    let mut isnull = false;
                    let jidx = ctx.sp.key_jexpr[i] as usize;
                    let bcx = ctx.sp.batch_cx;
                    let typid = (*(*ctx.outer_spec).key.add(i)).typid;
                    let _ = eval_two_jexpr(ctx, o, grp, jidx, bcx, v, n, typid, &mut isnull, err);
                    if err_failed(err) {
                        return;
                    }
                }
                TWO_KEY_ELEM => {
                    if v == &raw mut ctx.kv_buf[i] {
                        let d = ctx.pb.cdim[kp.idx as usize];
                        if d >= 0 && ((grp.dim_null_mask >> (d as u32)) & 1) == 0 {
                            sift_two_put_int(v, n, grp.keys[d as usize]);
                        }
                    }
                }
                _ => {}
            }
        }
        if ctx.has_period_row {
            sift_agg_preagg_range_set_period_row(
                (*(*ctx.u).pipe).dim[ctx.range_dim as usize].cast::<c_void>(),
                ctx.period_row,
                ctx.rpay.as_ptr(),
                (*ctx.outer_spec).nkeys,
                ctx.rvec.as_mut_ptr(),
                ctx.rvalid.as_mut_ptr(),
                n,
            );
        }
    }
}

unsafe fn extract_spine_key(
    ctx: &CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    s: usize,
    vtype: u32,
    val: &mut CTwoKeyValue,
    ok: &mut u64,
) -> bool {
    // SAFETY: `ctx.ext`, `ctx.u->pipe`, `ctx.pb` are valid.
    unsafe {
        let kp = (*ctx.ext).spine_keys[s];
        let mut tmp: CSiftVec = core::mem::zeroed();
        tmp.data = (val as *mut CTwoKeyValue).cast::<c_void>();
        tmp.valid = ok as *mut u64;
        tmp.dense = true;
        tmp.r#type = vtype;
        *ok = 0;
        match kp.kind {
            TWO_KEY_RDIM_PAY => {
                let rdim = (*(*ctx.u).pipe).dim[ctx.range_dim as usize];
                let dr = ctx.period_row + 1;
                let mut nn = [0u64; TWO_VEC_WORDS];
                if vtype == TWO_SVEC_STRVIEW {
                    sift_star_gather_str(
                        rdim,
                        kp.idx,
                        &dr,
                        1,
                        (val as *mut CTwoKeyValue).cast(),
                        nn.as_mut_ptr(),
                    );
                } else {
                    sift_star_gather_bits(
                        rdim,
                        kp.idx,
                        &dr,
                        1,
                        val.words.as_mut_ptr(),
                        nn.as_mut_ptr(),
                    );
                }
                *ok = nn[0] & 1;
                true
            }
            TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => {
                two_preagg_put_month_key(ctx, grp, &raw mut tmp, 0);
                true
            }
            TWO_KEY_ATTR => {
                two_preagg_put_attr_val(
                    o,
                    &ctx.pb,
                    grp,
                    ctx.pb.spine_attr_dim[s],
                    ctx.pb.spine_attr_zleaf[s],
                    ctx.pb.spine_attr_zones[s],
                    &raw mut tmp,
                    0,
                );
                true
            }
            TWO_KEY_DIM => {
                let du = kp.dim as usize;
                sift_two_put_payload(
                    (*(*ctx.u).pipe).dim[du],
                    ctx.lookup_row[du],
                    kp.pay,
                    &raw mut tmp,
                    0,
                );
                true
            }
            TWO_KEY_ELEM => {
                let d = ctx.pb.cdim[kp.idx as usize];
                if d >= 0 && ((grp.dim_null_mask >> (d as u32)) & 1) == 0 {
                    let du = d as usize;
                    if vtype == TWO_SVEC_STRVIEW {
                        sift_agg_preagg_dict_str_vec(
                            &raw mut tmp,
                            &ctx.pb.dict[du],
                            grp.keys[du],
                            0,
                        );
                    } else if vtype == TWO_SVEC_I32 {
                        val.words[0] = (grp.keys[du] as i32 as u32) as u64;
                    } else if vtype == TWO_SVEC_BOOL {
                        val.words[0] = u64::from(grp.keys[du] != 0);
                    } else {
                        val.words[0] = grp.keys[du] as u64;
                    }
                    *ok = 1;
                }
                true
            }
            _ => false,
        }
    }
}

pub(crate) unsafe fn two_preagg_probe_spine(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `ctx.ext`, `ctx.sp.probe_slot`, `ctx.sp.hash` are valid.
    unsafe {
        let mut old: *mut HostMemCtx = ptr::null_mut();
        sift_f2pg_two_slot_op(ctx, 0, 0, 0, false, ptr::null(), 0, &mut old, err);
        if err_failed(err) {
            return;
        }
        let n_sk = (*ctx.ext).n_spine_keys.max(0) as usize;
        for s in 0..n_sk {
            let kp = (*ctx.ext).spine_keys[s];
            let att = c_int::from(kp.attno);
            if att < 1 {
                continue;
            }
            if kp.kind == TWO_KEY_CONST {
                let c = (*ctx.ext).consts[kp.idx as usize];
                sift_f2pg_two_slot_op(ctx, 1, att, 0, false, c, 0, &mut old, err);
                if err_failed(err) {
                    return;
                }
                continue;
            }
            if kp.kind == TWO_KEY_JEXPR || kp.kind == TWO_KEY_DERIVE {
                let mut isnull = false;
                let jidx = ctx.sp.spine_jexpr[s] as usize;
                let d = eval_two_jexpr(
                    ctx,
                    o,
                    grp,
                    jidx,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    0,
                    0,
                    &mut isnull,
                    err,
                );
                if err_failed(err) {
                    return;
                }
                sift_f2pg_two_slot_op(ctx, 2, att, d, isnull, ptr::null(), 0, &mut old, err);
                continue;
            }
            let typid = sift_f2pg_two_tupdesc_atttypid((*ctx.ext).arm_desc, att);
            let vt = match kp.kind {
                TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => sift_agg_vec_type_of(typid),
                TWO_KEY_ELEM => ctx.ev[kp.idx as usize].r#type,
                TWO_KEY_RDIM_PAY => sift_agg_preagg_star_vec_type(
                    (*(*ctx.u).pipe).dim[ctx.range_dim as usize].cast::<c_void>(),
                    kp.idx,
                ),
                _ => sift_agg_vec_type_of(typid),
            };
            let mut val = CTwoKeyValue::default();
            let mut ok = 0u64;
            if extract_spine_key(ctx, o, grp, s, vt, &mut val, &mut ok) {
                if ok == 0 {
                    sift_f2pg_two_slot_op(ctx, 2, att, 0, true, ptr::null(), 0, &mut old, err);
                } else if vt == TWO_SVEC_STRVIEW {
                    let (bp, blen) = vstr_bytes(&val);
                    sift_f2pg_two_slot_op(
                        ctx,
                        3,
                        att,
                        0,
                        false,
                        bp.cast::<c_void>(),
                        blen,
                        &mut old,
                        err,
                    );
                } else {
                    let datum = match vt {
                        TWO_SVEC_I32 => {
                            let x = val.words[0] as u32 as i32;
                            if typid == TWO_PG_INT2OID {
                                (x as i16 as i64) as u64
                            } else {
                                (x as i64) as u64
                            }
                        }
                        TWO_SVEC_BOOL => u64::from((val.words[0] as u8) != 0),
                        TWO_SVEC_F64 => {
                            if typid == TWO_PG_FLOAT4OID {
                                u64::from((f64::from_bits(val.words[0]) as f32).to_bits())
                            } else {
                                val.words[0]
                            }
                        }
                        _ => val.words[0],
                    };
                    sift_f2pg_two_slot_op(ctx, 2, att, datum, false, ptr::null(), 0, &mut old, err);
                }
                if err_failed(err) {
                    return;
                }
            }
        }
        sift_f2pg_two_slot_op(ctx, 4, 0, 0, false, ptr::null(), 0, &mut old, err);
        if !err_failed(err) {
            let _ = sift_rs_two_hash_probe(ctx.sp.hash.cast::<CTwoHash>(), ctx.sp.probe_slot, err);
        }
        sift_f2pg_two_slot_op(ctx, 5, 0, 0, false, ptr::null(), 0, &mut old, err);
    }
}

pub(crate) unsafe fn two_preagg_probe_spine_cached(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    rows_out: &mut *const i64,
    nmatch_out: &mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    if !ctx.sp.spine_cache_ok {
        return false;
    }
    // SAFETY: `ctx.ext` and `ctx.sp.probe_cache` are valid when `spine_cache_ok`.
    unsafe {
        let n_sk = (*ctx.ext).n_spine_keys.max(0) as usize;
        let mut vals = [CTwoKeyValue::default(); TWO_STAR_MAX_KEYS];
        let mut valid = 0u32;
        let mut h = 0u64;
        for s in 0..n_sk {
            let mut ok = 0u64;
            let vt = u32::from(ctx.sp.spine_key_type[s]);
            if !extract_spine_key(ctx, o, grp, s, vt, &mut vals[s], &mut ok) {
                return false;
            }
            if ok != 0 {
                let v = match vt {
                    TWO_SVEC_I32 => u64::from(vals[s].words[0] as u32),
                    TWO_SVEC_BOOL => u64::from((vals[s].words[0] as u8) != 0),
                    TWO_SVEC_STRVIEW => {
                        let (bp, blen) = vstr_bytes(&vals[s]);
                        sift_hash_bytes(bp.cast::<c_void>(), blen)
                    }
                    _ => vals[s].words[0],
                };
                valid |= 1u32 << (s as u32);
                h = fmix64(h ^ v).wrapping_add(s as u64);
            }
        }
        h = fmix64(h ^ u64::from(valid));
        let slot_idx = (h as usize) & (TWO_SPINE_CACHE_SLOTS - 1);
        let e = &*ctx.sp.probe_cache.add(slot_idx);
        if e.used && e.hash == h && e.valid == valid {
            let mut eq = true;
            for s in 0..n_sk {
                if ((valid >> (s as u32)) & 1) == 0 {
                    continue;
                }
                let vt = u32::from(ctx.sp.spine_key_type[s]);
                eq = match vt {
                    TWO_SVEC_I32 => (e.vals[s].words[0] as u32) == (vals[s].words[0] as u32),
                    TWO_SVEC_BOOL => {
                        ((e.vals[s].words[0] as u8) != 0) == ((vals[s].words[0] as u8) != 0)
                    }
                    TWO_SVEC_STRVIEW => {
                        let (ep, el) = vstr_bytes(&e.vals[s]);
                        let (vp, vl) = vstr_bytes(&vals[s]);
                        el == vl
                            && (vl == 0
                                || core::slice::from_raw_parts(ep, vl as usize)
                                    == core::slice::from_raw_parts(vp, vl as usize))
                    }
                    _ => e.vals[s].words[0] == vals[s].words[0],
                };
                if !eq {
                    break;
                }
            }
            if eq {
                sift_f2pg_two_rstat_inc(16, 1);
                *rows_out = ctx.sp.probe_rows.add(e.off as usize);
                *nmatch_out = e.count;
                return true;
            }
        }
        sift_f2pg_two_rstat_inc(17, 1);
        if ctx.sp.probe_rows_n >= TWO_SPINE_CACHE_MAX_ROWS {
            let _ = sift_host_pg_mcxt_reset(ctx.sp.probe_cache_cx, err);
            ctx.sp.probe_cache = sift_f2pg_two_mcxt_alloc(
                ctx.sp.probe_cache_cx,
                TWO_SPINE_CACHE_SLOTS * size_of::<CTwoSpineProbeEntry>(),
                16,
                true,
                err,
            )
            .cast::<CTwoSpineProbeEntry>();
            ctx.sp.probe_rows = ptr::null_mut();
            ctx.sp.probe_rows_n = 0;
            ctx.sp.probe_rows_cap = 0;
            if err_failed(err) {
                return false;
            }
        }
        two_preagg_probe_spine(ctx, o, grp, err);
        if err_failed(err) {
            return false;
        }
        let off = ctx.sp.probe_rows_n;
        let mut cnt = 0u32;
        let _ = sift_rs_two_hash_collect(
            ctx.sp.hash.cast::<CTwoHash>(),
            &mut ctx.sp.probe_rows,
            &mut ctx.sp.probe_rows_n,
            &mut ctx.sp.probe_rows_cap,
            ctx.sp.probe_cache_cx,
            &mut cnt,
            err,
        );
        if err_failed(err) {
            return false;
        }
        let em = &mut *ctx.sp.probe_cache.add(slot_idx);
        em.used = true;
        em.hash = h;
        em.valid = valid;
        em.off = off;
        em.count = cnt;
        for s in 0..n_sk {
            em.vals[s] = vals[s];
            if ((valid >> (s as u32)) & 1) != 0
                && u32::from(ctx.sp.spine_key_type[s]) == TWO_SVEC_STRVIEW
            {
                let (vp, vl) = vstr_bytes(&vals[s]);
                if vl > 0 {
                    let copy =
                        sift_f2pg_two_mcxt_alloc(ctx.sp.probe_cache_cx, vl as usize, 0, false, err)
                            .cast::<u8>();
                    if copy.is_null() || err_failed(err) {
                        return false;
                    }
                    ptr::copy_nonoverlapping(vp, copy, vl as usize);
                    em.vals[s] = vstr_make(copy, vl);
                }
            }
        }
        *rows_out = ctx.sp.probe_rows.add(off as usize);
        *nmatch_out = cnt;
        true
    }
}
