//! C-ABI data shared by the aggregate planner and `sift-ffi` (sys crt dispatch).

pub type CSyscacheCb = Option<unsafe extern "C" fn(usize, i32, u32)>;
