//! JSONB order and qualification helpers (ported from `postgres/ast/json.c`).
use crate::abi::consts::{
    SIFT_AGG_JF8_VATT, SIFT_AGG_JINT_VATT, SIFT_AGG_JMEMBER_VATT, SIFT_AGG_JPRES_VATT, SIFT_AGG_JVIRT_SPAN,
    SIFT_AGG_JVIRT_VATT, SVD_PG_EXPR,
};
use crate::ile::jsonb::{sift_agg_json_check_safe, sift_agg_json_check_vatt_safe, sift_agg_strip_safe_json_casts};
use crate::ile::safety::{agg_planned_expr_may_raise, agg_planned_qual_may_raise};
use crate::plan::abi::rewrite::CAggPlan;
use crate::plan::cte::exports::sift_agg_plan_json_vars;
use crate::plan::host::inlines::sift_agg_col_input_attno;
use crate::plan::host::pg::{pg_direct, pg_plain};
use crate::plan::join::pg::u64_p;
use crate::plan::qual::filter::sift_agg_guarded_qual;
use crate::plan::s1::exports::sift_agg_pgexpr_item;
use crate::plan::unnest::exists::plan::sift_agg_unnest_test_ri;
use core::ffi::c_int;
use core::ptr;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::pg::FLOAT8OID;
use sift_agg_vexpr::ast::PgPtr;
use sift_host::SiftError;
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f2_agg_preagg_core::CSiftAggPgItem;
use sift_pg_agg_exec::abi::win_topn::CSiftStoreOps;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_pg_sys::pg::{
    JsonExpr, List, Node, QualCost, RestrictInfo, SortGroupClause, TargetEntry, contain_leaked_vars,
    contain_window_function, cost_qual_eval_node, get_sortgroupclause_expr, list_copy_head, list_member_ptr,
};

#[inline]
const fn vatt_raises(attno: c_int) -> bool {
    (attno >= SIFT_AGG_JF8_VATT && attno < SIFT_AGG_JPRES_VATT) || attno >= SIFT_AGG_JINT_VATT
}

pg_plain!(jcol_read(p: &CAggPlan, c: &CSiftAggCol) -> c_int => {
    if sift_agg_json_check_safe(Some(p), Some(c)) {
        return -1;
    }
    if c.jmember > 0 {
        let attno = sift_agg_col_input_attno(PgRef::from_raw(c)) as c_int;
        SIFT_AGG_JVIRT_SPAN + attno - SIFT_AGG_JMEMBER_VATT
    } else if c.jleaf > 0 && !c.jtype && (c.jint || c.jsonb_cast || c.typid == FLOAT8OID) {
        c.jleaf
    } else {
        -1
    }
});

pub(crate) fn jvatt_read(p: &CAggPlan, att: c_int) -> c_int {
    if att >= SIFT_AGG_JMEMBER_VATT {
        if sift_agg_json_check_vatt_safe(Some(p), att) { -1 } else { SIFT_AGG_JVIRT_SPAN + att - SIFT_AGG_JMEMBER_VATT }
    } else if vatt_raises(att) {
        if sift_agg_json_check_vatt_safe(Some(p), att) { -1 } else { (att - SIFT_AGG_JVIRT_VATT) % SIFT_AGG_JVIRT_SPAN }
    } else {
        -1
    }
}

pg_plain!(pub(crate) order_flags(p: &CAggPlan) -> u64 => {
    let j = p.ops.cast::<CSiftStoreOps>().as_ref().and_then(|o| o.jsonb.as_ref());
    let mut flags = u64::from(!p.text.is_null());
    if let Some(j) = j {
        flags |= 2;
        flags |= u64::from(j.raise_after_quals) << 2;
        flags |= u64::from(j.raise_after_filter) << 3;
        flags |= u64::from(j.raise_in_groups) << 4;
        flags |= u64::from(j.tests_raise_in_groups) << 5;
        flags |= u64::from(j.unnest_raise_rows) << 6;
    }
    flags
});

pg_direct!(pgexpr_item_fill(p: &CAggPlan, att: c_int, it: &mut CSiftAggPgItem) -> () => {
    let d = &p.spec.derive[(att - 1) as usize];
    sift_agg_pgexpr_item(ptr::from_ref(&p.spec).cast(), d, ptr::from_mut(it).cast());
});

pub(crate) fn order_reads(p: &CAggPlan, att: c_int) -> Result<Vec<i32>, SiftError> {
    let d = &p.spec.derive[(att - 1) as usize];
    if d.kind != SVD_PG_EXPR {
        let mut out = Vec::with_capacity(1 + d.ncond.max(0) as usize);
        out.push(jcol_read(p, &d.src));
        for i in 0..(d.ncond.max(0) as usize) {
            out.push(jcol_read(p, &d.cond[i]));
        }
        return Ok(out);
    }
    let mut it = CSiftAggPgItem::new_zeroed();
    pgexpr_item_fill(p, att, &mut it)?;
    let mut out = Vec::with_capacity(it.nin.max(0) as usize);
    for i in 0..(it.nin.max(0) as usize) {
        let rd = jvatt_read(p, it.col[i].attno);
        out.push(if rd >= 0 { rd } else { jcol_read(p, &it.col[i]) });
    }
    Ok(out)
}

pg_plain!(pub(crate) order_group(p: &CAggPlan, att: c_int) -> bool => {
    let Some(schema) = p.leaves.schema.as_ref() else {
        return false;
    };
    att > 0 && schema.cols().get((att - 1) as usize).is_some_and(|c| c.kind == SIFT_COLK_GROUP)
});

pg_plain!(pub(crate) order_member(p: &CAggPlan, att: c_int) -> c_int => {
    let at = ((att - SIFT_AGG_JMEMBER_VATT) / 2) as usize;
    let is_cast = (att - SIFT_AGG_JMEMBER_VATT) % 2 == 1;
    let members = PgListRef::<List>::from_raw(p.spec.jmembers.cast());
    let Some(m) = members.get(at) else {
        return SIFT_AGG_JVIRT_SPAN;
    };
    let ints = PgListRef::<Node>::from_raw(m.as_ptr());
    let typid = ints.get(2).and_then(PgRef::cast::<sift_pg_sys::pg::Integer>).map_or(0, |v| v.ival());
    SIFT_AGG_JVIRT_SPAN + if is_cast { typid } else { 0 }
});

pub(crate) fn order_formatted(node: Option<PgRef<'_, JsonExpr>>) -> PgPtr {
    node.map_or(0, |n| u64_p(n.formatted_expr().as_ptr()))
}

pg_direct!(pub(crate) order_leaked(node: Option<PgRef<'_, Node>>) -> bool => {
    node.is_some_and(|n| contain_leaked_vars(n.as_ptr()))
});

pg_direct!(pub(crate) order_cost(p: &CAggPlan, ri: Option<PgRef<'_, RestrictInfo>>) -> f64 => {
    let Some(ri) = ri else {
        return 0.0;
    };
    let mut qc = QualCost { startup: 0.0, per_tuple: 0.0 };
    cost_qual_eval_node(&mut qc, ri.clause().as_ptr(), p.root.cast());
    qc.startup + qc.per_tuple
});

pg_direct!(pub(crate) order_qual(p: &CAggPlan, ri: Option<PgRef<'_, RestrictInfo>>) -> (bool, PgPtr, PgPtr, bool, bool) => {
    let Some(ri) = ri else {
        return (false, 0, 0, false, false);
    };
    let pseudo = ri.pseudoconstant();
    let clause = u64_p(ri.clause().as_ptr());
    let guarded = u64_p(sift_agg_guarded_qual(PgRef::from_raw(p.root.cast()), PgRef::from_raw(p.rel.cast()), Some(ri)));
    let batch = list_member_ptr(p.batch_quals.cast(), ri.as_ptr().cast());
    let unnest = sift_agg_unnest_test_ri(Some(p), Some(ri));
    (pseudo, clause, guarded, batch, unnest)
});

pg_direct!(pub(crate) order_rows(mp: &CAggPlan, casts: bool) -> bool => {
    let q = &*(*mp.root.cast::<sift_pg_sys::pg::PlannerInfo>()).parse;
    let mut ok = true;
    let head = list_copy_head(q.sortClause, mp.spec.ntopk);
    for sgc in PgListRef::<SortGroupClause>::from_raw(head).iter().flatten() {
        let expr = get_sortgroupclause_expr(sgc.as_ptr(), q.targetList);
        let planned = sift_agg_plan_json_vars(ptr::from_ref(mp).cast_mut().cast(), expr.cast(), true);
        let stripped = sift_agg_strip_safe_json_casts(Some(mp), PgRef::from_raw(planned.cast()));
        if agg_planned_expr_may_raise(mp.root, stripped.as_ptr().cast()) {
            ok = false;
        }
    }
    for te in PgListRef::<TargetEntry>::from_raw(q.targetList).iter().flatten() {
        if !ok {
            break;
        }
        let expr = (*te.as_ptr()).expr;
        if contain_window_function(expr.cast()) {
            let planned = sift_agg_plan_json_vars(ptr::from_ref(mp).cast_mut().cast(), expr.cast(), true);
            let stripped = sift_agg_strip_safe_json_casts(Some(mp), PgRef::from_raw(planned.cast()));
            if agg_planned_expr_may_raise(mp.root, stripped.as_ptr().cast()) {
                ok = false;
            }
        }
    }
    if ok && !casts && !mp.spec.vqual.is_null() {
        let stripped = sift_agg_strip_safe_json_casts(Some(mp), PgRef::from_raw(mp.spec.vqual.cast()));
        if agg_planned_qual_may_raise(mp.root, stripped.as_ptr().cast()) {
            ok = false;
        }
    }
    ok
});
