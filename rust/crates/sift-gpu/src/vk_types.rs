//! Pure-Rust Vulkan compute ABI types, opcodes, chunk/table cache keys,
//! and job/result descriptors mirroring `src/agg/vk/vk.h` and `src/agg/vk/layout.h`.

use std::sync::Arc;

pub const SIFT_VK_MAXCOLS: usize = 16;
pub const SIFT_VK_MAXAGGS: usize = 16;
pub const SIFT_VK_MAXKEYS: usize = 8;
pub const SIFT_VK_GRANULE_ROWS: usize = 8192;
pub const SIFT_VK_RETRY_WORDS: usize = SIFT_VK_GRANULE_ROWS / 64;
pub const SIFT_VK_MAX_DENSE_WORDS: u32 = 1u32 << 20;
pub const SIFT_VK_SLAB_BYTES: u64 = 4 << 20;
pub const SIFT_VK_VRAM_FIXED: u64 = 100 << 20;
pub const SIFT_VK_CACHE_MIN: u64 = 28 << 20;
pub const SIFT_VK_HOST_MIN_BYTES: u64 = 8 << 20;
pub const SIFT_VK_HOST_MAX_BYTES: u64 = 64 << 20;
pub const SIFT_VK_COUNT_BITS: u32 = 40;
pub const SIFT_VK_NONE8: u8 = 255;
pub const SIFT_VK_OP_WORDS: usize = 8;
pub const SIFT_VK_SHARED_ANY: u32 = u32::MAX;

/* Chunk encodings accepted by the Vulkan decoder (`layout.h`) */
pub const SIFT_VK_ENC_INT_FOR: u32 = 2;
pub const SIFT_VK_ENC_INT_DELTA: u32 = 3;
pub const SIFT_VK_ENC_INT_CONST: u32 = 4;
pub const SIFT_VK_ENC_DICT_CODE: u32 = 5;
pub const SIFT_VK_ENC_FLOAT_RAW: u32 = 7;
pub const SIFT_VK_ENC_ALL_NULL: u32 = 9;
pub const SIFT_VK_ENC_BOOL_BITS: u32 = 10;
pub const SIFT_VK_ENC_NUM64: u32 = 11;
pub const SIFT_VK_ENC_RLE: u32 = 15;
pub const SIFT_VK_ENC_ALP: u32 = 16;
pub const SIFT_VK_ENC_ALP_RD: u32 = 25;

/* Chunk flags (`layout.h`) */
pub const SIFT_VK_CF_LZ4: u32 = 1;
pub const SIFT_VK_CF_ALL_VALID: u32 = 2;
pub const SIFT_VK_CF_ALL_NULL: u32 = 4;
pub const SIFT_VK_CF_NULL_SPARSE: u32 = 8;
pub const SIFT_VK_CF_NONNULL_SPARSE: u32 = 16;

/// Dense group capacity for a dense job with `naggs` aggregates (`SIFT_VK_DENSE_GROUPS`).
#[inline]
pub const fn vk_dense_groups(naggs: u32) -> u32 {
    SIFT_VK_MAX_DENSE_WORDS / (1 + 3 * naggs)
}

/// Execution outcome returned by a Vulkan compute backend (`SiftVkStatus`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkStatus {
    #[default]
    Ok = 0,
    Lost = 1,
    Timeout = 2,
    Fail = 3,
    Decode = 4,
    Overflow = 5,
    ProgError = 6,
    NeedBytes = 7,
    NonFinite = 8,
    Cancelled = 9,
    Partial = 10,
}

impl VkStatus {
    pub const fn from_u32(v: u32) -> Option<Self> {
        match v {
            0 => Some(Self::Ok),
            1 => Some(Self::Lost),
            2 => Some(Self::Timeout),
            3 => Some(Self::Fail),
            4 => Some(Self::Decode),
            5 => Some(Self::Overflow),
            6 => Some(Self::ProgError),
            7 => Some(Self::NeedBytes),
            8 => Some(Self::NonFinite),
            9 => Some(Self::Cancelled),
            10 => Some(Self::Partial),
            _ => None,
        }
    }

    /// True if this failure permanently invalidates the current device handle.
    #[inline]
    pub const fn invalidates_device(self) -> bool {
        matches!(self, Self::Lost | Self::Timeout | Self::Fail)
    }
}

/// Kernel execution mode (`SiftVkMode`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkMode {
    #[default]
    Ungrouped = 0,
    Dense = 1,
    Hash = 2,
    TopN = 3,
}

/// Post-hash table readback strategy (`SiftVkFinish`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkFinish {
    #[default]
    Groups = 0,
    Count = 1,
    DenseCount = 2,
    TopK = 3,
}

/// Aggregate operator kinds supported by Vulkan kernels (`SIFT_VK_AK_*`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkAggKind {
    #[default]
    CountStar = 0,
    Count = 1,
    SumI = 2,
    SumF = 3,
    Min = 4,
    Max = 5,
    MinF = 6,
    MaxF = 7,
}

/// Device VM instruction opcode (`enum SiftVkOp`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VkOpCode {
    LoadCol = 0,
    LoadConst = 1,
    LoadNull = 2,
    Cast = 3,
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7,
    Neg = 8,
    Abs = 9,
    Cmp = 10,
    IsNull = 11,
    MaskAnd = 12,
    MaskOr = 13,
    MaskNot = 14,
    MaskCol = 15,
    MaskConst = 16,
    InitNull = 17,
    Copy = 18,
    Blend = 19,
    ActCopy = 20,
    ActAnd = 21,
    ActAndn = 22,
    ActNotFalse = 23,
    ActNotValid = 24,
    SkipIfEmpty = 25,
    Rescale = 26,
    DateTrunc = 27,
    Extract = 28,
    MaskBlend = 29,
    MaskUnknown = 30,
    MaskIsNull = 31,
    ActUnknown = 32,
    InSet = 40,
}

/// Device VM operand type (`enum SiftVkType`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkValType {
    I32 = 0,
    #[default]
    I64 = 1,
    Num = 2,
    F64 = 3,
}

/// Device VM comparison operator (`enum SiftVkCmp`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub enum VkCmpOp {
    #[default]
    Eq = 0,
    Ne = 1,
    Lt = 2,
    Le = 3,
    Gt = 4,
    Ge = 5,
}

/// Runtime program error codes (`enum SiftVkProgErr`).
#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VkProgErr {
    Int4 = 1,
    Int8 = 2,
    Div0 = 3,
    FloatOvf = 4,
    FloatUnf = 5,
    Unsup = 6,
    Range = 7,
    Time = 8,
    Date = 9,
}

/// One encoded 8-word (`32 B`) device instruction matching `SIFT_VK_OP_WORDS`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct VkOp {
    pub words: [u32; SIFT_VK_OP_WORDS],
}

impl VkOp {
    #[inline]
    pub const fn new(
        opcode: VkOpCode,
        dst: u8,
        src0: u8,
        src1: u8,
        aux: u32,
        imm0: u32,
        imm1: u32,
        act_mask: u8,
    ) -> Self {
        Self {
            words: [
                opcode as u32,
                dst as u32,
                src0 as u32,
                src1 as u32,
                aux,
                imm0,
                imm1,
                act_mask as u32,
            ],
        }
    }

    #[inline]
    pub const fn opcode_raw(self) -> u32 {
        self.words[0]
    }

    #[inline]
    pub const fn dst(self) -> u8 {
        self.words[1] as u8
    }

    #[inline]
    pub const fn src0(self) -> u8 {
        self.words[2] as u8
    }

    #[inline]
    pub const fn src1(self) -> u8 {
        self.words[3] as u8
    }

    #[inline]
    pub const fn aux(self) -> u32 {
        self.words[4]
    }

    #[inline]
    pub const fn imm_i64(self) -> i64 {
        ((self.words[6] as u64) << 32 | (self.words[5] as u64)) as i64
    }

    #[inline]
    pub const fn act(self) -> u8 {
        self.words[7] as u8
    }

    #[inline]
    pub const fn split_i64(v: i64) -> (u32, u32) {
        let u = v as u64;
        (u as u32, (u >> 32) as u32)
    }
}

/// Immutable cache identity for one decoded `(relation, part, col, granule)` chunk (`SiftVkKey`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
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

const _: () = assert!(core::mem::size_of::<SiftVkKey>() == 40);

/// Cache identity for a descriptor table kept on device (`SiftVkTabKey`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct SiftVkTabKey {
    pub spc: u32,
    pub db: u32,
    pub rel: u64,
    pub manifest_gen: u64,
    pub col_mask: [u64; 4],
    pub granules: u64,
    pub strided: u64,
}

/// Stored chunk descriptor passed to the GPU backend (`SiftVkChunk`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VkChunk {
    pub key: SiftVkKey,
    pub bytes: Option<Arc<[u8]>>,
    pub len: u32,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    pub vlen: u32,
    pub rawlen: u32,
    pub w: u32,
    pub base: i64,
    /// Optional pre-decoded values/validity used by the safe CPU-emulated test backend.
    pub decoded_vals: Option<Arc<[i64]>>,
    pub decoded_valid: Option<Arc<[bool]>>,
}

/// One granule inside a [`VkJob`] (`SiftVkGranule`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VkGranule {
    pub id: u32,
    pub nrows: u32,
    /// Optional 128-word dead-row bitmap (1024 bytes, 1 bit per row up to 8192).
    pub dead: Option<[u64; SIFT_VK_RETRY_WORDS]>,
    pub cols: Vec<Option<VkChunk>>,
}

/// Single aggregate specification inside a [`VkJob`] (`SiftVkAgg`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct VkAggSpec {
    pub kind: VkAggKind,
    pub vreg: u8,
    pub freg: u8,
}

/// Top-K hash-table readback descriptor (`SiftVkTopk`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct VkTopkSpec {
    pub k: u32,
    pub ncomp: u32,
    pub comp: [u32; 2],
    pub cover: bool,
}

/// Complete GPU compute job (`SiftVkJob`).
#[derive(Clone, Debug, Default)]
pub struct VkJob {
    pub mode: VkMode,
    pub ncols: u32,
    pub granules: Vec<VkGranule>,
    pub ops: Vec<VkOp>,
    pub pool: Vec<u32>,
    pub where_slot: u8,
    pub key_regs: Vec<u8>,
    pub aggs: Vec<VkAggSpec>,
    pub dense_kmin: [i64; 2],
    pub dense_span: [u32; 2],
    pub est_groups: u64,
    pub tables: u64,
    pub finish: VkFinish,
    pub partial: bool,
    pub topk: VkTopkSpec,
    pub topn_k: u32,
    pub topn_desc: bool,
    pub topn_nulls: bool,
    pub sort_float: bool,
    pub sort_reg: u8,
    pub max_cand: u32,
    pub host_budget: u64,
    pub tab: SiftVkTabKey,
    /// Optional artificial hash-table cap for testing `VkStatus::Partial` continuation.
    pub max_hash_groups: Option<usize>,
}

/// Device timing breakdown (`SiftVkTimes`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct VkTimes {
    pub stage_ms: f64,
    pub decode_ms: f64,
    pub kernel_ms: f64,
    pub readback_ms: f64,
    pub wall_ms: f64,
    pub compile_ms: f64,
}

/// Result returned from a GPU compute job (`SiftVkResult`).
#[derive(Clone, Debug, Default)]
pub struct VkResult {
    pub status: VkStatus,
    pub acc: Vec<i64>,
    pub ngroups: u32,
    pub rec_words: u32,
    /// Top-N candidates: `(sort_key, granule_id << 32 | row | (is_null << 62))`.
    pub cand: Vec<(i64, i64)>,
    /// Per-granule 128-word retry bitmaps populated when `status == VkStatus::Partial`.
    pub retry: Vec<[u64; SIFT_VK_RETRY_WORDS]>,
    pub distinct: u64,
    pub fast: bool,
    pub tab_hit: bool,
    pub prog_err: Option<(u32, u32, u32, VkProgErr)>,
    pub chunks_resident: u32,
    pub chunks_uploaded: u32,
    pub batches: u32,
    pub bytes_uploaded: u64,
    pub bytes_lz4: u64,
    pub times: VkTimes,
}

/// Device capability snapshot (`SiftVkCaps`).
#[derive(Clone, Debug, PartialEq)]
pub struct VkCaps {
    pub name: String,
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

impl Default for VkCaps {
    fn default() -> Self {
        Self {
            name: "sift-sw-emulated".to_owned(),
            software: true,
            rebar: false,
            uma: true,
            dedicated_transfer: false,
            ext_budget: false,
            ext_pci: false,
            subgroup_size: 32,
            shared_bytes: 49_152,
            pcie_gbps: 12.3,
            vram_gbps: 300.0,
            vram_bytes: 8 << 30,
            vram_budget_free: 6 << 30,
            table_bytes: 0,
            cache_bytes: 512 << 20,
            pci_bus: 0,
            pci_dev: 0,
        }
    }
}

/// Enumerated physical device description (`SiftVkDevInfo`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct VkDevInfo {
    pub name: String,
    pub vendor: u32,
    pub device_id: u32,
    pub dev_type: i32,
    pub pci_bus: u32,
    pub pci_dev: u32,
    pub pcie_gbps: f64,
    pub vram_bytes: u64,
    pub usable: bool,
    pub why: String,
}

/// Returns `true` if `job` qualifies for a specialized fast kernel (`sift_vk_job_is_fast`).
pub fn vk_job_is_fast(job: &VkJob, shared_bytes: u32) -> bool {
    if matches!(job.mode, VkMode::TopN) {
        return false;
    }
    if job.aggs.iter().any(|a| a.freg != SIFT_VK_NONE8) {
        return false;
    }
    if matches!(job.mode, VkMode::Dense) {
        let groups = job.dense_span[0].max(1) as u64 * job.dense_span[1].max(1) as u64;
        let needed = groups.saturating_mul((1 + 3 * job.aggs.len() as u64) * 8);
        if shared_bytes != SIFT_VK_SHARED_ANY && needed > u64::from(shared_bytes) {
            return false;
        }
    }
    job.ops.iter().all(|op| {
        matches!(
            op.opcode_raw(),
            0 | 1 | 10 | 11 | 12 | 13 | 14 | 15 | 16 | 20 | 21 | 22 | 23 | 40
        )
    })
}

/// Estimates hash-table + result bytes on the device (`sift_vk_job_tables`).
pub fn vk_job_tables(job: &VkJob) -> u64 {
    if !matches!(job.mode, VkMode::Hash) {
        return 0;
    }
    let est = if job.est_groups > 0 {
        job.est_groups
    } else {
        job.granules.iter().map(|g| u64::from(g.nrows)).sum()
    };
    let slots = est.saturating_mul(2).next_power_of_two().max(1024);
    let words_per_slot = (job.key_regs.len() as u64) + 3 + 3 * (job.aggs.len() as u64);
    slots.saturating_mul(words_per_slot).saturating_mul(8)
}
