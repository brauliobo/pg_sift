//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/lz4file.c`
//! - `src/col/f2/scope/handoff.c`

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use super::status_to_err;
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_write,
};
use crate::ffi_guard;

const SIFT_LZ4F_MAGIC: u32 = 0x534C_5A34; // "SLZ4"

/// Exact C ABI layout of `SiftHandoffLen` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftHandoffLen {
    pub shm_len: u64,
    pub raw_len: u64,
    pub disk_len: u64,
}

/// Exact C ABI layout of `SiftScopePoolBudget` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopePoolBudget {
    pub used: u64,
    pub peak: u64,
    pub limit: u64,
    pub live_cx: *mut c_void,
}

/// Exact C ABI layout of `SiftHandoffWriter` (1456 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHandoffWriter {
    pub shm: *mut u8,
    pub cap: u64,
    pub shm_len: u64,
    pub raw_len: u64,
    pub fs: *mut c_void,
    pub name: *const c_char,
    pub mcxt: *mut c_void,
    pub file: *mut HostBufFile,
    pub lz4: [u8; 1376],
    pub budget: *mut CSiftScopePoolBudget,
    pub budget_held: u64,
}

/// Exact C ABI layout of `SiftHandoffReader` (1456 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHandoffReader {
    pub shm: *const u8,
    pub file: *mut HostBufFile,
    pub lz4: [u8; 1376],
    #[cfg(feature = "testing")]
    pub name: [c_char; 64],
}

const _: () = {
    assert!(size_of::<CSiftHandoffLen>() == 24);
    assert!(size_of::<CSiftScopePoolBudget>() == 32);
    assert!(size_of::<CSiftHandoffWriter>() == 1456);
    #[cfg(feature = "testing")]
    assert!(size_of::<CSiftHandoffReader>() == 1456);
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct SiftLz4Footer {
    magic: u32,
    nblks: u32,
    raw_len: u64,
    dir_off: u64,
}

use super::pg_leaf::sift_f2b_hook_handoff_has_offsets;
use super::pg_leaf::sift_f2b_hook_handoff_log_consumed;
use super::pg_leaf::sift_f2b_hook_handoff_log_read;
use super::pg_leaf::sift_f2b_hook_handoff_log_write;
use super::pg_leaf::sift_f2b_hook_spill_append;
use super::pg_leaf::sift_f2b_hook_spill_finish_lz4;
use super::pg_leaf::sift_f2b_hook_spill_free;
use super::pg_leaf::sift_f2b_hook_spill_init;
use super::pg_leaf::sift_f2b_hook_spill_open_lz4;
use super::pg_leaf::sift_f2b_hook_spill_raw_len;
use super::pg_leaf::sift_f2b_hook_spill_read;
use super::pg_leaf::sift_f2b_hook_spill_set_prefix;
use super::pg_leaf::sift_pg_fs_create as sift_f2b_hook_fs_create;
use super::pg_leaf::sift_pg_fs_open as sift_f2b_hook_fs_open;
use super::pg_leaf::sift_pg_handoff_gate as sift_f2b_hook_handoff_gate;
use super::pg_leaf::sift_pg_mcxt_allocated as sift_f2b_hook_mcxt_allocated;

/// Replaces `sift_lz4w_init` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `w`, `f`, `mcxt`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4w_init(
    w: *mut c_void,
    f: *mut HostBufFile,
    mcxt: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: guarded `sift_scope_spill_init`.
        let st = unsafe { sift_f2b_hook_spill_init(w, f, mcxt, &mut eb) };
        let _ = (
            SIFT_LZ4F_MAGIC,
            size_of::<SiftLz4Footer>(),
            sift_host_buffile_read_exact,
            sift_host_buffile_write,
        );
        status_to_err(st, &eb)
    })
}

/// Replaces `sift_lz4w_write` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `w`, `bytes` (`len`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4w_write(
    w: *mut c_void,
    bytes: *const c_void,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_scope_spill_append`.
            unsafe { sift_f2b_hook_spill_append(w, bytes, len, eb) }
        })
    })
}

/// Replaces `sift_lz4w_finish` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `w`, `total_out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4w_finish(
    w: *mut c_void,
    total_out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded seal + footer write + free.
            unsafe { sift_f2b_hook_spill_finish_lz4(w, total_out, eb) }
        })
    })
}

/// Replaces `sift_lz4r_open` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `r`, `f`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4r_open(
    r: *mut c_void,
    f: *mut HostBufFile,
    disk_len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded footer validate & open.
            unsafe { sift_f2b_hook_spill_open_lz4(r, f, disk_len, eb) }
        })
    })
}

/// Replaces `sift_lz4r_read` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `r`, `dst` (`len`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4r_read(
    r: *mut c_void,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_scope_spill_read`.
            unsafe { sift_f2b_hook_spill_read(r, off, len, dst, eb) }
        })
    })
}

/// Replaces `sift_lz4r_close` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `r` and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4r_close(r: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_scope_spill_free`.
            unsafe { sift_f2b_hook_spill_free(r, eb) }
        })
    })
}

/* ---- handoff.c ---- */

/// Replaces `sift_handoff_writer_init` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w` must be a valid writable `SiftHandoffWriter *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_writer_init(
    w: *mut CSiftHandoffWriter,
    shm: *mut u8,
    cap: u64,
    fs: *mut c_void,
    name: *const c_char,
    mcxt: *mut c_void,
) {
    // SAFETY: zero-initializes `w` and populates fields.
    unsafe {
        ptr::write_bytes(w, 0, 1);
        (*w).shm = shm;
        (*w).cap = cap;
        (*w).fs = fs;
        (*w).name = name;
        (*w).mcxt = mcxt;
    }
}

/// Replaces `sift_handoff_writer_set_budget` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w` must be valid; `budget` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_handoff_writer_set_budget(
    w_ptr: *mut CSiftHandoffWriter,
    budget: *mut CSiftScopePoolBudget,
) {
    // SAFETY: `w_ptr` is valid.
    let w = unsafe { &mut *w_ptr };
    if !w.budget.is_null() && w.budget_held > 0 {
        // SAFETY: `w.budget` is valid.
        let b = unsafe { &mut *w.budget };
        b.used -= b.used.min(w.budget_held);
        w.budget_held = 0;
    }
    w.budget = budget;
    if !budget.is_null() && w.shm_len > 0 {
        // SAFETY: `budget` is non-null.
        let b = unsafe { &mut *budget };
        w.budget_held = w.shm_len;
        b.used += w.shm_len;
        if b.used > b.peak {
            b.peak = b.used;
        }
    }
}

fn handoff_shm_take(w: &mut CSiftHandoffWriter, len: u64) -> u64 {
    let avail = w.cap.saturating_sub(w.shm_len);
    let mut take = len.min(avail);
    if take == 0 || !w.file.is_null() {
        return 0;
    }
    if !w.budget.is_null() {
        // SAFETY: `w.budget` is valid.
        let b = unsafe { &mut *w.budget };
        let live = if !b.live_cx.is_null() {
            // SAFETY: reads `MemoryContextMemAllocated`.
            b.used
                .max(unsafe { sift_f2b_hook_mcxt_allocated(b.live_cx) })
        } else {
            b.used
        };
        if live >= b.limit {
            return 0;
        }
        take = take.min(b.limit - live);
        b.used += take;
        w.budget_held += take;
        if live + take > b.peak {
            b.peak = live + take;
        }
    }
    take
}

/// Replaces `sift_handoff_write` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w_ptr`, `bytes` (`len`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_write(
    w_ptr: *mut CSiftHandoffWriter,
    bytes: *const u8,
    len: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w_ptr` is valid.
        let w = unsafe { &mut *w_ptr };
        let take = handoff_shm_take(w, len);
        if take > 0 {
            // SAFETY: `w.shm` has `w.cap >= w.shm_len + take` writable bytes.
            unsafe {
                ptr::copy_nonoverlapping(bytes, w.shm.add(w.shm_len as usize), take as usize)
            };
            w.shm_len += take;
        }
        w.raw_len += len;
        if take == len {
            return Ok(());
        }
        let lz4_ptr = w.lz4.as_mut_ptr().cast::<c_void>();
        // SAFETY: inspects `w.lz4.offsets` before writing.
        let inline_dir = unsafe { !sift_f2b_hook_handoff_has_offsets(lz4_ptr) };
        if w.file.is_null() {
            crate::guard::host_try(|eb| {
                // SAFETY: creates SharedFileSet file in `w.mcxt` inside `SIFT_HOST_TRY`.
                unsafe { sift_f2b_hook_fs_create(w.mcxt, w.fs, w.name, &mut w.file, eb) }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: guarded `sift_lz4w_init`.
                unsafe { sift_f2b_hook_spill_init(lz4_ptr, w.file, w.mcxt, eb) }
            })?;
            if w.shm_len > 0 {
                // SAFETY: sets prefix on `w.lz4` and appends shm prefix.
                unsafe { sift_f2b_hook_spill_set_prefix(lz4_ptr, w.shm, w.shm_len) };
                crate::guard::host_try(|eb| {
                    // SAFETY: guarded `sift_lz4w_write`.
                    unsafe { sift_f2b_hook_spill_append(lz4_ptr, w.shm.cast(), w.shm_len, eb) }
                })?;
            }
        }
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_lz4w_write` for tail bytes.
            unsafe {
                sift_f2b_hook_spill_append(lz4_ptr, bytes.add(take as usize).cast(), len - take, eb)
            }
        })?;
        // SAFETY: optional SIFT_TESTING gate when directory transitions from inline to spilled.
        if inline_dir && unsafe { sift_f2b_hook_handoff_has_offsets(lz4_ptr) } {
            crate::guard::host_try(|eb| {
                // SAFETY: guarded SIFT_TESTING gate callback.
                unsafe { sift_f2b_hook_handoff_gate(0, eb) }
            })?;
        }
        Ok(())
    })
}

/// Replaces `sift_handoff_finish` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w_ptr`, `out`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_finish(
    w_ptr: *mut CSiftHandoffWriter,
    out: *mut CSiftHandoffLen,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `w_ptr` is valid.
        let w = unsafe { &mut *w_ptr };
        let mut res = CSiftHandoffLen {
            shm_len: w.shm_len,
            raw_len: w.raw_len,
            disk_len: 0,
        };
        if !w.file.is_null() {
            // SAFETY: optional SIFT_TESTING debug log before finishing lz4 spill.
            unsafe { sift_f2b_hook_handoff_log_write(w.name, w.lz4.as_ptr().cast()) };
            crate::guard::host_try(|eb| {
                // SAFETY: finishes lz4 spill file inside `SIFT_HOST_TRY`.
                unsafe {
                    sift_f2b_hook_spill_finish_lz4(w.lz4.as_mut_ptr().cast(), &mut res.disk_len, eb)
                }
            })?;
            crate::guard::host_try(|eb| {
                // SAFETY: optional testing gate hook.
                unsafe { sift_f2b_hook_handoff_gate(1, eb) }
            })?;
        }
        if !w.budget.is_null() && w.budget_held > 0 {
            // SAFETY: `w.budget` is valid.
            let b = unsafe { &mut *w.budget };
            b.used -= b.used.min(w.budget_held);
            w.budget_held = 0;
        }
        if !w.file.is_null() {
            // SAFETY: closes PG BufFile.
            unsafe { sift_host_buffile_close(w.file) };
            w.file = ptr::null_mut();
        }
        // SAFETY: `out` is writable.
        unsafe { *out = res };
        Ok(())
    })
}

/// Replaces `sift_handoff_reader_open` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr`, `shm`, `fs`, `name`, and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_open(
    r_ptr: *mut CSiftHandoffReader,
    shm: *const u8,
    len: CSiftHandoffLen,
    fs: *mut c_void,
    name: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: zero-initializes `r_ptr`.
        unsafe { ptr::write_bytes(r_ptr, 0, 1) };
        // SAFETY: `r_ptr` is valid.
        let r = unsafe { &mut *r_ptr };
        r.shm = shm;
        if len.disk_len == 0 {
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: opens SharedFileSet file inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_fs_open(fs, name, &mut r.file, eb) }
        })?;
        let lz4_ptr = r.lz4.as_mut_ptr().cast::<c_void>();
        crate::guard::host_try(|eb| {
            // SAFETY: opens lz4 reader inside `SIFT_HOST_TRY`.
            unsafe { sift_f2b_hook_spill_open_lz4(lz4_ptr, r.file, len.disk_len, eb) }
        })?;
        // SAFETY: sets prefix on `r.lz4`.
        unsafe { sift_f2b_hook_spill_set_prefix(lz4_ptr, shm, len.shm_len) };
        // SAFETY: optional SIFT_TESTING debug log and `r.name` copy.
        unsafe { sift_f2b_hook_handoff_log_read(r_ptr.cast(), name) };
        // SAFETY: reads `r.lz4.raw_len`.
        let got_raw = unsafe { sift_f2b_hook_spill_raw_len(lz4_ptr) };
        if got_raw != len.raw_len {
            return Err(SiftError::CorruptIndex {
                msg: format!(
                    "scope handoff holds {got_raw} bytes including the {} of its slot, not {}",
                    len.shm_len, len.raw_len
                ),
                detail: String::new(),
            });
        }
        Ok(())
    })
}

/// Replaces `sift_handoff_read` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr`, `dst` (`len`), and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_read(
    r_ptr: *mut CSiftHandoffReader,
    off: u64,
    len: u64,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r_ptr` is valid.
        let r = unsafe { &mut *r_ptr };
        if r.file.is_null() {
            // SAFETY: `r.shm` covers `off..off+len`.
            unsafe {
                ptr::copy_nonoverlapping(r.shm.add(off as usize), dst.cast::<u8>(), len as usize)
            };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_scope_spill_read`.
            unsafe { sift_f2b_hook_spill_read(r.lz4.as_mut_ptr().cast(), off, len, dst, eb) }
        })
    })
}

/// Replaces `sift_handoff_reader_close` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr` and `err` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_close(
    r_ptr: *mut CSiftHandoffReader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `r_ptr` is valid.
        let r = unsafe { &mut *r_ptr };
        if !r.file.is_null() {
            // SAFETY: optional SIFT_TESTING debug log before closing reader.
            unsafe { sift_f2b_hook_handoff_log_consumed(r_ptr.cast()) };
        }
        crate::guard::host_try(|eb| {
            // SAFETY: guarded `sift_scope_spill_free`.
            unsafe { sift_f2b_hook_spill_free(r.lz4.as_mut_ptr().cast(), eb) }
        })?;
        if !r.file.is_null() {
            // SAFETY: closes PG BufFile.
            unsafe { sift_host_buffile_close(r.file) };
            r.file = ptr::null_mut();
        }
        Ok(())
    })
}
