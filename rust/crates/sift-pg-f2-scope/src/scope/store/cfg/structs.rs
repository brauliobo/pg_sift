//! Exact C ABI struct mirrors and thin leaf externs for Wave 3A
//! (`cfg_rt.rs`, `mm_rt.rs`, `maps_rt.rs`).

pub(crate) use crate::scope::store::pg::sift_pg_bad_opt_err;
pub(crate) use crate::scope::store::pg::sift_pg_build_set_list_cube;
pub(crate) use crate::scope::store::pg::sift_pg_col_value_lanes;
pub(crate) use crate::scope::store::pg::sift_pg_decode_cols;
pub(crate) use crate::scope::store::pg::sift_pg_f2_delta_attnum;
pub(crate) use crate::scope::store::pg::sift_pg_granule_f8;
pub(crate) use crate::scope::store::pg::sift_pg_granule_ints;
pub(crate) use crate::scope::store::pg::sift_pg_granule_read_open;
pub(crate) use crate::scope::store::pg::sift_pg_granule_str_codes;
pub(crate) use crate::scope::store::pg::sift_pg_granule_strs;
pub(crate) use crate::scope::store::pg::sift_pg_granule_tags_exact;
pub(crate) use crate::scope::store::pg::sift_pg_list_append_int;
pub(crate) use crate::scope::store::pg::sift_pg_list_append_ptr;
pub(crate) use crate::scope::store::pg::sift_pg_list_has_int;
pub(crate) use crate::scope::store::pg::sift_pg_list_has_str;
pub(crate) use crate::scope::store::pg::sift_pg_list_len;
pub(crate) use crate::scope::store::pg::sift_pg_list_meas_slots;
pub(crate) use crate::scope::store::pg::sift_pg_list_nth_int;
pub(crate) use crate::scope::store::pg::sift_pg_list_nth_ptr;
pub(crate) use crate::scope::store::pg::sift_pg_mm_match_list;
pub(crate) use crate::scope::store::pg::sift_pg_mm_sort_begin;
pub(crate) use crate::scope::store::pg::sift_pg_mm_sort_finish_all;
pub(crate) use crate::scope::store::pg::sift_pg_mm_sort_put_rec;
pub(crate) use crate::scope::store::pg::sift_pg_part_dict_load;
pub(crate) use crate::scope::store::pg::sift_pg_preagg_part_open;
pub(crate) use crate::scope::store::pg::sift_pg_pred_filter;
pub(crate) use crate::scope::store::pg::sift_pg_pred_init;
pub(crate) use crate::scope::store::pg::sift_pg_pred_slab;
pub(crate) use crate::scope::store::pg::sift_pg_pred_want;
pub(crate) use crate::scope::store::pg::sift_pg_pull_var_attnos;
pub(crate) use crate::scope::store::pg::sift_pg_rel_indkey_find;
pub(crate) use crate::scope::store::pg::sift_pg_rel_is_index;
pub(crate) use crate::scope::store::pg::sift_pg_rowbuf_is_group;
pub(crate) use crate::scope::store::pg::sift_pg_scope_spec_at;
pub(crate) use crate::scope::store::pg::sift_pg_slot_leaf_exact;
pub(crate) use crate::scope::store::pg::sift_pg_slot_phys_direct;
pub(crate) use crate::scope::store::pg::sift_pg_split_ident;
pub(crate) use crate::scope::store::pg::sift_pg_store_is_table;
pub(crate) use crate::scope::store::pg::sift_pg_unsupported_member_err;
pub(crate) use crate::scope::store::pg::sift_pg_utf8_valid;
pub(crate) use crate::scope::store::pg::sift_pg_view_open_project;
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};

use sift_abi::ffi::CSiftGranuleDesc;

use crate::scope::store::structs::CScopeCfg;

pub(crate) use crate::shared::CColDef;

pub(crate) use crate::f2::preagg::api::abi::CColSchema;

/// Exact C ABI mirror of `SiftColRel` prefix up to `scope_leaf` (188 bytes).
#[repr(C)]
pub(crate) struct CColRelScope {
    pub _pad0: [u8; 168],
    pub nscope: i32,
    pub scope_leaf: [i32; 4],
}

pub(crate) use sift_pg_f2_storage::host::CF2Store;

pub(crate) use crate::f2::scope::store::structs::CScopeKeyDecl;

/// Exact C ABI mirror of `SiftScopeOptions` (56 bytes).
pub(crate) use crate::f2::scope::store::abi::CScopeOptions;

/// Exact C ABI mirror of `SiftScopeMeasureOption` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub(crate) struct CScopeMeasureOption {
    pub leaf: i32,
    pub has_bins: bool,
    pub _pad: [u8; 3],
    pub cut: [f64; 2],
}

pub(crate) use sift_pg_f2_storage::host::CScopeMapMeasures;

/// Exact C ABI mirror of `SiftRowBuf` (272 bytes).
pub(crate) use crate::shared::CRowBuf;

/// Exact C ABI mirror of `SiftP1ScopeCol` (312 bytes).
pub(crate) use crate::shared::CP1ScopeCol;

/// Exact C ABI mirror of `SiftBuildSharedCodecs` (13616 bytes).
pub(crate) use crate::shared::CBuildSharedCodecs;

/// Exact C ABI mirror of `SiftPartDict` (40 bytes).
pub(crate) use crate::shared::CPartDict;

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
pub(crate) struct CPreaggCubesPrefix {
    pub _pad0: [u8; 8],
    pub hdr_pad: [u8; 32],
    pub cube: [CPreaggCubeDesc; 48],
}

/// Exact C ABI mirror of `SiftChunkRef` (16 bytes).
pub(crate) use crate::abi::sift_types::SiftChunkRef as CChunkRef;

/// Exact C ABI mirror of `SiftGranuleHeader` (16 bytes, flexible `chunks[]` follows).

/// Exact C ABI mirror of `SiftGranuleView` (64 bytes).
pub(crate) use crate::shared::CGranuleView;

/// Exact C ABI mirror of `SiftF2sGranView` (168 bytes).
#[repr(C)]
pub(crate) struct CF2sGranView {
    pub _pad0: [u8; 24],
    pub gd: CSiftGranuleDesc,
    pub v: CGranuleView,
    pub _pad1: [u8; 16],
}

pub(crate) use sift_pg_f2_storage::host::CScopeDimDesc;

pub(crate) use sift_pg_f2_storage::host::CScopeCfgFull;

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
    assert!(size_of::<CScopeKeyDecl>() == 96);
    assert!(offset_of!(CScopeKeyDecl, cols) == 72);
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
    unsafe { crate::scope::store::build_rt::sift_f2s_build_mem(c.cast()) }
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

#[inline]
pub(crate) unsafe fn sift_scope_time_leaf(cols: *const CColDef, ncols: i32) -> i32 {
    unsafe { crate::host::sift_scope_time_leaf(cols.cast(), ncols) }
}

#[inline]
pub(crate) unsafe fn sift_f2_def_map_key(d: *const CColDef) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_f2_def_map_key(d.cast()) }
}

#[inline]
pub(crate) fn base_measures_of(cfg: &CScopeCfgFull) -> i32 {
    let mn = if cfg.map_meas.is_null() {
        0
    } else {
        i32::from(unsafe { (*cfg.map_meas).n })
    };
    let ln = unsafe { sift_pg_list_meas_slots(cfg.list_meas) } as i32;
    i32::from(cfg.shape.nmeas) - mn - ln
}
