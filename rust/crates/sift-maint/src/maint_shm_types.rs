//! Pure-Rust C-ABI value structs for maintenance shared-memory tickets and tallies (`#![forbid(unsafe_code)]`).

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRecent {
    pub db: u32,
    pub rel: u32,
    pub at: i64,
    pub kind: u32,
    pub skip: u32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintTicket {
    pub worker: i32,
    pub generation: u16,
    pub pool: u8,
    pub session_launched: u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintStats {
    pub enqueued: u64,
    pub coalesced: u64,
    pub upgraded: u64,
    pub evicted: u64,
    pub overflowed: u64,
    pub claimed: u64,
    pub completed: u64,
    pub reclaimed: u64,
    pub spawned: u64,
    pub spawn_failed: u64,
    pub lease_lapsed: u64,
}
