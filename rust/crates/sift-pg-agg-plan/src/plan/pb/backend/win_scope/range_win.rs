use super::*;

use crate::plan::host::client::{list_node, list_oids};
use crate::plan::host::pg;

use crate::plan::abi::scope::CScopeSpec;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
pub(crate) fn periods<'a>(
    s: &CScopeSpec,
    keys: sift_pg_base::pg::borrow::PgIntList<'a>,
    extra: sift_pg_base::pg::borrow::PgIntList<'a>,
) -> Result<sift_pg_base::pg::borrow::PgListRef<'a, sys::Node>, SiftError> {
    let mut ex = ptr::null_mut();
    if !extra.is_empty() {
        let extra = extra.as_ptr().cast();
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
    let list = pg::list5(
        keys.as_ptr().cast(),
        s.map_meas.cast(),
        pack_dimensions(s)?.as_ptr().cast(),
        s.period_labels.cast(),
        ex,
    )?;
    Ok(unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(list.cast()) })
}
pub(crate) fn find_indexes(
    relation: &sift_abi::HostRel,
    first_am: u64,
    second_am: u64,
) -> Result<sift_pg_base::pg::borrow::PgOidList<'_>, SiftError> {
    let il = pg::relation_indexes(relation.as_ptr().cast())?;
    let mut ixs =
        sift_pg_base::pg::build::PgListBuf::<sys::Oid>::new_in(unsafe { sift_pg_base::pg::context(ptr::null_mut()) });
    for ix in list_oids(il) {
        let ix = u64::from(ix);
        let am = pg::relation_am(ix)?;
        if am == first_am || am == second_am {
            let sy = pg::lookup_index(ix, 0)?;
            if sy.found != 0 && (sy.flags & 12) == 12 {
                ixs.push(ix as u32)?;
            }
        }
    }
    Ok(ixs.into_list())
}
pub(crate) fn compare_type(operator: u64, type_id: u64) -> Result<i64, SiftError> {
    let tc = pg::type_cache(type_id, 0x200)?;
    if tc.btree_family != 0 { Ok(pg::operator_strategy(operator, tc.btree_family)? as i64) } else { Ok(0) }
}
pub(crate) fn range_relation(oid: u64) -> Result<Vec<(u32, u32, i16)>, SiftError> {
    use sift_pg_base::pg::LockMode;
    let heap = pg::relation_open(oid, LockMode::ACCESS_SHARE, 0)?;
    let mut legs = Vec::new();
    for oid in crate::plan::pb::range_win::scope_read_indexes_rs(unsafe { &*heap.cast() })? {
        let index = pg::relation_open(u64::from(oid), LockMode::ACCESS_SHARE, 1)?;
        if let Some(rel) = unsafe { index.cast::<sift_abi::HostRel>().as_ref() } {
            collect_legs(rel, &mut legs)?;
            pg::relation_close(index, LockMode::ACCESS_SHARE)?;
        }
    }
    pg::relation_close(heap, LockMode::ACCESS_SHARE)?;
    Ok(legs)
}
pub(crate) fn window_target<'a>(
    sa: PgRef<'a, sys::ScalarArrayOpExpr>,
    te: PgRef<'a, sys::TargetEntry>,
) -> Result<PgRef<'a, sys::SubLink>, SiftError> {
    let et = pg::expression_info(te.expr().as_ptr().cast())?;
    let pm = pg::make_or_copy(8, core::ptr::null_mut())?;
    set_fields!(
        pm,
        Param,
        paramkind = sys::ParamKind(2),
        paramid = te.resno().into(),
        paramtype = et.ty as _,
        paramtypmod = et.typmod as _,
        paramcollid = et.collation as _,
        location = -1
    );
    let opno = sa.opno().into();
    let coll = sa.inputcollid().into();
    let sargs = sa.args().as_ptr();
    let oe = pg::make_op(opno, 16, 0, list_node(sargs.cast(), 0).cast(), pm, 0, coll, 1)?;
    let inn = pg::make_or_copy(19, core::ptr::null_mut())?;
    let sub2 = child!(&list_node(sargs.cast(), 1).cast(), SubLink, subselect).as_ptr();
    set_fields!(
        inn,
        SubLink,
        subLinkType = pg_type::SubLinkType(2 as _),
        subselect = sub2.cast(),
        testexpr = oe.cast(),
        location = (-1i64) as _
    );
    unsafe { sift_pg_base::pg::planner::live(inn) }
}
pub(crate) fn window_expr<'a>(
    inn: PgRef<'a, sys::SubLink>,
    lhs: PgRef<'a, sys::Node>,
) -> Result<PgRef<'a, sys::ScalarArrayOpExpr>, SiftError> {
    let te = inn.testexpr().as_ptr().cast();
    let op = crate::pg::required_node::<sys::OpExpr>(&te)?;
    let ar = pg::make_or_copy(19, core::ptr::null_mut())?;
    set_fields!(
        ar,
        SubLink,
        subLinkType = sys::SubLinkType(6),
        subselect = inn.subselect().as_ptr().cast(),
        location = -1
    );
    let cp = pg::ast_copy(lhs.as_ptr().cast())?;
    let sa = pg::make_or_copy(18, core::ptr::null_mut())?;
    set_fields!(
        sa,
        ScalarArrayOpExpr,
        opno = op.opno(),
        opfuncid = op.opfuncid(),
        useOr = true,
        inputcollid = op.inputcollid(),
        args = pg::list2(cp, ar)?.cast(),
        location = -1
    );
    unsafe { sift_pg_base::pg::planner::live(sa) }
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
use crate::plan::fields::child;
use crate::plan::fields::set_fields;

use sift_pg_sys::pg as pg_type;
