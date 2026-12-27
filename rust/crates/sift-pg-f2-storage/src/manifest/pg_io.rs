//! Shared RAII PostgreSQL buffer, GenericXLog, and relation primitives backed by
//! flat leaf wrappers in `src/host_pg/core_f2_prim_pg.c`.

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::pg::INVALID_BUFFER;
use sift_f2_fsm::wire::{SIFT_FSM_PAGE_CAP, SiftFsmSlab};
use sift_f2_wire::page::SiftPageType;
use sift_host::SiftError;

use crate::guard::run_ffi;
use sift_pg_base::pg::frame::pg_rs_call;

pub use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, GENERIC_XLOG_FULL_IMAGE};

pub const XLOG_PAGE_LIMIT: i32 = sift_f2_wire::page::MAX_GENERIC_XLOG_PAGES as i32;
pub use crate::f2::manifest::common::SIFT_FSM_BLKNO;
pub use sift_host::page_guard::SIFT_PT_FSM_META;
pub const SIFT_PT_FSM_PAGE: u16 = SiftPageType::FsmPage as u16;

pub use crate::f2::consts::SIFT_PT_FSM_SLABS;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CReleaseBatch {
    pub ext: *mut super::CSiftExtent,
    pub used: c_int,
    pub count: c_int,
    pub blocks: u64,
    pub head: u32,
    pub tail: u32,
    pub cls: u16,
}

impl Default for CReleaseBatch {
    fn default() -> Self {
        Self {
            ext: ptr::null_mut(),
            used: 0,
            count: 0,
            blocks: 0,
            head: 0,
            tail: 0,
            cls: 0,
        }
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftRetire {
    pub ext: [super::CSiftExtent; 2 * SIFT_FSM_PAGE_CAP],
    pub structural: CReleaseBatch,
    pub payload: CReleaseBatch,
    pub packed: u64,
}

impl Default for CSiftRetire {
    fn default() -> Self {
        Self {
            ext: [super::CSiftExtent::default(); 2 * SIFT_FSM_PAGE_CAP],
            structural: CReleaseBatch::default(),
            payload: CReleaseBatch::default(),
            packed: 0,
        }
    }
}

/// Exact C-ABI mirror of `SiftXlog` (`core/xlog.h`, 72 bytes).
pub use crate::f2::storage::l0::ops::pg::href_io::CSiftXlog;

/// Exact C-ABI mirror of `FsmCtx` (`core/f2/fsm/ffi.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CFsmCtx {
    pub rel: *mut sift_abi::HostRel,
    pub buf0: i32,
    pub exclusive: bool,
    pub standby_horizon: u64,
    pub reclaimed_batch: bool,
    pub recycled_empty: bool,
    pub coalesced: bool,
    pub in_reclaim: bool,
    pub trim_inner_slabs: bool,
    pub keep_empty: bool,
    pub shared: bool,
    pub horizon: u64,
    pub standby_lag: u64,
    pub vacuum_reading: bool,
}

impl Default for CFsmCtx {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            buf0: INVALID_BUFFER,
            exclusive: false,
            standby_horizon: 0,
            reclaimed_batch: false,
            recycled_empty: false,
            coalesced: false,
            in_reclaim: false,
            trim_inner_slabs: false,
            keep_empty: false,
            shared: false,
            horizon: 0,
            standby_lag: 0,
            vacuum_reading: false,
        }
    }
}

/// Exact C-ABI mirror of `SiftFsmSlabDir` (`core/f2/fsm/fsm.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftFsmSlabDir {
    pub rel: *mut sift_abi::HostRel,
    pub x: *mut CSiftXlog,
    pub n: u32,
    pub slab: *mut *mut SiftFsmSlab,
    pub on: *mut c_int,
    pub has_free_bits: *mut u64,
    pub has_partial_bits: *mut u64,
    pub has_free_words: u32,
    pub lowest_free: c_int,
    pub lowest_partial: c_int,
    pub npages: c_int,
    pub maxpages: c_int,
    pub blk: *mut u32,
    pub page: *mut *mut u8,
    pub own: *mut bool,
}

impl Default for CSiftFsmSlabDir {
    fn default() -> Self {
        Self {
            rel: ptr::null_mut(),
            x: ptr::null_mut(),
            n: 0,
            slab: ptr::null_mut(),
            on: ptr::null_mut(),
            has_free_bits: ptr::null_mut(),
            has_partial_bits: ptr::null_mut(),
            has_free_words: 0,
            lowest_free: -1,
            lowest_partial: -1,
            npages: 0,
            maxpages: 0,
            blk: ptr::null_mut(),
            page: ptr::null_mut(),
            own: ptr::null_mut(),
        }
    }
}

pub type SiftF2BlockEmitFn =
    unsafe extern "C" fn(ctx: *mut c_void, kind: u32, generation: u64, start: u32, nblocks: u32);

pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_blk_new_try;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_blk_read_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_bridge_fence_try;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_buf_blkno;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_buf_page;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_buf_unlock_release;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_col_meta_lock_try;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_col_meta_read_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_cur_subxid;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_f24_write_allowed;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_format_version;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_horizon_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_in_xact;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_is_foreground;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_log;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_maint_request_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_meta_memo_inval;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_newlog_write_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_next_fxid;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_note_block0_x;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_now_us;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_orphan_hints_get;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_page_expect_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_phase_visit;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_point_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_recovery;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_register_alloc_cbs;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_can_sweep;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_is_derived;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_is_index;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_is_new_file;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_locator;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_name;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_rel_nblocks_try;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_rel_needs_wal;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_run_cb_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_standby_blocks_tail;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_standby_conflicts;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_standby_replay_floor;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_standby_safe_horizon_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_standby_streams;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_struct_epoch_advance;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_struct_epoch_attach;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_struct_epoch_bump_stat;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_struct_epoch_floor;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_struct_reuse_log_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_sweep_lock_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_sweep_mcxt_enter_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_sweep_mcxt_leave;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_sweep_unlock;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_sweep_walk_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_swept_clean_op;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_top_fxid;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_wal_conflict_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_xact_touch;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_xid_unassignable;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_xlog_abort;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_xlog_finish_try;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_xlog_register_try;
pub(crate) use crate::manifest::core_f2_wrap::sift_f2_pg_xlog_release_except;
pub use crate::manifest::core_f2_wrap::sift_f2_pg_xlog_start_try;

/// RAII pinned & locked PG buffer; unlocks and releases on drop unless disarmed.
#[derive(Debug)]
pub struct PgBuf {
    pub buf: i32,
    pub page: *mut u8,
}

impl PgBuf {
    /// # Safety
    /// The guard must hold a locked, readable page for the duration of the borrow.
    pub(crate) unsafe fn bytes(&self) -> &[u8; sift_f2_wire::page::BLCKSZ] {
        unsafe { &*self.page.cast() }
    }

    pub fn read(rel: *mut sift_abi::HostRel, blk: u32, lockmode: c_int) -> Result<Self, SiftError> {
        let mut buf = INVALID_BUFFER;
        let page = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
            unsafe { sift_f2_pg_blk_read_try(rel, blk, lockmode, &mut buf, output, eb) }
        })?;
        Ok(Self { buf, page })
    }

    pub fn new_blk(rel: *mut sift_abi::HostRel, blk: u32) -> Result<Self, SiftError> {
        let mut buf = INVALID_BUFFER;
        let page = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
            unsafe { sift_f2_pg_blk_new_try(rel, blk, &mut buf, output, eb) }
        })?;
        Ok(Self { buf, page })
    }

    pub fn lock_meta(rel: *mut sift_abi::HostRel, lockmode: c_int) -> Result<Self, SiftError> {
        let mut buf = INVALID_BUFFER;
        let page = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
            unsafe { sift_f2_pg_col_meta_lock_try(rel, lockmode, &mut buf, output, eb) }
        })?;
        Ok(Self { buf, page })
    }

    pub fn into_raw(mut self) -> i32 {
        let b = self.buf;
        self.buf = INVALID_BUFFER;
        b
    }
}

impl Drop for PgBuf {
    fn drop(&mut self) {
        if self.buf != INVALID_BUFFER {
            // SAFETY: `self.buf` is a pinned, locked PG buffer owned by this guard.
            unsafe { sift_f2_pg_buf_unlock_release(self.buf) };
        }
    }
}

/// RAII GenericXLog transaction; aborts and releases owned buffers on drop if unfinished.
#[derive(Debug)]
pub struct PgXlog {
    pub raw: CSiftXlog,
    pub keep_buf: i32,
}

impl PgXlog {
    pub fn start(rel: *mut sift_abi::HostRel, keep_buf: i32) -> Result<Self, SiftError> {
        let mut raw = CSiftXlog::default();
        // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
        unsafe { sift_f2_pg_xlog_start_try(rel, &mut raw) }?;
        Ok(Self { raw, keep_buf })
    }

    pub fn register_owned(&mut self, buf: PgBuf, flags: c_int) -> Result<*mut u8, SiftError> {
        let raw_buf = buf.buf;
        let mut page = ptr::null_mut();
        let res = unsafe { sift_f2_pg_xlog_register_try(&mut self.raw, raw_buf, flags, &mut page) };
        if res.is_ok() {
            let _ = buf.into_raw();
        }
        res?;
        Ok(page)
    }

    pub fn register_borrowed(&mut self, raw_buf: i32, flags: c_int) -> Result<*mut u8, SiftError> {
        sift_pg_base::guard::result_out(ptr::null_mut(), |output| {
            // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
            unsafe { sift_f2_pg_xlog_register_try(&mut self.raw, raw_buf, flags, output) }
        })
    }

    pub fn finish(mut self) -> Result<(), SiftError> {
        let res = crate::manifest::rt::io_meta::finish_xlog(&mut self.raw);
        if res.is_ok() {
            sift_f2_pg_xlog_release_except(&mut self.raw, self.keep_buf);
        }
        res
    }

    pub fn abort(mut self) {
        sift_f2_pg_xlog_abort(&mut self.raw);
        sift_f2_pg_xlog_release_except(&mut self.raw, self.keep_buf);
    }
}

impl Drop for PgXlog {
    fn drop(&mut self) {
        if !self.raw.state.is_null() || self.raw.n > 0 {
            sift_f2_pg_xlog_abort(&mut self.raw);
            sift_f2_pg_xlog_release_except(&mut self.raw, self.keep_buf);
        }
    }
}

pub fn rel_nblocks(rel: *mut sift_abi::HostRel) -> Result<u32, SiftError> {
    let mut n = 0u32;
    // SAFETY: PG leaf hook uses `SIFT_HOST_TRY`.
    unsafe { sift_f2_pg_rel_nblocks_try(rel, &mut n) }?;
    Ok(n)
}

pub use crate::f2::manifest::common::CSiftFsmPageHdr;

/// Checks for pending PostgreSQL interrupts without longjmping across Rust frames.
#[inline]
pub fn pg_check_interrupts() -> Result<(), SiftError> {
    use crate::c::CAbiHost;
    use sift_host::Host;
    if CAbiHost.interrupt_pending() {
        CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}

/// Runs a fallible Rust closure inside a PG `SiftFfiFrame`, raising any `SiftError`
/// via `sift_pg_raise_status` only after all Rust locals have been dropped.
#[inline]
pub fn pg_call_res<T: Default, F: FnOnce() -> Result<T, SiftError>>(
    rel: *mut sift_abi::HostRel,
    f: F,
) -> T {
    let mut out = T::default();
    let f_cell = core::cell::Cell::new(Some(f));
    let out_ref = &mut out;
    // SAFETY: pushes/pops `SiftFfiFrame`; `run_ffi` drops all Rust locals before `sift_pg_raise_status`.
    unsafe {
        pg_rs_call(rel, |eb| {
            let func = f_cell.take().expect("pg_call_res invoked once");
            run_ffi(eb, || {
                *out_ref = func()?;
                Ok(())
            })
        });
    }
    out
}
