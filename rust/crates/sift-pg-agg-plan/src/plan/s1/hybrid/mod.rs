#[cfg(feature = "host-pg")]
pub mod custom_scan;
#[cfg(feature = "host-pg")]
pub mod exec;
use super::{op_d, op_e, u2p};
use crate::hooks::{
    is_partition, scan_limit, score_exprs, sift_agg_par_distinct_why, sift_agg_par_fit_workers,
    sift_agg_par_participants, sift_col_rel, sift_hybrid_a_accept, sift_hybrid_a_bridge,
    sift_hybrid_end, sift_is_score_expr, sift_iter_end, sift_iter_next, sift_match_clause,
    sift_par_estimate, sift_plan_bind, sift_plan_bind_bridge, sift_plan_dir_version,
    sift_plan_docs, sift_plan_est_postings, sift_query_estimate, sift_query_touches_sift,
    sift_rank_end, sift_state_close, sift_state_query, sift_store_bool_qual,
    sift_store_ops_for_oid, sift_store_ops_may_own, sift_store_table_qual, sift_vis_begin,
    sift_vis_blocks_allvisible, sift_vis_end, sift_vis_filter_page, sorted_by_score,
};
use crate::ile::keys_src::sift_agg_table_lead;
use crate::ile::periodic_text::sift_agg_search_key_first;
use crate::plan::group::node::{
    sift_agg_group_finish, sift_agg_group_free, sift_agg_group_new, sift_agg_group_next,
};
use crate::plan::host::client::fd_ptr;
use crate::plan::host::client::field_pointer;
use crate::plan::host::client::{fd_get, fd_set, list_ptr, node_tags, read};
use crate::plan::host::externs::sift_ap_s1_cb;
use crate::plan::host::fields::*;
use crate::plan::host::inlines::pack;
use crate::plan::host::snapshot;
use crate::plan::host::{invoke, pg};
use crate::plan::par::coord::sift_agg_par_count_distinct;
use crate::plan::pb::exports::card::{sift_agg_index_prune, sift_agg_table_prune};
use crate::plan::pb::exports::{
    sift_agg_plan_shape, sift_agg_refuse, sift_hybrid_par_add_partial,
    sift_hybrid_par_can_parallel, sift_hybrid_par_shape_ok,
};
use crate::plan::rewrites::path_build::{
    sift_agg_add_path, sift_agg_make_parallel_path, sift_agg_make_path,
};
use crate::plan::s1::exports::{sift_agg_has_float_sum_avg, sift_agg_spec_serial_why};
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_agg_abi::externs::{create_gather_path, sift_vis_nblocks};
pub fn hyb_scratch_ptrs(
    sc: *mut sift_abi::PgNode,
) -> Result<[*mut sift_abi::PgNode; 5], SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p[3] = [sc], i = [9]);
    let r = op_d(11, ap)?;
    Ok([
        r.plan.cast(),
        r.input.cast(),
        r.expression.cast(),
        r.target.cast(),
        r.relation.cast(),
    ])
}
pub fn hyb_serves(ops: *mut sift_abi::PgNode) -> bool {
    if ops.is_null() {
        return false;
    }
    let hy = field_pointer(ops, FD_SIFTSTOREOPS_HYBRID);
    !hy.is_null()
        && fd_get(hy, FD_SIFTHYBRIDOPS_SCAN) != 0
        && fd_get(hy, FD_SIFTHYBRIDOPS_FOLD_BEGIN) != 0
}
pub fn plan_shape(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    sub: i64,
) -> Result<(u64, u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let ok = (sub == 0
        || invoke::bool_ptr_ptr_ptr(sift_agg_plan_shape as *mut sift_abi::PgNode, a0, a1, a2)?
            != 0)
        && !a3.is_null()
        && invoke::bool_ptr_ptr_ptr_bool(
            sift_hybrid_par_shape_ok as *mut sift_abi::PgNode,
            a0,
            a1,
            a3,
            u64::from(sub != 0),
        )? != 0;
    out[1] = (invoke::ptr_ptr_ptr(score_exprs as *mut sift_abi::PgNode, a0, a1)?) as usize as u64;
    let relid = fd_get(a1, FD_RELOPTINFO_RELID);
    let il = fd_get(a1, FD_RELOPTINFO_INDEXLIST);
    let touches = invoke::bool_ptr(sift_query_touches_sift as *mut sift_abi::PgNode, a0)?;
    out[2] = relid | (touches << 32);
    out[3] = il;
    let is_part = invoke::bool_ptr(is_partition as *mut sift_abi::PgNode, a1)?;
    let sing =
        crate::plan::host::client::bitmap(field_pointer(a0, FD_PLANNERINFO_ALL_BASERELS).cast())
            .membership()
            == 1;
    let g7 = snapshot::store_settings();
    out[0] = u64::from(ok) | (is_part << 1) | (u64::from(sing) << 2) | (g7.format_version << 32);
    Ok((out[0], out[1], out[2], out[3]))
}
pub fn store_ops_may_own(a0: *mut sift_abi::PgNode) -> Result<(u64, u64, u64, u64), SiftError> {
    let pred = fd_get(a0, FD_INDEXOPTINFO_INDPRED);
    let pok = fd_get(a0, FD_INDEXOPTINFO_PREDOK);
    let hyp = fd_get(a0, FD_INDEXOPTINFO_HYPOTHETICAL);
    let am = fd_get(a0, FD_INDEXOPTINFO_RELAM);
    let oid = fd_get(a0, FD_INDEXOPTINFO_INDEXOID);
    let nc = fd_get(a0, FD_INDEXOPTINFO_NCOLUMNS);
    let nkc = fd_get(a0, FD_INDEXOPTINFO_NKEYCOLUMNS);
    let ik = fd_get(a0, FD_INDEXOPTINFO_INDEXKEYS);
    let opf = fd_get(a0, FD_INDEXOPTINFO_OPFAMILY);
    let cand = (pred == 0 || pok != 0) && hyp == 0 && {
        sift_store_ops_may_own(am as u32, false)
            && hyb_serves(invoke::ptr_u32_bool(
                sift_store_ops_for_oid as *mut sift_abi::PgNode,
                oid,
                0,
            )?)
    };
    let ti = u64::from(crate::ile::periodic_text::text_index_ok(a0)?);
    Ok((
        oid | ((nc as u32 as u64) << 32),
        ti | (u64::from(cand) << 1)
            | (u64::from(am == 403 && pred == 0) << 2)
            | (u64::from(pred != 0) << 3)
            | ((nkc as u32 as u64) << 32),
        ik,
        opf,
    ))
}
pub fn plannerinfo_processed_tlist_fields(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
) -> Result<
    (
        *mut sift_abi::PgList,
        *mut sift_abi::PgList,
        *mut sift_abi::PgList,
        *mut sift_abi::PgList,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        out[1] = fd_ptr(a0, FD_PLANNERINFO_PROCESSED_TLIST).cast();
        out[2] = (fd_get(u2p(a2), FD_GROUPPATHEXTRADATA_HAVINGQUAL) as usize
            as *mut sift_abi::PgNode)
            .cast();
        out[3] = if !a1.is_null() {
            fd_ptr(a1, FD_RELOPTINFO_BASERESTRICTINFO).cast()
        } else {
            ptr::null_mut()
        };
        Ok(if !a1.is_null() {
            fd_get(
                field_pointer(a1, FD_RELOPTINFO_RELTARGET),
                FD_PATHTARGET_EXPRS,
            ) as usize as *mut sift_abi::PgNode
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        })
    };
    out[0] = value?.cast();
    Ok((
        out[0].cast::<sift_abi::PgList>(),
        out[1].cast::<sift_abi::PgList>(),
        out[2].cast::<sift_abi::PgList>(),
        out[3].cast::<sift_abi::PgList>(),
    ))
}
pub fn volatile(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        let cl = fd_ptr(a0, FD_RESTRICTINFO_CLAUSE);
        let pc = fd_get(a0, FD_RESTRICTINFO_PSEUDOCONSTANT);
        let vol = pg::ast_volatile(cl)?;
        let is_or = pg::ast_is_or(cl);
        ap.plan = cl.cast();
        ap.value = a1;
        ap.kind = 0;
        let has_sc = op_d(11, ap)?.action;
        out[1] = pc | (vol << 1) | (is_or << 2) | (has_sc << 3);
        out[2] = if is_or != 0 {
            crate::plan::host::client::list_length(field_pointer(cl, FD_BOOLEXPR_ARGS).cast())
        } else {
            0
        };
        Ok(cl)
    };
    out[0] = (value?) as usize as u64;
    Ok((out[0], out[1], out[2]))
}
pub fn match_clause(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut q = ptr::null_mut::<sift_abi::PgNode>();
    let ok = invoke::bool_ptr_ptr_ptr(
        sift_match_clause as *mut sift_abi::PgNode,
        a0,
        a1,
        (&raw mut q).cast(),
    )? as usize as *mut sift_abi::PgNode;
    Ok((ok, q.cast()))
}
pub fn const_isnull(a2: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    if a2.is_null() {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    if node_tags(a2, false).1 == 7 && read::const_isnull(a2) != 0 {
        return {
            out[0] = 0;
            Ok(out[0])
        };
    }
    out[0] = u64::from(
        pg::ast_has_vars(a2)? == 0 && pg::ast_volatile(a2)? == 0 && pg::ast_subplans(a2)? == 0,
    );
    Ok(out[0])
}
pub fn mutable(a2: *mut sift_abi::PgNode, a3: u64) -> Result<u64, SiftError> {
    let mut out = [0u64; 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    if pg::ast_mutable(a2)? != 0 {
        return {
            out[0] = 1;
            Ok(out[0])
        };
    }
    pack!(ap, p = [a2], u[1] = [a3], i = [0]);
    out[0] = op_d(11, ap)?.action;
    Ok(out[0])
}
pub fn rte_relid(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let rid = read::rte_relid(a0);
    let ops = if crate::plan::host::inlines::sift_relid_is_sift_table(rid)? {
        invoke::ptr_u32_bool(sift_store_ops_for_oid as *mut sift_abi::PgNode, rid, 1)?
    } else {
        ptr::null_mut()
    };
    let tbl = hyb_serves(ops)
        && fd_get(ops, FD_SIFTSTOREOPS_ZONE) != 0
        && invoke::bool_u32_bool_ptr(field_pointer(ops, FD_SIFTSTOREOPS_SCHEMA), rid, 1, a1)? != 0;
    let nk = tbl
        && fd_get(
            field_pointer(ops, FD_SIFTSTOREOPS_HYBRID),
            FD_SIFTHYBRIDOPS_NUMERIC_KEYS,
        ) != 0;
    Ok((u64::from(tbl) | (u64::from(nk) << 1), rid))
}
pub fn store_table_qual(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr_ptr(sift_store_table_qual as *mut sift_abi::PgNode, a0, a1)
}
pub fn planner_settings(f: &mut [f64; 4]) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let g0 = snapshot::planner_settings();
    let g6 = snapshot::path_settings();
    let g7 = snapshot::store_settings();
    let en_nl_ix = ((g6.flags >> 2) & 1) != 0 && ((g6.flags >> 3) & 1) != 0;
    out[1] = g0.cache_pages as u64;
    out[2] = (g0.max_workers as u32 as u64)
        | (u64::from(en_nl_ix) << 32)
        | ((g7.block_limits & 0xFFFF) << 40);
    *f = [
        g6.granule_rows,
        g0.operator_cost,
        g0.random_cost,
        g0.tuple_cost,
    ];
    out[0] = g0.work_mem as u64;
    Ok((out[0], out[1], out[2]))
}
pub fn hyb_plan_hyb_scratch_ptrs(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
) -> Result<(u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
    let ok = invoke::bool_ptr_ptr_ptr(sorted_by_score as *mut sift_abi::PgNode, a0, a1, pk_ptr)?;
    out[1] = invoke::i64_ptr_bool(scan_limit as *mut sift_abi::PgNode, a0, 1)?;
    let se = invoke::ptr_ptr_ptr(score_exprs as *mut sift_abi::PgNode, a0, a1)?;
    out[0] = ok | (u64::from(!se.is_null()) << 1);
    Ok((out[0], out[1]))
}
pub fn clause_selectivity(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let select = pg::clause_selectivity;
    f[0] = select(a0, a1, a2 as i64, 0, ptr::null_mut())?;
    Ok(())
}
pub fn clause_list_selectivity(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: u64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let select = pg::clauselist_selectivity;
    f[0] = select(a0, a1, a2 as i64, 0, ptr::null_mut())?;
    Ok(())
}
pub fn hybrid_par_can_parallel(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    sub: i64,
) -> Result<u64, SiftError> {
    let ls = a2;
    let l = |i| list_ptr(ls.cast(), i);
    unsafe {
        sift_hybrid_par_can_parallel(
            (a0).cast(),
            (a1).cast(),
            (u64::from((a3 & 1) != 0)) != 0,
            (u64::from((a3 & 2) != 0)) != 0,
            (sub as u64) as i64,
            (l(0)).cast(),
            (l(1)).cast(),
            (l(2)).cast(),
            (l(3)).cast(),
        )
    }
    .map(u64::from)
}
pub fn add_scan_path(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    sub: i64,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let [_, _, pk_ptr, _, _] = hyb_scratch_ptrs(a2)?;
    let pk = if (sub & 1) != 0 {
        let p = unsafe { *pk_ptr.cast::<*mut sift_abi::PgNode>() };
        pg::list1(p)?
    } else {
        ptr::null_mut()
    };
    let meth = unsafe { sift_ap_s1_cb(0) };
    let cp = invoke::ptr_ptr_ptr_f64_f64_f64_ptr_ptr_ptr(
        sift_agg_make_path as *mut sift_abi::PgNode,
        a1,
        meth,
        f[0].to_bits(),
        f[1].to_bits(),
        f[2].to_bits(),
        pk,
        a4,
        ptr::null_mut(),
    )?;
    fd_set(cp, FD_PATH_PARALLEL_SAFE, u64::from((sub & 2) != 0));
    if (sub & 4) != 0 {
        let rw = read::path_rows(cp);
        unsafe {
            sift_hybrid_par_add_partial(
                (a0).cast(),
                (a1).cast(),
                (a3).cast(),
                (cp).cast(),
                f[1],
                f64::from_bits(rw),
            )
        }?;
    }
    pg::add_path(a1, cp)?;
    Ok(())
}
pub fn compile_grouped_aggregate(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: *mut sift_abi::PgNode,
    a4: *mut sift_abi::PgNode,
    sub: i64,
) -> Result<
    (
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
        *mut sift_abi::PgNode,
    ),
    SiftError,
> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(
        ap,
        p = [a0, a1, a2, a3, a4].map(|p| p.cast::<c_void>()),
        i = [6, sub]
    );
    let r = op_d(11, ap)?;
    out[1..3].copy_from_slice(&[r.plan.cast(), r.input.cast()]);
    out[0] = (r.action as usize as *mut sift_abi::PgNode).cast();
    Ok((out[0].cast(), out[1].cast(), out[2].cast()))
}
pub fn refuse() -> Result<(), SiftError> {
    invoke::void_ptr_u32_ptr_f64_f64(
        sift_agg_refuse as *mut sift_abi::PgNode,
        c"search".as_ptr().cast_mut().cast(),
        11,
        c"a scan of a btree on the other conditions reads fewer rows than the scan walks postings"
            .as_ptr()
            .cast_mut()
            .cast(),
        0.0f64.to_bits(),
        (-1.0f64).to_bits(),
    )?;
    Ok(())
}
pub fn plannerinfo_init_plans_fields(
    a0: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];
    out[1] = fd_ptr(a0, FD_PLANNERINFO_INIT_PLANS).cast();
    out[2] = fd_ptr(
        field_pointer(a0, FD_PLANNERINFO_GLOB),
        FD_PLANNERGLOBAL_SUBPLANS,
    )
    .cast();
    out[3] = ptr::null_mut();
    out[0] = ptr::null_mut();
    Ok((out[1].cast(), out[2].cast()))
}
pub fn contains_int(a0: *mut sift_abi::PgNode, a1: u64) -> Result<(u64, u64), SiftError> {
    Ok((
        crate::plan::host::client::contains_int(
            field_pointer(a0, FD_SUBPLAN_SETPARAM).cast(),
            a1 as i32 as i64,
        ),
        fd_get(a0, FD_SUBPLAN_PLAN_ID) as u32 as u64,
    ))
}
pub fn const_value(a0: *mut sift_abi::PgNode, f: &mut [f64; 4]) -> Result<(u64, u64), SiftError> {
    f[0] = f64::from_bits(fd_get(a0, FD_PLAN_PLAN_ROWS));
    let lim = if node_tags(a0, false).2 == 30 {
        fd_ptr(a0, FD_LIMIT_LIMITCOUNT)
    } else {
        ptr::null_mut::<sift_abi::PgNode>().cast()
    };
    let is_c = !lim.is_null() && node_tags(lim, false).1 == 7;
    Ok((
        u64::from(is_c),
        if is_c { read::const_value(lim) } else { 0 },
    ))
}
pub fn planner_rte(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
) -> Result<(*mut sift_abi::PgNode, *mut sift_abi::PgNode), SiftError> {
    let mut out = [ptr::null_mut::<sift_abi::PgNode>(); 4];

    let value: Result<*mut sift_abi::PgNode, SiftError> = {
        out[1] = fd_ptr(a0, FD_PLANNERINFO_INIT_PLANS).cast();
        out[2] = fd_ptr(
            field_pointer(a0, FD_PLANNERINFO_GLOB),
            FD_PLANNERGLOBAL_SUBPLANS,
        )
        .cast();
        out[3] = if !a1.is_null() {
            let ra = pg::planner_rte(a0.cast(), read::relopt_relid(a1))?;
            ra.cast()
        } else {
            ptr::null_mut()
        };
        Ok(if !a1.is_null() {
            fd_ptr(a1, FD_RELOPTINFO_PATHLIST)
        } else {
            ptr::null_mut::<sift_abi::PgNode>().cast()
        })
    };
    out[0] = value?.cast();
    Ok((out[0].cast(), out[3].cast()))
}
pub fn path_total(a0: *mut sift_abi::PgNode, f: &mut [f64; 4]) -> Result<(), SiftError> {
    f[0] = f64::from_bits(read::path_total(a0));
    Ok(())
}
pub fn index_column_facts(
    a0: *mut sift_abi::PgNode,
    a1: u64,
    a2: u64,
    a3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p = [a0, u2p(a1)], u[1] = [a2, a3], i = [3, 0]);
    Ok(op_d(11, ap)?.action)
}
pub fn integer_operator_strategy(a2: u64) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, u[1] = [a2], i = [3, 3]);
    Ok(op_d(11, ap)?.action)
}
pub fn collate_is_c(a2: u64) -> Result<u64, SiftError> {
    Ok(u64::from(crate::plan::host::inlines::sift_collate_is_c(
        a2,
    )?))
}
pub fn store_bool_qual(a2: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    invoke::ptr_ptr(sift_store_bool_qual as *mut sift_abi::PgNode, a2)
}
pub fn operator_strategy(a0: *mut sift_abi::PgNode, a2: u64, a3: u64) -> Result<u64, SiftError> {
    let opf = crate::plan::host::client::arr_rw(a0, 4, a3, false, 0);
    let ap = pg::operator_strategy(a2, opf)?;
    Ok(ap)
}
pub fn numeric_const_fits(
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
) -> Result<u64, SiftError> {
    let mut ap = crate::plan::host::operations::ApStarPlan::default();
    pack!(ap, p[1] = [a1, a2], u[2] = [a3], i = [3, 2]);
    Ok(op_d(11, ap)?.action)
}
pub fn widen(a2: *mut sift_abi::PgNode) -> Result<u64, SiftError> {
    let ct = fd_get(a2, FD_CONST_CONSTTYPE);
    let cv = fd_get(a2, FD_CONST_CONSTVALUE);
    let f = if ct == 700 {
        pg::widen(cv)?
    } else {
        f64::from_bits(cv)
    };
    Ok(u64::from(!f.is_nan()))
}
pub fn query_estimate(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    f: &mut [f64; 4],
) -> Result<(u64, u64, u64), SiftError> {
    let mut out = [0u64; 4];
    let avf = fd_get(a0, FD_RELOPTINFO_ALLVISFRAC);
    let pgs = fd_get(a0, FD_RELOPTINFO_PAGES);
    let tups = fd_get(a0, FD_RELOPTINFO_TUPLES);
    let mut docs = f64::from_bits(tups).max(1.0) * f[0];
    let mut posts = docs;
    let mut dict = 0.0f64;
    let ok = invoke::bool_ptr_ptr_ptr_ptr_ptr(
        sift_query_estimate as *mut sift_abi::PgNode,
        a1,
        a2,
        (&raw mut docs).cast(),
        (&raw mut posts).cast(),
        (&raw mut dict).cast(),
    )?;
    *f = [docs, posts, dict, f64::from_bits(avf)];
    out[1..3].copy_from_slice(&[pgs, tups]);
    out[0] = ok;
    Ok((out[0], out[1], out[2]))
}
pub fn pushdown_estimate(
    a0: *mut sift_abi::PgNode,
    a1: *mut sift_abi::PgNode,
    a2: *mut sift_abi::PgNode,
    a3: u64,
    a4: *mut sift_abi::PgNode,
    f: &mut [f64; 4],
) -> Result<(), SiftError> {
    let s = if !a4.is_null() {
        let ld = invoke::i16_u32(sift_agg_table_lead as *mut sift_abi::PgNode, a3)?;
        invoke::f64_ptr_u32_ptr_i16(
            sift_agg_table_prune as *mut sift_abi::PgNode,
            a0,
            a1 as usize as u64,
            a2,
            ld,
        )?
    } else {
        unsafe {
            sift_agg_index_prune(
                (a0).cast(),
                (a1).cast(),
                (a3 as usize as *mut sift_abi::PgNode).cast(),
                (a2).cast(),
            )
        }?
        .to_bits()
    };
    f[0] = f64::from_bits(s);
    Ok(())
}
pub fn aggregate_groups(
    root: *mut sift_abi::PgNode,
    scratch: *mut sift_abi::PgNode,
    rows: f64,
    nkeys: i32,
) -> Result<f64, SiftError> {
    if nkeys == 0 {
        return Ok(1.0);
    }
    let [_, _, _, _, exprs] = hyb_scratch_ptrs(scratch)?;
    pg::estimate_groups(
        root,
        unsafe { *exprs.cast::<*mut sift_abi::PgNode>() },
        rows,
    )
}
pub fn search_key_first(
    root: *mut sift_abi::PgNode,
    rel: *mut sift_abi::PgNode,
    rows: f64,
) -> Result<bool, SiftError> {
    Ok(
        unsafe { sift_agg_search_key_first((root).cast(), (rel).cast(), rows) }.map(u64::from)?
            != 0,
    )
}
