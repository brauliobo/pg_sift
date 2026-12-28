pub use crate::cd::dir_cov_pg::CSiftExtent;
use crate::common::{SIFT_TBL_BLOB_MAGIC, SIFT_TBL_WIDE_THRESHOLD, cstr_str, sift_crc32c};
use core::ffi::c_char;
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::externs::sift_r3_host_rel_name;
const SIFT_TBL_BLOB_MAX: u32 = 0x3FFF_FFFF;
use crate::common::{SIFT_BLOB_FLAG_INLINE, SIFT_BLOB_FLAG_LZ4};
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
use crate::leaf::aux::{
    blob_decompress_datum_try, blob_ext_vec_add_try, blob_read_extents_try, damage_other,
};
use crate::leaf::page_smp::blob_reclaim_visit_try;
use crate::leaf::page_smp::blob_spill_rows_try as sift_r3_blob_spill_rows_try;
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
    rel: *mut HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
) -> Result<(CSiftTblBlobRefHdr, Vec<CSiftExtent>, Vec<u8>), sift_host::SiftError> {
    unsafe {
        let rname = cstr_str(sift_r3_host_rel_name(rel));
        let bad = || {
            damage_other(&format!(
                "table \"{rname}\" holds a damaged reference to a wide value"
            ))
        };
        if ref_bytes.is_null() || (ref_len as usize) < core::mem::size_of::<CSiftTblBlobRefHdr>() {
            return Err(bad());
        }
        let bytes = core::slice::from_raw_parts(ref_bytes.cast::<u8>(), ref_len as usize);
        let mut hdr = CSiftTblBlobRefHdr::default();
        ptr::copy_nonoverlapping(
            bytes.as_ptr(),
            (&raw mut hdr).cast::<u8>(),
            core::mem::size_of::<CSiftTblBlobRefHdr>(),
        );
        if hdr.magic != SIFT_TBL_BLOB_MAGIC
            || hdr.raw_len == 0
            || hdr.raw_len > SIFT_TBL_BLOB_MAX
            || hdr.stored_len == 0
            || hdr.stored_len > SIFT_TBL_BLOB_MAX
            || (hdr.flags & !(SIFT_BLOB_FLAG_LZ4 | SIFT_BLOB_FLAG_INLINE)) != 0
            || ((hdr.flags & SIFT_BLOB_FLAG_LZ4) == 0 && hdr.raw_len != hdr.stored_len)
            || (ref_len as usize) != ref_expected_size(&hdr)
            || (ref_is_inline(&hdr)
                && (hdr.nextents != 0 || hdr.stored_len > SIFT_TBL_WIDE_THRESHOLD))
        {
            return Err(bad());
        }
        let mut exts = Vec::with_capacity(usize::from(hdr.nextents));
        let mut off = core::mem::size_of::<CSiftTblBlobRefHdr>();
        for _ in 0..hdr.nextents {
            let mut ext = crate::cd::dir_cov_pg::CSiftExtent::default();
            ptr::copy_nonoverlapping(
                bytes.as_ptr().add(off),
                (&raw mut ext).cast::<u8>(),
                core::mem::size_of::<CSiftExtent>(),
            );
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
}
pub unsafe fn sift_rs_tbl_blob_spill_rows(
    rel: *mut HostRel,
    rb: *mut crate::types::CSiftRowBuf,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_r3_blob_spill_rows_try(rel, rb.cast()) }?;
    Ok(())
}
pub unsafe fn sift_rs_tbl_blob_read(
    rel: *mut HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    dst_cx: *mut sift_abi::HostMemCtx,
    datum_out: *mut usize,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (hdr, exts, inline_bytes) = decode_checked_ref(rel, ref_bytes, ref_len)?;
        let stored = if ref_is_inline(&hdr) {
            inline_bytes
        } else {
            let mut buf = vec![0u8; hdr.stored_len as usize];
            let mut done = 0u64;
            blob_read_extents_try(
                rel,
                hdr.page_gen,
                exts.as_ptr(),
                hdr.nextents,
                hdr.stored_len,
                buf.as_mut_ptr(),
                &mut done,
            )?;
            if done != u64::from(hdr.stored_len) {
                let rname = cstr_str(sift_r3_host_rel_name(rel));
                return Err(damage_other(&format!(
                    "a wide value of table \"{rname}\" fails its checksum"
                )));
            }
            buf
        };
        let crc = sift_crc32c(stored.as_ptr().cast(), hdr.stored_len as usize);
        if crc != hdr.crc32c {
            let rname = cstr_str(sift_r3_host_rel_name(rel));
            return Err(damage_other(&format!(
                "a wide value of table \"{rname}\" fails its checksum"
            )));
        }
        blob_decompress_datum_try(
            rel,
            stored.as_ptr(),
            hdr.stored_len,
            hdr.raw_len,
            (hdr.flags & SIFT_BLOB_FLAG_LZ4) != 0,
            dst_cx,
            datum_out,
        )?;
        Ok(())
    }
}
pub unsafe fn sift_rs_tbl_blob_release_ref(
    rel: *mut HostRel,
    ref_bytes: *const c_char,
    ref_len: u32,
    release: *mut crate::leaf::CExtVec,
) -> Result<(), sift_host::SiftError> {
    let (_hdr, exts, _inline) = decode_checked_ref(rel, ref_bytes, ref_len)?;
    for ext in &exts {
        unsafe { blob_ext_vec_add_try(release, ext) }?;
    }
    Ok(())
}
pub unsafe fn sift_rs_tbl_blob_reclaim(
    rel: *mut HostRel,
    view: *const sift_pg_col::host::types::CGranuleView,
    dropped_mask: *const u64,
    release: *mut crate::leaf::CExtVec,
) -> Result<(), sift_host::SiftError> {
    unsafe { blob_reclaim_visit_try(rel, view.cast(), dropped_mask, release) }?;
    Ok(())
}
