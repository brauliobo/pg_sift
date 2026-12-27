//! C-ABI data shared by aggregate execution and `sift-ffi` (plan group rawkey).

use sift_plan_ir::rawkey::RawKeysCore;

/// Opaque FFI handle wrapping `sift_plan_ir::rawkey::RawKeysCore`.
#[derive(Debug)]
pub struct SiftRsRawKeys(pub RawKeysCore);
