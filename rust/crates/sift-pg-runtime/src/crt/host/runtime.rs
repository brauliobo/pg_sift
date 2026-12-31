use super::pg;
use crate::crt::CRelFileLocator;
use crate::crt::manifest_combiner::{
    CManifestEntryDelta, CMcAdapter, CMcPublishFn, sift_rs_r3_mc_commit, sift_rs_r3_mc_init,
};
use crate::crt::part_lock::{
    CAppendSlot, sift_rs_r3_part_append_counter, sift_rs_r3_part_appends_read, sift_rs_r3_part_lock_acquire,
};
use crate::crt::reads::{
    CMetaReads, CReadsMetFn, CReadsPendingItem, sift_rs_r3_reads_apply_meta, sift_rs_r3_reads_flush,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::AtomicU64;
use sift_abi::{HostRel, HostSnap, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::frame::{global as pg_global, pg_result};
use sift_pg_f2_storage::storage::common::pg_rs_call_out;
super::host_fns! { unsafe
    pub fn sift_r3_host_snap_is_mvcc(snap: *mut HostSnap) -> bool => pg::sift_crt_pg_mvcc(snap.cast()) != 0;
    pub(crate) fn sift_r3_host_xid_mvcc_status(xid: u32, snap: *mut HostSnap, has_own_xid: bool) -> i32 => crate::crt::host::leaf::q_rt::xid_mvcc_stat(snap.cast(), i64::from(xid) | (i64::from(has_own_xid) << 32)) as i32;
    pub(crate) fn sift_r3_host_part_stripes() -> Result<*mut u8, sift_host::SiftError> => crate::crt::host::leaf::op_rt::part_stripes();
    pub(crate) fn sift_r3_host_part_append_slots() -> Result<*mut CAppendSlot, sift_host::SiftError> => crate::crt::host::leaf::op_rt::part_appends().map(|v| v.cast());
}
super::host_fns! {
    pub(crate) fn sift_r3_host_xid_foreign_status(xid: u32) -> i32 => crate::crt::host::leaf::q_rt::xid_foreign_stat(i64::from(xid)) as i32;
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
    let mut l = CMcLayout { total: 0, qoff: 0, qstride: 0, soff: 0 };
    unsafe { pg::sift_crt_pg_combiner_layout((&raw mut l).cast()) };
    l
}
pub unsafe fn sift_mc_init(mc: *mut u8, tranche_id: c_int) {
    let l = mc_layout();
    unsafe { sift_rs_r3_mc_init(mc, tranche_id, l.total, l.qoff, l.qstride) };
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
            *out = sift_rs_r3_mc_commit(mc.cast(), l.qoff, l.qstride, l.soff, rel, delta, CMcAdapter { publish, ctx });
            Ok(())
        })
    }
}

#[inline]
pub(crate) unsafe fn sift_r3_host_part_lock_release(rel: *mut HostRel, part_id: u32, kind: i32, mode: i32) {
    let packed = (i64::from(kind) << 32) | (i64::from(mode) & 0xFFFF_FFFF);
    unsafe {
        crate::crt::host::leaf::q_rt::part_lock_rel(
            rel.cast(),
            core::ptr::with_exposed_provenance(part_id as usize),
            packed,
        );
    }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_part_lock_mode_held(rel: *mut HostRel, part_id: u32, kind: i32, mode: i32) -> bool {
    let packed = (i64::from(kind) << 32) | (i64::from(mode) & 0xFFFF_FFFF);
    unsafe {
        crate::crt::host::leaf::q_rt::part_lock_mode_held(
            rel.cast(),
            core::ptr::with_exposed_provenance(part_id as usize),
            packed,
        ) != 0
    }
}
pub unsafe extern "C" fn sift_part_stripes() -> *mut c_void {
    unsafe {
        pg_global::result_out(ptr::null_mut::<u8>(), |out| {
            *out = sift_r3_host_part_stripes()?;
            Ok(())
        })
        .cast()
    }
}
pub unsafe extern "C" fn sift_part_lock_acquire(
    rel: *mut HostRel,
    part_id: u32,
    kind: c_int,
    mode: c_int,
    nowait: bool,
) -> bool {
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| sift_rs_r3_part_lock_acquire(rel, part_id, kind, mode, nowait, out, eb))
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut AtomicU64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_r3_part_append_counter(loc, part_id, false)?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_part_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |out| {
            *out = sift_rs_r3_part_appends_read(loc, part_id, false)?;
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_part_cd_append_counter(loc: *const CRelFileLocator, part_id: u32) -> *mut AtomicU64 {
    unsafe {
        pg_global::result_out(ptr::null_mut(), |out| {
            *out = sift_rs_r3_part_append_counter(loc, part_id, true)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_part_cd_appends(loc: *const CRelFileLocator, part_id: u32) -> u64 {
    unsafe {
        pg_global::result_out(0u64, |out| {
            *out = sift_rs_r3_part_appends_read(loc, part_id, true)?;
            Ok(())
        })
    }
}
pub unsafe fn sift_part_lock_held() -> bool {
    unsafe { pg::sift_crt_pg_lock_held() != 0 }
}
#[inline]
pub(crate) fn sift_r3_host_prng_range(lo: u64, hi: u64) -> u64 {
    unsafe { crate::crt::host::leaf::q_rt::prng_range((&raw const lo).cast(), (&raw const hi).cast()) }
}
#[inline]
pub(crate) unsafe fn sift_r3_host_meta_reads_get(meta: *const u8, kind: i32) -> CMetaReads {
    let mut out = CMetaReads { gen_id: 0, paid: 0 };
    unsafe { crate::crt::host::leaf::q_rt::meta_reads_get(meta, (&raw mut out).cast(), i64::from(kind)) };
    out
}
pub(crate) unsafe extern "C" fn sift_crt_reads_apply_meta(
    reads: *mut CMetaReads,
    items: *const CReadsPendingItem,
    n: c_int,
    scans: *mut CMetaReads,
) -> bool {
    unsafe { sift_rs_r3_reads_apply_meta(reads, items, n, scans) }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_reads_flush(
    index: *mut HostRel,
    wbuf_met: CReadsMetFn,
    marks_met: CReadsMetFn,
    scans: *mut CMetaReads,
) {
    unsafe { pg_result(index, || sift_rs_r3_reads_flush(index, wbuf_met, marks_met, scans)) };
}
super::host_fns! { unsafe
    pub(crate) fn sift_r3_host_part_lock_acquire(rel: *mut HostRel, part_id: u32, kind: i32, mode: i32, nowait: bool, out_ok: *mut bool, err: &mut SiftErrBuf) -> SiftStatus => super::write_out_res(out_ok, err, crate::crt::host::leaf::op_rt::part_lock_acq(rel.cast(), u64::from(part_id), u64::from(nowait), i64::from(kind), i64::from(mode)).map(|v| v != 0));
    pub(crate) fn sift_r3_host_reads_meta_update(index: *mut HostRel, items: &mut [CReadsPendingItem], scans: *mut CMetaReads) -> Result<(), sift_host::SiftError> => pg::sift_crt_pg_update_reads(index, items.as_mut_ptr().cast(), scans.cast(), items.len() as i64);
}
