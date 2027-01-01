use super::{CRelFileLocator, sift_fmix64, sift_fold64};
pub use crate::abi::consts::{SIFT_PART_APPEND_SLOTS, SIFT_PART_LOCK_STRIPES};
pub(crate) use crate::crt::host::runtime::sift_r3_host_part_append_slots;
use core::sync::atomic::{AtomicU64, Ordering, fence};
use sift_host::SiftError;
#[repr(C, align(128))]
#[derive(Debug)]
pub struct CAppendSlot {
    pub appends: AtomicU64,
    pub cd_appends: AtomicU64,
    pub _pad: [u8; 112],
}
#[inline]
pub const fn part_shard_hash(loc: &CRelFileLocator, part_id: u64, shard: u32) -> u64 {
    let h = ((loc.db_oid as u64) << 32) | (loc.spc_oid as u64);
    let h = sift_fold64(h, ((loc.rel_number as u64) << 32) | (shard as u64));
    sift_fmix64(sift_fold64(h, part_id))
}
pub unsafe extern "C" fn sift_part_shard_stripe(locator: *const CRelFileLocator, part_id: u64, shard: u32) -> u32 {
    let loc = unsafe { &*locator };
    (part_shard_hash(loc, part_id, shard) as u32) & ((SIFT_PART_LOCK_STRIPES as u32) - 1)
}
pub(crate) unsafe fn sift_rs_r3_part_append_counter(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
) -> Result<*mut AtomicU64, SiftError> {
    unsafe {
        let slots = sift_r3_host_part_append_slots()?;
        let idx = (part_shard_hash(&*locator, u64::from(part_id), 0) as usize) % SIFT_PART_APPEND_SLOTS;
        let slot = slots.add(idx);
        Ok(if cd { &raw mut (*slot).cd_appends } else { &raw mut (*slot).appends })
    }
}
pub(crate) unsafe fn sift_rs_r3_part_appends_read(
    locator: *const CRelFileLocator,
    part_id: u32,
    cd: bool,
) -> Result<u64, SiftError> {
    unsafe {
        let ctr = sift_rs_r3_part_append_counter(locator, part_id, cd)?;
        fence(Ordering::SeqCst);
        Ok((*ctr).load(Ordering::Relaxed))
    }
}
