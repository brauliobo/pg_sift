//! Oldest transaction id that a write-buffer or pending-delete page still needs. `None` means that
//! the page does not tell, and that nothing may be concluded from it.

use crate::l0_wire::{L0SlabPageHeader, SIFT_L0_SLAB_HDR_SIZE};
use crate::pend_del::{SIFT_PD_TID_SUCC, SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_REC_SIZE};
use crate::wire::xid_is_valid;
use sift_abi::xid::{fxid_is_normal, fxid_older};
use sift_f2_wire::abi_consts::storage::SIFT_L0_BATCH_BYTES_OFF;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};

const BATCH_XMIN_OFF: usize = 8;

fn records(page: &[u8; BLCKSZ], header: usize) -> Option<&[u8]> {
    page.get(SIFT_PAGE_DATA_OFFSET + header..usize::from(u16::from_le_bytes([page[12], page[13]])))
}

fn le_u32(bytes: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(off..off + 4)?.try_into().ok()?))
}

fn le_u64(bytes: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(off..off + 8)?.try_into().ok()?))
}

/// Oldest writer of the rows of a write-buffer page.
pub fn slab_page_oldest(page: &[u8; BLCKSZ], to_fxid: impl Fn(u32) -> u64) -> Option<u64> {
    let header = L0SlabPageHeader::of(page);
    if header.is_dir() {
        return Some(0);
    }
    if fxid_is_normal(header.min_xid) || header.is_heapref() {
        return Some(header.min_xid);
    }
    let mut rest = records(page, SIFT_L0_SLAB_HDR_SIZE)?;
    let mut oldest = 0;
    while !rest.is_empty() {
        let xmin = le_u32(rest, BATCH_XMIN_OFF).filter(|&x| xid_is_valid(x))?;
        oldest = fxid_older(oldest, to_fxid(xmin));
        let bytes = le_u32(rest, SIFT_L0_BATCH_BYTES_OFF).filter(|&n| n > 0)?;
        rest = rest.get(bytes as usize..)?;
    }
    Some(oldest)
}

/// Oldest deleter of the records of a pending-delete page.
pub fn pend_del_page_oldest(page: &[u8; BLCKSZ], to_fxid: impl Fn(u32) -> u64) -> Option<u64> {
    let body = &page[SIFT_PAGE_DATA_OFFSET..];
    if body.len() < SIFT_PEND_DEL_HDR_SIZE
        || le_u32(body, 0)? != sift_f2_wire::abi_consts::preagg_scope::SIFT_PEND_DEL_MAGIC
    {
        return None;
    }
    let min_xid = le_u64(body, 16)?;
    if fxid_is_normal(min_xid) {
        return Some(min_xid);
    }
    let mut oldest = 0;
    for record in records(page, SIFT_PEND_DEL_HDR_SIZE)?.chunks(SIFT_PEND_DEL_REC_SIZE) {
        let (tid, xmax) = (le_u64(record, 0)?, le_u32(record, 8)?);
        if tid & SIFT_PD_TID_SUCC == 0 {
            oldest = fxid_older(oldest, to_fxid(Some(xmax).filter(|&x| xid_is_valid(x))?));
        }
    }
    Some(oldest)
}
