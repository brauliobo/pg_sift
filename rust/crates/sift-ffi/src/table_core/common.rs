//! Shared helpers and Format 2 table/lock/col-delta C-ABI layout types for `table_core`.

#[cfg(feature = "host-pg")]
use core::ffi::c_void;
#[cfg(feature = "host-pg")]
use core::mem::{offset_of, size_of};

#[cfg(feature = "host-pg")]
use sift_shm::RelFileLocator;
#[cfg(feature = "host-pg")]
use sift_table_f2::lock::RowLockKey;

#[cfg(feature = "host-pg")]
use crate::guard::opt_slice;
#[cfg(feature = "host-pg")]
pub(crate) use crate::r3_tbl2_ffi::cd_dir_cov::{
    sift_col_delta_check_link, sift_col_delta_page_check,
};

#[repr(C)]
union AtomicFnPtrCast<F: Copy> {
    raw: *mut core::ffi::c_void,
    typed: Option<F>,
}

/// Atomically loads a nullable C-ABI function pointer stored in an `AtomicPtr<c_void>`.
///
/// # Safety
/// Every non-null address stored in `slot` must be a valid function pointer of type `F`.
#[inline]
pub(crate) unsafe fn load_atomic_fn_ptr<F: Copy>(
    slot: &core::sync::atomic::AtomicPtr<core::ffi::c_void>,
) -> Option<F> {
    const {
        assert!(
            core::mem::size_of::<*mut core::ffi::c_void>() == core::mem::size_of::<Option<F>>()
        );
        assert!(
            core::mem::align_of::<*mut core::ffi::c_void>() == core::mem::align_of::<Option<F>>()
        );
    }
    let raw = slot.load(core::sync::atomic::Ordering::Acquire);
    // SAFETY: caller guarantees `slot` holds null or a valid `F`; Option<fn> has pointer layout.
    unsafe { AtomicFnPtrCast { raw }.typed }
}

/// C-ABI layout matching `SiftTouched` (`src/table/f2/lock/int.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftTouched {
    pub key: RowLockKey,
    pub part_id: u64,
    pub xid: u32,
    pub subxid: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(size_of::<CSiftTouched>() == 40);
#[cfg(feature = "host-pg")]
const _: () = assert!(offset_of!(CSiftTouched, part_id) == 24);
#[cfg(feature = "host-pg")]
const _: () = assert!(offset_of!(CSiftTouched, xid) == 32);
#[cfg(feature = "host-pg")]
const _: () = assert!(offset_of!(CSiftTouched, subxid) == 36);

/// C-ABI layout matching `SiftRowLockPeek` (`src/table/f2/lock/rowlock.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftRowLockPeek {
    pub locker: u32,
    pub delta_xid: u32,
    pub delta_cid: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(size_of::<CSiftRowLockPeek>() == 12);

/// C-ABI layout matching PG `MultiXactMember` (`access/multixact.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CMultiXactMember {
    pub xid: u32,
    pub status: u32,
}

#[cfg(feature = "host-pg")]
const _: () = assert!(size_of::<CMultiXactMember>() == 8);

/// C-ABI layout matching `SiftMxMembers` (`src/table/f2/lock/mxid.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMxMembers {
    pub mx: u32,
    pub members: *mut CMultiXactMember,
    pub running: *mut bool,
    pub n: i32,
}

/// C-ABI layout matching `SiftXidAsk` (`src/table/f2/lock/mxid.h`).
#[cfg(feature = "host-pg")]
pub const SIFT_ASK_MAX: usize = 32;
#[cfg(feature = "host-pg")]
pub const SIFT_ASK_ROUNDS: i32 = 4;

#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
#[inline]
pub const fn loc_eq(a: RelFileLocator, b: RelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

/// Initializes a `CSiftColDeltaRecs` iterator over an 8192-byte column-delta page.
///
/// # Safety
/// `pg` must point to a valid 8192-byte column-delta page.
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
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
#[cfg(feature = "host-pg")]
pub fn host_call(
    f: impl FnOnce(&mut sift_abi::SiftErrBuf) -> sift_abi::SiftStatus,
) -> Result<(), sift_host::SiftError> {
    crate::pg::pg_try(|eb| {
        // SAFETY: `pg_try` passes a valid writable `SiftErrBuf` pointer.
        f(unsafe { &mut *eb })
    })
}

/// Converts a non-Ok `(SiftStatus, SiftErrBuf)` from a C host callback into `SiftError`.
#[cfg(feature = "host-pg")]
pub fn host_err(st: sift_abi::SiftStatus, eb: &sift_abi::SiftErrBuf) -> sift_host::SiftError {
    crate::pg::err_from_buf(st, eb)
}
