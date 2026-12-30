pub(crate) use crate::f2::preagg::api::abi::CColSchema;
pub(crate) use crate::scope::store::pg::{
    sift_pg_bad_opt_err, sift_pg_build_set_list_cube, sift_pg_col_value_lanes, sift_pg_decode_cols,
    sift_pg_f2_delta_attnum, sift_pg_granule_f8, sift_pg_granule_ints, sift_pg_granule_read_open,
    sift_pg_granule_str_codes, sift_pg_granule_strs, sift_pg_granule_tags_exact,
    sift_pg_list_append_int, sift_pg_list_append_ptr, sift_pg_list_has_int, sift_pg_list_has_str,
    sift_pg_list_len, sift_pg_list_meas_slots, sift_pg_mm_match_list, sift_pg_mm_sort_begin,
    sift_pg_mm_sort_finish_all, sift_pg_mm_sort_put_rec, sift_pg_part_dict_load,
    sift_pg_preagg_part_open, sift_pg_pred_filter, sift_pg_pred_init, sift_pg_pred_slab,
    sift_pg_pred_want, sift_pg_pull_var_attnos, sift_pg_rel_indkey_find, sift_pg_rel_is_index,
    sift_pg_rowbuf_is_group, sift_pg_scope_spec_at, sift_pg_slot_leaf_exact,
    sift_pg_slot_phys_direct, sift_pg_split_ident, sift_pg_store_is_table,
    sift_pg_unsupported_member_err, sift_pg_utf8_valid, sift_pg_view_open_project,
};
use crate::scope::store::structs::CScopeCfg;
pub(crate) use crate::shared::CColDef;
use core::mem::{offset_of, size_of};
use sift_abi::ffi::CSiftGranuleDesc;
pub(crate) use sift_f2_scope_store::store_cfg_structs_records::{CColRelScope, CPreaggCubesPrefix, CScopeMeasureOption};
/// Exact C ABI mirror of `SiftScopeOptions` (56 bytes).
pub(crate) use crate::f2::scope::store::abi::CScopeOptions;
pub(crate) use crate::f2::scope::store::structs::CScopeKeyDecl;
pub(crate) use sift_pg_f2_storage::host::CF2Store;
/// Exact C ABI mirror of `SiftBuildSharedCodecs` (13616 bytes).
pub(crate) use crate::shared::CBuildSharedCodecs;
/// Exact C ABI mirror of `SiftP1ScopeCol` (312 bytes).
pub(crate) use crate::shared::CP1ScopeCol;
/// Exact C ABI mirror of `SiftPartDict` (40 bytes).
pub(crate) use crate::shared::CPartDict;
/// Exact C ABI mirror of `SiftRowBuf` (272 bytes).
pub(crate) use crate::shared::CRowBuf;
pub(crate) use sift_pg_f2_storage::host::CScopeMapMeasures;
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
sift_pg_base::from_zeros!(CF2sGranView);
pub(crate) use sift_pg_f2_storage::host::{CScopeCfgFull, CScopeDimDesc};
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
pub(crate) use sift_f2_def_map_key as sift_pg_def_map_key;
pub(crate) use sift_scope_time_leaf as sift_pg_scope_time_leaf;
#[inline]
pub(crate) unsafe fn sift_scope_time_leaf(cols: *const CColDef, ncols: i32) -> i32 {
    unsafe { crate::host::sift_scope_time_leaf(cols.cast(), ncols) }
}
#[inline]
pub(crate) unsafe fn sift_f2_def_map_key(d: *const CColDef) -> bool {
    unsafe { crate::host::sift_f2_def_map_key(d.cast()) }
}
#[inline]
pub(crate) fn base_measures_of(cfg: &CScopeCfgFull) -> i32 {
    unsafe {
        let mn = if cfg.map_meas.is_null() {
            0
        } else {
            i32::from((*cfg.map_meas).n)
        };
        let ln = sift_pg_list_meas_slots(cfg.list_meas) as i32;
        i32::from(cfg.shape.nmeas) - mn - ln
    }
}
