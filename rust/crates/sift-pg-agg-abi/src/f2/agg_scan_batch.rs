use core::ffi::c_void;
/// C-ABI mirror of `SiftSourceParState` (`src/agg/planning.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftSourceParState {
    pub refs: *const c_void,
    pub nrefs: u32,
    pub ref_bytes: u32,
    pub staged_dead: *const u64,
    pub nstaged: u32,
    pub next_unit: *mut u64,
}
