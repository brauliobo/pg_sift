//! Oldest transaction id that a write-buffer or pending-delete page still needs. `None` means that
//! the page does not tell, and that nothing may be concluded from it.

use crate::l0_wire::{L0SlabPageHeader, SIFT_L0_SLAB_HDR_SIZE};
use crate::pend_del::{PendDelPageHeader, SIFT_PD_TID_SUCC, SIFT_PEND_DEL_HDR_SIZE, SIFT_PEND_DEL_REC_SIZE};
use crate::wire::{read_u32, read_u64, xid_is_valid};
use sift_abi::xid::{fxid_is_normal, fxid_older};
use sift_f2_wire::abi_consts::storage::SIFT_L0_BATCH_BYTES_OFF;
use sift_f2_wire::page::{BLCKSZ, SIFT_PAGE_DATA_OFFSET};

const BATCH_XMIN_OFF: usize = 8;

fn records(page: &[u8; BLCKSZ], header: usize) -> Option<&[u8]> {
    page.get(SIFT_PAGE_DATA_OFFSET + header..usize::from(u16::from_le_bytes([page[12], page[13]])))
}

/// Oldest writer of the rows of a write-buffer page.
pub fn slab_page_oldest(page: &[u8; BLCKSZ], to_fxid: impl Fn(u32) -> u64) -> Option<u64> {
    let header = L0SlabPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..]).ok()?;
    if header.is_dir() {
        return Some(0);
    }
    if fxid_is_normal(header.min_xid) || header.is_heapref() {
        return Some(header.min_xid);
    }
    let mut rest = records(page, SIFT_L0_SLAB_HDR_SIZE)?;
    let mut oldest = 0;
    while !rest.is_empty() {
        let xmin = read_u32(rest, BATCH_XMIN_OFF).ok().filter(|&x| xid_is_valid(x))?;
        oldest = fxid_older(oldest, to_fxid(xmin));
        let bytes = read_u32(rest, SIFT_L0_BATCH_BYTES_OFF).ok().filter(|&n| n > 0)?;
        rest = rest.get(bytes as usize..)?;
    }
    Some(oldest)
}

/// Oldest deleter of the records of a pending-delete page.
pub fn pend_del_page_oldest(page: &[u8; BLCKSZ], to_fxid: impl Fn(u32) -> u64) -> Option<u64> {
    let header = PendDelPageHeader::decode(&page[SIFT_PAGE_DATA_OFFSET..]).ok()?;
    if fxid_is_normal(header.min_xid) {
        return Some(header.min_xid);
    }
    let mut oldest = 0;
    for record in records(page, SIFT_PEND_DEL_HDR_SIZE)?.chunks(SIFT_PEND_DEL_REC_SIZE) {
        let (tid, xmax) = (read_u64(record, 0).ok()?, read_u32(record, 8).ok()?);
        if tid & SIFT_PD_TID_SUCC == 0 {
            oldest = fxid_older(oldest, to_fxid(Some(xmax).filter(|&x| xid_is_valid(x))?));
        }
    }
    Some(oldest)
}
