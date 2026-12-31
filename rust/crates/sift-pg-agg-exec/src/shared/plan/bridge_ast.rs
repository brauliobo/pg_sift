use crate::host::root_pg_call;
pub use sift_agg_vexpr::ast_bridge::{
    AstBridgeOp, AstRpcTransport, BMS_ADD_MEMBER, BMS_FREE, BMS_IS_MEMBER, BMS_IS_SUBSET, BMS_NUM_MEMBERS,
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
