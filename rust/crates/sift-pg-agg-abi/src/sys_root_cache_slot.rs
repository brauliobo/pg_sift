//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys root cache slot).

use core::ffi::c_void;

/// PostgreSQL `MemoryContextCallback` layout (`func`, `arg`, `next`).
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct PgMemCtxCallback {
    pub func: Option<unsafe extern "C" fn(*mut c_void)>,
    pub arg: *mut c_void,
    pub next: *mut PgMemCtxCallback,
}
