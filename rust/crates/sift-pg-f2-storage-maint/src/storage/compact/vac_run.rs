use crate::f2::storage::abi::base::INVALID_BLOCK_NUMBER;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::compact::vac_orch::entry_to_info;
use sift_f2_compact::vac::orch::VacPartInfo;
use sift_f2_compact::vac::run_exec::scan_clean_maint_entries;

pub use sift_f2_tier::compact_vac_run_wire_types::{CSiftMaintCleanStamp};


pub(crate) fn scan_clean_entries(entries: &[CSiftPartitionEntry], hot_mask: u16) -> Option<bool> {
    let infos: Vec<VacPartInfo> = entries.iter().map(entry_to_info).collect();
    scan_clean_maint_entries(&infos, INVALID_BLOCK_NUMBER, hot_mask)
}
