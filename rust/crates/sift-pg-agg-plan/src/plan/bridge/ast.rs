use sift_host::SiftError;
pub use sift_pg_agg_exec::shared::plan::bridge_ast::{
    BMS_ADD_MEMBER, BMS_ADD_MEMBERS, BMS_COPY, BMS_DIFFERENCE, BMS_FREE, BMS_IS_MEMBER,
    BMS_IS_SUBSET, BMS_NUM_MEMBERS, BMS_OVERLAP, BMS_SINGLETON, NF_HAS_PARAM, NF_MAY_RAISE,
    NF_RINFOS_RAISE, NF_SUBPLANS, NF_VAR_CLAUSE, NF_VARS_LVL1, NF_VOLATILE, PgAstBridge,
};
pub fn root_pg_call(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    #[cfg(feature = "host-pg")]
    return crate::ile::lat_keys::ile_root_pg_cb(op, a, b, c);
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (op, a, b, c);
        Ok([0u64; 8])
    }
}
pub unsafe fn sift_agg_root_pg_cb(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    out: *mut u64,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    unsafe {
        let _f = || {
            let v = root_pg_call(op, a, b, c)?;
            core::ptr::copy_nonoverlapping(v.as_ptr(), out, 8);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
macro_rules! forward_pg_ast_methods {
    ($($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)*) => {$(
        fn $name(&mut self, $($arg: $ty),*) -> Result<$ret, Self::Err> { self.0.$name($($arg),*) }
    )*};
}
pub(crate) use forward_pg_ast_methods;
macro_rules! impl_pg_ast_host_forward {
    ($ty:ty) => {
        impl sift_agg_vexpr::ast::PgAstHost for $ty {
            type Err = sift_host::SiftError;
            $crate::plan::bridge::ast::forward_pg_ast_methods! {
            expr_kind(n: u64) -> u32;
            strip_relabel(n: u64) -> u64;
            equal_nodes(a: u64, b: u64) -> bool;
            expr_type(n: u64) -> u32;
            base_type(oid: u32) -> u32;
            coll_det(collid: u32) -> bool;
            list_len(l: u64) -> usize;
            list_nth(l: u64, i: usize) -> u64;
            list_nth_int(l: u64, i: usize) -> i32;
            list_nth_oid(l: u64, i: usize) -> u32;
            list_append(l: u64, p: u64) -> u64;
            list_append_unique_ptr(l: u64, p: u64) -> u64;
            list_member_ptr(l: u64, p: u64) -> bool;
            list_concat(a: u64, b: u64) -> u64;
            list_copy(l: u64) -> u64;
            list_copy_tail(l: u64, skip: usize) -> u64;
            list_cons(p: u64, l: u64) -> u64;
            list_free(l: u64) -> ();
            var_info(v: u64) -> sift_agg_vexpr::ast::VarInfo;
            op_or_func_info(n: u64) -> sift_agg_vexpr::ast::OpOrFuncInfo;
            not_arg(n: u64) -> u64;
            bool_args(n: u64) -> u64;
            nulltest_info(n: u64) -> (bool, bool, u64);
            const_text_eq(n: u64, want: &str) -> bool;
            const_is_empty_jsonb(n: u64) -> bool;
            str_val_eq(s: u64, want: &str) -> bool;
            cstr_eq(a: u64, b: u64) -> bool;
            cstr_eq_str(p: u64, want: &str) -> bool;
            doc_chain(expr: u64) -> (u64, u64);
            query_rtable(q: u64) -> u64;
            query_tlist(q: u64) -> u64;
            query_ctelist(q: u64) -> u64;
            query_has_setops(q: u64) -> bool;
            query_has_sublinks(q: u64) -> bool;
            rte_info(root: u64, rte: u64) -> sift_agg_vexpr::ast::RteInfo;
            rtf_single_funcexpr(functions: u64) -> u64;
            cte_info(cte: u64) -> (u64, bool, u64);
            tle_by_resno(tlist: u64, resno: i16) -> (bool, u64);
            rte_clear_functions(rte: u64) -> ();
            }
        }
    };
}
pub(crate) use impl_pg_ast_host_forward;
macro_rules! impl_lateral_keys_host_forward {
    ($ty:ty) => {
        impl sift_agg_vexpr::lateral_keys::LateralKeysHost for $ty {
            $crate::plan::bridge::ast::forward_pg_ast_methods! {
            root_rel_array_size(root: u64) -> usize;
            root_simple_rel(root: u64, r: usize) -> u64;
            root_rtable_len(root: u64) -> usize;
            root_outer_join_rels(root: u64) -> u64;
            root_join_info_list(root: u64) -> u64;
            root_parent(root: u64) -> u64;
            root_parse_ctelist(root: u64) -> u64;
            planner_rt_fetch(root: u64, r: u32) -> u64;
            rel_snap(rel: u64) -> sift_agg_vexpr::lateral_keys::RelSnap;
            shape_meta(sh: u64) -> (u64, usize);
            shape_dim(sh: u64, d: usize) -> sift_agg_vexpr::lateral_keys::JoinDimSnap;
            shape_elem_key_rel(sh: u64, relid: u32) -> u64;
            join_role(sh: u64, var: u64) -> i32;
            bms_is_member(x: u32, a: u64) -> bool;
            bms_is_subset(a: u64, b: u64) -> bool;
            bms_overlap(a: u64, b: u64) -> bool;
            bms_num_members(a: u64) -> usize;
            bms_singleton(a: u64) -> Option<u32>;
            bms_members(a: u64) -> Vec<u32>;
            bms_add_member(a: u64, x: u32) -> u64;
            bms_add_members(a: u64, b: u64) -> u64;
            bms_difference(a: u64, b: u64) -> u64;
            bms_copy(a: u64) -> u64;
            bms_free(a: u64) -> ();
            sj_info(sj: u64) -> (i32, u64, u64, u64, u32);
            rinfo_info(ri: u64) -> (u64, u64, bool);
            gen_join_implied_eqs(root: u64, all: u64, outer: u64, rel: u64) -> u64;
            pull_var_clause(node: u64) -> u64;
            rinfos_may_raise(l: u64) -> bool;
            node_may_raise(n: u64) -> bool;
            node_volatile(n: u64) -> bool;
            node_has_subplans(n: u64) -> bool;
            node_has_param(n: u64) -> bool;
            node_has_vars_lvl1(n: u64) -> bool;
            node_has_var_clause(n: u64) -> bool;
            rel_has_subclass(relid: u32) -> bool;
            query_has_mod_or_rowmarks(q: u64) -> bool;
            remap_columns_ok(n: u64, map: &[u32]) -> (u64, bool);
            filter_dim_keys_unique(root: u64, rel: u64, have: u64, semi: bool, plain: bool) -> bool;
            keys_query_build(root: u64, rels: u64, quals: u64, cols: u64, map: &[u32]) -> u64;
            keys_order_apply(q: u64, cols: u64, keys: u64, probes: u64, scan: u64) -> ();
            fact_filtered_rows(root: u64, fact: u64) -> f64;
            var_num_distinct(root: u64, var: u64) -> f64;
            }
        }
    };
}
pub(crate) use impl_lateral_keys_host_forward;
