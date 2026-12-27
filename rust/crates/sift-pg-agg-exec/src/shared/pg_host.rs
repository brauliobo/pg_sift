//! C-ABI data shared by aggregate execution and `sift-ffi` (pg host).

use core::ffi::c_void;

/// Shared flat transfer buffer for `sift_tgv_*_op` leaf dispatchers.
#[repr(C)]
#[derive(Default, Copy, Clone, Debug)]
pub struct CTgvIo {
    pub p: [*mut c_void; 6],
    pub i: [i64; 6],
    pub u: [u64; 6],
    pub f: [f64; 2],
    pub b: [bool; 6],
}

#[cfg(feature = "host-pg")]
impl CTgvIo {
    pub(crate) fn pointers(mut self, values: &[*mut c_void]) -> Self {
        crate::common::copy_prefix(&mut self.p, values);
        self
    }
    pub(crate) fn integers(mut self, values: &[i64]) -> Self {
        crate::common::copy_prefix(&mut self.i, values);
        self
    }
    pub(crate) fn unsigned(mut self, values: &[u64]) -> Self {
        crate::common::copy_prefix(&mut self.u, values);
        self
    }
    pub(crate) fn flags(mut self, values: &[bool]) -> Self {
        crate::common::copy_prefix(&mut self.b, values);
        self
    }
}
pub const ORD_RANK_CXT_NEW: u32 = 9;

pub const VX_OP_TEXT_PARTS: u32 = 7;

pub const VX_OP_LIST_NTH: u32 = 12;

pub const VX_OP_COLL_INFO: u32 = 17;

pub const VX_OP_LIST_LEN: u32 = 20;

pub const VX_OP_EXPLAIN_META: u32 = 29;

pub const GPU_OP_FORMAT: u32 = 1;

pub const GPU_OP_CMP_STRAT: u32 = 2;

pub const GPU_OP_TOPK_ORDER: u32 = 3;

pub const GPU_OP_PLAN_CALL: u32 = 4;

pub const GPU_OP_UNITS_OPEN: u32 = 5;

pub const GPU_OP_FOLD_GROUP: u32 = 6;

pub const GPU_OP_GROUP_NEW_FREE: u32 = 7;

pub const GPU_OP_DIAG_WARN: u32 = 8;

pub const GPU_OP_DIAG_ERR: u32 = 9;

pub const GPU_OP_DSM_TRY: u32 = 10;

pub const GPU_OP_DSM_FIND: u32 = 11;

pub const GPU_OP_REG_WORKER: u32 = 12;

pub const GPU_OP_WAIT_LATCH: u32 = 13;

pub const GPU_OP_NOW_US: u32 = 14;

pub const GPU_OP_CANCELLED: u32 = 15;

pub const GPU_OP_IDLE_RELEASE: u32 = 16;

pub const GPU_OP_WORKER_INIT: u32 = 17;

pub const GPU_OP_WORKER_SERVE_TRY: u32 = 18;

pub const GPU_OP_WORKER_LOG: u32 = 19;

pub const GPU_OP_WORKER_EXIT: u32 = 20;

pub const GPU_OP_MCXT_RELEASE_DEL: u32 = 21;

pub const GPU_OP_OWN_PTR: u32 = 22;

pub const GPU_OP_TOPN_SPEC_INFO: u32 = 23;

pub const GPU_OP_VAR_CONST: u32 = 24;

pub const GPU_OP_NULLTEST_VAR: u32 = 25;

pub const GPU_OP_INLIST_UNPACK: u32 = 26;

pub const GPU_OP_INDEX_OPFAMILY: u32 = 27;

pub const GPU_OP_NODE_TAG_GPU: u32 = 28;

pub const TWO_OP_NODE: u32 = 3;

pub const TWO_OP_CAT: u32 = 4;

pub const TWO_OP_PLAN: u32 = 5;

pub const TWO_OP_EXEC: u32 = 6;

pub const TWO_OP_EXTPLAN: u32 = 9;

pub const TWO_OP_AGG_CALL: u32 = 10;

pub const TWO_OP_STATE_CSS: u32 = 12;
