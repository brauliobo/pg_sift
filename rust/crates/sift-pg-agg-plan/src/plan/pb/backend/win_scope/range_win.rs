use super::*;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::new_node;
use crate::plan::host::pg;
use core::ffi::c_void;
pub(crate) fn periods(
    s: *mut sift_abi::PgNode,
    keys: *mut sift_abi::PgNode,
    extra: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let mut ex = ptr::null_mut();
    if !extra.is_null() {
        let ntd = fd_get(s, FD_SCOPESPEC_NTOPK_DIMS);
        let lc = fd_get(s, FD_SCOPESPEC_LIST_CUBE);
        let nbb = fd_get(s, FD_SCOPESPEC_NBIN_BANDS);
        let tde = fd_ptr(s, FD_SCOPESPEC_TOPK_DIM_EXPRS);
        let msv = fd_ptr(s, FD_SCOPESPEC_MAP_SLOT_VALS);
        let bbv = fd_ptr(s, FD_SCOPESPEC_BIN_BAND_VALS);
        let lfv = fd_ptr(s, FD_SCOPESPEC_LC_FILTER_VALS);
        let mut qs = ptr::null_mut();
        for k in 0..ntd as i64 {
            qs = pg::append(
                qs,
                field_pointer(bridge::topk_dimension(s, k), FD_SCOPETOPKDIM_QUALS),
            )?;
        }
        let items = if lc != 0 || (nbb as i64) > 0 {
            pg::list5(extra, qs, tde, msv, bbv)?
        } else {
            pg::list4(extra, qs, tde, msv)?
        };
        ex = if lc != 0 {
            pg::append(items, lfv)?
        } else {
            items
        };
    }
    let mm = fd_ptr(s, FD_SCOPESPEC_MAP_MEAS);
    let pl = fd_ptr(s, FD_SCOPESPEC_PERIOD_LABELS);
    let dp =
        crate::plan::host::invoke::ptr_ptr(sift_agg_scope_dim_pack as *mut sift_abi::PgNode, s)?;
    pg::list5(keys, mm, dp, pl, ex)
}
pub(crate) fn new_spec(
    pk: *mut sift_abi::PgList,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let sp = pg::alloc_zero(672)?;
    fd_set_ptr(sp, FD_SCOPESPEC_MAP_MEAS, list_ptr(pk, 1).cast::<c_void>());
    fd_set_ptr(
        sp,
        FD_SCOPESPEC_PERIOD_LABELS,
        list_ptr(pk, 3).cast::<c_void>(),
    );
    let d = if list_length(pk) >= 3 {
        list_ptr(pk, 2).cast::<c_void>()
    } else {
        core::ptr::null_mut()
    };
    crate::plan::host::invoke::void_ptr_ptr(
        sift_agg_scope_dim_unpack as *mut sift_abi::PgNode,
        d.cast(),
        sp,
    )?;
    Ok(sp)
}
pub(crate) fn set_periods(s: *mut sift_abi::PgNode, ex: *mut sift_abi::PgNode) -> i64 {
    let n = list_length(ex.cast());
    fd_set_ptr(
        s,
        FD_SCOPESPEC_TOPK_DIM_EXPRS,
        list_ptr(ex.cast(), 2).cast::<c_void>(),
    );
    for (index, field) in [
        (3, FD_SCOPESPEC_MAP_SLOT_VALS),
        (4, FD_SCOPESPEC_BIN_BAND_VALS),
        (5, FD_SCOPESPEC_LC_FILTER_VALS),
    ] {
        let values = if n > index {
            list_ptr(ex.cast(), index as i64).cast::<c_void>()
        } else {
            core::ptr::null_mut()
        };
        fd_set_ptr(s, field, values);
    }
    fd_get(s, FD_SCOPESPEC_NPERIODS) as i64
}
pub(crate) fn window_dimension_quals(
    spec: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    count: i64,
) {
    for (k, qual) in crate::plan::host::client::list_ptrs(quals)
        .take(count as usize)
        .enumerate()
    {
        fd_set_ptr(
            bridge::topk_dimension(spec, k as i64),
            FD_SCOPETOPKDIM_QUALS,
            qual,
        );
    }
}
pub(crate) fn find_indexes(
    relation: *mut sift_abi::PgNode,
    first_am: u64,
    second_am: u64,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let il = pg::relation_indexes(relation)?;
    let mut ixs = ptr::null_mut();
    for ix in unsafe { sift_pg_base::pg::ast::list_iter_oid(il.cast()) } {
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
pub(crate) fn compare_type(operator: u64, type_id: u64) -> Result<i64, sift_host::SiftError> {
    let tc = pg::type_cache(type_id, 0x200)?;
    if tc.btree_family != 0 {
        Ok(pg::operator_strategy(operator, tc.btree_family)? as i64)
    } else {
        Ok(0)
    }
}
pub(crate) fn range_relation(
    oid: u64,
) -> Result<(*mut sift_abi::PgNode, usize), sift_host::SiftError> {
    let hp = pg::relation_open(oid, sift_pg_base::pg::LockMode::ACCESS_SHARE, 0)?;
    let ixs =
        unsafe { sift_scope_read_indexes(hp.cast()) }.map(|p| p.cast::<sift_abi::PgNode>())?;
    let buf = pg::alloc(192 * 8)?;
    let mut cnt = 0i64;
    for ix_oid in unsafe { sift_pg_base::pg::ast::list_iter_oid(ixs.cast()) } {
        let ir_a = pg::relation_open(
            u64::from(ix_oid),
            sift_pg_base::pg::LockMode::ACCESS_SHARE,
            1,
        )?;
        if !ir_a.is_null() {
            let _ = collect_legs_buf(ir_a, buf.cast(), &mut cnt)?;
            pg::relation_close(ir_a, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
        }
    }
    pg::relation_close(hp, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    Ok((buf, cnt as usize))
}
pub(crate) fn window_target(
    sa: *mut sift_abi::PgNode,
    te: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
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
    let oe = pg::make_op(
        opno,
        16,
        0,
        list_node(sargs.cast(), 0).cast(),
        pm,
        0,
        coll,
        1,
    )?;
    let inn = pg::make_or_copy(19, core::ptr::null_mut())?;
    let sub2 = fd_ptr(list_node(sargs.cast(), 1).cast(), FD_SUBLINK_SUBSELECT);
    fd_set(inn, FD_SUBLINK_SUBLINKTYPE, 2);
    fd_set_ptr(inn, FD_SUBLINK_SUBSELECT, sub2);
    fd_set_ptr(inn, FD_SUBLINK_TESTEXPR, oe);
    fd_set(inn, FD_SUBLINK_LOCATION, (-1i64) as u64);
    Ok(inn)
}
pub(crate) fn window_expr(
    inn: *mut sift_abi::PgNode,
    lhs: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let te = fd_ptr(inn, FD_SUBLINK_TESTEXPR);
    let ss = fd_get(inn, FD_SUBLINK_SUBSELECT);
    let opno = fd_get(te, FD_OPEXPR_OPNO);
    let fnid = fd_get(te, FD_OPEXPR_OPFUNCID);
    let coll = fd_get(te, FD_OPEXPR_INPUTCOLLID);
    let ar = new_node(
        19,
        [
            (FD_SUBLINK_SUBLINKTYPE, 6),
            (FD_SUBLINK_SUBSELECT, ss),
            (FD_SUBLINK_LOCATION, (-1i64) as u64),
        ],
    )?;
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
pub(crate) fn datum_layout(datum: u64, type_id: u64) -> Result<u64, sift_host::SiftError> {
    let (mut ln, mut bv) = (-1i64, 0i64);
    if type_id != 0 {
        let ti = pg::type_layout(type_id as u32)?;
        ln = ti.len;
        bv = ti.byval as i64;
    }
    pg::copy_datum(datum, bv, ln)
}
