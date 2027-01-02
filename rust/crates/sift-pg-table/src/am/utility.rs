use crate::am::util::{
    rebind_one_leaf, refresh_deferred_one_leaf, reindex_xid_ready_leaf, val_alloc_leaf, val_run_scan_leaf,
    wake_built_index_leaf,
};
use crate::common::{XACT_EVENT_PRE_COMMIT, tbl_pg_val, tbl_pg_void};
use crate::f2::leaf::{sift_db_has_extension, sift_maint_here_available};
#[cfg(feature = "testing")]
use crate::f2::tuple::BuildSnapshotRs;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::ptr::NonNull;
use sift_col_api::HostRelId;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::sys::pg::{TableScanDescData, ValidateIndexState};
use sift_pg_sys::pg::GetHeapamTableAmRoutine;
use sift_pg_sys::pg::GetTopTransactionIdIfAny;
use sift_shm::RelFileLocator;
use sift_table_am::utility::DeferredDerivedQueue;
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct ValidationKey {
    pub portal: NonNull<c_void>,
    pub heap: u32,
    pub index: u32,
    pub heap_file: RelFileLocator,
    pub index_file: RelFileLocator,
}
#[derive(Debug)]
pub struct ValidationBuilds<H>(Vec<(ValidationKey, H)>);
impl<H> Default for ValidationBuilds<H> {
    fn default() -> Self {
        Self(Vec::new())
    }
}
impl<H> ValidationBuilds<H> {
    pub fn remember(&mut self, key: ValidationKey, handle: H) {
        self.0.push((key, handle));
    }
    pub fn find(&self, key: ValidationKey) -> Option<&H> {
        self.0.iter().rev().find(|(k, _)| *k == key).map(|(_, h)| h)
    }
    pub fn take(&mut self, key: ValidationKey) -> Option<H> {
        let i = self.0.iter().rposition(|(k, _)| *k == key)?;
        Some(self.0.remove(i).1)
    }
    pub fn forget(&mut self, matches: impl Fn(&H) -> bool) {
        self.0.retain(|(_, h)| !matches(h));
    }
}
#[derive(Clone, Debug)]
pub struct RebuiltIndex {
    pub relid: u32,
    pub table: u32,
    pub nsp: u32,
    pub name: [u8; 64],
}
#[derive(Default, Debug)]
struct TblUtilityState {
    reindex_active: bool,
    reindex_oids: Vec<u32>,
    deferred: DeferredDerivedQueue,
    validations: ValidationBuilds<crate::f2::pg::ValidationBuild>,
}
sift_pg_base::pg_backend_local! {
    static UTIL: RefCell<TblUtilityState> = RefCell::new(TblUtilityState::default());
}
/* ---- Concurrent REINDEX build tracking ---- */
pub fn sift_rs_util_reindex_begin() -> bool {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.reindex_active {
            return false;
        }
        st.reindex_active = true;
        st.reindex_oids.clear();
        true
    })
}
pub fn sift_rs_util_reindex_end() {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        st.reindex_active = false;
        st.reindex_oids.clear();
    });
}
pub fn sift_rs_util_reindex_track(oid: u32, concurrent: bool) {
    if !concurrent {
        return;
    }
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.reindex_active {
            st.reindex_oids.push(oid);
        }
    });
}
pub fn sift_rs_util_reindex_remove(oid: u32) {
    UTIL.with(|cell| {
        let mut st = cell.borrow_mut();
        if let Some(pos) = st.reindex_oids.iter().position(|&x| x == oid) {
            st.reindex_oids.remove(pos);
        }
    });
}
/* ---- Deferred derived index build queue ---- */
pub fn sift_rs_util_defer_begin() -> bool {
    UTIL.with(|cell| cell.borrow_mut().deferred.begin())
}
pub fn sift_rs_util_defer_add(oid: u32) -> bool {
    UTIL.with(|cell| cell.borrow_mut().deferred.defer(HostRelId(oid)))
}
pub fn defer_derived_drain() -> Vec<u32> {
    UTIL.with(|cell| cell.borrow_mut().deferred.finish().into_iter().map(|id| id.0).collect())
}
/* ---- Rust-to-Rust orchestration helpers for `table_utility.rs` ---- */
pub fn wake_built_index(oid: u32) -> Result<(), SiftError> {
    wake_built_index_leaf(oid)
}
pub fn wake_reindex_begin() -> bool {
    if !(sift_db_has_extension() && sift_maint_here_available()) || !sift_rs_util_reindex_begin() {
        return false;
    }
    crate::f2::leaf::reindex_callback(true);
    true
}
pub fn wake_reindex_end() {
    crate::f2::leaf::reindex_callback(false);
    sift_rs_util_reindex_end();
}
pub fn defer_derived_begin() -> bool {
    if !sift_db_has_extension() {
        return false;
    }
    sift_rs_util_defer_begin()
}
pub fn refresh_deferred_derived(indexes: &[u32]) -> Result<(), SiftError> {
    if indexes.is_empty() {
        return Ok(());
    }
    crate::f2::pg::command_increment()?;
    for &oid in indexes {
        refresh_deferred_one_leaf(oid)?;
    }
    Ok(())
}
unsafe extern "C" fn rebind_push_cb(arg: *mut c_void, relid: u32, table: u32, nsp: u32, name: *const u8) {
    unsafe {
        let mut nm = [0u8; 64];
        if !name.is_null() {
            sift_pg_base::guard::copy_opt(name, nm.as_mut_ptr(), 64);
        }
        let out = &mut *(arg.cast::<Vec<RebuiltIndex>>());
        out.push(RebuiltIndex { relid, table, nsp, name: nm });
    }
}
pub fn rebind_read(concurrent: bool) -> Result<Vec<RebuiltIndex>, SiftError> {
    let mut out = Vec::new();
    if !concurrent {
        return Ok(out);
    }
    let arg = (&raw mut out).cast();
    crate::f2::pg::read_policies(c"tier_policies".as_ptr(), (rebind_push_cb as *mut u8).cast(), arg)?;
    Ok(out)
}
pub fn rebind_rebuilt(items: &[RebuiltIndex]) -> Result<(), SiftError> {
    for b in items {
        let name = core::ffi::CStr::from_bytes_until_nul(&b.name)
            .map_err(|_| SiftError::corrupt_data("unterminated rebuilt index name"))?;
        rebind_one_leaf(b.relid, b.table, b.nsp, name)?;
    }
    Ok(())
}
/* ---- Direct C-ABI exports for external `src/col/` and PG callbacks ---- */
pub extern "C" fn sift_tbl_track_reindex_build(oid: u32, concurrent: bool) {
    sift_rs_util_reindex_track(oid, concurrent);
}
pub fn sift_tbl_defer_derived_build(oid: u32) -> bool {
    sift_rs_util_defer_add(oid)
}
pub extern "C" fn sift_tbl_wake_reindexed_cb(event: c_int) {
    unsafe {
        tbl_pg_void(ptr::null_mut(), || {
            let xid = GetTopTransactionIdIfAny();
            if event != XACT_EVENT_PRE_COMMIT || xid == 0 {
                return Ok(());
            }
            let oids: Vec<u32> = UTIL.with(|c| c.borrow().reindex_oids.clone());
            if oids.is_empty() {
                return Ok(());
            }
            let mut ready = Vec::new();
            for oid in oids {
                if reindex_xid_ready_leaf(oid, xid)? {
                    ready.push(oid);
                    sift_rs_util_reindex_remove(oid);
                }
            }
            for oid in ready {
                wake_built_index(oid)?;
            }
            Ok(())
        })
    };
}
fn validation_key(heap: &sift_abi::HostRel, index: &sift_abi::HostRel, require_heap: bool) -> Option<ValidationKey> {
    use crate::types::rd_at;
    use sift_pg_base::sys::pg_layout;
    unsafe extern "C" {
        static ActivePortal: *mut c_void;
    }
    unsafe {
        let l = pg_layout();
        let locator = |r| RelFileLocator {
            spc_oid: rd_at(r, l.relation_spc),
            db_oid: rd_at(r, l.relation_db),
            rel_number: rd_at(r, l.relation_number),
        };
        let heap = heap.as_ptr();
        let index = index.as_ptr();
        let portal = NonNull::new(ActivePortal)?;
        if require_heap && rd_at::<*const c_void>(heap, l.relation_am) != GetHeapamTableAmRoutine().cast() {
            return None;
        }
        Some(ValidationKey {
            portal,
            heap: rd_at(heap, l.relation_id),
            index: rd_at(index, l.relation_id),
            heap_file: locator(heap),
            index_file: locator(index),
        })
    }
}
pub unsafe extern "C" fn sift_concurrent_validation_remember(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
    scan: *mut TableScanDescData,
) {
    unsafe {
        tbl_pg_void(heap, || {
            let Some(key) = validation_key(&*heap, &*index, true) else {
                return Ok(());
            };
            let handle = val_alloc_leaf(PgRef::from_raw(scan))?;
            UTIL.with(|cell| cell.borrow_mut().validations.remember(key, handle));
            Ok(())
        })
    };
}
pub unsafe extern "C" fn sift_concurrent_validation_start(
    heap: *mut sift_abi::HostRel,
    index: *mut sift_abi::HostRel,
) -> bool {
    unsafe {
        tbl_pg_val(heap, || {
            let Some(key) = validation_key(&*heap, &*index, true) else {
                return Ok(false);
            };
            let Some(_handle) = UTIL.with(|cell| cell.borrow().validations.find(key).map(|b| b.build)) else {
                return Ok(false);
            };
            #[cfg(feature = "testing")]
            (*_handle.cast::<BuildSnapshotRs>()).note(&*heap)?;
            Ok(true)
        })
    }
}
pub unsafe extern "C" fn sift_concurrent_validation_arm(heap: *mut sift_abi::HostRel) {
    unsafe { tbl_pg_void(heap, || crate::f2::pg::validation_begin(heap)) };
}
pub extern "C" fn sift_tbl_val_forget_cb(handle: *mut c_void) {
    UTIL.with(|cell| cell.borrow_mut().validations.forget(|b| b.build.cast() == handle));
}
pub extern "C" fn sift_tbl_val_validate_scan(
    heap: Option<&sift_abi::HostRel>,
    index: Option<&sift_abi::HostRel>,
    info: Option<PgRef<'_, sift_abi::PgIndexInfo>>,
    snapshot: Option<&sift_abi::HostSnap>,
    state: Option<PgRef<'_, ValidateIndexState>>,
) {
    let (Some(heap), Some(index), Some(snapshot)) = (heap, index, snapshot) else { return };
    unsafe {
        tbl_pg_void(heap.as_ptr(), || {
            let handle = validation_key(heap, index, false)
                .and_then(|key| UTIL.with(|cell| cell.borrow_mut().validations.take(key)))
                .ok_or_else(|| SiftError::corrupt_data("missing concurrent validation build"))?;
            let info = info.ok_or_else(|| SiftError::corrupt_data("missing validation index"))?;
            let state = state.ok_or_else(|| SiftError::corrupt_data("missing validation state"))?;
            val_run_scan_leaf(heap, index, info, snapshot, state, handle)
        })
    };
}
