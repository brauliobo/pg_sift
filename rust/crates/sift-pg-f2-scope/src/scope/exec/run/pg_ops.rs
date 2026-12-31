use super::abi::{CSiftScopeStorage, SpecView, to_f2b_span};
use crate::f2::scope::common::Datum;
use crate::scope::exec::run::pg::{
    base_type, btree_cursor_close, btree_cursor_eval, btree_cursor_matches, btree_cursor_open, btree_cursor_probe,
    close_relation, constant_fields, index_store_pointer, open_relation, relation_identity, scan_column_type,
    slot_step, spine_next_group, star_dimension_pointer, storage_read_step, store_result_row,
};
use crate::scope::leaf::call_host_init;
use crate::scope::store::open::{OpenRequest, OpenScope, ScopeRead};
use crate::shared::CScopeSpec;
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostRel, HostSnap, PgCustomScanState};
use sift_f2_agg::scope::exec_ext::ScopeSpanC;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;

#[inline]
pub unsafe fn rel_open(oid: u32, is_table: bool, try_open: bool) -> Result<*mut HostRel, SiftError> {
    unsafe { open_relation(oid, is_table, try_open) }.map(|p| p.cast())
}

#[inline]
pub unsafe fn rel_close(rel: *mut HostRel, is_table: bool, unlock: bool) {
    if !rel.is_null() {
        unsafe { close_relation(is_table, unlock, rel) };
    }
}

#[inline]
pub unsafe fn rel_info(rel: *mut HostRel) -> (bool, u32) {
    let (oid_d, is_tbl) = unsafe { relation_identity(rel) };
    (is_tbl != 0, oid_d as u32)
}

#[inline]
pub unsafe fn deconstruct_array_raw(arr: Datum) -> Result<(u32, *mut Datum, *mut bool, usize), SiftError> {
    let array = call_host_init(
        sift_pg_f2_storage::storage::leaf::primitives::DatumGetArrayTypeP { value0: arr as u64, ..Default::default() },
        |r, err| unsafe { r.call(err) },
    )?;
    Ok((array.oid0, array.arg0.cast(), array.arg1.cast(), array.index0 as usize))
}

#[inline]
pub unsafe fn plan_arm_att_typid(arm_desc: *mut u8, att: i32) -> Result<u32, SiftError> {
    if arm_desc.is_null() || att < 1 {
        return Ok(0);
    }
    let attr = call_host_init(
        sift_pg_f2_storage::storage::leaf::primitives::TupleDescAttr::new(9, att, arm_desc.cast()),
        |r, err| unsafe { r.call(err) },
    )?;
    Ok(attr.oid0)
}

#[inline]
pub unsafe fn scan_col_typid(st_ptr: *mut PgCustomScanState, col: i32) -> u32 {
    unsafe { scan_column_type(st_ptr, col) }
}

#[inline]
pub unsafe fn push_row_raw(st_ptr: *mut PgCustomScanState, v: &mut [Datum], n: &mut [bool]) -> Result<(), SiftError> {
    unsafe { store_result_row(st_ptr, v.as_mut_ptr(), n.as_mut_ptr()) }
}

#[inline]
pub unsafe fn btree_open(
    oid: u32,
    is_table: bool,
    snap: *mut HostSnap,
    rel: *mut HostRel,
) -> Result<(*mut u8, u32, bool), SiftError> {
    unsafe { btree_cursor_open(oid, is_table, snap, rel.cast()) }
}

#[inline]
pub unsafe fn btree_eq_col(cd: Datum, slot: *mut u8, att: i32) -> Result<bool, SiftError> {
    unsafe { btree_cursor_matches(cd, slot, (att as isize as *mut c_void).cast()) }
}

#[inline]
pub unsafe fn btree_probe(bctx: &mut *mut u8, kdat: Datum) -> Result<(*mut u8, bool), SiftError> {
    unsafe { btree_cursor_probe(bctx, kdat) }
}

#[inline]
pub unsafe fn btree_eval(
    bctx: &mut *mut u8,
    use_slot: bool,
    ec: *mut u8,
    es: *mut u8,
) -> Result<(Datum, bool), SiftError> {
    unsafe { btree_cursor_eval(bctx, use_slot, ec, es) }
}

#[inline]
pub unsafe fn btree_close(bctx: &mut *mut u8) {
    if !bctx.is_null() {
        unsafe { btree_cursor_close(bctx) };
    }
}

#[inline]
pub unsafe fn two_slot_op(slot: *mut sift_abi::HostSlot, i0: i32, i1: i32, k0: i64) -> Result<(), SiftError> {
    unsafe { slot_step(slot.cast(), i0, i1, k0) }
}

#[inline]
pub unsafe fn two_store_of(index: *mut HostRel) -> Result<*mut u8, SiftError> {
    unsafe { index_store_pointer(index.cast()) }
}

#[inline]
pub unsafe fn two_star_dim(star: *mut u8, d: i32) -> Result<*mut u8, SiftError> {
    unsafe { star_dimension_pointer(star, d) }
}

#[inline]
pub unsafe fn two_spine_next(spine_hash: *mut u8) -> Result<*mut u8, SiftError> {
    unsafe { spine_next_group(spine_hash, ptr::null_mut(), 1) }
}

#[inline]
pub fn two_base_type_ex(oid: u32, elem_mode: i32) -> Result<u32, SiftError> {
    base_type(oid as i32, elem_mode)
}

#[inline]
pub fn two_base_type(oid: u32) -> Result<u32, SiftError> {
    two_base_type_ex(oid, 0)
}

#[inline]
pub unsafe fn two_cfg_meta_op(cfg: *mut u8, store: *mut u8, meta: *mut u8, subop: i32) -> Result<bool, SiftError> {
    unsafe { storage_read_step(cfg, store, meta, subop, 0) }
}

#[inline]
pub unsafe fn two_const_unpack(expr: *const u8) -> Result<(bool, u32, Datum, bool), SiftError> {
    Ok(unsafe { constant_fields(expr.cast_mut()) })
}

/// Opens the summary of `sp` for `keys`, all of them when none are given; none when it cannot serve the statement.
pub unsafe fn scope_open_summary(
    rel: *mut HostRel,
    sp: &CScopeSpec,
    key_map: *mut CSiftKeyMap,
    snap: *mut HostSnap,
    span: ScopeSpanC,
    keys: &[i64],
) -> Result<Option<OpenScope>, SiftError> {
    unsafe {
        let view = SpecView::new(sp);
        let (info, aggs) = crate::f2::scope::exec::merge::read_scope_agg_items(&view);
        let nmap = if info.map_each { (info.nmap_active.max(1) as usize).min(info.map_slots.len()) } else { 0 };
        let (measures, dim_bins) = sift_f2_agg::scope::merge_lookup::plan_scope_open_measures(
            info.map_each,
            &info.map_slots[..nmap],
            info.nbin_bands,
            info.bin_band_meas,
            info.has_dim_usage,
            &aggs,
        );
        let distinct = view.has_agg_kind(true) || info.by_member || info.has_member_lookup;
        ScopeRead {
            storage: CSiftScopeStorage {
                base: rel,
                summaries: rel,
                summary_gen: sp.summary_gen,
                build: ptr::null_mut(),
                publication_cost: 0,
            },
            ord: sp.ord,
            snap,
            excl_col: sp.excl_col,
            keys,
            key_map,
            maps: sp.map_meas.cast(),
            span: to_f2b_span(span),
            request: OpenRequest {
                live: true,
                distinct,
                complete_maps: sp.map_each,
                dim_bins,
                measures,
                dim_mask: sp.dim_mask,
                nkeys: keys.len() as u32,
                retried: false,
            },
        }
        .open_planned(sp.summary_oid)
    }
}
