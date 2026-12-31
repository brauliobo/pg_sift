//! Opens and closes the scope that other modules read.
use super::super::pg::phase_stats::note_fallback;
use super::super::pg::{pg_try_copy, sift_pg_w4_table_close_nolock};
use super::super::types::sift_pg_horizon_vac_end;
use super::layout::sift_f2_scope_keymap;
use super::{ScopeHandle, ScopeRead};
use crate::f2::cube::abi::SiftScopePairMapC;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_ensure_topk};
use core::marker::PhantomData;
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_OID;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CSiftKeyMap;
use sift_pg_base::pg::mcxt::pg_mcxt_delete;
use sift_pg_base::pg::{LockMode, OpenRel};
/// An open scope. An error that ends the statement releases it with its memory context.
///
/// It reads the base, the snapshot and the key codes of its opener, which stay for `'a`.
#[derive(Debug)]
pub struct OpenScope<'a> {
    scope: ptr::NonNull<ScopeHandle>,
    summary: Option<OpenRel>,
    borrowed: PhantomData<&'a ScopeHandle>,
}
impl OpenScope<'_> {
    /// # Safety
    /// `scope` is null or a scope that its opener served from `summary`, handed on once.
    pub(super) unsafe fn from_served(scope: *mut ScopeHandle, summary: Option<OpenRel>) -> Option<Self> {
        let mut scope = ptr::NonNull::new(scope)?;
        // SAFETY: the caller's promise.
        unsafe { scope.as_mut() }.summary = summary.as_deref().map_or(ptr::null_mut(), HostRel::as_ptr).cast();
        Some(Self { scope, summary, borrowed: PhantomData })
    }
    pub fn close(mut self) -> Result<(), SiftError> {
        // SAFETY: this was the only handle of the scope.
        unsafe { self.close_reader() }?;
        let (heap, rel, cx) = (self.heap, self.rel, self.cx);
        let summary = self.summary.take();
        // SAFETY: this was the only handle of the scope, and `cx` holds all of it.
        unsafe {
            pg_try_copy(|| {
                if let Some(summary) = &summary {
                    sift_pg_horizon_vac_end(summary.as_ptr());
                    sift_pg_horizon_vac_end(rel);
                }
                pg_mcxt_delete(cx);
                if heap != rel {
                    sift_pg_w4_table_close_nolock(heap);
                }
            })?;
        }
        summary.map(OpenRel::keep_lock);
        Ok(())
    }
}
impl Deref for OpenScope<'_> {
    type Target = ScopeHandle;
    fn deref(&self) -> &ScopeHandle {
        // SAFETY: the scope is open until `close` takes the handle.
        unsafe { self.scope.as_ref() }
    }
}
impl DerefMut for OpenScope<'_> {
    fn deref_mut(&mut self) -> &mut ScopeHandle {
        // SAFETY: as for `deref`, and this is the only handle.
        unsafe { self.scope.as_mut() }
    }
}
impl ScopeHandle {
    /// # Safety
    /// Nothing of the reader is used afterwards, and it is closed once.
    pub(super) unsafe fn close_reader(&mut self) -> Result<(), SiftError> {
        // SAFETY: the opener stored the pairs and the summary; the caller promises the rest.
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
}
/// The index that stores a summary; `None` when it was dropped or is being changed.
fn open_summary(oid: u32) -> Result<Option<OpenRel>, SiftError> {
    Ok(OpenRel::existing(oid, LockMode::ACCESS_SHARE)?.map(OpenRel::locked_to_commit))
}
/// # Safety
/// `rel` is an open index.
pub unsafe extern "C" fn sift_f2_scope_plan_keymap(rel: *mut HostRel, summary_oid: u32, ord: i32) -> *mut CSiftKeyMap {
    // SAFETY: the caller's promise; an error leaves after the summary was closed.
    unsafe {
        crate::pg_result_val(rel, || {
            if summary_oid == INVALID_OID {
                return pg_try_copy(|| sift_f2_scope_keymap(rel, ord));
            }
            let Some(summary) = open_summary(summary_oid)? else { return Ok(ptr::null_mut()) };
            pg_try_copy(|| sift_f2_scope_keymap(summary.as_ptr(), ord))
        })
    }
}
impl<'a> ScopeRead<'a, '_> {
    /// Opens the summary a plan names; the statement reads without it when it was dropped since.
    pub fn open_planned(mut self, summary_oid: u32) -> Result<Option<OpenScope<'a>>, SiftError> {
        if summary_oid != INVALID_OID {
            self.summary = open_summary(summary_oid)?;
            if self.summary.is_none() {
                note_fallback(c"summary index is missing");
                return Ok(None);
            }
        }
        self.open_live()
    }
}
