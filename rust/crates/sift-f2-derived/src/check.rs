//! Invariants `sift.check` holds the derived ledger to.

use sift_f2_wire::caps::SIFT_DERIVED_RETAINED;

use crate::ledger_ops::payload_slack_bytes;
use crate::record::is_synthetic_gen;

/// The facts of one ledger record the totals are made of.
#[derive(Copy, Clone, Debug, Default)]
pub struct Linked {
    pub src_gen: u64,
    pub derived_gen: u64,
    pub flags: u32,
    pub nrows: u64,
    pub nbytes: u64,
}

#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Totals {
    pub rows: u64,
    pub bytes: u64,
    pub slack: u64,
}

/// Rows count per link of a source; bytes and page slack once per payload.
#[must_use]
pub fn ledger_totals(links: impl Iterator<Item = (Linked, bool)>) -> Totals {
    let mut t = Totals::default();
    for (l, first_of_payload) in links.filter(|(l, _)| l.derived_gen != 0) {
        if !is_synthetic_gen(l.src_gen) && l.flags & SIFT_DERIVED_RETAINED == 0 {
            t.rows += l.nrows;
        }
        if first_of_payload {
            t.bytes += l.nbytes;
            t.slack += payload_slack_bytes(l.derived_gen, l.nbytes);
        }
    }
    t
}

/// What the ledger header, the index meta page and the diagnostics record.
#[derive(Copy, Clone, Debug, Default)]
pub struct Recorded {
    pub linked_rows: u64,
    pub meta_rows: u64,
    pub header_bytes: u64,
    pub meta_bytes: u64,
    pub slack: Option<u64>,
    pub scope_base_rows: bool,
}

#[must_use]
pub fn totals_agree(found: Totals, r: Recorded) -> bool {
    (r.scope_base_rows || found.rows == r.linked_rows)
        && r.linked_rows == r.meta_rows
        && found.bytes == r.header_bytes
        && found.bytes == r.meta_bytes
        && r.slack.is_none_or(|s| s == found.slack)
}

/// A packed pre-aggregate covers its base part, or the settled prefix of a resumed one.
#[must_use]
pub const fn granules_agree(
    base: u32,
    packed: u32,
    synced_version: u64,
    resume_here: Option<u32>,
) -> bool {
    base == packed
        || (synced_version == 0 && packed < base && matches!(resume_here, Some(g) if g == packed))
}

pub const SIFT_DERIVED_GRANULE_PAYLOAD: u32 = 1 << 4;

/// Returns true iff a ledger record is the root of a packed pre-aggregate DV
/// (`packed_dv_root` in `src/col/f2/derived/check.c`).
#[must_use]
pub const fn is_packed_dv_root(derived_gen: u64, granule: u32, flags: u32) -> bool {
    derived_gen != 0 && granule == 0 && (flags & SIFT_DERIVED_GRANULE_PAYLOAD) == 0
}

/// Collects sorted unique `src_gen`s of all packed DV roots across `(src_gen, derived_gen, granule, flags)`
/// (`read_base_parts` in `src/col/f2/derived/check.c`).
pub fn collect_packed_dv_src_gens(records: &[(u64, u64, u32, u32)]) -> Vec<u64> {
    let mut gens: Vec<u64> = records
        .iter()
        .filter(|&&(_, dg, gran, flags)| is_packed_dv_root(dg, gran, flags))
        .map(|&(sg, _, _, _)| sg)
        .collect();
    gens.sort_unstable();
    gens.dedup();
    gens
}

/// Checks whether the bound base relation matches the derived ledger header identity
/// (`check_storage` in `src/col/f2/derived/check.c`).
#[must_use]
pub const fn dv_base_identity_matches(
    has_rel: bool,
    rel_number: u32,
    spc_oid: u32,
    hdr_rel_number: u32,
    hdr_spc_oid: u32,
) -> bool {
    has_rel && rel_number == hdr_rel_number && spc_oid == hdr_spc_oid
}

/// Whether a missing base part during packed DV validation indicates index corruption
/// (`check_base_dir` in `src/col/f2/derived/check.c`).
#[must_use]
pub const fn missing_base_part_is_corrupt(
    base_manifest_version: u64,
    synced_base_manifest_version: u64,
) -> bool {
    base_manifest_version <= synced_base_manifest_version
}

/// Computed granule/row extent for `sift_preagg_packed_dv` verification (`check.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DvCheckExtent {
    pub ngranules: u32,
    pub nrows: u64,
    pub base_ng: u32,
}

#[derive(Debug)]
pub struct PlanDvCheckExtentArgs {
    pub batch_dv: bool,
    pub has_delvec_sec: bool,
    pub dv_base_matches: bool,
    pub part_ngranules: u32,
    pub part_nrows: u64,
    pub rec_span: u32,
    pub rest_granules: u32,
    pub rest_rows: u64,
    pub full_source_granules: u32,
}
/// Computes `(ngranules, nrows, base_ng)` for a packed or batch-DV preagg part
/// (`check_storage` in `src/col/f2/derived/check.c`).
#[must_use]
pub const fn plan_dv_check_extent(
    PlanDvCheckExtentArgs {
        batch_dv,
        has_delvec_sec,
        dv_base_matches,
        part_ngranules,
        part_nrows,
        rec_span,
        rest_granules,
        rest_rows,
        full_source_granules,
    }: PlanDvCheckExtentArgs,
) -> DvCheckExtent {
    if !batch_dv {
        let ng = rec_span.saturating_add(rest_granules);
        DvCheckExtent {
            ngranules: ng,
            nrows: part_nrows.saturating_add(rest_rows),
            base_ng: ng,
        }
    } else if has_delvec_sec && dv_base_matches {
        DvCheckExtent {
            ngranules: part_ngranules,
            nrows: part_nrows,
            base_ng: full_source_granules,
        }
    } else {
        DvCheckExtent {
            ngranules: part_ngranules,
            nrows: part_nrows,
            base_ng: part_ngranules,
        }
    }
}
