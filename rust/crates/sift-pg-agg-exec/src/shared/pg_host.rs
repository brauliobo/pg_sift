use core::ffi::c_void;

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
    sift_pg_base::frame_pointers!();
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

pub const VX_OP_TEXT_PARTS: u32 = 7;

pub const VX_OP_LIST_NTH: u32 = 12;

pub const VX_OP_COLL_INFO: u32 = 17;

pub const VX_OP_LIST_LEN: u32 = 20;

pub const VX_OP_EXPLAIN_META: u32 = 29;

pub const TWO_OP_LIST: u32 = 1;

pub const TWO_OP_BMS: u32 = 2;

pub const TWO_OP_NODE: u32 = 3;

pub const TWO_OP_CAT: u32 = 4;

pub const TWO_OP_PLAN: u32 = 5;

pub const TWO_OP_EXEC: u32 = 6;

pub const TWO_OP_EXTPLAN: u32 = 9;

pub const TWO_OP_AGG_CALL: u32 = 10;

pub const TWO_OP_STATE_CSS: u32 = 12;
