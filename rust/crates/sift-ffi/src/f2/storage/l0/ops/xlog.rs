//! Live C-ABI cutover replacing `src/col/f2/l0/xlog.c`.

use core::ffi::{c_char, c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2::storage::common::err_from_buf;
use crate::f2::storage::granule::part::write_abi::sift_r3_gpw_xid_to_fxid;
use crate::f2::storage::l0::ops::{
    CXlL0Append, sift_r3_l0_xlog_append_try, sift_r3_l0_xlog_desc_try, sift_r3_l0_xlog_redo_try,
};

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_r3_l0_xlog_append(
    rel: *mut c_void,
    buf: c_int,
    part_gen: u64,
    part_id: u32,
    prev_blk: u32,
    chain_pages: u16,
    chain_rows: u32,
    page_flags: u16,
    is_new: bool,
    seal: bool,
    batch: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // Verified SiftL0BatchHeader: nrows@0 (u32), bytes@4 (u32), xmin@8 (u32)
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let bytes = unsafe { *batch.cast::<u8>().add(4).cast::<u32>() };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        let xmin = unsafe { *batch.cast::<u8>().add(8).cast::<u32>() };
        let rec = CXlL0Append {
            part_gen,
            // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
            fxid: unsafe { sift_r3_gpw_xid_to_fxid(xmin) },
            prev_blk,
            part_id,
            chain_rows,
            chain_pages,
            page_flags,
            batch_bytes: bytes as u16,
            is_new: u8::from(is_new),
            seal: u8::from(seal),
            pad: 0,
        };
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_xlog_append_try(rel, buf, &rec, batch, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_xlog_redo(r: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_xlog_redo_try(r, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}

/// # Safety
/// Caller must uphold C-ABI pointer, alignment, and lifetime invariants.
pub unsafe extern "C" fn sift_r3_l0_xlog_desc(
    buf: *mut c_void,
    r: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: FFI/host call with caller-validated C-ABI pointers and context.
        let rc = unsafe { sift_r3_l0_xlog_desc_try(buf, r, &mut eb) };
        if rc != SiftStatus::Ok {
            return Err(err_from_buf(rc, &eb));
        }
        Ok(())
    })
}
