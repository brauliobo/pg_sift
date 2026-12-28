use super::abi::{
    CSiftAggPgIn, CSiftAggPgItem, CSiftTwoCellsPlan, CSiftTwoExtPlan, CSiftTwoKeyPlan, CTwoJExpr,
    CTwoPreaggCtx, CTwoReqAttr, CTwoSpineProbeEntry, CTwoUnRun, TWO_KEY_ATTR, TWO_KEY_CONST,
    TWO_KEY_DERIVE, TWO_KEY_DIM, TWO_KEY_ELEM, TWO_KEY_JEXPR, TWO_KEY_MONTH, TWO_KEY_RDIM_PAY,
    TWO_KEY_SHIFTED_MONTH, TWO_KEY_SPINE, TWO_MAX_AGGS, TWO_MAX_COLS, TWO_MAX_KEYS, TWO_PG_DATEOID,
    TWO_SAGG_C_TEXT, TWO_SAGG_J_INNER_EQUI, TWO_SAGG_J_RANGE_SMALL, TWO_SAGG_J_SEMI_EQUI,
    TWO_SAGG_SRC_ATTR, TWO_SAGG_SRC_DIM, TWO_STAR_MAX_KEYS, TWO_SVEC_BOOL, TWO_SVEC_DATUM,
    TWO_SVEC_I32, TWO_SVEC_I64, TWO_SVEC_STRVIEW, TWO_VEC_LEN, TWO_VEC_WORDS, agg_class,
};
use super::pg::{
    SiftF2pgTwoJexprFinishArgs, SiftF2pgTwoJexprPrepArgs, sift_agg_cells_attr_input_ok,
    sift_agg_vec_type_of, sift_f2agg_mcxt_create, sift_f2pg_two_bind_filter_clause,
    sift_f2pg_two_drop_slot_cx, sift_f2pg_two_eev_cols, sift_f2pg_two_init_expr,
    sift_f2pg_two_jexpr_finish, sift_f2pg_two_jexpr_prep, sift_f2pg_two_list_copy,
    sift_f2pg_two_list_lappend, sift_f2pg_two_make_ecxt, sift_f2pg_two_make_slot,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_open_eev, sift_f2pg_two_tupdesc_atttypid,
    sift_f2pg_two_type_info,
};
use crate::common::{err_failed, err_status, finish_out, sift_host_pg_mcxt_delete};
use crate::preagg::dist::{SiftAggPreaggDimFilterOkArgs, sift_agg_preagg_dim_filter_ok};
use crate::preagg::elem_month::sift_agg_preagg_star_vec_type;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{PgList, SiftErrBuf, SiftStatus};
use sift_f2_agg::two_preagg::comp_exec::{two_join_zero_key_ok, two_plan_mult_invariant};
use sift_pg_agg_exec::CSiftVec;
use sift_pg_agg_exec::compat::execution_kernels::agg_abi::{CSiftAggBin, CSiftAggSpec};
use sift_pg_agg_exec::compat::execution_kernels::agg_tail_ffi::sift_agg_ldim_keys_unique;
use sift_pg_agg_exec::compat::execution_kernels::two_hash::{
    CTwoHash, sift_two_hash_has_match, sift_two_hash_spilled,
};
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub(super) use sift_pg_agg_plan::plan::consts::SSC_STR;
use sift_pg_agg_plan::plan::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_scope::scope::unnest::where_eval::sift_f2_unnest_nn_elem;
pub(super) const TWO_SPINE_CACHE_SLOTS: usize = 256;
pub(super) const TWO_SPINE_CACHE_MAX_ROWS: u32 = 8192;
#[inline]
pub fn fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}
#[inline]
fn agg_key_bin(spec: &CSiftAggSpec, key: c_int) -> Option<&CSiftAggBin> {
    for b in 0..(spec.nbins.max(0) as usize) {
        if spec.bin[b].key == key {
            return Some(&spec.bin[b]);
        }
    }
    None
}
pub unsafe extern "C" fn sift_rs_two_preagg_alloc_key_vec(
    ctx: *mut CTwoPreaggCtx,
    i: c_int,
    typid: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if ctx.is_null() || i < 0 || (i as usize) >= TWO_MAX_KEYS {
                    return Ok(());
                }
                {
                    let (mut base, mut typlen, mut typbyval) = (0u32, 0i16, false);
                    sift_f2pg_two_type_info(
                        typid,
                        &mut base,
                        &mut typlen,
                        &mut typbyval,
                        &mut *err,
                    );
                    return_on_error!(err, Ok(()));
                    let vt = sift_agg_vec_type_of(base);
                    let datum = vt == TWO_SVEC_DATUM;
                    let data = sift_f2pg_two_mcxt_alloc(
                        ptr::null_mut(),
                        TWO_VEC_LEN * 16 + SIFT_VEC_PAD,
                        SIFT_VEC_ALIGN,
                        false,
                        err,
                    );
                    let valid = sift_f2pg_two_mcxt_alloc(
                        ptr::null_mut(),
                        (TWO_VEC_WORDS + 1) * size_of::<u64>(),
                        0,
                        true,
                        err,
                    )
                    .cast::<u64>();
                    return_on_error!(err, Ok(()));
                    let iu = i as usize;
                    let cr = &mut *ctx;
                    cr.kv_buf[iu] = CSiftVec {
                        data: data.cast(),
                        valid,
                        len: 0,
                        r#type: vt,
                        all_valid: false,
                        dense: true,
                        typbyval: datum && typbyval,
                        typlen: if datum { typlen } else { 0 },
                        typid: if datum { base } else { 0 },
                        ..cr.kv_buf[iu]
                    };
                    cr.keyvec[iu] = &raw mut cr.kv_buf[iu];
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
fn plan_mult_invariant(plan: *const CSiftTwoCellsPlan) -> bool {
    if plan.is_null() {
        return false;
    }
    let pl = unsafe { &*plan };
    let na = pl.naggs.clamp(0, TWO_MAX_AGGS as i32) as usize;
    let mut srcs = [0u8; TWO_MAX_AGGS];
    for j in 0..na {
        srcs[j] = pl.agg[j].src as u8;
    }
    two_plan_mult_invariant(&srcs[..na])
}
pub(crate) unsafe fn two_preagg_joins_ok(
    ctx: *mut CTwoPreaggCtx,
    u: *const CTwoUnRun,
    plan: *const CSiftTwoCellsPlan,
    ext: *const CSiftTwoExtPlan,
) -> bool {
    if ctx.is_null() || u.is_null() {
        return false;
    }
    unsafe {
        let cr = &mut *ctx;
        let ur = &*u;
        let (p, x) = (&*ur.pipe, &*ur.x);
        if x.ndims > 0 && !ur.where_preds {
            return false;
        }
        for d in 0..(x.ndims.max(0) as usize) {
            let dim = p.dim[d];
            let slot = p.fslot[d][0];
            if !ext.is_null() && (d as i32) == (*ext).dead_left_dim {
                continue;
            }
            if dim.is_null() || !p.found[d].is_null() || p.nparts[d] > 1 {
                return false;
            }
            let dr = &*dim;
            if dr.shape.nkeys == 0 {
                if !two_join_zero_key_ok(dr.shape.mode, dr.shape.on, dr.nrows, x.dim[d].npay) {
                    return false;
                }
                continue;
            }
            if slot < 0 || slot >= ur.ncols {
                return false;
            }
            let uc = &*ur.cols.add(slot as usize);
            if !crate::map_helpers::dim_keys_plain_slot_ok(
                dim.cast::<c_void>(),
                p.fslot[d].as_ptr(),
                slot,
                ur.ncols,
                uc.mask > 0 || uc.member || uc.json || uc.month,
            ) {
                return false;
            }
            if !ext.is_null()
                && ((((*ext).lookup_dims >> (d as u32)) & 1) != 0
                    || (d as i32) == (*ext).mapping_entity_dim)
            {
                if dr.shape.mode != TWO_SAGG_J_INNER_EQUI
                    || dr.shape.on
                    || ((d as i32) == (*ext).mapping_entity_dim && !sift_agg_ldim_keys_unique(dim))
                {
                    return false;
                }
                continue;
            }
            if dr.shape.mode == TWO_SAGG_J_RANGE_SMALL && !dr.shape.on {
                continue;
            }
            if !(dr.unique_keys
                || dr.shape.mode == TWO_SAGG_J_SEMI_EQUI
                || (dr.shape.mode == TWO_SAGG_J_INNER_EQUI
                    && !dr.shape.on
                    && plan_mult_invariant(plan)))
            {
                return false;
            }
            if !sift_agg_preagg_dim_filter_ok(SiftAggPreaggDimFilterOkArgs {
                dim: dim.cast::<c_void>(),
                fslots: p.fslot[d].as_ptr(),
                slot,
                raw_leaf: uc.leaf,
                preds: ur.ps.pred,
                npred: ur.ps.npred,
                allow_eq: true,
                fdims: cr.fdims.as_mut_ptr(),
                nfdims: &mut cr.nfdims,
            }) {
                return false;
            }
        }
        true
    }
}
pub(crate) unsafe fn two_preagg_find_month_leaf(
    u: *const CTwoUnRun,
    ext: *const CSiftTwoExtPlan,
) -> c_int {
    if u.is_null() {
        return -1;
    }
    unsafe {
        let ur = &*u;
        let spec = &*ur.spec;
        if !ext.is_null() && (*ext).has_month && (*ext).month_shifted {
            let e = &*ext;
            if e.month_date_rcol >= 0 && !ur.x.is_null() && e.month_date_rcol < (*ur.x).nrcol {
                let rslot = (*ur.pipe).rslot[e.month_date_rcol as usize];
                return (*ur.cols.add(rslot as usize)).leaf;
            }
            for i in 0..(spec.nkeys.max(0) as usize) {
                let k_i = &*spec.key.add(i);
                if k_i.derive > 0 {
                    let dk = (k_i.derive - 1) as usize;
                    let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
                    let derive_ptr = &raw const spec.derive[dk];
                    crate::map::kmap::sift_agg_pgexpr_item(ur.spec, derive_ptr, &raw mut it);
                    let itr = &it;
                    for c in 0..(itr.nin.max(0) as usize) {
                        if itr.col[c].src == TWO_SAGG_SRC_ATTR && itr.col[c].typid == TWO_PG_DATEOID
                        {
                            let slot = *(*ur.em_pgslot.add(dk)).add(c);
                            return (*ur.cols.add(slot as usize)).leaf;
                        }
                    }
                }
            }
            return -1;
        }
        for i in 0..(spec.nkeys.max(0) as usize) {
            if agg_key_bin(spec, i as i32).is_some() {
                let slot = *(*ur.pipe).key_slot.add(i);
                return (*ur.cols.add(slot as usize)).leaf;
            }
        }
        -1
    }
}
fn add_jexpr_attr(ctx: &mut CTwoPreaggCtx, raw_leaf: c_int, typid: u32) -> c_int {
    let sp = &mut ctx.sp;
    let is_str = agg_class(typid) == TWO_SAGG_C_TEXT;
    for i in 0..(sp.njattr.max(0) as usize) {
        if sp.jattr[i].raw_leaf == raw_leaf && sp.jattr[i].is_str == is_str {
            return i as i32;
        }
    }
    if (sp.njattr as usize) >= sp.jattr.len() {
        return -1;
    }
    let idx = sp.njattr as usize;
    sp.jattr[idx] = CTwoReqAttr {
        raw_leaf,
        is_str,
        _pad: [0; 3],
        typid,
    };
    sp.njattr += 1;
    idx as i32
}
fn bind_two_jexpr_in(
    ctx: &mut CTwoPreaggCtx,
    je: &mut CTwoJExpr,
    c: usize,
    rc: &CSiftAggCol,
    attr_slot: c_int,
    pin: &mut CSiftAggPgIn,
) -> bool {
    unsafe {
        if rc.derive == 0
            && rc.src == TWO_SAGG_SRC_DIM
            && (((*ctx.ext).lookup_dims >> (rc.dim as u32)) & 1) != 0
        {
            je.in_dim[c] = rc.dim;
            je.in_idx[c] = rc.slot;
        } else if sift_agg_cells_attr_input_ok(rc) {
            let ur = &*ctx.u;
            let ai = if attr_slot >= 0 && attr_slot < ur.ncols {
                add_jexpr_attr(ctx, (*ur.cols.add(attr_slot as usize)).leaf, rc.typid)
            } else {
                -1
            };
            if ai < 0 {
                return false;
            }
            je.in_dim[c] = -1;
            je.in_idx[c] = ai;
        } else {
            return false;
        }
        je.in_typid[c] = rc.typid;
        *pin = CSiftAggPgIn {
            typid: rc.typid,
            scale: rc.scale,
        };
        true
    }
}
unsafe fn init_one_two_jexpr(
    ctx: &mut CTwoPreaggCtx,
    kp: &CSiftTwoKeyPlan,
    err: &mut SiftErrBuf,
) -> c_int {
    unsafe {
        let is_jx = kp.kind == TWO_KEY_JEXPR;
        for j in 0..(ctx.sp.njexpr.max(0) as usize) {
            if ctx.sp.jexpr[j].is_jexpr == is_jx && ctx.sp.jexpr[j].idx == kp.idx {
                return j as i32;
            }
        }
        if (ctx.sp.njexpr as usize) >= TWO_MAX_KEYS {
            return -1;
        }
        let mut need_exec = false;
        let mut has_exec_item = false;
        let mut nin = 0;
        let mut ridxs: [c_int; TWO_MAX_COLS] = [0; TWO_MAX_COLS];
        let mut vars = ptr::null_mut();
        let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
        let ok = sift_f2pg_two_jexpr_prep(SiftF2pgTwoJexprPrepArgs {
            ctx,
            is_jx,
            idx: kp.idx,
            ne: &mut need_exec,
            hei: &mut has_exec_item,
            nin: &mut nin,
            ridxs: ridxs.as_mut_ptr(),
            vars_out: &mut vars,
            it_out: &raw mut it,
            err,
        });
        if !ok || err_failed(err) {
            return -1;
        }
        let itr = &it;
        let mut je: CTwoJExpr = FromZeros::new_zeroed();
        je.is_jexpr = is_jx;
        je.idx = kp.idx;
        je.nin = nin;
        let mut pin = [CSiftAggPgIn::default(); TWO_MAX_COLS];
        for c in 0..(nin.max(0) as usize) {
            let (rc, slot) = if is_jx {
                let ri = ridxs[c] as usize;
                (
                    &(*(*ctx.inner_spec).ext).rcol[ri],
                    (*(*ctx.u).pipe).rslot[ri],
                )
            } else {
                (
                    &itr.col[c],
                    *(*(*ctx.u).em_pgslot.add(kp.idx as usize)).add(c),
                )
            };
            if !bind_two_jexpr_in(ctx, &mut je, c, rc, slot, &mut pin[c]) {
                if !vars.is_null() {
                    super::pg::sift_f2pg_two_list_free(vars);
                }
                return -1;
            }
        }
        let pg = sift_f2pg_two_jexpr_finish(SiftF2pgTwoJexprFinishArgs {
            ctx,
            is_jx,
            idx: kp.idx,
            ne: need_exec,
            vars,
            it: itr,
            nin,
            pin: pin.as_ptr(),
            err,
        });
        if pg.is_null() || err_failed(err) {
            return -1;
        }
        je.pg = pg;
        je.pg_owned = if is_jx { !need_exec } else { !has_exec_item };
        let slot_idx = ctx.sp.njexpr as usize;
        ctx.sp.jexpr[slot_idx] = je;
        ctx.sp.njexpr += 1;
        slot_idx as i32
    }
}
pub unsafe extern "C" fn sift_rs_two_preagg_spine_init(
    ctx: *mut CTwoPreaggCtx,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let mut ok = false;
        let _ = {
            let _f = || {
                if ctx.is_null() {
                    return Ok(());
                }
                {
                    let cr = &mut *ctx;
                    cr.sp.key_jexpr = [-1; TWO_MAX_KEYS];
                    cr.sp.spine_jexpr = [-1; TWO_STAR_MAX_KEYS];
                    if cr.ext.is_null()
                        || ((*cr.ext).elem_notnull_cols == 0
                            && (*cr.ext).mapped_elem_quals.is_null())
                    {
                        cr.eev = (*cr.u).eev;
                        cr.eev_cols = sift_f2pg_two_eev_cols(cr.eev);
                    } else {
                        let ext = &*cr.ext;
                        let nn = if ext.elem_notnull_cols != 0 {
                            ext.elem_notnull_cols.trailing_zeros() as i32
                        } else {
                            -1
                        };
                        let mut ew_ptrs = [ptr::null_mut::<c_void>(); 64];
                        let ew_list = (*(*cr.inner_spec).ext).elem_where;
                        let n_ew = sift_f2pg_two_list_copy(
                            ew_list.cast(),
                            false,
                            ew_ptrs.as_mut_ptr().cast::<c_void>(),
                            64,
                        );
                        let mut kept: *mut PgList = ptr::null_mut();
                        for k in 0..(n_ew.min(64) as usize) {
                            let q = ew_ptrs[k];
                            if !sift_f2_unnest_nn_elem(q.cast_const().cast(), nn) {
                                kept = sift_f2pg_two_list_lappend(
                                    ptr::null_mut(),
                                    kept,
                                    q,
                                    false,
                                    &mut *err,
                                );
                                return_on_error!(err, Ok(()));
                            }
                        }
                        cr.eev = sift_f2pg_two_open_eev(
                            kept,
                            ext.mapped_elem_quals.cast(),
                            &mut cr.eev_cols,
                            &mut *err,
                        );
                        return_on_error!(err, Ok(()));
                    }
                    if cr.ext.is_null() {
                        ok = true;
                        return Ok(());
                    }
                    let ext = &*cr.ext;
                    cr.sp.hash = ext.spine_hash;
                    if !cr.sp.hash.is_null() {
                        cr.sp.probe_slot =
                            sift_f2pg_two_make_slot(ext.arm_desc.cast(), &mut *err).cast();
                        cr.sp.spine_cx = sift_f2pg_two_make_ecxt(&mut *err).cast();
                        cr.sp.batch_cx = sift_f2agg_mcxt_create(
                            ptr::null_mut(),
                            c"sift two preagg spine batch".as_ptr(),
                            err,
                        );
                        return_on_error!(err, Ok(()));
                        let nkeys = (*cr.outer_spec).nkeys as usize;
                        for i in 0..nkeys {
                            if ext.keys[i].kind == TWO_KEY_SPINE {
                                cr.sp.spine_expr[i] = sift_f2pg_two_init_expr(
                                    ext.outer_inputs.cast(),
                                    ext.keys[i].idx,
                                    &mut *err,
                                );
                                return_on_error!(err, Ok(()));
                            }
                        }
                    }
                    let ur = &*cr.u;
                    let (pipe, mut m) = (&*ur.pipe, ext.lookup_dims);
                    while m != 0 {
                        let d = m.trailing_zeros() as usize;
                        m &= m - 1;
                        let dr = &*pipe.dim[d];
                        cr.sp.lookup_leaf[d] = if dr.shape.nkeys > 0 {
                            (*ur.cols.add(pipe.fslot[d][0] as usize)).leaf
                        } else {
                            -1
                        };
                        if dr.shape.nkeys > 0 && !dr.unique_keys {
                            cr.sp.lookup_expand |= 1u32 << (d as u32);
                        }
                    }
                    if !cr.sp.hash.is_null()
                        && !sift_two_hash_spilled(cr.sp.hash.cast::<CTwoHash>())
                        && !sift_two_hash_has_match(cr.sp.hash.cast::<CTwoHash>())
                        && ext.n_spine_keys > 0
                        && (ext.n_spine_keys as usize) <= TWO_STAR_MAX_KEYS
                    {
                        let mut cache_ok = true;
                        for s in 0..(ext.n_spine_keys as usize) {
                            let kp = &ext.spine_keys[s];
                            let att = kp.attno;
                            if kp.kind == TWO_KEY_RDIM_PAY
                                || (kp.kind == TWO_KEY_SHIFTED_MONTH && ext.month_iv_pay >= 0)
                                || (kp.kind == TWO_KEY_DIM
                                    && ((cr.sp.lookup_expand >> (kp.dim as u32)) & 1) != 0)
                            {
                                cr.sp.spine_depends_expand = true;
                            }
                            if att < 1
                                || matches!(kp.kind, TWO_KEY_JEXPR | TWO_KEY_DERIVE | TWO_KEY_CONST)
                                || (kp.kind == TWO_KEY_RDIM_PAY
                                    && (cr.range_dim < 0
                                        || pipe.dim[cr.range_dim as usize].is_null()))
                            {
                                cache_ok = false;
                            } else {
                                let typid = sift_f2pg_two_tupdesc_atttypid(
                                    ext.arm_desc.cast(),
                                    c_int::from(att),
                                );
                                let vt = match kp.kind {
                                    TWO_KEY_MONTH | TWO_KEY_SHIFTED_MONTH => {
                                        sift_agg_vec_type_of(typid)
                                    }
                                    TWO_KEY_ELEM => ur.st[0].etype[kp.idx as usize],
                                    TWO_KEY_RDIM_PAY => sift_agg_preagg_star_vec_type(
                                        pipe.dim[cr.range_dim as usize],
                                        kp.idx,
                                    ),
                                    _ => sift_agg_vec_type_of(typid),
                                };
                                cr.sp.spine_key_type[s] = vt as u8;
                                if !matches!(
                                    vt,
                                    TWO_SVEC_I32 | TWO_SVEC_I64 | TWO_SVEC_BOOL | TWO_SVEC_STRVIEW
                                ) {
                                    cache_ok = false;
                                }
                            }
                        }
                        if cache_ok {
                            cr.sp.spine_cache_ok = true;
                            cr.sp.probe_cache_cx = sift_f2agg_mcxt_create(
                                ptr::null_mut(),
                                c"sift two preagg spine cache".as_ptr(),
                                err,
                            );
                            return_on_error!(err, Ok(()));
                            cr.sp.probe_cache = sift_f2pg_two_mcxt_alloc(
                                cr.sp.probe_cache_cx,
                                TWO_SPINE_CACHE_SLOTS * size_of::<CTwoSpineProbeEntry>(),
                                16,
                                true,
                                err,
                            )
                            .cast::<CTwoSpineProbeEntry>();
                            return_on_error!(err, Ok(()));
                        }
                    }
                    if ext.mapping_entity_dim >= 0 {
                        let ed = ext.mapping_entity_dim as usize;
                        cr.sp.entity_star = pipe.dim[ed];
                        cr.sp.entity_raw_leaf = if (*pipe.dim[ed]).shape.nkeys > 0 {
                            (*ur.cols.add(pipe.fslot[ed][0] as usize)).leaf
                        } else {
                            -1
                        };
                    }
                    let init_key_attr_or_jexpr = |cr: &mut CTwoPreaggCtx,
                                                  kp: CSiftTwoKeyPlan,
                                                  raw_leaf: &mut c_int,
                                                  jexpr: &mut c_int|
                     -> bool {
                        if kp.kind == TWO_KEY_ATTR {
                            *raw_leaf =
                                (*ur.cols.add((*pipe.key_slot.add(kp.idx as usize)) as usize)).leaf;
                        } else if kp.kind == TWO_KEY_JEXPR || kp.kind == TWO_KEY_DERIVE {
                            let ji = init_one_two_jexpr(cr, &kp, &mut *err);
                            if ji < 0 || err_failed(err) {
                                return false;
                            }
                            *jexpr = ji;
                        }
                        true
                    };
                    let nkeys = (*cr.outer_spec).nkeys as usize;
                    for i in 0..nkeys {
                        let mut rl = cr.sp.attr_raw_leaf[i];
                        let mut je = cr.sp.key_jexpr[i];
                        if !init_key_attr_or_jexpr(cr, ext.keys[i], &mut rl, &mut je) {
                            return Ok(());
                        }
                        cr.sp.attr_raw_leaf[i] = rl;
                        cr.sp.key_jexpr[i] = je;
                    }
                    for s in 0..(ext.n_spine_keys.max(0) as usize) {
                        let mut rl = cr.sp.spine_attr_raw_leaf[s];
                        let mut je = cr.sp.spine_jexpr[s];
                        if !init_key_attr_or_jexpr(cr, ext.spine_keys[s], &mut rl, &mut je) {
                            return Ok(());
                        }
                        cr.sp.spine_attr_raw_leaf[s] = rl;
                        cr.sp.spine_jexpr[s] = je;
                    }
                    if (cr.sp.njexpr > 0 || ext.nconsts > 0) && cr.sp.batch_cx.is_null() {
                        cr.sp.batch_cx = sift_f2agg_mcxt_create(
                            ptr::null_mut(),
                            c"sift two preagg spine batch".as_ptr(),
                            err,
                        );
                        return_on_error!(err, Ok(()));
                    }
                    if ext.filter_ecol >= 0 {
                        let naggs = (*cr.outer_spec).naggs as usize;
                        for j in 0..naggs {
                            if ext.agg_fclause[j] <= 0 {
                                continue;
                            }
                            if !sift_f2pg_two_bind_filter_clause(cr, j as i32, &mut *err)
                                || err_failed(err)
                            {
                                return Ok(());
                            }
                        }
                    }
                    ok = true;
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        finish_out(out, err, ok)
    }
}
pub unsafe extern "C" fn sift_rs_two_preagg_spine_close(
    ctx: *mut CTwoPreaggCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _ = {
            let _f = || {
                if ctx.is_null() {
                    return Ok(());
                }
                {
                    let cr = &mut *ctx;
                    for j in 0..(cr.sp.njexpr.max(0) as usize) {
                        let je = &cr.sp.jexpr[j];
                        if je.pg_owned && !je.pg.is_null() {
                            sift_f2pg_two_drop_slot_cx(
                                ptr::null_mut(),
                                ptr::null_mut(),
                                je.pg,
                                &mut *err,
                            );
                        }
                    }
                    sift_f2pg_two_drop_slot_cx(
                        cr.sp.probe_slot,
                        cr.sp.spine_cx,
                        ptr::null_mut(),
                        &mut *err,
                    );
                    if !cr.sp.batch_cx.is_null() {
                        let _ = sift_host_pg_mcxt_delete(cr.sp.batch_cx, err);
                    }
                    if !cr.sp.probe_cache_cx.is_null() {
                        let _ = sift_host_pg_mcxt_delete(cr.sp.probe_cache_cx, err);
                    }
                }
                Ok(())
            };
            crate::guard::run_ffi(err, _f)
        };
        err_status(err)
    }
}
pub(crate) use super::spine_emit::*;
