//! Pure-Rust C-ABI value structs for maintenance scheduler slots and database state (`#![forbid(unsafe_code)]`).

/// Exact 24-byte mirror of `SiftMaintWorkerSlot`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintWorkerSlot {
    pub state: u8,
    pub pool: u8,
    pub generation: u16,
    pub pid: i32,
    pub procno: i32,
    pub db: u32,
    pub lease_until: i64,
}

/// Exact 24-byte mirror of `SiftMaintDbState`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintDbState {
    pub db: u32,
    pub backoff_us: u32,
    pub until: i64,
    pub holds: u32,
    pub rescan_needed: bool,
    pub tail_deferred: bool,
    pub _pad: [u8; 2],
}

/// Exact 24-byte mirror of `SiftMaintRelHold`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRelHold {
    pub db: u32,
    pub rel: u32,
    pub pid: i32,
    pub procno: i32,
    pub count: u32,
    pub pad: u32,
}

/// Exact 48-byte mirror of `SiftMaintLive`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintLive {
    pub wal_bytes: u64,
    pub object_bytes: u64,
    pub done: u64,
    pub total: u64,
    pub bytes_written: u64,
    pub pool: u8,
    pub _pad: [u8; 3],
    pub aux_workers: i32,
}

/// Exact 80-byte mirror of `SiftMaintCleanStamp`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintCleanStamp {
    pub db: u32,
    pub spc: u32,
    pub relnum: u32,
    pub high_water: u32,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
    pub _pad: [u8; 3],
}
