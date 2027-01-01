pub use crate::cd::dir_cov_pg::CSiftExtent;
use crate::common::{SIFT_TBL_BLOB_MAGIC, SIFT_TBL_WIDE_THRESHOLD, sift_crc32c};
use core::ptr;
use sift_abi::HostRel;
use sift_pg_base::pg::{McxtRef, RelFields};
use sift_table_f2::blob::SiftTblBlobRefHdr;
const SIFT_TBL_BLOB_MAX: u32 = 0x3FFF_FFFF;
use crate::common::{SIFT_BLOB_FLAG_INLINE, SIFT_BLOB_FLAG_LZ4};
use crate::leaf::aux::{blob_decompress_datum_try, blob_ext_vec_add_try, blob_read_extents_try, damage_other};
fn ref_is_inline(h: &SiftTblBlobRefHdr) -> bool {
    (h.flags & SIFT_BLOB_FLAG_INLINE) != 0
}
fn ref_expected_size(h: &SiftTblBlobRefHdr) -> usize {
    core::mem::size_of::<SiftTblBlobRefHdr>()
        + usize::from(h.nextents) * core::mem::size_of::<CSiftExtent>()
        + if ref_is_inline(h) { h.stored_len as usize } else { 0 }
}
fn decode_checked_ref(
    rel: &HostRel,
    ref_bytes: Option<&[u8]>,
) -> Result<(SiftTblBlobRefHdr, Vec<CSiftExtent>, Vec<u8>), sift_host::SiftError> {
    let rname = rel.name();
    let bad = || damage_other(&format!("table \"{rname}\" holds a damaged reference to a wide value"));
    let Some(bytes) = ref_bytes else {
        return Err(bad());
    };
    let hdr_sz = core::mem::size_of::<SiftTblBlobRefHdr>();
    if bytes.len() < hdr_sz {
        return Err(bad());
    }
    let mut hdr = SiftTblBlobRefHdr::default();
    let mut exts = Vec::new();
    let mut off = hdr_sz;
    let ext_sz = core::mem::size_of::<CSiftExtent>();
    // SAFETY: `bytes.len() >= hdr_sz`, and after validation `off + nextents * ext_sz <= bytes.len()`.
    unsafe {
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), (&raw mut hdr).cast::<u8>(), hdr_sz);
        if hdr.magic != SIFT_TBL_BLOB_MAGIC
            || hdr.raw_len == 0
            || hdr.raw_len > SIFT_TBL_BLOB_MAX
            || hdr.stored_len == 0
            || hdr.stored_len > SIFT_TBL_BLOB_MAX
            || (hdr.flags & !(SIFT_BLOB_FLAG_LZ4 | SIFT_BLOB_FLAG_INLINE)) != 0
            || ((hdr.flags & SIFT_BLOB_FLAG_LZ4) == 0 && hdr.raw_len != hdr.stored_len)
            || bytes.len() != ref_expected_size(&hdr)
            || (ref_is_inline(&hdr) && (hdr.nextents != 0 || hdr.stored_len > SIFT_TBL_WIDE_THRESHOLD))
        {
            return Err(bad());
        }
        exts.reserve(usize::from(hdr.nextents));
        for _ in 0..hdr.nextents {
            let mut ext = CSiftExtent::default();
            sift_pg_base::guard::copy_opt(bytes.as_ptr().add(off), (&raw mut ext).cast::<u8>(), ext_sz);
            exts.push(ext);
            off += ext_sz;
        }
    }
    let inline_bytes =
        if ref_is_inline(&hdr) { bytes[off..off + hdr.stored_len as usize].to_vec() } else { Vec::new() };
    Ok((hdr, exts, inline_bytes))
}
pub fn sift_rs_tbl_blob_read(
    rel: &HostRel,
    ref_bytes: Option<&[u8]>,
    cx: McxtRef<'_>,
) -> Result<usize, sift_host::SiftError> {
    let (hdr, exts, inline_bytes) = decode_checked_ref(rel, ref_bytes)?;
    let mut datum = 0usize;
    // SAFETY: `rel` is open; `exts` has `hdr.nextents` entries, `stored` has `hdr.stored_len` bytes, and `cx` is live.
    unsafe {
        let stored = if ref_is_inline(&hdr) {
            inline_bytes
        } else {
            let mut buf = vec![0u8; hdr.stored_len as usize];
            let mut done = 0u64;
            blob_read_extents_try(
                rel,
                hdr.generation,
                exts.as_ptr(),
                hdr.nextents,
                hdr.stored_len,
                buf.as_mut_ptr(),
                &mut done,
            )?;
            if done != u64::from(hdr.stored_len) {
                let rname = rel.name();
                return Err(damage_other(&format!("a wide value of table \"{rname}\" fails its checksum")));
            }
            buf
        };
        if sift_crc32c(stored.as_ptr().cast(), hdr.stored_len as usize) != hdr.crc32c {
            let rname = rel.name();
            return Err(damage_other(&format!("a wide value of table \"{rname}\" fails its checksum")));
        }
        blob_decompress_datum_try(
            rel,
            stored.as_ptr(),
            hdr.stored_len,
            hdr.raw_len,
            (hdr.flags & SIFT_BLOB_FLAG_LZ4) != 0,
            cx,
            &mut datum,
        )?;
    }
    Ok(datum)
}
pub fn sift_rs_tbl_blob_release_ref(
    rel: &HostRel,
    ref_bytes: Option<&[u8]>,
    release: &mut crate::leaf::CExtVec,
) -> Result<(), sift_host::SiftError> {
    let (_hdr, exts, _inline) = decode_checked_ref(rel, ref_bytes)?;
    for ext in &exts {
        // SAFETY: `release` is a valid mutable `CExtVec`.
        unsafe { blob_ext_vec_add_try(ptr::from_mut(release), ext) }?;
    }
    Ok(())
}
