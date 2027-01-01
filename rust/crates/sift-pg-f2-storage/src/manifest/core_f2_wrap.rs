use crate::f2::storage::compact::runner::vac::req_plan_api::maint_request;

use crate::manifest::core_f2::*;
use crate::manifest::core_f2::{
    Cf2Blocks, Cf2Fence, Cf2MetaPage, Cf2Point, Cf2ReuseLog, Cf2TryRelation, Cf2WalFinish, Cf2WalRegister, Cf2WalStart,
    PeekPage, PeekPhase, PeekReport, PeekRuntime,
};
use crate::manifest::page::Page;
use crate::manifest::pg_io::CSiftXlog;
use core::ffi::{CStr, c_int};

use sift_abi::HostRel;
use sift_abi::pg::INVALID_BUFFER;
use sift_f2_fsm::wire::SiftFsmExtent;
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg_leaf;
use sift_pg_sys::pg::{GetCurrentSubTransactionId, GetCurrentTimestamp, GetTopFullTransactionIdIfAny};
use sift_pg_sys::pg::{IsTransactionState, UnlockReleaseBuffer};
const SIFT_F2_LOAD_LOCK_BLKNO: u32 = 0xFFFF_F801;
use crate::abi::consts::SIFT_F2_VACUUM_READ_LOCK_BLKNO;
use crate::f2::manifest::common::EXCLUSIVE_LOCK;
/* ---- `pg_io` wrappers (`sift_f2_pg_*`) ---- */
#[inline]
pub(crate) fn lock_meta(rel: &HostRel, lockmode: c_int) -> Result<Cf2MetaPage, SiftError> {
    let mut a = pg_leaf!(Cf2MetaPage; p0:rel.as_ptr(), i0:i64::from(lockmode));
    unsafe { a.try_call() }?;
    Ok(a)
}
pub fn sift_f2_pg_col_meta_read_try(rel: &HostRel) -> Result<SiftColMetaPageData, SiftError> {
    crate::storage::root::rel::meta_ops::read_meta_inner(rel)
}
#[inline]
pub unsafe fn sift_f2_pg_buf_unlock_release(buf: i32) {
    if buf != INVALID_BUFFER {
        unsafe { UnlockReleaseBuffer(buf) };
    }
}
#[inline]
pub(crate) unsafe fn pinned_page(buf: i32) -> PeekPage {
    let mut a = pg_leaf!(PeekPage; i0: i64::from(buf));
    unsafe { a.read() };
    a
}
pub unsafe fn sift_f2_pg_buf_page<'a>(buf: i32) -> &'a Page {
    unsafe { &*pinned_page(buf).p0.cast() }
}
#[inline]
pub unsafe fn sift_f2_pg_buf_blkno(buf: i32) -> u32 {
    unsafe { BufferGetBlockNumber(buf) }
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_start_try(rel: Option<&HostRel>, x: &mut CSiftXlog) -> Result<(), SiftError> {
    let mut a = Cf2WalStart {
        p1: core::ptr::from_mut(x).cast(),
        p0: rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast(),
    };
    unsafe { a.try_call() }
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_register_try(x: &mut CSiftXlog, buf: i32, flags: c_int) -> Result<&mut Page, SiftError> {
    let mut a = pg_leaf!(Cf2WalRegister; p0: core::ptr::from_mut(x), i1: i64::from(flags), i0: i64::from(buf));
    unsafe {
        a.try_call()?;
        Ok(&mut *a.p1.cast())
    }
}
#[inline]
pub unsafe fn sift_f2_pg_xlog_finish_try(x: &mut CSiftXlog) -> Result<(), SiftError> {
    let mut a = Cf2WalFinish { p0: core::ptr::from_mut(x).cast() };
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2_pg_xlog_abort(x: &mut CSiftXlog) {
    unsafe { sift_xlog_abort(x) };
}
#[inline]
pub(crate) fn sift_f2_pg_xlog_release_except(x: &mut CSiftXlog, keep_buf: i32) {
    if keep_buf != 0 {
        sift_f2_pg_phase_visit(2);
    }
    unsafe {
        let xr = &mut *x;
        for i in 0..xr.n.max(0) as usize {
            if xr.buf[i] != keep_buf {
                UnlockReleaseBuffer(xr.buf[i]);
            }
        }
        xr.n = 0;
    }
}
/// Checks the header of a page that belongs to no part.
pub(crate) fn sift_f2_pg_page_expect(rel: &HostRel, page: &Page, blk: u32, ptype: u16) -> Result<(), SiftError> {
    crate::manifest::rt::io_meta::page_expect_snap_inner(rel, page, blk, ptype, 0, 0, 0)
}
#[inline]
pub fn sift_f2_pg_page_expect_try(
    rel: &HostRel,
    page: &[u8; sift_f2_wire::page::BLCKSZ],
    blk: u32,
    ptype: u16,
    generation: u64,
    part_id: u32,
) -> Result<(), SiftError> {
    crate::manifest::rt::io_meta::page_expect_snap_inner(rel, page, blk, ptype, generation, part_id, 0)
}
pub fn rel_nblocks(rel: &HostRel) -> Result<u32, SiftError> {
    let mut a = pg_leaf!(Cf2Blocks; p0: rel.as_ptr());
    // SAFETY: the request names an open relation.
    unsafe { a.try_call() }?;
    Ok(a.n0)
}
pub(crate) fn sift_f2_pg_rel_is_index(rel: &HostRel) -> bool {
    rel.is_index()
}
pub fn sift_f2_pg_rel_needs_wal(rel: &HostRel) -> bool {
    rel.needs_wal()
}
pub(crate) fn sift_f2_pg_rel_is_derived(rel: &HostRel) -> bool {
    rel.is_index() && (crate::host::bindings().preagg.sift_am_is_derived)(rel.access_method())
}
pub(crate) fn sift_f2_pg_rel_is_new_file(rel: &HostRel) -> bool {
    let made = rel.made_here();
    made.relation || made.current_file
}
pub(crate) fn sift_f2_pg_rel_can_sweep(rel: &HostRel) -> bool {
    let made = rel.made_here();
    !(sift_f2_pg_recovery() || made.relation || made.first_file)
        && (!rel.is_index() || rel.index().is_some_and(|index| index.ready))
}
#[inline]
pub(crate) fn sift_f2_pg_recovery() -> bool {
    unsafe { RecoveryInProgress() }
}
#[inline]
pub(crate) fn sift_f2_pg_now_us() -> i64 {
    GetCurrentTimestamp()
}
#[inline]
pub(crate) fn sift_f2_pg_top_fxid() -> u64 {
    GetTopFullTransactionIdIfAny().value
}
#[inline]
pub(crate) fn sift_f2_pg_f24_write_allowed() -> bool {
    sift_f24_ext_write_allowed()
}
#[inline]
pub(crate) fn sift_f2_pg_format_version() -> c_int {
    cf2_env_flags().i0 as i32
}
#[inline]
pub(crate) fn sift_f2_pg_standby_conflicts() -> bool {
    (cf2_env_flags().n0 & 32) != 0
}
#[inline]
pub(crate) fn sift_f2_pg_is_foreground() -> bool {
    (cf2_env_flags().n0 & 1) != 0
}
#[inline]
pub(crate) fn sift_f2_pg_xid_unassignable() -> bool {
    unsafe { sift_xid_unassignable() }
}
#[inline]
pub(crate) fn sift_f2_pg_feedback_horizon() -> u64 {
    (crate::host::bindings().crt.sift_standby_feedback_horizon)().value
}
#[inline]
pub(crate) fn sift_f2_pg_note_block0_x(which: c_int) {
    let mut a = pg_leaf!(PeekRuntime; n0: 2, i0: i64::from(which));
    unsafe { a.read() };
}
/// Runs the test action that is set for this point.
pub fn sift_f2_pg_point(name: &CStr) -> Result<(), SiftError> {
    let mut a = Cf2Point { p0: name.as_ptr().cast_mut().cast() };
    // SAFETY: the name outlives the call.
    unsafe { a.try_call() }
}
#[inline]
pub(crate) fn sift_f2_pg_phase_visit(which: c_int) {
    let mut a = PeekPhase { n1: which as u32, n0: 0 };
    unsafe { a.read() };
}
/// The transactions that readers can still see.
#[derive(Copy, Clone, Debug)]
pub(crate) struct ReaderHorizon {
    pub oldest: u64,
    pub vacuum_reading: bool,
    pub standby_lag: u64,
}
pub(crate) fn sift_f2_pg_horizon(rel: &HostRel) -> Result<ReaderHorizon, SiftError> {
    // SAFETY: the relation is open.
    let (mut oldest, own_fence) = unsafe {
        let oldest = sift_pg_base::pg::pg_try_call(|| (crate::host::bindings().crt.sift_horizon)(rel.as_ptr()).value)?;
        (crate::host::bindings().scope.sift_f2s_bridge_attach)();
        (oldest, (crate::host::bindings().crt.sift_horizon_vacuum_reading_other)(rel.as_ptr())?)
    };
    if let Some(fence @ 1..) = own_fence {
        oldest = oldest.min(fence);
    }
    let standby_lag = if (crate::host::bindings().f1.sift_maint_standby_streams)() {
        sift_f2_pg_standby_safe_horizon(rel)?
    } else {
        0
    };
    Ok(ReaderHorizon { oldest, vacuum_reading: own_fence.is_none(), standby_lag })
}
pub(crate) fn sift_f2_pg_standby_safe_horizon(rel: &HostRel) -> Result<u64, SiftError> {
    // SAFETY: the relation is open.
    unsafe {
        sift_pg_base::pg::pg_try_call(|| (crate::host::bindings().maint.sift_standby_safe_horizon)(rel.as_ptr(), false))
    }
}
pub(crate) fn sift_f2_pg_wal_conflict(rel: &HostRel, fxid: u64) -> Result<(), SiftError> {
    let no_block = sift_abi::pg::INVALID_BLOCK_NUMBER;
    let log = || unsafe { (crate::host::bindings().crt.sift_wal_snapshot_conflict)(rel.as_ptr(), no_block, fxid) };
    // SAFETY: the relation is open.
    unsafe { sift_pg_base::pg::pg_try_call(log) }.map(|_| ())
}
pub(crate) fn sift_f2_pg_struct_reuse_log(rel: &HostRel, reused: &[SiftFsmExtent]) -> Result<(), SiftError> {
    let mut a = Cf2ReuseLog { p1: reused.as_ptr().cast_mut().cast(), p0: rel.as_ptr().cast(), n0: reused.len() as u32 };
    // SAFETY: the relation is open, and the pointer and the count name one slice.
    unsafe { a.try_call() }
}
pub(crate) fn sift_f2_pg_struct_epoch_floor(rel: &HostRel) -> u64 {
    // SAFETY: the relation is open.
    unsafe { (crate::host::bindings().crt.sift_struct_epoch_floor)(rel.as_ptr()) }
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_advance(prev: u64) -> u64 {
    unsafe { (crate::host::bindings().crt.sift_struct_epoch_advance)(prev) }
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_attach() -> Result<bool, sift_host::SiftError> {
    (crate::host::bindings().crt.sift_struct_epoch_attach)()
}
#[inline]
pub(crate) fn sift_f2_pg_struct_epoch_bump_stat(kind: c_int) {
    let mut a = pg_leaf!(PeekRuntime; n0: if kind == 1 { 3 } else { 4 });
    unsafe { a.read() };
}
pub(crate) fn sift_f2_pg_meta_memo_inval(rel: &HostRel) {
    // SAFETY: the relation is open.
    unsafe { (crate::host::bindings().crt.sift_meta_memo_inval)(rel.as_ptr()) };
}
pub(crate) fn sift_f2_pg_maint_request(rel: &HostRel, derived: bool) -> Result<(), SiftError> {
    let kind = if derived {
        sift_pg_base::abi::consts::SIFT_MK_DERIVED_REFRESH as i32
    } else {
        crate::f2::consts::SIFT_MK_TAIL_SHRINK
    };
    maint_request(rel, kind, None).map(|_| ())
}
/// The fence of a free run that readers of an older structure can still reach.
pub(crate) fn sift_f2_pg_bridge_fence(rel: &HostRel, start: u32, nblocks: u32, fxid: u64) -> Result<u64, SiftError> {
    let mut a = pg_leaf!(Cf2Fence; p0: rel.as_ptr(), n1: nblocks, n0: start, u0: fxid);
    // SAFETY: the relation is open.
    unsafe { a.try_call() }?;
    Ok(a.u1)
}
pub(crate) fn sift_f2_pg_log(level: c_int, msg: &CStr) {
    let mut a = pg_leaf!(PeekReport; n0: if level == 0 { 0 } else { 1 }, p0: msg.as_ptr().cast_mut());
    // SAFETY: the text outlives the call.
    unsafe { a.read() };
}
#[inline]
pub(crate) fn sift_f2_pg_register_alloc_cbs(
    xact_cb: unsafe extern "C" fn(c_int),
    subxact_cb: unsafe extern "C" fn(bool, u32, u32),
    exit_cb: unsafe extern "C" fn(bool),
) {
    unsafe { sift_cf2_rt_register_alloc_cbs(xact_cb, subxact_cb, exit_cb) };
}
#[inline]
pub(crate) fn sift_f2_pg_in_xact() -> bool {
    IsTransactionState()
}
#[inline]
pub(crate) fn sift_f2_pg_cur_subxid() -> u32 {
    if IsTransactionState() { GetCurrentSubTransactionId() } else { 0 }
}
/// The locks of a sweep: the relation, and the page that a load locks.
#[derive(Debug)]
pub(crate) struct SweepLock<'r> {
    rel: &'r HostRel,
    took_relation: bool,
    took_load: bool,
}
impl<'r> SweepLock<'r> {
    /// Takes the locks without waiting. `None` means that somebody else works on the relation.
    pub(crate) fn try_take(rel: &'r HostRel) -> Result<Option<Self>, SiftError> {
        // SAFETY: the relation is open.
        let had_relation = unsafe { CheckRelationLockedByMe(rel.as_ptr(), EXCLUSIVE_LOCK, true) };
        if !had_relation {
            let mut a = pg_leaf!(Cf2TryRelation; p0: rel.as_ptr());
            a.b1 = false;
            // SAFETY: the relation is open.
            unsafe { a.try_call() }?;
            if !a.b0 {
                return Ok(None);
            }
        }
        let mut lock = Self { rel, took_relation: !had_relation, took_load: false };
        lock.took_load = lock.try_page(SIFT_F2_LOAD_LOCK_BLKNO)?;
        if !lock.took_load || !lock.try_page(SIFT_F2_VACUUM_READ_LOCK_BLKNO)? {
            return Ok(None);
        }
        lock.unlock_page(SIFT_F2_VACUUM_READ_LOCK_BLKNO);
        Ok(Some(lock))
    }
    fn try_page(&self, blk: u32) -> Result<bool, SiftError> {
        use sift_pg_base::pg::externs::ConditionalLockPage;
        // SAFETY: the relation is open.
        unsafe { sift_pg_base::pg::pg_try_call(|| ConditionalLockPage(self.rel.as_ptr(), blk, EXCLUSIVE_LOCK)) }
    }
    fn unlock_page(&self, blk: u32) {
        // SAFETY: the relation is open, and this lock holds the page.
        unsafe { UnlockPage(self.rel.as_ptr(), blk, EXCLUSIVE_LOCK) };
    }
}
impl Drop for SweepLock<'_> {
    fn drop(&mut self) {
        if self.took_load {
            self.unlock_page(SIFT_F2_LOAD_LOCK_BLKNO);
        }
        if self.took_relation {
            // SAFETY: the relation is open, and this lock holds it.
            unsafe { UnlockRelation(self.rel.as_ptr(), EXCLUSIVE_LOCK) };
        }
    }
}
