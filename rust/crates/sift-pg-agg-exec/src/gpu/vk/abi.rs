pub use crate::consts::{
    SIFT_VK_ACT_LOAD_COL, SIFT_VK_ACT_MASK_AND, SIFT_VK_ACT_WORDS, SIFT_VK_AK_COUNT_STAR,
    SIFT_VK_AK_MAX, SIFT_VK_AK_MAX_F, SIFT_VK_AK_MIN, SIFT_VK_AK_MIN_F, SIFT_VK_AK_SUM_F,
    SIFT_VK_CANCELLED, SIFT_VK_DECODE, SIFT_VK_DENSE, SIFT_VK_FAIL, SIFT_VK_FIN_DENSE_COUNT,
    SIFT_VK_GRANULE_ROWS, SIFT_VK_HASH, SIFT_VK_LOST, SIFT_VK_MAXAGGS, SIFT_VK_MAXCOLS,
    SIFT_VK_MAXKEYS, SIFT_VK_NEED_BYTES, SIFT_VK_NONE8, SIFT_VK_OK, SIFT_VK_PARTIAL,
    SIFT_VK_PROG_ERROR, SIFT_VK_T_F64, SIFT_VK_T_I32, SIFT_VK_T_I64, SIFT_VK_UNGROUPED,
};
use core::ffi::{c_char, c_int, c_void};
pub use sift_gpu::vk_consts::{
    AGG_WGS_MAX, BATCH_GRAN_MAX, CTL_CAP, DEC_WGS, DJ_MAX, FAST_CACHE, FAST_NSC, FAST_PRED_MAX,
    FastShape, HOUT_CHUNK, HT_RETAIN_MAX, K_DEVICE, K_HOST, K_READBACK, K_REBAR, MIN_SLABS, NSLOT,
    OUT_RETAIN_MAX, PL_COMPACT, PL_DECODE, PL_DENSE, PL_FAST_DENSE, PL_FAST_HASH,
    PL_FAST_UNGROUPED, PL_FIXED, PL_HASH, PL_HT_TOPK, PL_LZ4, PL_N, PL_TOPN, PL_UNGROUPED,
    RES_MIN_WORDS, SIFT_VK_ACT_ACT_NOTFALSE, SIFT_VK_ACT_CAST, SIFT_VK_ACT_CMP,
    SIFT_VK_ACT_LOAD_CONST, SIFT_VK_CACHE_MIN, SIFT_VK_CMP_GE, SIFT_VK_CMP_GT, SIFT_VK_CMP_LE,
    SIFT_VK_CMP_LT, SIFT_VK_DC_ALL_NULL, SIFT_VK_DC_ALL_VALID, SIFT_VK_DEC_SCR_BYTES,
    SIFT_VK_DEC_SLOTS, SIFT_VK_DEC_WRAP_BYTES, SIFT_VK_DJ_WORDS, SIFT_VK_FIN_COUNT,
    SIFT_VK_FIN_GROUPS, SIFT_VK_FIN_TOPK, SIFT_VK_FL_NULLS, SIFT_VK_FL_SORT_FLOAT,
    SIFT_VK_FL_THETA, SIFT_VK_HOST_MAX_BYTES, SIFT_VK_J_AGGFREG, SIFT_VK_J_AGGKIND,
    SIFT_VK_J_AGGVREG, SIFT_VK_J_CAND_CAP, SIFT_VK_J_CNT_ROWS, SIFT_VK_J_DEAD, SIFT_VK_J_DENSE_G,
    SIFT_VK_J_DENSE_KMIN, SIFT_VK_J_DENSE_SPAN, SIFT_VK_J_DT, SIFT_VK_J_FAST_IMM, SIFT_VK_J_FLAGS,
    SIFT_VK_J_GT, SIFT_VK_J_HDR_WORDS, SIFT_VK_J_HT_MASK, SIFT_VK_J_HT_MAXLOAD,
    SIFT_VK_J_HT_STRIDE, SIFT_VK_J_KEYREG, SIFT_VK_J_NAGGS, SIFT_VK_J_NCOLS, SIFT_VK_J_NGRAN,
    SIFT_VK_J_NKEYS, SIFT_VK_J_NOPS, SIFT_VK_J_OPS, SIFT_VK_J_POOL, SIFT_VK_J_SORTREG,
    SIFT_VK_J_THETA, SIFT_VK_J_TOPN_DESC, SIFT_VK_J_TOPN_NULLS, SIFT_VK_J_WHERE,
    SIFT_VK_MAX_DENSE_WORDS, SIFT_VK_NONFINITE, SIFT_VK_OVERFLOW, SIFT_VK_RES_ACC_OFF,
    SIFT_VK_RES_DEC_CAP, SIFT_VK_RES_DEC_OFF, SIFT_VK_RES_ERR, SIFT_VK_RES_HTUSED,
    SIFT_VK_RES_NCAND, SIFT_VK_RES_NCOMP, SIFT_VK_RES_OVF, SIFT_VK_RETRY_MS,
    SIFT_VK_RETRY_WORDS_U32 as SIFT_VK_RETRY_WORDS, SIFT_VK_SLAB_BYTES, SIFT_VK_TIMEOUT,
    SIFT_VK_TOPN, SIFT_VK_VRAM_FIXED, SLAB_BYTES, SLAB_WORDS, SLACK, SiftVkAgg, SiftVkCaps,
    SiftVkTimes, SiftVkTopk, TAB_BYTES_MAX, TAB_MAX, UNW_CAP, UP_CAP, VK_ACCESS_SHADER_READ_BIT,
    VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_TRANSFER_READ_BIT, VK_ACCESS_TRANSFER_WRITE_BIT,
    VK_API_VERSION_1_2, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT, VK_BUFFER_USAGE_TRANSFER_DST_BIT,
    VK_BUFFER_USAGE_TRANSFER_SRC_BIT, VK_COMMAND_BUFFER_LEVEL_PRIMARY,
    VK_COMMAND_BUFFER_USAGE_ONE_TIME_SUBMIT_BIT, VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT,
    VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, VK_ENT_NONE, VK_ERROR_DEVICE_LOST,
    VK_ERROR_INCOMPATIBLE_DRIVER, VK_MAX_MEMORY_HEAPS, VK_MAX_MEMORY_TYPES,
    VK_MEMORY_HEAP_DEVICE_LOCAL_BIT, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT,
    VK_MEMORY_PROPERTY_HOST_CACHED_BIT, VK_MEMORY_PROPERTY_HOST_COHERENT_BIT,
    VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT, VK_PHYSICAL_DEVICE_TYPE_DISCRETE_GPU,
    VK_PHYSICAL_DEVICE_TYPE_INTEGRATED_GPU, VK_PHYSICAL_DEVICE_TYPE_VIRTUAL_GPU,
    VK_PIPELINE_BIND_POINT_COMPUTE, VK_PIPELINE_STAGE_BOTTOM_OF_PIPE_BIT,
    VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_QUERY_RESULT_64_BIT,
    VK_QUERY_TYPE_TIMESTAMP, VK_QUEUE_COMPUTE_BIT, VK_QUEUE_GRAPHICS_BIT, VK_QUEUE_TRANSFER_BIT,
    VK_SHADER_STAGE_COMPUTE_BIT, VK_SHARING_MODE_CONCURRENT, VK_SHARING_MODE_EXCLUSIVE,
    VK_STYPE_APPLICATION_INFO, VK_STYPE_BUFFER_CREATE_INFO, VK_STYPE_COMMAND_BUFFER_ALLOCATE_INFO,
    VK_STYPE_COMMAND_BUFFER_BEGIN_INFO, VK_STYPE_COMMAND_POOL_CREATE_INFO,
    VK_STYPE_COMPUTE_PIPELINE_CREATE_INFO, VK_STYPE_DESCRIPTOR_POOL_CREATE_INFO,
    VK_STYPE_DESCRIPTOR_SET_ALLOCATE_INFO, VK_STYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO,
    VK_STYPE_DEVICE_CREATE_INFO, VK_STYPE_DEVICE_QUEUE_CREATE_INFO, VK_STYPE_FENCE_CREATE_INFO,
    VK_STYPE_INSTANCE_CREATE_INFO, VK_STYPE_MEMORY_ALLOCATE_INFO, VK_STYPE_MEMORY_BARRIER,
    VK_STYPE_PHYSICAL_DEVICE_FEATURES_2, VK_STYPE_PHYSICAL_DEVICE_MEMORY_BUDGET_PROPERTIES_EXT,
    VK_STYPE_PHYSICAL_DEVICE_MEMORY_PROPERTIES_2,
    VK_STYPE_PHYSICAL_DEVICE_PCI_BUS_INFO_PROPERTIES_EXT, VK_STYPE_PHYSICAL_DEVICE_PROPERTIES_2,
    VK_STYPE_PHYSICAL_DEVICE_SUBGROUP_PROPERTIES, VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_1_FEATURES,
    VK_STYPE_PHYSICAL_DEVICE_VULKAN_1_2_FEATURES, VK_STYPE_PIPELINE_CACHE_CREATE_INFO,
    VK_STYPE_PIPELINE_LAYOUT_CREATE_INFO, VK_STYPE_PIPELINE_SHADER_STAGE_CREATE_INFO,
    VK_STYPE_QUERY_POOL_CREATE_INFO, VK_STYPE_SEMAPHORE_CREATE_INFO,
    VK_STYPE_SHADER_MODULE_CREATE_INFO, VK_STYPE_SUBMIT_INFO, VK_STYPE_WRITE_DESCRIPTOR_SET,
    VK_SUBGROUP_FEATURE_ARITHMETIC_BIT, VK_SUBGROUP_FEATURE_BALLOT_BIT, VK_SUCCESS, VK_TIMEOUT,
    VK_TRUE, VK_WHOLE_SIZE, VkResult, WAIT_SLICE_NS, WAIT_TOTAL_MS,
};
pub use sift_gpu::vk_types::{
    SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4, SiftVkKey, SiftVkTabKey,
};

pub type VkHandle = *mut c_void;
pub const VK_NULL: VkHandle = core::ptr::null_mut();

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftVkChunk {
    pub key: SiftVkKey,
    pub bytes: *const u8,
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
sift_pg_base::from_zeros!(SiftVkDevInfo);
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
pub use crate::gpu::vk::raw::*;
pub use crate::gpu::vk::state::*;
