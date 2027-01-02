use super::init::{
    sift_pg_map_base_type, sift_pg_map_cells_attr_input_ok, sift_pg_map_list_free, sift_pg_map_month_invariant_derive,
    sift_pg_map_pgexpr_of, sift_pg_map_pgexpr_vars, sift_pg_map_var_attno,
};
use super::map_add_req_leaf_rs;
use crate::consts::{
    MJ_SRC_ATTR, MJ_SRC_ELEM0, MJ_SRC_KDIM, MJ_SRC_LDIM, SAGG_SRC_DIM, SAGG_SRC_ELEM, SIFT_AGG_JOINED_DIM,
    SIFT_AGG_MAX_COLS, SVD_PG_EXPR,
};
use crate::map::abi::CMapResidExpr;
use crate::map::abi::{
    CMapAggPgIn, CMapAttrKey, CMapPreagg, CSiftAggExec, MAP_REQ_CAP, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_PAY,
};
use crate::map::kmap::{CSiftAggPgItem, sift_agg_pgexpr_item};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{DATEOID, TEXTOID};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
use sift_pg_agg_exec::shared::sys::crt_expr_eval::CSiftAggPgExpr;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(super) fn add_attr_slot_ex(mr: &mut CMapPreagg<'_>, slot: c_int, typid: u32, month_inv: bool) -> bool {
    let u = mr.run;
    let dc = &mut mr.dim_ctx;
    let is_str = agg_class_for_oid(typid) == SAGG_C_TEXT;
    let Some(col) = u.col(slot) else {
        return false;
    };
    if dc.month_shifted && !dc.month_in_jexpr && slot == dc.month_date_slot {
        return false;
    }
    for i in 0..(dc.nattr.max(0) as usize) {
        if dc.attr[i].slot == slot {
            if !month_inv {
                dc.req[dc.attr[i].req_idx as usize].month_inv = false;
            }
            return true;
        }
    }
    if (dc.nattr as usize) >= MAP_REQ_CAP {
        return false;
    }
    let raw_leaf = col.leaf;
    let req = map_add_req_leaf_rs(dc, raw_leaf, is_str, month_inv);
    if req < 0 {
        return false;
    }
    let na = dc.nattr as usize;
    dc.attr[na] = CMapAttrKey { req_idx: req, slot };
    dc.nattr += 1;
    u.out().start(slot, u.out().vtype(slot), 0).is_ok()
}
/// Where a read column of an expression comes from: its source, its place there, and its type.
fn bind_rcol(mr: &mut CMapPreagg<'_>, rc: &CSiftAggCol, attr_slot: c_int) -> Option<(u8, c_int, CMapAggPgIn)> {
    let (ldim, kdim) = (mr.dim_ctx.ldim, mr.dim_ctx.kdim);
    let of_dim = |dim: c_int| dim >= 0 && rc.derive == 0 && rc.src == SAGG_SRC_DIM && rc.dim == dim;
    let (kind, pay) = if of_dim(ldim) || of_dim(kdim) {
        let npay = mr.run.ext().dim[rc.dim as usize].npay;
        if rc.slot < 0 || rc.slot >= npay.min(SIFT_STAR_MAX_PAY as c_int) {
            return None;
        }
        let bit = 1u32 << (rc.slot as u32);
        if of_dim(ldim) {
            mr.dim_ctx.ldim_pay_used |= bit;
            (MJ_SRC_LDIM, rc.slot)
        } else {
            mr.dim_ctx.kdim_pay_used |= bit;
            (MJ_SRC_KDIM, rc.slot)
        }
    } else if rc.derive == 0 && rc.src == SAGG_SRC_ELEM && rc.slot == 0 && sift_pg_map_base_type(rc.typid) == TEXTOID {
        (MJ_SRC_ELEM0, 0)
    } else if sift_pg_map_cells_attr_input_ok(rc) && add_attr_slot_ex(mr, attr_slot, rc.typid, false) {
        (MJ_SRC_ATTR, attr_slot)
    } else {
        return None;
    };
    Some((kind, pay, CMapAggPgIn { typid: rc.typid, scale: rc.scale }))
}
/// Opens an expression over read columns, or answers `None` when a column of it has no source.
pub(crate) fn open_rcol_expr(
    mr: &mut CMapPreagg<'_>,
    e: &sift_abi::PgNode,
    vars: Option<&mut sift_abi::PgList>,
    cache_slot: Option<&mut *mut *mut CSiftAggPgExpr>,
    ncache: c_int,
    idx: c_int,
) -> Result<Option<CMapResidExpr>, sift_host::SiftError> {
    unsafe {
        let (rcol, rslot) = (&mr.run.ext().rcol, (*mr.run.pipe()).rslot);
        let mut opened: CMapResidExpr = FromZeros::new_zeroed();
        let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
        let vars_p = vars.map_or(ptr::null_mut(), ptr::from_mut);
        let vars_iter = sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(vars_p.cast());
        let nin = vars_iter.len();
        opened.nin = nin as c_int;
        for (c, v) in vars_iter.enumerate() {
            let ridx = (sift_pg_map_var_attno(v.cast::<sift_abi::PgNode>().as_ref()) - 1) as usize;
            let Some(bound) = bind_rcol(mr, &rcol[ridx], rslot[ridx]) else {
                sift_pg_map_list_free(vars_p);
                return Ok(None);
            };
            (opened.src_kind[c], opened.pay[c], pin[c]) = bound;
        }
        (opened.pg, opened.owned) = crate::map::dpred::map_dim_open_pgexpr(
            mr.run.spec(),
            e,
            vars_p.as_mut(),
            &pin[..nin],
            cache_slot,
            ncache,
            idx,
        )?;
        sift_pg_map_list_free(vars_p);
        Ok((!opened.pg.is_null()).then_some(opened))
    }
}
pub(super) fn init_jexpr(mr: &mut CMapPreagg<'_>) -> Result<bool, sift_host::SiftError> {
    unsafe {
        let u = mr.run;
        let spec = mr.run.spec();
        let x = u.ext();
        let exec = spec.exec.cast::<CSiftAggExec>();
        let ps = if !exec.is_null() { (*exec).ps } else { ptr::null_mut() };
        mr.dim_ctx.key_jexpr = [-1; SIFT_AGG_MAX_KEYS];
        for k in 0..(spec.nderive.clamp(0, 64) as usize) {
            mr.dim_ctx.derive_on[k] = true;
        }
        let jexpr_iter = sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(x.jexpr.cast());
        let nj = jexpr_iter.len() as c_int;
        for (ji_u, je) in jexpr_iter.enumerate() {
            let ji = ji_u as c_int;
            if mr.dim_ctx.month_shifted && mr.dim_ctx.month_in_jexpr && ji == mr.dim_ctx.month_jexpr_idx {
                continue;
            }
            if !mr.list_ext.is_null() {
                let le = &*mr.list_ext;
                if ji < le.njexpr
                    && !le.jexpr_elem_slot.is_null()
                    && opt_slice(le.jexpr_elem_slot, ji as usize + 1)[ji as usize] >= 0
                {
                    continue;
                }
            }
            let mut vars = ptr::null_mut();
            if mr.dim_ctx.njexpr >= SIFT_AGG_MAX_KEYS as c_int
                || !sift_pg_map_pgexpr_vars(je.cast::<sift_abi::PgNode>().as_ref(), &mut vars)?
                || vars.is_null()
            {
                return Ok(false);
            }
            let slot = mr.dim_ctx.njexpr as usize;
            let cache_slot = exec.as_mut().map(|ex| &mut ex.map_joined);
            let Some(opened) = open_rcol_expr(mr, &*je.cast::<sift_abi::PgNode>(), vars.as_mut(), cache_slot, nj, ji)?
            else {
                return Ok(false);
            };
            let m_cx = crate::leaf::ops::sift_pg_map_chunk_cx(ptr::from_mut(mr).cast());
            let mj = &mut mr.dim_ctx.jexpr[slot];
            (mj.is_jexpr, mj.idx) = (true, ji);
            (mj.pg, mj.owned, mj.nin) = (opened.pg, opened.owned, opened.nin);
            (mj.src_kind, mj.pay) = (opened.src_kind, opened.pay);
            sift_pg_agg_exec::expr_str::sift_vx_out_init(ptr::addr_of_mut!(mj.out_vec).cast(), m_cx);
            mr.dim_ctx.njexpr += 1;
        }
        for k in 0..(spec.nderive.clamp(0, 64) as usize) {
            if spec.derive[k].kind != SVD_PG_EXPR
                || (mr.dim_ctx.month_shifted && !mr.dim_ctx.month_in_jexpr && k as c_int == mr.dim_ctx.month_derive_idx)
            {
                continue;
            }
            let mut it: CSiftAggPgItem = FromZeros::new_zeroed();
            sift_agg_pgexpr_item(mr.run.spec(), &spec.derive[k], &mut it);
            let aux = spec.derive[k].aux as usize;
            if sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_exec(it.expr.cast())
                && (ps.is_null() || opt_slice((*exec).item, aux + 1)[aux].is_null())
            {
                return Ok(false);
            }
            let mut reads_ldim = false;
            for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                let col = &it.col[c];
                if (mr.dim_ctx.ldim >= 0 && col.src == SAGG_SRC_DIM && col.dim == mr.dim_ctx.ldim)
                    || (mr.dim_ctx.kdim >= 0 && col.src == SAGG_SRC_DIM && col.dim == mr.dim_ctx.kdim)
                {
                    reads_ldim = true;
                }
            }
            if !reads_ldim {
                let minv = sift_pg_map_month_invariant_derive(mr.run.spec(), k as c_int)?;
                for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                    if sift_pg_map_cells_attr_input_ok(&it.col[c]) {
                        let row = opt_slice((*u.raw()).em.pgslot, k + 1)[k];
                        let pgslot = opt_slice(row, c + 1)[c];
                        if !add_attr_slot_ex(mr, pgslot, it.col[c].typid, minv && it.col[c].typid == DATEOID) {
                            return Ok(false);
                        }
                    }
                }
                continue;
            }
            if mr.dim_ctx.njexpr >= SIFT_AGG_MAX_KEYS as c_int {
                return Ok(false);
            }
            let slot = mr.dim_ctx.njexpr as usize;
            let mj = &mut mr.dim_ctx.jexpr[slot];
            (mj.is_jexpr, mj.idx, mj.nin) = (false, k as c_int, it.nin);
            let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
            let nin_c = it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize;
            let pgslots = opt_slice(opt_slice((*u.raw()).em.pgslot, k + 1)[k], nin_c);
            for c in 0..nin_c {
                let Some((kind, pay, input)) = bind_rcol(mr, &it.col[c], pgslots[c]) else {
                    return Ok(false);
                };
                let mj = &mut mr.dim_ctx.jexpr[slot];
                (mj.src_kind[c], mj.pay[c], pin[c]) = (kind, pay, input);
            }
            let pg = sift_pg_map_pgexpr_of(mr.run.spec(), &spec.derive[k], &it, &pin[0])?;
            let m_cx = crate::leaf::ops::sift_pg_map_chunk_cx(ptr::from_mut(mr).cast());
            let mj = &mut mr.dim_ctx.jexpr[slot];
            mj.pg = pg;
            mj.owned = !(!exec.is_null() && !opt_slice((*exec).item, aux + 1)[aux].is_null());
            sift_pg_agg_exec::expr_str::sift_vx_out_init(ptr::addr_of_mut!(mj.out_vec).cast(), m_cx);
            mr.dim_ctx.derive_on[k] = false;
            mr.dim_ctx.has_ldim_derive = true;
            mr.dim_ctx.njexpr += 1;
        }
        let nkeys = spec.keys.count().clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
        for (i, k) in spec.keys[..nkeys].iter().enumerate() {
            if k.derive > 0 && !mr.dim_ctx.derive_on[(k.derive - 1) as usize] {
                for j in 0..(mr.dim_ctx.njexpr.max(0) as usize) {
                    if !mr.dim_ctx.jexpr[j].is_jexpr && mr.dim_ctx.jexpr[j].idx == k.derive - 1 {
                        mr.dim_ctx.key_jexpr[i] = j as c_int;
                    }
                }
            } else if k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == SIFT_AGG_JOINED_DIM
                && !(mr.dim_ctx.month_shifted && mr.dim_ctx.month_in_jexpr && i as c_int == mr.month_key_idx)
            {
                for j in 0..(mr.dim_ctx.njexpr.max(0) as usize) {
                    if mr.dim_ctx.jexpr[j].is_jexpr && mr.dim_ctx.jexpr[j].idx == k.slot {
                        mr.dim_ctx.key_jexpr[i] = j as c_int;
                    }
                }
            }
        }
        Ok(true)
    }
}
