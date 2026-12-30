use super::*;
use crate::ile::safety_pred;
use crate::plan::host::client::{fd_get, fd_ptr, fd_set, fd_set_ptr, field_pointer, list_node};
use crate::plan::host::inlines::{host_op, new_node};
use crate::plan::host::pg;
use core::ffi::c_void;
use sift_pg_base::pg::pg_try_call;
pub(crate) enum BlockingStep {
    No,
    Yes,
    Recurse(*mut sift_abi::PgNode, bool),
}
pub(crate) fn blocking_path(
    rt: *mut sift_abi::PgNode,
    p: *mut sift_abi::PgNode,
    dr: *mut sift_abi::PgBitmapset,
    nb: bool,
) -> Result<BlockingStep, sift_host::SiftError> {
    let pt = node_tags(p, false).3;
    let wi = unsafe {
        pg_try_call(|| (sift_agg_join_whole_input(p.cast())).cast::<sift_abi::PgNode>())
    }?;
    if crate::plan::host::invoke::bool_ptr(sift_agg_join_is_sip_path as *mut sift_abi::PgNode, p)?
        != 0
    {
        return Ok(BlockingStep::No);
    }
    if !wi.is_null() {
        let blk = crate::plan::host::invoke::bool_ptr_ptr_bool(
            sift_agg_join_whole_input_block as *mut sift_abi::PgNode,
            rt,
            p,
            u64::from(nb),
        )? != 0;
        return Ok(BlockingStep::Recurse(wi, blk));
    }
    if crate::plan::host::invoke::bool_ptr(sift_agg_join_scan_path as *mut sift_abi::PgNode, p)?
        != 0
    {
        let pr = crate::plan::host::inlines::sift_agg_join_rels_of(p);
        let ok = crate::plan::host::client::bitmap(pr.cast())
            .equals(crate::plan::host::client::bitmap(dr.cast()))
            && (!nb
                || crate::plan::host::invoke::bool_ptr_ptr(
                    sift_agg_join_subquery_blocking as *mut sift_abi::PgNode,
                    rt,
                    p,
                )? != 0);
        return Ok(if ok {
            BlockingStep::Yes
        } else {
            BlockingStep::No
        });
    }
    if matches!(pt, 11 | 13) {
        let ou = fd_ptr(p, FD_JOINPATH_OUTERJOINPATH);
        let inn = fd_ptr(p, FD_JOINPATH_INNERJOINPATH);
        let jri = fd_ptr(p, FD_JOINPATH_JOINRESTRICTINFO);
        let jt = fd_get(p, FD_JOINPATH_JOINTYPE);
        if pt == 13 && !crate::plan::host::inlines::sift_agg_join_hash_outer_first(p) {
            return Ok(BlockingStep::Recurse(inn, false));
        }
        let blk = (pt == 13 && !crate::plan::host::inlines::sift_agg_join_keeps_side(jt, true))
            || nb
            || crate::plan::host::invoke::bool_ptr_ptr_ptr(
                sift_agg_join_path_raises as *mut sift_abi::PgNode,
                rt,
                inn,
                jri,
            )? != 0;
        return Ok(BlockingStep::Recurse(ou, blk));
    }
    if pt == 12 {
        let ou = fd_ptr(p, FD_JOINPATH_OUTERJOINPATH);
        let blk = !crate::plan::host::inlines::sift_agg_join_merge_sorts_outer(p)?;
        return Ok(BlockingStep::Recurse(ou, blk));
    }
    Ok(BlockingStep::No)
}
pub(crate) fn owned_paths(
    root: *mut sift_abi::PgNode,
    paths: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, bool), sift_host::SiftError> {
    let ow = crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_join_own_paths as *mut sift_abi::PgNode,
        root,
        paths,
    )?;
    let nb = crate::plan::host::invoke::bool_ptr(
        sift_agg_join_need_block as *mut sift_abi::PgNode,
        root,
    )? != 0;
    Ok((ow, nb))
}
pub(crate) fn probe_quals(
    root: *mut sift_abi::PgNode,
    shape: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let jt = field_pointer(field_pointer(root, FD_PLANNERINFO_PARSE), FD_QUERY_JOINTREE);
    let jq = if !jt.is_null() {
        field_pointer(jt, FD_FROMEXPR_QUALS)
    } else {
        ptr::null_mut()
    };
    let mut qs = if !jq.is_null() {
        pg::copy_list(pg::ast_ands_implicit(jq)?)?
    } else {
        ptr::null_mut()
    };
    let bri = field_pointer(
        field_pointer(shape, FD_SIFTAGGJOINSHAPE_FACT),
        FD_RELOPTINFO_BASERESTRICTINFO,
    );
    if !bri.is_null() {
        qs = pg::concat(qs, pg::ast_actual_clauses(bri, 0)?)?;
    }
    if !qs.is_null() {
        pg::ast_ands_explicit(qs)
    } else {
        Ok(ptr::null_mut())
    }
}
pub(crate) fn dimension_quals(
    rt: *mut sift_abi::PgNode,
    d: *mut sift_abi::PgNode,
    pq: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
    let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS);
    let mut rz = unsafe { pg_try_call(|| u64::from(agg_rinfos_may_raise(on.cast()))) }? != 0
        && unsafe {
            pg_try_call(|| u64::from(agg_planned_rinfos_may_raise(rt.cast(), on.cast())))
        }? != 0;
    let probes = fd_addr(d, FD_SIFTAGGJOINDIM_PROBE);
    for k in 0..nk as i64 {
        let pr = arr_rw(probes, 8, k as u64, false, 0) as usize as *mut sift_abi::PgNode;
        rz |= safety_pred::planned_expr_may_raise_after_impl(rt.cast(), pr, pq)?;
    }
    Ok(rz)
}
pub(crate) fn element_column(shape: *mut sift_abi::PgNode) -> Result<bool, sift_host::SiftError> {
    let el = fd_get(shape, FD_SIFTAGGJOINSHAPE_ELEM_LEFT);
    let elem = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_ELEM);
    let resid = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID);
    let bri = fd_ptr(elem, FD_RELOPTINFO_BASERESTRICTINFO);
    let ok = !(el != 0 && !bri.is_null());
    if ok {
        let nw = pg::concat_unique(resid, bri)?;
        fd_set_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID, nw);
    }
    Ok(ok)
}
pub(crate) fn coercion(n: *mut sift_abi::PgNode) -> (*mut sift_abi::PgNode, bool, u8) {
    if node_tags(n, false).1 == 13 {
        (
            fd_ptr(n, FD_BOOLEANTEST_ARG),
            true,
            fd_get(n, FD_BOOLEANTEST_BOOLTESTTYPE) as u8,
        )
    } else if pg::ast_is_not(n) != 0 {
        (pg::ast_not_arg(n), false, 0)
    } else {
        (ptr::null_mut(), false, 0)
    }
}
pub(crate) fn join_passes(
    p: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
    rs: *mut *mut sift_abi::PgNode,
    ps: u32,
) -> Result<*mut sift_abi::PgNode, sift_host::SiftError> {
    let fl = member_flags(p, c, rs)?;
    if ps == 1 || fl.is_null() {
        return Ok(fl);
    }
    if unsafe { !(*rs).is_null() } {
        unsafe { *rs = ptr::null_mut() };
        return Ok(ptr::null_mut());
    }
    let dc =
        crate::plan::host::invoke::ptr_ptr(sift_agg_unnest_path_doc as *mut sift_abi::PgNode, c)?;
    let rel_nn = fd_ptr(
        field_pointer(p, FD_AGGPLAN_REL),
        FD_RELOPTINFO_NOTNULLATTNUMS,
    );
    let nb = node_tags(dc, false).1 != 6
        || !crate::plan::host::client::bitmap(rel_nn.cast())
            .member((read::var_attno(dc) as i64) as i32);
    let mut ar = ptr::null_mut();
    for f in unsafe { sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(fl.cast()) } {
        let opno = fd_get(f, FD_OPEXPR_OPNO);
        let fargs = fd_ptr(f, FD_OPEXPR_ARGS);
        let fa0 = list_node(fargs.cast(), 0).cast();
        let bf = pg::bool_const(0, 0)?;
        let eqf = pg::make_op(opno, 16, 0, fa0, bf, 0, 0, 0)?;
        let nt = make_null_test(pg::ast_copy(fa0)?, 0)?;
        let l2 = pg::list2(eqf, nt)?;
        ar = pg::append(ar, pg::bool_expr(1, l2, -1)?)?;
    }
    if ps == 6 {
        pg::list1(pg::ast_make_or(ar)?)
    } else if ps == 2 {
        let orc = pg::ast_make_or(ar)?;
        if !nb {
            pg::list1(orc)
        } else {
            let nt = make_null_test(pg::ast_copy(dc)?, 1)?;
            let q = crate::plan::host::invoke::ptr_ptr_ptr(
                sift_agg_index_qual as *mut sift_abi::PgNode,
                p,
                nt,
            )?;
            if !q.is_null() {
                pg::list2(orc, q)
            } else {
                Ok(ptr::null_mut())
            }
        }
    } else if ps == 5 {
        let ws = fd_get(p, FD_AGGPLAN_IN_FILTER);
        fd_set(p, FD_AGGPLAN_IN_FILTER, 1);
        let q = if nb {
            let nt = make_null_test(pg::ast_copy(dc)?, 0)?;
            crate::plan::host::invoke::ptr_ptr_ptr(
                sift_agg_index_qual as *mut sift_abi::PgNode,
                p,
                nt,
            )?
        } else {
            ptr::null_mut()
        };
        fd_set(p, FD_AGGPLAN_IN_FILTER, ws);
        if !nb {
            Ok(fl)
        } else if !q.is_null() {
            let l2 = pg::list2(pg::ast_ands_explicit(fl)?, q)?;
            pg::list1(pg::ast_make_or(l2)?)
        } else {
            Ok(ptr::null_mut())
        }
    } else {
        Ok(ptr::null_mut())
    }
}
pub(crate) fn residuals(
    p: *mut sift_abi::PgNode,
    c: *mut sift_abi::PgNode,
) -> Result<Option<*mut sift_abi::PgNode>, sift_host::SiftError> {
    let mut rs = ptr::null_mut();
    let pt0 = member_flags(p, c, &mut rs)?;
    if pt0.is_null() {
        return Ok(None);
    }
    let pt = crate::plan::host::invoke::ptr_ptr_ptr(
        sift_agg_unnest_path_members as *mut sift_abi::PgNode,
        c,
        (&raw mut rs).cast(),
    )?;
    let op0 = list_node(pt.cast(), 0);
    let op1 = list_node(read::op_args(op0).cast(), 0);
    let dc = list_node(read::op_args(op1).cast(), 0);
    let lst = if !rs.is_null() {
        pg::append(pt, rs)?
    } else {
        pt
    };
    let hd = new_node(
        10,
        [
            (
                FD_BOOLEANTEST_ARG,
                pg::ast_ands_explicit(lst)? as usize as u64,
            ),
            (FD_BOOLEANTEST_BOOLTESTTYPE, 0),
            (FD_BOOLEANTEST_LOCATION, (-1i64) as u64),
        ],
    )?;
    let rel_nn = fd_ptr(
        field_pointer(p, FD_AGGPLAN_REL),
        FD_RELOPTINFO_NOTNULLATTNUMS,
    );
    let res = if node_tags(dc.cast(), false).1 == 6
        && crate::plan::host::client::bitmap(rel_nn.cast())
            .member((read::var_attno(dc) as i64) as i32)
    {
        hd
    } else {
        let nd = pg::make_or_copy(12, core::ptr::null_mut())?;
        let nc = pg::null_const(16, -1, 0)?;
        let nt = make_null_test(pg::ast_copy(dc.cast())?, 0)?;
        fd_set_ptr(nd, FD_CASEWHEN_EXPR, nt);
        fd_set_ptr(nd, FD_CASEWHEN_RESULT, nc);
        fd_set(nd, FD_CASEWHEN_LOCATION, (-1i64) as u64);
        let vl = pg::make_or_copy(11, core::ptr::null_mut())?;
        fd_set(vl, FD_CASEEXPR_CASETYPE, 16);
        fd_set_ptr(vl, FD_CASEEXPR_ARGS, pg::list1(nd)?);
        fd_set_ptr(vl, FD_CASEEXPR_DEFRESULT, hd);
        fd_set(vl, FD_CASEEXPR_LOCATION, (-1i64) as u64);
        vl
    };
    Ok(Some(res))
}
pub(crate) fn index_column(
    index: *mut sift_abi::PgNode,
    column: i32,
) -> Result<(i16, u32, u32), sift_host::SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    host_op!(ap, star_exec, u = [2], p = [index], i = [2])?;
    let idx = column as u64;
    Ok((
        arr_rw(ap.state.cast(), 2, idx, false, 1) as i16,
        arr_rw(ap.output.cast(), 4, idx, false, 0) as u32,
        arr_rw(ap.context.cast(), 4, idx, false, 0) as u32,
    ))
}
pub(crate) fn scan_key(
    key: *mut sift_abi::PgNode,
    constant: *mut sift_abi::PgNode,
    column: i64,
    procedure: u64,
    collation: u64,
) -> Result<(), sift_host::SiftError> {
    let cv = fd_get(constant, FD_CONST_CONSTVALUE);
    let bv = fd_get(constant, FD_CONST_CONSTBYVAL);
    let cl = fd_get(constant, FD_CONST_CONSTLEN);
    let dc = pg::copy_datum(cv, bv as i64, cl as i64)?;
    bridge::init_equal_key(key, column, collation, procedure, dc)?;
    Ok(())
}
pub(crate) fn planned_var(
    ps: *mut sift_abi::PgNode,
    v: *mut sift_abi::PgNode,
) -> *mut sift_abi::PgNode {
    let pl = field_pointer(ps, FD_PLANSTATE_PLAN);
    let idx_var = sift_pg_sys::pg_layout().index_var as u32 as u64;
    if !v.is_null() && node_tags(pl, false).2 == 19 && read::var_no(v) == idx_var {
        let te = pg::ast_tle_by_resno(
            field_pointer(pl, FD_INDEXONLYSCAN_INDEXTLIST),
            read::var_attno(v) as i64,
        );
        if !te.is_null() {
            let (_, tg, _, _, e) = node_tags(read::tle_expr(te).cast_const().cast(), true);
            if tg == 6 { e } else { ptr::null_mut() }
        } else {
            ptr::null_mut()
        }
    } else {
        v
    }
}
pub(crate) fn index_metadata(
    index: *mut sift_abi::PgNode,
) -> Result<(i32, *mut sift_abi::PgNode, *mut sift_abi::PgNode), sift_host::SiftError> {
    let mut ap = crate::plan::host::operations::ApStarExec::default();
    host_op!(ap, star_exec, u = [2], p = [index], i = [2])?;
    Ok((
        (ap.action & 0xFFFF_FFFF) as i32,
        ap.state.cast(),
        ap.context.cast(),
    ))
}
pub(crate) fn lazy_index(
    lz: *mut sift_abi::PgNode,
    ix: *mut sift_abi::PgNode,
    ic: *mut sift_abi::PgNode,
    ep: *mut sift_abi::PgNode,
    cs: *mut sift_abi::PgNode,
    nc: i32,
    dir: i32,
) -> Result<(), sift_host::SiftError> {
    let ci = fd_get(lz, FD_SIFTSTARLAZY_CLOSE_INDEX);
    let oix = fd_ptr(lz, FD_SIFTSTARLAZY_INDEX);
    if ci != 0 && !oix.is_null() {
        pg::index_close(oix, sift_pg_base::pg::LockMode::ACCESS_SHARE)?;
    }
    let nkeys = fd_get(lz, FD_SIFTSTARLAZY_SPEC_NKEYS) as usize;
    let nc = nc as usize;
    unsafe {
        sift_pg_base::guard::copy_opt(
            ic.cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_IDX_COL).cast::<u8>(),
            nkeys * 2,
        );
        sift_pg_base::guard::copy_opt(
            ep.cast::<u8>(),
            fd_addr(lz, FD_SIFTSTARLAZY_KEY_EQ_PROC).cast::<u8>(),
            nkeys * 4,
        );
        if nc > 0 {
            sift_pg_base::guard::copy_opt(
                cs.cast::<u8>(),
                fd_addr(lz, FD_SIFTSTARLAZY_CONST_SKEY).cast::<u8>(),
                nc * 72,
            ); // sizeof(ScanKeyData) = 72
        }
    }
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_NCONST, nc as u64);
    fd_set_ptr(lz, FD_SIFTSTARLAZY_INDEX, ix);
    fd_set(lz, FD_SIFTSTARLAZY_CLOSE_INDEX, 1);
    fd_set(lz, FD_SIFTSTARLAZY_SPEC_DIR, dir as u64);
    Ok(())
}
pub(crate) fn expression_safety(
    root: *mut sift_abi::PgNode,
    expression: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    safety_pred::planned_expr_may_raise_after_impl(root.cast(), expression, core::ptr::null_mut())
}
pub(crate) struct JoinTestsInfo {
    pub(crate) resid: *mut sift_abi::PgNode,
    pub(crate) fact_ji: *mut sift_abi::PgNode,
    pub(crate) series_args: *mut sift_abi::PgNode,
    pub(crate) elem: *mut sift_abi::PgList,
    pub(crate) nd: i32,
}
pub(crate) fn join_tests(shape: *mut sift_abi::PgNode) -> JoinTestsInfo {
    let fc = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_FACT);
    let sr = fd_ptr(shape, FD_SIFTAGGJOINSHAPE_SERIES);
    JoinTestsInfo {
        resid: fd_ptr(shape, FD_SIFTAGGJOINSHAPE_RESID),
        fact_ji: fd_ptr(fc, FD_RELOPTINFO_JOININFO),
        series_args: if !sr.is_null() {
            read::func_args(sr).cast::<c_void>().cast()
        } else {
            core::ptr::null_mut()
        },
        elem: fd_ptr(shape, FD_SIFTAGGJOINSHAPE_ELEM).cast(),
        nd: fd_get(shape, FD_SIFTAGGJOINSHAPE_ND) as i32,
    }
}
pub(crate) fn deferred_safety(
    root: *mut sift_abi::PgNode,
    expression: *mut sift_abi::PgNode,
) -> Result<bool, sift_host::SiftError> {
    safety_pred::planned_expr_may_raise_impl(root.cast(), expression)
}
pub(crate) fn dimension(
    shape: *mut sift_abi::PgNode,
    idx: i32,
) -> (*mut sift_abi::PgNode, *mut sift_abi::PgNode, i32) {
    let dim_base = fd_addr(shape, FD_SIFTAGGJOINSHAPE_DIM) as usize as u64;
    let d = (dim_base + (idx as u64) * 384) as usize as *mut sift_abi::PgNode;
    let on = fd_ptr(d, FD_SIFTAGGJOINDIM_ON);
    let rel = fd_ptr(d, FD_SIFTAGGJOINDIM_REL);
    let nk = fd_get(d, FD_SIFTAGGJOINDIM_NKEYS) as i32;
    let ji = fd_ptr(rel, FD_RELOPTINFO_JOININFO);
    (on, ji, nk)
}
pub(crate) fn probe_safety(
    root: *mut sift_abi::PgNode,
    shape: *mut sift_abi::PgNode,
    quals: *mut sift_abi::PgNode,
    dim: i32,
    key: i32,
) -> Result<bool, sift_host::SiftError> {
    let dim_base = fd_addr(shape, FD_SIFTAGGJOINSHAPE_DIM) as usize as u64;
    let d = (dim_base + (dim as u64) * 384) as usize as *mut sift_abi::PgNode;
    let pr = arr_rw(fd_addr(d, FD_SIFTAGGJOINDIM_PROBE), 8, key as u64, false, 0) as usize
        as *mut sift_abi::PgNode;
    safety_pred::planned_expr_may_raise_after_impl(root.cast(), pr, quals)
}
pub(crate) fn has_tests(plan: *mut sift_abi::PgNode) -> bool {
    fd_get(plan, FD_AGGPLAN_TESTS) != 0
}
