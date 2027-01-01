use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::storage::abi::base::CExtent;
use crate::f2::storage::abi::base::sift_f2d_mcxt_create;
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::pg_mcxt_delete;
use crate::f2::storage::l0::del::CPartTailViewBuf;
use crate::f2::storage::l0::del::pend::sift_r3_pend_release_until_quiet;
use crate::f2::storage::l0::delvec::SIFT_PART_FLAG_DV_SETTLED;
use crate::host::{sift_mem_end, sift_mem_used, sift_rs_r3_mem_init};
use crate::manifest::fsm::release_guard::UncommittedGuard;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::bounds::BoundBytes;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CMemTracker;
pub(crate) struct CDelCommitEdit {
    pub part_id: u64,
    pub key_lo: *const u8,
    pub update_parts: *const CSiftPartDesc,
    pub nupdate: c_int,
    pub release: *const CExtent,
    pub nrelease: c_int,
    pub set_pend_del: bool,
    pub new_pend_del_blk: u32,
    pub new_pend_del_pages: u32,
    pub new_pend_del_recs: u64,
}
pub(super) use crate::f2::storage::l0::del::pg::{
    sift_r3_del_cdi_remap_free, sift_r3_del_cdi_remap_load_try, sift_r3_del_commit_edit_try,
    sift_r3_del_derived_req_try, sift_r3_del_gate_try, sift_r3_del_lf_snapshot_try, sift_r3_del_maint_step_active,
    sift_r3_del_pend_chain_try, sift_r3_del_pend_release_trimmed_try, sift_r3_del_pend_settle_try,
    sift_r3_del_rel_is_index_appends,
};
#[inline]
pub(super) fn tv_tail_blk(tv: &CPartTailViewBuf) -> u32 {
    u32::from_ne_bytes(tv.0[0..4].try_into().unwrap_or([0; 4]))
}
#[inline]
pub(super) fn tv_tail_seq(tv: &CPartTailViewBuf) -> u64 {
    u64::from_ne_bytes(tv.0[16..24].try_into().unwrap_or([0; 8]))
}
pub(super) fn dvd_part_takes(d: &CSiftPartDesc) -> bool {
    d.dv_blk != INVALID_BLOCK_NUMBER && d.flags & SIFT_PART_FLAG_DV_SETTLED as u16 == 0 && d.ndead > 0
}
pub(super) struct CxScopeGuard {
    guard: core::cell::Cell<Option<sift_pg_base::pg::PgMcxtGuard>>,
    pub old: *mut sift_abi::HostMemCtx,
    pub cx: *mut sift_abi::HostMemCtx,
}
impl CxScopeGuard {
    pub(super) unsafe fn enter(name: *const c_char) -> Result<Self, SiftError> {
        let g = unsafe { Self::create_inactive(name)? };
        unsafe { g.switch() };
        Ok(g)
    }
    pub(super) unsafe fn create_inactive(name: *const c_char) -> Result<Self, SiftError> {
        let old = unsafe { sift_r3_mcxt_current() };
        let cx = unsafe { sift_f2d_mcxt_create(old.as_ref(), crate::storage::root::required_cstr(name)?)?.into_raw() };
        Ok(Self { guard: core::cell::Cell::new(None), old, cx })
    }
    pub(super) unsafe fn switch(&self) {
        self.guard.set(Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.cx) }));
    }
    pub(super) fn restore(&self) {
        self.guard.set(None);
    }
}
impl Drop for CxScopeGuard {
    fn drop(&mut self) {
        self.guard.set(None);
        unsafe {
            pg_mcxt_delete(self.cx);
        }
    }
}
pub(super) struct MemGuard<'a> {
    guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    mem: &'a mut CMemTracker,
}
impl<'a> MemGuard<'a> {
    pub(super) fn enter(mem: &'a mut CMemTracker) -> Result<Self, SiftError> {
        unsafe {
            sift_pg_base::host_result!(sift_rs_r3_mem_init(
                mem,
                c"f2_bulkdelete".as_ptr(),
                sift_r3_mcxt_current(),
                true,
                crate::abi::SIFT_BUDGET_MAINT_MEM,
                1,
                1
            ))?;
            Ok(Self { guard: Some(sift_pg_base::pg::PgMcxtGuard::switch(mem.root_cx)), mem })
        }
    }
    pub(super) fn note_usage(&mut self) {
        unsafe {
            let _ = sift_mem_used(self.mem);
        }
    }
}
impl Drop for MemGuard<'_> {
    fn drop(&mut self) {
        self.guard.take();
        unsafe { sift_mem_end(self.mem) };
    }
}
pub(super) struct BulkDeleteGuard {
    pub(super) state: UncommittedGuard,
    committed: bool,
}
impl BulkDeleteGuard {
    pub(super) fn new(state: UncommittedGuard) -> Self {
        Self { state, committed: false }
    }
    pub(super) fn disarm(&mut self) {
        self.committed = true;
    }
}
impl Drop for BulkDeleteGuard {
    fn drop(&mut self) {
        self.state.finish(self.committed);
    }
}
pub(super) struct RemapGuard(pub *mut CSiftCdRemapMap);
impl Drop for RemapGuard {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { sift_r3_del_cdi_remap_free(self.0) };
            self.0 = ptr::null_mut();
        }
    }
}
pub(super) struct PendRollbackGuard<'a> {
    pub rel: &'a HostRel,
    pub part_id: u64,
    pub key_lo: Option<&'a BoundBytes>,
    pub pend_head: u32,
    pub pend_base: u32,
    pub settled: u32,
    pub settled_pages: &'a [u32],
    pub active: bool,
}
impl Drop for PendRollbackGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            sift_r3_pend_release_until_quiet(self.rel, self.part_id, self.pend_head, self.pend_base);
            let _ = sift_r3_del_pend_release_trimmed_try(
                self.rel,
                self.part_id,
                self.key_lo,
                self.settled,
                self.settled_pages,
                true,
            );
        }
    }
}
