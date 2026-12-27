//! Safe Rust test-only memory-tracker telemetry (`src/core/memtrack_test.c`):
//! highwater marks, per-kind context aggregation, stride-doubling 256-sample trace
//! reservoir, and budget assertion limits.

pub(crate) const ASSERT_PCT: u64 = 115;
pub(crate) const MEM_TOP: usize = 4;
pub(crate) const MEM_KINDS: usize = 64;
pub(crate) const TRACE_SAMPLES: usize = 256;
pub(crate) const TRACE_KINDS: usize = 12;
const MB: u64 = 1024 * 1024;

const SCOPE_FIXED: &[(&str, u64)] = &[
    ("agg_group", 16 * MB),
    ("agg_group_nospill", 16 * MB),
    ("bm25_build", 16 * MB),
    ("bm25_merge", 8 * MB),
    ("bm25_promote", 8 * MB),
    ("bm25_search", 32 * MB),
    ("bm25_verify", 8 * MB),
    ("col_build", 16 * MB),
    ("col_build_open", 4 * MB),
    ("col_build_spool", 4 * MB),
    ("col_key_cut_layout", 64 * MB),
    ("col_merge_inputs", 8 * MB),
    ("col_merge_window", 24 * MB),
    ("col_scope_refill", 128 * MB),
    ("col_tomb_log", 8 * MB),
    ("col_verify", 64 * MB),
    ("col_writer_order", 16 * MB),
    ("col_writer_spool", 16 * MB),
    ("index_vacuum", 16 * MB),
];

/// Whether `scope` grows by doubling arrays (allows 200% headroom in test assertions).
#[inline]
pub(crate) fn scope_doubles(name: &str) -> bool {
    name == "agg_group" || name == "agg_group_nospill"
}

/// Fixed per-scope overhead bytes added to test budget assertions.
#[inline]
pub(crate) fn scope_fixed_bytes(name: &str) -> u64 {
    SCOPE_FIXED
        .iter()
        .find_map(|&(n, b)| (n == name).then_some(b))
        .unwrap_or(0)
}

/// Computes the test-build assertion ceiling for `scope`.
#[inline]
pub fn assert_limit_bytes(name: &str, budget: u64, scale: f64) -> u64 {
    let pct = if scope_doubles(name) {
        200.0
    } else {
        ASSERT_PCT as f64
    };
    (((budget as f64) / 100.0 * pct + (scope_fixed_bytes(name) as f64)) * scale) as u64
}

#[derive(Clone, Debug, Default)]
pub struct KindEntry {
    pub name: String,
    pub bytes: u64,
    pub count: i64,
}

#[derive(Clone, Debug, Default)]
pub struct MemKinds {
    pub entries: Vec<KindEntry>,
}

impl MemKinds {
    pub fn add(&mut self, name: &str, bytes: u64) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.name == name) {
            e.bytes = e.bytes.saturating_add(bytes);
            e.count += 1;
            return;
        }
        if self.entries.len() < MEM_KINDS {
            self.entries.push(KindEntry {
                name: name.to_owned(),
                bytes,
                count: 1,
            });
        }
    }

    pub fn format_top(&self) -> String {
        use core::fmt::Write;
        let mut sorted: Vec<&KindEntry> = self.entries.iter().filter(|e| e.count > 0).collect();
        sift_host::sort::sort_by_key(&mut sorted[..], |e| core::cmp::Reverse(e.bytes));
        let mut out = String::new();
        for (i, e) in sorted.into_iter().take(MEM_TOP).enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            let _ = write!(out, "\"{}\" {} in {}", e.name, e.bytes, e.count);
        }
        out
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemSample {
    pub seq: u64,
    pub total: u64,
    pub kinds: Vec<(String, u64)>,
}

#[derive(Clone, Debug)]
pub struct MemTrace {
    pub seen: u64,
    pub stride: u64,
    pub samples: Vec<MemSample>,
}

impl Default for MemTrace {
    fn default() -> Self {
        Self {
            seen: 0,
            stride: 1,
            samples: Vec::new(),
        }
    }
}

impl MemTrace {
    pub fn record(&mut self, kinds: &MemKinds) {
        let seq = self.seen;
        self.seen += 1;
        if !seq.is_multiple_of(self.stride) {
            return;
        }
        if self.samples.len() == TRACE_SAMPLES {
            let mut next = Vec::with_capacity(TRACE_SAMPLES / 2);
            for i in 0..(TRACE_SAMPLES / 2) {
                next.push(self.samples[2 * i].clone());
            }
            self.samples = next;
            self.stride *= 2;
            if !seq.is_multiple_of(self.stride) {
                return;
            }
        }
        let total: u64 = kinds.entries.iter().map(|e| e.bytes).sum();
        let mut top: Vec<&KindEntry> = kinds.entries.iter().filter(|e| e.count > 0).collect();
        sift_host::sort::sort_by_key(&mut top[..], |e| core::cmp::Reverse(e.bytes));
        let kept = top
            .into_iter()
            .take(TRACE_KINDS)
            .map(|e| (e.name.clone(), e.bytes))
            .collect();
        self.samples.push(MemSample {
            seq,
            total,
            kinds: kept,
        });
    }

    pub fn reset(&mut self) {
        self.seen = 0;
        self.stride = 1;
        self.samples.clear();
    }
}

#[derive(Clone, Debug, Default)]
pub struct MemMark {
    pub name: String,
    pub peak: u64,
    pub tree_peak: u64,
    pub tree_kinds: Option<MemKinds>,
    pub trace: Option<MemTrace>,
    pub budget: u64,
    pub begins: u64,
    pub checks: u64,
    pub parent: Option<String>,
}

/// Process-local test memory-tracker telemetry registry.
#[derive(Debug, Default)]
pub struct MemTelemetry {
    pub marks: Vec<MemMark>,
}

impl MemTelemetry {
    pub(crate) fn mark_idx(&mut self, name: &str) -> usize {
        if let Some(pos) = self.marks.iter().position(|m| m.name == name) {
            return pos;
        }
        self.marks.push(MemMark {
            name: name.to_owned(),
            ..MemMark::default()
        });
        self.marks.len() - 1
    }

    pub fn record_begin(&mut self, name: &str, budget: u64, parent: Option<&str>) {
        let idx = self.mark_idx(name);
        let m = &mut self.marks[idx];
        m.begins += 1;
        m.budget = budget;
        m.parent = parent.map(str::to_owned);
    }

    pub fn record_note(
        &mut self,
        name: &str,
        used: u64,
        budget: u64,
        kinds_snap: Option<&MemKinds>,
        record_tree: bool,
        record_trace: bool,
    ) {
        let idx = self.mark_idx(name);
        let m = &mut self.marks[idx];
        m.checks += 1;
        if used >= m.peak {
            m.peak = used;
            m.budget = budget;
        }
        if record_tree && used > m.tree_peak {
            m.tree_peak = used;
            if let Some(k) = kinds_snap {
                m.tree_kinds = Some(k.clone());
            }
        }
        if record_trace && let Some(k) = kinds_snap {
            m.trace.get_or_insert_with(MemTrace::default).record(k);
        }
    }

    pub fn record_census(
        &mut self,
        name: &str,
        tree_used: u64,
        kinds_snap: &MemKinds,
        record_tree: bool,
        record_trace: bool,
    ) {
        let idx = self.mark_idx(name);
        let m = &mut self.marks[idx];
        if record_tree && tree_used > m.tree_peak {
            m.tree_peak = tree_used;
            m.tree_kinds = Some(kinds_snap.clone());
        }
        if record_trace {
            m.trace
                .get_or_insert_with(MemTrace::default)
                .record(kinds_snap);
        }
    }

    pub fn reset_counters(&mut self) {
        for m in &mut self.marks {
            m.peak = 0;
            m.tree_peak = 0;
            m.begins = 0;
            m.checks = 0;
            if let Some(tr) = &mut m.trace {
                tr.reset();
            }
        }
    }
}

/// Async-signal-safe, zero-allocation parser for `RssAnon:` in `/proc/self/status`.
pub fn parse_rss_anon_kb(buf: &[u8]) -> i64 {
    const NEEDLE: &[u8] = b"RssAnon:";
    let Some(pos) = buf.windows(NEEDLE.len()).position(|w| w == NEEDLE) else {
        return 0;
    };
    let mut i = pos + NEEDLE.len();
    while i < buf.len() && (buf[i] == b' ' || buf[i] == b'\t') {
        i += 1;
    }
    let mut kb = 0i64;
    while i < buf.len() && buf[i].is_ascii_digit() {
        kb = kb.wrapping_mul(10).wrapping_add(i64::from(buf[i] - b'0'));
        i += 1;
    }
    kb
}

/// Classifies `sift._test_leak(kind, rel)` kind string into a stable opcode (`0` = unknown).
pub fn classify_leak_kind(kind: &str) -> i32 {
    match kind {
        "buffer" => 1,
        "relcache" => 2,
        "tupledesc" => 3,
        "snapshot" => 4,
        "lock" => 5,
        "temp" => 6,
        "dsm" => 7,
        "shared" => 8,
        "context" => 9,
        "palloc" => 10,
        "malloc" => 11,
        _ => 0,
    }
}
