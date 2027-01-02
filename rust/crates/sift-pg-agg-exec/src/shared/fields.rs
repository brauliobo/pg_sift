use crate::abi::pg_leaves::p_u64 as u;
use core::ffi::c_void;
use sift_pg_base::sys as pg;
type RawNode = *const c_void;
macro_rules! pg_fields {
    ($($read:ident($n:ident): $count:literal => $body:expr;)*) => {
        $(
            #[inline]
            pub fn $read(node: RawNode) -> [u64; $count] {
                let $n = node.cast();
                unsafe { $body }
            }
        )*
    };
}
pg_fields! {
    query(n): 8 => {
        let q = &*(n as *const sift_pg_sys::pg::Query);
        let flags = u64::from(q.hasRowSecurity)
            | (u64::from(q.hasModifyingCTE) << 1)
            | (u64::from(!q.utilityStmt.is_null()) << 2)
            | (u64::from(!q.rowMarks.is_null()) << 3)
            | (u64::from(q.commandType == sift_pg_sys::pg::CmdType::CMD_SELECT) << 4);
        [
            u(q.cteList),
            u(q.rtable),
            u(q.rteperminfos),
            u(q.jointree),
            u(q.setOperations),
            u(q.havingQual),
            u(q.limitOffset),
            flags,
        ]
    };
    planner(n): 8 => {
        let r = &*(n as *const sift_pg_sys::pg::PlannerInfo);
        [
            u(r.parent_root),
            u(r.parse),
            u(r.glob),
            u(r.init_plans),
            u(r.append_rel_list),
            u64::from(r.qual_security_level),
            u(r.simple_rel_array),
            r.simple_rel_array_size as u64,
        ]
    };
    relation(n): 6 => {
        let ptr = n as *const sift_pg_sys::pg::RelOptInfo;
        let r = &*ptr;
        [
            u64::from(r.reloptkind.0),
            u64::from(sift_pg_sys::pg::is_dummy_rel(ptr.cast_mut())),
            u(r.subroot),
            u64::from(r.rtekind.0),
            u(r.baserestrictinfo),
            u(r.joininfo),
        ]
    };
    restriction(n): 3 => {
        let r = &*(n as *const sift_pg_sys::pg::RestrictInfo);
        [u64::from(r.security_level), u(r.orclause), u(r.clause)]
    };
    sort_group(n): 2 => [u64::from(pg::pg_sgc_sortop(n)), u64::from(pg::pg_sgc_eqop(n))];
    aggregate(n): 4 => [u(pg::pg_agg_directargs(n)), u(pg::pg_agg_order(n)), u(pg::pg_agg_distinct(n)), u(pg::pg_agg_args(n))];
    subplan(n): 8 => [u64::from(pg::pg_subplan_plan_id(n) as u32), pg::pg_subplan_type(n) as i64 as u64, u64::from(pg::pg_subplan_first_col_type(n)), u64::from(pg::pg_subplan_use_hash_table(n)), u(pg::pg_subplan_testexpr(n)), u(pg::pg_subplan_par_param(n)), u(pg::pg_subplan_args(n)), u(pg::pg_subplan_set_param(n))];
    cte(n): 3 => [u(pg::pg_cte_name(n)), u64::from(pg::pg_cte_recursive(n)), u(pg::pg_cte_query(n))];
    range_function(n): 1 => [u(pg::pg_rtfunc_expr(n))];
    rte(n): 8 => {
        let flags = u64::from(pg::pg_rte_security_barrier(n)) | (u64::from(pg::pg_rte_self_reference(n)) << 1) | (u64::from(pg::pg_rte_inh(n)) << 2) | (u64::from(!pg::pg_rte_security_quals(n).is_null()) << 3) | (u64::from(!pg::pg_rte_tablesample(n).is_null()) << 4) | (u64::from(pg::pg_rte_relkind(n)) << 8) | (u64::from(pg::pg_rte_funcordinality(n)) << 16);
        [pg::pg_rte_kind(n) as i64 as u64, u64::from(pg::pg_rte_relid(n)), flags, u64::from(pg::pg_rte_perminfoindex(n)), u(pg::pg_rte_functions(n)), u(pg::pg_rte_values_lists(n)), u(pg::pg_rte_ctename(n)), u64::from(pg::pg_rte_ctelevelsup(n))]
    };
    global(n): 1 => [u(pg::pg_pglob_subroots(n))];
    index(n): 5 => [u64::from(pg::pg_idxopt_hypothetical(n)), u(pg::pg_idxopt_indpred(n)), u64::from(pg::pg_idxopt_pred_ok(n)), i64::from(pg::pg_idxopt_ncolumns(n)) as u64, u(pg::pg_idxopt_indexkeys(n))];
    set_operation(n): 3 => [pg::pg_setop_op(n) as i64 as u64, u64::from(pg::pg_setop_all(n)), u(pg::pg_setop_larg(n))];
}
