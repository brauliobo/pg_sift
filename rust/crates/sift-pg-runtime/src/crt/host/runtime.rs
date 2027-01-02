use super::pg;
use crate::crt::CRelFileLocator;
use crate::crt::manifest_combiner::{
    CManifestEntryDelta, CMcAdapter, CMcPublishFn, sift_rs_r3_mc_commit, sift_rs_r3_mc_init,
};
use crate::crt::part_lock::{CAppendSlot, sift_rs_r3_part_append_counter, sift_rs_r3_part_appends_read};
use crate::crt::reads::{CMetaReads, CReadsMetFn, CReadsPendingItem, apply_meta_reads, sift_rs_r3_reads_flush};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::{HostRel, HostSnap};
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
super::host_fns! { unsafe
    pub fn sift_r3_host_snap_is_mvcc(snap: &HostSnap) -> bool => pg::sift_crt_pg_mvcc(snap.as_ptr().cast()) != 0;
}
super::host_fns! {
    pub(crate) fn sift_r3_host_part_stripes() -> Result<*mut u8, sift_host::SiftError> => crate::crt::host::leaf::op_rt::part_stripes();
    pub(crate) fn sift_r3_host_part_append_slots() -> Result<*mut CAppendSlot, sift_host::SiftError> => crate::crt::host::leaf::op_rt::part_appends().map(|v| v.cast());
    pub(crate) fn sift_r3_host_xid_foreign_status(xid: u32) -> i32 => xid_foreign_status(xid);
}
// What a snapshot sees of a transaction, as the SIFT_XSTAT_ values of C.
const XSTAT_COMMITTED: i32 = 1;
const XSTAT_NOT_SEEN: i32 = 2;
const XSTAT_ABORTED: i32 = 3;
const XSTAT_SELF: i32 = 4;
const XSTAT_RUNNING: i32 = 5;
/// What the snapshot sees of the transaction `xid`.
pub(crate) fn sift_r3_host_xid_mvcc_status(xid: u32, snap: &HostSnap, has_own_xid: bool) -> i32 {
    // SAFETY: lookups by a transaction id in a live snapshot.
    unsafe {
        if has_own_xid && sift_pg_sys::pg::TransactionIdIsCurrentTransactionId(xid) {
            XSTAT_SELF
        } else if super::pg_syms::XidInMVCCSnapshot(xid, ptr::from_ref(snap).cast_mut().cast()) {
            XSTAT_NOT_SEEN
        } else if super::pg_syms::TransactionIdDidCommit(xid) {
            XSTAT_COMMITTED
        } else {
            XSTAT_ABORTED
        }
    }
}
fn xid_foreign_status(xid: u32) -> i32 {
    // SAFETY: lookups by a transaction id.
    unsafe {
        if super::pg_syms::TransactionIdIsInProgress(xid) {
            XSTAT_RUNNING
        } else if super::pg_syms::TransactionIdDidCommit(xid) {
            XSTAT_COMMITTED
        } else {
            XSTAT_ABORTED
        }
    }
}
pub(crate) fn prng_range(lo: u64, hi: u64) -> u64 {
    // SAFETY: only this backend thread uses the generator state.
    unsafe { super::pg_syms::pg_prng_uint64_range((&raw mut super::pg_syms::pg_global_prng_state).cast(), lo, hi) }
}
#[repr(C)]
struct CMcLayout {
    total: usize,
    qoff: usize,
    qstride: usize,
    soff: usize,
}
#[inline]
fn mc_layout() -> CMcLayout {
    let layout = sift_pg_base::sys::pg_layout();
    CMcLayout {
        total: layout.size_siftmanifestcommitcombiner,
        qoff: layout.mc_queues,
        qstride: layout.size_siftcombqueue,
        soff: layout.mc_slots,
    }
}
pub unsafe fn sift_mc_init(mc: *mut u8, tranche_id: c_int) {
    let l = mc_layout();
    if let Some(mc) = core::ptr::NonNull::new(mc) {
        sift_rs_r3_mc_init(mc, tranche_id, l.total, l.qoff, l.qstride);
    }
}
pub unsafe extern "C" fn sift_mc_commit(
    mc: *mut sift_abi::handles::SiftManifestCommitCombiner,
    rel: *const CRelFileLocator,
    delta: *const CManifestEntryDelta,
    publish: CMcPublishFn,
    ctx: *mut c_void,
) -> u64 {
    let l = mc_layout();
    unsafe {
        pg_global::result_out(0u64, |out| {
            if let (Some(mc), Some(rel), Some(delta)) =
                (core::ptr::NonNull::new(mc.cast()), rel.as_ref(), delta.as_ref())
            {
                *out = sift_rs_r3_mc_commit(mc, l.qoff, l.qstride, l.soff, rel, delta, CMcAdapter { publish, ctx });
            }
            Ok(())
        })
    }
}

pub extern "C" fn sift_part_stripes() -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut::<u8>(), |out| {
            *out = sift_r3_host_part_stripes()?;
            Ok(())
        })
        .cast()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut AtomicU64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = ptr::from_ref(sift_rs_r3_part_append_counter(&*loc, part_id, false)?).cast_mut();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |out| {
            *out = sift_rs_r3_part_appends_read(&*loc, part_id, false)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_cd_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut AtomicU64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = ptr::from_ref(sift_rs_r3_part_append_counter(&*loc, part_id, true)?).cast_mut();
            Ok(())
        })
    }
}
pub unsafe fn sift_part_cd_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |out| {
            *out = sift_rs_r3_part_appends_read(&*loc, part_id, true)?;
            Ok(())
        })
    }
}
pub(crate) use pg::sift_crt_pg_lock_held as sift_part_lock_held;
pub(crate) unsafe extern "C" fn sift_crt_reads_apply_meta(
    reads: *mut CMetaReads,
    items: *const CReadsPendingItem,
    n: c_int,
    scans: *mut CMetaReads,
) -> bool {
    unsafe {
        let reads = &mut *reads.cast();
        let changed = apply_meta_reads(reads, crate::guard::opt_slice(items, n.max(0) as usize));
        if !scans.is_null() {
            scans.write(reads[sift_maint::crt_reads_records::SIFT_READ_SCANS as usize]);
        }
        changed
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_reads_flush(
    index: Option<&HostRel>,
    wbuf_met: CReadsMetFn,
    marks_met: CReadsMetFn,
    mut scans: Option<&mut MaybeUninit<CMetaReads>>,
) {
    let Some(index) = index else { return };
    unsafe { pg_result(index.as_ptr(), || sift_rs_r3_reads_flush(index, wbuf_met, marks_met, scans.as_deref_mut())) };
}
pub(crate) fn sift_r3_host_reads_meta_update(
    index: &HostRel,
    items: &mut [CReadsPendingItem],
    scans: Option<&mut MaybeUninit<CMetaReads>>,
) -> Result<(), sift_host::SiftError> {
    let out = scans.map_or(ptr::null_mut(), MaybeUninit::as_mut_ptr);
    unsafe { pg::sift_crt_pg_update_reads(index.as_ptr(), items.as_mut_ptr().cast(), out.cast(), items.len() as i64) }
}
