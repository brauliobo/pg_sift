#![cfg(feature = "host-pg")]
use crate::hooks::store_table_operand_exact;
use crate::pg::NodeOpt;
use crate::plan::abi::rewrite::{
    CAggPlan, MAX_TUPLE_ATTR_NUMBER, RELOPT_BASEREL, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_JHELD_VATT, TAG_BOOL_EXPR, TAG_OPER_EXPR,
    zero_col,
};
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, copy_object, lappend, list_concat, list_first, list_len, list_make1, list_make2, list_nth,
    make_var, run_pg, tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::cte::cols_api;
use crate::plan::host::client::read;
use crate::plan::host::rewrite as nodes;
use crate::plan::host::rewrite::{catalog, set};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::index_quals::{idx_var_rs, present_leaf_rs, ql_ext_dispatch};
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use core::ffi::c_void;
use core::ptr;
use sift_abi::pg::{
    BOOLOID, BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, INT2OID, INT4OID, INT8OID, TIMESTAMPOID,
    TIMESTAMPTZOID,
};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_sys::pg as sys;
use sift_planner::plan_rewrites::dispatch_entry;
fn run_ql(entry: u32, args: &[u64]) -> Result<u64, SiftError> {
    let host = PlanRestHost::new(&ql_ext_dispatch);
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(out[0])
}
pub fn index_complete_impl(ap: &CAggPlan) -> Result<bool, SiftError> {
    if ap.index.is_null() {
        return Ok(true);
    }
    let indpred = crate::pg::node_ptr(nodes::index(crate::pg::planner_node(&ap.index.cast()))[3]);
    if indpred.is_null() {
        return Ok(true);
    }
    let mut cl = ptr::null_mut::<PgNode>();
    // SAFETY: `ap.rel` is a live `RelOptInfo` whose restriction list holds live nodes.
    for ri in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(
            crate::pg::u64_const::<PgList>(nodes::relation(ap.inputs().base)[3]).cast(),
        )
    } {
        cl = crate::pg::node_raw(lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((cl.cast::<sift_abi::PgList>()).cast()) },
            nodes::restriction(crate::plan::join::pg::u64_p(ri))[0],
        )?);
    }
    Ok(crate::plan::host::pg::ast_implied(indpred, cl.cast(), 0)? != 0)
}
pub fn index_qual_impl<'pg>(p: &'pg CAggPlan, clause: u64) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    Ok(unsafe { PgRef::from_raw(crate::pg::node_ptr(run_ql(38, &[u64_p(p), clause])?)) })
}
pub fn conjuncts_impl(clause: Option<PgRef<'_, sys::Node>>) -> Result<PgListRef<'_, sys::Node>, SiftError> {
    let Some(clause) = clause else { return Ok(PgListRef::NIL) };
    let p = clause.as_ptr().cast();
    let list = if tag_of(crate::pg::planner_node(&p)) != TAG_BOOL_EXPR || nodes::boolean(clause.cast())[0] != 0 {
        list_make1(p)?
    } else {
        crate::pg::node_ptr(run_ql(39, &[u64_p(p)])?)
    };
    Ok(unsafe { PgListRef::from_raw(list.cast()) })
}
fn fast_plain_btree_quals(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    let p: *mut CAggPlan = ap;
    let r0 = nodes::relation(ap.inputs().base);
    let relid = (r0[0] & 0xFFFF) as u32;
    let reloptkind = ((r0[0] >> 16) & 0xFF) as u32;
    let indpred = if !ap.index.is_null() { nodes::index(crate::pg::planner_node(&ap.index.cast()))[3] } else { 0 };
    let has_pc = (nodes::planner_global(ap.inputs().planner)[1] & 1) != 0;
    let hz = !ap.ops.is_null() && nodes::store_ops(ap.ops.cast())[0] != 0;
    if !ap.xseed.is_null()
        || !ap.tests.is_null()
        || ap.in_filter
        || reloptkind != RELOPT_BASEREL
        || !hz
        || indpred != 0
        || !ap.text_quals.is_null()
        || !ap.text.is_null()
        || has_pc
        || r0[3] == 0
    {
        return Ok(false);
    }
    let (mut iqs, mut kqs, mut fqs) = (ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>(), ptr::null_mut::<PgNode>());
    for ri in crate::plan::host::client::list_ptrs(crate::pg::u64_const::<PgList>(r0[3]).cast()) {
        let rf = nodes::restriction(crate::plan::join::pg::u64_p(ri));
        if (rf[1] & 1) != 0
            || !bms_is_empty(rf[2])
            || !bms_equal(rf[3], r0[1])?
            || tag_of(crate::pg::planner_node(&crate::pg::node_ptr(rf[0]))) != TAG_OPER_EXPR
        {
            return Ok(false);
        }
        let eo = nodes::operator(crate::pg::planner_operator(&crate::pg::node_ptr(rf[0])));
        let opno = eo[0] as u32;
        if opno >= sift_abi::pg::FIRST_NORMAL_OID || list_len(crate::pg::planner_node(&crate::pg::node_ptr(eo[3]))) != 2
        {
            return Ok(false);
        }
        let a0 = list_first(crate::pg::planner_list(&crate::pg::node_ptr(eo[3]))).as_ptr().cast::<c_void>();
        let a1 = list_nth(crate::pg::planner_list(&crate::pg::node_ptr(eo[3])), 1).as_ptr().cast::<c_void>();
        let (v, kc, swapped) =
            match (tag_of(crate::pg::planner_node(&a0.cast())), tag_of(crate::pg::planner_node(&a1.cast()))) {
                (TAG_VAR, TAG_CONST) => (a0, a1, false),
                (TAG_CONST, TAG_VAR) => (a1, a0, true),
                _ => return Ok(false),
            };
        let k0 = nodes::constant(crate::pg::planner_node(&kc.cast()));
        let v0 = nodes::var(crate::pg::planner_node(&v.cast()));
        let va = v0[1] as i64 as i32;
        let vt = (v0[2] >> 32) as u32;
        if ((k0[2] >> 32) & 1) != 0
            || (v0[0] as u32) != relid
            || (v0[2] as u32) != 0
            || va <= 0
            || va > MAX_TUPLE_ATTR_NUMBER
            || vt != k0[0] as u32
        {
            return Ok(false);
        }
        if !matches!(vt, INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID) {
            return Ok(false);
        }
        let mut col = zero_col();
        if !cols_api::plan_column_rs(p.cast(), v.cast(), false, &mut col)? || col.jmember != 0 {
            return Ok(false);
        }
        let fam = u64::from(cols_api::plan_opfamily_rs(p.cast(), i32::from(col.attno))) as u32;
        let eff_op = if swapped { catalog::operator_info(u64::from(opno))?[2] as u32 } else { opno };
        let strat = if fam != 0 && eff_op != 0 {
            catalog::operator_strategy(u64::from(eff_op), u64::from(fam), 0)?.0 as i32
        } else {
            0
        };
        if !(BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
            return Ok(false);
        }
        if ap.is_table && !unsafe { store_table_operand_exact(col.typid, strat as i32, kc.cast(), true) }? {
            return Ok(false);
        }
        let q = copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(rf[0])) })?;
        let args = if swapped {
            crate::pg::node_raw(list_make2(
                copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(v.cast()) })?,
                copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(kc.cast()) })?,
            )?)
            .cast::<PgList>()
        } else {
            read::op_args(crate::pg::node_ptr(q))
        };
        let iv = crate::pg::node_ptr(idx_var_rs(crate::pg::planner_node(&v.cast()), col.attno - 1)?);
        crate::plan::host::client::list_replace(args, 0, iv);
        set::operator_args(
            crate::pg::planner_operator(&crate::pg::node_ptr(q))
                .ok_or_else(|| sift_host::SiftError::invariant("expected operator"))?,
            crate::pg::planner_list(&args.cast()),
            u64::from(eff_op),
        );
        set::operator_function(q, catalog::operator_info(u64::from(eff_op))?[0]);
        iqs = crate::pg::node_raw(lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw((iqs.cast::<sift_abi::PgList>()).cast()) },
            q,
        )?);
        if !ap.index.is_null() {
            let nk = ((nodes::index(crate::pg::planner_node(&ap.index.cast()))[1] >> 16) & 0xFFFF) as i32;
            if col.attno >= 1 && col.attno <= nk {
                kqs = crate::pg::node_raw(lappend(
                    unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(kqs.cast()) },
                    crate::plan::join::pg::u64_p(ri),
                )?)
                .cast();
            }
        }
        fqs = (lappend(
            unsafe { sift_pg_base::pg::borrow::PgListRef::from_raw(fqs.cast()) },
            copy_object(unsafe { sift_pg_base::pg::borrow::PgRef::from_raw(crate::pg::node_ptr(rf[0])) })?,
        )?)
        .as_ptr();
    }
    let _ = crate::plan::host::pg::ast_change_vars(fqs.cast(), u64::from(relid), 1, 0)?;
    ap.spec.fact_quals = fqs.cast();
    ap.spec.marker = ptr::null_mut();
    ap.spec.vqual_ordered = false;
    ap.spec.vqual_prune_n = 0;
    ap.batch_quals = ptr::null_mut();
    ap.spec.indexqual = list_concat(ap.spec.indexqual.cast(), iqs.cast())?.cast();
    ap.key_quals = list_concat(ap.key_quals.cast(), kqs.cast())?.cast();
    Ok(true)
}
pub fn compile_quals_impl(ap: &mut CAggPlan) -> Result<bool, SiftError> {
    if fast_plain_btree_quals(ap)? {
        return Ok(true);
    }
    Ok(run_ql(41, &[u64_p(ptr::from_mut(ap))])? != 0)
}
pub(crate) fn doc_present_var<'pg>(ap: &CAggPlan, doc: NodeOpt<'pg>) -> Result<NodeOpt<'pg>, SiftError> {
    if (!ap.is_table && ap.colrel.is_null()) || ap.ops.is_null() {
        return Ok(None);
    }
    let jbits = nodes::features(ap.ops.cast())[2];
    let has_j = nodes::store_ops(ap.ops.cast())[2] != 0;
    let exact_v = (jbits & 1) != 0;
    let doc_pres = ((jbits >> 1) & 1) != 0;
    let is_u = super::index_quals::has_unnest_seed(ap);
    if !has_j || !doc_pres || (!exact_v && is_u) {
        return Ok(None);
    }
    let rel = plan_rel_impl(ap)?;
    let Some(a_out) = crate::plan::qual::jsonb::doc_of(Some(&rel), doc)? else {
        return Ok(None);
    };
    let leaf = present_leaf_rs(ap, a_out)?;
    if leaf < 0 {
        return Ok(None);
    }
    let relid = (nodes::relation(ap.inputs().base)[0] & 0xFFFF) as u32;
    let var = make_var(relid, (SIFT_AGG_JHELD_VATT + leaf) as i16, INT8OID, -1, 0, 0)?;
    Ok(unsafe { crate::pg::borrow_node(crate::pg::node_ptr(var)) })
}
pub(crate) fn guarded_qual_impl<'pg>(
    root: Option<PgRef<'pg, sys::PlannerInfo>>,
    rel: Option<PgRef<'pg, sys::RelOptInfo>>,
    ri: Option<PgRef<'pg, sys::RestrictInfo>>,
) -> Result<NodeOpt<'pg>, SiftError> {
    let Some(ri) = ri else { return Ok(None) };
    let cl = crate::pg::node_ptr(nodes::restriction(u64_p(ri.as_ptr()))[0]);
    let q = if tag_of(crate::pg::planner_node(&cl)) != TAG_CASE_EXPR {
        cl
    } else {
        crate::pg::node_ptr(run_ql(40, &[u64_p(root.as_ptr()), u64_p(rel.as_ptr()), u64_p(ri.as_ptr())])?)
    };
    Ok(unsafe { PgRef::from_raw(q) })
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_guarded_qual(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const c_void,
    ri: *const c_void,
) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            guarded_qual_impl(PgRef::from_raw(root.cast()), PgRef::from_raw(rel.cast()), PgRef::from_raw(ri.cast()))
                .map(|p| p.as_ptr().cast())
        })
    }
}
