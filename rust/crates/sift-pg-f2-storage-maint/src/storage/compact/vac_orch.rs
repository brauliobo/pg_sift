use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use sift_f2_compact::vac::orch::{VacMaintCursor, VacPartInfo};

pub use crate::storage::compact::runner::vac::maint_api::{
    CSiftMaintCursor, sift_rs_vac_policy_and_job,
};

const _: () = assert!(core::mem::size_of::<CSiftMaintCursor>() == 56);

#[inline]
pub(crate) fn entry_to_info(e: &CSiftPartitionEntry) -> VacPartInfo {
    VacPartInfo {
        part_id: e.part_id,
        key_lo: e.key_lo,
        key_hi: e.key_hi,
        nparts: e.nparts,
        l0_count: u32::from(e.l0_count),
        total_rows: e.total_rows,
        total_dead: e.total_dead,
        flags: e.flags as u16,
        l0_slab_blk: e.l0_slab_blk,
        pend_del_blk: e.pend_del_blk,
    }
}

#[inline]
pub(crate) fn cur_to_c(c: &VacMaintCursor) -> CSiftMaintCursor {
    CSiftMaintCursor {
        key_lo: c.key_lo,
        retry: c.retry,
        active: c.active,
        rewind: c.rewind,
        compact: c.compact,
        _pad: 0,
        compact_part: c.compact_part,
    }
}

#[inline]
pub(crate) fn cur_from_c(c: &CSiftMaintCursor) -> VacMaintCursor {
    VacMaintCursor {
        key_lo: c.key_lo,
        retry: c.retry,
        active: c.active,
        rewind: c.rewind,
        compact: c.compact,
        compact_part: c.compact_part,
    }
}
