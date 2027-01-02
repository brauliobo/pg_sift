//! Pure-Rust C-ABI value types and constants extracted from `sift-pg-f2-storage` (`#![forbid(unsafe_code)]`).

/// C-ABI mirror of `SiftProjKey` in `src/col/f2/proj/proj.h` (6 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftProjKey {
    pub leaf: i16,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
}

const _: () = assert!(core::mem::size_of::<SiftProjKey>() == 6);

/// C-ABI mirror of `SiftProjVisIn` in `src/col/f2/proj/proj.h` (7 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftProjVisIn {
    pub inserts_settled: bool,
    pub has_dv: bool,
    pub dv_settled: bool,
    pub heap_host: bool,
    pub sort_kind: bool,
    pub has_envelope: bool,
    pub dirty_vm: bool,
}

const _: () = assert!(core::mem::size_of::<SiftProjVisIn>() == 7);

/// C-ABI mirror of `SiftProjPartServe` in `src/col/f2/proj/proj.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftProjPartServe {
    pub serve: u8,
    pub why: u8,
    pub proj_gen: u64,
}

const _: () = assert!(core::mem::size_of::<SiftProjPartServe>() == 16);

/// Minimal prefix of `SiftPendDelIndex` (`tid_min` at 0, `tid_max` at 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftPendDelHead {
    pub tid_min: u64,
    pub tid_max: u64,
}
