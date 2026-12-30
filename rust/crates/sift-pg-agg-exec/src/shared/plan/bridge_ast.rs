use crate::host::root_pg_call;
pub use sift_agg_vexpr::ast_bridge::{
    AST_BMS_SINGLETON, AstBridgeOp, AstRpcTransport, BMS_ADD_MEMBER, BMS_ADD_MEMBERS, BMS_COPY,
    BMS_DIFFERENCE, BMS_FREE, BMS_IS_MEMBER, BMS_IS_SUBSET, BMS_NUM_MEMBERS, BMS_OVERLAP,
    BMS_SINGLETON, NF_HAS_PARAM, NF_MAY_RAISE, NF_RINFOS_RAISE, NF_SUBPLANS, NF_VAR_CLAUSE,
    NF_VARS_LVL1, NF_VOLATILE,
};
use sift_host::SiftError;

#[derive(Copy, Clone, Debug, Default)]
pub struct PgAstBridge;

impl AstRpcTransport for PgAstBridge {
    #[inline]
    fn rpc_call(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
        root_pg_call(op, a, b, c)
    }
}

impl PgAstBridge {
    #[inline]
    pub fn call(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<[u64; 8], SiftError> {
        AstRpcTransport::call(self, op, a, b, c)
    }

    #[inline]
    pub fn call1(&mut self, op: u32, a: u64, b: u64, c: u64) -> Result<u64, SiftError> {
        AstRpcTransport::call1(self, op, a, b, c)
    }

    #[inline]
    pub fn call_str(&mut self, op: u32, a: u64, want: &str) -> Result<bool, SiftError> {
        AstRpcTransport::call_str(self, op, a, want)
    }
}
