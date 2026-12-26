//! C-ABI data shared by aggregate execution and `sift-ffi` (plan node gpu).

use core::ffi::c_int;
use sift_agg_vexpr::gpu_ops::TopkItemInput;

/// C-ABI transfer struct for one top-K sort item (`device_topk`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuTopkItem {
    pub pos: c_int,
    pub agg_kind: u32,
    pub key_is_text: bool,
    pub collid_valid_c: bool,
    pub ordering_ok: bool,
    pub cmptype: c_int,
    pub nulls_first: bool,
}

impl From<CGpuTopkItem> for TopkItemInput {
    fn from(it: CGpuTopkItem) -> Self {
        Self {
            pos: it.pos,
            agg_kind: it.agg_kind,
            key_is_text: it.key_is_text,
            collid_valid_c: it.collid_valid_c,
            ordering_ok: it.ordering_ok,
            cmptype: it.cmptype,
            nulls_first: it.nulls_first,
        }
    }
}

/// C-ABI transfer struct for `SiftVkTopk` result (`device_topk`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u32; 2],
    pub cover: bool,
}

/// C-ABI transfer struct for one raw covered granule (`covered_rows`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CGpuRawGranule {
    pub gen_id: u64,
    pub granule: u32,
    pub mask: *const u64,
}
