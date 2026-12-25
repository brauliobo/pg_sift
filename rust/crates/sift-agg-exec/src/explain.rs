//! Structured `EXPLAIN (ANALYZE)` formatting across all `sift-agg-exec` operators
//! (`src/agg/explain*.c`, `src/agg/exec/explain.c`).

use std::fmt::Write as _;

use sift_agg_group::AggGroupStats;

use crate::stats::ScanStats;

/// One structured `EXPLAIN` property `(label, value)`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ExplainProp {
    pub key: String,
    pub value: String,
}

impl ExplainProp {
    pub fn new(key: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            value: value.into(),
        }
    }
}

/// Structured `EXPLAIN` report emitted by any Sift execution operator.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ExplainReport {
    pub node_name: String,
    pub props: Vec<ExplainProp>,
    pub children: Vec<ExplainReport>,
}

impl ExplainReport {
    pub fn new(node_name: impl Into<String>) -> Self {
        Self {
            node_name: node_name.into(),
            props: Vec::new(),
            children: Vec::new(),
        }
    }

    pub fn prop(&mut self, key: impl Into<String>, value: impl Into<String>) -> &mut Self {
        self.props.push(ExplainProp::new(key, value));
        self
    }

    pub fn prop_u64_nonzero(&mut self, key: impl Into<String>, val: u64) -> &mut Self {
        if val > 0 {
            self.props.push(ExplainProp::new(key, val.to_string()));
        }
        self
    }

    pub fn add_scan_stats(&mut self, st: &ScanStats, analyze: bool) -> &mut Self {
        if !analyze {
            return self;
        }
        self.prop("Rows Scanned", st.rows_scanned.to_string());
        self.prop("Rows Emitted", st.rows_emitted.to_string());
        self.prop_u64_nonzero("Groups Emitted", st.groups_emitted);
        self.prop_u64_nonzero("Partitions Pruned", st.partitions_pruned);
        self.prop_u64_nonzero("Granules Scanned", st.grans_scanned);
        self.prop_u64_nonzero("Granules Pruned (Zone)", st.grans_pruned_zone);
        self.prop_u64_nonzero("Granules Pruned (Bloom)", st.grans_pruned_bloom);
        self.prop_u64_nonzero("Heap Vet Rows", st.heap_vet_rows);
        self.prop_u64_nonzero("Heap Dead Rows", st.heap_rows_dead);
        self.prop_u64_nonzero("Spill Count", st.spill_count);
        self.prop_u64_nonzero("Spill Bytes", st.spill_bytes);
        self.prop_u64_nonzero("Dim Probes", st.dim_probes);
        self.prop_u64_nonzero("Dim Cache Hits", st.dim_cache_hits);
        self.prop_u64_nonzero("Dim Cache Misses", st.dim_cache_misses);
        self.prop_u64_nonzero("PG Expr Batches", st.expr_batches_eval);
        self.prop_u64_nonzero("Rescans", st.rescan_count);
        self
    }

    pub fn add_group_stats(&mut self, gs: AggGroupStats) -> &mut Self {
        if gs.used_compact {
            self.prop(
                "Group Table",
                if gs.flushed_compact {
                    "compact -> two-level"
                } else {
                    "compact"
                },
            );
        } else if gs.used_twolevel {
            self.prop("Group Table", "two-level");
        }
        if gs.lock_k_active {
            self.prop("Lock-K", "active");
        }
        if gs.used_single_set_fold {
            self.prop("Grouping Sets", "single-set fold");
        }
        self.prop_u64_nonzero("Spilled Partitions", u64::from(gs.spilled_partitions));
        self.prop_u64_nonzero("Frozen Rows Diverted", gs.frozen_rows_diverted);
        self
    }

    pub fn add_child(&mut self, child: ExplainReport) -> &mut Self {
        self.children.push(child);
        self
    }

    /// Renders the report in PostgreSQL text `EXPLAIN` format.
    pub fn format_text(&self) -> String {
        let mut out = String::new();
        self.fmt_indent(&mut out, 0);
        out
    }

    fn fmt_indent(&self, out: &mut String, depth: usize) {
        let pad = "  ".repeat(depth);
        let _ = writeln!(out, "{pad}{}", self.node_name);
        for p in &self.props {
            let _ = writeln!(out, "{pad}  {}: {}", p.key, p.value);
        }
        for c in &self.children {
            c.fmt_indent(out, depth + 1);
        }
    }
}
