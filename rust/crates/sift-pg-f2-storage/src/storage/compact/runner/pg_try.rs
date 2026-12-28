use crate::f2::storage::abi::base::{
    CExtent, CGranuleDesc, sift_f2d_mcxt_delete, sift_f2d_mcxt_switch,
};
pub use crate::f2::storage::abi::consts::{
    PG_EXCLUSIVE_LOCK, SIFT_F2_SPLIT_LOCK_BLKNO, SIFT_PART_CHANGE, SIFT_PART_COMPACT,
};
use crate::f2::storage::abi::structs::{CSiftPart, CSiftPartDesc, CSiftPartitionEntry};
use crate::f2::storage::common::{pg_rs_call, pg_rs_call_out};
use crate::host::{sift_mem_delete_release, sift_part_lock_release};
use crate::storage::compact::runner::xform_log_api::sift_transform_dep_hint_end;
use core::ffi::{c_int, c_void};
use core::mem::needs_drop;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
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
/// C-ABI mirror of `SiftCompactSlice` (`src/col/f2/f2.h`, 40 bytes).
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
pub use sift_pg_table::types::CSiftCompactBatch;
/// C-ABI mirror of `SiftCompactChunk` (`src/col/f2/compact/batch.h`, 296 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftCompactChunk {
    pub out: *mut CSiftPartDesc,
    pub nout: c_int,
    pub _pad: u32,
    pub derived: [u8; 280],
}
/// C-ABI mirror of `SiftCompactFold` (`src/col/f2/f2.h`, 96 bytes).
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
const _: () = assert!(core::mem::size_of::<CCompactFoldCallbacks>() == 96);
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CDerivedBuildViewBuf(pub [u64; 35]);
const _: () = assert!(core::mem::size_of::<CDerivedBuildViewBuf>() == 280);
const _: () = assert!(core::mem::size_of::<CSiftCompactChain>() == 64);
const _: () = assert!(core::mem::size_of::<CSiftCompactDead>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactIn>() == 416);
const _: () = assert!(core::mem::size_of::<CSiftCompactSlice>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftCompactChunk>() == 296);
unsafe extern "C" {
    #[link_name = "sift_pg_try_call"]
    fn sift_f2c_call_try(
        func: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    pub(crate) fn sift_maint_par_commit_lock() -> bool;
    pub(crate) fn sift_maint_par_commit_unlock(holdoff: u32);
}
use crate::f2::storage::compact::runner::f2cv_vac_op::sift_f2st_phase_visit;
#[inline]
pub(crate) fn sift_f2c_compact_visit(tag: c_int) {
    sift_f2st_phase_visit(75 + (tag - 30));
}
use crate::f2::storage::abi::consts::SIFT_PARTENTRY_TAIL_BACKED;
pub(crate) use crate::f2::storage::compact::runner::f2cv_op::{
    sift_f2c_holdoff_count, sift_f2c_interrupts_hold, sift_f2c_page_lock, sift_f2c_page_unlock,
    sift_f2c_rowbuf_caps,
};
use crate::storage::compact::runner::rust_deps::sift_part_tail_read;
use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1, SIFT_ZONE_NONE};
const SIFT_PARTENTRY_HAS_COL_DELTA_U32: u32 = 1 << 5;
pub(crate) unsafe fn compact_filter_row_tramp(
    rb: *mut crate::f2::storage::l0::rowbuf_sort::SiftRowBuf,
    r: c_int,
    arg: *mut c_void,
) -> bool {
    unsafe { crate::f2::storage::compact::walk::sift_compact_filter_row(rb.cast(), r, arg.cast()) }
}
#[inline]
pub(crate) fn rowbuf_row_cap() -> c_int {
    let (mut rows, mut elems) = (0, 0u32);
    unsafe { sift_f2c_rowbuf_caps(&mut rows, &mut elems) };
    rows
}
#[inline]
pub(crate) fn rowbuf_elem_cap() -> u32 {
    let (mut rows, mut elems) = (0, 0u32);
    unsafe { sift_f2c_rowbuf_caps(&mut rows, &mut elems) };
    elems
}
pub(crate) unsafe fn rowbuf_at_cap(
    rb: *const crate::f2::storage::abi::structs::CSiftRowBuf,
    extra_rows: c_int,
) -> bool {
    let (mut max_rows, mut max_elems) = (0, 0u32);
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
pub(crate) unsafe fn part_zones_time_bounds(
    zones: *const c_void,
    ng: u32,
    cstride: usize,
    gstride: usize,
    time_cols: &[c_int],
    tmin: *mut i64,
    tmax: *mut i64,
) -> u32 {
    let mut flags = 0u32;
    let base = zones.cast::<u8>();
    unsafe {
        for (s, &tc) in time_cols.iter().enumerate() {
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
pub(crate) unsafe fn part_l0_head(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> u32 {
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return (*e).l0_slab_blk;
        }
        let mut tv: crate::f2::storage::abi::structs::CSiftPartTailView = FromZeros::new_zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.l0_head
    }
}
pub(crate) unsafe fn part_pd_head(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> u32 {
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return (*e).pend_del_blk;
        }
        let mut tv: crate::f2::storage::abi::structs::CSiftPartTailView = FromZeros::new_zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.pd_head
    }
}
pub(crate) unsafe fn part_has_col_delta(rel: *mut HostRel, e: *const CSiftPartitionEntry) -> bool {
    unsafe {
        if ((*e).flags & SIFT_PARTENTRY_HAS_COL_DELTA_U32) == 0 {
            return false;
        }
        if ((*e).flags & SIFT_PARTENTRY_TAIL_BACKED) == 0 {
            return true;
        }
        let mut tv: crate::f2::storage::abi::structs::CSiftPartTailView = FromZeros::new_zeroed();
        sift_part_tail_read(rel, e, &mut tv);
        tv.has_col_delta
    }
}
pub(crate) unsafe fn pg_try_into_err<F: Copy + FnOnce()>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    const {
        assert!(!needs_drop::<F>());
    }
    unsafe extern "C" fn tramp<F: Copy + FnOnce()>(arg: *mut c_void) {
        let func = unsafe { *arg.cast::<F>() };
        func();
    }
    let mut f = f;
    unsafe { sift_f2c_call_try(tramp::<F>, (&raw mut f).cast(), err) }
}
pub unsafe fn pg_try<R, F>(f: F) -> Result<R, SiftError>
where
    R: Copy,
    F: Copy + FnOnce() -> R,
{
    const {
        assert!(!needs_drop::<F>());
        assert!(!needs_drop::<R>());
    }
    struct State<R, F> {
        f: F,
        out: core::mem::MaybeUninit<R>,
    }
    unsafe extern "C" fn tramp<R: Copy, F: Copy + FnOnce() -> R>(arg: *mut c_void) {
        let st = unsafe { &mut *arg.cast::<State<R, F>>() };
        let func = st.f;
        st.out.write(func());
    }
    let mut state = State {
        f,
        out: core::mem::MaybeUninit::uninit(),
    };
    unsafe {
        sift_pg_base::guard::call_try_raw(
            sift_f2c_call_try,
            tramp::<R, F>,
            (&raw mut state).cast(),
        )?;
        Ok(state.out.assume_init())
    }
}
#[inline]
pub(crate) fn pg_try_void<F: Copy + FnOnce()>(f: F) -> Result<(), SiftError> {
    unsafe { pg_try(f) }
}
fn guard_res<R: Copy, F: FnOnce() -> Result<R, SiftError>>(
    out: *mut R,
    err: &mut SiftErrBuf,
    f: F,
) -> SiftStatus {
    unsafe {
        {
            let _f = || {
                let v = f()?;
                *out = v;
                Ok(())
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}
fn guard_unit<F: FnOnce() -> Result<(), SiftError>>(err: &mut SiftErrBuf, f: F) -> SiftStatus {
    {
        let _f = || f();
        unsafe { sift_pg_base::guard::run_ffi(err, _f) }
    }
}
#[inline]
pub(crate) unsafe fn run_pg_call<F: FnOnce() -> Result<(), SiftError>>(rel: *mut HostRel, f: F) {
    let mut f_opt = Some(f);
    unsafe {
        pg_rs_call(rel, |eb| match f_opt.take() {
            Some(func) => guard_unit(eb, func),
            None => SiftStatus::Ok,
        });
    }
}
#[inline]
pub(crate) unsafe fn run_pg_call_out<R: Copy, F: FnOnce() -> Result<R, SiftError>>(
    rel: *mut HostRel,
    default: R,
    f: F,
) -> R {
    let mut f_opt = Some(f);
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
    pub(crate) unsafe fn switch(cx: *mut HostMemCtx) -> Self {
        let prev = unsafe { sift_f2d_mcxt_switch(cx) };
        Self { prev }
    }
}
impl Drop for McxtSwitchGuard {
    fn drop(&mut self) {
        if !self.prev.is_null() {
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
            unsafe {
                if self.release_os {
                    sift_mem_delete_release(self.cx);
                } else {
                    sift_f2d_mcxt_delete(self.cx);
                }
            }
        }
    }
}
pub(crate) struct PageLockGuard {
    rel: *mut HostRel,
    blkno: u32,
}
impl PageLockGuard {
    pub(crate) unsafe fn acquire(
        rel: *mut HostRel,
        blkno: u32,
        nowait: bool,
    ) -> Result<Option<Self>, SiftError> {
        let got = unsafe { pg_try(move || sift_f2c_page_lock(rel, blkno, nowait))? };
        Ok(got.then_some(Self { rel, blkno }))
    }
}
impl Drop for PageLockGuard {
    fn drop(&mut self) {
        unsafe { sift_f2c_page_unlock(self.rel, self.blkno) };
    }
}
pub(crate) struct PartLockGuard {
    rel: *mut HostRel,
    part_id: u64,
    kind: c_int,
}
impl PartLockGuard {
    pub(crate) fn adopt(rel: *mut HostRel, part_id: u64, kind: c_int) -> Self {
        Self { rel, part_id, kind }
    }
}
impl Drop for PartLockGuard {
    fn drop(&mut self) {
        unsafe {
            sift_part_lock_release(self.rel, self.part_id as u32, self.kind, PG_EXCLUSIVE_LOCK);
        }
    }
}
pub(crate) struct CommitLockGuard {
    holdoff: u32,
}
impl CommitLockGuard {
    pub(crate) unsafe fn acquire() -> Option<Self> {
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
        unsafe { sift_maint_par_commit_unlock(self.holdoff) };
    }
}
pub(crate) struct DepHintGuard;
impl Drop for DepHintGuard {
    fn drop(&mut self) {
        sift_transform_dep_hint_end();
    }
}
pub(crate) struct PgTryFoldGensArgs {
    pub(crate) rel: *mut HostRel,
    pub(crate) e: *const CSiftPartitionEntry,
    pub(crate) parts: *const crate::f2::storage::abi::structs::CSiftPartDesc,
    pub(crate) np: c_int,
    pub(crate) horizon: u64,
    pub(crate) all: bool,
    pub(crate) out: *mut u64,
    pub(crate) limit: c_int,
}
pub(crate) unsafe fn sift_col_delta_fold_gens(
    PgTryFoldGensArgs {
        rel,
        e,
        parts,
        np,
        horizon,
        all,
        out,
        limit,
    }: PgTryFoldGensArgs,
) -> c_int {
    unsafe {
        crate::host::sift_col_delta_fold_gens(crate::host::SiftColDeltaFoldGensArgs {
            r: rel.cast(),
            e: e.cast(),
            p: parts.cast(),
            np,
            hz: sift_pg_core::sys::common::CFullTransactionId { value: horizon },
            fs: all,
            g: out,
            ng: limit,
        })
    }
}
pub(crate) unsafe fn sift_col_delta_gc(
    rel: *mut HostRel,
    part_id: u64,
    key_lo: *const u8,
    horizon: u64,
) -> crate::host::CSiftColDeltaGc {
    unsafe {
        crate::host::sift_col_delta_gc(
            rel.cast(),
            part_id,
            key_lo,
            sift_pg_core::sys::common::CFullTransactionId { value: horizon },
        )
    }
}
