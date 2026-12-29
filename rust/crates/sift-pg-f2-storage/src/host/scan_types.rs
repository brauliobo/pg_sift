use super::*;
pub use sift_pg_col::host::types::CSiftLikeNeedle;
/// Verified C-ABI mirror of `SiftF2Batch` (`col/f2/sink/sink.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CF2Batch {
    pub views: *const crate::f2::storage::abi::structs::CColView,
    pub tid: *const u64,
    pub live: *const u64,
    pub scores: *const f32,
    pub maybe: *const u64,
    pub part: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    pub n: c_int,
    pub batch_flags: u32,
    pub load_leaves: *const c_void,
    pub load_elems: *const c_void,
    pub leaf_zone: *const c_void,
    pub load_ctx: *mut c_void,
}
#[derive(Default, Debug, Copy, Clone)]
pub struct ScanRelationFields {
    pub descriptor: *mut sift_abi::PgTupleDesc,
    pub predicate: *mut c_void,
    pub name: *mut core::ffi::c_char,
    pub options: *mut c_void,
    pub keys: *mut c_void,
    pub oid: u32,
    pub heap_oid: u32,
    pub pages: u32,
    pub visible_pages: u32,
    pub blocks: u64,
    pub kind: i32,
}
/// C-ABI mirror of `SiftPreaggPart` (`src/col/f2/preagg/v2.h`, 13512 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggPart {
    pub _pad0: [u8; 14],
    pub ncubes: u16,
    pub ngranules: u32,
    pub _pad20: [u8; 12],
    pub dist_off: u64,
    pub cube:
        [crate::f2::storage::compact::hybrid::splice::CSiftPreaggCubeDesc; SIFT_PREAGG_MAX_CUBES],
    pub sketches: [[crate::f2::storage::compact::hybrid::splice::CSiftPreaggSketchSpec; 16];
        SIFT_PREAGG_MAX_CUBES],
    pub sec_len: u64,
    pub sec_base: u64,
    pub sec_tag: u16,
    pub _pad13498: [u8; 2],
    pub wire_layout: u32,
    pub _pad13504: [u8; 8],
}
/// C-ABI mirror of `SiftF2GranOffer` (`src/col/f2/part/ffi.h`, 168 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2GranOffer {
    pub rel: *mut sift_abi::HostRel,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub desc: *const CSiftPartDescHead,
    pub schema: *const SiftColSchema,
    pub g: u32,
    pub gd: *const crate::f2::storage::abi::base::CGranuleDesc,
    pub dead: *const c_void,
    pub snap: *mut sift_abi::HostSnap,
    pub preds: *const crate::f2::storage::l0::zone_verdict::SiftColPred,
    pub psets: *mut c_void,
    pub npreds: c_int,
    pub decided: *const bool,
    pub zones: *const *const crate::f2::storage::abi::SiftZone,
    pub exceptions: *const bool,
    pub pend_hit: bool,
    pub patch: *const c_void,
    pub patch_attno: *const i16,
    pub px: *const sift_abi::HostPendingIndex,
    pub vis: u32,
    pub phys: *const i16,
    pub rows_pass: bool,
}
sift_pg_base::from_zeros!(CSiftF2GranOffer);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPartDescHead {
    pub part_gen: u64,
    pub level: u8,
    pub ext_flags: u8,
    pub _pad: [u8; 46],
    pub nrows: u64,
}
/// C-ABI mirror of `SiftPreaggQual` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPreaggQual {
    pub kind: u32,
    pub pred: crate::f2::storage::l0::zone_verdict::SiftColPred,
    pub val: sift_pg_core::sys::root::col::abi::SiftColValue,
    pub vals: *mut sift_pg_core::sys::root::col::abi::SiftColValue,
    pub r#type: u32,
    pub attno: c_int,
    pub is_jint: bool,
    pub leaf_id: c_int,
    pub kids: *mut CSiftPreaggQual,
    pub nkids: c_int,
    pub may_raise: bool,
    pub safe_allow_inf: bool,
    pub safe_lo: i64,
    pub safe_hi: i64,
}
sift_pg_base::from_zeros!(CSiftPreaggQual);
/// C-ABI mirror of `SiftF2KeyRange` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KeyRange {
    pub lo: [u8; SIFT_BOUND_BYTES],
    pub hi: [u8; SIFT_BOUND_BYTES],
    pub has_lo: bool,
    pub has_hi: bool,
    pub null_only: bool,
    pub ilo: i64,
    pub ihi: i64,
}
sift_pg_base::from_zeros!(CSiftF2KeyRange);
/// C-ABI mirror of `SiftF2KeySet` prefix (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2KeySetPrefix {
    pub n: c_int,
    pub range: [CSiftF2KeyRange; SIFT_F2_MAX_RANGES],
    pub tail: CSiftF2KeySetTail,
    pub n_in_vals: u32,
}
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftF2KeySetTail {
    pub in_vals: *const i64,
    pub overflow: *const CSiftF2KeyRange,
}
/// C-ABI mirror of `SiftF2ElemStream` (`ext.h`, 520 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ElemStream {
    pub layout: sift_abi::ffi::CSiftArrayLayout,
    pub n_elems: u32,
    pub elem_lo: u32,
    pub elem_hi: u32,
    pub child_data: [*const c_void; SIFT_F2_PULL_MAX_CHILD],
    pub child_valid: [*const u64; SIFT_F2_PULL_MAX_CHILD],
    pub child_type: [u32; SIFT_F2_PULL_MAX_CHILD],
    pub child_dict: [*const sift_pg_base::abi::sift_types::SiftGranuleDict; SIFT_F2_PULL_MAX_CHILD],
    pub poison: *const u64,
    pub doc_valid: *const u64,
    pub gcx_gen: u64,
}
sift_pg_base::from_zeros!(CSiftF2ElemStream);
/// C-ABI mirror of `SiftF2PullGroup` (`ext.h`, 272 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullGroup {
    pub leaf: c_int,
    pub image: u32,
    pub absent_empty: bool,
    pub nchild: c_int,
    pub child: [CSiftF2PullCol; SIFT_F2_PULL_MAX_CHILD],
}
sift_pg_base::from_zeros!(CSiftF2PullGroup);
/// C-ABI mirror of `SiftAuxPart` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAuxPart {
    pub ngranules: u32,
    pub ncols: u16,
    pub dir: *const c_void,
    pub km_spec: *const c_void,
    pub dict_n: *const u32,
    pub nderived: u16,
    pub derived_n: [u32; 2],
    pub compact_vers: bool,
}
/// C-ABI mirror of `SiftAuxSchema` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftAuxSchema {
    pub ncols: c_int,
    pub nsort: c_int,
    pub sort_cols: [u16; 8],
    pub sort_flags: [u8; 8],
    pub ids: *const c_void,
}
sift_pg_base::from_zeros!(CSiftAuxSchema);
/// C-ABI mirror of `SiftF2ExtBatch` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ExtBatch {
    pub n: u16,
    pub col: *const CSiftVec,
    pub masks: *const CSiftVexprMaskIn,
    pub tid: *const u64,
    pub live: *const u64,
    pub elem: *const c_void,
    pub visible: bool,
    pub part: *const sift_pg_base::abi::sift_types::CSiftPartDesc,
    pub granule: u32,
}
/// C-ABI mirror of `SiftF2PullCol` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullCol {
    pub leaf: c_int,
    pub vec_type: u32,
    pub scale: i16,
    pub kind: bool,
    pub null_raises: bool,
    pub jtype: bool,
    pub jbase: u8,
    pub int_bits: u8,
    pub nan: bool,
}
sift_pg_base::from_zeros!(CSiftF2PullCol);
/// C-ABI mirror of `SiftF2PullMask` (`src/col/f2/part/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2PullMask {
    pub leaf: c_int,
}
/// C-ABI mirror of `SiftStoreTimeWindow` (`src/col/f2/scan/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStoreTimeWindow {
    pub r#use: bool,
    pub lo: i64,
    pub hi: i64,
}
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::CSiftF2F2Bound as CSiftF2Bound;
#[cfg(feature = "host-pg")]
pub use sift_pg_table::types::{CSiftPredSet, SiftIinSet};
