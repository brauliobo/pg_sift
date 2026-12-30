use crate::f2::manifest::col_delta_idx::CSiftCdRemapMap;
use crate::f2::storage::abi::base::{CExtent, CPartDesc};
use crate::f2::storage::abi::granule_gp::sift_r3_mcxt_current;
use crate::f2::storage::abi::structs::CSiftPartDesc;
use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::l0::del::CPartTailViewBuf;
use crate::f2::storage::l0::del::pend::sift_r3_pend_release_until_quiet;
use crate::f2::storage::l0::delvec::SIFT_PART_FLAG_DV_SETTLED;
use crate::f2::storage::l0::ops::sift_r3_l0_part_lock_release;
use crate::f2::storage::l0::rowbuf::{sift_r3_rb_ctx_create, sift_r3_rb_ctx_delete};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
pub(crate) struct CDelCommitEdit {
    pub part_id: u64,
    pub key_lo: *const u8,
    pub update_parts: *const CPartDesc,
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
    sift_r3_del_derived_req_try, sift_r3_del_gate_try, sift_r3_del_guard_finish,
    sift_r3_del_guard_new_try, sift_r3_del_l0_lock_range_try, sift_r3_del_lf_snapshot_try,
    sift_r3_del_lock_pair_try, sift_r3_del_maint_step_active, sift_r3_del_mem_begin_try,
    sift_r3_del_mem_end, sift_r3_del_mem_used, sift_r3_del_pend_chain_try,
    sift_r3_del_pend_release_trimmed_try, sift_r3_del_pend_settle_try,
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
#[inline]
pub(super) unsafe fn pd_full(d: *const CPartDesc) -> &'static CSiftPartDesc {
    unsafe { &*d.cast::<CSiftPartDesc>() }
}
#[inline]
pub(super) unsafe fn pd_ndead(d: *const CPartDesc) -> u64 {
    unsafe { pd_full(d).ndead }
}
#[inline]
pub(super) unsafe fn pd_level(d: *const CPartDesc) -> u8 {
    unsafe { pd_full(d).level }
}
#[inline]
pub(super) unsafe fn dvd_part_takes(d: *const CPartDesc) -> bool {
    unsafe {
        (*d).dv_blk != INVALID_BLOCK_NUMBER
            && ((*d).flags & SIFT_PART_FLAG_DV_SETTLED as u16) == 0
            && pd_ndead(d) > 0
    }
}
pub(super) fn check_st(st: SiftStatus, eb: &SiftErrBuf) -> Result<(), SiftError> {
    if st != SiftStatus::Ok {
        Err(err_from_buf(st, eb))
    } else {
        Ok(())
    }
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
        let mut eb = SiftErrBuf::default();
        let cx = unsafe { sift_r3_rb_ctx_create(old, name, &mut eb) };
        if cx.is_null() {
            return Err(err_from_buf(SiftStatus::ErrOom, &eb));
        }
        Ok(Self {
            guard: core::cell::Cell::new(None),
            old,
            cx,
        })
    }
    pub(super) unsafe fn switch(&self) {
        self.guard.set(Some(unsafe {
            sift_pg_base::pg::PgMcxtGuard::switch(self.cx)
        }));
    }
    pub(super) fn restore(&self) {
        self.guard.set(None);
    }
}
impl Drop for CxScopeGuard {
    fn drop(&mut self) {
        self.guard.set(None);
        unsafe {
            sift_r3_rb_ctx_delete(self.cx);
        }
    }
}
pub(super) struct MemGuard {
    _guard: Option<sift_pg_base::pg::PgMcxtGuard>,
    pub mem: *mut c_void,
}
impl MemGuard {
    pub(super) unsafe fn enter(root_cx: *mut sift_abi::HostMemCtx, mem: *mut c_void) -> Self {
        Self {
            _guard: Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(root_cx) }),
            mem,
        }
    }
}
impl Drop for MemGuard {
    fn drop(&mut self) {
        self._guard.take();
        unsafe {
            sift_r3_del_mem_end(self.mem.cast());
        }
    }
}
pub(crate) struct UncommittedGuard {
    pub ptr: *mut c_void,
    pub committed: bool,
}
impl UncommittedGuard {
    pub(super) unsafe fn new(rel: *mut HostRel) -> Result<Self, SiftError> {
        Ok(Self {
            ptr: unsafe { sift_r3_del_guard_new_try(rel)? },
            committed: false,
        })
    }
    pub(super) fn disarm(&mut self) {
        self.committed = true;
    }
}
impl Drop for UncommittedGuard {
    fn drop(&mut self) {
        if !self.ptr.is_null() {
            unsafe { sift_r3_del_guard_finish(self.ptr, self.committed) };
            self.ptr = ptr::null_mut();
        }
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
pub(super) struct PartLockRelease {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub active: bool,
    pub is_pair: bool,
}
impl Drop for PartLockRelease {
    fn drop(&mut self) {
        if self.active {
            if self.is_pair {
                let _ = unsafe { sift_r3_del_lock_pair_try(self.rel, self.part_id, false) };
            } else {
                unsafe { sift_r3_l0_part_lock_release(self.rel, self.part_id, 0) };
            }
            self.active = false;
        }
    }
}
pub(crate) struct PendRollbackGuard {
    pub rel: *mut HostRel,
    pub part_id: u64,
    pub key_lo: *const u8,
    pub pend_head: u32,
    pub pend_base: u32,
    pub settled: u32,
    pub settled_pages: *const u32,
    pub nsettled_pages: c_int,
    pub active: bool,
}
impl Drop for PendRollbackGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                sift_r3_pend_release_until_quiet(
                    self.rel,
                    self.part_id,
                    self.pend_head,
                    self.pend_base,
                );
                let _ = sift_r3_del_pend_release_trimmed_try(
                    self.rel,
                    self.part_id,
                    self.key_lo,
                    self.settled,
                    self.settled_pages,
                    self.nsettled_pages,
                    true,
                );
            }
        }
    }
}
