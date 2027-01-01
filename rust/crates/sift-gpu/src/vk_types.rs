//! The limits of a device job, and the names of the chunks and tables that a device keeps.

pub const SIFT_VK_MAXCOLS: usize = 16;
pub const SIFT_VK_MAXAGGS: usize = 16;
pub const SIFT_VK_MAXKEYS: usize = 8;
pub const SIFT_VK_GRANULE_ROWS: usize = 8192;
pub const SIFT_VK_RETRY_WORDS: usize = SIFT_VK_GRANULE_ROWS / 64;
pub(crate) const SIFT_VK_MAX_DENSE_WORDS: u32 = 1u32 << 20;
pub(crate) const SIFT_VK_SLAB_BYTES: u64 = 4 << 20;
pub(crate) const SIFT_VK_CACHE_MIN: u64 = 28 << 20;
pub(crate) const SIFT_VK_HOST_MIN_BYTES: u64 = 8 << 20;
pub(crate) const SIFT_VK_HOST_MAX_BYTES: u64 = 64 << 20;
pub(crate) const SIFT_VK_COUNT_BITS: u32 = 40;
pub const SIFT_VK_ACT_WORDS: usize = 8;
pub(crate) const SIFT_VK_SHARED_ANY: u32 = u32::MAX;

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
pub(crate) const fn vk_dense_groups(naggs: u32) -> u32 {
    SIFT_VK_MAX_DENSE_WORDS / (1 + 3 * naggs)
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

impl VkMode {
    pub(crate) const fn from_u32(mode: u32) -> Self {
        match mode {
            0 => Self::Ungrouped,
            1 => Self::Dense,
            2 => Self::Hash,
            _ => Self::TopN,
        }
    }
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

impl VkFinish {
    pub(crate) const fn from_u32(finish: u32) -> Self {
        match finish {
            0 => Self::Groups,
            1 => Self::Count,
            2 => Self::DenseCount,
            _ => Self::TopK,
        }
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
