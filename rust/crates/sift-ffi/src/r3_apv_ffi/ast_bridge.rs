//! Shared PostgreSQL AST/List/Bitmapset/Planner FFI bridge for root aggregate
//! planner modules (`lateral_keys`, `jsonb_check`, `jsonb_order`, `jsonb_exact`,
//! `lateral_memo`).
//!
//! All PostgreSQL-throwing calls go through `sift_agg_root_pg_cb` (`SIFT_HOST_TRY`
//! in `src/agg/lateral_keys.c`), guaranteeing zero `siglongjmp` across Rust frames.

use core::ffi::{c_char, c_void};

use sift_agg_vexpr::ast_host::{OpOrFuncInfo, PgAstHost, PgPtr, RteInfo, VarInfo};
use sift_agg_vexpr::jsonb_check_ops::JsonbCheckHost;
use sift_agg_vexpr::lateral_keys_ops::{JoinDimSnap, LateralKeysHost, RelSnap};
use sift_host::SiftError;

// Shared PG AST host opcodes (implemented in `sift_agg_root_pg_cb` in `src/agg/lateral_keys.c`)
pub const OP_EXPR_KIND: u32 = 1;
pub const OP_STRIP_RELABEL: u32 = 2;
pub const OP_EQUAL_NODES: u32 = 3;
pub const OP_EXPR_TYPE: u32 = 4;
pub const OP_BASE_TYPE: u32 = 5;
pub const OP_COLL_DET: u32 = 6;

pub const OP_LIST_LEN: u32 = 10;
pub const OP_LIST_NTH: u32 = 11;
pub const OP_LIST_NTH_INT: u32 = 12;
pub const OP_LIST_NTH_OID: u32 = 13;
pub const OP_LIST_APPEND: u32 = 14;
pub const OP_LIST_APPEND_UNIQUE_PTR: u32 = 15;
pub const OP_LIST_MEMBER_PTR: u32 = 16;
pub const OP_LIST_CONCAT: u32 = 17;
pub const OP_LIST_COPY: u32 = 18;
pub const OP_LIST_COPY_TAIL: u32 = 19;
pub const OP_LIST_CONS: u32 = 20;
pub const OP_LIST_FREE: u32 = 21;

pub const OP_VAR_INFO: u32 = 30;
pub const OP_OP_FUNC_INFO: u32 = 31;
pub const OP_NOT_ARG: u32 = 32;
pub const OP_BOOL_ARGS: u32 = 33;
pub const OP_NULLTEST_INFO: u32 = 34;
pub const OP_CONST_TEXT_EQ: u32 = 35;
pub const OP_CONST_EMPTY_JSONB: u32 = 36;
pub const OP_STR_VAL_EQ: u32 = 37;
pub const OP_CSTR_EQ: u32 = 38;
pub const OP_CSTR_EQ_STR: u32 = 39;
pub const OP_DOC_CHAIN: u32 = 40;

pub const OP_QUERY_META: u32 = 45;
pub const OP_RTE_INFO: u32 = 46;
pub const OP_RTF_SINGLE_FUNC: u32 = 47;
pub const OP_CTE_INFO: u32 = 48;
pub const OP_TLE_BY_RESNO: u32 = 49;
pub const OP_RTE_CLEAR_FUNCS: u32 = 50;

// JsonbCheckHost opcodes
pub const OP_JP_CONST_NUMERIC: u32 = 60;
pub const OP_RTE_CHECK_CONJS: u32 = 61;
pub const OP_PLANNER_RT_FETCH: u32 = 62;
pub const OP_QUERY_SUBLINK_QUERIES: u32 = 63;

// LateralKeysHost opcodes
pub const OP_ROOT_META: u32 = 70;
pub const OP_ROOT_SIMPLE_REL: u32 = 71;
pub const OP_REL_SNAP: u32 = 72;
pub const OP_SHAPE_META: u32 = 73;
pub const OP_SHAPE_DIM: u32 = 74;
pub const OP_SHAPE_ELEM_REL: u32 = 75;
pub const OP_JOIN_ROLE: u32 = 76;
pub const OP_BMS_OP: u32 = 77;
pub const OP_BMS_NEXT: u32 = 78;
pub const OP_SJ_INFO: u32 = 79;
pub const OP_RINFO_INFO: u32 = 80;
pub const OP_GEN_IMPLIED_EQS: u32 = 81;
pub const OP_PULL_VAR_CLAUSE: u32 = 82;
pub const OP_NODE_FLAGS: u32 = 83;
pub const OP_REL_HAS_SUBCLASS: u32 = 84;
pub const OP_QUERY_MOD_ROWMARKS: u32 = 85;
pub const OP_REMAP_COLS_OK: u32 = 86;
pub const OP_FILTER_DIM_KEYS_UNIQUE: u32 = 87;
pub const OP_KEYS_QUERY_BUILD: u32 = 88;
pub const OP_KEYS_ORDER_APPLY: u32 = 89;
pub const OP_FACT_FILTERED_ROWS: u32 = 90;
pub const OP_VAR_NUM_DISTINCT: u32 = 91;

// BMS sub-opcodes passed in `c` to `OP_BMS_OP`
pub const BMS_IS_MEMBER: u64 = 1;
pub const BMS_IS_SUBSET: u64 = 2;
pub const BMS_OVERLAP: u64 = 3;
pub const BMS_NUM_MEMBERS: u64 = 4;
pub const BMS_SINGLETON: u64 = 5;
pub const BMS_ADD_MEMBER: u64 = 6;
pub const BMS_ADD_MEMBERS: u64 = 7;
pub const BMS_DIFFERENCE: u64 = 8;
pub const BMS_COPY: u64 = 9;
pub const BMS_FREE: u64 = 10;

// Node flag sub-opcodes passed in `b` to `OP_NODE_FLAGS`
pub const NF_RINFOS_RAISE: u64 = 1;
pub const NF_MAY_RAISE: u64 = 2;
pub const NF_VOLATILE: u64 = 3;
pub const NF_SUBPLANS: u64 = 4;
pub const NF_HAS_PARAM: u64 = 5;
pub const NF_VARS_LVL1: u64 = 6;
pub const NF_VAR_CLAUSE: u64 = 7;

#[cfg(feature = "host-pg")]
fn root_pg_call(op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
    crate::ile_ffi::lat_keys::ile_root_pg_cb(op, a, b, c)
}

#[cfg(not(feature = "host-pg"))]
fn root_pg_call(_op: u32, _a: u64, _b: u64, _c: u64) -> Result<[u64; 8], SiftError> {
    Ok([0u64; 8])
}

/// Direct Rust compatibility adapter for callers invoking `sift_agg_root_pg_cb`.
///
/// # Safety
/// `out` must point to 8 writable `u64`s and `err` must be a valid `SiftErrBuf`.
pub(crate) unsafe fn sift_agg_root_pg_cb(
    op: u32,
    a: u64,
    b: u64,
    c: u64,
    out: *mut u64,
    err: *mut sift_abi::SiftErrBuf,
) -> sift_abi::SiftStatus {
    crate::ffi_guard!(err, {
        let v = root_pg_call(op, a, b, c)?;
        // SAFETY: caller provides 8 writable `u64` slots in `out`.
        unsafe { core::ptr::copy_nonoverlapping(v.as_ptr(), out, 8) };
        Ok(())
    })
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

/// Stateless bridge implementing `PgAstHost`, `JsonbCheckHost`, and `LateralKeysHost`.
#[derive(Debug, Default)]
pub struct PgAstBridge;

impl PgAstBridge {
    #[inline]
    pub fn call(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
        root_pg_call(op, a, b, c)
    }

    #[inline]
    pub fn call1(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
        Ok(self.call(op, a, b, c)?[0])
    }

    fn call_str(&mut self, op: u32, a: u64, want: &str) -> Result<bool, SiftError> {
        let mut buf = Vec::with_capacity(want.len() + 1);
        buf.extend_from_slice(want.as_bytes());
        buf.push(0);
        Ok(self.call1(op, a, buf.as_ptr().cast::<c_char>() as u64, 0)? != 0)
    }
}

impl PgAstHost for PgAstBridge {
    type Err = SiftError;

    fn expr_kind(&mut self, n: PgPtr) -> Result<u32, Self::Err> {
        Ok(self.call1(OP_EXPR_KIND, n, 0, 0)? as u32)
    }

    fn strip_relabel(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_STRIP_RELABEL, n, 0, 0)
    }

    fn equal_nodes(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_EQUAL_NODES, a, b, 0)? != 0)
    }

    fn expr_type(&mut self, n: PgPtr) -> Result<u32, Self::Err> {
        Ok(self.call1(OP_EXPR_TYPE, n, 0, 0)? as u32)
    }

    fn base_type(&mut self, oid: u32) -> Result<u32, Self::Err> {
        Ok(self.call1(OP_BASE_TYPE, u64::from(oid), 0, 0)? as u32)
    }

    fn coll_det(&mut self, collid: u32) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_COLL_DET, u64::from(collid), 0, 0)? != 0)
    }

    fn list_len(&mut self, l: PgPtr) -> Result<usize, Self::Err> {
        if l == 0 {
            return Ok(0);
        }
        Ok(self.call1(OP_LIST_LEN, l, 0, 0)? as usize)
    }

    fn list_nth(&mut self, l: PgPtr, i: usize) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_NTH, l, i as u64, 0)
    }

    fn list_nth_int(&mut self, l: PgPtr, i: usize) -> Result<i32, Self::Err> {
        Ok(self.call1(OP_LIST_NTH_INT, l, i as u64, 0)? as i32)
    }

    fn list_nth_oid(&mut self, l: PgPtr, i: usize) -> Result<u32, Self::Err> {
        Ok(self.call1(OP_LIST_NTH_OID, l, i as u64, 0)? as u32)
    }

    fn list_append(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_APPEND, l, p, 0)
    }

    fn list_append_unique_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_APPEND_UNIQUE_PTR, l, p, 0)
    }

    fn list_member_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<bool, Self::Err> {
        if l == 0 {
            return Ok(false);
        }
        Ok(self.call1(OP_LIST_MEMBER_PTR, l, p, 0)? != 0)
    }

    fn list_concat(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_CONCAT, a, b, 0)
    }

    fn list_copy(&mut self, l: PgPtr) -> Result<PgPtr, Self::Err> {
        if l == 0 {
            return Ok(0);
        }
        self.call1(OP_LIST_COPY, l, 0, 0)
    }

    fn list_copy_tail(&mut self, l: PgPtr, skip: usize) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_COPY_TAIL, l, skip as u64, 0)
    }

    fn list_cons(&mut self, p: PgPtr, l: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_LIST_CONS, p, l, 0)
    }

    fn list_free(&mut self, l: PgPtr) -> Result<(), Self::Err> {
        if l != 0 {
            let _ = self.call1(OP_LIST_FREE, l, 0, 0)?;
        }
        Ok(())
    }

    fn var_info(&mut self, v: PgPtr) -> Result<VarInfo, Self::Err> {
        let o = self.call(OP_VAR_INFO, v, 0, 0)?;
        Ok(VarInfo {
            varno: o[0] as u32,
            varattno: o[1] as i16,
            varlevelsup: o[2] as u32,
            vartype: o[3] as u32,
            vartypmod: o[4] as i32,
            varcollid: o[5] as u32,
        })
    }

    fn op_or_func_info(&mut self, n: PgPtr) -> Result<OpOrFuncInfo, Self::Err> {
        let o = self.call(OP_OP_FUNC_INFO, n, 0, 0)?;
        Ok(OpOrFuncInfo {
            funcid: o[0] as u32,
            opno: o[1] as u32,
            inputcollid: o[2] as u32,
            retset: o[3] != 0,
            args: o[4],
            nargs: o[5] as usize,
        })
    }

    fn not_arg(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_NOT_ARG, n, 0, 0)
    }

    fn bool_args(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_BOOL_ARGS, n, 0, 0)
    }

    fn nulltest_info(&mut self, n: PgPtr) -> Result<(bool, bool, PgPtr), Self::Err> {
        let o = self.call(OP_NULLTEST_INFO, n, 0, 0)?;
        Ok((o[0] != 0, o[1] != 0, o[2]))
    }

    fn const_text_eq(&mut self, n: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(OP_CONST_TEXT_EQ, n, want)
    }

    fn const_is_empty_jsonb(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_CONST_EMPTY_JSONB, n, 0, 0)? != 0)
    }

    fn str_val_eq(&mut self, str_node: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(OP_STR_VAL_EQ, str_node, want)
    }

    fn cstr_eq(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_CSTR_EQ, a, b, 0)? != 0)
    }

    fn cstr_eq_str(&mut self, p: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(OP_CSTR_EQ_STR, p, want)
    }

    fn doc_chain(&mut self, expr: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let o = self.call(OP_DOC_CHAIN, expr, 0, 0)?;
        Ok((o[0], o[1]))
    }

    fn query_rtable(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_QUERY_META, q, 0, 0)?[0])
    }

    fn query_tlist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_QUERY_META, q, 0, 0)?[1])
    }

    fn query_ctelist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_QUERY_META, q, 0, 0)?[2])
    }

    fn query_has_setops(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call(OP_QUERY_META, q, 0, 0)?[3] != 0)
    }

    fn query_has_sublinks(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call(OP_QUERY_META, q, 0, 0)?[4] != 0)
    }

    fn rte_info(&mut self, root: PgPtr, rte: PgPtr) -> Result<RteInfo, Self::Err> {
        let o = self.call(OP_RTE_INFO, root, rte, 0)?;
        let flags = o[2];
        Ok(RteInfo {
            kind: o[0] as u32,
            relid: o[1] as u32,
            lateral: (flags & 1) != 0,
            inh: (flags & 2) != 0,
            security_barrier: (flags & 4) != 0,
            self_reference: (flags & 8) != 0,
            has_tablesample: (flags & 16) != 0,
            has_sec_quals: (flags & 32) != 0,
            has_rls: (flags & 64) != 0,
            ctelevelsup: (flags >> 32) as u32,
            subquery: o[3],
            functions: o[4],
            values_lists: o[5],
            joinaliasvars: o[6],
            ctename: o[7],
        })
    }

    fn rtf_single_funcexpr(&mut self, functions: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_RTF_SINGLE_FUNC, functions, 0, 0)
    }

    fn cte_info(&mut self, cte: PgPtr) -> Result<(PgPtr, bool, PgPtr), Self::Err> {
        let o = self.call(OP_CTE_INFO, cte, 0, 0)?;
        Ok((o[0], o[1] != 0, o[2]))
    }

    fn tle_by_resno(&mut self, tlist: PgPtr, resno: i16) -> Result<(bool, PgPtr), Self::Err> {
        let o = self.call(OP_TLE_BY_RESNO, tlist, resno as i64 as u64, 0)?;
        Ok((o[0] != 0, o[1]))
    }

    fn rte_clear_functions(&mut self, rte: PgPtr) -> Result<(), Self::Err> {
        let _ = self.call1(OP_RTE_CLEAR_FUNCS, rte, 0, 0)?;
        Ok(())
    }
}

impl JsonbCheckHost for PgAstBridge {
    fn jsonpath_const_matches_numeric(
        &mut self,
        jp_const: PgPtr,
        path: PgPtr,
    ) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_JP_CONST_NUMERIC, jp_const, path, 0)? != 0)
    }

    fn rte_check_conjuncts(&mut self, rte: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_RTE_CHECK_CONJS, rte, 0, 0)
    }

    fn planner_rt_fetch(&mut self, root: PgPtr, relid: u32) -> Result<PgPtr, Self::Err> {
        self.call1(OP_PLANNER_RT_FETCH, root, u64::from(relid), 0)
    }

    fn query_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Err> {
        let list = self.call1(OP_QUERY_SUBLINK_QUERIES, q, 0, 0)?;
        let n = self.list_len(list)?;
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            out.push(self.list_nth(list, i)?);
        }
        self.list_free(list)?;
        Ok(out)
    }
}

impl LateralKeysHost for PgAstBridge {
    fn root_rel_array_size(&mut self, root: PgPtr) -> Result<usize, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[0] as usize)
    }

    fn root_simple_rel(&mut self, root: PgPtr, r: usize) -> Result<PgPtr, Self::Err> {
        self.call1(OP_ROOT_SIMPLE_REL, root, r as u64, 0)
    }

    fn root_rtable_len(&mut self, root: PgPtr) -> Result<usize, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[1] as usize)
    }

    fn root_outer_join_rels(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[2])
    }

    fn root_join_info_list(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[3])
    }

    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[4])
    }

    fn root_parse_ctelist(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(OP_ROOT_META, root, 0, 0)?[5])
    }

    fn planner_rt_fetch(&mut self, root: PgPtr, r: u32) -> Result<PgPtr, Self::Err> {
        self.call1(OP_PLANNER_RT_FETCH, root, u64::from(r), 0)
    }

    fn rel_snap(&mut self, rel: PgPtr) -> Result<RelSnap, Self::Err> {
        let o = self.call(OP_REL_SNAP, rel, 0, 0)?;
        let flags = o[2];
        Ok(RelSnap {
            relid: o[0] as u32,
            relids: o[1],
            is_baserel: (flags & 1) != 0,
            has_lateral: (flags & 2) != 0,
            rtekind: (flags >> 32) as u32,
            baserestrictinfo: o[3],
            joininfo: o[4],
            tuples: f64::from_bits(o[5]),
            rows: f64::from_bits(o[6]),
        })
    }

    fn shape_meta(&mut self, sh: PgPtr) -> Result<(PgPtr, usize), Self::Err> {
        let o = self.call(OP_SHAPE_META, sh, 0, 0)?;
        Ok((o[0], o[1] as usize))
    }

    fn shape_dim(&mut self, sh: PgPtr, d: usize) -> Result<JoinDimSnap, Self::Err> {
        let o = self.call(OP_SHAPE_DIM, sh, d as u64, 0)?;
        Ok(JoinDimSnap {
            rel: o[0],
            rels: o[1],
            mode: o[2] as i32,
            lateral: o[3] != 0,
        })
    }

    fn shape_elem_key_rel(&mut self, sh: PgPtr, relid: u32) -> Result<PgPtr, Self::Err> {
        self.call1(OP_SHAPE_ELEM_REL, sh, u64::from(relid), 0)
    }

    fn join_role(&mut self, sh: PgPtr, var: PgPtr) -> Result<i32, Self::Err> {
        Ok(self.call1(OP_JOIN_ROLE, sh, var, 0)? as i32)
    }

    fn bms_is_member(&mut self, x: u32, a: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_BMS_OP, u64::from(x), a, BMS_IS_MEMBER)? != 0)
    }

    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_BMS_OP, a, b, BMS_IS_SUBSET)? != 0)
    }

    fn bms_overlap(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_BMS_OP, a, b, BMS_OVERLAP)? != 0)
    }

    fn bms_num_members(&mut self, a: PgPtr) -> Result<usize, Self::Err> {
        Ok(self.call1(OP_BMS_OP, a, 0, BMS_NUM_MEMBERS)? as usize)
    }

    fn bms_singleton(&mut self, a: PgPtr) -> Result<Option<u32>, Self::Err> {
        let o = self.call(OP_BMS_OP, a, 0, BMS_SINGLETON)?;
        Ok((o[0] != 0).then_some(o[1] as u32))
    }

    fn bms_members(&mut self, a: PgPtr) -> Result<Vec<u32>, Self::Err> {
        let mut out = Vec::new();
        let mut cur: i64 = -1;
        loop {
            let next = self.call1(OP_BMS_NEXT, a, cur as u64, 0)? as i64;
            if next < 0 {
                break;
            }
            out.push(next as u32);
            cur = next;
        }
        Ok(out)
    }

    fn bms_add_member(&mut self, a: PgPtr, x: u32) -> Result<PgPtr, Self::Err> {
        self.call1(OP_BMS_OP, a, u64::from(x), BMS_ADD_MEMBER)
    }

    fn bms_add_members(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_BMS_OP, a, b, BMS_ADD_MEMBERS)
    }

    fn bms_difference(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_BMS_OP, a, b, BMS_DIFFERENCE)
    }

    fn bms_copy(&mut self, a: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_BMS_OP, a, 0, BMS_COPY)
    }

    fn bms_free(&mut self, a: PgPtr) -> Result<(), Self::Err> {
        if a != 0 {
            let _ = self.call1(OP_BMS_OP, a, 0, BMS_FREE)?;
        }
        Ok(())
    }

    fn sj_info(&mut self, sj: PgPtr) -> Result<(i32, PgPtr, PgPtr, PgPtr, u32), Self::Err> {
        let o = self.call(OP_SJ_INFO, sj, 0, 0)?;
        Ok((o[0] as i32, o[1], o[2], o[3], o[4] as u32))
    }

    fn rinfo_info(&mut self, ri: PgPtr) -> Result<(PgPtr, PgPtr, bool), Self::Err> {
        let o = self.call(OP_RINFO_INFO, ri, 0, 0)?;
        Ok((o[0], o[1], o[2] != 0))
    }

    fn gen_join_implied_eqs(
        &mut self,
        root: PgPtr,
        all: PgPtr,
        outer: PgPtr,
        rel: PgPtr,
    ) -> Result<PgPtr, Self::Err> {
        let args = [root, all, outer, rel];
        self.call1(
            OP_GEN_IMPLIED_EQS,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )
    }

    fn pull_var_clause(&mut self, node: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(OP_PULL_VAR_CLAUSE, node, 0, 0)
    }

    fn rinfos_may_raise(&mut self, l: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, l, NF_RINFOS_RAISE, 0)? != 0)
    }

    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_MAY_RAISE, 0)? != 0)
    }

    fn node_volatile(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_VOLATILE, 0)? != 0)
    }

    fn node_has_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_SUBPLANS, 0)? != 0)
    }

    fn node_has_param(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_HAS_PARAM, 0)? != 0)
    }

    fn node_has_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_VARS_LVL1, 0)? != 0)
    }

    fn node_has_var_clause(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_NODE_FLAGS, n, NF_VAR_CLAUSE, 0)? != 0)
    }

    fn rel_has_subclass(&mut self, relid: u32) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_REL_HAS_SUBCLASS, u64::from(relid), 0, 0)? != 0)
    }

    fn query_has_mod_or_rowmarks(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(OP_QUERY_MOD_ROWMARKS, q, 0, 0)? != 0)
    }

    fn remap_columns_ok(&mut self, n: PgPtr, map: &[u32]) -> Result<(PgPtr, bool), Self::Err> {
        let o = self.call(OP_REMAP_COLS_OK, n, map.as_ptr() as u64, 0)?;
        Ok((o[0], o[1] != 0))
    }

    fn filter_dim_keys_unique(
        &mut self,
        root: PgPtr,
        rel: PgPtr,
        have: PgPtr,
        semi_mode: bool,
        is_plain_rel: bool,
    ) -> Result<bool, Self::Err> {
        let args = [
            root,
            rel,
            have,
            u64::from(semi_mode) | (u64::from(is_plain_rel) << 1),
        ];
        Ok(self.call1(
            OP_FILTER_DIM_KEYS_UNIQUE,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )? != 0)
    }

    fn keys_query_build(
        &mut self,
        root: PgPtr,
        rels: PgPtr,
        quals: PgPtr,
        cols: PgPtr,
        map: &[u32],
    ) -> Result<PgPtr, Self::Err> {
        let args = [root, rels, quals, cols, map.as_ptr() as u64];
        self.call1(
            OP_KEYS_QUERY_BUILD,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )
    }

    fn keys_order_apply(
        &mut self,
        q: PgPtr,
        cols: PgPtr,
        keys: PgPtr,
        probes: PgPtr,
        scan: PgPtr,
    ) -> Result<(), Self::Err> {
        let args = [q, cols, keys, probes, scan];
        let _ = self.call1(
            OP_KEYS_ORDER_APPLY,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )?;
        Ok(())
    }

    fn fact_filtered_rows(&mut self, root: PgPtr, fact: PgPtr) -> Result<f64, Self::Err> {
        Ok(f64::from_bits(self.call1(
            OP_FACT_FILTERED_ROWS,
            root,
            fact,
            0,
        )?))
    }

    fn var_num_distinct(&mut self, root: PgPtr, var: PgPtr) -> Result<f64, Self::Err> {
        Ok(f64::from_bits(self.call1(
            OP_VAR_NUM_DISTINCT,
            root,
            var,
            0,
        )?))
    }
}
