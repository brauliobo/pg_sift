pub use crate::abi::consts::{BUFFER_LOCK_EXCLUSIVE, BUFFER_LOCK_SHARE, GENERIC_XLOG_FULL_IMAGE};
use crate::guard::run_ffi;
use core::ffi::c_void;
use sift_f2_wire::page::SiftPageType;
use sift_host::Host as _;
use sift_host::SiftError;
use sift_pg_base::pg::frame::pg_rs_call;
pub const XLOG_PAGE_LIMIT: i32 = sift_f2_wire::page::MAX_GENERIC_XLOG_PAGES as i32;
pub use crate::f2::manifest::common::SIFT_FSM_BLKNO;
pub use sift_host::page_guard::SIFT_PT_FSM_META;
pub const SIFT_PT_FSM_PAGE: u16 = SiftPageType::FsmPage as u16;
pub use crate::f2::consts::SIFT_PT_FSM_SLABS;
/// Exact C-ABI mirror of `SiftXlog` (`core/xlog.h`, 72 bytes).
pub use crate::f2::storage::l0::ops::pg::href_io::CSiftXlog;
pub type SiftF2BlockEmitFn =
    unsafe extern "C" fn(ctx: *mut c_void, kind: u32, generation: u64, start: u32, nblocks: u32);
pub use crate::f2::manifest::common::CSiftFsmPageHdr;
pub(crate) use crate::host::sift_xact_touch as sift_f2_pg_xact_touch;
pub(crate) use crate::manifest::core_f2_wrap::{
    SweepLock, sift_f2_pg_bridge_fence, sift_f2_pg_cur_subxid, sift_f2_pg_f24_write_allowed, sift_f2_pg_format_version,
    sift_f2_pg_horizon, sift_f2_pg_in_xact, sift_f2_pg_is_foreground, sift_f2_pg_log, sift_f2_pg_maint_request,
    sift_f2_pg_meta_memo_inval, sift_f2_pg_note_block0_x, sift_f2_pg_now_us, sift_f2_pg_page_expect,
    sift_f2_pg_phase_visit, sift_f2_pg_point, sift_f2_pg_recovery, sift_f2_pg_register_alloc_cbs,
    sift_f2_pg_rel_can_sweep, sift_f2_pg_rel_is_derived, sift_f2_pg_rel_is_index, sift_f2_pg_rel_is_new_file,
    sift_f2_pg_standby_blocks_tail, sift_f2_pg_standby_conflicts, sift_f2_pg_standby_replay_floor,
    sift_f2_pg_standby_safe_horizon, sift_f2_pg_standby_streams, sift_f2_pg_struct_epoch_advance,
    sift_f2_pg_struct_epoch_attach, sift_f2_pg_struct_epoch_bump_stat, sift_f2_pg_struct_epoch_floor,
    sift_f2_pg_struct_reuse_log, sift_f2_pg_top_fxid, sift_f2_pg_wal_conflict, sift_f2_pg_xid_unassignable,
};
pub use crate::manifest::core_f2_wrap::{
    rel_nblocks, sift_f2_pg_blk_read_try, sift_f2_pg_buf_blkno, sift_f2_pg_buf_page, sift_f2_pg_buf_unlock_release,
    sift_f2_pg_col_meta_lock_try, sift_f2_pg_col_meta_read_try, sift_f2_pg_page_expect_try, sift_f2_pg_rel_needs_wal,
    sift_f2_pg_xlog_finish_try, sift_f2_pg_xlog_register_try, sift_f2_pg_xlog_start_try,
};
pub(crate) use crate::manifest::rt::io_meta::sift_f2_pg_newlog_write;
#[inline]
pub fn pg_check_interrupts() -> Result<(), SiftError> {
    use crate::c::CAbiHost;
    if CAbiHost.interrupt_pending() {
        CAbiHost.check_interrupts_slow()?;
    }
    Ok(())
}

const STANDBY_WAIT_SLICE_US: core::ffi::c_long = 50_000;
const STANDBY_WAIT_SLICES: u32 = 100;

/// Wait up to 5 s in 50 ms interruptible slices for standby WAL lag to clear.
/// Returns `true` if lag cleared, `false` if still blocked.
pub fn wait_standby_tail_clear() -> Result<bool, SiftError> {
    if !sift_f2_pg_standby_blocks_tail() {
        return Ok(true);
    }
    for _ in 0..STANDBY_WAIT_SLICES {
        pg_check_interrupts()?;
        // SAFETY: `pg_usleep` is a PostgreSQL C utility that sleeps for the
        // requested microseconds without touching Rust state.
        unsafe { sift_pg_base::pg::externs::pg_usleep(STANDBY_WAIT_SLICE_US) };
        pg_check_interrupts()?;
        if !sift_f2_pg_standby_blocks_tail() {
            return Ok(true);
        }
    }
    Ok(false)
}
#[inline]
pub fn pg_call_res<T: Default, F: FnOnce() -> Result<T, SiftError>>(rel: *mut sift_abi::HostRel, f: F) -> T {
    let mut out = T::default();
    let f_cell = core::cell::Cell::new(Some(f));
    let out_ref = &mut out;
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                let func = f_cell.take().ok_or_else(|| SiftError::invariant("pg_call_res invoked more than once"))?;
                *out_ref = func()?;
                Ok(())
            })
        });
    }
    out
}
