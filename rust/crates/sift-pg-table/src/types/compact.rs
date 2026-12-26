//! Types the table code shares with the compact layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use crate::types::{CSiftCompactCut, CSiftPartitionEntry};
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::HostMemCtx;
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CSiftExtent, CSiftManifestScopeRef};

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCompactResult` (`compact.h`, 120 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactResult {
    pub new_gen: u64,
    pub rows_in: u64,
    pub rows_out: u64,
    pub dead_dropped: u64,
    pub aborted_dropped: u64,
    pub frozen: u64,
    pub stripped: u64,
    pub granules_copied: u64,
    pub granules_written: u64,
    pub bytes_out: u64,
    pub writer_bytes: u64,
    pub dict_cols_remapped: u64,
    pub dict_codes_remapped: u64,
    pub nparts_in: c_int,
    pub nparts_out: c_int,
    pub promoted: bool,
    pub _pad: [u8; 3],
    pub fail_reason: c_int,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactResult>() == 120);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCompactBatch` (`src/col/f2/compact/batch.h`, 208 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactBatch {
    pub rel: *mut c_void,
    pub entry: *const CSiftPartitionEntry,
    pub spec: *const sift_pg_base::abi::sift_types::CSiftPartSpec,
    pub cut: CSiftCompactCut,
    pub horizon: u64,
    pub list: *mut c_void,
    pub outputs: *mut c_void,
    pub stripped: u64,
    pub committed: bool,
    pub changed: bool,
    pub plan_rewrites: bool,
    pub _pad0: [u8; 5],
    pub bridge_slots: *mut c_void,
    pub xforms: *mut crate::types::CSiftTransformDraft,
    pub nxforms: c_int,
    pub xforms_cap: c_int,
    pub xform_prep: crate::types::CSiftTransformPrepared,
    pub xform_cx: *mut HostMemCtx,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactBatch>() == 208);

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactGroup {
    pub gens: *mut u64,
    pub output_bytes: u64,
    pub n: c_int,
    pub join: bool,
    pub drain_l1: bool,
    pub keep_level: bool,
    pub _pad: u8,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactGroup>() == 24);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftCompactPolicy` (`src/col/f2/compact/compact.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactPolicy {
    pub l0_threshold: c_int,
    pub _pad: u32,
    pub dead_scale: f64,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftCompactPolicy>() == 16);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftMaintWindow` (`src/col/f2/vacuum/parallel.h`, 13136 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftMaintWindow {
    pub horizon: u64,
    pub raw: u64,
    pub target: u64,
    pub aggressive: bool,
    pub keep_dead: bool,
    pub _pad0: [u8; 6],
    pub cut: CSiftCompactCut,
    pub backpressure: bool,
    pub _pad1: [u8; 3],
    pub n: c_int,
    pub entries: [CSiftPartitionEntry; crate::types::SIFT_MAINT_WINDOW],
    pub steps: [c_int; crate::types::SIFT_MAINT_WINDOW],
    pub written: [u64; crate::types::SIFT_MAINT_WINDOW],
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftMaintWindow>() == 13136);

#[cfg(feature = "host-pg")]
pub const SIFT_MAINT_WINDOW: usize = 64;

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftZone` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftZone {
    pub lo_bits: u64,
    pub hi_bits: u64,
    pub nnull: u32,
    pub flags: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftZone>() == 24);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftTransformDraft` (144 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformDraft {
    pub populated: bool,
    pub inline_ok: bool,
    pub embedded: bool,
    pub _pad0: [u8; 5],
    pub part_id: u64,
    pub flags: u16,
    pub _pad1: u16,
    pub nsrc: u32,
    pub nout: u32,
    pub nruns: u32,
    pub nstates: u32,
    pub ndicts: u32,
    pub ncodes: u32,
    pub ncol_digests: u32,
    pub ncorrections: u32,
    pub nfolded_del: u32,
    pub nfolded_upd: u32,
    pub fold_overflow: bool,
    pub _pad2: [u8; 3],
    pub srcs: *mut c_void,
    pub outs: *mut c_void,
    pub runs: *mut c_void,
    pub states: *mut c_void,
    pub dicts: *mut c_void,
    pub codes: *mut u32,
    pub col_digests: *mut c_void,
    pub corrs: *mut c_void,
    pub corr_payload: *mut u8,
    pub corr_payload_bytes: u32,
    pub _pad3: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftTransformDraft>() == 144);

#[cfg(feature = "host-pg")]
/// C-ABI mirror of `SiftTransformPrepared` (`transform_log.h`, 72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTransformPrepared {
    pub active: bool,
    pub _pad0: [u8; 7],
    pub sref: CSiftManifestScopeRef,
    pub new_events: *mut CSiftManifestScopeRef,
    pub nnew_events: c_int,
    pub _pad1: c_int,
    pub old_ext: *mut CSiftExtent,
    pub nold_ext: c_int,
    pub _pad2: c_int,
    pub root_raw: *mut c_void,
    pub root_raw_len: u64,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(core::mem::size_of::<crate::types::CSiftTransformPrepared>() == 72);
