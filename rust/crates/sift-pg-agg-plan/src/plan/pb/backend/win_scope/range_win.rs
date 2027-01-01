use super::*;

use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, list_node, list_oids};
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;

use crate::plan::abi::scope::CScopeSpec;
use sift_abi::PgNode;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
pub(crate) fn periods(s: &CScopeSpec, keys: *mut PgNode, extra: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let mut ex = ptr::null_mut();
    if !extra.is_null() {
        let mut qs = ptr::null_mut();
        for dim in s.topk_dims() {
            qs = pg::append(qs, dim.quals.cast())?;
        }
        let (exprs, slots) = (s.topk_dim_exprs.cast(), s.map_slot_vals.cast());
        let items = if s.list_cube || s.nbin_bands > 0 {
            pg::list5(extra, qs, exprs, slots, s.bin_band_vals.cast())?
        } else {
            pg::list4(extra, qs, exprs, slots)?
        };
        ex = if s.list_cube { pg::append(items, s.lc_filter_vals.cast())? } else { items };
    }
    pg::list5(keys, s.map_meas.cast(), pack_dimensions(s)?, s.period_labels.cast(), ex)
}
pub(crate) fn find_indexes(relation: *mut PgNode, first_am: u64, second_am: u64) -> Result<*mut PgNode, SiftError> {
    let il = pg::relation_indexes(relation)?;
    let mut ixs = ptr::null_mut();
    for ix in list_oids(il) {
        let ix = u64::from(ix);
        let am = pg::relation_am(ix)?;
        if am == first_am || am == second_am {
            let sy = pg::lookup_index(ix, 0)?;
            if sy.found != 0 && (sy.flags & 12) == 12 {
                ixs = pg::append_oid(ixs, ix)?;
            }
        }
    }
    Ok(ixs)
}
pub(crate) fn compare_type(operator: u64, type_id: u64) -> Result<i64, SiftError> {
    let tc = pg::type_cache(type_id, 0x200)?;
    if tc.btree_family != 0 { Ok(pg::operator_strategy(operator, tc.btree_family)? as i64) } else { Ok(0) }
}
pub(crate) fn range_relation(oid: u64) -> Result<(*mut PgNode, usize), SiftError> {
    let hp = pg::relation_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let ixs = unsafe { sift_scope_read_indexes(&*hp.cast::<sift_abi::HostRel>()) }.map(|p| p.cast::<PgNode>())?;
    let buf = pg::alloc(192 * 8)?;
    let out_p: *mut [u64; 3] = buf.cast();
    let out = unsafe { sift_pg_base::guard::opt_slice_mut(out_p, 64) };
    let mut cnt = 0usize;
    for ix_oid in list_oids(ixs) {
        let ir_a = pg::relation_open(u64::from(ix_oid), sift_pg_base::pg::LockMode::ACCESS_SHARE, 1)?;
        if !ir_a.is_null() {
            let _ = collect_legs_buf(unsafe { PgRef::from_raw(ir_a) }, out, &mut cnt)?;
            pg::relation_close(ir_a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        }
    }
    pg::relation_close(hp, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok((buf, cnt))
}
pub(crate) fn window_target(sa: *mut PgNode, te: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let te_ex = fd_ptr(te, FD_TARGETENTRY_EXPR);
    let rno = fd_get(te, FD_TARGETENTRY_RESNO);
    let et = pg::expression_info(te_ex)?;
    let pm = new_node(
        8,
        [
            (FD_PARAM_PARAMKIND, 2),
            (FD_PARAM_PARAMID, rno),
            (FD_PARAM_PARAMTYPE, et.ty),
            (FD_PARAM_PARAMTYPMOD, et.typmod as u64),
        ],
    )?;
    fd_set(pm, FD_PARAM_PARAMCOLLID, et.collation);
    fd_set(pm, FD_PARAM_LOCATION, (-1i64) as u64);
    let opno = fd_get(sa, FD_SCALARARRAYOPEXPR_OPNO);
    let coll = fd_get(sa, FD_SCALARARRAYOPEXPR_INPUTCOLLID);
    let sargs = fd_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS);
    let oe = pg::make_op(opno, 16, 0, list_node(sargs.cast(), 0).cast(), pm, 0, coll, 1)?;
    let inn = pg::make_or_copy(19, core::ptr::null_mut())?;
    let sub2 = fd_ptr(list_node(sargs.cast(), 1).cast(), FD_SUBLINK_SUBSELECT);
    fd_set(inn, FD_SUBLINK_SUBLINKTYPE, 2);
    fd_set_ptr(inn, FD_SUBLINK_SUBSELECT, sub2);
    fd_set_ptr(inn, FD_SUBLINK_TESTEXPR, oe);
    fd_set(inn, FD_SUBLINK_LOCATION, (-1i64) as u64);
    Ok(inn)
}
pub(crate) fn window_expr(inn: *mut PgNode, lhs: *mut PgNode) -> Result<*mut PgNode, SiftError> {
    let te = fd_ptr(inn, FD_SUBLINK_TESTEXPR);
    let ss = fd_get(inn, FD_SUBLINK_SUBSELECT);
    let opno = fd_get(te, FD_OPEXPR_OPNO);
    let fnid = fd_get(te, FD_OPEXPR_OPFUNCID);
    let coll = fd_get(te, FD_OPEXPR_INPUTCOLLID);
    let ar =
        new_node(19, [(FD_SUBLINK_SUBLINKTYPE, 6), (FD_SUBLINK_SUBSELECT, ss), (FD_SUBLINK_LOCATION, (-1i64) as u64)])?;
    let cp = pg::ast_copy(lhs)?;
    let sa = new_node(
        18,
        [
            (FD_SCALARARRAYOPEXPR_OPNO, opno),
            (FD_SCALARARRAYOPEXPR_OPFUNCID, fnid),
            (FD_SCALARARRAYOPEXPR_USEOR, 1),
            (FD_SCALARARRAYOPEXPR_INPUTCOLLID, coll),
        ],
    )?;
    fd_set_ptr(sa, FD_SCALARARRAYOPEXPR_ARGS, pg::list2(cp, ar)?);
    fd_set(sa, FD_SCALARARRAYOPEXPR_LOCATION, (-1i64) as u64);
    Ok(sa)
}
pub(crate) fn datum_layout(datum: u64, type_id: u64) -> Result<u64, SiftError> {
    let (mut ln, mut bv) = (-1i64, 0i64);
    if type_id != 0 {
        let ti = pg::type_layout(type_id as u32)?;
        ln = ti.len;
        bv = ti.byval as i64;
    }
    pg::copy_datum(datum, bv, ln)
}
