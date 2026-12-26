//! Types the table code shares with the root layer of `sift-ffi`.

#[cfg(feature = "host-pg")]
use crate::types::{CChainStamp, CSiftPartitionEntry};
#[cfg(feature = "host-pg")]
use core::ffi::{c_int, c_void};
#[cfg(feature = "host-pg")]
use sift_abi::ffi::{CRelFileLocator, CSiftManifestScopeRef};
#[cfg(feature = "host-pg")]
use sift_abi::{SiftErrBuf, SiftStatus};

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanCardPart {
    pub part_gen: u64,
    pub header_blk: u32,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CPlanTailStats {
    pub addr_frac: f64,
    pub has_l0: bool,
}

#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct CShmIndexMeta {
    pub locator: CRelFileLocator,
    pub state_flags: u32,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub partdir_root_blk: u32,
    pub scope_dir_blk: u32,
    pub partdir_level: u16,
    pub nscopes: u16,
    pub npartitions: u32,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub oldest_active_xid: u32,
    pub meta_flags: u32,
    pub compat_flags: u64,
    pub ro_compat_flags: u64,
    pub vm_all_visible_vblocks: u32,
    pub vm_all_frozen_vblocks: u32,
    pub l0_count_plus_one: u64,
    pub vm_total_vblocks: u64,
}

#[cfg(feature = "host-pg")]
/// Exact C-ABI mirror of `SiftPlanSnapshot` (`src/col/f2/cache.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPlanSnapshot {
    pub locator: CRelFileLocator,
    pub manifest_version: u64,
    pub scope_dir_gen: u64,
    pub total_rows: u64,
    pub total_dead: u64,
    pub total_bytes: u64,
    pub tail_appends: u64,
    pub tail_stats: crate::types::CPlanTailStats,
    pub tail_stats_cached: bool,
    pub npartitions: c_int,
    pub partitions: *mut CSiftPartitionEntry,
    pub partlists: *mut sift_pg_base::abi::sift_types::SiftPlanPartList,
    pub tails: *const crate::types::CSiftPartTailView,
    pub part_id_ht: *mut u32,
    pub part_id_mask: u32,
    pub nscopes: c_int,
    pub scopes: *mut CSiftManifestScopeRef,
    pub scope_maps: *mut c_void,
    pub nscope_maps: c_int,
    pub preagg: *mut c_void,
    pub card_view: *mut c_void,
    pub card_cx: *mut c_void,
    pub lifecycle_id: u64,
    pub card_cb: [usize; 3],
    pub card_old: *mut c_void,
    pub card_built: bool,
    pub card_schema_hash: u32,
    pub card_version: u64,
    pub card_live_rows: u64,
    pub card_nparts: u32,
    pub card_nsampled: c_int,
    pub card_sampled: [crate::types::CPlanCardPart; 16],
    pub checked_plan: u64,
    pub slabs_in_memory: bool,
    pub cx: *mut c_void,
    pub size: usize,
    pub pins: c_int,
    pub retired: bool,
    pub used: u64,
    pub node: [usize; 2],
    pub queue: [usize; 2],
    pub fingerprinted: bool,
    pub parts_fp: u64,
    pub visibility_fp: u64,
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2_pg_horizon_vac_begin_try(rel: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus;
}

#[cfg(feature = "host-pg")]
unsafe extern "C" {
    pub fn sift_f2_pg_vac_delay_point_try(err: *mut SiftErrBuf) -> SiftStatus;
}

#[cfg(feature = "host-pg")]
#[derive(Clone, Debug)]
pub struct SlabEnv {
    pub l0_head: u32,
    pub head: u32,
    pub appends: u64,
    pub stamp: CChainStamp,
    pub tid_min: u64,
    pub tid_max: u64,
    pub l0_known: bool,
    pub known: bool,
}

#[cfg(feature = "host-pg")]
impl Default for crate::types::SlabEnv {
    fn default() -> Self {
        Self {
            l0_head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            head: sift_abi::pg::INVALID_BLOCK_NUMBER,
            appends: 0,
            // SAFETY: POD.
            stamp: unsafe { core::mem::zeroed() },
            tid_min: 0,
            tid_max: 0,
            l0_known: false,
            known: false,
        }
    }
}

#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct TidIndex {
    pub locator: CRelFileLocator,
    pub relid: u32,
    pub relhash: u32,
    pub manifest_version: u64,
    pub partitions: Vec<(u64, u64)>,
    pub slots: Vec<sift_f2_part::tid_locate::TidSlotC>,
    pub loose: Vec<sift_f2_part::tid_locate::TidSlotC>,
    pub tree_leaves: u32,
    pub tree_max: Vec<u64>,
    pub slabs: Vec<crate::types::SlabEnv>,
    pub tick: u64,
    pub visits: u32,
    pub bytes: usize,
}

#[cfg(feature = "host-pg")]
impl crate::types::TidIndex {
    pub fn matches(&self, v: &crate::types::CSiftPlanSnapshot) -> bool {
        let np = usize::try_from(v.npartitions).unwrap_or(0);
        if self.partitions.len() != np {
            return false;
        }
        for (i, &(pid, mgen)) in self.partitions.iter().enumerate() {
            let e = unsafe { &*v.partitions.add(i) };
            if e.part_id != pid || e.manifest_gen != mgen {
                return false;
            }
        }
        true
    }

    pub fn visit<F: FnMut(&sift_f2_part::tid_locate::TidSlotC) -> bool>(
        &self,
        lo: u64,
        hi: u64,
        mut f: F,
    ) -> bool {
        let n = self.slots.len();
        if n > 0 {
            let mut stack = [0usize; 64];
            let mut sp = 0usize;
            stack[0] = 1;
            sp += 1;
            let leaves = self.tree_leaves as usize;
            while sp > 0 {
                sp -= 1;
                let node = stack[sp];
                if node >= self.tree_max.len() || self.tree_max[node] < lo {
                    continue;
                }
                if node >= leaves {
                    let idx = node - leaves;
                    if idx < n {
                        let s = &self.slots[idx];
                        if s.tid_min <= hi && s.tid_max >= lo && f(s) {
                            return true;
                        }
                    }
                } else {
                    let left = node * 2;
                    let right = left + 1;
                    // Push left first, then right, so rightmost (latest tid_min) pops first.
                    if left < self.tree_max.len() && self.tree_max[left] >= lo {
                        stack[sp] = left;
                        sp += 1;
                    }
                    let mut rmin = right;
                    while rmin < leaves {
                        rmin *= 2;
                    }
                    let r_idx = rmin - leaves;
                    if r_idx < n
                        && self.slots[r_idx].tid_min <= hi
                        && right < self.tree_max.len()
                        && self.tree_max[right] >= lo
                    {
                        stack[sp] = right;
                        sp += 1;
                    }
                }
            }
        }
        for s in &self.loose {
            if f(s) {
                return true;
            }
        }
        false
    }
}

#[cfg(feature = "host-pg")]
#[derive(Debug)]
pub struct TidScan {
    pub rel: *mut c_void,
    pub store: *mut c_void,
    pub view: *const crate::types::CSiftPlanSnapshot,
    pub index: *mut crate::types::TidIndex,
    pub _owned_index: Option<Box<crate::types::TidIndex>>,
}
