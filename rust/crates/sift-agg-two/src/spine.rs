//! Spine key-uniqueness verifier and disjoint-arm proofs (`src/agg/two/spine.c`,
//! `src/agg/two/disjoint.c`).
//!
//! Uses typed [`GroupVal`] and [`SpineKeyKind`] so `i32` (`date`) vs `i64` (`timestamp`)
//! mismatches are unrepresentable at compile time.

use std::collections::{HashMap, HashSet};

use sift_agg_exec::encode_join_key;
use sift_agg_group::{GroupRow, GroupVal};
use sift_vec::{SpineKeyKind, VecTag};

/// Result of checking spine key uniqueness across dimension/spine rows.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SpineUniqueness {
    /// Every row had a distinct non-NULL key (or NULLs handled under `null_safe`).
    Unique,
    /// Two rows shared the exact same join key.
    Duplicate { first_row: usize, dup_row: usize },
    /// A row had a NULL key under non-null-safe equality.
    NullKey { row: usize },
}

impl SpineUniqueness {
    #[inline]
    pub const fn is_unique(self) -> bool {
        matches!(self, Self::Unique)
    }
}

/// Verifies spine key uniqueness on primary join keys or arbitrary column projections
/// (`sift_two_hash_unique_keys` / `sift_two_hash_unique_for_exprs`).
#[derive(Clone, Debug, Default)]
pub struct SpineUniquenessVerifier {
    seen: HashMap<Vec<u8>, usize>,
    scratch: Vec<u8>,
}

impl SpineUniquenessVerifier {
    pub fn new() -> Self {
        Self::default()
    }

    /// Validates that `spine_tag` matches `expected_kind` (`SpineKeyKind::from_oid` parity).
    pub const fn validate_key_kind(kind: SpineKeyKind, tag: VecTag) -> bool {
        matches!(
            (kind, tag),
            (SpineKeyKind::DateI32, VecTag::I32)
                | (
                    SpineKeyKind::TimestampI64 | SpineKeyKind::TimestamptzI64,
                    VecTag::I64
                )
        )
    }

    /// Checks whether all `rows` have unique keys on `key_cols` under `null_safe`.
    pub fn verify_rows(
        &mut self,
        rows: &[Vec<GroupVal>],
        key_cols: &[usize],
        null_safe: &[bool],
    ) -> SpineUniqueness {
        self.seen.clear();
        let mut vals = Vec::with_capacity(key_cols.len());
        for (idx, row) in rows.iter().enumerate() {
            vals.clear();
            for &c in key_cols {
                vals.push(row.get(c).cloned().unwrap_or(GroupVal::Null));
            }
            if encode_join_key(&vals, null_safe, &mut self.scratch).is_none() {
                return SpineUniqueness::NullKey { row: idx };
            }
            if let Some(&first_row) = self.seen.get(self.scratch.as_slice()) {
                return SpineUniqueness::Duplicate {
                    first_row,
                    dup_row: idx,
                };
            }
            self.seen.insert(self.scratch.clone(), idx);
        }
        SpineUniqueness::Unique
    }
}

/// Disjoint-arm proof metadata consumed by [`crate::engine::TwoLevelEngine`]
/// (`src/agg/two/disjoint.c`).
///
/// When arms are proven disjoint on the outer `GROUP BY` keys (for example, each arm
/// filters on a disjoint literal arm tag or disjoint date range), each arm can fold into
/// its own isolated `TwoFold` without cross-arm hash probing or merge overhead.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct DisjointArmProof {
    /// True at index `a` if arm `a` is proven disjoint from all other arms on outer keys.
    pub disjoint_arms: Vec<bool>,
    /// True at index `a` if arm `a` is served by stored pre-aggregates.
    pub stored_arms: Vec<bool>,
    /// Optional 0-based unique row-id column index per arm.
    pub arm_id_cols: Vec<Option<usize>>,
}

impl DisjointArmProof {
    pub fn new(narms: usize) -> Self {
        Self {
            disjoint_arms: vec![false; narms],
            stored_arms: vec![false; narms],
            arm_id_cols: vec![None; narms],
        }
    }

    pub fn all_disjoint(narms: usize) -> Self {
        Self {
            disjoint_arms: vec![true; narms],
            stored_arms: vec![false; narms],
            arm_id_cols: vec![None; narms],
        }
    }

    #[inline]
    pub fn is_disjoint(&self, arm_idx: usize) -> bool {
        self.disjoint_arms.get(arm_idx).copied().unwrap_or(false)
    }

    /// Runtime sanity verification that finalized outer groups from supposedly disjoint
    /// arms actually have disjoint outer key sets.
    pub fn verify_disjoint_groups(arm_results: &[Vec<GroupRow>]) -> bool {
        let mut global = HashSet::<Vec<u8>>::new();
        let mut buf = Vec::with_capacity(32);
        for rows in arm_results {
            let mut local = HashSet::<Vec<u8>>::with_capacity(rows.len());
            for r in rows {
                buf.clear();
                for k in &r.keys {
                    sift_agg_exec::encode_single_val(k, &mut buf);
                }
                if global.contains(&buf) {
                    return false;
                }
                local.insert(buf.clone());
            }
            global.extend(local);
        }
        true
    }
}
