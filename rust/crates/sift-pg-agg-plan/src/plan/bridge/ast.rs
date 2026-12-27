//! Shared PostgreSQL AST/List/Bitmapset/Planner FFI bridge for root aggregate
//! planner modules (`lateral_keys`, `jsonb_check`, `jsonb_order`, `jsonb_exact`,
//! `lateral_memo`).
//!
//! All PostgreSQL-throwing calls go through `sift_agg_root_pg_cb` (`SIFT_HOST_TRY`
//! in `src/agg/lateral_keys.c`), guaranteeing zero `siglongjmp` across Rust frames.

pub use sift_pg_agg_exec::shared::plan_bridge_ast::{
    BMS_ADD_MEMBER, BMS_ADD_MEMBERS, BMS_COPY, BMS_DIFFERENCE, BMS_FREE, BMS_IS_MEMBER,
    BMS_IS_SUBSET, BMS_NUM_MEMBERS, BMS_OVERLAP, BMS_SINGLETON, NF_HAS_PARAM, NF_MAY_RAISE,
    NF_RINFOS_RAISE, NF_SUBPLANS, NF_VAR_CLAUSE, NF_VARS_LVL1, NF_VOLATILE, OP_BASE_TYPE,
    OP_BMS_NEXT, OP_BMS_OP, OP_BOOL_ARGS, OP_COLL_DET, OP_CONST_EMPTY_JSONB, OP_CONST_TEXT_EQ,
    OP_CSTR_EQ, OP_CSTR_EQ_STR, OP_CTE_INFO, OP_DOC_CHAIN, OP_EQUAL_NODES, OP_EXPR_KIND,
    OP_EXPR_TYPE, OP_FACT_FILTERED_ROWS, OP_FILTER_DIM_KEYS_UNIQUE, OP_GEN_IMPLIED_EQS,
    OP_JOIN_ROLE, OP_JP_CONST_NUMERIC, OP_KEYS_ORDER_APPLY, OP_KEYS_QUERY_BUILD, OP_LIST_APPEND,
    OP_LIST_APPEND_UNIQUE_PTR, OP_LIST_CONCAT, OP_LIST_CONS, OP_LIST_COPY, OP_LIST_COPY_TAIL,
    OP_LIST_FREE, OP_LIST_LEN, OP_LIST_MEMBER_PTR, OP_LIST_NTH, OP_LIST_NTH_INT, OP_LIST_NTH_OID,
    OP_NODE_FLAGS, OP_NOT_ARG, OP_NULLTEST_INFO, OP_OP_FUNC_INFO, OP_PLANNER_RT_FETCH,
    OP_PULL_VAR_CLAUSE, OP_QUERY_META, OP_QUERY_MOD_ROWMARKS, OP_QUERY_SUBLINK_QUERIES,
    OP_REL_HAS_SUBCLASS, OP_REL_SNAP, OP_REMAP_COLS_OK, OP_RINFO_INFO, OP_ROOT_META,
    OP_ROOT_SIMPLE_REL, OP_RTE_CHECK_CONJS, OP_RTE_CLEAR_FUNCS, OP_RTE_INFO, OP_RTF_SINGLE_FUNC,
    OP_SHAPE_DIM, OP_SHAPE_ELEM_REL, OP_SHAPE_META, OP_SJ_INFO, OP_STR_VAL_EQ, OP_STRIP_RELABEL,
    OP_TLE_BY_RESNO, OP_VAR_INFO, OP_VAR_NUM_DISTINCT, PgAstBridge,
};

use sift_host::SiftError;

pub fn root_pg_call(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    #[cfg(feature = "host-pg")]
    return crate::ile::lat_keys::ile_root_pg_cb(op, a, b, c);
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (op, a, b, c);
        Ok([0u64; 8])
    }
}

/// Direct Rust compatibility adapter for callers invoking `sift_agg_root_pg_cb`.
///
/// # Safety
/// `out` must point to 8 writable `u64`s and `err` must be a valid `SiftErrBuf`.
pub unsafe fn sift_agg_root_pg_cb(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    out: *mut u64,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    let _f = || {
        let v = root_pg_call(op, a, b, c)?;
        // SAFETY: caller provides 8 writable `u64` slots in `out`.
        unsafe { core::ptr::copy_nonoverlapping(v.as_ptr(), out, 8) };
        Ok(())
    };
    unsafe { crate::guard::run_ffi(err, _f) }
}

/// Forwards `PgAstHost` methods from a newtype wrapper `$ty(PgAstBridge)` to `self.0`.
macro_rules! impl_pg_ast_host_forward {
    ($ty:ty) => {
        impl sift_agg_vexpr::ast_host::PgAstHost for $ty {
            type Err = sift_host::SiftError;

            fn expr_kind(&mut self, n: u64) -> Result<u32, Self::Err> {
                self.0.expr_kind(n)
            }
            fn strip_relabel(&mut self, n: u64) -> Result<u64, Self::Err> {
                self.0.strip_relabel(n)
            }
            fn equal_nodes(&mut self, a: u64, b: u64) -> Result<bool, Self::Err> {
                self.0.equal_nodes(a, b)
            }
            fn expr_type(&mut self, n: u64) -> Result<u32, Self::Err> {
                self.0.expr_type(n)
            }
            fn base_type(&mut self, oid: u32) -> Result<u32, Self::Err> {
                self.0.base_type(oid)
            }
            fn coll_det(&mut self, collid: u32) -> Result<bool, Self::Err> {
                self.0.coll_det(collid)
            }
            fn list_len(&mut self, l: u64) -> Result<usize, Self::Err> {
                self.0.list_len(l)
            }
            fn list_nth(&mut self, l: u64, i: usize) -> Result<u64, Self::Err> {
                self.0.list_nth(l, i)
            }
            fn list_nth_int(&mut self, l: u64, i: usize) -> Result<i32, Self::Err> {
                self.0.list_nth_int(l, i)
            }
            fn list_nth_oid(&mut self, l: u64, i: usize) -> Result<u32, Self::Err> {
                self.0.list_nth_oid(l, i)
            }
            fn list_append(&mut self, l: u64, p: u64) -> Result<u64, Self::Err> {
                self.0.list_append(l, p)
            }
            fn list_append_unique_ptr(&mut self, l: u64, p: u64) -> Result<u64, Self::Err> {
                self.0.list_append_unique_ptr(l, p)
            }
            fn list_member_ptr(&mut self, l: u64, p: u64) -> Result<bool, Self::Err> {
                self.0.list_member_ptr(l, p)
            }
            fn list_concat(&mut self, a: u64, b: u64) -> Result<u64, Self::Err> {
                self.0.list_concat(a, b)
            }
            fn list_copy(&mut self, l: u64) -> Result<u64, Self::Err> {
                self.0.list_copy(l)
            }
            fn list_copy_tail(&mut self, l: u64, skip: usize) -> Result<u64, Self::Err> {
                self.0.list_copy_tail(l, skip)
            }
            fn list_cons(&mut self, p: u64, l: u64) -> Result<u64, Self::Err> {
                self.0.list_cons(p, l)
            }
            fn list_free(&mut self, l: u64) -> Result<(), Self::Err> {
                self.0.list_free(l)
            }
            fn var_info(&mut self, v: u64) -> Result<sift_agg_vexpr::ast_host::VarInfo, Self::Err> {
                self.0.var_info(v)
            }
            fn op_or_func_info(
                &mut self,
                n: u64,
            ) -> Result<sift_agg_vexpr::ast_host::OpOrFuncInfo, Self::Err> {
                self.0.op_or_func_info(n)
            }
            fn not_arg(&mut self, n: u64) -> Result<u64, Self::Err> {
                self.0.not_arg(n)
            }
            fn bool_args(&mut self, n: u64) -> Result<u64, Self::Err> {
                self.0.bool_args(n)
            }
            fn nulltest_info(&mut self, n: u64) -> Result<(bool, bool, u64), Self::Err> {
                self.0.nulltest_info(n)
            }
            fn const_text_eq(&mut self, n: u64, want: &str) -> Result<bool, Self::Err> {
                self.0.const_text_eq(n, want)
            }
            fn const_is_empty_jsonb(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.const_is_empty_jsonb(n)
            }
            fn str_val_eq(&mut self, s: u64, want: &str) -> Result<bool, Self::Err> {
                self.0.str_val_eq(s, want)
            }
            fn cstr_eq(&mut self, a: u64, b: u64) -> Result<bool, Self::Err> {
                self.0.cstr_eq(a, b)
            }
            fn cstr_eq_str(&mut self, p: u64, want: &str) -> Result<bool, Self::Err> {
                self.0.cstr_eq_str(p, want)
            }
            fn doc_chain(&mut self, expr: u64) -> Result<(u64, u64), Self::Err> {
                self.0.doc_chain(expr)
            }
            fn query_rtable(&mut self, q: u64) -> Result<u64, Self::Err> {
                self.0.query_rtable(q)
            }
            fn query_tlist(&mut self, q: u64) -> Result<u64, Self::Err> {
                self.0.query_tlist(q)
            }
            fn query_ctelist(&mut self, q: u64) -> Result<u64, Self::Err> {
                self.0.query_ctelist(q)
            }
            fn query_has_setops(&mut self, q: u64) -> Result<bool, Self::Err> {
                self.0.query_has_setops(q)
            }
            fn query_has_sublinks(&mut self, q: u64) -> Result<bool, Self::Err> {
                self.0.query_has_sublinks(q)
            }
            fn rte_info(
                &mut self,
                root: u64,
                rte: u64,
            ) -> Result<sift_agg_vexpr::ast_host::RteInfo, Self::Err> {
                self.0.rte_info(root, rte)
            }
            fn rtf_single_funcexpr(&mut self, functions: u64) -> Result<u64, Self::Err> {
                self.0.rtf_single_funcexpr(functions)
            }
            fn cte_info(&mut self, cte: u64) -> Result<(u64, bool, u64), Self::Err> {
                self.0.cte_info(cte)
            }
            fn tle_by_resno(&mut self, tlist: u64, resno: i16) -> Result<(bool, u64), Self::Err> {
                self.0.tle_by_resno(tlist, resno)
            }
            fn rte_clear_functions(&mut self, rte: u64) -> Result<(), Self::Err> {
                self.0.rte_clear_functions(rte)
            }
        }
    };
}
pub(crate) use impl_pg_ast_host_forward;

/// Forwards `LateralKeysHost` methods from a newtype wrapper `$ty(PgAstBridge)` to `self.0`.
macro_rules! impl_lateral_keys_host_forward {
    ($ty:ty) => {
        impl sift_agg_vexpr::lateral_keys_ops::LateralKeysHost for $ty {
            fn root_rel_array_size(&mut self, root: u64) -> Result<usize, Self::Err> {
                self.0.root_rel_array_size(root)
            }
            fn root_simple_rel(&mut self, root: u64, r: usize) -> Result<u64, Self::Err> {
                self.0.root_simple_rel(root, r)
            }
            fn root_rtable_len(&mut self, root: u64) -> Result<usize, Self::Err> {
                self.0.root_rtable_len(root)
            }
            fn root_outer_join_rels(&mut self, root: u64) -> Result<u64, Self::Err> {
                self.0.root_outer_join_rels(root)
            }
            fn root_join_info_list(&mut self, root: u64) -> Result<u64, Self::Err> {
                self.0.root_join_info_list(root)
            }
            fn root_parent(&mut self, root: u64) -> Result<u64, Self::Err> {
                self.0.root_parent(root)
            }
            fn root_parse_ctelist(&mut self, root: u64) -> Result<u64, Self::Err> {
                self.0.root_parse_ctelist(root)
            }
            fn planner_rt_fetch(&mut self, root: u64, r: u32) -> Result<u64, Self::Err> {
                self.0.planner_rt_fetch(root, r)
            }
            fn rel_snap(
                &mut self,
                rel: u64,
            ) -> Result<sift_agg_vexpr::lateral_keys_ops::RelSnap, Self::Err> {
                self.0.rel_snap(rel)
            }
            fn shape_meta(&mut self, sh: u64) -> Result<(u64, usize), Self::Err> {
                self.0.shape_meta(sh)
            }
            fn shape_dim(
                &mut self,
                sh: u64,
                d: usize,
            ) -> Result<sift_agg_vexpr::lateral_keys_ops::JoinDimSnap, Self::Err> {
                self.0.shape_dim(sh, d)
            }
            fn shape_elem_key_rel(&mut self, sh: u64, relid: u32) -> Result<u64, Self::Err> {
                self.0.shape_elem_key_rel(sh, relid)
            }
            fn join_role(&mut self, sh: u64, var: u64) -> Result<i32, Self::Err> {
                self.0.join_role(sh, var)
            }
            fn bms_is_member(&mut self, x: u32, a: u64) -> Result<bool, Self::Err> {
                self.0.bms_is_member(x, a)
            }
            fn bms_is_subset(&mut self, a: u64, b: u64) -> Result<bool, Self::Err> {
                self.0.bms_is_subset(a, b)
            }
            fn bms_overlap(&mut self, a: u64, b: u64) -> Result<bool, Self::Err> {
                self.0.bms_overlap(a, b)
            }
            fn bms_num_members(&mut self, a: u64) -> Result<usize, Self::Err> {
                self.0.bms_num_members(a)
            }
            fn bms_singleton(&mut self, a: u64) -> Result<Option<u32>, Self::Err> {
                self.0.bms_singleton(a)
            }
            fn bms_members(&mut self, a: u64) -> Result<Vec<u32>, Self::Err> {
                self.0.bms_members(a)
            }
            fn bms_add_member(&mut self, a: u64, x: u32) -> Result<u64, Self::Err> {
                self.0.bms_add_member(a, x)
            }
            fn bms_add_members(&mut self, a: u64, b: u64) -> Result<u64, Self::Err> {
                self.0.bms_add_members(a, b)
            }
            fn bms_difference(&mut self, a: u64, b: u64) -> Result<u64, Self::Err> {
                self.0.bms_difference(a, b)
            }
            fn bms_copy(&mut self, a: u64) -> Result<u64, Self::Err> {
                self.0.bms_copy(a)
            }
            fn bms_free(&mut self, a: u64) -> Result<(), Self::Err> {
                self.0.bms_free(a)
            }
            fn sj_info(&mut self, sj: u64) -> Result<(i32, u64, u64, u64, u32), Self::Err> {
                self.0.sj_info(sj)
            }
            fn rinfo_info(&mut self, ri: u64) -> Result<(u64, u64, bool), Self::Err> {
                self.0.rinfo_info(ri)
            }
            fn gen_join_implied_eqs(
                &mut self,
                root: u64,
                all: u64,
                outer: u64,
                rel: u64,
            ) -> Result<u64, Self::Err> {
                self.0.gen_join_implied_eqs(root, all, outer, rel)
            }
            fn pull_var_clause(&mut self, node: u64) -> Result<u64, Self::Err> {
                self.0.pull_var_clause(node)
            }
            fn rinfos_may_raise(&mut self, l: u64) -> Result<bool, Self::Err> {
                self.0.rinfos_may_raise(l)
            }
            fn node_may_raise(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_may_raise(n)
            }
            fn node_volatile(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_volatile(n)
            }
            fn node_has_subplans(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_has_subplans(n)
            }
            fn node_has_param(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_has_param(n)
            }
            fn node_has_vars_lvl1(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_has_vars_lvl1(n)
            }
            fn node_has_var_clause(&mut self, n: u64) -> Result<bool, Self::Err> {
                self.0.node_has_var_clause(n)
            }
            fn rel_has_subclass(&mut self, relid: u32) -> Result<bool, Self::Err> {
                self.0.rel_has_subclass(relid)
            }
            fn query_has_mod_or_rowmarks(&mut self, q: u64) -> Result<bool, Self::Err> {
                self.0.query_has_mod_or_rowmarks(q)
            }
            fn remap_columns_ok(&mut self, n: u64, map: &[u32]) -> Result<(u64, bool), Self::Err> {
                self.0.remap_columns_ok(n, map)
            }
            fn filter_dim_keys_unique(
                &mut self,
                root: u64,
                rel: u64,
                have: u64,
                semi: bool,
                plain: bool,
            ) -> Result<bool, Self::Err> {
                self.0.filter_dim_keys_unique(root, rel, have, semi, plain)
            }
            fn keys_query_build(
                &mut self,
                root: u64,
                rels: u64,
                quals: u64,
                cols: u64,
                map: &[u32],
            ) -> Result<u64, Self::Err> {
                self.0.keys_query_build(root, rels, quals, cols, map)
            }
            fn keys_order_apply(
                &mut self,
                q: u64,
                cols: u64,
                keys: u64,
                probes: u64,
                scan: u64,
            ) -> Result<(), Self::Err> {
                self.0.keys_order_apply(q, cols, keys, probes, scan)
            }
            fn fact_filtered_rows(&mut self, root: u64, fact: u64) -> Result<f64, Self::Err> {
                self.0.fact_filtered_rows(root, fact)
            }
            fn var_num_distinct(&mut self, root: u64, var: u64) -> Result<f64, Self::Err> {
                self.0.var_num_distinct(root, var)
            }
        }
    };
}
pub(crate) use impl_lateral_keys_host_forward;
