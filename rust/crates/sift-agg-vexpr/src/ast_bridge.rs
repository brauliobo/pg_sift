//! Generic RPC bridge implementing `PgAstHost` and `JsonbCheckHost`.

use crate::ast::{OpOrFuncInfo, PgAstHost, PgPtr, RteInfo, VarInfo};
use crate::jsonb_check::JsonbCheckHost;
use core::ffi::c_char;
use sift_host::SiftError;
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
    CstrEq = 38,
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
    BmsOp = 77,
    BmsNext = 78,
}
pub const BMS_IS_MEMBER: u64 = 1;
pub const BMS_IS_SUBSET: u64 = 2;
pub const BMS_NUM_MEMBERS: u64 = 4;
pub const BMS_ADD_MEMBER: u64 = 6;
pub const BMS_FREE: u64 = 10;
/// Low-level RPC transport implementing [`PgAstHost`] and [`JsonbCheckHost`].
pub trait AstRpcTransport {
    fn rpc_call(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError>;

    #[inline]
    fn call(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
        self.rpc_call(op, a, b, c)
    }

    #[inline]
    fn call1(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
        Ok(self.call(op, a, b, c)?[0])
    }

    fn call_str(&mut self, op: u32, a: u64, want: &str) -> Result<bool, SiftError> {
        let mut buf = Vec::with_capacity(want.len() + 1);
        buf.extend_from_slice(want.as_bytes());
        buf.push(0);
        Ok(self.call1(op, a, buf.as_ptr().cast::<c_char>() as u64, 0)? != 0)
    }
}
impl<T: AstRpcTransport> PgAstHost for T {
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
    fn cstr_eq(&mut self, a: PgPtr, b: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::CstrEq as u32, a, b, 0)? != 0)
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
    fn rte_info(&mut self, rte: PgPtr) -> Result<RteInfo, Self::Err> {
        let o = self.call(AstBridgeOp::RteInfo as u32, rte, 0, 0)?;
        let flags = o[2];
        Ok(RteInfo {
            kind: o[0] as u32,
            relid: o[1] as u32,
            lateral: (flags & 1) != 0,
            self_reference: (flags & 2) != 0,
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
        let o = self.call(AstBridgeOp::TleByResno as u32, tlist, resno as i64 as u64, 0)?;
        Ok((o[0] != 0, o[1]))
    }
    fn rte_clear_functions(&mut self, rte: PgPtr) -> Result<(), Self::Err> {
        let _ = self.call1(AstBridgeOp::RteClearFuncs as u32, rte, 0, 0)?;
        Ok(())
    }
}
impl<T: AstRpcTransport> JsonbCheckHost for T {
    fn jsonpath_const_matches_numeric(&mut self, jp_const: PgPtr, path: PgPtr) -> Result<bool, Self::Err> {
        Ok(self.call1(AstBridgeOp::JpConstNumeric as u32, jp_const, path, 0)? != 0)
    }
    fn rte_check_conjuncts(&mut self, rte: PgPtr) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::RteCheckConjs as u32, rte, 0, 0)
    }
    fn planner_rt_fetch(&mut self, root: PgPtr, relid: u32) -> Result<PgPtr, Self::Err> {
        self.call1(AstBridgeOp::PlannerRtFetch as u32, root, u64::from(relid), 0)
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
