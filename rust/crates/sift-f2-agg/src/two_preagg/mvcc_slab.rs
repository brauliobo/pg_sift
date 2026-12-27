//! Pure Rust algorithms backing `src/col/f2/agg/two_preagg_derived_mvcc.c` and
//! `src/col/f2/agg/two_preagg_l0.c`:
//! - PostgreSQL 32-bit wraparound `TransactionIdPrecedes` (`xid_precedes`)
//! - Derived-list MVCC cache metadata equality & freshness check
//! - Multi-arm L0 slab pull-column and mask deduplication.

/// First normal PostgreSQL 32-bit transaction id (`FirstNormalTransactionId`).
pub use sift_abi::pg::FIRST_NORMAL_XID;

/// Exact PostgreSQL `TransactionIdPrecedes(id1, id2)` semantics.
pub use sift_abi::xid::xid_precedes;

/// Returns the older of `snap_xmin` and `stamp_xmin` (`mvcc_from_xid`).
#[inline]
pub const fn mvcc_from_xid(snap_xmin: u32, stamp_xmin: u32) -> u32 {
    if xid_precedes(snap_xmin, stamp_xmin) {
        snap_xmin
    } else {
        stamp_xmin
    }
}

/// Verdict from checking an existing MVCC cache entry against a derived list part.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MvccEntryVerdict {
    /// Entry covers this part and proves MVCC valid without re-checking journals.
    HitValid,
    /// Entry covers this part with identical XID horizon and proves MVCC invalid.
    HitInvalid,
    /// Entry is valid for the same relation pair, but at a newer `from` horizon;
    /// if a fresh check succeeds, widen this entry's horizon and reuse its lock.
    UpgradeCandidate,
    /// Entry does not match this part's horizon.
    NoMatch,
}

/// Evaluates whether a metadata-matched MVCC cache entry decides `(entity_from, lookup_from)`.
#[inline]
pub const fn eval_mvcc_cache_entry(
    entry_ok: bool,
    bypass_only: bool,
    entry_entity_from: u32,
    entry_lookup_from: u32,
    entity_from: u32,
    lookup_from: u32,
) -> MvccEntryVerdict {
    if entry_ok {
        if bypass_only
            || (!xid_precedes(entity_from, entry_entity_from)
                && !xid_precedes(lookup_from, entry_lookup_from))
        {
            MvccEntryVerdict::HitValid
        } else {
            MvccEntryVerdict::UpgradeCandidate
        }
    } else if bypass_only || (entity_from == entry_entity_from && lookup_from == entry_lookup_from)
    {
        MvccEntryVerdict::HitInvalid
    } else {
        MvccEntryVerdict::NoMatch
    }
}

/// Canonical deduplication key for `SiftF2PullCol` in shared L0 slab fan-out (`two_preagg_l0.c`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SlabPullColKey {
    pub leaf: i32,
    pub vec_type: u32,
    pub scale: i32,
    pub kind: bool,
    pub jtype: bool,
    pub jbase: u8,
    pub int_bits: u8,
    pub null_raises: bool,
    pub nan: bool,
}

/// Finds `col` in `existing` or returns `None` when it must be appended.
#[inline]
pub fn find_slab_pull_col(existing: &[SlabPullColKey], col: SlabPullColKey) -> Option<usize> {
    existing.iter().position(|&k| k == col)
}

/// Finds `mask_leaf` in `existing` or returns `None` when it must be appended.
#[inline]
pub fn find_slab_pull_mask(existing: &[i32], mask_leaf: i32) -> Option<usize> {
    existing.iter().position(|&l| l == mask_leaf)
}

/// Bitmask of grouping keys present in every grouping set (`preagg_injective.c`).
#[inline]
pub fn common_grouping_key_mask(set_masks: &[u32]) -> u32 {
    let mut mask = !0u32;
    for &m in set_masks {
        mask &= m;
    }
    mask
}

/// Murmur3 finalizer (`sift_fmix64`).
pub use sift_abi::hash::fmix64;

/// One cell of a derived group key evaluated over a map dictionary entry (`preagg_injective.c`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum InjKeyCell {
    Null,
    Scalar(u64),
    Bytes(Vec<u8>),
}

impl InjKeyCell {
    /// Computes the per-cell hash matching `preagg_injective.c`.
    #[inline]
    pub(crate) fn cell_hash(&self) -> u64 {
        match self {
            Self::Null => 0x9e37_79b9_7f4a_7c15,
            Self::Scalar(v) => fmix64(*v),
            Self::Bytes(b) => {
                // FNV-1a 64-bit hash mixed with fmix64 (collision-resistant for hash table lookup).
                let mut h = 0xcbf2_9ce4_8422_2325u64;
                for &byte in b {
                    h ^= u64::from(byte);
                    h = h.wrapping_mul(0x0000_0100_0000_01b3);
                }
                fmix64(h)
            }
        }
    }
}

/// Open-addressing hash set detecting duplicate composite derived keys across a dictionary
/// (`preagg_injective.c:sift_agg_preagg_map_injective`).
#[derive(Debug)]
pub struct InjKeySet {
    nk: usize,
    ht: Vec<i32>,
    hashes: Vec<u64>,
    cells: Vec<InjKeyCell>,
}

impl InjKeySet {
    /// Allocates a hash set sized for up to `dict_n` entries of `nk` key columns.
    pub fn with_capacity(dict_n: usize, nk: usize) -> Self {
        let cap = dict_n.saturating_mul(2).max(16).next_power_of_two();
        Self {
            nk,
            ht: vec![-1; cap],
            hashes: Vec::with_capacity(dict_n),
            cells: Vec::with_capacity(dict_n.saturating_mul(nk)),
        }
    }

    /// Inserts `row` (`len() == nk`). Returns `false` if an equal key tuple was already seen.
    pub fn insert(&mut self, row: &[InjKeyCell]) -> bool {
        debug_assert_eq!(row.len(), self.nk);
        let mut h = 0u64;
        for cell in row {
            h = fmix64(h.wrapping_mul(31).wrapping_add(cell.cell_hash()));
        }
        let mask = self.ht.len() - 1;
        let mut at = (h as usize) & mask;
        while self.ht[at] >= 0 {
            let idx = self.ht[at] as usize;
            if self.hashes[idx] == h {
                let start = idx * self.nk;
                if &self.cells[start..start + self.nk] == row {
                    return false;
                }
            }
            at = (at + 1) & mask;
        }
        let idx = self.hashes.len();
        self.hashes.push(h);
        self.cells.extend_from_slice(row);
        self.ht[at] = idx as i32;
        true
    }
}
