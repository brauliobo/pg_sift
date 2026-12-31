//! What maintenance did: totals of each relation and the last steps of all.

use super::state::MaintState;
use crate::maint_inspect_abi_types::{SIFT_MAINT_HISTORY_SLOTS, SIFT_MAINT_REL_OBS};
use sift_host::pg_consts::SIFT_MK_DERIVED_REFRESH;

/// Totals of the refreshes of one relation.
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintRelObs {
    pub db: u32,
    pub rel: u32,
    pub runs: u64,
    pub total_bytes_written: u64,
    pub last_bytes_written: u64,
    pub total_ms: u64,
    pub reused_batches: u64,
    pub rebuilt_batches: u64,
    pub preagg_scans: u64,
    pub delta_rows_overlaid: u64,
    pub base_fallbacks: u64,
    pub synced_base_ver: u64,
    pub synced_index_relnum: u32,
    pub synced_base_relnum: u32,
    pub last_trigger: u8,
}

/// C-ABI mirror of `SiftMaintHistoryEntry` (`src/core/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMaintHistoryEntry {
    pub seq: u64,
    pub db: u32,
    pub rel: u32,
    pub started_at: i64,
    pub finished_at: i64,
    pub duration_ms: i64,
    pub scanned_rows: i64,
    pub copied_rows: i64,
    pub carried_rows: i64,
    pub bytes_written: i64,
    pub wal_bytes: i64,
    pub blocks_before: i64,
    pub blocks_after: i64,
    pub blocks_shrunk: i64,
    pub sqlstate: u32,
    pub rebuild_reasons: u16,
    pub shrink_blocked: u16,
    pub kind: u8,
    pub tier: u8,
    pub step: u8,
    pub trigger: u8,
    pub am: u8,
    pub flags: u8,
    pub pad: [u8; 10],
}
const _: () = assert!(size_of::<CMaintHistoryEntry>() == 128);

impl MaintState {
    pub fn rel_obs(&self, db: u32, rel: u32) -> Option<&CMaintRelObs> {
        self.rel_obs.iter().find(|e| e.db == db && e.rel == rel)
    }

    /// The totals of a relation. New ones may take the place of old ones.
    pub fn rel_obs_mut(&mut self, db: u32, rel: u32) -> &mut CMaintRelObs {
        let known = self.rel_obs.iter().position(|e| e.db == db && e.rel == rel);
        let at = known.unwrap_or_else(|| {
            let free = self.rel_obs.iter().position(|e| e.db == 0);
            let at = free.unwrap_or(self.rel_obs_next as usize % SIFT_MAINT_REL_OBS);
            self.rel_obs_next = self.rel_obs_next.wrapping_add(u32::from(free.is_none()));
            self.rel_obs[at] = CMaintRelObs { db, rel, ..CMaintRelObs::default() };
            at
        });
        &mut self.rel_obs[at]
    }

    pub fn note_step(&mut self, mut e: CMaintHistoryEntry) {
        if u32::from(e.kind) == SIFT_MK_DERIVED_REFRESH
            && let Some(obs) = self.rel_obs(e.db, e.rel)
        {
            if e.trigger == 0 {
                e.trigger = obs.last_trigger;
            }
            if e.bytes_written == 0 {
                e.bytes_written = obs.last_bytes_written as i64;
            }
        }
        e.seq = self.history_seq + 1;
        self.history[self.history_seq as usize % SIFT_MAINT_HISTORY_SLOTS] = e;
        self.history_seq = e.seq;
    }

    /// The last steps on a relation, or on all of the database, the newest first.
    pub fn history(&self, db: u32, rel: Option<u32>) -> Vec<CMaintHistoryEntry> {
        let wanted = |e: &&CMaintHistoryEntry| e.seq != 0 && e.db == db && rel.is_none_or(|rel| e.rel == rel);
        let mut steps: Vec<_> = self.history.iter().filter(wanted).copied().collect();
        sift_host::sort::sort_unstable_by_key(&mut steps, |e| core::cmp::Reverse(e.seq));
        steps
    }
}
