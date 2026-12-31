//! Opens and closes the scope that other modules read.
use super::super::pg::{
    pg_try_copy, sift_pg_w4_index_close_nolock, sift_pg_w4_rel_close_nolock, sift_pg_w4_table_close_nolock,
    sift_pg_w4_xs_fallback,
};
use super::super::types::sift_pg_horizon_vac_end;
use super::layout::sift_f2_scope_keymap;
use super::{ScopeHandle, ScopeRead};
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_ensure_topk};
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::{LockMode, OpenRel};
/// An open scope. An error that ends the statement releases it with its memory context.
#[derive(Debug)]
pub struct OpenScope(ptr::NonNull<ScopeHandle>);
impl OpenScope {
    /// # Safety
    /// `scope` is null or a scope that its opener served, handed on once.
    pub(super) unsafe fn from_served(scope: *mut ScopeHandle) -> Option<Self> {
        ptr::NonNull::new(scope).map(Self)
    }
    pub fn close(mut self) -> Result<(), SiftError> {
        // SAFETY: this was the only handle of the scope.
        unsafe { self.release() }
    }
}
impl Deref for OpenScope {
    type Target = ScopeHandle;
    fn deref(&self) -> &ScopeHandle {
        // SAFETY: the scope is open until `close` takes the handle.
        unsafe { self.0.as_ref() }
    }
}
impl DerefMut for OpenScope {
    fn deref_mut(&mut self) -> &mut ScopeHandle {
        // SAFETY: as for `deref`, and this is the only handle.
        unsafe { self.0.as_mut() }
    }
}
impl ScopeHandle {
    pub(super) unsafe fn close_reader(&mut self) -> Result<(), SiftError> {
        unsafe {
            let pairs = self.entity.arg.as_ref().map_or(ptr::null_mut(), |p| p.pm.get());
            let pairs = pairs.cast::<SiftScopePairMapC>();
            let freed = match pairs.as_ref() {
                Some(map) if !map.probe.is_null() => sift_rs_f2a_spm_free(pairs),
                _ => Ok(()),
            };
            pg_try_copy(|| sift_scope_meta_close(&mut self.meta))?;
            freed
        }
    }
    /// Reads the rings and gives the one of column `col`: none when the summary keeps no rings, -1 when not of `col`.
    pub fn load_ring(&mut self, col: i32) -> Result<Option<i32>, SiftError> {
        let meta = &raw mut self.meta;
        // SAFETY: the summary is open and nobody else holds a reference to it.
        if !unsafe { pg_try_copy(|| sift_scope_meta_ensure_topk(meta)) }? {
            return Ok(None);
        }
        let mut rings = self.ring_col.iter().take(self.nrings.max(0) as usize);
        Ok(Some(rings.position(|ring| *ring == col).map_or(-1, |ring| ring as i32)))
    }
    unsafe fn release(&mut self) -> Result<(), SiftError> {
        unsafe {
            self.close_reader()?;
            let (heap, rel, summary) = (self.heap, self.rel, self.summary.cast::<HostRel>());
            let cx = self.cx;
            pg_try_copy(|| {
                if !summary.is_null() {
                    sift_pg_horizon_vac_end(summary);
                    sift_pg_horizon_vac_end(rel);
                    sift_pg_w4_rel_close_nolock(summary);
                }
                pg_mcxt_delete(cx);
                if heap != rel {
                    sift_pg_w4_table_close_nolock(heap);
                }
            })
        }
    }
}
/// The relation of summary `oid`, `rel` itself without one; null when it was dropped.
fn open_summary(rel: *mut HostRel, oid: u32) -> Result<*mut HostRel, SiftError> {
    if oid == INVALID_OID {
        return Ok(rel);
    }
    Ok(OpenRel::<sift_pg_base::pg::IndexRel>::existing(oid, LockMode::ACCESS_SHARE)?
        .map_or(ptr::null_mut(), OpenRel::into_raw))
}
pub unsafe extern "C" fn sift_f2_scope_plan_keymap(rel: *mut HostRel, summary_oid: u32, ord: i32) -> *mut CSiftKeyMap {
    unsafe {
        let summary = crate::pg_result_val(rel, || open_summary(rel, summary_oid));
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
impl ScopeRead<'_> {
    /// Opens the summary a plan names; the statement reads without it when it was dropped since.
    ///
    /// # Safety
    /// As for [`Self::open_live`].
    pub unsafe fn open_planned(mut self, summary_oid: u32) -> Result<Option<OpenScope>, SiftError> {
        // SAFETY: by contract; the summary stays open while the scope is.
        unsafe {
            let base = self.storage.base;
            let summary = open_summary(base, summary_oid)?;
            if summary.is_null() {
                sift_pg_w4_xs_fallback(c"summary index is missing".as_ptr());
                return Ok(None);
            }
            self.storage.summaries = summary;
            let opened = self.open_live()?;
            if summary != base && opened.is_none() {
                pg_try_copy(|| sift_pg_w4_index_close_nolock(summary))?;
            }
            Ok(opened)
        }
    }
}
