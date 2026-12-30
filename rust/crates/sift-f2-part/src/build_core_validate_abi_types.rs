//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `ValidateIndexState` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CValidateIndexState {
    pub _f0: u64,
    pub htups: f64,
    pub _f16: u64,
    pub tups_inserted: f64,
}

/// C-ABI mirror of `SiftF2BuildSnapshot` header (8 bytes before flexible `snapshot[]`).
#[repr(C)]
#[derive(Debug)]
pub struct CBuildSnapshot {
    pub bytes: usize,
}

#[repr(C)]
#[derive(Debug)]
pub struct CValidationPlan {
    pub lock: u8,
    pub _pad0: [u8; 3],
    pub ready: [u8; 12],
    pub capacity: u32,
    pub nwords: u32,
    pub next: u32,
    pub end: u32,
    pub windows: u32,
    pub completed: u32,
    pub selected: u32,
    pub _pad1: u32,
}

const _: () = assert!(core::mem::size_of::<CValidateIndexState>() == 32);

const _: () = assert!(core::mem::size_of::<CValidationPlan>() == 48);
