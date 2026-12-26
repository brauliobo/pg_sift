//! Exact C ABI struct mirrors and thin leaf externs for Wave 3A
//! (`cfg_rt.rs`, `mm_rt.rs`, `maps_rt.rs`).

pub(crate) use super::pg_host::{
    sift_pg_bad_opt_err, sift_pg_build_set_list_cube, sift_pg_col_value_lanes, sift_pg_decode_cols,
    sift_pg_f2_delta_attnum, sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_read_open,
    sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_granule_tags_exact,
    sift_pg_list_append_int, sift_pg_list_append_ptr, sift_pg_list_has_int, sift_pg_list_has_str,
    sift_pg_list_len, sift_pg_list_meas_slots, sift_pg_list_nth_int, sift_pg_list_nth_ptr,
    sift_pg_mm_match_list, sift_pg_mm_sort_begin, sift_pg_mm_sort_finish_all,
    sift_pg_mm_sort_put_rec, sift_pg_part_dict_load, sift_pg_phase_visit_cfg,
    sift_pg_preagg_part_open, sift_pg_pred_filter, sift_pg_pred_init, sift_pg_pred_slab,
    sift_pg_pred_want, sift_pg_pull_var_attnos, sift_pg_rel_indkey_find, sift_pg_rel_is_index,
    sift_pg_rowbuf_is_group, sift_pg_scope_spec_at, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct, sift_pg_split_ident, sift_pg_store_is_table,
    sift_pg_unsupported_member_err, sift_pg_utf8_valid, sift_pg_view_open_project,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::ffi::{CRelFileLocator, CSiftGranuleDesc};

use super::map_cells::CSiftScopeMapMeasure;
use super::over_core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use super::structs::CScopeCfg;

/// Exact C ABI mirror of `SiftColDef` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub _pad0: [u8; 5],
    pub path: *const c_char,
    pub scale: i8,
    pub lanes: u8,
    pub lane: u8,
    pub _pad2: [u8; 5],
    pub name: *const c_char,
}

/// Exact C ABI mirror of `SiftColSchema` (48 bytes).
#[repr(C)]
pub(crate) struct CColSchema {
    pub _pad0: [u8; 16],
    pub cols: *const CColDef,
    pub _pad1: [u8; 16],
    pub hash: u32,
    pub _pad2: u32,
}

/// Exact C ABI mirror of `SiftF2Store.spec` (`SiftStoreSpec`, 176 bytes).
#[repr(C)]
pub(crate) struct CStoreSpec {
    pub _pad0: [u8; 48],
    pub preagg_decl: *const CPreaggDecl,
    pub _pad1: [u8; 16],
    pub key_leaf: *const bool,
    pub _pad2: [u8; 24],
    pub parent: *const i16,
    pub _pad3: [u8; 64],
}

/// Exact C ABI mirror of `SiftPreaggDecl` (632 bytes).
#[repr(C)]
pub(crate) struct CPreaggDecl {
    pub _pad0: [u8; 308],
    pub nbuckets: i32,
    pub bleaf: [i32; 16],
    pub bcut: [[f64; 2]; 16],
}

/// Exact C ABI mirror of `SiftScopeDecl` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CStoreScopeDecl {
    pub _pad0: u64,
    pub member_leaf: i32,
    pub time_leaf: i32,
}

/// Exact C ABI mirror of `SiftColRel` prefix up to `scope_leaf` (188 bytes).
#[repr(C)]
pub(crate) struct CColRelScope {
    pub _pad0: [u8; 168],
    pub nscope: i32,
    pub scope_leaf: [i32; 4],
}

/// Exact C ABI mirror of `SiftF2Store` (592 bytes).
#[repr(C)]
pub(crate) struct CF2Store {
    pub _pad0: [u8; 136],
    pub schema: *const CColSchema,
    pub _pad1: [u8; 36],
    pub ncols: i32,
    pub natts: i32,
    pub _pad2: [u8; 4],
    pub att_first: *const i32,
    pub _pad3: [u8; 76],
    pub key_cols: [u16; 8],
    pub nkey: i32,
    pub _pad4: [u8; 24],
    pub nscopes: i32,
    pub _pad5: u32,
    pub scopes: *const CStoreScopeDecl,
    pub _pad6: [u8; 72],
    pub spec: CStoreSpec,
    pub host_data: *const c_void,
}

/// Exact C ABI mirror of `SiftScopeSpec` (96 bytes).
#[repr(C)]
pub(crate) struct CScopeSpec {
    pub key_name: *const c_char,
    pub _pad0: [u8; 64],
    pub cols: *const c_void,
    pub _pad1: [u8; 16],
}

/// Exact C ABI mirror of `SiftScopeOptions` (56 bytes).
#[repr(C)]
pub(crate) struct CScopeOptions {
    pub member: i16,
    pub time: i16,
    pub _pad0: u32,
    pub dims: *const c_char,
    pub measures: *const c_char,
    pub topk: i32,
    pub _pad1: u32,
    pub ring_cols: *const c_char,
    pub predicate: *const c_void,
    pub spec: *const CScopeSpec,
}

/// Exact C ABI mirror of `SiftScopeMeasureOption` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeMeasureOption {
    pub leaf: i32,
    pub has_bins: bool,
    pub _pad: [u8; 3],
    pub cut: [f64; 2],
}

/// Exact C ABI mirror of `SiftScopeMapMeasures` (13320 bytes).
#[repr(C)]
pub(crate) struct CScopeMapMeasures {
    pub n: u16,
    pub built_n: u16,
    pub _pad: u32,
    pub entry: [CSiftScopeMapMeasure; SIFT_SCOPE_MEAS_CAP],
    pub slot_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
}

/// Exact C ABI mirror of `SiftRowBuf` (272 bytes).
#[repr(C)]
pub(crate) struct CRowBuf {
    pub ncols: i32,
    pub _pad0: [u8; 12],
    pub n: i32,
    pub _pad1: [u8; 44],
    pub i: *const *const i64,
    pub f: *const *const f64,
    pub s: *const *const *const c_char,
    pub slen: *const *const u32,
    pub isnull: *const *const bool,
    pub tag: *const *const u8,
    pub _pad2: [u8; 56],
    pub estart: *const *const u32,
    pub _pad3: [u8; 96],
}

/// Exact C ABI mirror of `SiftP1ScopeCol` (312 bytes).
#[repr(C)]
pub(crate) struct CP1ScopeCol {
    pub dict_overflow: bool,
    pub has_exc: bool,
    pub _pad0: [u8; 278],
    pub dict_n: u32,
    pub _pad1: u32,
    pub dict_str: *const *const c_char,
    pub dict_len: *const u32,
    pub dict_freq: *const u64,
}

/// Exact C ABI mirror of `SiftBuildSharedCodecs` (13616 bytes).
#[repr(C)]
pub(crate) struct CBuildSharedCodecs {
    pub _pad0: [u8; 8],
    pub ncols: i32,
    pub _pad1: u32,
    pub dicts: *const *const c_void,
    pub _pad2: [u8; 13568],
    pub total_rows: u64,
    pub non_null: *const u64,
    pub scope_cols: *const CP1ScopeCol,
}

/// Exact C ABI mirror of `SiftPartDict` (40 bytes).
#[repr(C)]
pub(crate) struct CPartDict {
    pub _pad0: u32,
    pub n: u32,
    pub off: *const u32,
    pub bytes: *const c_char,
    pub _pad1: [u8; 16],
}

/// Exact C ABI mirror of `SiftPreaggCubeDesc` (152 bytes).
#[repr(C, align(8))]
pub(crate) struct CPreaggCubeDesc {
    pub ndims: u8,
    pub _pad0: [u8; 2],
    pub flags: u8,
    pub _pad1: [u8; 12],
    pub dim_leaf: [i16; 16],
    pub dim_kind: [u8; 16],
    pub _pad2: [u8; 88],
}

/// Exact C ABI mirror of `SiftPreaggPart` header + cubes prefix.
#[repr(C)]
pub(crate) struct CPreaggPartPrefix {
    pub _pad0: [u8; 8],
    pub hdr_pad: [u8; 32],
    pub cube: [CPreaggCubeDesc; 48],
}

/// Exact C ABI mirror of `SiftChunkRef` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CChunkRef {
    pub _pad0: [u8; 8],
    pub enc: u16,
    pub flags: u16,
    pub _pad1: u32,
}

/// Exact C ABI mirror of `SiftGranuleHeader` (16 bytes, flexible `chunks[]` follows).
#[repr(C)]
pub(crate) struct CGranuleHeader {
    pub _pad0: u32,
    pub nrows: u16,
    pub _pad1: [u8; 10],
}

/// Exact C ABI mirror of `SiftGranuleView` (64 bytes).
#[repr(C)]
pub(crate) struct CGranuleView {
    pub _pad0: [u8; 16],
    pub hdr: *const CGranuleHeader,
    pub _pad1: [u8; 40],
}

/// Exact C ABI mirror of `SiftF2sGranView` (168 bytes).
#[repr(C)]
pub(crate) struct CF2sGranView {
    pub _pad0: [u8; 24],
    pub gd: CSiftGranuleDesc,
    pub v: CGranuleView,
    pub _pad1: [u8; 16],
}

/// Exact C ABI mirror of `SiftScopeDimDesc` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Default)]
pub(crate) struct CScopeDimDesc {
    pub leaf: i16,
    pub kind: u8,
    pub nflag_codes: u8,
    pub wide_dict: u32,
    pub flag_codes: [u32; 3],
    pub _pad: u32,
}

/// Exact C ABI full writable mirror of `SiftF2ScopeCfg` (3072 bytes).
#[repr(C)]
pub(crate) struct CScopeCfgFull {
    pub ord: i32,
    pub summary: CRelFileLocator,
    pub owner: *mut c_void,
    pub spec: *const CScopeSpec,
    pub mem: *mut c_void,
    pub member_leaf: i32,
    pub time_leaf: i32,
    pub time_unit: i64,
    pub topk: i32,
    pub _pad0: u32,
    pub dims: *mut c_void,
    pub measure_options: *mut c_void,
    pub buckets: *const CPreaggDecl,
    pub predicate: *const c_void,
    pub explicit_dims: bool,
    pub explicit_measures: bool,
    pub explicit_rings: bool,
    pub store_l0: bool,
    pub _pad1: u32,
    pub shape: crate::f2::cube::abi::SiftScopeShapeC,
    pub nrings: i32,
    pub ring_leaf: [i32; 3],
    pub ring_unit: [i64; 3],
    pub meas_leaf: [i32; SIFT_SCOPE_MEAS_CAP],
    pub path_meas: CSiftMeasMask,
    pub map_meas: *const CScopeMapMeasures,
    pub list_meas: *const c_void,
    pub list_slot_mask: CSiftMeasMask,
    pub dset_filter_meas: i32,
    pub _pad2: u32,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    pub dim_leaf: [i32; 8],
    pub dim_desc: [CScopeDimDesc; 8],
    pub report_progress: bool,
    pub _pad3: [u8; 7],
    pub run: *const c_void,
}

const _: () = {
    assert!(size_of::<CColDef>() == 40);
    assert!(offset_of!(CColDef, path) == 16);
    assert!(offset_of!(CColDef, scale) == 24);
    assert!(offset_of!(CColDef, name) == 32);
    assert!(offset_of!(CColSchema, hash) == 40);
    assert!(size_of::<CF2Store>() == 592);
    assert!(offset_of!(CF2Store, schema) == 136);
    assert!(offset_of!(CF2Store, ncols) == 180);
    assert!(offset_of!(CF2Store, att_first) == 192);
    assert!(offset_of!(CF2Store, key_cols) == 276);
    assert!(offset_of!(CF2Store, nkey) == 292);
    assert!(offset_of!(CF2Store, nscopes) == 320);
    assert!(offset_of!(CF2Store, scopes) == 328);
    assert!(offset_of!(CF2Store, spec) == 408);
    assert!(offset_of!(CF2Store, host_data) == 584);
    assert!(size_of::<CScopeSpec>() == 96);
    assert!(offset_of!(CScopeSpec, cols) == 72);
    assert!(size_of::<CScopeOptions>() == 56);
    assert!(size_of::<CScopeMeasureOption>() == 24);
    assert!(size_of::<CScopeMapMeasures>() == 13320);
    assert!(offset_of!(CScopeMapMeasures, slot_cut) == 11272);
    assert!(size_of::<CRowBuf>() == 272);
    assert!(offset_of!(CRowBuf, estart) == 168);
    assert!(size_of::<CP1ScopeCol>() == 312);
    assert!(offset_of!(CP1ScopeCol, dict_n) == 280);
    assert!(size_of::<CBuildSharedCodecs>() == 13616);
    assert!(offset_of!(CBuildSharedCodecs, total_rows) == 13592);
    assert!(size_of::<CScopeCfgFull>() == 3072);
    assert!(offset_of!(CScopeCfgFull, shape) == 104);
    assert!(offset_of!(CScopeCfgFull, meas_leaf) == 216);
    assert!(offset_of!(CScopeCfgFull, map_meas) == 744);
    assert!(offset_of!(CScopeCfgFull, bin_cut) == 784);
    assert!(offset_of!(CScopeCfgFull, dim_leaf) == 2832);
    assert!(offset_of!(CScopeCfgFull, dim_desc) == 2864);
    assert!(offset_of!(CScopeCfgFull, report_progress) == 3056);
    assert!(size_of::<CF2sGranView>() == 168);
    assert!(offset_of!(CF2sGranView, v) == 88);
    assert!(size_of::<CScopeCfg>() == 3072);
};

#[inline]
pub(crate) unsafe fn sift_pg_build_mem(c: *const c_void) -> u64 {
    unsafe { super::build_rt::sift_f2s_build_mem(c.cast()) }
}

#[inline]
pub(crate) unsafe fn sift_pg_preagg_bucket_check(
    d: *const CColDef,
    nm: *const c_char,
    cut: *const f64,
) -> *const c_char {
    unsafe { crate::f2::preagg::decl::sift_preagg_bucket_check(d.cast(), nm, cut) }
}

pub(crate) use sift_f2_def_map_key as sift_pg_def_map_key;
pub(crate) use sift_scope_time_leaf as sift_pg_scope_time_leaf;

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_scope_time_leaf(cols: *const CColDef, ncols: i32) -> i32 {
    unsafe { crate::col::scope::tramps::sift_scope_time_leaf(cols.cast(), ncols) }
}

#[allow(dead_code)]
#[inline]
pub(crate) unsafe fn sift_f2_def_map_key(d: *const CColDef) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2d_storage_ffi::f2_root_rel_ffi::rel::sift_f2_def_map_key(d.cast()) }
}

#[inline]
pub(crate) unsafe fn base_measures_of(cfg: &CScopeCfgFull) -> i32 {
    let mn = if cfg.map_meas.is_null() {
        0
    } else {
        i32::from(unsafe { (*cfg.map_meas).n })
    };
    let ln = unsafe { sift_pg_list_meas_slots(cfg.list_meas) } as i32;
    i32::from(cfg.shape.nmeas) - mn - ln
}
