//! C-ABI data shared by aggregate execution and `sift-ffi` (plan qual jsonb).

pub const TAG_CASEEXPR: u64 = 10;

pub use sift_pg_base::abi::consts::TAG_COALESCE_WORD as TAG_COALESCE;

pub const TAG_COERCEVIAIO: u64 = 30;
