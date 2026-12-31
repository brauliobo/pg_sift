use sift_pg_agg_abi::fuse_scope::{CSiftF2TimeWin, CSiftScanSpan, CSiftScanSpans};
use sift_plan_ir::TimeWindow;
use sift_planner::{KeySpan, SIFT_FUSE_MAX_TIME_GAP_FRAC, union_key_spans};

pub fn fuse_union_keys_rs(a: &CSiftScanSpans, b: &CSiftScanSpans) -> Option<CSiftScanSpans> {
    let mut out = CSiftScanSpans::default();
    if a.n == 0 || b.n == 0 {
        return Some(out);
    }
    let spans = |keys: &CSiftScanSpans| {
        keys.span.iter().take(keys.n as usize).map(|s| KeySpan { lo: s.lo, hi: s.hi }).collect::<Vec<_>>()
    };
    let merged = union_key_spans(&spans(a), &spans(b))?;
    out.n = merged.len() as i32;
    for (slot, span) in out.span.get_mut(..merged.len())?.iter_mut().zip(merged) {
        *slot = CSiftScanSpan { lo: span.lo, hi: span.hi };
    }
    Some(out)
}

pub fn fuse_union_time_rs(a: &CSiftF2TimeWin, b: &CSiftF2TimeWin) -> Option<CSiftF2TimeWin> {
    let mut out = CSiftF2TimeWin::default();
    for (i, enabled) in out.use_col.iter_mut().enumerate() {
        if a.use_col[i] && b.use_col[i] {
            let window = |w: &CSiftF2TimeWin| TimeWindow::closed(1, (i + 1) as i16, w.lo[i], w.hi[i]);
            let merged = window(a).union_within_gap(&window(b), SIFT_FUSE_MAX_TIME_GAP_FRAC)?;
            *enabled = true;
            out.lo[i] = merged.lo;
            out.hi[i] = merged.hi;
        }
    }
    Some(out)
}
