use crate::f2::cube::abi::SiftScopePoolBudgetC;
use crate::f2::cube::pool::sift_scpool_attach_budget;
use crate::scope::store::MAX_ALLOC_SIZE;
use crate::scope::store::abi::CScopeBuildSpec;
use crate::scope::store::common::CScopeNewPart;

use crate::scope::store::cow::root::sift_f2s_obj_limit;
use crate::scope::store::over::rt::sift_f2s_overlay_rows;
use crate::scope::store::pg::{sift_pg_limit_or_refresh_members, sift_pg_temp_file_limit};
use crate::scope::store::pg_leaf::{debug1_str, sift_pg_mcxt_allocated};
use crate::scope::store::types::{CScopeObjectOutput, sift_pg_mem_budget_maint};
use core::mem::size_of;
use sift_abi::HostMemCtx;
use sift_abi::pg::BLCKSZ;
use sift_f2_scope_store::refresh::{PartsDiff, Tier};
use sift_pg_agg_plan_cold::plan::maint::inspect::SIFT_MEM_SOFT_PCT;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftF2PartDiff {
    pub retired: *mut u64,
    pub nretired: u32,
    pub nbridged: u32,
    pub added: *mut CScopeNewPart,
    pub added_bytes: *mut u64,
    pub nadded: u32,
    pub min_added: u32,
    pub nkept: u32,
    pub pad0: u32,
    pub added_rows: u64,
    pub bridged_rows: u64,
    pub kept_rows: u64,
    pub unmerged_rows: u64,
    pub absorbable_rows: u64,
    pub absorbing: *mut u64,
    pub nabsorbing: u32,
    pub delta_partitions: u32,
    pub partial: bool,
    pub no_v3_skip: bool,
    pub pad1: [u8; 6],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeRefreshBudget {
    root_cx: *mut HostMemCtx,
    total_budget: u64,
    resident_bytes: u64,
    remaining_bytes: u64,
    pool_limit: u64,
    pub pool_budget: SiftScopePoolBudgetC,
}
impl CSiftF2PartDiff {
    pub(crate) fn counts(&self) -> PartsDiff {
        PartsDiff {
            retired: self.nretired,
            bridged: self.nbridged,
            added: self.nadded,
            delta_partitions: self.delta_partitions,
            added_rows: self.added_rows,
            bridged_rows: self.bridged_rows,
            kept_rows: self.kept_rows,
            unmerged_rows: self.unmerged_rows,
            absorbable_rows: self.absorbable_rows,
        }
    }
    pub(crate) fn tier(&self, changed_pairs: u32) -> Tier {
        let parts = self.counts();
        parts.tier(changed_pairs, sift_f2s_overlay_rows(parts.covered_rows()))
    }
}
const _: () = assert!(size_of::<CSiftF2PartDiff>() == 112);
const _: () = assert!(size_of::<CSiftScopeRefreshBudget>() == 72);
impl CSiftScopeRefreshBudget {
    /// A budget of `total_budget` bytes for what `root_cx` and its children hold; the context has to outlive it.
    pub(crate) unsafe fn new(root_cx: *mut HostMemCtx, total_budget: u64) -> Self {
        let soft_total =
            if unlimited_temp_files() { total_budget } else { total_budget.saturating_mul(SIFT_MEM_SOFT_PCT) / 100 };
        let pool_budget = SiftScopePoolBudgetC { limit: soft_total, used: 0, peak: 0, live_cx: root_cx };
        let mut budget = Self { root_cx, total_budget, pool_budget, ..Self::default() };
        budget.split();
        budget
    }
    pub(crate) fn is_unset(&self) -> bool {
        self.root_cx.is_null()
    }
    fn live(&self) -> u64 {
        if self.is_unset() {
            return self.pool_budget.used;
        }
        // SAFETY: by the contract of `new` the context is alive.
        self.pool_budget.used.max(unsafe { sift_pg_mcxt_allocated(self.root_cx) })
    }
    /// Splits what is left of the budget between the pools; returns the memory to work with.
    fn split(&mut self) -> u64 {
        self.resident_bytes = self.live();
        self.remaining_bytes = self.total_budget.saturating_sub(self.resident_bytes);
        let min_work = self.total_budget.min((self.total_budget / 8).max(BLCKSZ as u64 * 16));
        let work = self.remaining_bytes.max(min_work);
        let share = if unlimited_temp_files() { work } else { (work / 8).max(BLCKSZ as u64 * 2) };
        self.pool_limit = sift_f2s_obj_limit().min(share);
        work
    }
    /// Gives the build of `spec` the rest of the budget; `self` has to outlive the build.
    pub(crate) fn bind(&mut self, spec: &mut CScopeBuildSpec) {
        spec.mem_budget = self.split();
        spec.pool_limit = self.pool_limit;
        spec.pool_budget = &raw mut self.pool_budget;
        debug1_str("scope refresh budget bound");
    }
    /// Opens `out` with a pool that counts against the budget.
    pub(crate) unsafe fn attach(&mut self, out: &mut CScopeObjectOutput) {
        // SAFETY: `out` is a zeroed output, and `self` outlives it.
        unsafe {
            sift_pg_base::pg::frame::global::result(|| {
                out.init(self.pool_limit)?;
                sift_scpool_attach_budget(&raw mut out.pool, &raw mut self.pool_budget);
                Ok(())
            });
        }
    }
    /// `base` entries of 64 bytes, or as many as still fit, but no fewer than `min`.
    fn cap(&self, base: u64, min: u64) -> u64 {
        if self.is_unset() || self.total_budget == 0 {
            return base;
        }
        base.min((self.total_budget.saturating_sub(self.live()) / 64).max(min))
    }
    pub(crate) fn member_cap(&self) -> u32 {
        let base = sift_pg_mem_budget_maint(1, 64).min(MAX_ALLOC_SIZE as u64 / 64);
        sift_pg_limit_or_refresh_members(self.cap(base, 64)) as u32
    }
    pub(crate) fn pair_cap(&self) -> u64 {
        self.cap(sift_pg_mem_budget_maint(1, 32).max(256), 256)
    }
}
fn unlimited_temp_files() -> bool {
    // SAFETY: reads a setting.
    unsafe { sift_pg_temp_file_limit() == 0 }
}
impl CSiftF2PartDiff {
    pub(super) unsafe fn cap_added(&mut self, cap: u64) -> bool {
        unsafe {
            let d = self;
            let min_take = d.min_added.max(1);
            if cap == 0 || d.nadded <= min_take || d.added_bytes.is_null() {
                return false;
            }
            let (mut take, mut bytes) = (0u32, 0u64);
            let added_bytes_s = sift_pg_base::guard::opt_slice(d.added_bytes, (d.nadded) as usize);
            for &bytes_in_part in added_bytes_s {
                let pb = bytes_in_part.max(BLCKSZ as u64);
                if take >= min_take && bytes.saturating_add(pb) > cap {
                    break;
                }
                bytes = bytes.saturating_add(pb);
                take += 1;
            }
            if take >= d.nadded {
                return false;
            }
            d.nadded = take;
            d.nbridged = 0;
            d.bridged_rows = 0;
            d.partial = true;
            debug1_str("scope quantum slice");
            true
        }
    }
    pub(super) unsafe fn hold_after(&mut self, frontier: u64) -> bool {
        unsafe {
            let d = self;
            if frontier == 0 || d.nretired > 0 {
                return false;
            }
            let parts = sift_pg_base::guard::opt_slice_mut(d.added, d.nadded as usize);
            let bytes = sift_pg_base::guard::opt_slice_mut(d.added_bytes, d.nadded as usize);
            let mut kept = 0usize;
            for i in 0..parts.len() {
                if parts[i].part_gen <= frontier {
                    bytes[kept] = bytes[i];
                    parts[kept] = parts[i];
                    kept += 1;
                }
            }
            let kept = kept as u32;
            if kept == d.nadded {
                return false;
            }
            d.nadded = kept;
            true
        }
    }
}
sift_pg_base::from_zeros!(CSiftF2PartDiff);
