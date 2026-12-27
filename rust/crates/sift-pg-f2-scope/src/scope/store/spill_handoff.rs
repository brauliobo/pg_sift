//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/lz4file.c`
//! - `src/col/f2/scope/handoff.c`

use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_pg_base::host_result;

use sift_abi::{HostBufFile, HostMemCtx, PgSharedFileSet, SiftErrBuf};
use sift_host::SiftError;

use super::status_to_err;
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_read_exact, sift_host_buffile_write,
};

use crate::f2::scope::common::SIFT_LZ4F_MAGIC; // "SLZ4"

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
    pub live_cx: *mut HostMemCtx,
}

/// Exact C ABI layout of `SiftHandoffWriter` (1456 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftHandoffWriter {
    pub shm: *mut u8,
    pub cap: u64,
    pub shm_len: u64,
    pub raw_len: u64,
    pub fs: *mut PgSharedFileSet,
    pub name: *const c_char,
    pub mcxt: *mut HostMemCtx,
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

use super::pg_leaf::{
    sift_f2b_hook_handoff_has_offsets, sift_f2b_hook_handoff_log_consumed,
    sift_f2b_hook_handoff_log_read, sift_f2b_hook_handoff_log_write, sift_f2b_hook_spill_append,
    sift_f2b_hook_spill_finish_lz4, sift_f2b_hook_spill_free, sift_f2b_hook_spill_init,
    sift_f2b_hook_spill_open_lz4, sift_f2b_hook_spill_raw_len, sift_f2b_hook_spill_read,
    sift_f2b_hook_spill_set_prefix, sift_pg_fs_create as sift_f2b_hook_fs_create,
    sift_pg_fs_open as sift_f2b_hook_fs_open, sift_pg_handoff_gate as sift_f2b_hook_handoff_gate,
    sift_pg_mcxt_allocated as sift_f2b_hook_mcxt_allocated,
};

/// Replaces `sift_lz4w_init` (`src/col/f2/scope/lz4file.c`).
///
/// # Safety
/// `w`, `f`, `mcxt` must be valid.
pub(crate) unsafe fn sift_rs_f2b_lz4w_init(
    w: *mut c_void,
    f: *mut HostBufFile,
    mcxt: *mut HostMemCtx,
) -> Result<(), sift_host::SiftError> {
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
}

pub(crate) use super::pg_leaf::sift_f2b_hook_spill_append as sift_rs_f2b_lz4w_write;

pub(crate) use super::pg_leaf::sift_f2b_hook_spill_finish_lz4 as sift_rs_f2b_lz4w_finish;

pub(crate) use super::pg_leaf::sift_f2b_hook_spill_open_lz4 as sift_rs_f2b_lz4r_open;

pub(crate) use super::pg_leaf::sift_f2b_hook_spill_read as sift_rs_f2b_lz4r_read;

pub(crate) use super::pg_leaf::sift_f2b_hook_spill_free as sift_rs_f2b_lz4r_close;

/* ---- handoff.c ---- */

/// Replaces `sift_handoff_writer_init` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w` must be a valid writable `SiftHandoffWriter *`.
pub(crate) unsafe fn sift_handoff_writer_init(
    w: *mut CSiftHandoffWriter,
    shm: *mut u8,
    cap: u64,
    fs: *mut PgSharedFileSet,
    name: *const c_char,
    mcxt: *mut HostMemCtx,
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
pub(crate) unsafe fn sift_handoff_writer_set_budget(
    w_ptr: *mut CSiftHandoffWriter,
    budget: *mut CSiftScopePoolBudget,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &mut *w_ptr;
        if !w.budget.is_null() && w.budget_held > 0 {
            let b = &mut *w.budget;
            b.used -= b.used.min(w.budget_held);
            w.budget_held = 0;
        }
        w.budget = budget;
        if !budget.is_null() && w.shm_len > 0 {
            let b = &mut *budget;
            w.budget_held = w.shm_len;
            b.used += w.shm_len;
            if b.used > b.peak {
                b.peak = b.used;
            }
        }
    }
}

fn handoff_shm_take(w: &mut CSiftHandoffWriter, len: u64) -> u64 {
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
    unsafe {
        let avail = w.cap.saturating_sub(w.shm_len);
        let mut take = len.min(avail);
        if take == 0 || !w.file.is_null() {
            return 0;
        }
        if !w.budget.is_null() {
            let b = &mut *w.budget;
            let live = if !b.live_cx.is_null() {
                b.used.max(sift_f2b_hook_mcxt_allocated(b.live_cx))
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
}

/// Replaces `sift_handoff_write` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w_ptr`, `bytes` (`len`) must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_write(
    w_ptr: *mut CSiftHandoffWriter,
    bytes: *const u8,
    len: u64,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &mut *w_ptr;
        let take = handoff_shm_take(w, len);
        if take > 0 {
            ptr::copy_nonoverlapping(bytes, w.shm.add(w.shm_len as usize), take as usize);
            w.shm_len += take;
        }
        w.raw_len += len;
        if take == len {
            return Ok(());
        }
        let lz4_ptr = w.lz4.as_mut_ptr().cast::<c_void>();
        let inline_dir = !sift_f2b_hook_handoff_has_offsets(lz4_ptr.cast());
        if w.file.is_null() {
            host_result!(sift_f2b_hook_fs_create(w.mcxt, w.fs, w.name, &mut w.file))?;
            host_result!(sift_f2b_hook_spill_init(lz4_ptr, w.file, w.mcxt))?;
            if w.shm_len > 0 {
                sift_f2b_hook_spill_set_prefix(lz4_ptr.cast(), w.shm, w.shm_len);
                host_result!(sift_f2b_hook_spill_append(lz4_ptr, w.shm.cast(), w.shm_len))?;
            }
        }

        sift_pg_base::host_result!(sift_f2b_hook_spill_append(
            lz4_ptr,
            bytes.add(take as usize).cast(),
            len - take
        ))?;
        if inline_dir && sift_f2b_hook_handoff_has_offsets(lz4_ptr.cast()) {
            host_result!(sift_f2b_hook_handoff_gate(0))?;
        }
        Ok(())
    }
}

/// Replaces `sift_handoff_finish` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `w_ptr`, `out` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_finish(
    w_ptr: *mut CSiftHandoffWriter,
    out: *mut CSiftHandoffLen,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let w = &mut *w_ptr;
        let mut res = CSiftHandoffLen {
            shm_len: w.shm_len,
            raw_len: w.raw_len,
            disk_len: 0,
        };
        if !w.file.is_null() {
            sift_f2b_hook_handoff_log_write(w.name, w.lz4.as_ptr().cast());

            host_result!(sift_f2b_hook_spill_finish_lz4(
                w.lz4.as_mut_ptr().cast(),
                &mut res.disk_len
            ))?;
            host_result!(sift_f2b_hook_handoff_gate(1))?;
        }
        if !w.budget.is_null() && w.budget_held > 0 {
            let b = &mut *w.budget;
            b.used -= b.used.min(w.budget_held);
            w.budget_held = 0;
        }
        if !w.file.is_null() {
            sift_host_buffile_close(w.file);
            w.file = ptr::null_mut();
        }
        *out = res;
        Ok(())
    }
}

/// Replaces `sift_handoff_reader_open` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr`, `shm`, `fs`, `name` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_open(
    r_ptr: *mut CSiftHandoffReader,
    shm: *const u8,
    len: CSiftHandoffLen,
    fs: *mut PgSharedFileSet,
    name: *const c_char,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        ptr::write_bytes(r_ptr, 0, 1);
        let r = &mut *r_ptr;
        r.shm = shm;
        if len.disk_len == 0 {
            return Ok(());
        }
        host_result!(sift_f2b_hook_fs_open(fs, name, &mut r.file))?;
        let lz4_ptr = r.lz4.as_mut_ptr().cast::<c_void>();
        host_result!(sift_f2b_hook_spill_open_lz4(lz4_ptr, r.file, len.disk_len))?;
        sift_f2b_hook_spill_set_prefix(lz4_ptr.cast(), shm, len.shm_len);
        sift_f2b_hook_handoff_log_read(r_ptr, name);
        let got_raw = sift_f2b_hook_spill_raw_len(lz4_ptr.cast());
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
    }
}

/// Replaces `sift_handoff_read` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr`, `dst` (`len`) must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_read(
    r_ptr: *mut CSiftHandoffReader,
    off: u64,
    len: u64,
    dst: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *r_ptr;
        if r.file.is_null() {
            ptr::copy_nonoverlapping(r.shm.add(off as usize), dst.cast::<u8>(), len as usize);
            return Ok(());
        }

        sift_pg_base::host_result!(sift_f2b_hook_spill_read(
            r.lz4.as_mut_ptr().cast(),
            off,
            len,
            dst
        ))
    }
}

/// Replaces `sift_handoff_reader_close` (`src/col/f2/scope/handoff.c`).
///
/// # Safety
/// `r_ptr` must be valid.
pub(crate) unsafe fn sift_rs_f2b_handoff_reader_close(
    r_ptr: *mut CSiftHandoffReader,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *r_ptr;
        if !r.file.is_null() {
            sift_f2b_hook_handoff_log_consumed(r_ptr);
        }
        host_result!(sift_f2b_hook_spill_free(r.lz4.as_mut_ptr().cast()))?;
        if !r.file.is_null() {
            sift_host_buffile_close(r.file);
            r.file = ptr::null_mut();
        }
        Ok(())
    }
}
