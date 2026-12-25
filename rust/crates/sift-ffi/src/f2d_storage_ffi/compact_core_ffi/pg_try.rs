//! Shared `PG_TRY` trampoline (`sift_f2c_call_try`), `pg_rs_call` helpers, RAII
//! `Drop` guards, and C-ABI struct mirrors for Shard-1 compaction/drop/vacuum modules.

use core::ffi::{c_char, c_int, c_void};
use core::mem::needs_drop;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::{
    CExtent, CGranuleDesc, sift_f2d_mcxt_delete, sift_f2d_mcxt_switch,
};
use crate::f2d_storage_ffi::abi_structs::{
    CSiftCompactCut, CSiftPart, CSiftPartDesc, CSiftPartSpec, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::xform_draft_ffi::CSiftTransformDraft;
use crate::f2d_storage_ffi::xform_log_ffi::CSiftTransformPrepared;
use crate::r3_core_ffi::memtrack::sift_mem_delete_release;
use crate::r3_core_ffi::part_lock::sift_part_lock_release;
use crate::r3_f2_pc_ffi::{pg_rs_call, pg_rs_call_out};

use super::xform_log_api::sift_transform_dep_hint_end;

pub const SIFT_PART_CHANGE: c_int = 20986;
pub const SIFT_PART_COMPACT: c_int = 20988;
pub const PG_EXCLUSIVE_LOCK: c_int = 7;
pub const SIFT_F2_SPLIT_LOCK_BLKNO: u32 = 4_294_965_251;
pub const SIFT_F2_LINEAGE_LOCK_BLKNO: u32 = 4_294_965_253;
pub const SIFT_MAX_PART_LEVEL: u8 = 2;
pub const SIFT_COMPACT_ADOPT_MAX: i64 = 1_073_741_823;
pub const SIFT_BUDGET_MAINT_MEM: c_int = 2;
pub const SIFT_BLCKSZ: usize = 8192;

/// C-ABI mirror of `SiftCompactGroup` (`src/col/f2/compact/compact.h`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactGroup {
    pub gens: *mut u64,
    pub output_bytes: u64,
    pub n: c_int,
    pub join: bool,
    pub drain_l1: bool,
    pub keep_level: bool,
    pub _pad: u8,
}

/// C-ABI mirror of `SiftCompactPolicy` (`src/col/f2/compact/compact.h`, 16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftCompactPolicy {
    pub l0_threshold: c_int,
    pub _pad: u32,
    pub dead_scale: f64,
}

/// C-ABI mirror of `SiftCompactChain` (`src/col/f2/compact/compact.h`, 64 bytes).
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
    pub rel: *mut c_void,
    pub part_id: u64,
}

/// C-ABI mirror of `SiftCompactDead` (`src/col/f2/compact/compact.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactDead {
    pub all: *mut *mut u64,
    pub settled: *mut *mut u64,
    pub committed: *mut *mut u64,
    pub stripped: u64,
    pub stream_len: u32,
    pub unsettled: bool,
    pub _pad: [u8; 3],
}

/// C-ABI mirror of `SiftCompactIn` (`src/col/f2/compact/compact.h`, 416 bytes).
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

/// C-ABI mirror of `SiftCompactSlice` (`src/col/f2/compact/compact.h`, 40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactSlice {
    pub part: *const CSiftPartDesc,
    pub dir: *const CGranuleDesc,
    pub rows: *const u16,
    pub count: u32,
    pub lo: u32,
    pub hi: u32,
    pub _pad: u32,
}

/// C-ABI mirror of `SiftCompactBatch` (`src/col/f2/compact/batch.h`, 208 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactBatch {
    pub rel: *mut c_void,
    pub entry: *const CSiftPartitionEntry,
    pub spec: *const CSiftPartSpec,
    pub cut: CSiftCompactCut,
    pub horizon: u64,
    pub list: *mut c_void,
    pub outputs: *mut c_void,
    pub stripped: u64,
    pub committed: bool,
    pub changed: bool,
    pub plan_rewrites: bool,
    pub _pad0: [u8; 5],
    pub bridge_slots: *mut c_void,
    pub xforms: *mut CSiftTransformDraft,
    pub nxforms: c_int,
    pub xforms_cap: c_int,
    pub xform_prep: CSiftTransformPrepared,
    pub xform_cx: *mut HostMemCtx,
}

/// C-ABI mirror of `SiftCompactChunk` (`src/col/f2/compact/batch.h`, 296 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactChunk {
    pub out: *mut CSiftPartDesc,
    pub nout: c_int,
    pub _pad: u32,
    pub derived: [u8; 280],
}

/// C-ABI mirror of `SiftCompactFold` (`src/col/f2/compact/compact.h`, 96 bytes).
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CSiftCompactFold {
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
            *mut *mut crate::f2d_storage_ffi::compact_digest_ffi::CTransformColDigest,
            *mut u32,
        ) -> bool,
    >,
    pub folds_part: Option<unsafe extern "C" fn(*mut c_void, u64) -> bool>,
    pub folds_granule: Option<unsafe extern "C" fn(*mut c_void, u64, u32) -> bool>,
    pub apply: Option<
        unsafe extern "C" fn(
            *mut c_void,
            u64,
            u32,
            u32,
            *mut c_void,
            *mut *mut CExtent,
            *mut c_int,
        ),
    >,
    pub row_tids: Option<unsafe extern "C" fn(*mut c_void, u64, u32, *mut u64, u32)>,
    pub prepare:
        Option<unsafe extern "C" fn(*mut c_void, u64, *const u8, *const CSiftPartDesc, c_int)>,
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

const _: () = assert!(core::mem::size_of::<CSiftCompactFold>() == 96);

/// Opaque 280-byte ABI value buffer for `SiftDerivedListBuildView`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CDerivedBuildViewBuf(pub [u64; 35]);

const _: () = assert!(core::mem::size_of::<CDerivedBuildViewBuf>() == 280);
const _: () = assert!(core::mem::size_of::<CSiftCompactGroup>() == 24);
const _: () = assert!(core::mem::size_of::<CSiftCompactPolicy>() == 16);
const _: () = assert!(core::mem::size_of::<CSiftCompactChain>() == 64);
const _: () = assert!(core::mem::size_of::<CSiftCompactDead>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactIn>() == 416);
const _: () = assert!(core::mem::size_of::<CSiftCompactSlice>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactBatch>() == 208);
const _: () = assert!(core::mem::size_of::<CSiftCompactChunk>() == 296);

unsafe extern "C" {
    fn sift_f2c_call_try(
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_maint_par_commit_lock() -> bool;
    pub(crate) fn sift_maint_par_commit_unlock(holdoff: u32);
    fn sift_f2st_phase_visit(which: c_int);
}

#[inline]
pub(crate) unsafe fn sift_f2c_compact_visit(tag: c_int) {
    unsafe { sift_f2st_phase_visit(75 + (tag - 30)) };
}
pub(crate) use crate::f2d_storage_ffi::compact_core_ffi::f2cv_op::{
    sift_f2c_gate, sift_f2c_holdoff_count, sift_f2c_interrupts_hold, sift_f2c_page_lock,
    sift_f2c_page_unlock, sift_f2c_rowbuf_caps,
};

use super::rust_deps::sift_part_tail_read;

use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_NONE};

const SIFT_PARTENTRY_TAIL_BACKED: u32 = 1 << 8;
const SIFT_PARTENTRY_HAS_COL_DELTA_U32: u32 = 1 << 5;

/// Shared C-ABI trampoline passing `sift_compact_filter_row` to `sift_rowbuf_drop_if`.
///
/// # Safety
/// Caller upholds `sift_compact_filter_row` preconditions for `rb`, `r`, and `arg`.
pub(crate) unsafe extern "C" fn compact_filter_row_tramp(
    rb: *mut crate::f2_part_l0_ffi::rowbuf_sort::SiftRowBuf,
    r: c_int,
    arg: *mut c_void,
) -> bool {
    // SAFETY: forwards to `sift_compact_filter_row`.
    unsafe { crate::f2d_storage_ffi::compact_walk_api::sift_compact_filter_row(rb.cast(), r, arg) }
}

/// Rust port of `static inline sift_rowbuf_row_cap()`.
#[inline]
pub(crate) fn rowbuf_row_cap() -> c_int {
    let (mut rows, mut elems) = (0, 0u32);
    // SAFETY: reads effective rowbuf limits.
    unsafe { sift_f2c_rowbuf_caps(&mut rows, &mut elems) };
    rows
}

/// Rust port of `static inline sift_rowbuf_elem_cap()`.
#[inline]
pub(crate) fn rowbuf_elem_cap() -> u32 {
    let (mut rows, mut elems) = (0, 0u32);
    // SAFETY: reads effective rowbuf limits.
    unsafe { sift_f2c_rowbuf_caps(&mut rows, &mut elems) };
    elems
}

/// Rust port of `static inline sift_rowbuf_at_cap()`.
///
/// # Safety
/// `rb` must point to a valid `CSiftRowBuf`.
pub(crate) unsafe fn rowbuf_at_cap(
    rb: *const crate::f2d_storage_ffi::abi_structs::CSiftRowBuf,
    extra_rows: c_int,
) -> bool {
    let (mut max_rows, mut max_elems) = (0, 0u32);
    // SAFETY: reads rowbuf limits and checks `rb` counts.
    unsafe {
        sift_f2c_rowbuf_caps(&mut max_rows, &mut max_elems);
        let headroom = (max_elems / 16).min(1 << 20);
        let r = &*rb;
        if i64::from(r.n) + i64::from(extra_rows) >= i64::from(max_rows) {
            return true;
        }
        for gi in 0..isize::from(r.ngroups) {
            let g = *r.groups.offset(gi) as usize;
            if *r.nelem.add(g) >= max_elems - headroom {
                return true;
            }
        }
        false
    }
}

/// Rust port of `static inline sift_part_zones_time_bounds()`.
///
/// # Safety
/// `zones` holds 24-byte `SiftZone` entries; `time_cols`, `tmin`, `tmax` hold 2 entries.
pub(crate) unsafe fn part_zones_time_bounds(
    zones: *const c_void,
    ng: u32,
    cstride: usize,
    gstride: usize,
    time_cols: *const c_int,
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32 {
    let mut flags = 0u32;
    let base = zones.cast::<u8>();
    // SAFETY: reads 24-byte `SiftZone` (`min: i64 @ 0, max: i64 @ 8, flags: u32 @ 20`).
    unsafe {
        for s in 0..2usize {
            let tc = *time_cols.add(s);
            if tc <= 0 {
                continue;
            }
            *tmin.add(s) = i64::MAX;
            *tmax.add(s) = i64::MIN;
            for g in 0..ng as usize {
                let idx = (tc as usize - 1) * cstride + g * gstride;
                let zp = base.add(idx * 24);
                let zflags = *zp.add(20).cast::<u32>();
                if (zflags & SIFT_ZONE_NONE) == 0 {
                    let zmin = *zp.cast::<i64>();
                    let zmax = *zp.add(8).cast::<i64>();
                    *tmin.add(s) = (*tmin.add(s)).min(zmin);
                    *tmax.add(s) = (*tmax.add(s)).max(zmax);
                }
            }
            flags |= if s == 0 {
                SIFT_PART_FLAG_HAS_TIME0
            } else {
                SIFT_PART_FLAG_HAS_TIME1
            };
        }
    }
    flags
}

/// Rust port of `static inline sift_part_l0_head()`.
///
/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn part_l0_head(rel: *mut c_void, e: *const CSiftPartitionEntry) -> u32 {
    // SAFETY: reads legacy field or tail page via `sift_part_tail_read`.
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return (*e).l0_slab_blk;
        }
        let mut tv: crate::f2d_storage_ffi::abi_structs::CSiftPartTailView = core::mem::zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.l0_head
    }
}

/// Rust port of `static inline sift_part_pd_head()`.
///
/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn part_pd_head(rel: *mut c_void, e: *const CSiftPartitionEntry) -> u32 {
    // SAFETY: reads legacy field or tail page via `sift_part_tail_read`.
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return (*e).pend_del_blk;
        }
        let mut tv: crate::f2d_storage_ffi::abi_structs::CSiftPartTailView = core::mem::zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.pd_head
    }
}

/// Rust port of `static inline sift_part_has_col_delta()`.
///
/// # Safety
/// `rel` and `e` must be valid.
pub(crate) unsafe fn part_has_col_delta(rel: *mut c_void, e: *const CSiftPartitionEntry) -> bool {
    // SAFETY: checks flag and tail view when tail-backed.
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA_U32) == 0 {
            return false;
        }
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return true;
        }
        let mut tv: crate::f2d_storage_ffi::abi_structs::CSiftPartTailView = core::mem::zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.has_col_delta
    }
}

/// Executes a `Copy` closure `f` inside C `SIFT_HOST_TRY`, writing any caught PG
/// error straight into `err` and returning its `SiftStatus`.
///
/// # Safety
/// Must be called while an outer `SiftFfiFrame` is active; `err` must be valid.
pub(crate) unsafe fn pg_try_into_err<F: Copy + FnOnce()>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    const {
        assert!(!needs_drop::<F>());
    }
    unsafe extern "C" fn tramp<F: Copy + FnOnce()>(arg: *mut c_void) {
        // SAFETY: `arg` points to stack-allocated `F` in `pg_try_into_err`.
        let func = unsafe { *arg.cast::<F>() };
        func();
    }
    let mut f = f;
    // SAFETY: `sift_f2c_call_try` runs `tramp` inside `SIFT_HOST_TRY`.
    unsafe { sift_f2c_call_try(tramp::<F>, (&raw mut f).cast(), err) }
}

/// Executes a `Copy` closure `f` inside C `SIFT_HOST_TRY` (`sigsetjmp`).
///
/// Compile-time assertions guarantee ZERO `Drop` values exist inside the
/// trampoline frame, so a PostgreSQL `ereport(ERROR)` (`siglongjmp`) never
/// skips a Rust destructor.
///
/// # Safety
/// Must be called while an outer `SiftFfiFrame` is active (e.g. inside
/// `run_pg_call` / `run_pg_call_out` / `ffi_guard!`).
pub(crate) unsafe fn pg_try<R, F>(f: F) -> Result<R, SiftError>
where
    R: Copy,
    F: Copy + FnOnce() -> R,
{
    const {
        assert!(!needs_drop::<F>());
        assert!(!needs_drop::<R>());
    }
    #[repr(C)]
    struct State<R, F> {
        f: F,
        out: Option<R>,
    }
    unsafe extern "C" fn tramp<R: Copy, F: Copy + FnOnce() -> R>(arg: *mut c_void) {
        // SAFETY: `arg` points to stack-allocated `State<R, F>` in `pg_try`.
        let st = unsafe { &mut *arg.cast::<State<R, F>>() };
        let func = st.f;
        st.out = Some(func());
    }
    let mut state = State { f, out: None };
    let mut eb = SiftErrBuf::default();
    // SAFETY: `sift_f2c_call_try` runs `tramp` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_f2c_call_try(tramp::<R, F>, (&raw mut state).cast(), &mut eb) };
    if st != SiftStatus::Ok {
        return Err(err_from_buf(st, &eb));
    }
    match state.out {
        Some(v) => Ok(v),
        None => Err(err_from_buf(SiftStatus::ErrHostPropagate, &eb)),
    }
}

/// Void variant of `pg_try`.
///
/// # Safety
/// Same as `pg_try`.
#[inline]
pub(crate) unsafe fn pg_try_void<F: Copy + FnOnce()>(f: F) -> Result<(), SiftError> {
    // SAFETY: forwards to `pg_try`.
    unsafe { pg_try(f) }
}

fn guard_res<R: Copy, F: FnOnce() -> Result<R, SiftError>>(
    out: *mut R,
    err: *mut SiftErrBuf,
    f: F,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let v = f()?;
        // SAFETY: `out` is a valid stack pointer from `pg_rs_call_out`.
        unsafe { *out = v };
        Ok(())
    })
}

fn guard_unit<F: FnOnce() -> Result<(), SiftError>>(err: *mut SiftErrBuf, f: F) -> SiftStatus {
    crate::ffi_guard!(err, { f() })
}

/// Top-level `pg_rs_call` wrapper that runs `f` inside `ffi_guard!` and raises
/// any error only after all Rust `Drop` locals in `f` have been dropped.
///
/// # Safety
/// Caller must hold ZERO live `Drop` locals in the calling C-ABI entrypoint.
#[inline]
pub(crate) unsafe fn run_pg_call<F: FnOnce() -> Result<(), SiftError>>(rel: *mut c_void, f: F) {
    let mut f_opt = Some(f);
    // SAFETY: `pg_rs_call` pops frame and raises after `guard_unit` returns.
    unsafe {
        pg_rs_call(rel, |eb| match f_opt.take() {
            Some(func) => guard_unit(eb, func),
            None => SiftStatus::Ok,
        });
    }
}

/// Top-level `pg_rs_call_out` wrapper returning a `Copy` value.
///
/// # Safety
/// Caller must hold ZERO live `Drop` locals in the calling C-ABI entrypoint.
#[inline]
pub(crate) unsafe fn run_pg_call_out<R: Copy, F: FnOnce() -> Result<R, SiftError>>(
    rel: *mut c_void,
    default: R,
    f: F,
) -> R {
    let mut f_opt = Some(f);
    // SAFETY: `pg_rs_call_out` pops frame and raises after `guard_res` returns.
    unsafe {
        pg_rs_call_out(rel, default, |out, eb| match f_opt.take() {
            Some(func) => guard_res(out, eb, func),
            None => SiftStatus::Ok,
        })
    }
}

/* ---- RAII Drop guards ---- */

pub(crate) struct McxtSwitchGuard {
    prev: *mut HostMemCtx,
}

impl McxtSwitchGuard {
    /// Switches `CurrentMemoryContext` to `cx` and restores `prev` on `Drop`.
    ///
    /// # Safety
    /// `cx` must be a valid PostgreSQL `MemoryContext`.
    pub(crate) unsafe fn switch(cx: *mut HostMemCtx) -> Self {
        // SAFETY: `sift_f2d_mcxt_switch` is non-throwing.
        let prev = unsafe { sift_f2d_mcxt_switch(cx) };
        Self { prev }
    }
}

impl Drop for McxtSwitchGuard {
    fn drop(&mut self) {
        if !self.prev.is_null() {
            // SAFETY: restores saved MemoryContext.
            unsafe { sift_f2d_mcxt_switch(self.prev) };
        }
    }
}

pub(crate) struct McxtOwnedGuard {
    pub(crate) cx: *mut HostMemCtx,
    release_os: bool,
}

impl McxtOwnedGuard {
    pub(crate) fn new(cx: *mut HostMemCtx, release_os: bool) -> Self {
        Self { cx, release_os }
    }
}

impl Drop for McxtOwnedGuard {
    fn drop(&mut self) {
        if !self.cx.is_null() {
            // SAFETY: deletes owned child MemoryContext.
            unsafe {
                if self.release_os {
                    sift_mem_delete_release(self.cx.cast());
                } else {
                    sift_f2d_mcxt_delete(self.cx);
                }
            }
        }
    }
}

pub(crate) struct PageLockGuard {
    rel: *mut c_void,
    blkno: u32,
}

impl PageLockGuard {
    /// Acquires exclusive page lock `(rel, blkno)` (conditional when `nowait`).
    ///
    /// # Safety
    /// `rel` must be a valid open `Relation`.
    pub(crate) unsafe fn acquire(
        rel: *mut c_void,
        blkno: u32,
        nowait: bool,
    ) -> Result<Option<Self>, SiftError> {
        // SAFETY: acquires PG page lock under `pg_try`.
        let got = unsafe { pg_try(move || sift_f2c_page_lock(rel, blkno, nowait))? };
        Ok(got.then_some(Self { rel, blkno }))
    }
}

impl Drop for PageLockGuard {
    fn drop(&mut self) {
        // SAFETY: unlocks previously acquired page lock.
        unsafe { sift_f2c_page_unlock(self.rel, self.blkno) };
    }
}

pub(crate) struct PartLockGuard {
    rel: *mut c_void,
    part_id: u64,
    kind: c_int,
}

impl PartLockGuard {
    /// Wraps an already-acquired partition lock for automatic release on `Drop`.
    pub(crate) fn adopt(rel: *mut c_void, part_id: u64, kind: c_int) -> Self {
        Self { rel, part_id, kind }
    }
}

impl Drop for PartLockGuard {
    fn drop(&mut self) {
        // SAFETY: `sift_part_lock_release` is non-throwing Rust.
        unsafe {
            sift_part_lock_release(self.rel, self.part_id as u32, self.kind, PG_EXCLUSIVE_LOCK);
        }
    }
}

pub(crate) struct CommitLockGuard {
    holdoff: u32,
}

impl CommitLockGuard {
    /// Acquires `sift_maint_par_commit_lock` if parallel commit lock is active.
    ///
    /// # Safety
    /// Must be called on a PG backend.
    pub(crate) unsafe fn acquire() -> Option<Self> {
        // SAFETY: records holdoff count and acquires LWLock if active.
        unsafe {
            let holdoff = sift_f2c_holdoff_count();
            if sift_maint_par_commit_lock() {
                Some(Self { holdoff })
            } else {
                None
            }
        }
    }
}

impl Drop for CommitLockGuard {
    fn drop(&mut self) {
        // SAFETY: releases parallel commit LWLock.
        unsafe { sift_maint_par_commit_unlock(self.holdoff) };
    }
}

pub(crate) struct DepHintGuard;

impl Drop for DepHintGuard {
    fn drop(&mut self) {
        sift_transform_dep_hint_end();
    }
}

/// Keeps `CExtent` and `c_char` referenced for sibling modules.
pub(crate) type ExtPtr = *mut CExtent;
pub(crate) type CStrPtr = *const c_char;

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_col_delta_fold_gens(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    parts: *const crate::f2d_storage_ffi::abi_structs::CSiftPartDesc,
    np: c_int,
    horizon: u64,
    all: bool,
    out: *mut u64,
    limit: c_int,
) -> c_int {
    // SAFETY: forwards directly to the Rust `sift_col_delta_fold_gens` entrypoint.
    unsafe {
        crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_fold_gens(
            rel,
            e.cast(),
            parts.cast(),
            np,
            crate::r3_core_ffi::CFullTransactionId { value: horizon },
            all,
            out,
            limit,
        )
    }
}

pub(crate) unsafe fn sift_col_delta_gc(
    rel: *mut c_void,
    part_id: u64,
    key_lo: *const u8,
    horizon: u64,
) -> crate::r3_tbl2_ffi::cd_fold::CSiftColDeltaGc {
    // SAFETY: forwards directly to the Rust `sift_col_delta_gc` entrypoint.
    unsafe {
        crate::r3_tbl2_ffi::cd_api_io::sift_col_delta_gc(
            rel,
            part_id,
            key_lo,
            crate::r3_core_ffi::CFullTransactionId { value: horizon },
        )
    }
}
