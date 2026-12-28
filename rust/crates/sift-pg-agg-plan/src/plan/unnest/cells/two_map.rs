use crate::hooks::{
    SiftRsTwoCoversAllArgs, agg_class_of_oid, agg_col_same, sift_agg_cells_range_dim,
    sift_rs_two_covers_all, sift_rs_two_map_inner_elem_agg, sift_rs_two_plan_header_ok,
};
use crate::plan::abi::unnest::{
    CSiftTwoCellsPlan, CSiftTwoExtPlan, CSiftTwoKeyPlan, SAGG_SRC_ATTR, SAGG_SRC_DIM,
    SAGG_SRC_ELEM, SIFT_AGG_SCALE_DATUM, SIFT_STAR_MAX_PAY, SIFT_TWO_EXT_MAGIC, STWO_AGG_BIN_COUNT,
    STWO_AGG_DIM_COUNT, STWO_AGG_DIST_ATTR, STWO_AGG_ELEM_CNT_STAR, STWO_AGG_FACT_COUNT,
    STWO_AGG_FACT_NONNULL, STWO_AGG_GROUPING, STWO_KEY_ATTR, STWO_KEY_CONST, STWO_KEY_DERIVE,
    STWO_KEY_DIM, STWO_KEY_ELEM, STWO_KEY_JEXPR, STWO_KEY_MONTH, STWO_KEY_RDIM_PAY,
    STWO_KEY_SHIFTED_MONTH, STWO_KEY_SPINE, key_bin_idx,
};
use crate::plan::common::pg_call_ret;
use crate::plan::consts::SIFT_AGG_JOINED_DIM;
use crate::plan::unnest::cells::two::{
    case_count_pred, inner_id_col, is_spine_only_expr, month_key_ok, resolve_const,
    resolve_sub_var, two_bin_pred, two_filter_eq_ok, two_inner_ok,
};
use crate::plan::unnest::cells::two_bind::jexpr_injective_dim_pay_inner;
use crate::plan::unnest::host::UNNEST_TAG_CONST as TAG_CONST;
use crate::plan::unnest::host::UNNEST_TAG_VAR as TAG_VAR;
use crate::plan::unnest::host::{
    agg_key_generic, agg_type_native, bms_is_member, list_len, list_nth, mcxt_alloc, node_inspect,
    pg_equal, pg_globals, strip_relabel_const, text_bytes_equal,
};
use crate::plan::unnest::month_shift::{
    MonthExprJexprInnerArgs, month_expr_derive_inner, month_expr_jexpr_inner,
};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::{
    SAGG_AVG, SAGG_C_F64, SAGG_C_I32, SAGG_C_I64, SAGG_C_TEXT, SAGG_COUNT, SAGG_COUNT_DISTINCT,
    SAGG_COUNT_STAR, SAGG_GROUPING, SAGG_MAX, SAGG_MIN, SAGG_SUM,
};
use sift_abi::pg::INT8OID;
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggSpec, SIFT_STAR_MAX_DIMS, SIFT_STAR_MAX_KEYS};
struct TwoMapAggArgs<'a0, 'a1, 'a2, 'a3> {
    outer: &'a0 CSiftAggSpec,
    j: usize,
    expr: *const sift_abi::PgNode,
    sub_tlist: *const sift_abi::PgList,
    inner_tlist: *const sift_abi::PgList,
    inner: &'a1 CSiftAggSpec,
    id_attno: c_int,
    covers_all: bool,
    allow_ext: bool,
    out: &'a2 mut CSiftTwoCellsPlan,
    ext: Option<&'a3 mut CSiftTwoExtPlan>,
}
unsafe fn two_map_agg(
    TwoMapAggArgs {
        outer,
        j,
        expr,
        sub_tlist,
        inner_tlist,
        inner,
        id_attno,
        covers_all,
        allow_ext,
        out,
        ext,
    }: TwoMapAggArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let oa = &*outer.agg.add(j);
        let am = &mut out.agg[j];
        if oa.nxcols != 0 || oa.fclause != 0 || oa.arg.derive != 0 {
            return Ok(false);
        }
        if oa.kind == SAGG_COUNT_STAR {
            am.src = STWO_AGG_FACT_COUNT;
            return Ok(true);
        }
        if allow_ext && oa.kind == SAGG_GROUPING {
            am.src = STWO_AGG_GROUPING;
            return Ok(true);
        }
        if expr.is_null() {
            return Ok(false);
        }
        if (oa.kind == SAGG_COUNT || (oa.kind == SAGG_SUM && oa.restype == INT8OID))
            && let Some((pred, res_raw)) = case_count_pred(expr, oa.kind == SAGG_SUM)?
        {
            let mut ia_idx = -1;
            if !two_bin_pred(
                pred.cast(),
                sub_tlist,
                inner_tlist,
                inner,
                Some(&mut ia_idx),
                &mut am.map_only_bin,
                &mut am.bin,
            )? {
                return Ok(false);
            }
            let res = strip_relabel_const(res_raw.cast())?;
            let rn = node_inspect(res.cast())?;
            let want_nn = if rn.tag == TAG_CONST && rn.i32s[2] == 0 {
                false
            } else if let Some((is_key, idx, attno)) =
                resolve_sub_var(res.cast(), sub_tlist.cast(), inner_tlist.cast(), inner)?
                && ((id_attno > 0 && attno == id_attno) || (!is_key && idx == ia_idx))
            {
                !(id_attno > 0 && attno == id_attno)
            } else {
                return Ok(false);
            };
            am.src = STWO_AGG_BIN_COUNT;
            am.has_bin = true;
            am.bin.want_nonnull = want_nn;
            return Ok(true);
        }
        if oa.kind == SAGG_COUNT {
            let e = strip_relabel_const(expr.cast())?;
            let en = node_inspect(e.cast())?;
            if en.tag == TAG_CONST && en.i32s[2] == 0 {
                am.src = STWO_AGG_FACT_COUNT;
                return Ok(true);
            }
            let Some((is_key, idx, attno)) =
                resolve_sub_var(e.cast(), sub_tlist.cast(), inner_tlist.cast(), inner)?
            else {
                return Ok(false);
            };
            if id_attno > 0 && attno == id_attno {
                am.src = STWO_AGG_FACT_COUNT;
                return Ok(true);
            }
            if is_key {
                let ik = &*inner.key.add(idx as usize);
                if ik.src == SAGG_SRC_ELEM {
                    am.src = STWO_AGG_DIM_COUNT;
                    am.ecol = ik.slot;
                    return Ok(true);
                }
                return Ok(false);
            }
            let ia = &*inner.agg.add(idx as usize);
            if ia.fclause != 0 || ia.nxcols != 0 || ia.arg.derive != 0 {
                return Ok(false);
            }
            if ia.kind == SAGG_COUNT_STAR || ia.kind == SAGG_COUNT {
                am.src = STWO_AGG_FACT_COUNT;
                return Ok(true);
            }
            if matches!(ia.kind, SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX)
                && ia.arg.src == SAGG_SRC_ELEM
            {
                am.src = STWO_AGG_FACT_NONNULL;
                am.ecol = ia.arg.slot;
                return Ok(true);
            }
            return Ok(false);
        }
        if oa.kind == SAGG_COUNT_DISTINCT {
            let cls = agg_class_of_oid(oa.arg.typid);
            let (pred_opt, target) = if let Some((p, r)) = case_count_pred(expr, false)? {
                (Some(p), r)
            } else {
                (None, expr.cast())
            };
            let Some((is_key, idx, attno)) =
                resolve_sub_var(target, sub_tlist.cast(), inner_tlist.cast(), inner)?
            else {
                return Ok(false);
            };
            if covers_all && id_attno > 0 && attno == id_attno {
                out.rewrite_dist_id |= 1u64 << (j as u32);
                if let Some(pred) = pred_opt {
                    if !two_bin_pred(
                        pred.cast(),
                        sub_tlist,
                        inner_tlist,
                        inner,
                        None,
                        &mut am.map_only_bin,
                        &mut am.bin,
                    )? {
                        return Ok(false);
                    }
                    am.src = STWO_AGG_BIN_COUNT;
                    am.has_bin = true;
                    am.bin.want_nonnull = false;
                } else {
                    am.src = STWO_AGG_FACT_COUNT;
                }
                return Ok(true);
            }
            let ik = &*inner.key.add(idx as usize);
            if !is_key
                || ik.src != SAGG_SRC_ATTR
                || !matches!(cls, SAGG_C_I32 | SAGG_C_I64 | SAGG_C_TEXT)
                || agg_key_generic(inner, ik)?
                || (cls == SAGG_C_TEXT && oa.arg.collid != 0 && !text_bytes_equal(oa.arg.collid)?)
            {
                return Ok(false);
            }
            if let Some(pred) = pred_opt {
                if !two_bin_pred(
                    pred.cast(),
                    sub_tlist,
                    inner_tlist,
                    inner,
                    None,
                    &mut am.map_only_bin,
                    &mut am.bin,
                )? {
                    return Ok(false);
                }
                am.has_bin = true;
                am.bin.want_nonnull = false;
            }
            am.src = STWO_AGG_DIST_ATTR;
            am.inner_key = idx;
            return Ok(true);
        }
        if matches!(oa.kind, SAGG_AVG | SAGG_SUM | SAGG_MIN | SAGG_MAX) {
            let cls = agg_class_of_oid(oa.arg.typid);
            let (_, _, _, exact_float, _) = pg_globals()?;
            if exact_float && cls == SAGG_C_F64 && (oa.kind == SAGG_SUM || oa.kind == SAGG_AVG) {
                return Ok(false);
            }
            let Some((is_key, idx, _)) =
                resolve_sub_var(expr.cast(), sub_tlist.cast(), inner_tlist.cast(), inner)?
            else {
                return Ok(false);
            };
            if is_key {
                return Ok(false);
            }
            let ia = &*inner.agg.add(idx as usize);
            if ia.nxcols != 0 || ia.arg.derive != 0 {
                return Ok(false);
            }
            let is_cnt = ia.kind == SAGG_COUNT_STAR
                || (ext.is_some()
                    && ia.kind == SAGG_COUNT
                    && ia.arg.src == SAGG_SRC_ATTR
                    && inner_id_col(sub_tlist.cast(), inner_tlist.cast(), inner, id_attno)?
                        .is_some_and(|idc| agg_col_same(&ia.arg, &idc)));
            if (oa.kind == SAGG_SUM || oa.kind == SAGG_AVG) && oa.arg.typid == INT8OID && is_cnt {
                if ia.fclause != 0 {
                    let Some(ext_mut) = ext else {
                        return Ok(false);
                    };
                    let mut ecol = -1;
                    if !two_filter_eq_ok(inner, ia.fclause, &mut ecol)?
                        || (ext_mut.filter_ecol >= 0 && ext_mut.filter_ecol != ecol)
                    {
                        return Ok(false);
                    }
                    ext_mut.filter_ecol = ecol;
                    ext_mut.agg_fclause[j] = ia.fclause;
                }
                am.src = STWO_AGG_ELEM_CNT_STAR;
                return Ok(true);
            }
            if ia.fclause != 0 {
                return Ok(false);
            }
            return Ok(sift_rs_two_map_inner_elem_agg(
                oa,
                ia,
                &mut am.src,
                &mut am.ecol,
            ));
        }
        Ok(false)
    }
}
#[derive(Default)]
struct TwoCover {
    elem: u64,
    rdim: u32,
    lookup: [u32; SIFT_STAR_MAX_DIMS],
    month: bool,
}
impl TwoCover {
    fn add(&mut self, src: &Self) {
        self.elem |= src.elem;
        self.rdim |= src.rdim;
        self.month |= src.month;
        for d in 0..SIFT_STAR_MAX_DIMS {
            self.lookup[d] |= src.lookup[d];
        }
    }
}
struct TwoMapKeyArgs<'a0, 'a1, 'a2, 'a3> {
    outer_ptr: *const CSiftAggSpec,
    key_idx: c_int,
    in_expr: *const sift_abi::PgNode,
    inner_ptr: *const CSiftAggSpec,
    sub_tlist: *const sift_abi::PgList,
    inner_tlist: *const sift_abi::PgList,
    rdim: c_int,
    allow_month: bool,
    allow_ext: bool,
    allow_spine_var: bool,
    cov: &'a0 mut TwoCover,
    is_mon_out: &'a1 mut bool,
    key_ecol_out: &'a2 mut c_int,
    kp: &'a3 mut CSiftTwoKeyPlan,
    ext_ptr: *mut CSiftTwoExtPlan,
}
unsafe fn two_map_key(
    TwoMapKeyArgs {
        outer_ptr,
        key_idx,
        in_expr,
        inner_ptr,
        sub_tlist,
        inner_tlist,
        rdim,
        allow_month,
        allow_ext,
        allow_spine_var,
        cov,
        is_mon_out,
        key_ecol_out,
        kp,
        ext_ptr,
    }: TwoMapKeyArgs<'_, '_, '_, '_>,
) -> Result<bool, SiftError> {
    unsafe {
        let inner = &*inner_ptr;
        let ok = if outer_ptr.is_null() {
            None
        } else {
            Some(&*(*outer_ptr).key.add(key_idx as usize))
        };
        let has_bin = !outer_ptr.is_null() && key_bin_idx(&*outer_ptr, key_idx).is_some();
        *kp = CSiftTwoKeyPlan::default();
        if allow_ext && allow_spine_var && is_spine_only_expr(in_expr)? {
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_SPINE,
                idx: ok.map_or(0, |o| o.attno - 1),
                dim: 0,
                pay: 0,
                attno: 0,
            };
            return Ok(true);
        }
        if allow_ext
            && !ext_ptr.is_null()
            && !has_bin
            && let Some(cnode) =
                resolve_const(in_expr.cast(), sub_tlist.cast(), inner_tlist.cast())?
        {
            let ext = &mut *ext_ptr;
            if ext.nconsts as usize >= ext.consts.len() {
                return Ok(false);
            }
            let sn = node_inspect(strip_relabel_const(in_expr.cast())?.cast())?;
            kp.kind = STWO_KEY_CONST;
            kp.idx = ext.nconsts;
            kp.attno = if sn.tag == TAG_VAR {
                sn.i32s[1] as i16
            } else {
                0
            };
            ext.consts[ext.nconsts as usize] = cnode.cast();
            ext.nconsts += 1;
            return Ok(!outer_ptr.is_null() || kp.attno >= 1);
        }
        if let Some(o) = ok {
            if o.derive != 0
                || (!allow_ext
                    && (o.scale == SIFT_AGG_SCALE_DATUM || agg_key_generic(outer_ptr, o)?))
            {
                return Ok(false);
            }
        }
        let Some((is_key, idx, sub_attno)) =
            resolve_sub_var(in_expr.cast(), sub_tlist.cast(), inner_tlist.cast(), inner)?
        else {
            return Ok(false);
        };
        if !is_key {
            return Ok(false);
        }
        kp.attno = sub_attno as i16;
        let ik = &*inner.key.add(idx as usize);
        let is_generic = ok.is_some_and(|o| o.scale == SIFT_AGG_SCALE_DATUM)
            || ok.map_or(Ok(false), |o| agg_key_generic(outer_ptr, o))?
            || agg_key_generic(inner_ptr, ik)?;
        let is_shifted = allow_ext
            && !ext_ptr.is_null()
            && (*ext_ptr).has_month
            && (*ext_ptr).month_shifted
            && ((ik.derive > 0
                && (((*ext_ptr).derive_mask >> ((ik.derive - 1) as u32)) & 1) == 0
                && month_expr_derive_inner(
                    inner_ptr,
                    ik.derive - 1,
                    rdim,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )?)
                || (ik.derive == 0
                    && ik.src == SAGG_SRC_DIM
                    && ik.dim == SIFT_AGG_JOINED_DIM
                    && month_expr_jexpr_inner(MonthExprJexprInnerArgs {
                        spec_ptr: inner_ptr,
                        jexpr_idx: ik.slot,
                        rdim,
                        check_iv_bound: false,
                        unit_out: ptr::null_mut(),
                        date_rcol_out: ptr::null_mut(),
                        iv_pay_out: ptr::null_mut(),
                        const_iv_out: ptr::null_mut(),
                    })?));
        if allow_month && (month_key_ok(inner_ptr, idx)? || is_shifted) {
            if is_generic || ok.is_some_and(|o| o.scale != 0 || o.typid != ik.typid) || has_bin {
                return Ok(false);
            }
            kp.kind = if ik.derive > 0 || (ik.src == SAGG_SRC_DIM && ik.dim == SIFT_AGG_JOINED_DIM)
            {
                STWO_KEY_SHIFTED_MONTH
            } else {
                STWO_KEY_MONTH
            };
            *key_ecol_out = -1;
            cov.month = true;
            *is_mon_out = true;
            return Ok(true);
        }
        if allow_ext
            && !ext_ptr.is_null()
            && !has_bin
            && ik.derive > 0
            && (((*ext_ptr).derive_mask >> ((ik.derive - 1) as u32)) & 1) != 0
        {
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_DERIVE,
                idx: ik.derive - 1,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = -1;
            return Ok(true);
        }
        if allow_ext
            && !ext_ptr.is_null()
            && !has_bin
            && ik.derive == 0
            && ik.src == SAGG_SRC_DIM
            && ik.dim == SIFT_AGG_JOINED_DIM
            && *(*ext_ptr).jexpr_elem_slot.add(ik.slot as usize) >= 0
        {
            let slot = i32::from(*(*ext_ptr).jexpr_elem_slot.add(ik.slot as usize));
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_ELEM,
                idx: slot,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = slot;
            cov.elem |= 1u64 << (slot as u32);
            return Ok(true);
        }
        if allow_ext
            && !ext_ptr.is_null()
            && !has_bin
            && ik.derive == 0
            && ik.src == SAGG_SRC_DIM
            && ik.dim == SIFT_AGG_JOINED_DIM
            && bms_is_member(ik.slot, (*ext_ptr).jexpr_keys.cast())?
        {
            let (mut dim, mut pay) = (0, 0);
            if jexpr_injective_dim_pay_inner(
                inner.ext,
                ik.slot,
                (*ext_ptr).lookup_dims,
                &mut dim,
                &mut pay,
            )? {
                cov.lookup[dim as usize] |= 1u32 << (pay as u32);
            }
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_JEXPR,
                idx: ik.slot,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = -1;
            return Ok(true);
        }
        if !ext_ptr.is_null()
            && ik.derive == 0
            && ik.src == SAGG_SRC_DIM
            && (((*ext_ptr).lookup_dims >> (ik.dim as u32)) & 1) != 0
        {
            let native = agg_type_native(ik.typid)?;
            let datum_ok = allow_ext && ik.scale == SIFT_AGG_SCALE_DATUM && !native;
            if (!datum_ok && (is_generic || ik.scale != 0 || !native))
                || has_bin
                || ik.slot < 0
                || ik.slot >= SIFT_STAR_MAX_PAY as c_int
            {
                return Ok(false);
            }
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_DIM,
                idx: 0,
                dim: ik.dim,
                pay: ik.slot,
                attno: sub_attno as i16,
            };
            *key_ecol_out = -1;
            cov.lookup[ik.dim as usize] |= 1u32 << (ik.slot as u32);
            return Ok(true);
        }
        if is_generic {
            return Ok(false);
        }
        if rdim >= 0 && ik.src == SAGG_SRC_DIM && ik.dim == rdim {
            if ik.scale != 0
                || !agg_type_native(ik.typid)?
                || has_bin
                || ik.slot < 0
                || ik.slot >= SIFT_STAR_MAX_PAY as c_int
            {
                return Ok(false);
            }
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_RDIM_PAY,
                idx: ik.slot,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = -1 - ik.slot;
            cov.rdim |= 1u32 << (ik.slot as u32);
            return Ok(true);
        }
        if ik.src == SAGG_SRC_ELEM {
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_ELEM,
                idx: ik.slot,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = ik.slot;
            cov.elem |= 1u64 << (ik.slot as u32);
            return Ok(true);
        }
        if allow_ext
            && ik.src == SAGG_SRC_ATTR
            && ik.derive == 0
            && ik.scale == 0
            && (ik.jleaf == 0 || agg_class_of_oid(ik.typid) == SAGG_C_TEXT)
            && !ik.jtype
            && !ik.jsonb_cast
            && ik.jmember == 0
            && !ik.jint
            && agg_type_native(ik.typid)?
            && !has_bin
        {
            *kp = CSiftTwoKeyPlan {
                kind: STWO_KEY_ATTR,
                idx,
                dim: 0,
                pay: 0,
                attno: sub_attno as i16,
            };
            *key_ecol_out = -1;
            return Ok(true);
        }
        Ok(false)
    }
}
fn spine_key_in_outer(
    outer: &CSiftAggSpec,
    outer_inputs: *const sift_abi::PgList,
    sk_raw: *const sift_abi::PgNode,
) -> Result<c_int, SiftError> {
    let sk = strip_relabel_const(sk_raw.cast())?;
    if sk.is_null() {
        return Ok(-1);
    }
    let olen = list_len(outer_inputs.cast())?;
    for i in 0..outer.nkeys {
        let attno = unsafe { (*outer.key.add(i as usize)).attno };
        if attno >= 1
            && attno <= olen
            && pg_equal(
                sk.cast(),
                strip_relabel_const(list_nth(outer_inputs.cast(), attno - 1)?.cast())?.cast(),
            )?
        {
            return Ok(i);
        }
    }
    Ok(-1)
}
pub unsafe extern "C" fn sift_agg_two_ext_plan_f2(
    outer_ptr: *const CSiftAggSpec,
    outer_inputs: *const sift_abi::PgList,
    inner_ptr: *const CSiftAggSpec,
    sub_tlist: *const sift_abi::PgList,
    inner_tlist: *const sift_abi::PgList,
    id_attno: c_int,
    unused_left_dim: c_int,
    allow_vqual: bool,
    allow_month: bool,
    spine_cell_keys: *const sift_abi::PgList,
    spine_join_keys: *const sift_abi::PgList,
    ext_out: *mut CSiftTwoExtPlan,
) -> bool {
    pg_call_ret(false, || unsafe {
        ptr::write_bytes(ext_out, 0, 1);
        let ext = &mut *ext_out;
        ext.base.month_key_idx = -1;
        ext.magic = SIFT_TWO_EXT_MAGIC;
        ext.month_date_rcol = -1;
        ext.month_iv_pay = -1;
        ext.filter_ecol = -1;
        ext.mapping_entity_dim = -1;
        ext.dead_left_dim = -1;
        ext.mapped_raw_leaf = -1;
        ext.pair_disjoint_ecol = -1;
        ext.outer_inputs = outer_inputs.cast();
        ext.spine_cell_keys = spine_cell_keys.cast();
        let (inner, outer) = (&*inner_ptr, &*outer_ptr);
        ext.njexpr = if !inner.ext.is_null() {
            list_len((*inner.ext).jexpr.cast())?
        } else {
            0
        };
        ext.jexpr_elem_slot =
            mcxt_alloc(ptr::null_mut(), ext.njexpr.max(1) as usize, false)?.cast();
        ptr::write_bytes(ext.jexpr_elem_slot, 0xff, ext.njexpr as usize);
        if !sift_rs_two_plan_header_ok(outer_ptr, inner_ptr, true) {
            return Ok(false);
        }
        let mut inner_elem_dims = 0u64;
        if !two_inner_ok(
            inner_ptr,
            unused_left_dim,
            allow_vqual,
            allow_month,
            true,
            &mut inner_elem_dims,
            ext_out,
        )? {
            return Ok(false);
        }
        ext.base.inner_elem_dims = inner_elem_dims;
        let mut common_mask = !0u32;
        for s in 0..outer.nsets as usize {
            common_mask &= *outer.set_mask.add(s);
        }
        let mut inner_cov = TwoCover {
            elem: inner_elem_dims,
            ..TwoCover::default()
        };
        let (mut outer_cov, mut common_outer_cov) = (TwoCover::default(), TwoCover::default());
        let rdim = sift_agg_cells_range_dim(inner.ext);
        for i in 0..inner.nkeys {
            let ik = &*inner.key.add(i as usize);
            if rdim >= 0 && ik.src == SAGG_SRC_DIM && ik.dim == rdim {
                inner_cov.rdim |= 1u32 << (ik.slot as u32);
            } else if ik.derive == 0
                && ik.src == SAGG_SRC_DIM
                && ((ext.lookup_dims >> (ik.dim as u32)) & 1) != 0
                && ik.slot >= 0
                && ik.slot < SIFT_STAR_MAX_PAY as c_int
            {
                ext.lookup_group_pay[ik.dim as usize] |= 1u32 << (ik.slot as u32);
            } else if ik.derive == 0
                && ik.src == SAGG_SRC_DIM
                && ik.dim == SIFT_AGG_JOINED_DIM
                && bms_is_member(ik.slot, ext.jexpr_keys.cast())?
            {
                let (mut dim, mut pay) = (0, 0);
                if jexpr_injective_dim_pay_inner(
                    inner.ext,
                    ik.slot,
                    ext.lookup_dims,
                    &mut dim,
                    &mut pay,
                )? {
                    ext.lookup_group_pay[dim as usize] |= 1u32 << (pay as u32);
                }
            } else if allow_month
                && (month_key_ok(inner_ptr, i)?
                    || (ext.has_month
                        && ext.month_shifted
                        && ((ik.derive > 0
                            && ((ext.derive_mask >> ((ik.derive - 1) as u32)) & 1) == 0)
                            || (ik.src == SAGG_SRC_DIM
                                && ik.dim == SIFT_AGG_JOINED_DIM
                                && !bms_is_member(ik.slot, ext.jexpr_keys.cast())?))))
            {
                inner_cov.month = true;
            }
        }
        let olen = list_len(outer_inputs.cast())?;
        let mut outer_month_idx = -1;
        for i in 0..outer.nkeys {
            let ok = &*outer.key.add(i as usize);
            if ok.attno < 1 || ok.attno > olen {
                return Ok(false);
            }
            let (mut kp, mut kcov) = (CSiftTwoKeyPlan::default(), TwoCover::default());
            let (mut is_mon, mut key_ecol) = (false, 0);
            if !two_map_key(TwoMapKeyArgs {
                outer_ptr,
                key_idx: i,
                in_expr: list_nth(outer_inputs.cast(), ok.attno - 1)?,
                inner_ptr,
                sub_tlist,
                inner_tlist,
                rdim,
                allow_month,
                allow_ext: true,
                allow_spine_var: !spine_cell_keys.is_null(),
                cov: &mut kcov,
                is_mon_out: &mut is_mon,
                key_ecol_out: &mut key_ecol,
                kp: &mut kp,
                ext_ptr: ext_out,
            })? || (is_mon && outer_month_idx >= 0)
            {
                return Ok(false);
            }
            ext.base.key_ecol[i as usize] = key_ecol;
            outer_cov.add(&kcov);
            if outer.nsets == 0 || ((common_mask >> (i as u32)) & 1) != 0 {
                common_outer_cov.add(&kcov);
            }
            if is_mon {
                outer_month_idx = i;
                ext.base.month_key_idx = i;
            }
            ext.keys[i as usize] = kp;
        }
        if !spine_cell_keys.is_null() {
            let nsk = list_len(spine_cell_keys.cast())?;
            if nsk as usize > SIFT_STAR_MAX_KEYS {
                return Ok(false);
            }
            let njk = list_len(spine_join_keys.cast())?;
            for s in 0..nsk {
                let ck = list_nth(spine_cell_keys.cast(), s)?;
                let okey = if !spine_join_keys.is_null() && s < njk {
                    spine_key_in_outer(
                        outer,
                        outer_inputs,
                        list_nth(spine_join_keys.cast(), s)?.cast(),
                    )?
                } else {
                    -1
                };
                let mut kcov = TwoCover::default();
                let (mut dummy, mut is_mon) = (-1, false);
                let mut skp = CSiftTwoKeyPlan::default();
                if !two_map_key(TwoMapKeyArgs {
                    outer_ptr: ptr::null(),
                    key_idx: 0,
                    in_expr: ck,
                    inner_ptr,
                    sub_tlist,
                    inner_tlist,
                    rdim,
                    allow_month,
                    allow_ext: true,
                    allow_spine_var: false,
                    cov: &mut kcov,
                    is_mon_out: &mut is_mon,
                    key_ecol_out: &mut dummy,
                    kp: &mut skp,
                    ext_ptr: ext_out,
                })? {
                    return Ok(false);
                }
                ext.spine_keys[ext.n_spine_keys as usize] = skp;
                ext.n_spine_keys += 1;
                if okey >= 0 {
                    outer_cov.add(&kcov);
                    if outer.nsets == 0 || ((common_mask >> (okey as u32)) & 1) != 0 {
                        common_outer_cov.add(&kcov);
                    }
                }
            }
        }
        ext.base.outer_dims = outer_cov.elem;
        ext.lookup_common_pay = common_outer_cov.lookup;
        let multi_collapses = (ext.mapped_elem_multi_in_cols & !common_outer_cov.elem) != 0;
        let covers_all = sift_rs_two_covers_all(SiftRsTwoCoversAllArgs {
            inner_elem: inner_cov.elem,
            common_elem: common_outer_cov.elem,
            inner_rdim: inner_cov.rdim,
            common_rdim: common_outer_cov.rdim,
            inner_month: inner_cov.month,
            common_month: common_outer_cov.month,
            multi_in_collapses: multi_collapses,
            outer_nsets: outer.nsets,
            lookup_group_pay: ext.lookup_group_pay.as_ptr(),
            outer_lookup_pay: outer_cov.lookup.as_ptr(),
        });
        ext.base.naggs = outer.naggs;
        let mut base_copy = ext.base;
        for (j, oa) in sift_pg_base::guard::opt_slice(outer.agg, outer.naggs as usize)
            .iter()
            .enumerate()
        {
            let expr = if oa.kind != SAGG_COUNT_STAR && oa.kind != SAGG_GROUPING {
                if oa.arg.attno < 1 || oa.arg.attno > olen {
                    return Ok(false);
                }
                list_nth(outer_inputs.cast(), oa.arg.attno - 1)?.cast_const()
            } else {
                ptr::null()
            };
            if !two_map_agg(TwoMapAggArgs {
                outer,
                j,
                expr,
                sub_tlist,
                inner_tlist,
                inner,
                id_attno,
                covers_all,
                allow_ext: true,
                out: &mut base_copy,
                ext: Some(ext),
            })? {
                return Ok(false);
            }
        }
        ext.base = base_copy;
        Ok(true)
    })
}
