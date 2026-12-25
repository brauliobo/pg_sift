//! Live C-ABI cutover for `src/table/f2/blob.c`.

use core::ffi::{c_char, c_void};
use core::ptr;
use std::ffi::CString;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::ffi_guard;
use crate::guard::host_try;
pub use crate::r3_tbl2_ffi::cd_dir_cov::CSiftExtent;
use crate::r3_tbl2_ffi::{cstr_str, err_from_buf};

const SIFT_TBL_WIDE_THRESHOLD: u32 = 4096;
const SIFT_TBL_BLOB_MAGIC: u32 = 0x424C_4F42;
const SIFT_TBL_BLOB_MAX: u32 = 0x3FFF_FFFF;
const SIFT_BLOB_FLAG_LZ4: u16 = 1 << 0;
const SIFT_BLOB_FLAG_INLINE: u16 = 1 << 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTblBlobRefHdr {
    pub magic: u32,
    pub raw_len: u32,
    pub stored_len: u32,
    pub crc32c: u32,
    pub flags: u16,
    pub nextents: u16,
    pub pad: u32,
    pub page_gen: u64,
}

const _: () = assert!(core::mem::size_of::<CSiftTblBlobRefHdr>() == 32);

use crate::r3_tbl2_ffi::pg_leaf::aux::{
    aux_damage_other_try as sift_r3_aux_damage_other_try,
    blob_decompress_datum_try as sift_r3_blob_decompress_datum_try,
    blob_ext_vec_add_try as sift_r3_blob_ext_vec_add_try,
    blob_read_extents_try as sift_r3_blob_read_extents_try,
};
use crate::r3_tbl2_ffi::pg_leaf::page_smp::{
    blob_reclaim_visit_try as sift_r3_blob_reclaim_visit_try,
    blob_spill_rows_try as sift_r3_blob_spill_rows_try,
};

unsafe extern "C" {
    fn sift_r3_host_rel_name(rel: *mut c_void) -> *const c_char;
    fn sift_crc32c(data: *const c_void, len: usize) -> u32;
}

fn damage_other(msg: &str) -> sift_host::SiftError {
    let cmsg = CString::new(msg).unwrap_or_default();
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: invokes `SIFT_DAMAGE_OTHER_DATA` inside `SIFT_HOST_TRY`.
    let st = unsafe { sift_r3_aux_damage_other_try(cmsg.as_ptr(), &mut eb) };
    err_from_buf(st, &eb)
}

fn ref_is_inline(h: &CSiftTblBlobRefHdr) -> bool {
    (h.flags & SIFT_BLOB_FLAG_INLINE) != 0
}

fn ref_expected_size(h: &CSiftTblBlobRefHdr) -> usize {
    core::mem::size_of::<CSiftTblBlobRefHdr>()
        + usize::from(h.nextents) * core::mem::size_of::<CSiftExtent>()
        + if ref_is_inline(h) {
            h.stored_len as usize
        } else {
            0
        }
}

fn decode_checked_ref(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
) -> Result<(CSiftTblBlobRefHdr, Vec<CSiftExtent>, Vec<u8>), sift_host::SiftError> {
    // SAFETY: returns valid NUL-terminated relation name.
    let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
    let bad = || {
        damage_other(&format!(
            "table \"{rname}\" holds a damaged reference to a wide value"
        ))
    };
    if ref_bytes.is_null() || (ref_len as usize) < core::mem::size_of::<CSiftTblBlobRefHdr>() {
        return Err(bad());
    }
    // SAFETY: `ref_bytes` has `ref_len` readable bytes.
    let bytes = unsafe { core::slice::from_raw_parts(ref_bytes.cast::<u8>(), ref_len as usize) };
    let mut hdr = CSiftTblBlobRefHdr::default();
    // SAFETY: `bytes.len() >= size_of::<CSiftTblBlobRefHdr>()`.
    unsafe {
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (&raw mut hdr).cast::<u8>(),
            core::mem::size_of::<CSiftTblBlobRefHdr>(),
        );
    }
    if hdr.magic != SIFT_TBL_BLOB_MAGIC
        || hdr.raw_len == 0
        || hdr.raw_len > SIFT_TBL_BLOB_MAX
        || hdr.stored_len == 0
        || hdr.stored_len > SIFT_TBL_BLOB_MAX
        || (hdr.flags & !(SIFT_BLOB_FLAG_LZ4 | SIFT_BLOB_FLAG_INLINE)) != 0
        || ((hdr.flags & SIFT_BLOB_FLAG_LZ4) == 0 && hdr.raw_len != hdr.stored_len)
        || (ref_len as usize) != ref_expected_size(&hdr)
        || (ref_is_inline(&hdr) && (hdr.nextents != 0 || hdr.stored_len > SIFT_TBL_WIDE_THRESHOLD))
    {
        return Err(bad());
    }
    let mut exts = Vec::with_capacity(usize::from(hdr.nextents));
    let mut off = core::mem::size_of::<CSiftTblBlobRefHdr>();
    for _ in 0..hdr.nextents {
        let mut ext = CSiftExtent::default();
        // SAFETY: validated `ref_len == ref_expected_size(&hdr)`.
        unsafe {
            ptr::copy_nonoverlapping(
                bytes.as_ptr().add(off),
                (&raw mut ext).cast::<u8>(),
                core::mem::size_of::<CSiftExtent>(),
            );
        }
        exts.push(ext);
        off += core::mem::size_of::<CSiftExtent>();
    }
    let inline_bytes = if ref_is_inline(&hdr) {
        bytes[off..off + hdr.stored_len as usize].to_vec()
    } else {
        Vec::new()
    };
    Ok((hdr, exts, inline_bytes))
}

/// Entrypoint for `sift_tbl_blob_spill_rows`.
///
/// # Safety
/// `rel`, `rb`, and `err` must be valid pointers.
pub(crate) unsafe fn sift_rs_tbl_blob_spill_rows(
    rel: *mut c_void,
    rb: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: runs blob spill with PG_TRY cleanup inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe { sift_r3_blob_spill_rows_try(rel, rb, eb) })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_blob_read`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_blob_read(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
    dst_cx: *mut c_void,
    datum_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (hdr, exts, inline_bytes) = decode_checked_ref(rel, ref_bytes, ref_len)?;
        let stored = if ref_is_inline(&hdr) {
            inline_bytes
        } else {
            let mut buf = vec![0u8; hdr.stored_len as usize];
            let mut done = 0u64;
            // SAFETY: reads blob extents into `buf` inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe {
                sift_r3_blob_read_extents_try(
                    rel,
                    hdr.page_gen,
                    exts.as_ptr(),
                    hdr.nextents,
                    hdr.stored_len,
                    buf.as_mut_ptr(),
                    &mut done,
                    eb,
                )
            })?;
            if done != u64::from(hdr.stored_len) {
                // SAFETY: returns valid relation name.
                let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
                return Err(damage_other(&format!(
                    "a wide value of table \"{rname}\" fails its checksum"
                )));
            }
            buf
        };
        // SAFETY: computes CRC32C over `stored`.
        let crc = unsafe { sift_crc32c(stored.as_ptr().cast(), hdr.stored_len as usize) };
        if crc != hdr.crc32c {
            // SAFETY: returns valid relation name.
            let rname = unsafe { cstr_str(sift_r3_host_rel_name(rel)) };
            return Err(damage_other(&format!(
                "a wide value of table \"{rname}\" fails its checksum"
            )));
        }
        // SAFETY: allocates raw datum in `dst_cx` and decompresses if LZ4 inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_blob_decompress_datum_try(
                rel,
                stored.as_ptr(),
                hdr.stored_len,
                hdr.raw_len,
                (hdr.flags & SIFT_BLOB_FLAG_LZ4) != 0,
                dst_cx,
                datum_out,
                eb,
            )
        })?;
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_blob_release_ref`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_blob_release_ref(
    rel: *mut c_void,
    ref_bytes: *const c_char,
    ref_len: u32,
    release: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (_hdr, exts, _inline) = decode_checked_ref(rel, ref_bytes, ref_len)?;
        for ext in &exts {
            // SAFETY: appends extent to `SiftExtVec` inside `SIFT_HOST_TRY`.
            host_try(|eb| unsafe { sift_r3_blob_ext_vec_add_try(release, ext, eb) })?;
        }
        Ok(())
    })
}

/// Entrypoint for `sift_tbl_blob_reclaim`.
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_rs_tbl_blob_reclaim(
    rel: *mut c_void,
    view: *const c_void,
    dropped_mask: *const u64,
    release: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: visits wide cells and releases dropped blob refs inside `SIFT_HOST_TRY`.
        host_try(|eb| unsafe {
            sift_r3_blob_reclaim_visit_try(rel, view, dropped_mask, release, eb)
        })?;
        Ok(())
    })
}
