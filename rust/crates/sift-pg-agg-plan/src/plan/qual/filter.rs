#![cfg(feature = "host-pg")]
use crate::hooks::sift_store_table_operand_exact;
use crate::plan::abi::rewrite::{
    CAggPlan, MAX_TUPLE_ATTR_NUMBER, RELOPT_BASEREL, REWRITE_TAG_CASE_EXPR as TAG_CASE_EXPR,
    REWRITE_TAG_CONST as TAG_CONST, REWRITE_TAG_VAR as TAG_VAR, SIFT_AGG_JHELD_VATT, TAG_BOOL_EXPR,
    TAG_OPER_EXPR, zero_col,
};
use crate::plan::bridge::pg::{
    bms_equal, bms_is_empty, copy_object, lappend, list_concat, list_first, list_len, list_make1,
    list_make2, list_nth, make_var, run_pg, tag_of,
};
use crate::plan::bridge::pt::PlanRestHost;
use crate::plan::cte::cols_api;
use crate::plan::host::client::read;
use crate::plan::host::rewrite::{catalog, set, throwing};
use crate::plan::host::{invoke, rewrite as nodes};
use crate::plan::qual::exports::sift_agg_json_doc_att;
use crate::plan::qual::index_quals::{idx_var_rs, present_leaf_rs, ql_ext_dispatch};
use crate::plan::rewrites::plan_compile::plan_rel_impl;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::PgList;
use sift_abi::pg::{
    BOOLOID, BTGREATER_STRATEGY_NUMBER, BTLESS_STRATEGY_NUMBER, DATEOID, INT2OID, INT4OID, INT8OID,
    TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_host::SiftError;
use sift_pg_base::guard;
use sift_planner::plan_rewrites::dispatch_entry;
fn run_ql(entry: u32, args: &[u64]) -> Result<*mut sift_abi::PgNode, SiftError> {
    let host = PlanRestHost::new(&ql_ext_dispatch);
    let mut out = [0u64; 1];
    dispatch_entry(entry, &host, args, &mut out)?;
    Ok(crate::pg::node_ptr(out[0]))
}
pub fn index_complete_impl(p: *const CAggPlan) -> Result<bool, SiftError> {
    let ap = unsafe { &*p };
    if ap.index.is_null() {
        return Ok(true);
    }
    let indpred = crate::pg::node_ptr(nodes::index(ap.index.cast())[3]);
    if indpred.is_null() {
        return Ok(true);
    }
    let mut cl = ptr::null_mut::<sift_abi::PgNode>();
    for ri in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
            crate::pg::u64_const::<PgList>(nodes::relation(ap.rel.cast())[3]).cast(),
        )
    } {
        cl = lappend(
            cl.cast(),
            nodes::restriction(crate::plan::join::pg::u64_p(ri))[0],
        )?
        .cast();
    }
    Ok(catalog::implied(indpred, cl.cast())? != 0)
}
pub fn index_qual_impl(p: *mut CAggPlan, clause: u64) -> Result<*mut sift_abi::PgNode, SiftError> {
    run_ql(38, &[(p.cast::<c_void>()) as usize as u64, clause])
}
pub fn conjuncts_impl(clause: *mut sift_abi::PgNode) -> Result<*mut sift_abi::PgNode, SiftError> {
    if clause.is_null() {
        return Ok(ptr::null_mut());
    }
    if tag_of(clause) != TAG_BOOL_EXPR || nodes::boolean(clause)[0] != 0 {
        return list_make1(clause);
    }
    run_ql(39, &[clause as usize as u64])
}
fn fast_plain_btree_quals(p: *mut CAggPlan) -> Result<bool, SiftError> {
    let ap = unsafe { &mut *p };
    let r0 = nodes::relation(ap.rel.cast());
    let relid = (r0[0] & 0xFFFF) as u32;
    let reloptkind = ((r0[0] >> 16) & 0xFF) as u32;
    let indpred = if !ap.index.is_null() {
        nodes::index(ap.index.cast())[3]
    } else {
        0
    };
    let has_pc = (nodes::planner_global(ap.root.cast())[1] & 1) != 0;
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
    let (mut iqs, mut kqs, mut fqs) = (
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
        ptr::null_mut::<sift_abi::PgNode>(),
    );
    for ri in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<sift_abi::PgNode>(
            crate::pg::u64_const::<PgList>(r0[3]).cast(),
        )
    } {
        let rf = nodes::restriction(crate::plan::join::pg::u64_p(ri));
        if (rf[1] & 1) != 0
            || !bms_is_empty(rf[2])
            || !bms_equal(rf[3], r0[1])?
            || tag_of(crate::pg::node_ptr(rf[0])) != TAG_OPER_EXPR
        {
            return Ok(false);
        }
        let eo = nodes::operator(crate::pg::node_ptr(rf[0]));
        let opno = eo[0] as u32;
        if opno >= sift_abi::pg::FIRST_NORMAL_OID || list_len(crate::pg::node_ptr(eo[3])) != 2 {
            return Ok(false);
        }
        let a0 = list_first(crate::pg::node_ptr(eo[3]))?.cast::<c_void>();
        let a1 = list_nth(crate::pg::node_ptr(eo[3]), 1)?.cast::<c_void>();
        let (v, kc, swapped) = match (tag_of(a0.cast()), tag_of(a1.cast())) {
            (TAG_VAR, TAG_CONST) => (a0, a1, false),
            (TAG_CONST, TAG_VAR) => (a1, a0, true),
            _ => return Ok(false),
        };
        let k0 = nodes::constant(kc.cast());
        let v0 = nodes::var(v.cast());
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
        if !matches!(
            vt,
            INT2OID | INT4OID | INT8OID | BOOLOID | DATEOID | TIMESTAMPOID | TIMESTAMPTZOID
        ) {
            return Ok(false);
        }
        let mut col = zero_col();
        if !cols_api::plan_column_rs(p.cast(), v.cast(), false, (&raw mut col).cast())?
            || col.jmember != 0
        {
            return Ok(false);
        }
        let fam = u64::from(cols_api::plan_opfamily_rs(p.cast(), i32::from(col.attno))) as u32;
        let eff_op = if swapped {
            catalog::operator_info(u64::from(opno))?[2] as u32
        } else {
            opno
        };
        let strat = if fam != 0 && eff_op != 0 {
            catalog::operator_strategy(u64::from(eff_op), u64::from(fam), 0)?.0 as i32
        } else {
            0
        };
        if !(BTLESS_STRATEGY_NUMBER..=BTGREATER_STRATEGY_NUMBER).contains(&strat) {
            return Ok(false);
        }
        if ap.is_table
            && invoke::bool_u32_int_ptr_bool(
                sift_store_table_operand_exact as *mut sift_abi::PgNode,
                u64::from(col.typid),
                strat as i64 as u64,
                kc.cast(),
                1,
            )? == 0
        {
            return Ok(false);
        }
        let q = copy_object(crate::pg::node_ptr(rf[0]))?;
        let args = if swapped {
            list_make2(copy_object(v.cast())?, copy_object(kc.cast())?)?.cast::<PgList>()
        } else {
            read::op_args(crate::pg::node_ptr(q))
        };
        let iv = crate::pg::node_ptr(idx_var_rs(v.cast(), col.attno - 1)?);
        crate::plan::host::client::list_replace(args, 0, iv);
        set::operator_args(q, args.cast(), u64::from(eff_op));
        set::operator_function(q, catalog::operator_info(u64::from(eff_op))?[0]);
        iqs = lappend(iqs.cast(), q)?.cast();
        if !ap.index.is_null() {
            let nk = ((nodes::index(ap.index.cast())[1] >> 16) & 0xFFFF) as i32;
            if col.attno >= 1 && col.attno <= nk {
                kqs = lappend(kqs.cast(), crate::plan::join::pg::u64_p(ri))?.cast();
            }
        }
        fqs = (lappend(fqs.cast(), copy_object(crate::pg::node_ptr(rf[0]))?)?).cast();
    }
    let _ = throwing::change_vars(fqs.cast(), u64::from(relid))?;
    ap.spec.fact_quals = fqs.cast();
    ap.spec.marker = ptr::null_mut();
    ap.spec.vqual_ordered = false;
    ap.spec.vqual_prune_n = 0;
    ap.batch_quals = ptr::null_mut();
    ap.spec.indexqual = list_concat(ap.spec.indexqual.cast(), iqs.cast())?.cast();
    ap.key_quals = list_concat(ap.key_quals.cast(), kqs.cast())?.cast();
    Ok(true)
}
pub fn compile_quals_impl(p: *mut CAggPlan) -> Result<bool, SiftError> {
    if fast_plain_btree_quals(p)? {
        return Ok(true);
    }
    Ok(!run_ql(41, &[(p.cast::<c_void>()) as usize as u64])?.is_null())
}
pub unsafe extern "C" fn sift_agg_doc_present_var(
    p: *const CAggPlan,
    doc: *const c_void,
    att: *mut c_int,
) -> *mut c_void {
    unsafe {
        crate::pg::node_ptr(run_pg(0u64, || {
            let ap = &*p;
            if (!ap.is_table && ap.colrel.is_null()) || ap.ops.is_null() {
                return Ok(0);
            }
            let jbits = nodes::features(ap.ops.cast())[2];
            let has_j = nodes::store_ops(ap.ops.cast())[2] != 0;
            let exact_v = (jbits & 1) != 0;
            let doc_pres = ((jbits >> 1) & 1) != 0;
            let is_u = !ap.xseed.is_null() && (*ap.xseed).unnest;
            if !has_j || !doc_pres || (!exact_v && is_u) {
                return Ok(0);
            }
            let rel = plan_rel_impl(p)?;
            let mut a_out: c_int = 0;
            if invoke::bool_ptr_ptr_ptr(
                sift_agg_json_doc_att as *mut sift_abi::PgNode,
                (&raw const rel) as *mut sift_abi::PgNode,
                doc as *mut sift_abi::PgNode,
                (&raw mut a_out).cast(),
            )? == 0
            {
                return Ok(0);
            }
            let leaf = present_leaf_rs(p, a_out)?;
            if leaf < 0 {
                return Ok(0);
            }
            guard::write_opt(att, a_out);
            let relid = (nodes::relation(ap.rel.cast())[0] & 0xFFFF) as u32;
            make_var(
                relid,
                (SIFT_AGG_JHELD_VATT + leaf) as i16,
                INT8OID,
                -1,
                0,
                0,
            )
        }))
        .cast()
    }
}
pub unsafe extern "C" fn sift_agg_index_qual(p: *mut CAggPlan, clause: *mut c_void) -> *mut c_void {
    unsafe {
        run_pg(ptr::null_mut(), || {
            (index_qual_impl(p, (clause) as usize as u64)).map(|p| p.cast())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_guarded_qual(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *const c_void,
    ri: *const c_void,
) -> *mut c_void {
    if ri.is_null() {
        return ptr::null_mut();
    }
    let cl = crate::pg::node_ptr(nodes::restriction((ri.cast_mut()) as usize as u64)[0]);
    if tag_of(cl) != TAG_CASE_EXPR {
        return cl.cast();
    }
    unsafe {
        run_pg(ptr::null_mut(), || {
            (run_ql(
                40,
                &[
                    (root) as usize as u64,
                    (rel.cast_mut()) as usize as u64,
                    (ri.cast_mut()) as usize as u64,
                ],
            ))
            .map(|p| p.cast())
        })
    }
}
