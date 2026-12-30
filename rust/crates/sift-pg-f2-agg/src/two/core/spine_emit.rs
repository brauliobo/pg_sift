use super::abi::{
    CInterval, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx, CTwoSpineProbeEntry, TWO_COLT_DATE,
    TWO_KEY_ATTR, TWO_KEY_CONST, TWO_KEY_DERIVE, TWO_KEY_DIM, TWO_KEY_ELEM, TWO_KEY_JEXPR,
    TWO_KEY_MONTH, TWO_KEY_RDIM_PAY, TWO_KEY_SHIFTED_MONTH, TWO_KEY_SPINE, TWO_MAX_COLS,
    TWO_PDIM_DATE_DAY, TWO_PG_DATEOID, TWO_PG_FLOAT4OID, TWO_PG_INT2OID, TWO_STAR_MAX_KEYS,
    TWO_SVEC_BOOL, TWO_SVEC_DATUM, TWO_SVEC_F64, TWO_SVEC_I32, TWO_SVEC_STRVIEW, TWO_VEC_WORDS,
    cell_day, offer_leaf, vec_cell_size, vstr_bytes, vstr_make, zone_has_int_range,
};
use super::jexpr_memo::{CtxJexprMemo, EvalTwoJexprMemoArgs, eval_two_jexpr_memo_in};
use super::pg::{
    sift_agg_vec_type_of, sift_f2pg_two_eval_expr, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_rstat_inc, sift_f2pg_two_tupdesc_atttypid, two_slot_begin, two_slot_end,
    two_slot_set_const, two_slot_set_datum, two_slot_set_str, two_slot_store_virtual,
};
use super::spine::*;
use crate::common::{call_eb, sift_host_pg_mcxt_reset};
use crate::preagg::dist::{
    sift_agg_preagg_find_dim_kind, sift_agg_preagg_read_zones, sift_agg_preagg_zone_const_part_ok,
};
use crate::preagg::elem::sift_agg_preagg_dict_str_vec;
use crate::preagg::elem_month::{
    CSiftF2GranOffer, CSiftPreaggCubeDesc, sift_agg_preagg_range_set_period_row,
    sift_agg_preagg_star_vec_type,
};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::format::{SIFT_PDIM_DICT32, SIFT_PDIM_INT64};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_rdim_shift_interval;
use sift_pg_agg_exec::compat::execution_kernels::two_hash::{
    CTwoHash, sift_rs_two_hash_collect, sift_rs_two_hash_probe,
};
use sift_pg_agg_exec::ht::sift_hash_bytes;
use sift_pg_agg_plan::plan::abi::star::CSiftStarDim;
use sift_pg_agg_plan::plan::star::probe::sift_star_gather_datum;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::abi::structs::CSiftColSchema;
use sift_pg_f2_storage::storage::compact::hybrid::ops::CSiftZone;
use sift_pg_f2_storage::storage::part::pin_scan::sift_f2_exc_has;
#[inline]
unsafe fn set_valid_bit(valid: *mut u64, row: u32) {
    let wi = (row as usize) >> 6;
    if let Some(w) = unsafe { opt_slice_mut(valid, wi + 1) }.get_mut(wi) {
        *w |= 1u64 << (row & 63);
    }
}
pub(crate) unsafe fn sift_two_put_int(v: *mut CSiftVec, n: u32, x: i64) {
    let Some(vr) = (unsafe { v.as_mut() }) else {
        return;
    };
    unsafe {
        let nu = n as usize;
        match vr.r#type {
            TWO_SVEC_I32 => ptr::write_unaligned(vr.data.cast::<i32>().add(nu), x as i32),
            TWO_SVEC_BOOL => {
                if let Some(b) = opt_slice_mut(vr.data.cast::<u8>(), nu + 1).get_mut(nu) {
                    *b = u8::from(x != 0);
                }
            }
            _ => ptr::write_unaligned(vr.data.cast::<i64>().add(nu), x),
        }
        set_valid_bit(vr.valid, n);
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
    unsafe {
        if dim >= 0 {
            let du = dim as usize;
            if ((grp.dim_null_mask >> (du as u32)) & 1) != 0 {
                return;
            }
            if (&*v).r#type == TWO_SVEC_STRVIEW {
                sift_agg_preagg_dict_str_vec(v, &pb.dict[du], grp.keys[du], n);
                set_valid_bit((&*v).valid, n);
            } else {
                let cd =
                    &*(&(&*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc);
                let val = if cd.dim_kind[du] == TWO_PDIM_DATE_DAY {
                    i64::from(cell_day(cd, grp, du))
                } else {
                    grp.keys[du]
                };
                sift_two_put_int(v, n, val);
            }
        } else if zleaf >= 0
            && let Some(z) = opt_slice(zones, (o.g as usize) + 1).get(o.g as usize)
        {
            let nrows = crate::abi_readers::gd_nrows(o.gd.cast());
            if z.nnull != nrows {
                sift_two_put_int(v, n, z.lo_bits as i64);
            }
        }
    }
}
pub(crate) unsafe fn sift_two_put_payload(
    dim: *const CSiftStarDim,
    row1: u32,
    pay: c_int,
    v: *mut CSiftVec,
    n: u32,
) {
    if row1 == 0 || dim.is_null() || v.is_null() {
        return;
    }
    unsafe {
        let vr = &mut *v;
        let nu = n as usize;
        if vr.r#type == TWO_SVEC_STRVIEW {
            let Some(sv) = crate::preagg::elem_month::star_gather_str_one(dim, pay, row1) else {
                return;
            };
            ptr::write_unaligned(vr.data.cast::<sift_pg_agg_exec::CSiftStrView>().add(nu), sv);
            set_valid_bit(vr.valid, n);
        } else {
            let Some(mut val) = crate::preagg::elem_month::star_gather_bits_one(dim, pay, row1)
            else {
                return;
            };
            if vr.r#type == TWO_SVEC_F64 {
                ptr::write_unaligned(vr.data.cast::<f64>().add(nu), f64::from_bits(val));
                set_valid_bit(vr.valid, n);
            } else if vr.r#type == TWO_SVEC_DATUM {
                if (&*dim).shape.pcls[pay as usize] == SSC_STR {
                    let mut nn = [0u64; TWO_VEC_WORDS];
                    sift_star_gather_datum(dim, pay, &row1, 1, &mut val, nn.as_mut_ptr());
                    if (nn[0] & 1) == 0 {
                        return;
                    }
                }
                ptr::write_unaligned(vr.data.cast::<usize>().add(nu), val as usize);
                set_valid_bit(vr.valid, n);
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
                if opt_slice(sc.cols, (raw as usize) + 1)
                    .get(raw as usize)
                    .is_some_and(|c| c.r#type == TWO_COLT_DATE)
                {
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
            let Some(z) = opt_slice(ctx.pb.jattr_zones[i], (offer.g as usize) + 1)
                .get(offer.g as usize)
            else {
                return false;
            };
            let nrows = crate::abi_readers::gd_nrows(offer.gd.cast());
            if z.nnull != nrows
                && (z.nnull != 0 || !zone_has_int_range(z) || z.lo_bits != z.hi_bits)
            {
                return false;
            }
        }
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn eval_two_jexpr(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    jidx: usize,
    cx: *mut HostMemCtx,
    put_vec: *mut CSiftVec,
    put_n: u32,
    put_typid: u32,
    isnull: &mut bool,
) -> Result<u64, SiftError> {
    let nin = (ctx.sp.jexpr[jidx].nin.max(0) as usize).min(TWO_MAX_COLS);
    let pg = ctx.sp.jexpr[jidx].pg;
    let mut in_v = [core::mem::MaybeUninit::<CSiftVec>::uninit(); TWO_MAX_COLS];
    let mut in_p = [core::mem::MaybeUninit::<*const CSiftVec>::uninit(); TWO_MAX_COLS];
    let mut valid = [core::mem::MaybeUninit::<[u64; 1]>::uninit(); TWO_MAX_COLS];
    let mut buf = [core::mem::MaybeUninit::<CTwoKeyValue>::uninit(); TWO_MAX_COLS];
    unsafe {
        for c in 0..nin {
            valid[c].write([0u64]);
            buf[c].write(CTwoKeyValue::default());
            let vp = in_v[c].write(CSiftVec {
                data: buf[c].as_mut_ptr().cast(),
                valid: valid[c].as_mut_ptr().cast::<u64>(),
                len: 1,
                r#type: sift_agg_vec_type_of(ctx.sp.jexpr[jidx].in_typid[c]),
                all_valid: false,
                dense: true,
                typbyval: false,
                typlen: 0,
                typid: 0,
                ..FromZeros::new_zeroed()
            });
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
                    vp,
                    0,
                );
            } else {
                let du = dim as usize;
                sift_two_put_payload((&*(&*ctx.u).pipe).dim[du], ctx.lookup_row[du], idx, vp, 0);
            }
            in_p[c].write(vp);
        }
        sift_f2pg_two_eval_expr(
            ctx,
            2,
            0,
            ptr::null_mut(),
            pg.cast(),
            in_p.as_ptr().cast::<*const CSiftVec>(),
            isnull,
            cx,
            put_vec,
            put_n,
            put_typid,
        )
    }
}
pub(crate) unsafe fn two_preagg_put_month_key(
    ctx: &CTwoPreaggCtx,
    grp: &CSiftPreaggGroupHdr,
    v: *mut CSiftVec,
    n: u32,
) {
    unsafe {
        let mut iv_buf = CInterval::default();
        let mut iv: *const CInterval = ptr::null();
        if let Some(ext) = ctx.ext.as_ref()
            && ext.month_shifted
            && ext.month_iv_pay >= 0
        {
            if !sift_agg_rdim_shift_interval(
                (&*(&*ctx.u).pipe).dim[ctx.range_dim as usize],
                ext.month_iv_pay,
                ctx.period_row,
                &mut iv_buf as *mut CInterval,
            ) {
                return;
            }
            iv = &iv_buf;
        }
        let mut val = 0i64;
        if !crate::two::fold::par::two_preagg_cal_key(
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
pub unsafe fn sift_rs_two_preagg_const_keys(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        crate::guard::run_ffi(err, || -> Result<(), SiftError> {
            let Some(cr) = ctx.as_mut() else {
                return Ok(());
            };
            let ext_p = cr.ext;
            let Some(ext) = ext_p.as_ref() else {
                return Ok(());
            };
            let outer_p = cr.outer_spec;
            let outer = &*outer_p;
            let outer_keys = opt_slice(outer.key, outer.nkeys.max(0) as usize);
            for (i, ok_i) in outer_keys.iter().enumerate() {
                let kp = ext.keys[i];
                if kp.kind == TWO_KEY_CONST {
                    let c = ext.consts[kp.idx as usize];
                    let mut valid = 0u64;
                    let mut key = *cr.keyvec[i];
                    key.data = (&raw mut cr.sp.const_key[i]).cast();
                    key.valid = &raw mut valid;
                    let mut isnull = false;
                    let _ = sift_f2pg_two_eval_expr(
                        cr,
                        1,
                        0,
                        (c as *mut u8).cast(),
                        ptr::null_mut(),
                        ptr::null(),
                        &mut isnull,
                        ptr::null_mut(),
                        &raw mut key,
                        0,
                        ok_i.typid,
                    )?;
                    if !isnull {
                        cr.sp.const_valid |= 1u32 << (i as u32);
                    }
                }
            }
            Ok(())
        })
    }
}
pub(crate) unsafe fn two_preagg_put_ext_keys(
    ctx: &mut CTwoPreaggCtx,
    memo: &mut CtxJexprMemo,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    sp_slot: *mut c_void,
    n: u32,
    staged: u32,
    skip_period: bool,
) -> Result<(), SiftError> {
    unsafe {
        let (ext_p, outer_p) = (ctx.ext, ctx.outer_spec);
        let (ext, outer) = (&*ext_p, &*outer_p);
        let outer_keys = opt_slice(outer.key, outer.nkeys.max(0) as usize);
        for (i, ok_i) in outer_keys.iter().enumerate() {
            if ((staged >> (i as u32)) & 1) != 0 {
                continue;
            }
            let kp = ext.keys[i];
            let v = ctx.keyvec[i];
            match kp.kind {
                TWO_KEY_SPINE => {
                    if !sp_slot.is_null() {
                        let mut isnull = false;
                        let bcx = ctx.sp.batch_cx;
                        let _ = sift_f2pg_two_eval_expr(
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
                            ok_i.typid,
                        )?;
                    }
                }
                TWO_KEY_CONST => {
                    if ((ctx.sp.const_valid >> (i as u32)) & 1) != 0 {
                        let vr = &*v;
                        let w = vec_cell_size(vr.r#type);
                        copy_opt(
                            (&raw const ctx.sp.const_key[i]).cast::<u8>(),
                            vr.data.cast::<u8>().add((n as usize) * w),
                            w,
                        );
                        set_valid_bit(vr.valid, n);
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
                        (&*(&*ctx.u).pipe).dim[du],
                        ctx.lookup_row[du],
                        kp.pay,
                        v,
                        n,
                    );
                }
                TWO_KEY_JEXPR | TWO_KEY_DERIVE => {
                    let jidx = ctx.sp.key_jexpr[i] as usize;
                    eval_two_jexpr_memo_in(
                        memo,
                        EvalTwoJexprMemoArgs {
                            ctx,
                            o,
                            grp,
                            key_idx: i,
                            jidx,
                            v,
                            n,
                            typid: ok_i.typid,
                        },
                    )?;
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
        if ctx.has_period_row && !skip_period {
            sift_agg_preagg_range_set_period_row(
                (&*(&*ctx.u).pipe).dim[ctx.range_dim as usize].cast(),
                ctx.period_row,
                ctx.rpay.as_ptr(),
                outer.nkeys,
                ctx.rvec.as_mut_ptr(),
                ctx.rvalid.as_mut_ptr(),
                n,
            );
        }
        Ok(())
    }
}
fn extract_spine_key(
    ctx: &CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    s: usize,
    vtype: u32,
    val: &mut CTwoKeyValue,
    ok: &mut u64,
) -> bool {
    unsafe {
        let kp = (&*ctx.ext).spine_keys[s];
        let mut tmp: CSiftVec = FromZeros::new_zeroed();
        tmp.data = core::ptr::from_mut(val).cast();
        tmp.valid = ok as *mut u64;
        tmp.dense = true;
        tmp.r#type = vtype;
        *ok = 0;
        match kp.kind {
            TWO_KEY_RDIM_PAY => {
                let rdim = (&*(&*ctx.u).pipe).dim[ctx.range_dim as usize];
                let dr = ctx.period_row + 1;
                if vtype == TWO_SVEC_STRVIEW {
                    if let Some(sv) =
                        crate::preagg::elem_month::star_gather_str_one(rdim, kp.idx, dr)
                    {
                        ptr::write_unaligned(
                            core::ptr::from_mut(val).cast::<sift_pg_agg_exec::CSiftStrView>(),
                            sv,
                        );
                        *ok = 1;
                    }
                } else if let Some(bits) =
                    crate::preagg::elem_month::star_gather_bits_one(rdim, kp.idx, dr)
                {
                    val.words[0] = bits;
                    *ok = 1;
                }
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
                    (&*(&*ctx.u).pipe).dim[du],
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
) -> Result<(), SiftError> {
    unsafe {
        let old = two_slot_begin(ctx)?;
        let ext_p = ctx.ext;
        let ext = &*ext_p;
        let body_res = (|| -> Result<(), SiftError> {
            let n_sk = ext.n_spine_keys.max(0) as usize;
            for s in 0..n_sk {
                let kp = ext.spine_keys[s];
                let att = c_int::from(kp.attno);
                if att < 1 {
                    continue;
                }
                if kp.kind == TWO_KEY_CONST {
                    let c = ext.consts[kp.idx as usize];
                    two_slot_set_const(ctx, att, c)?;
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
                    )?;
                    two_slot_set_datum(ctx, att, d, isnull)?;
                    continue;
                }
                let typid = sift_f2pg_two_tupdesc_atttypid(ext.arm_desc.cast(), att);
                let vt = match kp.kind {
                    TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => sift_agg_vec_type_of(typid),
                    TWO_KEY_ELEM => ctx.ev[kp.idx as usize].r#type,
                    TWO_KEY_RDIM_PAY => sift_agg_preagg_star_vec_type(
                        (&*(&*ctx.u).pipe).dim[ctx.range_dim as usize],
                        kp.idx,
                    ),
                    _ => sift_agg_vec_type_of(typid),
                };
                let (mut val, mut ok) = (CTwoKeyValue::default(), 0u64);
                if extract_spine_key(ctx, o, grp, s, vt, &mut val, &mut ok) {
                    if ok == 0 {
                        two_slot_set_datum(ctx, att, 0, true)?;
                    } else if vt == TWO_SVEC_STRVIEW {
                        let (bp, blen) = vstr_bytes(&val);
                        two_slot_set_str(ctx, att, bp.cast(), blen)?;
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
                        two_slot_set_datum(ctx, att, datum, false)?;
                    }
                }
            }
            two_slot_store_virtual(ctx)?;
            pg_try(|eb| sift_rs_two_hash_probe(ctx.sp.hash.cast::<CTwoHash>(), ctx.sp.probe_slot.cast(), eb))
        })();
        let end_res = two_slot_end(ctx, old);
        body_res.and(end_res)
    }
}
pub(crate) unsafe fn two_preagg_probe_spine_cached(
    ctx: &mut CTwoPreaggCtx,
    o: &CSiftF2GranOffer,
    grp: &CSiftPreaggGroupHdr,
    rows_out: &mut *const i64,
    nmatch_out: &mut u32,
) -> Result<bool, SiftError> {
    if !ctx.sp.spine_cache_ok {
        return Ok(false);
    }
    unsafe {
        let n_sk = (&*ctx.ext).n_spine_keys.max(0) as usize;
        let mut vals = [CTwoKeyValue::default(); TWO_STAR_MAX_KEYS];
        let (mut valid, mut h) = (0u32, 0u64);
        for s in 0..n_sk {
            let (mut ok, vt) = (0u64, u32::from(ctx.sp.spine_key_type[s]));
            if !extract_spine_key(ctx, o, grp, s, vt, &mut vals[s], &mut ok) {
                return Ok(false);
            }
            if ok != 0 {
                let v = match vt {
                    TWO_SVEC_I32 => u64::from(vals[s].words[0] as u32),
                    TWO_SVEC_BOOL => u64::from((vals[s].words[0] as u8) != 0),
                    TWO_SVEC_STRVIEW => {
                        let (bp, blen) = vstr_bytes(&vals[s]);
                        sift_hash_bytes(bp.cast(), blen)
                    }
                    _ => vals[s].words[0],
                };
                valid |= 1u32 << (s as u32);
                h = fmix64(h ^ v).wrapping_add(s as u64);
            }
        }
        h = fmix64(h ^ u64::from(valid));
        let slot_idx = (h as usize) & (TWO_SPINE_CACHE_SLOTS - 1);
        if let Some(e) = opt_slice(ctx.sp.probe_cache, TWO_SPINE_CACHE_SLOTS).get(slot_idx)
            && e.used
            && e.hash == h
            && e.valid == valid
        {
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
                        el == vl && (vl == 0 || opt_slice(ep, vl as usize) == opt_slice(vp, vl as usize))
                    }
                    _ => e.vals[s].words[0] == vals[s].words[0],
                };
                if !eq {
                    break;
                }
            }
            if eq {
                sift_f2pg_two_rstat_inc(16, 1);
                let rows = ctx.sp.probe_rows.add(e.off as usize);
                *rows_out = rows;
                *nmatch_out = e.count;
                return Ok(true);
            }
        }
        sift_f2pg_two_rstat_inc(17, 1);
        if ctx.sp.probe_rows_n >= TWO_SPINE_CACHE_MAX_ROWS {
            pg_try(|eb| sift_host_pg_mcxt_reset(ctx.sp.probe_cache_cx, eb))?;
            ctx.sp.probe_cache = call_eb(|eb| {
                sift_f2pg_two_mcxt_alloc(
                    ctx.sp.probe_cache_cx,
                    TWO_SPINE_CACHE_SLOTS * size_of::<CTwoSpineProbeEntry>(),
                    16,
                    true,
                    eb,
                )
            })?
            .cast::<CTwoSpineProbeEntry>();
            ctx.sp.probe_rows = ptr::null_mut();
            ctx.sp.probe_rows_n = 0;
            ctx.sp.probe_rows_cap = 0;
        }
        two_preagg_probe_spine(ctx, o, grp)?;
        let off = ctx.sp.probe_rows_n;
        let cnt = sift_rs_two_hash_collect(
            ctx.sp.hash.cast::<CTwoHash>(),
            &mut ctx.sp.probe_rows,
            &mut ctx.sp.probe_rows_n,
            &mut ctx.sp.probe_rows_cap,
            ctx.sp.probe_cache_cx,
        )?;
        let Some(em) = opt_slice_mut(ctx.sp.probe_cache, TWO_SPINE_CACHE_SLOTS).get_mut(slot_idx)
        else {
            return Ok(false);
        };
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
                    let copy = call_eb(|eb| {
                        sift_f2pg_two_mcxt_alloc(ctx.sp.probe_cache_cx, vl as usize, 0, false, eb)
                    })?
                    .cast::<u8>();
                    if copy.is_null() {
                        return Ok(false);
                    }
                    copy_opt(vp, copy, vl as usize);
                    em.vals[s] = vstr_make(copy, vl);
                }
            }
        }
        let rows = ctx.sp.probe_rows.add(off as usize);
        *rows_out = rows;
        *nmatch_out = cnt;
        Ok(true)
    }
}
