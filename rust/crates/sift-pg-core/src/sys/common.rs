//! Shared C-ABI mirrors, constants, and helpers deduplicated across `crate::sys`.

#[cfg(feature = "host-pg")]
use core::ffi::{c_char, c_int, c_void};

#[cfg(feature = "host-pg")]
pub use sift_abi::ffi::CRelFileLocator;
pub use sift_abi::pg::BLCKSZ;
#[cfg(feature = "host-pg")]
pub use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_OID};
#[cfg(feature = "host-pg")]
use sift_abi::{
    SIFT_RS_ERR_DETAIL_CAP, SIFT_RS_ERR_HINT_CAP, SIFT_RS_ERR_MSG_CAP, SiftErrBuf, SiftStatus,
};

#[cfg(feature = "host-pg")]
pub use crate::abi::consts::MAX_BLOCK_NUMBER;

/// 4 KiB-aligned page-sized scratch buffer (`PGIOAlignedBlock`, `BLCKSZ` bytes).
#[repr(C, align(4096))]
#[derive(Debug)]
pub struct AlignedPage(pub [u8; BLCKSZ]);

impl AlignedPage {
    #[inline]
    pub const fn zeroed() -> Self {
        Self([0u8; BLCKSZ])
    }
}

/// PostgreSQL `LockRelId` (`storage/lock.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CLockRelId {
    pub rel_id: u32,
    pub db_id: u32,
}

/// PostgreSQL `FullTransactionId` (`access/transam.h`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CFullTransactionId {
    pub value: u64,
}

/// Shared DSA attachment request passed to `sift_crt_leaf_query` (`Q_SHM_*`).
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Debug)]
pub struct DsaAttachReq {
    pub shared: *mut c_void,
    pub tranche: c_int,
    pub local: *mut *mut c_void,
    pub cx: *mut *mut c_void,
    pub registered: *mut bool,
    pub create: bool,
    pub keep: bool,
    pub ctx_name: *const c_char,
    pub test_name: *const c_char,
    pub leave: unsafe extern "C" fn(c_int, usize),
    pub arg: usize,
}

#[cfg(feature = "host-pg")]
pub const INVALID_TXID: u32 = 0;
#[cfg(feature = "host-pg")]
pub const FIRST_NORMAL_TXID: u32 = 3;
pub const SIFT_SB_SHIFT: u32 = if cfg!(feature = "sb-shift-3") { 3 } else { 8 };
#[cfg(feature = "host-pg")]
pub const ERRCODE_OBJECT_NOT_IN_PREREQ: i32 = crate::abi::consts::pg_sqlstate(b"55000") as i32;

#[cfg(feature = "host-pg")]
#[inline]
pub const fn txid_is_normal(xid: u32) -> bool {
    xid >= FIRST_NORMAL_TXID
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn txid_precedes(id1: u32, id2: u32) -> bool {
    (id1.wrapping_sub(id2) as i32) < 0
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn fxid_is_valid(fxid: u64) -> bool {
    fxid != 0
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn sift_fold64(a: u64, b: u64) -> u64 {
    a.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(b)
}

#[cfg(feature = "host-pg")]
#[inline]
pub const fn sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xFF51_AFD7_ED55_8CCD);
    x ^= x >> 33;
    x = x.wrapping_mul(0xC4CE_B9FE_1A85_EC53);
    x ^ (x >> 33)
}

/// Copies a Rust UTF-8 string into a fixed-capacity C NUL-terminated `c_char` buffer.
#[cfg(feature = "host-pg")]
pub fn copy_cstr(dst: &mut [c_char], src: &str) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let bytes = src.as_bytes();
    let max_copy = dst.len() - 1;
    let mut n = bytes.len().min(max_copy);
    while n > 0 && (bytes[n - 1] == 0) {
        n -= 1;
    }
    for (i, &b) in bytes[..n].iter().enumerate() {
        dst[i] = b as c_char;
    }
    dst[n] = 0;
    n as u32
}

/// Copies a Rust UTF-8 string into a fixed-capacity NUL-terminated `u8` buffer.
#[cfg(feature = "host-pg")]
pub fn copy_cstr_u8(dst: &mut [u8], src: &str) -> u32 {
    if dst.is_empty() {
        return 0;
    }
    let bytes = src.as_bytes();
    let max_copy = dst.len() - 1;
    let mut n = bytes.len().min(max_copy);
    while n > 0 && (bytes[n - 1] == 0) {
        n -= 1;
    }
    dst[..n].copy_from_slice(&bytes[..n]);
    dst[n] = 0;
    n as u32
}

/// Populates a `SiftErrBuf` with status, message, optional detail, and optional hint.
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[cfg(feature = "host-pg")]
pub unsafe fn set_err(
    err: *mut SiftErrBuf,
    st: SiftStatus,
    msg: &str,
    detail: Option<&str>,
    hint: Option<&str>,
) -> SiftStatus {
    // SAFETY: caller passes a valid writable `SiftErrBuf` or null.
    if let Some(eb) = unsafe { err.as_mut() } {
        eb.status = st as u32;
        eb.arg0 = 0;
        eb.arg1 = 0;
        eb.msg_len = copy_cstr_u8(&mut eb.msg[..SIFT_RS_ERR_MSG_CAP], msg);
        eb.detail_len = match detail {
            Some(d) => copy_cstr_u8(&mut eb.detail[..SIFT_RS_ERR_DETAIL_CAP], d),
            None => {
                eb.detail[0] = 0;
                0
            }
        };
        eb.hint_len = match hint {
            Some(h) => copy_cstr_u8(&mut eb.hint[..SIFT_RS_ERR_HINT_CAP], h),
            None => {
                eb.hint[0] = 0;
                0
            }
        };
    }
    st
}

/// Reads a C string pointer into a `&str` lossily-free (returns `""` on null or invalid UTF-8).
///
/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[cfg(feature = "host-pg")]
pub unsafe fn cstr_or_empty<'a>(ptr: *const c_char) -> &'a str {
    if ptr.is_null() {
        return "";
    }
    // SAFETY: caller guarantees `ptr` is NUL-terminated.
    unsafe { core::ffi::CStr::from_ptr(ptr) }
        .to_str()
        .unwrap_or("")
}
