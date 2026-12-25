//! Flip 4 live C-ABI FFI cutover modules for Format 2 `sift_table`,
//! `sift_table` AM/WAL/utility, and `sift_col` AM.
//!
//! Zero `longjmp` ever crosses a Rust frame: every PG callback passed into Rust
//! wraps potentially-throwing server calls in `SIFT_HOST_TRY` and returns
//! `SiftStatus`, and every C entrypoint invokes Rust through `SIFT_RS_CALL`.

pub mod cd_bridge;
pub mod cd_dir_cov;
pub mod cd_disk_ffi;
pub mod cd_epq;
pub mod cd_exec_ffi;
pub mod cd_fold_engine_ffi;
pub mod cd_fold_idx;
pub mod cd_fold_store;
pub mod cd_foreign;
pub mod cd_maint_ffi;
pub mod cd_trail_ffi;
pub mod cd_watch;
pub mod col_am_opts;
pub mod lock_api;
pub mod lock_mxid;
pub mod lock_spec;
pub mod lock_spill;
pub mod lock_touched;
pub mod tbl_utility;
pub mod tbl_wal;
pub mod vac_helpers;
pub mod vm_clear_orphan;
pub mod vm_recycle;

pub use crate::r3_f2_fm_ffi::col_delta_core::chain::sift_rs_col_delta_batch_add;
pub use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_col_delta_stage_part_bytes;
pub(crate) use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_by_part;
pub use crate::r3_f2_fm_ffi::col_delta_core::stage::sift_rs_col_delta_stage_release;
pub use crate::r3_f2_fm_ffi::col_delta_overlay::iter::sift_col_delta_gran_map;
pub use crate::r3_f2_fm_ffi::col_delta_overlay::map::sift_rs_col_delta_part_map_take;
use core::ffi::c_void;
use core::mem::{offset_of, size_of};

use crate::guard::opt_slice;
use sift_shm::RelFileLocator;
use sift_table_f2::lock::RowLockKey;

/// C-ABI layout matching `SiftTouched` (`src/table/f2/lock/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTouched {
    pub key: RowLockKey,
    pub part_id: u64,
    pub xid: u32,
    pub subxid: u32,
}

const _: () = assert!(size_of::<CSiftTouched>() == 40);
const _: () = assert!(offset_of!(CSiftTouched, part_id) == 24);
const _: () = assert!(offset_of!(CSiftTouched, xid) == 32);
const _: () = assert!(offset_of!(CSiftTouched, subxid) == 36);

/// C-ABI layout matching `SiftRowLockPeek` (`src/table/f2/lock/rowlock.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftRowLockPeek {
    pub locker: u32,
    pub delta_xid: u32,
    pub delta_cid: u32,
}

const _: () = assert!(size_of::<CSiftRowLockPeek>() == 12);

/// C-ABI layout matching PG `MultiXactMember` (`access/multixact.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CMultiXactMember {
    pub xid: u32,
    pub status: u32,
}

const _: () = assert!(size_of::<CMultiXactMember>() == 8);

/// C-ABI layout matching `SiftMxMembers` (`src/table/f2/lock/mxid.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMxMembers {
    pub mx: u32,
    pub members: *mut CMultiXactMember,
    pub running: *mut bool,
    pub n: i32,
}

/// C-ABI layout matching `SiftXidAsk` (`src/table/f2/lock/mxid.h`).
pub const SIFT_ASK_MAX: usize = 32;
pub const SIFT_ASK_ROUNDS: i32 = 4;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXidAsk {
    pub rel: *mut c_void,
    pub n: i32,
    pub nq: i32,
    pub rounds: i32,
    pub xid: [u32; SIFT_ASK_MAX],
    pub state: [u8; SIFT_ASK_MAX],
    pub q: [u32; SIFT_ASK_MAX],
    pub gone_q: u64,
    pub gone_fxid: u64,
    pub gone: bool,
}

/// C-ABI layout matching `SiftHoldOutside` (`src/table/f2/lock/mxid.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHoldOutside {
    pub ask: CSiftXidAsk,
    pub seen: CSiftMxMembers,
    pub grown: u32,
    pub grown_from: u32,
    pub grown_first: u32,
    pub read: u32,
    pub grow: bool,
    pub answer: bool,
    pub base: u32,
    pub first: u32,
    pub first_mode: i32,
    pub grow_lock: *mut c_void,
}

/// Helper for comparing two `RelFileLocator`s by value.
#[inline]
pub const fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

// Internal `#[no_mangle]` C-ABI exports from private `r3_f2_fm_ffi` submodules.

pub(crate) use crate::r3_tbl2_ffi::cd_dir_cov::{
    sift_col_delta_check_link, sift_col_delta_page_check,
};

/// Initializes a `CSiftColDeltaRecs` iterator over an 8192-byte column-delta page.
///
/// # Safety
/// `pg` must point to a valid 8192-byte column-delta page.
pub(crate) unsafe fn init_page_recs<'a>(
    pg: *const core::ffi::c_char,
    hdrs_only: bool,
) -> (
    &'a [u8],
    crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::CSiftColDeltaRecs,
) {
    use crate::f2_fsm_manifest_ffi::col_delta_batch_ffi::{
        CSiftColDeltaRecs, sift_col_delta_recs_init, sift_col_delta_recs_init_hdrs,
    };
    const DATA_OFF: usize = sift_host::SIFT_PAGE_DATA_OFFSET as usize;
    // SAFETY: caller guarantees `pg` is an 8192-byte column-delta page; `sift_col_delta_recs_init*` initializes all fields.
    unsafe {
        let page_bytes = opt_slice(pg.cast::<u8>(), sift_abi::SIFT_RS_BLCKSZ);
        let used = sift_table_f2::col_delta::watch_page_used(page_bytes) as usize;
        let base = pg.cast::<u8>();
        let mut recs: CSiftColDeltaRecs = core::mem::MaybeUninit::zeroed().assume_init();
        let first = base.add(DATA_OFF + 64);
        let end = base.add(DATA_OFF + used);
        if hdrs_only {
            sift_col_delta_recs_init_hdrs(&mut recs, first, end);
        } else {
            sift_col_delta_recs_init(&mut recs, first, end);
        }
        (page_bytes, recs)
    }
}

/// Validates a column-delta data page if `why` is still null, returning `Some(&CStr)` on error.
///
/// # Safety
/// `data` must point to an 8192-byte page; non-null `why` must be a static C string.
pub(crate) unsafe fn finish_page_check(
    data: &[u8],
    mut why: *const core::ffi::c_char,
) -> Option<&'static core::ffi::CStr> {
    // SAFETY: `data` is an 8192-byte page; non-null `why` is a static C string.
    unsafe {
        if why.is_null() {
            why = sift_col_delta_page_check(data.as_ptr());
        }
        if why.is_null() {
            None
        } else {
            Some(core::ffi::CStr::from_ptr(why))
        }
    }
}

/// Converts a failed host callback's `(SiftStatus, SiftErrBuf)` into a `SiftError`
/// so `ffi_guard!` propagates the exact PG `ErrorData` back to `SIFT_RS_CALL`.
pub fn host_call(
    f: impl FnOnce(&mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    match f(&mut eb) {
        sift_abi::SiftStatus::Ok => Ok(()),
        st => Err(host_err(st, &eb)),
    }
}

pub fn host_err(st: sift_abi::SiftStatus, eb: &sift_abi::SiftErrBuf) -> sift_host::SiftError {
    let [msg, detail, hint] = [eb.msg_str(), eb.detail_str(), eb.hint_str()].map(str::to_owned);
    match st {
        sift_abi::SiftStatus::ErrCanceled => sift_host::SiftError::Canceled,
        sift_abi::SiftStatus::ErrOom => sift_host::SiftError::Oom { msg, hint },
        _ => sift_host::SiftError::HostPropagate { msg, detail, hint },
    }
}
