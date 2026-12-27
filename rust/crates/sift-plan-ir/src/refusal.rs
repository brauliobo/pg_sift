//! Refusal registry (all 25 slugs from `src/agg/planning.h`), priority-ranked
//! refusal tracking, and `EXPLAIN (SIFT)` report rendering.

use std::fmt::Write as _;

/// All 25 refusal slugs matching `SIFT_AGG_REFUSALS` in `src/agg/planning.h`.
#[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
pub enum RefusalSlug {
    Other,
    NoSource,
    Where,
    Aggregate,
    Key,
    Jsonb,
    JsonOrder,
    Format,
    Scope,
    TopnShape,
    Cost,
    Join,
    TwoArms,
    WindowFirst,
    Predicate,
    Unlinked,
    Detached,
    Stale,
    Serializable,
    TrackingUnsealed,
    Snapshot,
    Staged,
    DerivedShape,
    NoMatchingCube,
    GroupMemory,
}

/// Metadata row for a [`RefusalSlug`].
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub struct RefusalMeta {
    pub slug: &'static str,
    pub sentence: &'static str,
    pub is_limit: bool,
    pub by_design: bool,
    pub action: &'static str,
}

const fn refusal_meta(
    slug: &'static str,
    sentence: &'static str,
    by_design: bool,
    action: &'static str,
) -> RefusalMeta {
    RefusalMeta {
        slug,
        sentence,
        is_limit: false,
        by_design,
        action,
    }
}

const REFUSAL_META: [RefusalMeta; 25] = [
    refusal_meta(
        "other",
        "the shape is not one the aggregate pushdown proves, and no more specific reason is recorded",
        false,
        "Try a simpler form of the statement (one table, a plain GROUP BY) to find the part that is refused, and report the statement if it should be accepted.",
    ),
    refusal_meta(
        "no_source",
        "no sift_col index or sift_table covers the table",
        true,
        "Create a columnar index: CREATE INDEX ON <table> USING sift_col (<filter_and_group_cols>);",
    ),
    refusal_meta(
        "where",
        "a condition of the WHERE or ON clause is not one the scan can test",
        false,
        "Test a column of the index with a comparison, IN, BETWEEN, LIKE or IS NULL, or add the column or expression the condition reads to the sift_col index.",
    ),
    refusal_meta(
        "aggregate",
        "an aggregate, or its FILTER, DISTINCT or ORDER BY, is not one the scan computes",
        false,
        "Use aggregates supported by SiftAgg (see docs/AGG.md) without the unsupported clause, or compute the remaining aggregates in an outer query.",
    ),
    refusal_meta(
        "key",
        "a GROUP BY key, a grouping set or an output of the statement is not one the scan computes",
        false,
        "Group by columns of the index or expressions of them (date_trunc, date_bin, arithmetic), and compute the other outputs in an outer query.",
    ),
    refusal_meta(
        "jsonb",
        "the statement reads both the JSON type and the value of a key, and the leaf of the key cannot hold the values of the other types its type test leaves out",
        false,
        "Test the type in the WHERE clause (jsonb_typeof(doc -> 'k') = 'number'), whose scan keys drop the other rows before the value is read.",
    ),
    refusal_meta(
        "json_order",
        "a cast of a JSON value that can raise would run for a row the normal plan tests first and drops",
        false,
        "Guard the cast with a type test of the same key (jsonb_typeof(doc -> 'k') = 'number'), or declare the path with the type it is cast to.",
    ),
    refusal_meta(
        "format",
        "the format of the index or sift_table lacks a capability the statement needs",
        false,
        "Rebuild the index or sift_table in the current format (REINDEX, VACUUM FULL), or compute the part the detail names in an outer query.",
    ),
    refusal_meta(
        "scope",
        "a join to the scope relation of a scope index is not one the scope read proves equal to the join: the join runs as written",
        false,
        "Join the scope relation by its declared member column to the declared column of the table, bind its scope key with an equality or an IN list of constants or parameters, and read no other column of it; the detail names what differs.",
    ),
    refusal_meta(
        "topn_shape",
        "the ORDER BY with LIMIT is not over the scanned table's columns with a condition the scan tests",
        false,
        "ORDER BY columns of the scanned table with a WHERE filter the scan tests, followed by LIMIT; compute DISTINCT, set operations and windows that are not aggregates over the whole set in an outer query.",
    ),
    refusal_meta(
        "cost",
        "the normal plan is estimated cheaper than the scan",
        true,
        "None needed, the normal plan is estimated cheaper (compare scan_cost vs normal_cost); run ANALYZE <table> if row estimates are stale.",
    ),
    refusal_meta(
        "join",
        "the statement joins more tables than the scan looks up, or joins them in a way it does not",
        false,
        "Join the fact table to at most 16 small tables, each on equalities of its keys, or aggregate the rest of the join in an outer query.",
    ),
    refusal_meta(
        "two_arms",
        "the arms of the two level aggregate are not UNION ALL branches of aggregates over one scan, each grouped by a unique row id",
        false,
        "Write the arms as UNION ALL branches of aggregates over one scan, each grouped by a unique row id.",
    ),
    refusal_meta(
        "window_first",
        "the first rows of each group, asked with a window function (rn = 1, rn <= N), are not the one window of a sub-select the scan computes",
        false,
        "Ask the first rows of each group with one window (row_number(), rank() or dense_rank() OVER (PARTITION BY .. ORDER BY ..)) in the sub-select, and compute the others in an outer query.",
    ),
    refusal_meta(
        "predicate",
        "the query does not imply the predicate of the derived or base index",
        false,
        "Include the partial index predicate in the query's WHERE clause, or build an index that covers the rows requested.",
    ),
    refusal_meta(
        "unlinked",
        "the derived index has no usable stored parts for its base",
        false,
        "Run sift.maintain on the derived index to populate or refresh it.",
    ),
    refusal_meta(
        "detached",
        "the derived index has no usable columnar base",
        false,
        "Create or identify a covering Format 2 sift_col index, bind it with ALTER INDEX SET (base = ...), and run sift.maintain.",
    ),
    refusal_meta(
        "stale",
        "the stored parts belong to an earlier base or index definition",
        false,
        "Run sift.maintain on the derived index to rebuild its stored parts.",
    ),
    refusal_meta(
        "serializable",
        "the stored summary cannot cover the scan under SERIALIZABLE",
        true,
        "Keep SERIALIZABLE to use the regular plan, or use READ COMMITTED if the query can use that isolation level.",
    ),
    refusal_meta(
        "tracking_unsealed",
        "the base index has no current delete tracking seal",
        true,
        "Enable track_changes on the base index and run sift.maintain on it.",
    ),
    refusal_meta(
        "snapshot",
        "the stored summary is unavailable to this snapshot",
        true,
        "Start a new transaction to use a newer snapshot.",
    ),
    refusal_meta(
        "staged",
        "the stored summary cannot cover this transaction's staged writes",
        true,
        "Commit the writes before reading the stored summary.",
    ),
    refusal_meta(
        "derived_shape",
        "the query does not match the stored order, grouping, measures or lookup keys",
        false,
        "Inspect the index definition and use its ordering, grouping, measures or lookup keys, or build a derived index for the query.",
    ),
    refusal_meta(
        "no_matching_cube",
        "no stored cube covers the requested window or grain",
        true,
        "Add a derived summary matching the query window or grain.",
    ),
    refusal_meta(
        "group_memory",
        "the groups do not fit the memory of a hash aggregate, and the spill of their partial states makes the scan dearer than the normal plan",
        true,
        "None needed, the normal plan spills for less; raise work_mem or hash_mem_multiplier to hold the groups in memory.",
    ),
];

impl RefusalSlug {
    pub const ALL: [Self; 25] = [
        Self::Other,
        Self::NoSource,
        Self::Where,
        Self::Aggregate,
        Self::Key,
        Self::Jsonb,
        Self::JsonOrder,
        Self::Format,
        Self::Scope,
        Self::TopnShape,
        Self::Cost,
        Self::Join,
        Self::TwoArms,
        Self::WindowFirst,
        Self::Predicate,
        Self::Unlinked,
        Self::Detached,
        Self::Stale,
        Self::Serializable,
        Self::TrackingUnsealed,
        Self::Snapshot,
        Self::Staged,
        Self::DerivedShape,
        Self::NoMatchingCube,
        Self::GroupMemory,
    ];

    pub const fn meta(self) -> RefusalMeta {
        REFUSAL_META[self as usize]
    }

    #[inline]
    pub const fn slug(self) -> &'static str {
        self.meta().slug
    }

    pub fn from_slug(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.slug() == s)
    }
}

/// Refusal category (`SiftAggRefusalCat`).
#[derive(Copy, Clone, Default, Eq, PartialEq, Hash, Debug)]
pub enum RefusalCategory {
    #[default]
    Shape,
    EvalOrder,
    Budget,
    ChildUnavail,
}

impl RefusalCategory {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Shape => "shape",
            Self::EvalOrder => "eval_order",
            Self::Budget => "budget",
            Self::ChildUnavail => "child_unavail",
        }
    }
}

/// Per-index candidate metadata (`SiftRefusalCandidate`).
#[derive(Clone, Default, PartialEq, Debug)]
pub struct RefusalCandidate {
    pub index_oid: u32,
    pub am_oid: u32,
    pub index_name: String,
    pub am_name: String,
    pub cube_ordinal: Option<u32>,
    pub coverage: Option<f64>,
    pub linked_ratio: Option<f64>,
}

/// Recorded refusal for a planner arm / candidate (`SiftRefusalNote`).
#[derive(Clone, PartialEq, Debug)]
pub struct RefusalRecord {
    pub arm: String,
    pub slug: RefusalSlug,
    pub category: RefusalCategory,
    pub detail: String,
    pub of_shape: bool,
    pub refused_rows: f64,
    pub scan_cost: Option<f64>,
    pub normal_cost: Option<f64>,
    pub cost_note: Option<String>,
    pub candidate: Option<RefusalCandidate>,
}

impl RefusalRecord {
    pub fn new(arm: impl Into<String>, slug: RefusalSlug, detail: impl Into<String>) -> Self {
        Self {
            arm: arm.into(),
            slug,
            category: match slug {
                RefusalSlug::JsonOrder => RefusalCategory::EvalOrder,
                RefusalSlug::Cost | RefusalSlug::GroupMemory => RefusalCategory::Budget,
                RefusalSlug::Unlinked
                | RefusalSlug::Detached
                | RefusalSlug::Stale
                | RefusalSlug::Snapshot
                | RefusalSlug::Staged
                | RefusalSlug::Serializable
                | RefusalSlug::TrackingUnsealed => RefusalCategory::ChildUnavail,
                _ => RefusalCategory::Shape,
            },
            detail: detail.into(),
            of_shape: false,
            refused_rows: 0.0,
            scan_cost: None,
            normal_cost: None,
            cost_note: None,
            candidate: None,
        }
    }

    pub fn with_rows(mut self, rows: f64) -> Self {
        self.refused_rows = rows;
        self
    }

    pub fn with_shape(mut self, of_shape: bool) -> Self {
        self.of_shape = of_shape;
        self
    }

    pub fn with_costs(mut self, scan: f64, normal: f64) -> Self {
        self.scan_cost = Some(scan);
        self.normal_cost = Some(normal);
        self
    }

    pub fn with_candidate(mut self, cand: RefusalCandidate) -> Self {
        self.candidate = Some(cand);
        self
    }
}

/// Priority-ranked refusal tracker across planner arms and CTE variants.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct RefusalTrace {
    records: Vec<RefusalRecord>,
    used_arms: Vec<String>,
}

impl RefusalTrace {
    pub const fn new() -> Self {
        Self {
            records: Vec::new(),
            used_arms: Vec::new(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.records.is_empty()
    }

    pub fn records(&self) -> &[RefusalRecord] {
        &self.records
    }

    pub fn mark_used(&mut self, arm: impl Into<String>) {
        let arm = arm.into();
        if !self.used_arms.contains(&arm) {
            self.used_arms.push(arm);
        }
    }

    /// Inserts or replaces a refusal for `(arm, candidate.index_oid)`, keeping the
    /// higher-priority reason (larger `refused_rows`, or shape refusal overriding
    /// a generic/cost reason on the same arm).
    pub fn record(&mut self, rec: RefusalRecord) {
        let cand_oid = rec.candidate.as_ref().map(|c| c.index_oid);
        if let Some(existing) = self
            .records
            .iter_mut()
            .find(|r| r.arm == rec.arm && r.candidate.as_ref().map(|c| c.index_oid) == cand_oid)
        {
            let replace = rec.refused_rows > existing.refused_rows
                || (rec.of_shape && existing.of_shape)
                || (existing.slug == RefusalSlug::Other && rec.slug != RefusalSlug::Other);
            if replace {
                *existing = rec;
            }
            return;
        }
        self.records.push(rec);
    }

    /// Reconciles active refusals by filtering out arms that were selected in the final plan.
    pub fn reconcile(&mut self) {
        self.records
            .retain(|r| !self.used_arms.iter().any(|u| u == &r.arm));
    }

    /// Builds a structured `EXPLAIN (SIFT)` report sorted by `refused_rows` descending.
    pub fn to_explain_report(&self) -> ExplainSiftReport {
        let mut notes: Vec<RefusalRecord> = self
            .records
            .iter()
            .filter(|r| !self.used_arms.iter().any(|u| u == &r.arm))
            .cloned()
            .collect();
        notes.sort_by(|a, b| {
            b.refused_rows
                .total_cmp(&a.refused_rows)
                .then_with(|| a.arm.cmp(&b.arm))
                .then_with(|| a.slug.cmp(&b.slug))
        });
        ExplainSiftReport {
            used_arms: self.used_arms.clone(),
            notes,
        }
    }
}

/// Structured output for `EXPLAIN (SIFT)` and `sift.explain_why`.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct ExplainSiftReport {
    pub used_arms: Vec<String>,
    pub notes: Vec<RefusalRecord>,
}

impl ExplainSiftReport {
    /// Renders human-readable `EXPLAIN (SIFT)` text lines.
    pub fn render_text(&self) -> String {
        let mut out = String::new();
        if !self.used_arms.is_empty() {
            let _ = writeln!(out, "Sift Used: {}", self.used_arms.join(", "));
        }
        for n in &self.notes {
            let meta = n.slug.meta();
            let _ = write!(
                out,
                "Sift Refusal [{}]: {} ({}) - {}",
                n.arm,
                meta.slug,
                n.category.as_str(),
                meta.sentence
            );
            if !n.detail.is_empty() {
                let _ = write!(out, " [{}]", n.detail);
            }
            if let (Some(sc), Some(nc)) = (n.scan_cost, n.normal_cost) {
                let _ = write!(out, " (scan_cost={sc:.2}, normal_cost={nc:.2})");
            }
            if let Some(cand) = &n.candidate
                && !cand.index_name.is_empty()
            {
                let _ = write!(out, " candidate={}", cand.index_name);
            }
            out.push('\n');
        }
        out
    }
}
