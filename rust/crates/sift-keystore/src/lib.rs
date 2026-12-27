#![forbid(unsafe_code)]

mod run;
pub mod run_ops;
pub mod view;

pub use run::VRunHead;

pub use sift_f1_store::wire::SIFT_KEYSTORE_META_FLAG;
/// Maximum distinct keys in a single scope key store (`1 << 30`).
pub const SIFT_KEYSTORE_MAX_CODES: u64 = 1u64 << 30;
/// `SIFT_SEG_VALRUN` column format minor (`SIFT_COL_FORMAT_VSTORE = 46`).
pub const SIFT_KEYSTORE_FORMAT_MINOR: u8 = 46;
/// `VRunHead` magic (`"VRUN"`).
pub const VRUN_MAGIC: u32 = 0x4E55_5256;
/// Run count threshold above which adjacent runs are merged (`VRUN_MERGE_ABOVE`).
pub const VRUN_MERGE_ABOVE: usize = 12;
/// Maximum adjacent runs merged in one pass (`VRUN_MERGE_WIDTH`).
pub const VRUN_MERGE_WIDTH: usize = 4;
/// Bounded single-run byte ceiling (`256 MiB`).
pub const VRUN_MAX_BYTES: u64 = 256 << 20;
