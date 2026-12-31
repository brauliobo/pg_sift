//! VACUUM and freezing of a Format 2 table.

mod dead;
pub mod oldest;
mod run;
mod settle;
mod source;
mod spool;
mod stage;

pub use dead::row_id;
pub use settle::{SettleLimits, UpdatesLeft, fold_all_column_updates, settle};

use crate::cd::fold::{CSiftColDeltaGc, sift_rs_col_delta_gc};
use crate::common::SIFT_PARTENTRY_HAS_COL_DELTA;
use crate::host::{
    collect_range_inner, part_tail_read_inner, read_parts_vec, sift_f2_compact_policy, sift_f2_step_budget,
    sift_f2_store_cut, sift_f2s_bridge_needed, sift_maint_step_spent, sift_mem_budget_bytes, sift_r3_l0_pace_pay_try,
    store_open_impl,
};
use crate::leaf::lock::xid_fxid_at;
use crate::leaf::{find_manifest_entry_res, read_col_meta};
use crate::types::{CSiftCompactCut, CSiftF2Store, CSiftPartTailView};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::format::{SIFT_PART_EXT_REMOTE, SIFT_PART_FLAG_UNFROZEN};
use sift_abi::pg::FIRST_NORMAL_XID;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_f2_manifest::wire::{SiftColMetaPageData, SiftPartDesc, SiftPartitionEntry};
use sift_pg_base::abi::consts::SIFT_BUDGET_MAINT_MEM;
use sift_pg_base::abi::sift_types::CSiftPartSpec;
use sift_pg_base::pg::vacuum::VacuumRel;
use sift_pg_base::pg::{PgError, guard};
use sift_pg_base::zero::FromZeros;

const ROW_MEMORY: u64 = 64;
const MEMORY_FOR_STORED_BYTE: u64 = 8;

/// A Format 2 table that a VACUUM has open.
#[derive(Clone, Copy, Debug)]
pub struct VacuumTable<'a> {
    pub rel: VacuumRel<'a>,
    store: *mut CSiftF2Store,
}

impl<'a> VacuumTable<'a> {
    pub fn open(rel: VacuumRel<'a>) -> Result<Self, PgError> {
        let store = guard(|| store_open_impl(rel.as_raw()))??;
        Ok(Self { rel, store })
    }

    const fn raw(self) -> *mut HostRel {
        self.rel.as_raw()
    }

    fn store(&self) -> &CSiftF2Store {
        // SAFETY: the store lives as long as the table is open.
        unsafe { &*self.store }
    }

    fn spec(&self) -> *const CSiftPartSpec {
        &raw const self.store().spec
    }

    fn cut(self) -> Result<CSiftCompactCut, PgError> {
        // SAFETY: the store is open; both types describe the same C struct.
        guard(|| unsafe { ptr::from_ref(&sift_f2_store_cut(self.store.cast())).cast::<CSiftCompactCut>().read() })
    }

    fn meta(self) -> Result<SiftColMetaPageData, PgError> {
        Ok(guard(|| read_col_meta(self.raw()))??)
    }

    fn entries(self) -> Result<Vec<SiftPartitionEntry>, PgError> {
        let meta = self.meta()?;
        if meta.partdir_root_blk == INVALID_BLOCK_NUMBER {
            return Ok(Vec::new());
        }
        let (root, level) = (meta.partdir_root_blk, meta.partdir_level as u16);
        Ok(guard(|| collect_range_inner(self.raw(), root, level, None, None, false))??.0)
    }

    /// The partition as it is now, or `None` when it is gone.
    fn entry(self, known: &SiftPartitionEntry) -> Result<Option<SiftPartitionEntry>, PgError> {
        let found = guard(|| find_manifest_entry_res(self.raw(), known.part_id, known.key_lo.as_ptr()))??;
        // SAFETY: both types describe the same C struct.
        Ok(found.map(|entry| unsafe { ptr::from_ref(&entry).cast::<SiftPartitionEntry>().read() }))
    }

    fn parts(self, entry: &SiftPartitionEntry) -> Result<Vec<SiftPartDesc>, PgError> {
        Ok(guard(|| read_parts_vec(self.raw(), entry, None, None, None, None))??.unwrap_or_default())
    }

    /// Where the rows and deletes are that no part has yet.
    fn tail(self, entry: &SiftPartitionEntry) -> Result<CSiftPartTailView, PgError> {
        let mut tail = CSiftPartTailView::new_zeroed();
        guard(|| part_tail_read_inner(self.raw(), entry, &mut tail))??;
        Ok(tail)
    }

    fn needs_bridge(self) -> Result<bool, PgError> {
        // SAFETY: the table is open.
        guard(|| unsafe { sift_f2s_bridge_needed(self.raw()) })
    }

    fn drop_old_column_updates(self, entry: &SiftPartitionEntry, horizon: u64) -> Result<(), PgError> {
        let mut dropped = CSiftColDeltaGc::default();
        // SAFETY: the table is open, and the key outlives the call.
        guard(|| unsafe {
            sift_rs_col_delta_gc(self.raw(), entry.part_id, entry.key_lo.as_ptr(), horizon, &raw mut dropped)
        })??;
        Ok(())
    }

    fn rewrite_rule(self, target: u64, keep_dead: bool) -> Result<RewriteRule, PgError> {
        // SAFETY: the table is open.
        let dead_share = guard(|| unsafe { sift_f2_compact_policy(self.raw()) })?.dead_scale;
        Ok(RewriteRule { target, dead_share, keep_dead })
    }
}

/// Which parts VACUUM writes again.
#[derive(Clone, Copy, Debug)]
struct RewriteRule {
    /// No row may keep an older transaction.
    target: u64,
    dead_share: f64,
    keep_dead: bool,
}

impl RewriteRule {
    fn applies(&self, part: &SiftPartDesc) -> bool {
        let too_dead = part.ndead > 0 && part.ndead as f64 / part.nrows as f64 >= self.dead_share;
        let too_old = u32::from(part.flags) & SIFT_PART_FLAG_UNFROZEN != 0 && part.min_xid < self.target;
        part.ext_flags & SIFT_PART_EXT_REMOTE == 0 && (part.level == 0 || (!self.keep_dead && too_dead) || too_old)
    }
}

/// The memory that rewriting a part takes.
fn rewrite_memory(part: &SiftPartDesc) -> u64 {
    part.nrows.saturating_mul(ROW_MEMORY).max(part.nbytes.saturating_mul(MEMORY_FOR_STORED_BYTE))
}

/// `share` is the divisor for the part of `maintenance_work_mem` that one consumer may take.
fn maintenance_memory(share: i32) -> u64 {
    sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, share) as u64
}

const fn has_column_updates(entry: &SiftPartitionEntry) -> bool {
    entry.flags & SIFT_PARTENTRY_HAS_COL_DELTA != 0
}

/// A limit of PostgreSQL as a full transaction id. Before the first wraparound, one ahead of `next` means none.
fn cutoff(next: u64, xid: u32) -> u64 {
    if next >> 32 == 0 && xid > next as u32 { u64::from(FIRST_NORMAL_XID) } else { xid_fxid_at(next, xid) }
}

fn step_spent() -> bool {
    sift_maint_step_spent(sift_f2_step_budget())
}

/// Waits as long as the writes since the last call ask for.
fn pace_pay() -> Result<(), PgError> {
    // SAFETY: the calling backend runs the VACUUM.
    Ok(guard(|| unsafe { sift_r3_l0_pace_pay_try() })??)
}
