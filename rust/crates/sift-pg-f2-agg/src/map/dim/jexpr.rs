use super::init::{
    sift_pg_map_base_type, sift_pg_map_cells_attr_input_ok, sift_pg_map_list_free,
    sift_pg_map_month_invariant_derive, sift_pg_map_pgexpr_of,
    sift_pg_map_pgexpr_vars, sift_pg_map_var_attno,
};
use super::map_add_req_leaf_rs;
use crate::common::{err_failed, finish_out};
use crate::consts::{
    MJ_SRC_ATTR, MJ_SRC_ELEM0, MJ_SRC_KDIM, MJ_SRC_LDIM, SAGG_SRC_DIM, SAGG_SRC_ELEM,
    SIFT_AGG_JOINED_DIM, SIFT_AGG_MAX_COLS, SVD_PG_EXPR,
};
use crate::map::abi::{
    CMapAggExec, CMapAggPgIn, CMapAttrKey, CMapPreagg, MAP_REQ_CAP, SIFT_AGG_MAX_KEYS,
    SIFT_STAR_MAX_PAY,
};
use crate::map::kmap::{CSiftAggPgItem, sift_agg_pgexpr_item};
use core::ffi::c_int;
use core::ptr;
use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{DATEOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;
use sift_pg_agg_exec::expr_str::CSiftAggCol;
pub(super) unsafe fn add_attr_slot_ex(
    mr: &mut CMapPreagg,
    slot: c_int,
    typid: u32,
    month_inv: bool,
) -> bool {
    unsafe {
        let u = &*mr.u;
        let dc = &mut mr.dim_ctx;
        let is_str = agg_class_for_oid(typid) == SAGG_C_TEXT;
        if slot < 0
            || slot >= u.ncols
            || (dc.month_shifted && !dc.month_in_jexpr && slot == dc.month_date_slot)
        {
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
        let raw_leaf = (*u.cols.add(slot as usize)).leaf;
        let req = map_add_req_leaf_rs(dc, raw_leaf, is_str, month_inv);
        if req < 0 {
            return false;
        }
        let na = dc.nattr as usize;
        dc.attr[na] = CMapAttrKey { req_idx: req, slot };
        dc.nattr += 1;
        let s = slot as usize;
        **u.em.out.add(s) = crate::common::make_sift_vec(
            *u.em.out_data.add(s).cast(),
            *u.em.out_valid.add(s),
            0,
            false,
            true,
            *(*u.pipe).r#type.add(s),
            ptr::null(),
        );
        true
    }
}
pub(crate) unsafe fn map_dim_bind_rcol_in_rs(
    m: *mut CMapPreagg,
    src_kind: *mut u8,
    pay: *mut c_int,
    rc: &CSiftAggCol,
    attr_slot: c_int,
    pin: &mut CMapAggPgIn,
) -> bool {
    unsafe {
        let mr = &mut *m;
        let rcr = &*rc;
        let dc = &mut mr.dim_ctx;
        let bind_dim_pay = |dim_idx: c_int, kind: u8, pay_used: &mut u32| -> Option<bool> {
            if dim_idx >= 0 && rcr.derive == 0 && rcr.src == SAGG_SRC_DIM && rcr.dim == dim_idx {
                let npay = (*(*mr.u).x).dim[dim_idx as usize].npay;
                if rcr.slot < 0 || rcr.slot >= SIFT_STAR_MAX_PAY as c_int || rcr.slot >= npay {
                    return Some(false);
                }
                *src_kind = kind;
                *pay = rcr.slot;
                *pay_used |= 1u32 << (rcr.slot as u32);
                return Some(true);
            }
            None
        };
        if let Some(ok) = bind_dim_pay(dc.ldim, MJ_SRC_LDIM, &mut dc.ldim_pay_used)
            .or_else(|| bind_dim_pay(dc.kdim, MJ_SRC_KDIM, &mut dc.kdim_pay_used))
        {
            if !ok {
                return false;
            }
        } else if rcr.derive == 0
            && rcr.src == SAGG_SRC_ELEM
            && rcr.slot == 0
            && sift_pg_map_base_type(rcr.typid) == TEXTOID
        {
            *src_kind = MJ_SRC_ELEM0;
            *pay = 0;
        } else if sift_pg_map_cells_attr_input_ok(rc) {
            if !add_attr_slot_ex(&mut *m, attr_slot, rcr.typid, false) {
                return false;
            }
            *src_kind = MJ_SRC_ATTR;
            *pay = attr_slot;
        } else {
            return false;
        }
        *pin = CMapAggPgIn {
            typid: rcr.typid,
            scale: rcr.scale,
        };
        true
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_map_dim_open_rcol_expr(
    m: *mut CMapPreagg,
    e: *mut sift_abi::handles::Expr,
    vars: *mut sift_abi::PgList,
    src_kind: *mut u8,
    pay: *mut c_int,
    nin_out: *mut c_int,
    uses_elem0: *mut bool,
    cache_slot: *mut *mut *mut sift_abi::handles::SiftAggPgExpr,
    ncache: c_int,
    idx: c_int,
    owned_out: *mut bool,
    out: *mut *mut sift_abi::handles::SiftAggPgExpr,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pg = core::ptr::null_mut();
    let _ = {
        let _f = || {
            unsafe {
                let u = &*(*m).u;
                let x = &*u.x;
                let vars_iter =
                    sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(vars.cast());
                let nin = vars_iter.len() as c_int;
                *nin_out = nin;
                let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
                for (c, v) in vars_iter.take(SIFT_AGG_MAX_COLS).enumerate() {
                    let ridx = (sift_pg_map_var_attno(v) - 1) as usize;
                    if !map_dim_bind_rcol_in_rs(
                        m,
                        src_kind.add(c),
                        pay.add(c),
                        &x.rcol[ridx],
                        (*u.pipe).rslot[ridx],
                        &mut pin[c],
                    ) {
                        sift_pg_map_list_free(vars.cast());
                        return Ok(());
                    }
                    if !uses_elem0.is_null() && *src_kind.add(c) == MJ_SRC_ELEM0 {
                        *uses_elem0 = true;
                    }
                }
                crate::source::qual_dim::sift_r3_rs_map_dim_open_pgexpr(
                    (*m).spec.cast(),
                    e.cast(),
                    vars.cast(),
                    nin,
                    pin.as_ptr().cast(),
                    cache_slot.cast(),
                    ncache,
                    idx,
                    owned_out,
                    &mut pg,
                    err,
                );
                sift_pg_map_list_free(vars.cast());
            }
            Ok(())
        };
        unsafe { crate::guard::run_ffi(err, _f) }
    };
    unsafe { finish_out(out, err, pg.cast()) }
}
pub(super) unsafe fn init_jexpr(m: *mut CMapPreagg, err: *mut SiftErrBuf) -> bool {
    unsafe {
        let mr = &mut *m;
        let u = &*mr.u;
        let spec = &*mr.spec;
        let x = &*u.x;
        let exec = spec.exec.cast::<CMapAggExec>();
        let ps = if !exec.is_null() {
            (*exec).ps
        } else {
            ptr::null_mut()
        };
        mr.dim_ctx.key_jexpr = [-1; SIFT_AGG_MAX_KEYS];
        for k in 0..(spec.nderive.clamp(0, 64) as usize) {
            mr.dim_ctx.derive_on[k] = true;
        }
        let jexpr_iter = sift_pg_base::pg::ast::list_iter_ptr::<core::ffi::c_void>(x.jexpr.cast());
        let nj = jexpr_iter.len() as c_int;
        for (ji_u, je) in jexpr_iter.enumerate() {
            let ji = ji_u as c_int;
            if mr.dim_ctx.month_shifted
                && mr.dim_ctx.month_in_jexpr
                && ji == mr.dim_ctx.month_jexpr_idx
            {
                continue;
            }
            if !mr.list_ext.is_null() {
                let le = &*mr.list_ext;
                if ji < le.njexpr
                    && !le.jexpr_elem_slot.is_null()
                    && *le.jexpr_elem_slot.add(ji as usize) >= 0
                {
                    continue;
                }
            }
            let mut vars = ptr::null_mut();
            if mr.dim_ctx.njexpr >= SIFT_AGG_MAX_KEYS as c_int
                || !crate::common::or_err(err, sift_pg_map_pgexpr_vars(je.cast(), &mut vars), false)
                || err_failed(err)
                || vars.is_null()
            {
                return false;
            }
        let slot = mr.dim_ctx.njexpr as usize;
        let (src_kind_p, pay_p, nin_p, owned_p) = {
            let mj = &mut mr.dim_ctx.jexpr[slot];
            mj.is_jexpr = true;
            mj.idx = ji;
            (
                mj.src_kind.as_mut_ptr(),
                mj.pay.as_mut_ptr(),
                &raw mut mj.nin,
                &raw mut mj.owned,
            )
        };
        let cache_slot = if let Some(ex) = exec.as_mut() {
            ptr::addr_of_mut!(ex.map_joined)
        } else {
            ptr::null_mut()
        };
        let mut pg = ptr::null_mut();
        let _ = sift_rs_map_dim_open_rcol_expr(
            m,
            je.cast(),
            vars.cast(),
            src_kind_p,
            pay_p,
            nin_p,
            ptr::null_mut(),
            cache_slot.cast(),
            nj,
            ji,
            owned_p,
            &mut pg,
            err,
        );
        if err_failed(err) || pg.is_null() {
            return false;
        }
        let mj = &mut mr.dim_ctx.jexpr[slot];
        mj.pg = pg.cast();
        let m_cx = crate::map::fold::sift_pg_map_chunk_cx(m.cast());
        sift_pg_agg_exec::expr_str::sift_vx_out_init(ptr::addr_of_mut!(mj.out_vec).cast(), m_cx);
        mr.dim_ctx.njexpr += 1;
        }
        for k in 0..(spec.nderive.clamp(0, 64) as usize) {
            if spec.derive[k].kind != SVD_PG_EXPR
                || (mr.dim_ctx.month_shifted
                    && !mr.dim_ctx.month_in_jexpr
                    && k as c_int == mr.dim_ctx.month_derive_idx)
            {
                continue;
            }
            let mut it: CSiftAggPgItem = sift_pg_base::zero::FromZeros::new_zeroed();
            sift_agg_pgexpr_item(mr.spec, &spec.derive[k], &mut it);
            let aux = spec.derive[k].aux as usize;
            if sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_exec(it.expr.cast())
                && (ps.is_null() || (*(*exec).item.add(aux)).is_null())
            {
                return false;
            }
            let mut reads_ldim = false;
            for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                let col = &it.col[c];
                if (mr.dim_ctx.ldim >= 0 && col.src == SAGG_SRC_DIM && col.dim == mr.dim_ctx.ldim)
                    || (mr.dim_ctx.kdim >= 0
                        && col.src == SAGG_SRC_DIM
                        && col.dim == mr.dim_ctx.kdim)
                {
                    reads_ldim = true;
                }
            }
            if !reads_ldim {
                let minv = crate::common::or_err(
                    err,
                    sift_pg_map_month_invariant_derive(mr.spec, k as c_int),
                    false,
                );
                return_on_error!(err, false);
                for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                    if sift_pg_map_cells_attr_input_ok(&it.col[c]) {
                        let pgslot = *(*u.em.pgslot.add(k)).add(c);
                        if !add_attr_slot_ex(
                            &mut *m,
                            pgslot,
                            it.col[c].typid,
                            minv && it.col[c].typid == DATEOID,
                        ) {
                            return false;
                        }
                    }
                }
                continue;
            }
            if mr.dim_ctx.njexpr >= SIFT_AGG_MAX_KEYS as c_int {
                return false;
            }
            let slot = mr.dim_ctx.njexpr as usize;
            let (src_kind_p, pay_p) = {
                let mj = &mut mr.dim_ctx.jexpr[slot];
                mj.is_jexpr = false;
                mj.idx = k as c_int;
                mj.nin = it.nin;
                (mj.src_kind.as_mut_ptr(), mj.pay.as_mut_ptr())
            };
            let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
            let nin_c = it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize;
            let pgslots = sift_pg_base::guard::opt_slice(*u.em.pgslot.add(k), nin_c);
            for c in 0..nin_c {
                if !map_dim_bind_rcol_in_rs(
                    m,
                    src_kind_p.add(c),
                    pay_p.add(c),
                    &it.col[c],
                    pgslots[c],
                    &mut pin[c],
                ) {
                    return false;
                }
            }
            let pg = crate::common::or_err(
                err,
                sift_pg_map_pgexpr_of(
                    mr.spec,
                    ptr::addr_of!(spec.derive[k]).cast(),
                    &it,
                    pin.as_ptr(),
                ),
                ptr::null_mut(),
            );
            return_on_error!(err, false);
            let mj = &mut mr.dim_ctx.jexpr[slot];
            mj.pg = pg;
            mj.owned = !(!exec.is_null() && !(*(*exec).item.add(aux)).is_null());
            let m_cx = crate::map::fold::sift_pg_map_chunk_cx(m.cast());
            sift_pg_agg_exec::expr_str::sift_vx_out_init(
                ptr::addr_of_mut!(mj.out_vec).cast(),
                m_cx,
            );
            mr.dim_ctx.derive_on[k] = false;
            mr.dim_ctx.has_ldim_derive = true;
            mr.dim_ctx.njexpr += 1;
        }
        let nkeys = spec.nkeys.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
        for (i, k) in sift_pg_base::guard::opt_slice(spec.key, nkeys)
            .iter()
            .enumerate()
        {
            if k.derive > 0 && !mr.dim_ctx.derive_on[(k.derive - 1) as usize] {
                for j in 0..(mr.dim_ctx.njexpr.max(0) as usize) {
                    if !mr.dim_ctx.jexpr[j].is_jexpr && mr.dim_ctx.jexpr[j].idx == k.derive - 1 {
                        mr.dim_ctx.key_jexpr[i] = j as c_int;
                    }
                }
            } else if k.derive == 0
                && k.src == SAGG_SRC_DIM
                && k.dim == SIFT_AGG_JOINED_DIM
                && !(mr.dim_ctx.month_shifted
                    && mr.dim_ctx.month_in_jexpr
                    && i as c_int == mr.month_key_idx)
            {
                for j in 0..(mr.dim_ctx.njexpr.max(0) as usize) {
                    if mr.dim_ctx.jexpr[j].is_jexpr && mr.dim_ctx.jexpr[j].idx == k.slot {
                        mr.dim_ctx.key_jexpr[i] = j as c_int;
                    }
                }
            }
        }
        true
    }
}
