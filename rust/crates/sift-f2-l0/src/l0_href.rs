//! Heap-reference L0 slab pages and reverse-linked chains (`src/col/f2/l0/href.{h,c}`).

use sift_f2_wire::page::{BLCKSZ, PageReader, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_host::SiftError;

use crate::l0_wire::{
    L0HeapRef, L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE,
    SIFT_L0_SLAB_HDR_SIZE, SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_NOCRC_OPEN,
    SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SHARD_DIR,
};

/// Verifies a heap-reference slab page (`sift_l0_href_verify`) and decodes its references.
pub(crate) fn href_verify_and_read(
    page: &[u8; BLCKSZ],
) -> Result<(L0SlabPageHeader, Vec<L0HeapRef>), SiftError> {
    let pr = PageReader::open(page)?;
    if pr.page_type() != Some(SiftPageType::L0Slab) {
        return Err(corrupt("href page wrong SiftPageType"));
    }
    let pay = pr.payload();
    let hdr = L0SlabPageHeader::decode(pay)?;
    if hdr.magic != SIFT_L0_SLAB_MAGIC {
        return Err(corrupt("href page wrong magic"));
    }
    let req_mask = SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV | SIFT_L0_SLAB_SHARD_DIR;
    if (hdr.flags & req_mask) != (SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV) {
        return Err(corrupt("page is not a reverse-chain heap-reference page"));
    }
    let nrows = usize::from(hdr.page_rows);
    let expect_used = SIFT_L0_SLAB_HDR_SIZE + nrows * SIFT_L0_HREF_WIRE_SIZE;
    if nrows > SIFT_L0_HEAPREF_CAP || pay.len() != expect_used {
        return Err(corrupt("href page pd_lower does not match page_rows"));
    }
    if hdr.is_sealed() {
        if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) != 0 || !pr.sum_ok() {
            return Err(corrupt("sealed href page checksum mismatch"));
        }
    } else if (hdr.flags & SIFT_L0_SLAB_NOCRC_OPEN) == 0 || hdr.crc32c != 0 {
        return Err(corrupt(
            "open href page missing NOCRC_OPEN or has nonzero crc",
        ));
    }
    let mut out = Vec::with_capacity(nrows);
    for i in 0..nrows {
        let off = SIFT_L0_SLAB_HDR_SIZE + i * SIFT_L0_HREF_WIRE_SIZE;
        let r = L0HeapRef::decode(&pay[off..off + SIFT_L0_HREF_WIRE_SIZE])?;
        if !r.is_valid() {
            return Err(corrupt("href entry has invalid ctid or reserved flags"));
        }
        out.push(r);
    }
    let _ = SIFT_PAGE_DATA_OFFSET;
    Ok((hdr, out))
}

#[inline]
fn corrupt(msg: &str) -> SiftError {
    SiftError::corrupt_index(format!("sift l0 href: {msg}"))
}
