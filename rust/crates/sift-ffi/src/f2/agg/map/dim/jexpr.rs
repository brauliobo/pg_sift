//! Attribute-slot binding and joined/derived PG expression setup (`map_preagg_dim.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::agg::SAGG_C_TEXT;
use sift_abi::pg::{DATEOID, TEXTOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::map_preagg::contract_emit::agg_class_for_oid;

use super::init::{
    sift_pg_map_base_type, sift_pg_map_cells_attr_input_ok, sift_pg_map_list_free,
    sift_pg_map_list_nth, sift_pg_map_month_invariant_derive, sift_pg_map_pgexpr_exec,
    sift_pg_map_pgexpr_of, sift_pg_map_pgexpr_vars, sift_pg_map_var_attno,
};
use super::map_add_req_leaf_rs;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::f2e_f2agg_ffi::map_abi::{
    CMapAggExec, CMapAggPgIn, CMapAttrKey, CMapPreagg, MAP_REQ_CAP, SIFT_AGG_MAX_KEYS,
    SIFT_STAR_MAX_PAY,
};
use crate::f2e_f2agg_ffi::map_emit_ffi::part::sift_pg_map_list_len;
use crate::f2e_f2agg_ffi::map_kmap_ffi::{CSiftAggPgItem, sift_agg_pgexpr_item};
use crate::r3_f2as_ffi::{err_failed, finish_out};

use crate::f2::agg::consts::MJ_SRC_ATTR;
use crate::f2::agg::consts::MJ_SRC_ELEM0;
use crate::f2::agg::consts::MJ_SRC_KDIM;
use crate::f2::agg::consts::MJ_SRC_LDIM;
use crate::f2::agg::consts::SAGG_SRC_DIM;
use crate::f2::agg::consts::SAGG_SRC_ELEM;
use crate::f2::agg::consts::SIFT_AGG_JOINED_DIM;
use crate::f2::agg::consts::SIFT_AGG_MAX_COLS;
use crate::f2::agg::consts::SVD_PG_EXPR;

pub(super) unsafe fn add_attr_slot_ex(
    m: *mut CMapPreagg,
    slot: c_int,
    typid: u32,
    month_inv: bool,
) -> bool {
    // SAFETY: `m` and `m.u` are valid.
    unsafe {
        let mr = &mut *m;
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
        **u.em.out.add(s) = crate::f2e_f2agg_ffi::make_sift_vec(
            *u.em.out_data.add(s),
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

/// Pure Rust equivalent of `sift_agg_map_dim_bind_rcol_in`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn map_dim_bind_rcol_in_rs(
    m: *mut CMapPreagg,
    src_kind: *mut u8,
    pay: *mut c_int,
    rc: *const CSiftAggCol,
    attr_slot: c_int,
    pin: *mut CMapAggPgIn,
) -> bool {
    // SAFETY: pointers validated by caller.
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
            if !add_attr_slot_ex(m, attr_slot, rcr.typid, false) {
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

/// Pure Rust equivalent of `sift_agg_map_dim_open_rcol_expr` (also called from `f2as_qual_hooks.c`
/// via thin `SIFT_RS_CALL` wrapper `sift_rs_map_dim_open_rcol_expr`).
///
/// # Safety
/// All pointers match `sift_agg_map_dim_open_rcol_expr`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_map_dim_open_rcol_expr(
    m: *mut CMapPreagg,
    e: *mut c_void,
    vars: *mut c_void,
    src_kind: *mut u8,
    pay: *mut c_int,
    nin_out: *mut c_int,
    uses_elem0: *mut bool,
    cache_slot: *mut *mut *mut c_void,
    ncache: c_int,
    idx: c_int,
    owned_out: *mut bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut pg: *mut c_void = ptr::null_mut();
    let _ = crate::ffi_guard!(err, {
        // SAFETY: pointers validated by caller.
        unsafe {
            let u = &*(*m).u;
            let x = &*u.x;
            let nin = sift_pg_map_list_len(vars);
            *nin_out = nin;
            let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
            for c in 0..(nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                let v = sift_pg_map_list_nth(vars, c as c_int);
                let ridx = (sift_pg_map_var_attno(v) - 1) as usize;
                if !map_dim_bind_rcol_in_rs(
                    m,
                    src_kind.add(c),
                    pay.add(c),
                    &x.rcol[ridx],
                    (*u.pipe).rslot[ridx],
                    &mut pin[c],
                ) {
                    sift_pg_map_list_free(vars);
                    return Ok(());
                }
                if !uses_elem0.is_null() && *src_kind.add(c) == MJ_SRC_ELEM0 {
                    *uses_elem0 = true;
                }
            }
            let _ = crate::r3_f2as_ffi::agg_qual_dim::sift_r3_rs_map_dim_open_pgexpr(
                (*m).spec.cast(),
                e,
                vars,
                nin,
                pin.as_ptr().cast(),
                cache_slot,
                ncache,
                idx,
                owned_out,
                &mut pg,
                err,
            );
            sift_pg_map_list_free(vars);
        }
        Ok(())
    });
    // SAFETY: `out` and `err` are valid.
    unsafe { finish_out(out, err, pg) }
}

pub(super) unsafe fn init_jexpr(m: *mut CMapPreagg, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `m`, `m.u`, `m.spec` are valid.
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
        let nj = sift_pg_map_list_len(x.jexpr);
        for ji in 0..nj {
            let je = sift_pg_map_list_nth(x.jexpr, ji);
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
            let mut vars: *mut c_void = ptr::null_mut();
            if mr.dim_ctx.njexpr >= SIFT_AGG_MAX_KEYS as c_int
                || !sift_pg_map_pgexpr_vars(je, &mut vars, err)
                || err_failed(err)
                || vars.is_null()
            {
                return false;
            }
            let slot = mr.dim_ctx.njexpr as usize;
            let mj = ptr::addr_of_mut!(mr.dim_ctx.jexpr[slot]);
            (*mj).is_jexpr = true;
            (*mj).idx = ji;
            let cache_slot = if !exec.is_null() {
                ptr::addr_of_mut!((*exec).map_joined)
            } else {
                ptr::null_mut()
            };
            let mut pg = ptr::null_mut();
            let _ = sift_rs_map_dim_open_rcol_expr(
                m,
                je,
                vars,
                (*mj).src_kind.as_mut_ptr(),
                (*mj).pay.as_mut_ptr(),
                &mut (*mj).nin,
                ptr::null_mut(),
                cache_slot,
                nj,
                ji,
                &mut (*mj).owned,
                &mut pg,
                err,
            );
            if err_failed(err) || pg.is_null() {
                return false;
            }
            (*mj).pg = pg;
            let m_cx = crate::f2e_f2agg_ffi::map_fold_ffi::sift_pg_map_chunk_cx(m.cast());
            crate::agg_exec_f2_ffi::expr_str::sift_vx_out_init(
                ptr::addr_of_mut!((*mj).out_vec).cast(),
                m_cx,
            );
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
            let mut it: CSiftAggPgItem = core::mem::zeroed();
            sift_agg_pgexpr_item(mr.spec, &spec.derive[k], &mut it);
            let aux = spec.derive[k].aux as usize;
            if sift_pg_map_pgexpr_exec(it.expr)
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
                let minv = sift_pg_map_month_invariant_derive(mr.spec, k as c_int, err);
                if err_failed(err) {
                    return false;
                }
                for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                    if sift_pg_map_cells_attr_input_ok(&it.col[c]) {
                        let pgslot = *(*u.em.pgslot.add(k)).add(c);
                        if !add_attr_slot_ex(
                            m,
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
            let mj = ptr::addr_of_mut!(mr.dim_ctx.jexpr[slot]);
            (*mj).is_jexpr = false;
            (*mj).idx = k as c_int;
            (*mj).nin = it.nin;
            let mut pin = [CMapAggPgIn { typid: 0, scale: 0 }; SIFT_AGG_MAX_COLS];
            for c in 0..(it.nin.clamp(0, SIFT_AGG_MAX_COLS as c_int) as usize) {
                let pgslot = *(*u.em.pgslot.add(k)).add(c);
                if !map_dim_bind_rcol_in_rs(
                    m,
                    (*mj).src_kind.as_mut_ptr().add(c),
                    (*mj).pay.as_mut_ptr().add(c),
                    &it.col[c],
                    pgslot,
                    &mut pin[c],
                ) {
                    return false;
                }
            }
            let pg = sift_pg_map_pgexpr_of(
                mr.spec,
                ptr::addr_of!(spec.derive[k]).cast(),
                &it,
                pin.as_ptr(),
                err,
            );
            if err_failed(err) {
                return false;
            }
            (*mj).pg = pg;
            (*mj).owned = !(!exec.is_null() && !(*(*exec).item.add(aux)).is_null());
            let m_cx = crate::f2e_f2agg_ffi::map_fold_ffi::sift_pg_map_chunk_cx(m.cast());
            crate::agg_exec_f2_ffi::expr_str::sift_vx_out_init(
                ptr::addr_of_mut!((*mj).out_vec).cast(),
                m_cx,
            );
            mr.dim_ctx.derive_on[k] = false;
            mr.dim_ctx.has_ldim_derive = true;
            mr.dim_ctx.njexpr += 1;
        }
        let nkeys = spec.nkeys.clamp(0, SIFT_AGG_MAX_KEYS as c_int) as usize;
        for i in 0..nkeys {
            let k = &*spec.key.add(i);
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
