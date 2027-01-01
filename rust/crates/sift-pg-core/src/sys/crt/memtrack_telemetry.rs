use crate::guard::opt_slice;
use core::cell::RefCell;
use core::iter;
use sift_col_am::memtrack_telemetry::{MemKinds, MemMark, MemTelemetry, parse_rss_anon_kb};
sift_pg_base::pg_backend_local! {
    static TELEMETRY: RefCell<MemTelemetry> = RefCell::new(MemTelemetry::default());
}
pub fn sift_rs_memt_begin(name: &str, budget: u64, parent: Option<&str>) {
    TELEMETRY.with(|t| t.borrow_mut().record_begin(name, budget, parent));
}
pub fn sift_rs_memt_note(
    name: &str,
    used: u64,
    budget: u64,
    kinds: Option<&MemKinds>,
    record_tree: bool,
    record_trace: bool,
    census_only: bool,
) {
    TELEMETRY.with(|t| {
        let mut tel = t.borrow_mut();
        if census_only {
            if let Some(k) = kinds {
                tel.record_census(name, used, k, record_tree, record_trace);
            }
        } else {
            tel.record_note(name, used, budget, kinds, record_tree, record_trace);
        }
    });
}
pub fn sift_rs_memt_marks() -> Vec<(String, Option<String>, [u64; 4])> {
    let label = |s: &str| String::from_utf8_lossy(&s.as_bytes()[..s.len().min(63)]).into_owned();
    TELEMETRY.with(|t| {
        t.borrow()
            .marks
            .iter()
            .map(|m| (label(&m.name), m.parent.as_deref().map(label), [m.peak, m.budget, m.begins, m.checks]))
            .collect()
    })
}
pub fn sift_rs_memt_reset() {
    TELEMETRY.with(|t| t.borrow_mut().reset_counters());
}
fn mark_rows<T>(rows: impl Fn(&MemMark) -> Vec<T>) -> Vec<T> {
    TELEMETRY.with(|t| t.borrow().marks.iter().flat_map(rows).collect())
}
pub fn sift_rs_memt_dump_trace() -> Vec<(String, u64, String, u64)> {
    mark_rows(|m| {
        let samples = m.trace.iter().flat_map(|tr| &tr.samples);
        let rows = samples.flat_map(|s| {
            let total = (m.name.clone(), s.seq, "(tree)".to_owned(), s.total);
            iter::once(total).chain(s.kinds.iter().map(|(k, b)| (m.name.clone(), s.seq, k.clone(), *b)))
        });
        rows.collect()
    })
}
pub fn sift_rs_memt_dump_kinds() -> Vec<(String, String, i64, u64)> {
    mark_rows(|m| {
        let Some(k) = m.tree_kinds.as_ref().filter(|_| m.tree_peak != 0) else {
            return Vec::new();
        };
        let total = (m.name.clone(), "(tree)".to_owned(), 0, m.tree_peak);
        let kinds = k.entries.iter().map(|e| (m.name.clone(), e.name.clone(), e.count, e.bytes));
        iter::once(total).chain(kinds).collect()
    })
}
pub unsafe extern "C" fn sift_rs_parse_rss_anon_kb(buf: *const u8, len: usize) -> i64 {
    parse_rss_anon_kb(unsafe { opt_slice(buf, len) })
}
