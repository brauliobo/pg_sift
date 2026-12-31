//! What the pages of a slab hold.

use sift_abi::bytes::{u16_at, u32_at};
use sift_f2_wire::abi_consts::shared::SIFT_L0_COMPACT_HDR;
use sift_f2_wire::abi_consts::storage::{SIFT_L0_BATCH_HDR_SIZE, SIFT_L0_BATCH_ROW_COMPACT};
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET, SiftPageType};
use sift_f2_wire::page_ops::{page_get_used, page_layout_ok, page_opaque_type, page_sum_ok};
use sift_host::SiftError;

use crate::l0_wire::{
    L0HeapRef, L0SlabPageHeader, SIFT_L0_HEAPREF_CAP, SIFT_L0_HREF_WIRE_SIZE, SIFT_L0_SLAB_HDR_SIZE,
    SIFT_L0_SLAB_HEAPREF, SIFT_L0_SLAB_MAGIC, SIFT_L0_SLAB_NOCRC_OPEN, SIFT_L0_SLAB_REV, SIFT_L0_SLAB_SHARD_DIR,
};

const FIRST: usize = SIFT_PAGE_DATA_OFFSET + SIFT_L0_SLAB_HDR_SIZE;
const PAGE_ROWS: usize = SIFT_PAGE_DATA_OFFSET + 16;

/// The batches of a page, each one checked to end where the next one starts.
#[derive(Clone, Debug)]
pub struct SlabBatches<'p> {
    rest: &'p [u8],
}

impl<'p> SlabBatches<'p> {
    pub fn of(page: &'p [u8; BLCKSZ]) -> Result<Self, SiftError> {
        page.get(FIRST..SIFT_PAGE_DATA_OFFSET + page_get_used(page) as usize)
            .map(|rest| Self { rest })
            .ok_or_else(|| SiftError::corrupt_index("sift: L0 slab page pd_lower out of range"))
    }
}

impl<'p> Iterator for SlabBatches<'p> {
    type Item = Result<&'p [u8], SiftError>;

    fn next(&mut self) -> Option<Self::Item> {
        let rest = core::mem::take(&mut self.rest);
        (!rest.is_empty()).then(|| {
            let (batch, after) = rest.split_at(batch_bytes(rest)?);
            self.rest = after;
            Ok(batch)
        })
    }
}

fn batch_bytes(rest: &[u8]) -> Result<usize, SiftError> {
    if rest.len() < SIFT_L0_COMPACT_HDR {
        return Err(SiftError::corrupt_index("sift: truncated L0 batch header"));
    }
    let (flags, bytes) = (u16_at(rest, 2), u32_at(rest, 4) as usize);
    let hdr = if flags & SIFT_L0_BATCH_ROW_COMPACT != 0 { SIFT_L0_COMPACT_HDR } else { SIFT_L0_BATCH_HDR_SIZE };
    if bytes <= hdr || !bytes.is_multiple_of(8) || bytes > rest.len() {
        return Err(SiftError::corrupt_index(format!(
            "sift: an L0 batch record of {bytes} bytes is not one (its header takes {hdr}, and a record is a multiple of 8 bytes)"
        )));
    }
    Ok(bytes)
}

/// The heap references of a page.
pub fn slab_refs(
    page: &[u8; BLCKSZ],
) -> Result<impl DoubleEndedIterator<Item = L0HeapRef> + ExactSizeIterator + Clone, SiftError> {
    let (refs, _) = page[FIRST..].as_chunks::<SIFT_L0_HREF_WIRE_SIZE>();
    let rows = usize::from(u16_at(page, PAGE_ROWS));
    let refs = refs.get(..rows).filter(|refs| refs.len() <= SIFT_L0_HEAPREF_CAP);
    let refs = refs.ok_or_else(|| SiftError::corrupt_index("sift: heapref slab page row count exceeds page"))?;
    Ok(refs.iter().map(L0HeapRef::from_wire))
}

/// Checks a page of a chain of heap references, and says what is wrong with it.
pub fn check_ref_page(page: &[u8; BLCKSZ]) -> Result<(), &'static str> {
    if !page_layout_ok(page) {
        return Err("the page is not laid out as a page of the index");
    }
    let (header, used) = (L0SlabPageHeader::of(page), page_get_used(page) as usize);
    let is_slab = page_opaque_type(page) == SiftPageType::L0Slab as u16;
    if !is_slab || used < SIFT_L0_SLAB_HDR_SIZE || header.magic != SIFT_L0_SLAB_MAGIC {
        return Err("the page is not a slab page");
    }
    let kind = SIFT_L0_SLAB_HEAPREF | SIFT_L0_SLAB_REV;
    if header.flags & (kind | SIFT_L0_SLAB_SHARD_DIR) != kind {
        return Err("the page is not a heap-reference page of a reverse chain");
    }
    let rows = usize::from(header.page_rows);
    if rows > SIFT_L0_HEAPREF_CAP || used != SIFT_L0_SLAB_HDR_SIZE + rows * SIFT_L0_HREF_WIRE_SIZE {
        return Err("the references of the page do not end where pd_lower says");
    }
    let open = header.flags & SIFT_L0_SLAB_NOCRC_OPEN != 0;
    if header.is_sealed() {
        if open || !page_sum_ok(page) {
            return Err("the checksum of the sealed page is wrong");
        }
    } else if !open || header.crc32c != 0 {
        return Err("the open page has a checksum or lacks SIFT_L0_SLAB_NOCRC_OPEN");
    }
    let valid = slab_refs(page).is_ok_and(|mut refs| refs.all(L0HeapRef::is_valid));
    if valid { Ok(()) } else { Err("a reference has no address or a reserved flag") }
}
