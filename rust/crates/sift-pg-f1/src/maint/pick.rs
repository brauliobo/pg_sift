use crate::bm25::SiftSegEntry;
use crate::maint::MAINT_PART_KB;
use core::ffi::c_int;
use sift_f1_col::maint_pick::{
    SettledCut, SettledState, cheapest_window_start, share_superblock, span_cover, spans_apart,
};
use sift_pg_base::backend_cell::StateCell;
pub use sift_pg_col::host::types::SiftCSbSpanC;
#[derive(Debug, Default)]
pub(crate) struct SbSpansC {
    pub ranges: Vec<(u32, u32)>,
    pub by_tid: bool,
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct KeySpanC {
    pub lo: i64,
    pub hi: i64,
}
sift_pg_base::pg_backend_local! {
    static SETTLED: StateCell<SettledState> = StateCell::new(SettledState::new());
}
fn current_cut(work_mem_kb: c_int) -> SettledCut {
    use core::sync::atomic::Ordering;
    #[cfg(feature = "testing")]
    let segment_kb = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let segment_kb = 0;
    SettledCut { part_kb: MAINT_PART_KB.load(Ordering::Relaxed), work_mem_kb, segment_kb }
}
pub(crate) fn sift_rs_maint_segs_settle(index_oid: u32, work_mem_kb: c_int, out: &[SiftSegEntry]) {
    let cut = current_cut(work_mem_kb);
    SETTLED.with_data(|st| st.settle(index_oid, cut, out.iter().map(|e| e.seg_gen)));
}
pub(crate) fn sift_rs_maint_merge_settled(index_oid: u32, work_mem_kb: c_int, sel: &[SiftSegEntry]) -> bool {
    let cut = current_cut(work_mem_kb);
    SETTLED.with_data(|st| st.is_settled(index_oid, cut, sel.iter().map(|e| e.seg_gen)))
}
pub(crate) fn sift_rs_maint_share_superblock(a: &SbSpansC, b: &SbSpansC, allowed: c_int) -> bool {
    share_superblock(&a.ranges, &b.ranges, allowed.max(0) as u64)
}
pub(crate) fn sift_rs_maint_spans_apart(spans: &[SbSpansC], allowed: c_int) -> bool {
    let iv = spans.iter().enumerate().flat_map(|(i, sp)| sp.ranges.iter().map(move |&(lo, hi)| (lo, hi, i))).collect();
    spans.len() < 2 || spans_apart(iv, allowed.max(0) as u64)
}
pub(crate) fn sift_rs_maint_cheapest_window(sel: &mut [SiftSegEntry], fan: c_int) -> c_int {
    let fu = fan.max(1) as usize;
    if sel.len() <= fu {
        return sel.len() as c_int;
    }
    let bytes: Vec<u64> = sel.iter().map(|e| e.bytes).collect();
    let at = cheapest_window_start(&bytes, fu);
    sel.copy_within(at..(at + fu), 0);
    fu as i32
}
pub(crate) fn sift_rs_maint_span_cover(sp: &mut [KeySpanC], nspan: u64) -> f64 {
    if nspan == 0 || sp.is_empty() {
        return 0.0;
    }
    let slice = sp;
    let mut pairs: Vec<(i64, i64)> = slice.iter().map(|s| (s.lo, s.hi)).collect();
    let cover = span_cover(&mut pairs);
    for (dst, (lo, hi)) in slice.iter_mut().zip(pairs) {
        dst.lo = lo;
        dst.hi = hi;
    }
    cover
}
