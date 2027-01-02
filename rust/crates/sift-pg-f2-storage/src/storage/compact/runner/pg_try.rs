use crate::f2::storage::abi::base::{CExtent, CGranuleDesc};
pub use crate::f2::storage::abi::consts::{
    PG_EXCLUSIVE_LOCK, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE, SIFT_PART_COMPACT,
};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::lookup::route::CDerivedListBuildView;
use crate::storage::compact::runner::xform_log_api::sift_transform_dep_hint_end;
use core::ffi::{c_int, c_void};
use core::mem::needs_drop;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::pg::frame::pg_result_out;
use sift_pg_base::pg::xact;
use sift_pg_base::zero::FromZeros;
pub const SIFT_F2_LINEAGE_LOCK_BLKNO: u32 = 4_294_965_253;
pub use crate::f2::storage::abi::consts::SIFT_MAX_PART_LEVEL;
pub const SIFT_COMPACT_ADOPT_MAX: i64 = 1_073_741_823;
pub use crate::abi::SIFT_BUDGET_MAINT_MEM;
pub use crate::f2::consts::SIFT_BLCKSZ;
pub use sift_pg_table::types::{CSiftCompactGroup, CSiftCompactPolicy};
/// C-ABI mirror of `SiftCompactChain` (`src/col/f2/f2.h`, 64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactChain {
    pub policy: CSiftCompactPolicy,
    pub fold_gens: *const u64,
    pub nfold: c_int,
    pub dirty_time: u16,
    pub l0_crowded: bool,
    pub defer_l2_tiered: bool,
    pub rewrite_dead: bool,
    pub keep_dead: bool,
    pub _pad0: [u8; 2],
    pub mode: c_int,
    pub ranges: *mut c_void,
    pub rel: *mut HostRel,
    pub part_id: u64,
}
sift_pg_base::from_zeros!(CSiftCompactChain);
/// C-ABI mirror of `SiftCompactDead` (`src/col/f2/f2.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactDead {
    pub all: *mut *mut u64,
    pub settled: *mut *mut u64,
    pub committed: *mut *mut u64,
    pub stripped: u64,
    pub stream_len: u32,
    pub unsettled: bool,
    pub _pad: [u8; 3],
}
/// C-ABI mirror of `SiftCompactIn` (`src/col/f2/f2.h`, 416 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactIn {
    pub d: CSiftPartDesc,
    pub part: *mut CSiftPart,
    pub cx: *mut HostMemCtx,
    pub dir: *mut CGranuleDesc,
    pub ngranules: u32,
    pub g_lo: u32,
    pub g_hi: u32,
    pub _pad0: u32,
    pub grows: *mut u16,
    pub dead: CSiftCompactDead,
    pub remap: *mut c_void,
    pub share: bool,
    pub _pad1: [u8; 7],
}
pub use sift_pg_table::types::CSiftCompactBatch;
#[derive(Debug)]
pub struct CSiftCompactChunk {
    pub out: Vec<CSiftPartDesc>,
    pub derived: CDerivedListBuildView,
}
/// C-ABI mirror of `SiftCompactFold` (`src/col/f2/f2.h`, 88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCompactFoldCallbacks {
    pub open: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftPartitionEntry,
            *const CSiftPartDesc,
            c_int,
            *const u64,
            c_int,
            u64,
        ) -> *mut c_void,
    >,
    pub folded_leaves: Option<unsafe extern "C" fn(*mut c_void) -> *const bool>,
    pub folded_watermark: Option<unsafe extern "C" fn(*mut c_void) -> u64>,
    pub folded_part_digest: Option<unsafe extern "C" fn(*mut c_void, u64) -> u64>,
    pub folded_granule_state: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u64,
            u32,
            *mut u64,
            *mut u64,
            *mut u64,
            *mut *mut crate::f2::storage::compact::digest::CTransformColDigest,
            *mut u32,
        ) -> bool,
    >,
    pub folds_part: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub folds_granule: Option<unsafe extern "C" fn(*mut c_void, u64, u32) -> bool>,
    pub row_tids: Option<unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64, u32)>,
    pub prepare: Option<unsafe extern "C" fn(*mut c_void, u64, *const u8, *const CSiftPartDesc, c_int)>,
    pub commit: Option<
        unsafe extern "C" fn(
            *mut c_void,
            *const CSiftPartitionEntry,
            *const CSiftPartDesc,
            c_int,
            *const CSiftPartDesc,
            c_int,
            *mut c_void,
            *mut *mut CExtent,
            *mut c_int,
            *mut u64,
        ) -> bool,
    >,
    pub finish: Option<unsafe extern "C" fn(*mut c_void, bool, u32)>,
}
const _: () = assert!(core::mem::size_of::<CCompactFoldCallbacks>() == 88);
const _: () = assert!(core::mem::size_of::<CSiftCompactChain>() == 64);
const _: () = assert!(core::mem::size_of::<CSiftCompactDead>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactIn>() == 416);

#[unsafe(no_mangle)]
pub static mut sift_maint_par_commit_lock_ptr: *mut sift_pg_sys::pg::LWLock = core::ptr::null_mut();

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_maint_par_commit_lock() -> bool {
    unsafe {
        if sift_maint_par_commit_lock_ptr.is_null() {
            return false;
        }
        sift_pg_sys::pg::LWLockAcquire(sift_maint_par_commit_lock_ptr, sift_pg_sys::pg::LWLockMode::LW_EXCLUSIVE);
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C-unwind" fn sift_maint_par_commit_unlock(holdoff: u32) {
    unsafe {
        if sift_maint_par_commit_lock_ptr.is_null() {
            return;
        }
        let next = holdoff.saturating_add(1);
        if sift_pg_sys::pg::InterruptHoldoffCount < next {
            sift_pg_sys::pg::InterruptHoldoffCount = next;
        }
        sift_pg_sys::pg::LWLockRelease(sift_maint_par_commit_lock_ptr);
    }
}
use crate::f2::storage::compact::runner::f2cv_vac_op::sift_f2st_phase_visit;
#[inline]
pub(crate) fn sift_f2c_compact_visit(tag: c_int) {
    sift_f2st_phase_visit(75 + (tag - 30));
}
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_page_lock, sift_f2c_page_unlock, sift_f2c_rowbuf_caps,
};
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_NONE};
const SIFT_PARTENTRY_HAS_COL_DELTA_U32: u32 = 1 << 5;
#[inline]
pub(crate) fn rowbuf_row_cap() -> c_int {
    let (mut rows, mut elems) = (0, 0u32);
    sift_f2c_rowbuf_caps(&mut rows, &mut elems);
    rows
}
#[inline]
pub(crate) fn rowbuf_elem_cap() -> u32 {
    let (mut rows, mut elems) = (0, 0u32);
    sift_f2c_rowbuf_caps(&mut rows, &mut elems);
    elems
}
pub(crate) fn rowbuf_at_cap(r: &crate::f2::storage::abi::structs::CSiftRowBuf, extra_rows: c_int) -> bool {
    let (mut max_rows, mut max_elems) = (0, 0u32);
    sift_f2c_rowbuf_caps(&mut max_rows, &mut max_elems);
    let headroom = (max_elems / 16).min(1 << 20);
    if i64::from(r.n) + i64::from(extra_rows) >= i64::from(max_rows) {
        return true;
    }
    unsafe {
        for gi in 0..isize::from(r.ngroups) {
            let g = *r.groups.offset(gi) as usize;
            if *r.nelem.add(g) >= max_elems - headroom {
                return true;
            }
        }
    }
    false
}
pub(crate) fn part_zones_time_bounds(
    zones: &[crate::storage::abi::granule::CZone],
    ng: usize,
    time_cols: &[c_int; 2],
    tmin: &mut [i64; 2],
    tmax: &mut [i64; 2],
) -> u32 {
    let mut flags = 0;
    for (s, &tc) in time_cols.iter().enumerate() {
        if tc <= 0 {
            continue;
        }
        tmin[s] = i64::MAX;
        tmax[s] = i64::MIN;
        let start = (tc as usize - 1) * ng;
        for zone in &zones[start..start + ng] {
            if zone.flags & SIFT_ZONE_NONE == 0 {
                tmin[s] = tmin[s].min(zone.min);
                tmax[s] = tmax[s].max(zone.max);
            }
        }
        flags |= if s == 0 { SIFT_PART_FLAG_HAS_TIME0 } else { SIFT_PART_FLAG_HAS_TIME1 };
    }
    flags
}
fn read_tail(rel: &HostRel, e: &CSiftPartitionEntry) -> crate::f2::storage::abi::structs::CSiftPartTailView {
    let mut tail = FromZeros::new_zeroed();
    unsafe {
        crate::manifest::mf::rt_tail::sift_part_tail_read(rel.as_ptr(), core::ptr::from_ref(e).cast(), &mut tail)
    };
    tail
}
pub(crate) fn part_l0_head(rel: &HostRel, e: &CSiftPartitionEntry) -> u32 {
    {
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return e.l0_slab_blk;
        }
        read_tail(rel, e).l0_head
    }
}
pub fn part_pd_head(rel: &HostRel, e: &CSiftPartitionEntry) -> u32 {
    {
        if (e.flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return e.pend_del_blk;
        }
        read_tail(rel, e).pd_head
    }
}
pub fn part_has_col_delta(rel: &HostRel, e: &CSiftPartitionEntry) -> bool {
    {
        let flags = e.flags;
        if (flags & SIFT_PARTENTRY_HAS_COL_DELTA_U32) == 0 {
            return false;
        }
        if (flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return true;
        }
        read_tail(rel, e).has_col_delta
    }
}
pub fn pg_try_into_err<F: Copy + FnOnce()>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    const {
        assert!(!needs_drop::<F>());
    }
    unsafe { sift_pg_base::pg::pg_try_eb(err, f) }
}
pub fn pg_try<R, F: FnOnce() -> R>(f: F) -> Result<R, SiftError> {
    const {
        assert!(!needs_drop::<F>());
        assert!(!needs_drop::<R>());
    }
    // SAFETY: neither the closure nor its result has a destructor that a jump could skip.
    sift_pg_base::pg::pg_try_call(f)
}
#[inline]
pub fn pg_try_void<F: FnOnce()>(f: F) -> Result<(), SiftError> {
    pg_try(f)
}
#[inline]
pub fn run_pg_call<F: FnOnce() -> Result<(), SiftError>>(rel: Option<&HostRel>, f: F) {
    unsafe { pg_result(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), f) }
}
#[inline]
pub fn run_pg_call_out<R, F: FnOnce() -> Result<R, SiftError>>(rel: &HostRel, default: R, f: F) -> R {
    const {
        assert!(!needs_drop::<R>());
    }
    unsafe {
        pg_result_out(rel.as_ptr(), default, |out| {
            *out = f()?;
            Ok(())
        })
    }
}
#[inline]
pub fn run_pg_global_out<R, F: FnOnce() -> Result<R, SiftError>>(default: R, f: F) -> R {
    const {
        assert!(!needs_drop::<R>());
    }
    sift_pg_base::pg::frame::global::result_out(default, |out| {
        *out = f()?;
        Ok(())
    })
}
#[inline]
pub fn current_mcxt<'a>() -> &'a HostMemCtx {
    // SAFETY: backend thread always has a live CurrentMemoryContext.
    unsafe { sift_pg_base::pg::context(sift_pg_base::pg::mcxt_current()) }
}
#[inline]
pub fn switch_mcxt(cx: &HostMemCtx) -> McxtSwitchGuard {
    // SAFETY: caller ensures `cx` outlives the returned guard.
    unsafe { McxtSwitchGuard::switch(cx.as_ptr()) }
}
#[inline]
pub(crate) fn reset_mcxt(cx: &HostMemCtx) {
    // SAFETY: caller ensures no live references into `cx`.
    unsafe { crate::f2::storage::abi::base::sift_f2d_mcxt_reset(cx.as_ptr()) };
}
crate::pg_safe_fns! {
    #[inline]
    pub(crate) mem_cx_allocated(cx: &HostMemCtx, recurse: bool) -> usize => crate::f2::storage::compact::runner::f2cv_op::sift_f2c_mem_cx_allocated(cx.as_ptr(), recurse);
    #[inline]
    pub(crate) mem_used(mem: &mut sift_pg_base::abi::engine::CMemTracker) -> usize => (crate::host::bindings().crt.sift_mem_used)(mem);
    #[inline]
    pub(crate) xid_horizon_status(hc: &mut crate::host::CXidHorizonCache, xid: u32) -> c_int => (crate::host::bindings().crt.sift_xid_horizon_status)(hc, xid);
}
pub(crate) trait PartSpecExt {
    fn kinds_slice(&self) -> &[c_int];
    fn sort_cols_slice(&self) -> &[u16];
}
impl PartSpecExt for crate::f2::storage::abi::structs::CSiftPartSpec {
    #[inline]
    fn kinds_slice(&self) -> &[c_int] {
        // SAFETY: `kinds` holds `ncols` column kind entries.
        unsafe { sift_pg_base::guard::opt_slice(self.kinds, self.ncols.max(0) as usize) }
    }
    #[inline]
    fn sort_cols_slice(&self) -> &[u16] {
        // SAFETY: `sort_cols` holds `nsort` column indices.
        unsafe { sift_pg_base::guard::opt_slice(self.sort_cols, self.nsort.max(0) as usize) }
    }
}
pub(crate) trait ReleasedExt {
    fn release_list_safe(&mut self) -> sift_pg_core::sys::root::extent::ReleaseExtents<'_>;
}
impl ReleasedExt for sift_pg_core::sys::root::extent::SiftExtVec {
    #[inline]
    fn release_list_safe(&mut self) -> sift_pg_core::sys::root::extent::ReleaseExtents<'_> {
        // SAFETY: the extent vector is owned by this compaction or vacuum host.
        self.release_list()
    }
}
#[inline]
pub(crate) fn leak_slice<'a>(s: crate::host::HostBytes) -> &'a mut [u8] {
    // SAFETY: caller intends the host-allocated bytes to live until their memory context resets.
    unsafe { s.leak() }
}
#[inline]
pub(crate) fn mem_end(mem: &mut sift_pg_base::abi::engine::CMemTracker) {
    // SAFETY: `mem` is a live memory tracker being finalized.
    unsafe { (crate::host::bindings().crt.sift_mem_end)(mem) };
}
/* ---- RAII Drop guards ---- */
pub(crate) use sift_pg_base::pg::PgMcxtGuard as McxtSwitchGuard;
pub(crate) struct PageLockGuard<'a> {
    rel: &'a HostRel,
    blkno: u32,
}
impl<'a> PageLockGuard<'a> {
    pub(crate) fn acquire(rel: &'a HostRel, blkno: u32, nowait: bool) -> Result<Option<Self>, SiftError> {
        let got = { pg_try(move || sift_f2c_page_lock(rel, blkno, nowait))? };
        Ok(got.then(|| Self { rel, blkno }))
    }
}
impl Drop for PageLockGuard<'_> {
    fn drop(&mut self) {
        sift_f2c_page_unlock(self.rel, self.blkno);
    }
}
pub(crate) struct CommitLockGuard {
    holdoff: u32,
}
impl CommitLockGuard {
    pub(crate) fn acquire() -> Option<Self> {
        unsafe {
            let holdoff = xact::interrupt_holdoff_count();
            if sift_maint_par_commit_lock() { Some(Self { holdoff }) } else { None }
        }
    }
}
impl Drop for CommitLockGuard {
    fn drop(&mut self) {
        unsafe { sift_maint_par_commit_unlock(self.holdoff) };
    }
}
pub(crate) struct DepHintGuard;
impl Drop for DepHintGuard {
    fn drop(&mut self) {
        sift_transform_dep_hint_end();
    }
}

pub fn sift_col_delta_fold_gens(
    rel: &HostRel,
    e: &CSiftPartitionEntry,
    parts: &[CSiftPartDesc],
    horizon: u64,
    all: bool,
    out: &mut [core::mem::MaybeUninit<u64>],
) -> c_int {
    assert_eq!(out.len(), parts.len());
    crate::host::sift_col_delta_fold_gens(crate::host::SiftColDeltaFoldGensArgs {
        r: rel.as_ptr().cast(),
        e: core::ptr::from_ref(e).cast(),
        p: parts.as_ptr().cast(),
        np: parts.len() as c_int,
        hz: sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        fs: all,
        g: out.as_mut_ptr().cast(),
        ng: 0,
    })
}
pub fn sift_col_delta_gc(
    rel: &HostRel,
    part_id: u64,
    key_lo: &sift_f2_manifest::BoundBytes,
    horizon: u64,
) -> crate::host::CSiftColDeltaGc {
    unsafe {
        crate::host::sift_col_delta_gc(
            rel.as_ptr().cast(),
            part_id,
            key_lo.as_ptr(),
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        )
    }
}
