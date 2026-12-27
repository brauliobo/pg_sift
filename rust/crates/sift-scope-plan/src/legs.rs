//! 1-hop & 2-hop leg canonicalization, distinct-pair sort, and instruction-fit
//! scope read cost model (`src/col/scope/ffi.h`, `src/col/scope/legs.c`).

use sift_plan_ir::ScopeLayout;

/// Calibrated instruction constants from `src/col/scope/ffi.h`.
pub(crate) const SIFT_SCOPE_SETUP_INSTR: f64 = 450_000.0;
pub(crate) const SIFT_SCOPE_UNIT_INSTR: f64 = 36_700.0;
pub(crate) const SIFT_SCOPE_PREAGG_UNIT_INSTR: f64 = 13_300.0;
pub(crate) const SIFT_SCOPE_ENTRY_INSTR: f64 = 18.0;
pub(crate) const SIFT_SCOPE_SKIP_INSTR: f64 = 5.0;
pub(crate) const SIFT_SCOPE_TOPN_SETUP_INSTR: f64 = 350_000.0;
pub(crate) const SIFT_SCOPE_TOPN_UNIT_INSTR: f64 = 14_000.0;
pub(crate) const SIFT_SCOPE_LIST_INSTR: f64 = 39.0;
pub(crate) const SIFT_SCOPE_KEY_PAIR_INSTR: f64 = 286.0;
pub(crate) const SIFT_SCOPE_EXCEPT_INSTR: f64 = 20.0;
pub(crate) const SIFT_SCOPE_PATCH_UNIT_INSTR: f64 = 11_000.0;
pub(crate) const SIFT_SCOPE_SCAN_INSTR: f64 = 23.0;
pub(crate) const SIFT_SCOPE_ENTITY_INSTR: f64 = 25.0;
pub(crate) const SIFT_SCOPE_MATCH_INSTR: f64 = 70.0;
pub(crate) const SIFT_SCOPE_SCAN_PAIR_INSTR: f64 = 300.0;
pub(crate) const SIFT_SCOPE_PAIR_INSTR: f64 = 25.0;
pub(crate) const SIFT_SCOPE_MEMBER_INSTR: f64 = 3_300.0;
pub(crate) const SIFT_SCOPE_CHANGED_INSTR: f64 = 150_000.0;
pub(crate) const SIFT_SCOPE_LEAF_PAIR_INSTR: f64 = 138.0;
pub(crate) const SIFT_SCOPE_DELTA_INSTR: f64 = 550.0;
pub(crate) const SIFT_SCOPE_DEDUPE_INSTR: f64 = 15.0;
pub(crate) const SIFT_SCOPE_CHANGED_SPREAD: f64 = 1.8;
pub(crate) const SIFT_SCOPE_REFRESH_ROW_INSTR: f64 = 1_500.0;
pub(crate) const SIFT_SCOPE_REFRESH_ENTRY_INSTR: f64 = 680.0;
pub(crate) const SIFT_SCOPE_REFRESH_WAL_ENTRY: f64 = 7.0;
pub(crate) const MAINT_WAL_BYTE: f64 = 600.0;

/// Canonical 1-hop or 2-hop scope leg (`SiftScopeLeg`).
#[derive(Clone, Eq, PartialEq, Hash, Debug)]
pub(crate) struct ScopeLeg {
    pub rel_oid: u32,
    pub member_att: i16,
    pub key_att: i16,
    pub btree_oid: u32,
    pub via_rel_oid: Option<u32>,
    pub via_join_att: i16,
    pub via_member_att: i16,
    pub via_btree_oid: u32,
}

impl ScopeLeg {
    pub(crate) const fn one_hop(
        rel_oid: u32,
        member_att: i16,
        key_att: i16,
        btree_oid: u32,
    ) -> Self {
        Self {
            rel_oid,
            member_att,
            key_att,
            btree_oid,
            via_rel_oid: None,
            via_join_att: 0,
            via_member_att: 0,
            via_btree_oid: 0,
        }
    }

    pub(crate) const fn two_hop(
        rel_oid: u32,
        via_att_on_rel: i16,
        key_att: i16,
        via_rel_oid: u32,
        via_join_att: i16,
        via_member_att: i16,
    ) -> Self {
        Self {
            rel_oid,
            member_att: via_att_on_rel,
            key_att,
            btree_oid: 0,
            via_rel_oid: Some(via_rel_oid),
            via_join_att,
            via_member_att,
            via_btree_oid: 0,
        }
    }

    #[inline]
    pub(crate) const fn is_joined(&self) -> bool {
        self.via_rel_oid.is_some()
    }
}

/// Extracts canonical 1-hop and optional 2-hop legs from a [`ScopeLayout`].
pub(crate) fn canonicalize_legs(layout: &ScopeLayout) -> Vec<ScopeLeg> {
    let mut legs = Vec::with_capacity(2);
    if layout.pairs_rel_oid != 0 {
        legs.push(ScopeLeg::one_hop(
            layout.pairs_rel_oid,
            layout.pairs_member_att,
            layout.pairs_key_att,
            0,
        ));
    }
    if let Some(via_oid) = layout.via_rel_oid {
        legs.push(ScopeLeg::two_hop(
            layout.pairs_rel_oid,
            layout.via_join_att,
            layout.pairs_key_att,
            via_oid,
            layout.via_join_att,
            layout.via_member_att,
        ));
    }
    legs
}

/// A `(member, scope_key)` pair (`SiftScopePair`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub struct ScopePair {
    pub member: i64,
    pub key: i64,
}

/// Sorts pairs by `(member, key)` and deduplicates in place (`sift_scope_pairs_distinct`).
pub fn pairs_distinct(pairs: &mut Vec<ScopePair>) -> usize {
    pairs.sort_unstable();
    pairs.dedup();
    pairs.len()
}

/// Instruction-model counts for a scope read (`SiftScopeCounts`).
#[derive(Copy, Clone, Default, PartialEq, Debug)]
pub struct ScopeCounts {
    pub nkeys: u32,
    pub once: bool,
    pub drops: u32,
    pub units: u64,
    pub entries: u64,
    pub group_frac: f64,
    pub group_units: f64,
    pub preagg: f64,
    pub topn: bool,
    pub walk_units: u64,
    pub skip: f64,
    pub entry_instr: f64,
    pub key_pairs: u64,
    pub changed: u64,
    pub patch_units: u64,
    pub patch_scan_rows: u64,
    pub delta_rows: u64,
    pub pairs: u64,
    pub scan_pairs: u64,
    pub path_rows: u64,
    pub path_units: u64,
}

#[inline]
pub(crate) fn scope_patch_price(c: &ScopeCounts) -> f64 {
    let hit = if c.patch_units > 0 {
        (c.patch_units as f64) * (1.0 - (-(c.delta_rows as f64) / (c.patch_units as f64)).exp())
    } else {
        0.0
    };
    SIFT_SCOPE_PATCH_UNIT_INSTR * hit
        + SIFT_SCOPE_SCAN_INSTR * (c.patch_scan_rows as f64)
        + SIFT_SCOPE_DELTA_INSTR * (c.delta_rows as f64)
}

#[inline]
pub(crate) fn scope_member_instr(c: &ScopeCounts) -> f64 {
    let total_pairs = ((c.pairs + c.scan_pairs) as f64 / 5_500.0).max(1.0);
    SIFT_SCOPE_MEMBER_INSTR * (1.0 + 0.45 * total_pairs.log2())
}

#[inline]
pub(crate) fn scope_members_leaf(c: &ScopeCounts) -> f64 {
    SIFT_SCOPE_LEAF_PAIR_INSTR * (c.pairs as f64)
        + SIFT_SCOPE_SCAN_PAIR_INSTR * (c.scan_pairs as f64)
}

#[inline]
pub(crate) fn scope_members_price(c: &ScopeCounts) -> f64 {
    if c.changed == 0 {
        return 0.0;
    }
    let leaf = scope_members_leaf(c);
    let each = scope_member_instr(c) * (c.changed as f64);
    SIFT_SCOPE_CHANGED_INSTR + if leaf > 0.0 { each.min(leaf) } else { each }
}

#[inline]
pub fn scope_changed_price(c: &ScopeCounts) -> f64 {
    scope_members_price(c) + scope_patch_price(c)
}

#[inline]
pub fn scope_refresh_price(rows: u64, entries: u64, entry_columns: f64) -> f64 {
    SIFT_SCOPE_REFRESH_ROW_INSTR * (rows as f64)
        + SIFT_SCOPE_REFRESH_ENTRY_INSTR * entry_columns
        + MAINT_WAL_BYTE * SIFT_SCOPE_REFRESH_WAL_ENTRY * (entries as f64)
}

#[inline]
pub(crate) fn scope_list_price(c: &ScopeCounts) -> f64 {
    if c.once && c.nkeys > 1 {
        SIFT_SCOPE_LIST_INSTR * (c.pairs as f64)
            + SIFT_SCOPE_SCAN_PAIR_INSTR * (c.scan_pairs as f64)
            + SIFT_SCOPE_KEY_PAIR_INSTR * (c.key_pairs as f64)
    } else {
        0.0
    }
}

#[inline]
pub fn scope_preagg_kept(changed: u64, units: u64) -> f64 {
    (-SIFT_SCOPE_CHANGED_SPREAD * (changed as f64) / (units.max(1) as f64)).exp()
}

#[inline]
pub(crate) fn scope_units_cost(
    c: &ScopeCounts,
    rowwise_units: f64,
    preagg_units: f64,
    entries: f64,
    entry: f64,
) -> f64 {
    let reads = 1.0 - c.group_frac + c.group_frac / c.group_units.max(1.0);
    SIFT_SCOPE_SETUP_INSTR
        + SIFT_SCOPE_UNIT_INSTR * rowwise_units
        + SIFT_SCOPE_PREAGG_UNIT_INSTR * reads * preagg_units
        + entry * entries
        + scope_list_price(c)
        + scope_changed_price(c)
}

#[inline]
pub(crate) fn scope_entry_cost(c: &ScopeCounts) -> f64 {
    SIFT_SCOPE_ENTRY_INSTR
        + c.entry_instr
        + if c.once {
            SIFT_SCOPE_DEDUPE_INSTR * f64::from(c.drops)
        } else {
            0.0
        }
        + if c.changed > 0 {
            SIFT_SCOPE_EXCEPT_INSTR
        } else {
            0.0
        }
}

#[inline]
pub fn scope_rows_price(c: &ScopeCounts) -> f64 {
    let rows = 1.0 - c.preagg;
    let skip = if c.changed > 0 { 0.0 } else { c.skip };
    let except = if c.changed > 0 {
        SIFT_SCOPE_EXCEPT_INSTR
    } else {
        0.0
    };
    let entry = scope_entry_cost(c) - except;
    scope_units_cost(
        c,
        rows * (c.units as f64),
        c.preagg * (c.units as f64),
        rows * (c.entries as f64),
        skip * SIFT_SCOPE_SKIP_INSTR + (1.0 - skip) * entry + except,
    )
}

#[inline]
pub fn scope_topn_price(c: &ScopeCounts) -> f64 {
    SIFT_SCOPE_TOPN_SETUP_INSTR
        + SIFT_SCOPE_TOPN_UNIT_INSTR * (c.units as f64)
        + (SIFT_SCOPE_UNIT_INSTR
            + (SIFT_SCOPE_ENTRY_INSTR + c.entry_instr) * (c.entries as f64)
                / (c.units.max(1) as f64))
            * (c.walk_units as f64)
        + scope_list_price(c)
        + scope_changed_price(c)
}

#[inline]
pub fn scope_units_price(c: &ScopeCounts) -> f64 {
    if c.topn {
        scope_topn_price(c)
    } else {
        scope_rows_price(c)
    }
}

#[inline]
pub fn scope_entity_price(c: &ScopeCounts) -> f64 {
    SIFT_SCOPE_PAIR_INSTR * (c.pairs as f64)
        + SIFT_SCOPE_SCAN_PAIR_INSTR * (c.scan_pairs as f64)
        + SIFT_SCOPE_UNIT_INSTR * (c.path_units as f64)
        + SIFT_SCOPE_ENTITY_INSTR * (c.path_rows as f64)
        + SIFT_SCOPE_MATCH_INSTR * (c.entries as f64)
}
