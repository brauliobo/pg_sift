use crate::am::relation_access::EXCLUSIVE_LOCK;
use crate::host::f1::sift_rs_ks_finish_layout;
use crate::host::types::{CKeystoreNeed, CSiftSegEntry};
pub use crate::ks_catalog::{
    ks_dep_scan, sift_keystore_follow_names, sift_ks_collect_all_drop_heaps_try, sift_ks_drop_unused_for_heap_try,
    sift_ks_ensure_one_try, sift_ks_find_try, sift_ks_follow_names_try, sift_ks_follow_owner_try,
    sift_ks_init_store_if_exists_try,
};
use crate::pg_prim::sift_cpg_dir_free;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::handles::{KsNeed, SiftDirSnapshot};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::host_result;
use sift_pg_base::pg::RelFields;

pub(super) const SIFT_KEYSTORE_MERGE_LOCK_BLKNO: u32 = 6;

#[repr(C)]
#[derive(Default, Debug)]
pub(crate) struct KsRelation {
    pub owner: u32,
    pub namespace_oid: u32,
    pub am: u32,
    pub kind: u8,
    pub is_store: bool,
    pub found: bool,
}

#[cfg(feature = "testing")]
unsafe extern "C" {
    pub fn sift_ks_wait_lock(eb: &mut SiftErrBuf) -> SiftStatus;
}
#[inline]
pub fn sift_ks_xact_is_end(event: i32) -> bool {
    use sift_pg_sys::pg::XactEvent;
    matches!(
        XactEvent(event as u32),
        XactEvent::XACT_EVENT_COMMIT
            | XactEvent::XACT_EVENT_ABORT
            | XactEvent::XACT_EVENT_PREPARE
            | XactEvent::XACT_EVENT_PARALLEL_COMMIT
            | XactEvent::XACT_EVENT_PARALLEL_ABORT
    )
}
#[inline]
pub fn sift_ks_xact_is_pre_end(event: i32) -> bool {
    use sift_pg_sys::pg::XactEvent;
    matches!(XactEvent(event as u32), XactEvent::XACT_EVENT_PRE_COMMIT | XactEvent::XACT_EVENT_PRE_PREPARE)
}

sift_pg_base::pg_extern! {
    pub fn sift_ks_scan_dependencies(cid: u32, oid: u32, rev: bool, deptype: u8, zsub: bool, zrsub: bool, arr: *mut *mut u32, n: &mut i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_drop_relation(oid: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_depend(oid: u32, parent: u32, kind: u8, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_undepend(oid: u32, parent: u32, kind: u8, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_change_owner(oid: u32, owner: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_lock_catalog(oid: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_rel_finish_layout_try(rel: &HostRel, meta_flag: u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_append_need(needs: *mut sift_abi::PgList, need: *mut KsNeed, out: *mut *mut sift_abi::PgList, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_needs(needs: *mut sift_abi::PgList, out: *mut *mut CKeystoreNeed, len: &mut i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_candidate(heap: &HostRel, col: *const c_char, pass: i32, nsp: u32, name: *mut *mut c_char, oid: &mut u32, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_rename(store: u32, was: u32, nsp: u32, name: *const c_char, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_create(heap: &HostRel, col: *const c_char, index: &HostRel, out: &mut u32, pending: &mut bool, err: &mut SiftErrBuf) -> SiftStatus;
    pub fn sift_ks_drop_candidates(stores: *mut *mut u32, n: &mut i32, err: &mut SiftErrBuf) -> SiftStatus;
    pub(crate) fn sift_ks_relation(oid: u32, out: &mut KsRelation, err: &mut SiftErrBuf) -> SiftStatus;
}

#[inline]
pub fn sift_ks_advance_command() -> Result<(), SiftError> {
    crate::leaves::safe::command_counter_increment()
}

#[inline]
pub(super) fn ks_comment(oid: u32, text: &CStr) -> Result<(), SiftError> {
    crate::leaves::safe::create_rel_comment(oid, text)
}

#[inline]
pub(crate) fn ks_lock_catalog(oid: u32) -> Result<(), SiftError> {
    crate::leaves::safe::ks_lock_catalog(oid)
}

#[inline]
pub(crate) fn ks_depend(oid: u32, parent: u32, kind: u8) -> Result<(), SiftError> {
    crate::leaves::safe::ks_depend(oid, parent, kind)
}

#[inline]
pub(crate) fn ks_drop_relation(oid: u32) -> Result<(), SiftError> {
    crate::leaves::safe::ks_drop_relation(oid)
}

#[inline]
pub(crate) fn ks_change_owner(oid: u32, owner: u32) -> Result<(), SiftError> {
    crate::leaves::safe::ks_change_owner(oid, owner)
}

pub fn sift_ks_finish_layout_try(rel: &HostRel) -> Result<(), SiftError> {
    sift_rs_ks_finish_layout(rel)
}

#[derive(Debug)]
pub struct KeyDirectory {
    snap: ptr::NonNull<SiftDirSnapshot>,
    segments: *const CSiftSegEntry,
    len: usize,
    pub version: u32,
}
impl KeyDirectory {
    pub fn read(rel: &HostRel, empty: bool) -> Result<Self, SiftError> {
        let (mut snap, mut segs, mut nsegs, mut ver, mut meta) =
            (ptr::null_mut(), ptr::null_mut(), 0, 0u64, ptr::null_mut());
        unsafe {
            let _ = empty;
            host_result!(crate::pg_prim::sift_cpg_dir_read(
                rel, &mut snap, &mut segs, &mut nsegs, &mut ver, &mut meta
            ))?;
        }
        Ok(Self {
            snap: ptr::NonNull::new(snap).ok_or_else(|| SiftError::invariant("missing key directory"))?,
            segments: segs.cast(),
            len: nsegs.max(0) as usize,
            version: ver as u32,
        })
    }
    pub unsafe fn from_raw(
        snap: ptr::NonNull<SiftDirSnapshot>,
        segments: *const CSiftSegEntry,
        len: usize,
        version: u32,
    ) -> Self {
        Self { snap, segments, len, version }
    }
    pub fn segments(&self) -> &[CSiftSegEntry] {
        // Both directory readers allocate the entries in the owned snapshot.
        unsafe { opt_slice(self.segments, self.len) }
    }
}
impl Drop for KeyDirectory {
    fn drop(&mut self) {
        unsafe { sift_cpg_dir_free(self.snap.as_ptr()) };
    }
}

pub fn sift_ks_unlock_merge_lock(rel: &HostRel) {
    crate::leaves::safe::unlock_page(rel, SIFT_KEYSTORE_MERGE_LOCK_BLKNO, EXCLUSIVE_LOCK);
}
sift_pg_base::pg_plain_fns! {
    pub sift_ks_drop_file_close(fd: i32) -> () => sift_pg_sys::pg::FileClose(fd);
    pub sift_ks_top_xid_valid() -> bool => sift_pg_sys::pg::GetTopTransactionIdIfAny() != 0;
    pub sift_ks_binary_upgrade() -> bool => sift_pg_sys::pg::IsBinaryUpgrade;
    pub sift_ks_member_hash_bits() -> i32 => {
        #[cfg(feature = "testing")]
        { unsafe extern "C" { static sift_test_member_hash_bits: i32; } sift_test_member_hash_bits }
        #[cfg(not(feature = "testing"))]
        { 0 }
    };
}
sift_pg_base::pg_try_status_fns! {
    pub sift_ks_try_merge_lock_try(rel: &HostRel, got: &mut bool) => *got = sift_pg_base::pg::externs::ConditionalLockPage(rel.as_ptr(), SIFT_KEYSTORE_MERGE_LOCK_BLKNO, EXCLUSIVE_LOCK);
    pub sift_ks_test_intern_gate_try() => {
        #[cfg(feature = "testing")]
        { unsafe extern "C" { static sift_test_intern_gate: bool; fn sift_test_wait(key: i32); } if sift_test_intern_gate { sift_test_wait(12); } }
    };
    pub sift_ks_repalloc_try(ptr_v: *mut c_void, bytes: usize, out: *mut *mut c_void) => *out = sift_pg_sys::pg::repalloc(ptr_v, bytes);
    pub sift_ks_finish_drops_end_try() => {
        sift_pg_sys::pg::PopActiveSnapshot();
        sift_pg_sys::pg::CommandCounterIncrement();
    };
}

pub(super) fn vs_refuse_rel(rel: &HostRel) {
    crate::common::rel_entry(Some(rel), |rel| {
        let nm = rel.name();
        let msg = sift_pg_base::cstr::cstring_lossy(std::format!("\"{nm}\" is a scope key store, managed by sift"));
        let hint = c"Create or drop the scope indexes of its table instead.";
        crate::leaves::safe::raise_err_cstr(2, &msg, None, Some(hint))
    });
}
