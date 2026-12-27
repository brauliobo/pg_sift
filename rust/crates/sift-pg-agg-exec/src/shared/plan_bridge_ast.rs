//! C-ABI data shared by aggregate execution and `sift-ffi` (plan bridge ast).

use crate::host::root_pg_call;
use core::ffi::c_char;
use core::ffi::c_void;
use sift_agg_vexpr::ast_host::OpOrFuncInfo;
use sift_agg_vexpr::ast_host::PgAstHost;
use sift_agg_vexpr::ast_host::PgPtr;
use sift_agg_vexpr::ast_host::RteInfo;
use sift_agg_vexpr::ast_host::VarInfo;
use sift_agg_vexpr::jsonb_check_ops::JsonbCheckHost;
use sift_agg_vexpr::lateral_keys_ops::JoinDimSnap;
use sift_agg_vexpr::lateral_keys_ops::LateralKeysHost;
use sift_agg_vexpr::lateral_keys_ops::RelSnap;
use sift_host::SiftError;

// Shared PG AST host opcodes (implemented in `sift_agg_root_pg_cb` in `src/agg/lateral_keys.c`)
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum AstBridgeOp {
    ExprKind = 1,
    StripRelabel = 2,
    EqualNodes = 3,
    ExprType = 4,
    BaseType = 5,
    CollDet = 6,
    ListLen = 10,
    ListNth = 11,
    ListNthInt = 12,
    ListNthOid = 13,
    ListAppend = 14,
    ListAppendUniquePtr = 15,
    ListMemberPtr = 16,
    ListConcat = 17,
    ListCopy = 18,
    ListCopyTail = 19,
    ListCons = 20,
    ListFree = 21,
    VarInfo = 30,
    OpFuncInfo = 31,
    NotArg = 32,
    BoolArgs = 33,
    NulltestInfo = 34,
    ConstTextEq = 35,
    ConstEmptyJsonb = 36,
    StrValEq = 37,
    CstrEq = 38,
    CstrEqStr = 39,
    DocChain = 40,
    QueryMeta = 45,
    RteInfo = 46,
    RtfSingleFunc = 47,
    CteInfo = 48,
    TleByResno = 49,
    RteClearFuncs = 50,
    JpConstNumeric = 60,
    RteCheckConjs = 61,
    PlannerRtFetch = 62,
    QuerySublinkQueries = 63,
    RootMeta = 70,
    RootSimpleRel = 71,
    RelSnap = 72,
    ShapeMeta = 73,
    ShapeDim = 74,
    ShapeElemRel = 75,
    JoinRole = 76,
    BmsOp = 77,
    BmsNext = 78,
    SjInfo = 79,
    RinfoInfo = 80,
    GenImpliedEqs = 81,
    PullVarClause = 82,
    NodeFlags = 83,
    RelHasSubclass = 84,
    QueryModRowmarks = 85,
    RemapColsOk = 86,
    FilterDimKeysUnique = 87,
    KeysQueryBuild = 88,
    KeysOrderApply = 89,
    FactFilteredRows = 90,
    VarNumDistinct = 91,
}

// JsonbCheckHost opcodes

// LateralKeysHost opcodes

// BMS sub-opcodes passed in `c` to `AstBridgeOp::BmsOp as u32`
pub const BMS_IS_MEMBER: u64 = 1;

pub const BMS_IS_SUBSET: u64 = 2;

pub const BMS_OVERLAP: u64 = 3;

pub const BMS_NUM_MEMBERS: u64 = 4;

pub use AST_BMS_SINGLETON as BMS_SINGLETON;
pub const AST_BMS_SINGLETON: u64 = 5;

pub const BMS_ADD_MEMBER: u64 = 6;

pub const BMS_ADD_MEMBERS: u64 = 7;

pub const BMS_DIFFERENCE: u64 = 8;

pub const BMS_COPY: u64 = 9;

pub const BMS_FREE: u64 = 10;

// Node flag sub-opcodes passed in `b` to `AstBridgeOp::NodeFlags as u32`
pub const NF_RINFOS_RAISE: u64 = 1;

pub const NF_MAY_RAISE: u64 = 2;

pub const NF_VOLATILE: u64 = 3;

pub const NF_SUBPLANS: u64 = 4;

pub const NF_HAS_PARAM: u64 = 5;

pub const NF_VARS_LVL1: u64 = 6;

pub const NF_VAR_CLAUSE: u64 = 7;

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

    pub fn call_str(&mut self, op: u32, a: u64, want: &str) -> Result<bool, SiftError> {
        let mut buf = Vec::with_capacity(want.len() + 1);
        buf.extend_from_slice(want.as_bytes());
        buf.push(0);
        Ok(self.call1(op, a, buf.as_ptr().cast::<c_char>() as u64, 0)? != 0)
    }
}

impl PgAstHost for PgAstBridge {
    type Err = SiftError;

    fn expr_kind(&mut self, n: PgPtr) -> Result<u32, Self::Err> {
        Ok(self.call1(AstBridgeOp::ExprKind as u32, n, 0, 0)? as u32)
    }

    fn strip_relabel(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::StripRelabel as u32, n, 0, 0)
    }

    fn equal_nodes(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::EqualNodes as u32, a, b, 0)? != 0)
    }

    fn expr_type(&mut self, n: PgPtr) -> Result<u32, Self::Err> {
        Ok(self.call1(AstBridgeOp::ExprType as u32, n, 0, 0)? as u32)
    }

    fn base_type(&mut self, oid: u32) -> Result<u32, Self::Err> {
        Ok(self.call1(AstBridgeOp::BaseType as u32, u64::from(oid), 0, 0)? as u32)
    }

    fn coll_det(&mut self, collid: u32) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::CollDet as u32, u64::from(collid), 0, 0)? != 0)
    }

    fn list_len(&mut self, l: PgPtr) -> Result<usize, Self::Err> {
        if l == 0 {
            return Ok(0);
        }
        Ok(self.call1(AstBridgeOp::ListLen as u32, l, 0, 0)? as usize)
    }

    fn list_nth(&mut self, l: PgPtr, i: usize) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListNth as u32, l, i as u64, 0)
    }

    fn list_nth_int(&mut self, l: PgPtr, i: usize) -> Result<i32, Self::Err> {
        Ok(self.call1(AstBridgeOp::ListNthInt as u32, l, i as u64, 0)? as i32)
    }

    fn list_nth_oid(&mut self, l: PgPtr, i: usize) -> Result<u32, Self::Err> {
        Ok(self.call1(AstBridgeOp::ListNthOid as u32, l, i as u64, 0)? as u32)
    }

    fn list_append(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListAppend as u32, l, p, 0)
    }

    fn list_append_unique_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListAppendUniquePtr as u32, l, p, 0)
    }

    fn list_member_ptr(&mut self, l: PgPtr, p: PgPtr) -> Result<bool, Self::Err> {
        if l == 0 {
            return Ok(false);
        }
        Ok(self.call1(AstBridgeOp::ListMemberPtr as u32, l, p, 0)? != 0)
    }

    fn list_concat(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListConcat as u32, a, b, 0)
    }

    fn list_copy(&mut self, l: PgPtr) -> Result<PgPtr, Self::Err> {
        if l == 0 {
            return Ok(0);
        }
        self.call1(AstBridgeOp::ListCopy as u32, l, 0, 0)
    }

    fn list_copy_tail(&mut self, l: PgPtr, skip: usize) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListCopyTail as u32, l, skip as u64, 0)
    }

    fn list_cons(&mut self, p: PgPtr, l: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ListCons as u32, p, l, 0)
    }

    fn list_free(&mut self, l: PgPtr) -> Result<(), Self::Err> {
        if l != 0 {
            let _ = self.call1(AstBridgeOp::ListFree as u32, l, 0, 0)?;
        }
        Ok(())
    }

    fn var_info(&mut self, v: PgPtr) -> Result<VarInfo, Self::Err> {
        let o = self.call(AstBridgeOp::VarInfo as u32, v, 0, 0)?;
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
        let o = self.call(AstBridgeOp::OpFuncInfo as u32, n, 0, 0)?;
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
        self.call1(AstBridgeOp::NotArg as u32, n, 0, 0)
    }

    fn bool_args(&mut self, n: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::BoolArgs as u32, n, 0, 0)
    }

    fn nulltest_info(&mut self, n: PgPtr) -> Result<(bool, bool, PgPtr), Self::Err> {
        let o = self.call(AstBridgeOp::NulltestInfo as u32, n, 0, 0)?;
        Ok((o[0] != 0, o[1] != 0, o[2]))
    }

    fn const_text_eq(&mut self, n: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(AstBridgeOp::ConstTextEq as u32, n, want)
    }

    fn const_is_empty_jsonb(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::ConstEmptyJsonb as u32, n, 0, 0)? != 0)
    }

    fn str_val_eq(&mut self, str_node: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(AstBridgeOp::StrValEq as u32, str_node, want)
    }

    fn cstr_eq(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::CstrEq as u32, a, b, 0)? != 0)
    }

    fn cstr_eq_str(&mut self, p: PgPtr, want: &str) -> Result<bool, Self::Err> {
        self.call_str(AstBridgeOp::CstrEqStr as u32, p, want)
    }

    fn doc_chain(&mut self, expr: PgPtr) -> Result<(PgPtr, PgPtr), Self::Err> {
        let o = self.call(AstBridgeOp::DocChain as u32, expr, 0, 0)?;
        Ok((o[0], o[1]))
    }

    fn query_rtable(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::QueryMeta as u32, q, 0, 0)?[0])
    }

    fn query_tlist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::QueryMeta as u32, q, 0, 0)?[1])
    }

    fn query_ctelist(&mut self, q: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::QueryMeta as u32, q, 0, 0)?[2])
    }

    fn query_has_setops(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call(AstBridgeOp::QueryMeta as u32, q, 0, 0)?[3] != 0)
    }

    fn query_has_sublinks(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call(AstBridgeOp::QueryMeta as u32, q, 0, 0)?[4] != 0)
    }

    fn rte_info(&mut self, root: PgPtr, rte: PgPtr) -> Result<RteInfo, Self::Err> {
        let o = self.call(AstBridgeOp::RteInfo as u32, root, rte, 0)?;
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
        self.call1(AstBridgeOp::RtfSingleFunc as u32, functions, 0, 0)
    }

    fn cte_info(&mut self, cte: PgPtr) -> Result<(PgPtr, bool, PgPtr), Self::Err> {
        let o = self.call(AstBridgeOp::CteInfo as u32, cte, 0, 0)?;
        Ok((o[0], o[1] != 0, o[2]))
    }

    fn tle_by_resno(&mut self, tlist: PgPtr, resno: i16) -> Result<(bool, PgPtr), Self::Err> {
        let o = self.call(
            AstBridgeOp::TleByResno as u32,
            tlist,
            resno as i64 as u64,
            0,
        )?;
        Ok((o[0] != 0, o[1]))
    }

    fn rte_clear_functions(&mut self, rte: PgPtr) -> Result<(), Self::Err> {
        let _ = self.call1(AstBridgeOp::RteClearFuncs as u32, rte, 0, 0)?;
        Ok(())
    }
}

impl JsonbCheckHost for PgAstBridge {
    fn jsonpath_const_matches_numeric(
        &mut self,
        jp_const: PgPtr,
        path: PgPtr,
    ) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::JpConstNumeric as u32, jp_const, path, 0)? != 0)
    }

    fn rte_check_conjuncts(&mut self, rte: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::RteCheckConjs as u32, rte, 0, 0)
    }

    fn planner_rt_fetch(&mut self, root: PgPtr, relid: u32) -> Result<PgPtr, Self::Err> {
        self.call1(
            AstBridgeOp::PlannerRtFetch as u32,
            root,
            u64::from(relid),
            0,
        )
    }

    fn query_sublink_queries(&mut self, q: PgPtr) -> Result<Vec<PgPtr>, Self::Err> {
        let list = self.call1(AstBridgeOp::QuerySublinkQueries as u32, q, 0, 0)?;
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
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[0] as usize)
    }

    fn root_simple_rel(&mut self, root: PgPtr, r: usize) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::RootSimpleRel as u32, root, r as u64, 0)
    }

    fn root_rtable_len(&mut self, root: PgPtr) -> Result<usize, Self::Err> {
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[1] as usize)
    }

    fn root_outer_join_rels(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[2])
    }

    fn root_join_info_list(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[3])
    }

    fn root_parent(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[4])
    }

    fn root_parse_ctelist(&mut self, root: PgPtr) -> Result<PgPtr, Self::Err> {
        Ok(self.call(AstBridgeOp::RootMeta as u32, root, 0, 0)?[5])
    }

    fn planner_rt_fetch(&mut self, root: PgPtr, r: u32) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::PlannerRtFetch as u32, root, u64::from(r), 0)
    }

    fn rel_snap(&mut self, rel: PgPtr) -> Result<RelSnap, Self::Err> {
        let o = self.call(AstBridgeOp::RelSnap as u32, rel, 0, 0)?;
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
        let o = self.call(AstBridgeOp::ShapeMeta as u32, sh, 0, 0)?;
        Ok((o[0], o[1] as usize))
    }

    fn shape_dim(&mut self, sh: PgPtr, d: usize) -> Result<JoinDimSnap, Self::Err> {
        let o = self.call(AstBridgeOp::ShapeDim as u32, sh, d as u64, 0)?;
        Ok(JoinDimSnap {
            rel: o[0],
            rels: o[1],
            mode: o[2] as i32,
            lateral: o[3] != 0,
        })
    }

    fn shape_elem_key_rel(&mut self, sh: PgPtr, relid: u32) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::ShapeElemRel as u32, sh, u64::from(relid), 0)
    }

    fn join_role(&mut self, sh: PgPtr, var: PgPtr) -> Result<i32, Self::Err> {
        Ok(self.call1(AstBridgeOp::JoinRole as u32, sh, var, 0)? as i32)
    }

    fn bms_is_member(&mut self, x: u32, a: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::BmsOp as u32, u64::from(x), a, BMS_IS_MEMBER)? != 0)
    }

    fn bms_is_subset(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::BmsOp as u32, a, b, BMS_IS_SUBSET)? != 0)
    }

    fn bms_overlap(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::BmsOp as u32, a, b, BMS_OVERLAP)? != 0)
    }

    fn bms_num_members(&mut self, a: PgPtr) -> Result<usize, Self::Err> {
        Ok(self.call1(AstBridgeOp::BmsOp as u32, a, 0, BMS_NUM_MEMBERS)? as usize)
    }

    fn bms_singleton(&mut self, a: PgPtr) -> Result<Option<u32>, Self::Err> {
        let o = self.call(AstBridgeOp::BmsOp as u32, a, 0, AST_BMS_SINGLETON)?;
        Ok((o[0] != 0).then_some(o[1] as u32))
    }

    fn bms_members(&mut self, a: PgPtr) -> Result<Vec<u32>, Self::Err> {
        let mut out = Vec::new();
        let mut cur: i64 = -1;
        loop {
            let next = self.call1(AstBridgeOp::BmsNext as u32, a, cur as u64, 0)? as i64;
            if next < 0 {
                break;
            }
            out.push(next as u32);
            cur = next;
        }
        Ok(out)
    }

    fn bms_add_member(&mut self, a: PgPtr, x: u32) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::BmsOp as u32, a, u64::from(x), BMS_ADD_MEMBER)
    }

    fn bms_add_members(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::BmsOp as u32, a, b, BMS_ADD_MEMBERS)
    }

    fn bms_difference(&mut self, a: PgPtr, b: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::BmsOp as u32, a, b, BMS_DIFFERENCE)
    }

    fn bms_copy(&mut self, a: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::BmsOp as u32, a, 0, BMS_COPY)
    }

    fn bms_free(&mut self, a: PgPtr) -> Result<(), Self::Err> {
        if a != 0 {
            let _ = self.call1(AstBridgeOp::BmsOp as u32, a, 0, BMS_FREE)?;
        }
        Ok(())
    }

    fn sj_info(&mut self, sj: PgPtr) -> Result<(i32, PgPtr, PgPtr, PgPtr, u32), Self::Err> {
        let o = self.call(AstBridgeOp::SjInfo as u32, sj, 0, 0)?;
        Ok((o[0] as i32, o[1], o[2], o[3], o[4] as u32))
    }

    fn rinfo_info(&mut self, ri: PgPtr) -> Result<(PgPtr, PgPtr, bool), Self::Err> {
        let o = self.call(AstBridgeOp::RinfoInfo as u32, ri, 0, 0)?;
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
            AstBridgeOp::GenImpliedEqs as u32,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )
    }

    fn pull_var_clause(&mut self, node: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::PullVarClause as u32, node, 0, 0)
    }

    fn rinfos_may_raise(&mut self, l: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, l, NF_RINFOS_RAISE, 0)? != 0)
    }

    fn node_may_raise(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_MAY_RAISE, 0)? != 0)
    }

    fn node_volatile(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_VOLATILE, 0)? != 0)
    }

    fn node_has_subplans(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_SUBPLANS, 0)? != 0)
    }

    fn node_has_param(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_HAS_PARAM, 0)? != 0)
    }

    fn node_has_vars_lvl1(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_VARS_LVL1, 0)? != 0)
    }

    fn node_has_var_clause(&mut self, n: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::NodeFlags as u32, n, NF_VAR_CLAUSE, 0)? != 0)
    }

    fn rel_has_subclass(&mut self, relid: u32) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::RelHasSubclass as u32, u64::from(relid), 0, 0)? != 0)
    }

    fn query_has_mod_or_rowmarks(&mut self, q: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::QueryModRowmarks as u32, q, 0, 0)? != 0)
    }

    fn remap_columns_ok(&mut self, n: PgPtr, map: &[u32]) -> Result<(PgPtr, bool), Self::Err> {
        let o = self.call(AstBridgeOp::RemapColsOk as u32, n, map.as_ptr() as u64, 0)?;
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
            AstBridgeOp::FilterDimKeysUnique as u32,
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
            AstBridgeOp::KeysQueryBuild as u32,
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
            AstBridgeOp::KeysOrderApply as u32,
            args.as_ptr().cast::<c_void>() as u64,
            0,
            0,
        )?;
        Ok(())
    }

    fn fact_filtered_rows(&mut self, root: PgPtr, fact: PgPtr) -> Result<f64, Self::Err> {
        Ok(f64::from_bits(self.call1(
            AstBridgeOp::FactFilteredRows as u32,
            root,
            fact,
            0,
        )?))
    }

    fn var_num_distinct(&mut self, root: PgPtr, var: PgPtr) -> Result<f64, Self::Err> {
        Ok(f64::from_bits(self.call1(
            AstBridgeOp::VarNumDistinct as u32,
            root,
            var,
            0,
        )?))
    }
}
