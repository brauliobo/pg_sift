//! Shared helpers, constants, and Format 2 table/lock/col-delta C-ABI layout types for `crate::table`.

#[cfg(feature = "host-pg")]
use core::ffi::{CStr, c_char, c_int, c_void};
#[cfg(feature = "host-pg")]
use core::mem::{offset_of, size_of};
#[cfg(feature = "host-pg")]
use core::ptr;
#[cfg(feature = "host-pg")]
use std::ffi::CString;

#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
#[cfg(feature = "host-pg")]
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_shm::RelFileLocator;
#[cfg(feature = "host-pg")]
use sift_table_f2::lock::RowLockKey;

#[cfg(feature = "host-pg")]
pub use crate::cd::dir_cov_pg::{sift_col_delta_check_link, sift_col_delta_page_check};
#[cfg(feature = "host-pg")]
pub use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_OID};
#[cfg(feature = "host-pg")]
pub use sift_pg_base::abi::consts::{
    SIFT_META_QUARANTINED, SUBXACT_EVENT_ABORT_SUB, SUBXACT_EVENT_COMMIT_SUB, XACT_EVENT_ABORT,
    XACT_EVENT_COMMIT, XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT,
    XACT_EVENT_PRE_COMMIT, XACT_EVENT_PREPARE,
};
#[cfg(feature = "host-pg")]
use sift_pg_base::c_host::sift_host_alloc;
#[cfg(feature = "host-pg")]
pub use sift_pg_base::guard::err_from_buf;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::opt_slice;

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
pub unsafe fn load_atomic_fn_ptr<F: Copy>(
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

/// Reinterprets a non-null C function pointer stored as `*const c_void` as typed `F`.
///
/// # Safety
/// `raw` must be a valid non-null function pointer of type `F`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn cast_fn_ptr<F: Copy>(raw: *const c_void) -> Option<F> {
    const {
        assert!(size_of::<*mut c_void>() == size_of::<Option<F>>());
        assert!(core::mem::align_of::<*mut c_void>() == core::mem::align_of::<Option<F>>());
    }
    // SAFETY: caller guarantees `raw` is null or a valid `F`; `Option<fn>` has pointer layout.
    unsafe {
        AtomicFnPtrCast {
            raw: raw.cast_mut(),
        }
        .typed
    }
}

// ---- Shared Format 2 table / col-delta / PG constants ----
#[cfg(feature = "host-pg")]
pub const LOCK_TUPLE_EXCLUSIVE: c_int = 3;
#[cfg(feature = "host-pg")]
pub const LW_EXCLUSIVE: c_int = 0;
#[cfg(feature = "host-pg")]
pub const LW_SHARED: c_int = 1;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SEC_TID_HASH;
#[cfg(feature = "host-pg")]
pub const SIFT_BLOB_FLAG_INLINE: u16 = 1 << 1;
#[cfg(feature = "host-pg")]
pub const SIFT_BLOB_FLAG_LZ4: u16 = 1 << 0;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CDCOL_KIND_MASK;
#[cfg(feature = "host-pg")]
pub const SIFT_CDC_FOLD: c_int = 1;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CD_ATT_TID_REMAP;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CD_OK;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CDPG_CHAIN_MASK;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_COL_DELTA_MAX_REC_BYTES;
#[cfg(feature = "host-pg")]
pub const SIFT_COL_DELTA_PAGE_ROOM: u32 = 8088;
#[cfg(feature = "host-pg")]
pub const SIFT_COL_DELTA_RUN_OUT_BYTES: usize = 8192;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CONN_OK;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_DEFAULTS_OK;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_GDESC_ALL_FROZEN;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_GDESC_SINGLE_XACT;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_H_ABORTED;
#[cfg(feature = "host-pg")]
pub const SIFT_PAGE_HDR_SIZE: usize = 24;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_PART_CHANGE;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_PART_COMPACT;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_PD_TID_SUCC;
#[cfg(feature = "host-pg")]
pub const SIFT_PT_COL_DELTA: u16 = 42;
#[cfg(feature = "host-pg")]
pub const SIFT_PT_COL_DELTA_DIR: u16 = 47;
#[cfg(feature = "host-pg")]
pub const SIFT_ROCOMPAT_TABLE_VM: u64 = 1u64 << 5;
#[cfg(feature = "host-pg")]
pub const SIFT_ROWLOCK_BUCKETS: usize = 64;
#[cfg(feature = "host-pg")]
pub const SIFT_ROWLOCK_PARTITIONS: usize = 256;
#[cfg(feature = "host-pg")]
pub const SIFT_SPEC_ACTIVE: c_int = 1;
#[cfg(feature = "host-pg")]
pub const SIFT_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;
#[cfg(feature = "host-pg")]
pub const SIFT_TBL_OFFMASK_WORDS: usize = 5;
#[cfg(feature = "host-pg")]
pub const SIFT_TBL_WIDE_THRESHOLD: u32 = 4096;
#[cfg(feature = "host-pg")]
pub const SIFT_XL_CDDIR_NEW_PAGE: u16 = 1 << 0;
#[cfg(feature = "host-pg")]
pub const SIFT_XL_CDDIR_PREFIX: u16 = 1 << 7;
#[cfg(feature = "host-pg")]
pub const SIFT_XL_CDDIR_V2_COV: u16 = 1 << 8;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_XSTAT_COMMITTED;
#[cfg(feature = "host-pg")]
pub const TUPLE_LOCK_FLAG_LOCK_UPDATE_IN_PROGRESS: u8 = 1 << 0;
#[cfg(feature = "host-pg")]
pub const XACT_EVENT_PARALLEL_PRE_COMMIT: c_int = 6;

#[cfg(feature = "host-pg")]
pub const LOCK_WAIT_BLOCK: c_int = 0;
#[cfg(feature = "host-pg")]
pub const LOCK_WAIT_SKIP: c_int = 1;
#[cfg(feature = "host-pg")]
pub const SIFT_CDDIR_CHAIN_MASK: u16 = 1;
#[cfg(feature = "host-pg")]
pub const SIFT_CDDIR_MAGIC: u32 = 0x4344_4452;
#[cfg(feature = "host-pg")]
pub const SIFT_CDDIR_VER: u16 = 1;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CDLA_INDEXED_DIR;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_CDPG_LEAVES;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_PARTENTRY_HAS_COL_DELTA;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SIFT_PD_TID_MASK;
#[cfg(feature = "host-pg")]
pub const SK_SEARCHARRAY: u32 = 0x0020;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SNAPSHOT_ANY;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SNAPSHOT_DIRTY;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::SNAPSHOT_MVCC;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::TM_BEING_MODIFIED;
#[cfg(feature = "host-pg")]
pub const TM_DELETED: c_int = 4;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::TM_OK;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::TM_SELF_MODIFIED;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::consts_shared::TM_UPDATED;

/// Well-known SQLSTATE tags understood by `sift_r3_raise_err_try`.
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_INTERNAL: c_int = 0;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_INVALID_PARAM: c_int = 1;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_FEATURE_NOT_SUPPORTED: c_int = 2;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_PROGRAM_LIMIT_EXCEEDED: c_int = 3;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_LOCK_NOT_AVAILABLE: c_int = 4;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_UNDEFINED_COLUMN: c_int = 5;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_UNDEFINED_OBJECT: c_int = 6;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_EVENT_TRIGGER_PROTOCOL: c_int = 7;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_WRONG_OBJECT_TYPE: c_int = 8;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_SERIALIZATION_FAILURE: c_int = 9;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_TOO_MANY_COLUMNS: c_int = 10;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_OBJ_NOT_PREREQ: c_int = 11;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_DEPENDENT_OBJECTS: c_int = 12;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_DUPLICATE_COLUMN: c_int = 13;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_DATATYPE_MISMATCH: c_int = 14;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_DATA_CORRUPTED: c_int = 15;
#[cfg(feature = "host-pg")]
pub const TABLE_ERR_UNDEFINED_TABLE: c_int = 16;

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_r3_raise_err_try(
        code_tag: c_int,
        msg: *const c_char,
        detail: *const c_char,
        hint: *const c_char,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

// ---- Shared C-ABI layout types ----

/// C-ABI layout matching `SiftTouched` (`src/table/f2/lock/ffi.h`).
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

/// C-ABI layout matching `SiftRowLockPeek` (`src/table/f2/lock/ffi.h`).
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

/// C-ABI layout matching `SiftMxMembers` (`src/table/f2/lock/ffi.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMxMembers {
    pub mx: u32,
    pub members: *mut CMultiXactMember,
    pub running: *mut bool,
    pub n: i32,
}

/// C-ABI layout matching `SiftXidAsk` (`src/table/f2/lock/ffi.h`).
#[cfg(feature = "host-pg")]
pub const SIFT_ASK_MAX: usize = 32;
#[cfg(feature = "host-pg")]
pub const SIFT_ASK_ROUNDS: i32 = 4;

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftXidAsk {
    pub rel: *mut sift_abi::HostRel,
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

/// C-ABI layout matching `SiftHoldOutside` (`src/table/f2/lock/ffi.h`).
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

// ---- Shared helpers ----

#[cfg(feature = "host-pg")]
pub fn matching_keys<'a, K: Copy + 'a, V: 'a>(
    iter: impl Iterator<Item = (&'a K, &'a V)>,
    pred: impl Fn(&V) -> bool,
) -> Vec<K> {
    iter.filter(|(_, v)| pred(v)).map(|(k, _)| *k).collect()
}

#[cfg(feature = "host-pg")]
pub fn unsupported_format_major_err(kind: &str, major: u16, ver: &str, hint: &str) -> SiftError {
    raise_pg_err(
        TABLE_ERR_FEATURE_NOT_SUPPORTED,
        &format!("{kind} has no engine for format major {major} in pg_sift {ver}"),
        None,
        Some(hint),
    )
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn router_ops_or_err(
    kind: &str,
    major: u16,
    f1_ops: *const c_void,
    f2_ops: *const c_void,
    hint: &str,
) -> Result<*const c_void, SiftError> {
    match major {
        1 => Ok(f1_ops),
        2 => Ok(f2_ops),
        _ => {
            // SAFETY: `sift_r3_module_version` returns a static NUL-terminated version string.
            let ver = unsafe { cstr_str(sift_r3_module_version()) };
            Err(unsupported_format_major_err(kind, major, ver, hint))
        }
    }
}

#[cfg(feature = "host-pg")]
#[inline]
pub fn oom_err() -> SiftError {
    SiftError::Oom {
        msg: "out of memory".to_owned(),
        hint: String::new(),
    }
}

/// PostgreSQL-compatible `hash_combine(a, b)` (`src/include/common/hashfn.h`).
#[cfg(feature = "host-pg")]
#[inline]
pub fn pg_hash_combine(a: u32, b: u32) -> u32 {
    a ^ b
        .wrapping_add(0x9e37_79b9)
        .wrapping_add(a << 6)
        .wrapping_add(a >> 2)
}

/// Converts a nullable C string pointer to `&[u8]` (empty if null).
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn cstr_bytes<'a>(p: *const c_char) -> &'a [u8] {
    if p.is_null() {
        b""
    } else {
        // SAFETY: caller guarantees `p` is a valid NUL-terminated C string.
        unsafe { CStr::from_ptr(p) }.to_bytes()
    }
}

/// Converts a nullable C string pointer to UTF-8 `&str` (empty if null or non-UTF8).
///
/// # Safety
/// If non-null, `p` must point to a valid NUL-terminated C string.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn cstr_str<'a>(p: *const c_char) -> &'a str {
    // SAFETY: caller guarantees `p` is null or a valid NUL-terminated C string.
    core::str::from_utf8(unsafe { cstr_bytes(p) }).unwrap_or("")
}

/// Allocates `bytes` in `cx` (null => `CurrentMemoryContext`) via `sift_host_alloc`.
#[cfg(feature = "host-pg")]
pub fn pg_alloc_in(
    cx: *mut HostMemCtx,
    bytes: usize,
    zero: bool,
) -> Result<*mut c_void, SiftError> {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` runs under `SIFT_HOST_TRY` and populates `eb` on failure.
    let ptr = unsafe { sift_host_alloc(cx, ptr::null_mut(), bytes.max(1), 8, zero, &mut eb) };
    if ptr.is_null() {
        return Err(if eb.status != 0 {
            err_from_buf(SiftStatus::ErrOom, &eb)
        } else {
            oom_err()
        });
    }
    Ok(ptr)
}

/// Duplicates `bytes` as a NUL-terminated C string in `cx` (null => `CurrentMemoryContext`).
#[cfg(feature = "host-pg")]
pub fn pg_strdup_in(cx: *mut HostMemCtx, bytes: &[u8]) -> Result<*mut c_char, SiftError> {
    let raw = pg_alloc_in(cx, bytes.len() + 1, false)?.cast::<u8>();
    // SAFETY: `raw` has capacity `bytes.len() + 1` freshly allocated by `pg_alloc_in`.
    unsafe {
        sift_pg_base::guard::write_cstr(raw, bytes.as_ref());
    }
    Ok(raw.cast::<c_char>())
}

/// Raises a PostgreSQL error with an exact SQLSTATE via `SIFT_HOST_TRY` so
/// `sift_ffi_top->saved_err` preserves the exact PG `ErrorData` without
/// `longjmp` ever crossing a Rust frame.
#[cfg(feature = "host-pg")]
pub fn raise_pg_err(
    code_tag: c_int,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftError {
    let c_msg =
        CString::new(msg).unwrap_or_else(|_| CString::new("sift error").unwrap_or_default());
    let c_det = detail.and_then(|s| CString::new(s).ok());
    let c_hnt = hint.and_then(|s| CString::new(s).ok());
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_r3_raise_err_try` captures the PG `ErrorData` inside `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_raise_err_try(
            code_tag,
            c_msg.as_ptr(),
            c_det.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            c_hnt.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            &mut eb,
        )
    };
    err_from_buf(st, &eb)
}

/// Invokes fallible Rust logic inside a `SiftFfiFrame` and raises any `SiftError` via PG.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn tbl_pg_void(rel: *mut sift_abi::HostRel, f: impl FnOnce() -> Result<(), SiftError>) {
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::types::pg_rs_call(rel, |eb| crate::guard::run_ffi(eb, f));
    }
}

/// Invokes fallible Rust logic returning `T: Default` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn tbl_pg_val<T: Default>(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<T, SiftError>,
) -> T {
    let mut out = T::default();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::types::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes fallible Rust logic returning `*mut T` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn tbl_pg_ptr<T>(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<*mut T, SiftError>,
) -> *mut T {
    let mut out: *mut T = ptr::null_mut();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::types::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes fallible Rust logic returning `*const T` inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn tbl_pg_cptr<T>(
    rel: *mut sift_abi::HostRel,
    f: impl FnOnce() -> Result<*const T, SiftError>,
) -> *const T {
    let mut out = ptr::null();
    // SAFETY: `pg_rs_call` pushes/pops `SiftFfiFrame` and diverges only after `f` drops.
    unsafe {
        crate::types::pg_rs_call(rel, |eb| {
            crate::guard::run_ffi(eb, || {
                out = f()?;
                Ok(())
            })
        });
    }
    out
}

/// Invokes a `(*mut SiftErrBuf) -> SiftStatus` Rust FFI body inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn rs_void(rel: *mut sift_abi::HostRel, f: impl FnOnce(*mut SiftErrBuf) -> SiftStatus) {
    // SAFETY: delegates to `pg_rs_call`.
    unsafe { crate::types::pg_rs_call(rel, f) };
}

/// Invokes a `(*mut T, *mut SiftErrBuf) -> SiftStatus` Rust FFI body inside a `SiftFfiFrame`.
///
/// # Safety
/// Must be called from a PostgreSQL backend thread; `rel` is null or a valid `Relation`.
#[cfg(feature = "host-pg")]
#[inline]
pub unsafe fn rs_out<T: Copy>(
    rel: *mut sift_abi::HostRel,
    init: T,
    f: impl FnOnce(*mut T, *mut SiftErrBuf) -> SiftStatus,
) -> T {
    let mut out = init;
    // SAFETY: delegates to `pg_rs_call`.
    unsafe { crate::types::pg_rs_call(rel, |eb| f(&mut out, eb)) };
    out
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
pub unsafe fn init_page_recs<'a>(
    pg: *const core::ffi::c_char,
    hdrs_only: bool,
) -> (&'a [u8], crate::types::CSiftColDeltaRecs) {
    use crate::host::{sift_col_delta_recs_init, sift_col_delta_recs_init_hdrs};
    use crate::types::CSiftColDeltaRecs;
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
pub unsafe fn finish_page_check(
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

/// `Sync` wrapper around `CCacheKind` for static PG cache registrations.
#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct SyncCacheKind(pub crate::types::CCacheKind);
// SAFETY: `CCacheKind` contains only static C strings and function pointers.
#[cfg(feature = "host-pg")]
unsafe impl Sync for SyncCacheKind {}
#[cfg(feature = "host-pg")]
// SAFETY: the same static contents may move between threads.
unsafe impl Send for SyncCacheKind {}

/// Prefix mirror of `SiftScopeDecl` (`src/col/scope/decl.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CScopeDecl {
    pub spec: *const c_void,
    pub member_leaf: c_int,
    pub time_leaf: c_int,
}

/// Mirror of `SiftF2ColMap` (`src/table/f2/ddl.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ColMap {
    pub cur_ncols: u16,
    pub has_missing: bool,
    pub _pad: u8,
    pub phys_ncols: c_int,
    pub leaf_of_phys: *mut i16,
    pub phys_col: *mut i16,
    pub mode: *mut c_int,
    pub old_scale: *mut u8,
    pub phys_kind: *mut u8,
    pub missing_val: *mut usize,
    pub missing_null: *mut bool,
    pub missing_cell: *mut sift_pg_base::abi::sift_types::CSiftCell,
}

/// Mirror of `SiftF2Spans` (`src/table/f2/scan.h`).
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::abi::sift_types::CSiftF2Spans;

/// Mirror of `SiftTblF2Bulk` (`src/table/f2/dml.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTblF2Bulk {
    pub rel: *mut sift_abi::HostRel,
    pub store: *mut crate::types::CSiftF2Store,
    pub stage: *mut sift_abi::HostTransactionStage,
    pub nrows: u64,
}

/// Mirror of `SiftVacItem` (`src/table/f2/vacuum.c`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVacItem {
    pub part: sift_pg_base::abi::sift_types::CSiftPartDesc,
    pub xid: u64,
    pub gen_id: u64,
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_col_delta_part_map_unref(map: *mut c_void);
    pub fn sift_f2_pg_tranche(tr: c_int, name: *const c_char) -> c_int;
    pub fn sift_pg_xid_follows(a: u32, b: u32) -> bool;
    pub fn sift_r3_module_version() -> *const c_char;
    pub fn sift_tbl_f2_pg_log(elevel: c_int, msg: *const c_char);
}
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_crc32c;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_f2_inval_hits;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_f2_invalidator_register;
#[cfg(feature = "host-pg")]
#[allow(unused_imports)]
pub use sift_pg_base::pg::externs::sift_pg_xid_precedes;

#[cfg(feature = "host-pg")]
pub(crate) unsafe fn tbl_pg_out<T>(
    rel: *mut sift_abi::HostRel,
    mut out: T,
    f: impl FnOnce(&mut T) -> Result<(), SiftError>,
) -> T {
    unsafe { tbl_pg_void(rel, || f(&mut out)) };
    out
}
