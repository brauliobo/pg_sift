use crate::f2::storage::abi::base::{
    CColDef, CColPred, CGranuleDesc, CSecDirEntry, CVariantExcSummary,
};
use crate::f2::storage::abi::granule::CZone;
use crate::f2::storage::abi::structs::{CSiftKeyPlan, CSiftPart};
use crate::f2::storage::part::prune::{CF2KeySet, CF2Spans, CF2TimeWin};
use crate::host::CSiftF2PullGroup;
use crate::host::{CSiftF2PullCol, CSiftF2PullMask};
use core::ffi::{c_char, c_int, c_void};
/// C-ABI mirror of `SiftF2PullSpec` (`src/col/f2/part/ffi.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullSpec {
    pub ncols: c_int,
    pub _pad4: [u8; 4],
    pub col: *mut CSiftF2PullCol,
    pub nmasks: c_int,
    pub _pad20: [u8; 4],
    pub mask: *mut CSiftF2PullMask,
    pub ngroups: c_int,
    pub _pad36: [u8; 4],
    pub group: *mut CSiftF2PullGroup,
    pub npred: c_int,
    pub _pad52: [u8; 4],
    pub pred: *const CColPred,
    pub nzones: c_int,
    pub _pad68: [u8; 4],
    pub zones: *const CSiftColPrune,
    pub nelem_pred: c_int,
    pub _pad84: [u8; 4],
    pub elem_pred: *const CColPred,
    pub gran_sink: Option<
        unsafe extern "C" fn(*mut c_void, *const sift_abi::handles::SiftF2GranOffer) -> bool,
    >,
    pub gran_flush: Option<unsafe extern "C" fn(*mut c_void)>,
    pub gran_arg: *mut c_void,
    pub gran_bail: *const bool,
    pub router: *const c_void,
    pub skip_gens: *const u64,
    pub nskip_gens: c_int,
    pub _pad148: [u8; 4],
    pub plan: *const c_void,
    pub skip_slabs: bool,
    pub _pad161: [u8; 7],
}
sift_pg_base::from_zeros!(CSiftF2PullSpec);
const _: () = assert!(core::mem::size_of::<CSiftF2PullSpec>() == 168);
/// C-ABI mirror of `SiftF2PullStats` (`src/col/f2/part/ffi.h`, 224 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullStats {
    pub partitions_skipped: i64,
    pub parts_skipped: i64,
    pub granules_key_skipped: i64,
    pub granules_router_skipped: i64,
    pub cache: [u64; 8],
    pub granules_zone_skipped: i64,
    pub granules_dict_skipped: i64,
    pub granules_bloom_skipped: i64,
    pub granules_skip_skipped: i64,
    pub granules_elem_skipped: i64,
    pub granules_elem_dict_skipped: i64,
    pub granules_elem_elided: i64,
    pub granules_read: i64,
    pub child_chunks: i64,
    pub child_streams_skipped: i64,
    pub child_dict_granules: i64,
    pub child_dict_sparse: i64,
    pub child_str_granules: i64,
    pub dirty_rows: i64,
    pub aio_batches: i64,
    pub aio_blocks: i64,
}
/// C-ABI mirror of `SiftCfiltPred` (`src/col/granule/filter.h`, 192 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCfiltPred {
    pub def: *const CColDef,
    pub pred: *const CColPred,
    pub nulltest: bool,
    pub key_exists: bool,
    pub numeric: bool,
    pub _pad19: [u8; 5],
    pub ct: [u64; 18],
    pub str: bool,
    pub utf8_ic: bool,
    pub _pad170: [u8; 6],
    pub part: *mut sift_pg_col::host::types::CSiftPart,
    pub fsst_part: *mut c_void,
}
const _: () = assert!(core::mem::size_of::<CSiftCfiltPred>() == 192);
/// C-ABI mirror of `SiftDaymask` (`src/col/f2/ffi.h`, 32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftDaymask {
    pub grans: *const c_void,
    pub payload: *const u8,
    pub ngranules: u32,
    pub payload_len: u32,
    pub col: u16,
    pub is_usec: bool,
    pub _pad0: [u8; 5],
}
pub use sift_abi::ffi::CSiftArrayLayout;
/// C-ABI mirror of `SiftColPrune` (`src/col/api/source.h`, 104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftColPrune {
    pub preds: *const CColPred,
    pub npreds: c_int,
    pub any: bool,
    pub _pad0: [u8; 3],
    pub nkids: c_int,
    pub _pad1: u32,
    pub kids: *const CSiftColPrune,
    pub range_head: c_int,
    pub range_type: u32,
    pub sip: *const c_void,
    pub set: *const i64,
    pub nset: u32,
    pub key_col: c_int,
    pub sip_stats: *mut c_void,
    pub has_safe_guard: bool,
    pub safe_allow_inf: bool,
    pub _pad2: [u8; 2],
    pub safe_type: u32,
    pub safe_col: c_int,
    pub _pad3: u32,
    pub safe_lo: i64,
    pub safe_hi: i64,
}
sift_pg_base::from_zeros!(CSiftColPrune);
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftLazyGranule {
    pub part: *const CSiftPart,
    pub gd: CGranuleDesc,
    pub rec: *mut c_char,
    pub loaded: *mut bool,
    pub base: u64,
    pub prefix_len: u32,
    pub nchunks: u32,
}
sift_pg_base::from_zeros!(CSiftLazyGranule);
/// C-ABI mirror of `SiftF2PullPrune` (`src/col/f2/ffi.h`, 3616 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullPrune {
    pub index: *mut sift_abi::HostRel,
    pub npred: c_int,
    pub _pad0: u32,
    pub pred: *const CColPred,
    pub nzone_tests: c_int,
    pub _pad1: u32,
    pub zone_tests: *const CSiftColPrune,
    pub nelem: c_int,
    pub _pad2: u32,
    pub elem: *const CColPred,
    pub possible: bool,
    pub _pad3: [u8; 7],
    pub router: *const c_void,
    pub cf: *mut CSiftCfiltPred,
    pub cf_ok: *mut bool,
    pub psets: *mut c_void,
    pub keys: CF2KeySet,
    pub plan: CSiftKeyPlan,
    pub win: CF2TimeWin,
    pub part: *const CSiftPart,
    pub zs: *const CSecDirEntry,
    pub dir: *const CGranuleDesc,
    pub nspans: c_int,
    pub span: c_int,
    pub next: u32,
    pub _pad4: u32,
    pub spans: CF2Spans,
    pub end: u32,
    pub _pad5: u32,
    pub zones: *mut *mut CZone,
    pub zone_by_leaf: *mut *mut CZone,
    pub part_cf: *mut CSiftCfiltPred,
    pub skip: *mut c_void,
    pub sq: *mut *mut c_void,
    pub elem_dict_none: *mut bool,
    pub exc: *const CVariantExcSummary,
    pub nexc: c_int,
    pub _pad6: u32,
    pub patch: *const CVariantExcSummary,
    pub npatch: c_int,
    pub _pad7: u32,
    pub daymask: *const CSiftDaymask,
    pub dm_use: bool,
    pub _pad8: [u8; 7],
    pub dm_lo: i64,
    pub dm_hi: i64,
}
const _: () = assert!(core::mem::size_of::<CSiftF2PullSpec>() == 168);
const _: () = assert!(core::mem::size_of::<CSiftF2PullStats>() == 224);
const _: () = assert!(core::mem::size_of::<CSiftCfiltPred>() == 192);
const _: () = assert!(core::mem::size_of::<CSiftDaymask>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftArrayLayout>() == 32);
const _: () = assert!(core::mem::size_of::<CSiftColPrune>() == 104);
const _: () = assert!(core::mem::size_of::<CSiftLazyGranule>() == 104);
const _: () = assert!(core::mem::size_of::<CSiftF2PullPrune>() == 3616);
sift_pg_base::from_zeros!(CSiftF2PullPrune);
