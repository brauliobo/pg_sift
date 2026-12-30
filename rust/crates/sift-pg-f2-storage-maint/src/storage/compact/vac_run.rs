use crate::f2::storage::abi::base::INVALID_BLOCK_NUMBER;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::vac_orch::entry_to_info;
use sift_f2_compact::vac::orch::VacPartInfo;
use sift_f2_compact::vac::run_exec::scan_clean_maint_entries;

/// C-ABI mirror of `SiftMaintCleanStamp` (`src/core/maint/ffi.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintCleanStamp {
    pub db: u32,
    pub spc: u32,
    pub relnum: u32,
    pub high_water: u32,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CSiftMaintCleanStamp>() == 80);

pub(crate) fn scan_clean_entries(entries: &[CSiftPartitionEntry], hot_mask: u16) -> Option<bool> {
    let infos: Vec<VacPartInfo> = entries.iter().map(entry_to_info).collect();
    scan_clean_maint_entries(&infos, INVALID_BLOCK_NUMBER, hot_mask)
}
