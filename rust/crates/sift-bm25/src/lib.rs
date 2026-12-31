#![forbid(unsafe_code)]

pub use sift_abi::format::SIFT_OFFMASK_WORDS;
pub mod abi_consts;
pub mod analyze;
pub mod bitmap;
pub mod bitmap_abi_types;
pub mod build_abi_types;
pub mod build_plan;
pub mod damage;
pub mod dict;
pub mod dispatch_par_records;
pub mod dispatch_stats;
pub mod doc_sort;
pub mod estimate_cache;
pub mod eval_wire_types;
pub mod facet_driver;
pub mod facet_logic;
pub mod facet_records;
pub mod highlight;
pub mod index_access_host_system_records;
pub mod index_access_keyed_scan_records;
pub mod inv_buf;
pub mod inv_driver;
pub mod jsonb_walk;
pub mod lru_cache;
pub mod merge_policy;
pub mod mig_heavy;
pub mod plan_ast_consts;
pub mod planner_cost;
pub mod planner_maintenance_planner_records;
pub mod planner_maintenance_write_buffer_records;
pub mod planner_math;
pub mod planner_rules;
pub mod posting;
pub mod query;
pub mod rank;
pub mod rank_records;
pub mod read;
pub mod regex;
pub mod runs;
pub mod score_fallback;
pub mod seg_abi_consts;
pub mod seg_abi_types;
pub mod seg_read_plan;
pub mod segment;
pub mod source_chunks;
pub mod toast;
pub mod varint;
pub mod walk_driver;
pub mod walk_verify;
pub mod wbuf_asm;
pub mod wbuf_codec;
pub mod wbuf_open_table;
pub mod wbuf_pack;
pub mod wbuf_read;
pub mod write;

/// Superblock shift (`1 << 8 = 256` heap pages per superblock).
pub const SIFT_SB_SHIFT: u32 = 8;
/// Heap pages per superblock (`256`).
pub(crate) const SIFT_SB_PAGES: usize = 1 << SIFT_SB_SHIFT;
/// Scoring block shift (`1 << 4 = 16` heap pages per scoring block).
pub(crate) const SIFT_BLK_SHIFT: u32 = 4;
/// Heap pages per scoring block (`16`).
pub(crate) const SIFT_BLK_PAGES: usize = 1 << SIFT_BLK_SHIFT;
/// Scoring blocks per superblock (`16`).
pub const SIFT_BLKS_PER_SB: usize = SIFT_SB_PAGES / SIFT_BLK_PAGES;
/// 64-bit words in a 256-bit superblock page mask (`4`).
pub const SIFT_PAGEMASK_WORDS: usize = SIFT_SB_PAGES.div_ceil(64);

/// Maximum bytes of an indexed term.
pub const SIFT_MAX_TERM_BYTES: usize = 255;
/// Maximum saturated term frequency stored on disk.
pub const SIFT_MAX_TF: u8 = 255;
/// Maximum saturated document length stored on disk.
pub const SIFT_MAX_DL: u16 = u16::MAX;
/// Maximum query leaves.
pub const SIFT_MAX_LEAVES: usize = 65_535;
/// Synthetic prefix term separator (`0x1E`).
pub const SIFT_PREFIX_SEP: u8 = 0x1E;
/// Field separator byte in indexed document text (`0x1D`).
pub const SIFT_FIELD_SEP: u8 = 0x1D;
/// Base control byte for field-scoped terms (`0x10`, field `k` uses `0x10 + k - 1`).
pub const SIFT_FIELD_BASE: u8 = 0x10;
pub use sift_abi::format::SIFT_MAX_FIELDS;

/// Default BM25 `k1` parameter.
pub const SIFT_DEFAULT_K1: f32 = 1.2;
/// Default BM25 `b` parameter.
pub const SIFT_DEFAULT_B: f32 = 0.75;
