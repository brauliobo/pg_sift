//! C-ABI Vulkan declarations, `SiftVk*` structs, layout constants, and internal state
//! mirroring `src/agg/vk/{vk.h,min.h,layout.h,fast.h,int.h,job.h}`.

use core::ffi::{c_char, c_int, c_void};

// ---- Public SiftVk limits & constants ----
pub const SIFT_VK_MAXCOLS: usize = 16;
pub const SIFT_VK_MAXAGGS: usize = 16;
pub const SIFT_VK_MAXKEYS: usize = 8;
pub const SIFT_VK_GRANULE_ROWS: u32 = 8192;
pub const SIFT_VK_RETRY_WORDS: u32 = SIFT_VK_GRANULE_ROWS / 64;
pub const SIFT_VK_MAX_DENSE_WORDS: u32 = 1 << 20;
pub const SIFT_VK_SLAB_BYTES: u64 = 4 << 20;
pub const SIFT_VK_VRAM_FIXED: u64 = 100 << 20;
pub const SIFT_VK_CACHE_MIN: u64 = 28 << 20;
pub const SIFT_VK_HOST_MAX_BYTES: u64 = 64 << 20;
pub const SIFT_VK_RETRY_MS: f64 = 30_000.0;

// ---- Layout constants (`agg/vk/layout.h`) ----
pub const SIFT_VK_RES_ERR: usize = 0;
pub const SIFT_VK_RES_OVF: usize = 1;
pub const SIFT_VK_RES_HTUSED: usize = 2;
pub const SIFT_VK_RES_NCAND: usize = 3;
pub const SIFT_VK_RES_NCOMP: usize = 4;
pub const SIFT_VK_RES_DEC_OFF: u32 = 64;
pub const SIFT_VK_RES_DEC_CAP: u32 = 16384;
pub const SIFT_VK_RES_ACC_OFF: u32 = SIFT_VK_RES_DEC_OFF + SIFT_VK_RES_DEC_CAP;

pub const SIFT_VK_J_NGRAN: usize = 0;
pub const SIFT_VK_J_NCOLS: usize = 1;
pub const SIFT_VK_J_NOPS: usize = 2;
pub const SIFT_VK_J_NAGGS: usize = 3;
pub const SIFT_VK_J_NKEYS: usize = 4;
pub const SIFT_VK_J_WHERE: usize = 5;
pub const SIFT_VK_J_FLAGS: usize = 7;
pub const SIFT_VK_J_GT: usize = 8;
pub const SIFT_VK_J_DT: usize = 9;
pub const SIFT_VK_J_OPS: usize = 10;
pub const SIFT_VK_J_POOL: usize = 11;
pub const SIFT_VK_J_DEAD: usize = 12;
pub const SIFT_VK_J_KEYREG: usize = 16;
pub const SIFT_VK_J_AGGKIND: usize = 24;
pub const SIFT_VK_J_AGGVREG: usize = 40;
pub const SIFT_VK_J_AGGFREG: usize = 56;
pub const SIFT_VK_J_DENSE_KMIN: usize = 72;
pub const SIFT_VK_J_DENSE_SPAN: usize = 76;
pub const SIFT_VK_J_DENSE_G: usize = 78;
pub const SIFT_VK_J_HT_MASK: usize = 80;
pub const SIFT_VK_J_HT_STRIDE: usize = 81;
pub const SIFT_VK_J_HT_MAXLOAD: usize = 82;
pub const SIFT_VK_J_THETA: usize = 84;
pub const SIFT_VK_J_TOPN_DESC: usize = 86;
pub const SIFT_VK_J_TOPN_NULLS: usize = 87;
pub const SIFT_VK_J_CAND_CAP: usize = 88;
pub const SIFT_VK_J_SORTREG: usize = 89;
pub const SIFT_VK_J_FAST_IMM: usize = 96;
pub const SIFT_VK_J_CNT_ROWS: usize = 112;
pub const SIFT_VK_J_HDR_WORDS: u32 = 128;

pub const SIFT_VK_FL_THETA: u32 = 1;
pub const SIFT_VK_FL_SORT_FLOAT: u32 = 2;
pub const SIFT_VK_FL_NULLS: u32 = 4;

pub const SIFT_VK_AK_COUNT_STAR: u8 = 0;
pub const SIFT_VK_AK_SUM_F: u8 = 3;
pub const SIFT_VK_AK_MIN: u8 = 4;
pub const SIFT_VK_AK_MAX: u8 = 5;
pub const SIFT_VK_AK_MIN_F: u8 = 6;
pub const SIFT_VK_AK_MAX_F: u8 = 7;

pub const SIFT_VK_NONE8: u8 = 255;
pub const SIFT_VK_DC_ALL_VALID: u32 = 0xFFFF_FFFF;
pub const SIFT_VK_DC_ALL_NULL: u32 = 0xFFFF_FFFE;
pub const SIFT_VK_DJ_WORDS: u32 = 16;
pub const SIFT_VK_DEC_SLOTS: u64 = 10;
pub const SIFT_VK_DEC_WRAP_BYTES: u64 = 262_144;
pub const SIFT_VK_DEC_SCR_BYTES: u64 = SIFT_VK_DEC_SLOTS * 8192 * 8 + SIFT_VK_DEC_WRAP_BYTES;

pub const SIFT_VK_CF_LZ4: u32 = 1;
pub const SIFT_VK_CF_ALL_VALID: u32 = 2;
pub const SIFT_VK_CF_ALL_NULL: u32 = 4;

pub const SIFT_VK_OP_LOAD_COL: u32 = 0;
pub const SIFT_VK_OP_LOAD_CONST: u32 = 1;
pub const SIFT_VK_OP_CAST: u32 = 3;
pub const SIFT_VK_OP_CMP: u32 = 10;
pub const SIFT_VK_OP_MASK_AND: u32 = 12;
pub const SIFT_VK_OP_ACT_NOTFALSE: u32 = 23;
pub const SIFT_VK_OP_WORDS: u32 = 8;

pub const SIFT_VK_T_I32: u32 = 0;
pub const SIFT_VK_T_I64: u32 = 1;
pub const SIFT_VK_T_F64: u32 = 3;

pub const SIFT_VK_CMP_LT: u32 = 2;
pub const SIFT_VK_CMP_LE: u32 = 3;
pub const SIFT_VK_CMP_GT: u32 = 4;
pub const SIFT_VK_CMP_GE: u32 = 5;

// ---- SiftVkStatus / Mode / Finish ----
pub const SIFT_VK_OK: u32 = 0;
pub const SIFT_VK_LOST: u32 = 1;
pub const SIFT_VK_TIMEOUT: u32 = 2;
pub const SIFT_VK_FAIL: u32 = 3;
pub const SIFT_VK_DECODE: u32 = 4;
pub const SIFT_VK_OVERFLOW: u32 = 5;
pub const SIFT_VK_PROG_ERROR: u32 = 6;
pub const SIFT_VK_NEED_BYTES: u32 = 7;
pub const SIFT_VK_NONFINITE: u32 = 8;
pub const SIFT_VK_CANCELLED: u32 = 9;
pub const SIFT_VK_PARTIAL: u32 = 10;

pub const SIFT_VK_UNGROUPED: u32 = 0;
pub const SIFT_VK_DENSE: u32 = 1;
pub const SIFT_VK_HASH: u32 = 2;
pub const SIFT_VK_TOPN: u32 = 3;

pub const SIFT_VK_FIN_GROUPS: u32 = 0;
pub const SIFT_VK_FIN_COUNT: u32 = 1;
pub const SIFT_VK_FIN_DENSE_COUNT: u32 = 2;
pub const SIFT_VK_FIN_TOPK: u32 = 3;

// ---- Internal backend constants (`agg/vk/int.h`) ----
pub const SLAB_BYTES: u64 = SIFT_VK_SLAB_BYTES;
pub const SLAB_WORDS: u32 = (SLAB_BYTES / 4) as u32;
pub const MIN_SLABS: u32 = 4;
pub const UP_CAP: u64 = 4 << 20;
pub const UNW_CAP: u64 = 16 << 20;
pub const SLACK: u64 = 64;
pub const CTL_CAP: u64 = 4 << 20;
pub const DJ_MAX: u32 = 8192;
pub const BATCH_GRAN_MAX: u32 = 2048;
pub const RES_MIN_WORDS: u64 = SIFT_VK_RES_ACC_OFF as u64 + 8192;
pub const DEC_WGS: u32 = 32;
pub const HT_RETAIN_MAX: u64 = 16 << 20;
pub const OUT_RETAIN_MAX: u64 = 8 << 20;
pub const HOUT_CHUNK: u64 = 8 << 20;
pub const AGG_WGS_MAX: u32 = 512;
pub const WAIT_SLICE_NS: u64 = 5_000_000;
pub const WAIT_TOTAL_MS: f64 = 10_000.0;
pub const NSLOT: usize = 2;
pub const FAST_CACHE: usize = 32;
pub const TAB_MAX: usize = 64;
pub const TAB_BYTES_MAX: u64 = 64 << 20;
pub const FAST_PRED_MAX: usize = 8;
pub const FAST_NSC: usize = 13;
pub const VK_ENT_NONE: u32 = u32::MAX;

pub const PL_LZ4: usize = 0;
pub const PL_DECODE: usize = 1;
pub const PL_UNGROUPED: usize = 2;
pub const PL_DENSE: usize = 3;
pub const PL_HASH: usize = 4;
pub const PL_COMPACT: usize = 5;
pub const PL_HT_TOPK: usize = 6;
pub const PL_TOPN: usize = 7;
pub const PL_FAST_UNGROUPED: usize = 8;
pub const PL_FAST_DENSE: usize = 9;
pub const PL_FAST_HASH: usize = 10;
pub const PL_N: usize = 11;
pub const PL_FIXED: usize = PL_FAST_UNGROUPED;

pub const K_DEVICE: i32 = 0;
pub const K_REBAR: i32 = 1;
pub const K_HOST: i32 = 2;
pub const K_READBACK: i32 = 3;

// ---- Vulkan API constants (`agg/vk/min.h`) ----
pub type VkHandle = *mut c_void;
pub type VkResult = i32;
pub const VK_NULL: VkHandle = core::ptr::null_mut();
pub const VK_SUCCESS: VkResult = 0;
pub const VK_TIMEOUT: VkResult = 2;
pub const VK_ERROR_DEVICE_LOST: VkResult = -4;
pub const VK_ERROR_INCOMPATIBLE_DRIVER: VkResult = -9;
pub const VK_TRUE: u32 = 1;
pub const VK_WHOLE_SIZE: u64 = u64::MAX;
pub const VK_API_VERSION_1_2: u32 = (1 << 22) | (2 << 12);
pub const VK_MAX_MEMORY_TYPES: usize = 32;
pub const VK_MAX_MEMORY_HEAPS: usize = 16;

pub const VK_ACCESS_SHADER_READ_BIT: u32 = 0x20;
pub const VK_ACCESS_SHADER_WRITE_BIT: u32 = 0x40;
pub const VK_ACCESS_TRANSFER_READ_BIT: u32 = 0x800;
pub const VK_ACCESS_TRANSFER_WRITE_BIT: u32 = 0x1000;
pub const VK_BUFFER_USAGE_TRANSFER_SRC_BIT: u32 = 0x1;
pub const VK_BUFFER_USAGE_TRANSFER_DST_BIT: u32 = 0x2;
pub const VK_BUFFER_USAGE_STORAGE_BUFFER_BIT: u32 = 0x20;
pub const VK_COMMAND_BUFFER_LEVEL_PRIMARY: u32 = 0;
pub const VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT: u32 = 0x1;
pub const VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT: u32 = 0x2;
pub const VK_DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;
pub const VK_MEMORY_HEAP_DEVICE_LOCAL_BIT: u32 = 0x1;
pub const VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT: u32 = 0x1;
pub const VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT: u32 = 0x2;
pub const VK_MEMORY_PROPERTY_HOST_COHERENT_BIT: u32 = 0x4;
pub const VK_MEMORY_PROPERTY_HOST_CACHED_BIT: u32 = 0x8;
pub const VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU: u32 = 1;
pub const VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU: u32 = 2;
pub const VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU: u32 = 3;
pub const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
pub const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: u32 = 0x800;
pub const VK_PIPELINE_STAGE_TRANSFER_BIT: u32 = 0x1000;
pub const VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT: u32 = 0x2000;
pub const VK_QUERY_RESULT_64_BIT: u32 = 0x1;
pub const VK_QUERY_TYPE_TIMESTAMP: u32 = 2;
pub const VK_QUEUE_GRAPHICS_BIT: u32 = 0x1;
pub const VK_QUEUE_COMPUTE_BIT: u32 = 0x2;
pub const VK_QUEUE_TRANSFER_BIT: u32 = 0x4;
pub const VK_SHADER_STAGE_COMPUTE_BIT: u32 = 0x20;
pub const VK_SHARING_MODE_EXCLUSIVE: u32 = 0;
pub const VK_SHARING_MODE_CONCURRENT: u32 = 1;
pub const VK_SUBGROUP_FEATURE_ARITHMETIC_BIT: u32 = 0x4;
pub const VK_SUBGROUP_FEATURE_BALLOT_BIT: u32 = 0x8;

pub const VK_STYPE_APPLICATION_INFO: u32 = 0;
pub const VK_STYPE_INSTANCE_CREATE_INFO: u32 = 1;
pub const VK_STYPE_DEVICE_QUEUE_CREATE_INFO: u32 = 2;
pub const VK_STYPE_DEVICE_CREATE_INFO: u32 = 3;
pub const VK_STYPE_SUBMIT_INFO: u32 = 4;
pub const VK_STYPE_MEMORY_ALLOCATE_INFO: u32 = 5;
pub const VK_STYPE_FENCE_CREATE_INFO: u32 = 8;
pub const VK_STYPE_SEMAPHORE_CREATE_INFO: u32 = 9;
pub const VK_STYPE_QUERY_POOL_CREATE_INFO: u32 = 11;
pub const VK_STYPE_BUFFER_CREATE_INFO: u32 = 12;
pub const VK_STYPE_SHADER_MODULE_CREATE_INFO: u32 = 16;
pub const VK_STYPE_PIPELINE_CACHE_CREATE_INFO: u32 = 17;
pub const VK_STYPE_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
pub const VK_STYPE_COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
pub const VK_STYPE_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
pub const VK_STYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
pub const VK_STYPE_DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
pub const VK_STYPE_DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
pub const VK_STYPE_WRITE_DESCRIPTOR_SET: u32 = 35;
pub const VK_STYPE_COMMAND_POOL_CREATE_INFO: u32 = 39;
pub const VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
pub const VK_STYPE_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;
pub const VK_STYPE_MEMORY_BARRIER: u32 = 46;
pub const VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES: u32 = 49;
pub const VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES: u32 = 51;
pub const VK_STYPE_PHYSICAL_DEVICE_FEATURES_2: u32 = 1_000_059_000;
pub const VK_STYPE_PHYSICAL_DEVICE_PROPERTIES_2: u32 = 1_000_059_001;
pub const VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2: u32 = 1_000_059_006;
pub const VK_STYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES: u32 = 1_000_094_000;
pub const VK_STYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT: u32 = 1_000_212_000;
pub const VK_STYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT: u32 = 1_000_237_000;

// ---- Public SiftVk C-ABI structs (`agg/vk/vk.h`, `agg/vk/fast.h`) ----
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftVkTopk {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u32; 2],
    pub cover: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVkKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub part_id: u32,
    pub col_id: u32,
    pub part_gen: u64,
    pub granule_id: u32,
    pub flags: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftVkTabKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub manifest_gen: u64,
    pub col_mask: [u64; 4],
    pub granules: u64,
    pub strided: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkChunk {
    pub key: SiftVkKey,
    pub bytes: *const c_void,
    pub len: u32,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    pub vlen: u32,
    pub rawlen: u32,
    pub w: u32,
    pub base: i64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkGranule {
    pub id: u32,
    pub nrows: u32,
    pub dead: *const u32,
    pub col: [*const SiftVkChunk; SIFT_VK_MAXCOLS],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftVkAgg {
    pub kind: u8,
    pub vreg: u8,
    pub freg: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkJob {
    pub mode: u32,
    pub ncols: u32,
    pub ngran: u32,
    pub gran: *const SiftVkGranule,
    pub nops: u32,
    pub ops: *const u32,
    pub npool: u32,
    pub pool: *const u32,
    pub where_slot: u32,
    pub nkeys: u32,
    pub key_reg: [u8; SIFT_VK_MAXKEYS],
    pub naggs: u32,
    pub agg: [SiftVkAgg; SIFT_VK_MAXAGGS],
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
    pub est_groups: u64,
    pub tables: u64,
    pub finish: u32,
    pub partial: bool,
    pub topk: SiftVkTopk,
    pub topn_k: u32,
    pub topn_desc: bool,
    pub topn_nulls: bool,
    pub sort_float: bool,
    pub sort_reg: u32,
    pub max_cand: u32,
    pub host_budget: u64,
    pub tab: SiftVkTabKey,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftVkTimes {
    pub stage_ms: f64,
    pub decode_ms: f64,
    pub kernel_ms: f64,
    pub readback_ms: f64,
    pub wall_ms: f64,
    pub compile_ms: f64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkResult {
    pub acc: *const i64,
    pub acc_words: u32,
    pub ngroups: u32,
    pub rec_words: u32,
    pub cand: *const i64,
    pub ncand: u32,
    pub retry: *const u64,
    pub retry_words: u32,
    pub distinct: u64,
    pub fast: bool,
    pub tab_hit: bool,
    pub has_err: bool,
    pub err_gran: u32,
    pub err_row: u32,
    pub err_op: u32,
    pub err_code: u32,
    pub chunks_resident: u32,
    pub chunks_uploaded: u32,
    pub batches: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub times: SiftVkTimes,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkDevInfo {
    pub name: [c_char; 128],
    pub vendor: u32,
    pub device_id: u32,
    pub r#type: c_int,
    pub pci: bool,
    pub pci_domain: u32,
    pub pci_bus: u32,
    pub pci_dev: u32,
    pub pci_fn: u32,
    pub link_cur_gts: f64,
    pub link_max_gts: f64,
    pub link_cur_width: u32,
    pub link_max_width: u32,
    pub pcie_gbps: f64,
    pub vram_bytes: u64,
    pub usable: bool,
    pub why: [c_char; 96],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkCaps {
    pub name: [c_char; 128],
    pub software: bool,
    pub rebar: bool,
    pub uma: bool,
    pub dedicated_transfer: bool,
    pub ext_budget: bool,
    pub ext_pci: bool,
    pub subgroup_size: u32,
    pub shared_bytes: u32,
    pub pcie_gbps: f64,
    pub vram_gbps: f64,
    pub vram_bytes: u64,
    pub vram_budget_free: u64,
    pub table_bytes: u64,
    pub cache_bytes: u64,
    pub pci_bus: u32,
    pub pci_dev: u32,
}

#[repr(C)]
#[derive(Debug)]
pub struct SiftVkSeat {
    pub vk: *mut SiftVk,
    pub device: [c_char; 64],
    pub software: bool,
    pub cache_bytes: u64,
    pub opens: u32,
    pub failed_ms: f64,
    pub err: [c_char; 200],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct FastShape {
    pub sc: [u32; FAST_NSC],
    pub imm: [u64; FAST_PRED_MAX],
    pub cnt_rows: u32,
}

// Compile-time ABI checks against measured C sizeof values.
const _: () = {
    assert!(core::mem::size_of::<SiftVkKey>() == 40);
    assert!(core::mem::size_of::<SiftVkTabKey>() == 72);
    assert!(core::mem::size_of::<SiftVkChunk>() == 88);
    assert!(core::mem::size_of::<SiftVkGranule>() == 144);
    assert!(core::mem::size_of::<SiftVkJob>() == 296);
    assert!(core::mem::size_of::<SiftVkResult>() == 160);
    assert!(core::mem::size_of::<SiftVkDevInfo>() == 304);
    assert!(core::mem::size_of::<SiftVkCaps>() == 200);
    assert!(core::mem::size_of::<SiftVkSeat>() == 304);
    assert!(core::mem::size_of::<FastShape>() == 128);
};

pub use super::state::*;
pub use super::vk_raw::*;
