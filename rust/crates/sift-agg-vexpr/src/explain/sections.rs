//! Section builders for `sift_agg_explain` (`sift-agg-vexpr::explain`).

use core::fmt::Write as _;

use super::{
    AMEM_COUNT, CACHE_CLS_COUNT, ExplainFlags, ExplainOp, ExplainStats, emit_vet_structured,
    format_size_text, format_vet_text, pct_of,
};

const MEM_COMP_KEYS: [&str; AMEM_COUNT] = [
    "Groups Peak",
    "Distinct Peak",
    "Dimensions Peak",
    "Decode Peak",
    "Expr Cache Peak",
    "Spill Staging Peak",
];

const MEM_COMP_LABELS: [&str; AMEM_COUNT] =
    ["groups", "distinct", "dims", "decode", "expr", "spill"];

const CACHE_CLS_NAMES: [&str; CACHE_CLS_COUNT] = ["Plan", "Pin", "Zone", "Dict"];
const CACHE_HIT_PROPS: [&str; CACHE_CLS_COUNT] =
    ["Plan Hits", "Pin Hits", "Zone Hits", "Dict Hits"];
const CACHE_MISS_PROPS: [&str; CACHE_CLS_COUNT] =
    ["Plan Misses", "Pin Misses", "Zone Misses", "Dict Misses"];

struct LineBuilder<'a> {
    flags: ExplainFlags,
    label: &'static str,
    buf: String,
    ops: &'a mut Vec<ExplainOp>,
}

impl<'a> LineBuilder<'a> {
    fn begin(ops: &'a mut Vec<ExplainOp>, flags: ExplainFlags, label: &'static str) -> Self {
        if !flags.is_text {
            ops.push(ExplainOp::OpenGroup {
                label: label.to_owned(),
                labeled: true,
            });
        }
        Self {
            flags,
            label,
            buf: String::new(),
            ops,
        }
    }

    fn push_item(&mut self, item: &str) {
        if !self.buf.is_empty() {
            self.buf.push_str(", ");
        }
        self.buf.push_str(item);
    }

    fn int(&mut self, prop: &str, key: &str, v: i64, keep: bool) {
        if !self.flags.is_text {
            self.ops.push(ExplainOp::PropInt {
                prop: prop.to_owned(),
                unit: None,
                val: v,
            });
        } else if v != 0 || keep || self.flags.verbose {
            self.push_item(&format!("{v} {key}"));
        }
    }

    fn pct(&mut self, prop: &str, key: &str, pct: f64) {
        if !self.flags.is_text {
            self.ops.push(ExplainOp::PropFloat {
                prop: prop.to_owned(),
                unit: Some("%".to_owned()),
                val: pct,
                ndigits: 1,
            });
        } else {
            self.push_item(&format!("{pct:.1}% {key}"));
        }
    }

    fn text(&mut self, prop: &str, key: &str, v: &str) {
        if !self.flags.is_text {
            self.ops.push(ExplainOp::PropText {
                prop: prop.to_owned(),
                val: v.to_owned(),
            });
        } else {
            self.push_item(&format!("{key}: {v}"));
        }
    }

    fn bytes(&mut self, prop: &str, key: &str, bytes: i64, keep: bool) {
        if !self.flags.is_text {
            self.ops.push(ExplainOp::PropInt {
                prop: prop.to_owned(),
                unit: Some("bytes".to_owned()),
                val: bytes,
            });
            return;
        }
        if bytes == 0 && !keep && !self.flags.verbose {
            return;
        }
        let sz = format_size_text(bytes);
        self.push_item(&format!("{sz} {key}"));
    }

    fn uint_prop(&mut self, prop: &str, unit: Option<&str>, val: u64) {
        self.ops.push(ExplainOp::PropUInt {
            prop: prop.to_owned(),
            unit: unit.map(str::to_owned),
            val,
        });
    }

    fn int_prop(&mut self, prop: &str, val: i64) {
        self.ops.push(ExplainOp::PropInt {
            prop: prop.to_owned(),
            unit: None,
            val,
        });
    }

    fn with(
        ops: &'a mut Vec<ExplainOp>,
        flags: ExplainFlags,
        label: &'static str,
        f: impl FnOnce(&mut Self),
    ) {
        let mut l = Self::begin(ops, flags, label);
        f(&mut l);
        l.end();
    }

    fn ints(&mut self, rows: &[(&str, &str, u64, bool)]) {
        for &(prop, key, val, keep) in rows {
            self.int(prop, key, val as i64, keep);
        }
    }

    fn end(self) {
        if !self.flags.is_text {
            self.ops.push(ExplainOp::CloseGroup {
                label: self.label.to_owned(),
                labeled: true,
            });
        } else if !self.buf.is_empty() {
            self.ops.push(ExplainOp::PropText {
                prop: self.label.to_owned(),
                val: self.buf,
            });
        }
    }
}

fn emit_int_section(
    ops: &mut Vec<ExplainOp>,
    flags: ExplainFlags,
    label: &'static str,
    rows: &[(&str, &str, i64, bool)],
) {
    LineBuilder::with(ops, flags, label, |l| {
        for &(prop, key, val, keep) in rows {
            l.int(prop, key, val, keep);
        }
    });
}

pub(crate) fn build_storage_and_coverage(
    ops: &mut Vec<ExplainOp>,
    flags: ExplainFlags,
    st: &ExplainStats<'_>,
) {
    if st.parts_scanned + st.parts_pruned_key + st.parts_pruned_time + st.l0_slabs_read > 0 {
        let slab_lbl = if st.l0_slabs_read == 1 {
            "write buffer slab read"
        } else {
            "write buffer slabs read"
        };
        LineBuilder::with(ops, flags, "Storage Parts", |l| {
            l.ints(&[
                ("Scanned", "scanned", st.parts_scanned, true),
                ("Pruned By Key", "pruned by key", st.parts_pruned_key, true),
                (
                    "Pruned By Time",
                    "pruned by time",
                    st.parts_pruned_time,
                    true,
                ),
                ("Write Buffer Slabs Read", slab_lbl, st.l0_slabs_read, false),
            ]);
        });
    }

    if st.cov_direct != 0
        || st.cov_granules != 0
        || st.cov_residual != 0
        || !st.cov_reason.is_empty()
        || st.cov_inserts != 0
        || st.has_planned_preagg
        || st.has_actual_preagg
    {
        LineBuilder::with(ops, flags, "Derived Coverage", |l| {
            if (st.has_planned_preagg || st.has_actual_preagg)
                && (flags.sift_wanted || !flags.is_text)
            {
                l.text(
                    "Planned Source",
                    "planned source",
                    st.planned_preagg_name.unwrap_or("base"),
                );
                l.text(
                    "Actual Source",
                    "actual source",
                    st.actual_preagg_name.unwrap_or("base"),
                );
                if st.actual_preagg_cube_set {
                    l.int("Cube", "cube", i64::from(st.actual_preagg_cube), true);
                }
            }
            l.ints(&[
                ("Direct Granules", "direct granules", st.cov_direct, true),
                ("Corrected Parts", "corrected parts", st.cov_parts, false),
                (
                    "Corrected Granules",
                    "corrected granules",
                    st.cov_granules,
                    false,
                ),
            ]);
            if st.cov_residual > 0 || flags.sift_wanted {
                l.int(
                    "Residual Granules",
                    "residual granules",
                    st.cov_residual as i64,
                    false,
                );
            }
            l.ints(&[
                (
                    "Column Delta Rows",
                    "column delta rows",
                    st.cov_updates,
                    false,
                ),
                (
                    "Unrelated Updates Ignored",
                    "unrelated updates ignored",
                    st.cov_ignored,
                    false,
                ),
                (
                    "Deleted Rows Subtracted",
                    "deleted rows subtracted",
                    st.cov_deletes,
                    false,
                ),
                (
                    "Inserted Rows Scanned",
                    "inserted rows scanned",
                    st.cov_inserts,
                    false,
                ),
                (
                    "Overlay Peak Bytes",
                    "overlay peak bytes",
                    st.cov_peak,
                    false,
                ),
            ]);
            if !st.cov_reason.is_empty() {
                l.text("Fallback Reason", "fallback reason", st.cov_reason);
            }
        });
    }

    if st.global_rollups_used > 0 {
        emit_int_section(
            ops,
            flags,
            "Preaggregate Rollups",
            &[
                (
                    "Global Rollups Used",
                    "global rollups used",
                    st.global_rollups_used as i64,
                    false,
                ),
                (
                    "Unmerged Delta Parts",
                    "unmerged delta parts",
                    st.unmerged_delta_parts as i64,
                    false,
                ),
            ],
        );
    }
}

pub(crate) fn build_granules_and_filters(
    ops: &mut Vec<ExplainOp>,
    flags: ExplainFlags,
    st: &ExplainStats<'_>,
) {
    let grans_considered = st.grans_scanned
        + st.grans_preagg
        + st.grans_pruned_zone
        + st.grans_pruned_bloom
        + st.grans_pruned_skip
        + st.grans_pruned_search
        + st.grans_pruned_dict
        + st.grans_pruned_tid
        + st.grans_pruned_router;

    if grans_considered > 0 {
        let mut l = LineBuilder::begin(ops, flags, "Granules");
        if flags.sift_wanted {
            l.int("Considered", "considered", grans_considered as i64, true);
        }
        l.int("Scanned", "scanned", st.grans_scanned as i64, true);
        if flags.verbose {
            l.int(
                "Folded By Threads",
                "folded by threads",
                st.grans_threaded as i64,
                false,
            );
            l.int(
                "Replayed After Threading",
                "replayed after threading",
                st.grans_replayed as i64,
                false,
            );
        }
        let items: [(&str, &str, u64, bool, bool); 10] = [
            (
                "Pruned By Zone Map",
                "pruned by zone map",
                st.grans_pruned_zone,
                true,
                false,
            ),
            (
                "Pruned By Bloom Filter",
                "pruned by bloom filter",
                st.grans_pruned_bloom,
                false,
                true,
            ),
            (
                "Pruned By Skip Index",
                "pruned by skip index",
                st.grans_pruned_skip,
                true,
                false,
            ),
            (
                "Pruned By Search",
                "pruned by search",
                st.grans_pruned_search,
                false,
                false,
            ),
            (
                "Reread From Heap",
                "reread from heap",
                st.grans_reread,
                false,
                false,
            ),
            (
                "Pruned By Dictionary",
                "pruned by dictionary",
                st.grans_pruned_dict,
                false,
                false,
            ),
            (
                "Pruned By TID Range",
                "pruned by tid range",
                st.grans_pruned_tid,
                false,
                true,
            ),
            (
                "Pruned By Scope Router",
                "pruned by scope router",
                st.grans_pruned_router,
                false,
                true,
            ),
            (
                "Answered From Stored Aggregates",
                "answered from stored aggregates",
                st.grans_preagg,
                false,
                false,
            ),
            (
                "Corrected For Dead Rows",
                "corrected for dead rows",
                st.grans_preagg_delta,
                false,
                false,
            ),
        ];
        for (key, label, val, always, gated) in items {
            if !gated || val > 0 || flags.sift_wanted {
                l.int(key, label, val as i64, always);
            }
        }
        if st.grans_preagg_super + st.grans_preagg_net + st.grans_except_read > 0 {
            l.int(
                "Answered From Stored Groups",
                "answered from stored groups",
                st.grans_preagg_super as i64,
                false,
            );
            l.int(
                "Answered After Subtracting Exceptions",
                "answered after subtracting exceptions",
                st.grans_preagg_net as i64,
                false,
            );
            l.int(
                "Exceptions Read",
                "exceptions read",
                st.grans_except_read as i64,
                false,
            );
        }
        if !flags.is_text {
            l.uint_prop("Pushed Source Filters", None, st.src_filters);
        } else if st.src_filters > 0 {
            l.push_item(&format!("{} pushed source filters", st.src_filters));
        }
        if st.point_rows > 0 && !flags.is_text {
            l.uint_prop("Rows From Point Lookups", None, st.point_rows);
        } else if st.point_rows > 0 {
            l.push_item(&format!("{} rows from point lookups", st.point_rows));
        }
        l.end();
    }

    if st.sip_probes > 0 {
        let mut l = LineBuilder::begin(ops, flags, "Join Key Filter");
        l.bytes("Filter Size", "filter size", st.sip_bytes as i64, true);
        l.pct(
            "Pass Rate",
            "pass rate",
            pct_of(st.sip_passed, st.sip_probes),
        );
        if flags.is_text {
            l.push_item(&format!(
                "{} of {} rows passed",
                st.sip_passed, st.sip_probes
            ));
        } else {
            l.uint_prop("Rows Passed", None, st.sip_passed);
            l.uint_prop("Rows Tested", None, st.sip_probes);
        }
        l.int(
            "Granules Pruned",
            "granules pruned",
            st.sip_grans_pruned as i64,
            true,
        );
        l.end();
    }
}

pub(crate) fn build_work_and_exec(
    ops: &mut Vec<ExplainOp>,
    flags: ExplainFlags,
    st: &ExplainStats<'_>,
    simd: &str,
    workers_launched: i32,
    workers_planned: i32,
) {
    if st.bm25_hits > 0 || st.hybrid_col_grans > 0 {
        LineBuilder::with(ops, flags, "Search and Columnar Work", |l| {
            l.ints(&[
                ("BM25 Matches", "BM25 matches", st.bm25_hits, true),
                (
                    "Columnar Granules",
                    "columnar granules",
                    st.hybrid_col_grans,
                    true,
                ),
            ]);
        });
    }

    let scope = st.scope_l2_hits > 0
        || st.scope_topk_ring_rows > 0
        || st.heap_vet_rows > 0
        || st.log_vet_rows > 0
        || !flags.is_text;
    if scope {
        let l2_lbl = if st.scope_l2_hits == 1 {
            "stored summary hit"
        } else {
            "stored summary hits"
        };
        LineBuilder::with(ops, flags, "Scope Work", |l| {
            l.ints(&[
                ("Stored Summary Hits", l2_lbl, st.scope_l2_hits, true),
                (
                    "Rows From Stored Top-N",
                    "rows from stored Top-N",
                    st.scope_topk_ring_rows,
                    true,
                ),
                (
                    "Top-N Rows Spilled",
                    "Top-N rows spilled",
                    st.scope_topk_spill_rows,
                    true,
                ),
            ]);
            if st.log_vet_rows > 0 {
                l.int(
                    "Rows Checked Against Log",
                    "rows checked against log",
                    st.log_vet_rows as i64,
                    false,
                );
            }
            l.int(
                "Rows Checked Against Heap",
                "rows checked against heap",
                st.heap_vet_rows as i64,
                true,
            );
            if st.heap_vet_rows > 0 && flags.sift_wanted {
                if flags.is_text {
                    l.buf.push_str(" (");
                    l.buf.push_str(&format_vet_text(
                        st.heap_vet_blocks,
                        st.heap_rows_dead,
                        &st.heap_vet_why,
                    ));
                    l.buf.push(')');
                } else {
                    emit_vet_structured(
                        l.ops,
                        st.heap_vet_blocks,
                        st.heap_rows_dead,
                        &st.heap_vet_why,
                    );
                }
            }
        });
    }

    let mut l = LineBuilder::begin(ops, flags, "Execution");
    l.text("SIMD", "SIMD", simd);
    if workers_planned > 0 && !flags.is_text {
        l.int_prop("Workers Launched", i64::from(workers_launched));
        l.int_prop("Workers Planned", i64::from(workers_planned));
    } else if workers_planned > 0 {
        l.push_item(&format!(
            "{workers_launched} of {workers_planned} workers launched"
        ));
    }
    if st.cfilt_grans_total > 0 {
        l.pct(
            "Compressed Filter Hit Rate",
            "compressed filter hit rate",
            pct_of(st.cfilt_grans_hit, st.cfilt_grans_total),
        );
        if flags.verbose && flags.is_text {
            let enc: [(&str, u64); 6] = [
                ("dict", st.cfilt_dict),
                ("rle", st.cfilt_rle),
                ("forbit", st.cfilt_forbit),
                ("delta", st.cfilt_delta),
                ("fsst", st.cfilt_fsst),
                ("alp", st.cfilt_alp),
            ];
            let mut sub = String::new();
            for (k, n) in enc {
                if n > 0 {
                    if !sub.is_empty() {
                        sub.push_str(", ");
                    }
                    let _ = write!(sub, "{k}={n}");
                }
            }
            if !sub.is_empty() {
                l.push_item(&format!("({sub})"));
            }
        } else if flags.verbose {
            let props: [(&str, u64); 6] = [
                ("Compressed Filter Dictionary Granules", st.cfilt_dict),
                ("Compressed Filter RLE Granules", st.cfilt_rle),
                ("Compressed Filter FORBIT Granules", st.cfilt_forbit),
                ("Compressed Filter Delta Granules", st.cfilt_delta),
                ("Compressed Filter FSST Granules", st.cfilt_fsst),
                ("Compressed Filter ALP Granules", st.cfilt_alp),
            ];
            for (prop, val) in props {
                l.uint_prop(prop, None, val);
            }
        }
    }
    l.bytes(
        "Bytes Saved By Deferred Decoding",
        "saved by deferred decoding",
        st.late_mat_saved_bytes as i64,
        false,
    );
    l.ints(&[
        (
            "Deferred Decoding Early Exits",
            "deferred decoding early exits",
            st.late_mat_early_exits,
            false,
        ),
        ("Sparse Decodes", "sparse decodes", st.sparse_decodes, false),
        (
            "Filter Reorders",
            "filter reorders",
            st.adapt_reorders,
            false,
        ),
    ]);
    if flags.verbose
        && let Some(gm) = st.group_mode
    {
        l.text("Grouping Method", "grouping method", gm);
    }
    l.end();

    if st.par_ran
        && let Some(ps) = st.par_strategy
    {
        LineBuilder::with(ops, flags, "Parallel Work", |l| {
            l.text("Strategy", "strategy", ps);
            l.ints(&[
                (
                    "Work Batches Stolen",
                    "work batches stolen",
                    st.par_morsels_stolen,
                    true,
                ),
                (
                    "Hash Partitions",
                    "hash partitions",
                    st.par_radix_parts,
                    st.par_radix_parts > 0 || st.par_escalated,
                ),
                (
                    "Partial Records Merged",
                    "partial records merged",
                    st.par_partial_recs,
                    true,
                ),
            ]);
            l.bytes(
                "Partial Merge Bytes",
                "partial merge size",
                st.par_partial_bytes as i64,
                true,
            );
        });
    }
}

pub(crate) fn build_io_mem_and_tail(
    ops: &mut Vec<ExplainOp>,
    flags: ExplainFlags,
    st: &ExplainStats<'_>,
) {
    let mut l = LineBuilder::begin(ops, flags, "I/O and Memory");
    if flags.is_text {
        let batch_w = if st.aio_batches == 1 {
            "batch"
        } else {
            "batches"
        };
        let block_w = if st.aio_blocks == 1 {
            "block"
        } else {
            "blocks"
        };
        l.push_item(&format!(
            "{} async read {batch_w} ({} {block_w})",
            st.aio_batches, st.aio_blocks
        ));
        l.push_item(&format!(
            "peak {} of {}",
            format_size_text(st.peak_mem_bytes as i64),
            format_size_text(st.budget_mem_bytes as i64)
        ));
        if st.spill_count > 0 || flags.verbose {
            let spill_w = if st.spill_count == 1 {
                "spill"
            } else {
                "spills"
            };
            l.push_item(&format!(
                "{} {spill_w} ({})",
                st.spill_count,
                format_size_text(st.spill_bytes as i64)
            ));
            if st.spill_partitions > 0 {
                let part_w = if st.spill_partitions == 1 {
                    "partition"
                } else {
                    "partitions"
                };
                l.push_item(&format!("{} {part_w}", st.spill_partitions));
            }
        }
    } else {
        if st.window_granules > 0 {
            l.uint_prop("Windowed Granules", None, st.window_granules);
            l.uint_prop("Windowed Parts", None, st.window_parts);
            l.uint_prop("Granule Read Batches", None, st.window_batches);
        }
        l.uint_prop("Async Read Batches", None, st.aio_batches);
        l.uint_prop("Async Read Blocks", None, st.aio_blocks);
        l.uint_prop("Peak Memory", Some("bytes"), st.peak_mem_bytes);
        l.uint_prop("Memory Budget", Some("bytes"), st.budget_mem_bytes);
        l.uint_prop("Spill Count", None, st.spill_count);
        l.uint_prop("Spill Bytes", Some("bytes"), st.spill_bytes);
        if st.spill_partitions > 0 {
            l.uint_prop("Spill Partitions", None, st.spill_partitions);
        }
    }
    l.end();

    let any_comp = st.mem_comp_peak.iter().fold(0u64, |acc, &v| acc | v);
    if any_comp > 0 && (!flags.is_text || flags.verbose || flags.sift_wanted) {
        LineBuilder::with(ops, flags, "Memory Components", |l| {
            for i in 0..AMEM_COUNT {
                if st.mem_comp_peak[i] > 0 {
                    l.bytes(
                        MEM_COMP_KEYS[i],
                        MEM_COMP_LABELS[i],
                        st.mem_comp_peak[i] as i64,
                        true,
                    );
                }
            }
        });
    }

    if flags.sift_wanted || (!flags.is_text && flags.verbose) {
        LineBuilder::with(ops, flags, "Decode Bytes", |l| {
            l.bytes(
                "Compressed Bytes",
                "compressed",
                st.bytes_compressed as i64,
                true,
            );
            l.bytes("Decoded Bytes", "decoded", st.bytes_decoded as i64, true);
        });
    }

    if flags.sift_wanted {
        LineBuilder::with(ops, flags, "Cache Hits", |l| {
            for i in 0..CACHE_CLS_COUNT {
                if !flags.is_text {
                    l.uint_prop(CACHE_HIT_PROPS[i], None, st.cache_hits[i]);
                    l.uint_prop(CACHE_MISS_PROPS[i], None, st.cache_misses[i]);
                } else {
                    l.push_item(&format!(
                        "{}={}/{}",
                        CACHE_CLS_NAMES[i], st.cache_hits[i], st.cache_misses[i]
                    ));
                }
            }
        });
    }

    if let Some(reason) = st.fallback_reason {
        ops.push(ExplainOp::PropText {
            prop: "Execution Fallback".to_owned(),
            val: reason.to_owned(),
        });
    }

    if flags.verbose && st.dict_shared_hits + st.dict_shared_misses > 0 {
        emit_int_section(
            ops,
            flags,
            "Shared Dictionary Cache",
            &[
                ("Hits", "hits", st.dict_shared_hits, true),
                ("Misses", "misses", st.dict_shared_misses, true),
            ],
        );
    }

    if flags.verbose && (st.dict_mat_elems > 0 || st.xtest_elems_tested > 0 || st.dim_probes > 0) {
        emit_int_section(
            ops,
            flags,
            "Unnest Work",
            &[
                (
                    "Dict Materialized Elements",
                    "dict materialized elements",
                    st.dict_mat_elems as i64,
                    false,
                ),
                (
                    "Element Test Elements",
                    "element test elements",
                    st.xtest_elems_tested as i64,
                    false,
                ),
                (
                    "Dimension Probes",
                    "dimension probes",
                    st.dim_probes as i64,
                    false,
                ),
            ],
        );
    }
}
