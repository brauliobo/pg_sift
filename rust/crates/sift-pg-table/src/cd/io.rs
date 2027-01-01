use crate::common::{SIFT_CDDIR_CHAIN_MASK, SIFT_CDDIR_MAGIC, SIFT_CDDIR_VER, SIFT_CDPG_CHAIN_MASK};

use sift_pg_base::abi::consts_shared::{SIFT_COL_DELTA_MAGIC, SIFT_COL_DELTA_VERSION};
const SIFT_CDPG_KNOWN: u16 = 0x003F;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CHeadMaskInfo {
    pub has_tv_mask: bool,
    pub tv_mask: u32,
    pub has_tv_entries: bool,
    pub is_dir: bool,
    pub sum_ok: bool,
    pub used: u32,
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub count: u32,
    pub anchor_npages: u32,
    pub chain_mask: u32,
}
sift_pg_base::from_zeros!(CHeadMaskInfo);
use crate::leaf::cd_exec::{cdi_fresh_entry_try, cdi_head_mask_read_try};
pub unsafe fn sift_rs_col_delta_head_mask(
    d: &mut super::api_io::CSiftColDeltaDiskReader,
    tv: &crate::types::CSiftPartTailView,
) -> Result<u32, sift_host::SiftError> {
    let mut info = CHeadMaskInfo::default();
    unsafe { cdi_head_mask_read_try(d, tv, &mut info) }?;
    let mask = if info.has_tv_mask {
        info.tv_mask
    } else if info.has_tv_entries || !info.sum_ok {
        u32::MAX
    } else if info.is_dir {
        if info.used >= 48
            && info.magic == SIFT_CDDIR_MAGIC
            && info.version == SIFT_CDDIR_VER
            && info.count >= info.anchor_npages
            && info.flags == SIFT_CDDIR_CHAIN_MASK
        {
            info.chain_mask
        } else {
            u32::MAX
        }
    } else if info.used >= 64
        && info.magic == SIFT_COL_DELTA_MAGIC
        && info.version == SIFT_COL_DELTA_VERSION
        && info.count == info.anchor_npages
        && (info.flags & SIFT_CDPG_CHAIN_MASK) != 0
        && (info.flags & !SIFT_CDPG_KNOWN) == 0
    {
        info.chain_mask
    } else {
        u32::MAX
    };
    Ok(mask)
}
pub unsafe fn sift_rs_col_delta_fresh_entry(
    rel: &sift_abi::HostRel,
    part_id: u64,
    key_lo: &[u8; 40],
) -> Result<crate::types::CSiftPartitionEntry, sift_host::SiftError> {
    cdi_fresh_entry_try(unsafe { &*rel.as_ptr() }, part_id, Some(key_lo))
}
