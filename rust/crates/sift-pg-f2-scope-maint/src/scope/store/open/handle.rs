//! The entries other modules open, read and close a scope with.
use super::super::pg::{
    pg_try_copy, sift_pg_w4_index_close_nolock, sift_pg_w4_rel_close_nolock, sift_pg_w4_table_close_nolock,
    sift_pg_w4_try_index_open, sift_pg_w4_xs_fallback,
};
use super::super::types::sift_pg_horizon_vac_end;
use super::layout::sift_f2_scope_keymap;
use super::{CSiftScopeStorage, ScopeHandle, ScopeRead};
use crate::f2::cube::abi::{SiftScopeNeedMaskC, SiftScopePairMapC};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_ensure_topk};
use crate::scope::store::caches::CSiftScopeSpan;
use core::ptr;
use sift_abi::pg::INVALID_OID;
use sift_abi::{HostRel, HostSnap, PgList};
use sift_f2_cube::SiftMeasMask as MeasMask;
use sift_f2_scope_store::scope_open::OpenRequest;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
impl ScopeHandle {
    pub(super) unsafe fn close_reader(&mut self) -> Result<(), SiftError> {
        unsafe {
            let pairs = self.entity.arg.as_ref().map_or(ptr::null_mut(), |p| p.pm);
            let pairs = pairs.cast::<SiftScopePairMapC>();
            let freed = match pairs.as_ref() {
                Some(map) if !map.probe.is_null() => sift_rs_f2a_spm_free(pairs),
                _ => Ok(()),
            };
            pg_try_copy(|| sift_scope_meta_close(&mut self.meta))?;
            freed
        }
    }
    unsafe fn close(&mut self) -> Result<(), SiftError> {
        unsafe {
            self.close_reader()?;
            let (heap, rel, summary) = (self.heap, self.rel, self.summary.cast::<HostRel>());
            if !summary.is_null() {
                sift_pg_horizon_vac_end(summary);
                sift_pg_horizon_vac_end(rel);
                sift_pg_w4_rel_close_nolock(summary);
            }
            pg_mcxt_delete(self.cx);
            if heap != rel {
                sift_pg_w4_table_close_nolock(heap);
            }
            Ok(())
        }
    }
}
pub unsafe extern "C" fn sift_f2_scope_need(sc: *const ScopeHandle) -> SiftScopeNeedMaskC {
    unsafe { (*(*sc).entity.arg).need }
}
pub unsafe extern "C" fn sift_f2_scope_close(sc: *mut ScopeHandle) {
    unsafe { crate::pg_result((*sc).rel, || (*sc).close()) };
}
pub unsafe extern "C" fn sift_f2_scope_rings(sc: *mut ScopeHandle) -> bool {
    unsafe { sift_scope_meta_ensure_topk(&raw mut (*sc).meta) }
}
pub unsafe extern "C" fn sift_f2_scope_ring_of(sc: *const ScopeHandle, col: i32) -> i32 {
    let sc = unsafe { &*sc };
    let rings = sc.ring_col.iter().take(sc.nrings.max(0) as usize);
    rings.enumerate().find(|(_, ring)| **ring == col).map_or(-1, |(q, _)| q as i32)
}
/// Opens the summary stored in the index or table itself, whatever the statement could read.
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2_scope_open(
    rel: *mut HostRel,
    ord: i32,
    snap: *mut HostSnap,
    excl_col: i32,
) -> *mut ScopeHandle {
    let storage = CSiftScopeStorage::new(rel.cast(), rel.cast());
    let read = ScopeRead {
        storage: &storage,
        ord,
        snap,
        excl_col,
        keys: ptr::null(),
        key_map: ptr::null_mut(),
        maps: ptr::null(),
        span: CSiftScopeSpan { lo: 0, hi: 0, all: true, hi_open: false, pad: [0; 6] },
        request: OpenRequest {
            live: false,
            distinct: false,
            complete_maps: false,
            dim_bins: true,
            measures: MeasMask::ZERO,
            dim_mask: u32::MAX,
            nkeys: 0,
            retried: false,
        },
    };
    unsafe { crate::pg_result_val(rel, || read.open()) }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scope_open_storage(
    storage: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut HostSnap,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    key_map: *mut CSiftKeyMap,
    measures: MeasMask,
    dim_mask: u32,
    maps: *const PgList,
    span: CSiftScopeSpan,
    distinct: bool,
    complete_maps: bool,
    dim_bins: bool,
) -> *mut ScopeHandle {
    unsafe {
        let request =
            OpenRequest { live: true, distinct, complete_maps, dim_bins, measures, dim_mask, nkeys, retried: false };
        let (storage, maps) = (&*storage, maps.cast());
        let read = ScopeRead { storage, ord, snap, excl_col, keys, key_map, maps, span, request };
        crate::pg_result_val(storage.base.cast(), || read.open_live())
    }
}
/// The relation of summary `oid`, `rel` itself without one; null when it was dropped.
unsafe fn open_summary(rel: *mut HostRel, oid: u32) -> *mut HostRel {
    let mut summary = rel;
    if oid != INVALID_OID {
        unsafe { crate::pg_result(rel, || sift_pg_w4_try_index_open(oid, &mut summary)) };
    }
    summary
}
pub unsafe extern "C" fn sift_f2_scope_plan_keymap(rel: *mut HostRel, summary_oid: u32, ord: i32) -> *mut CSiftKeyMap {
    unsafe {
        let summary = open_summary(rel, summary_oid);
        if summary.is_null() {
            return ptr::null_mut();
        }
        let key_map = sift_f2_scope_keymap(summary, ord);
        if summary != rel {
            sift_pg_w4_index_close_nolock(summary);
        }
        key_map
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scope_open_plan(
    rel: *mut HostRel,
    summary_oid: u32,
    summary_gen: u64,
    ord: i32,
    snap: *mut HostSnap,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    key_map: *mut CSiftKeyMap,
    measures: MeasMask,
    dim_mask: u32,
    maps: *const PgList,
    span: CSiftScopeSpan,
    distinct: bool,
    complete_maps: bool,
    dim_bins: bool,
) -> *mut ScopeHandle {
    unsafe {
        let summary = open_summary(rel, summary_oid);
        if summary.is_null() {
            sift_pg_w4_xs_fallback(c"summary index is missing".as_ptr());
            return ptr::null_mut();
        }
        let mut storage = CSiftScopeStorage::new(rel.cast(), summary.cast());
        storage.summary_gen = summary_gen;
        let sc = sift_f2_scope_open_storage(
            &storage,
            ord,
            snap,
            excl_col,
            keys,
            nkeys,
            key_map,
            measures,
            dim_mask,
            maps,
            span,
            distinct,
            complete_maps,
            dim_bins,
        );
        if summary != rel && sc.is_null() {
            sift_pg_w4_index_close_nolock(summary);
        }
        sc
    }
}
