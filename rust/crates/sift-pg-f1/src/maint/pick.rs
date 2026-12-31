use crate::bm25::SiftSegEntry;
use crate::guard::opt_slice;
use crate::maint::MAINT_PART_KB;
use core::cell::RefCell;
use core::ffi::c_int;
use sift_f1_col::maint_pick::{
    SettledCut, SettledState, cheapest_window_start, share_superblock, span_cover, spans_apart,
};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCSbSpanC {
    pub lo: u32,
    pub hi: u32,
}
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SbSpansC {
    pub n: u32,
    pub _pad0: u32,
    pub r: *const SiftCSbSpanC,
    pub by_tid: bool,
    pub _pad1: [u8; 7],
}
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct KeySpanC {
    pub lo: i64,
    pub hi: i64,
}
sift_pg_base::pg_backend_local! {
    static SETTLED: RefCell<SettledState> = RefCell::new(SettledState::new());
}
fn with_settled_state<R>(f: impl FnOnce(&mut SettledState) -> R) -> R {
    SETTLED.with(|cell| f(&mut cell.borrow_mut()))
}
fn current_cut(work_mem_kb: c_int) -> SettledCut {
    use core::sync::atomic::Ordering;
    #[cfg(feature = "testing")]
    let segment_kb = crate::build::SIFT_TEST_COL_SEGMENT_KB.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let segment_kb = 0;
    SettledCut { part_kb: MAINT_PART_KB.load(Ordering::Relaxed), work_mem_kb, segment_kb }
}
pub(crate) unsafe fn sift_rs_maint_segs_settle(
    index_oid: u32,
    work_mem_kb: c_int,
    out: *const SiftSegEntry,
    nout: c_int,
) {
    let cut = current_cut(work_mem_kb);
    let slice = unsafe { opt_slice(out, nout.max(0) as usize) };
    with_settled_state(|st| st.settle(index_oid, cut, slice.iter().map(|e| e.seg_gen)));
}
pub(crate) unsafe fn sift_rs_maint_merge_settled(
    index_oid: u32,
    work_mem_kb: c_int,
    sel: *const SiftSegEntry,
    n: c_int,
) -> bool {
    let cut = current_cut(work_mem_kb);
    let slice = unsafe { opt_slice(sel, n.max(0) as usize) };
    with_settled_state(|st| st.is_settled(index_oid, cut, slice.iter().map(|e| e.seg_gen)))
}
pub(crate) unsafe fn sift_rs_maint_share_superblock(a: *const SbSpansC, b: *const SbSpansC, allowed: c_int) -> bool {
    unsafe {
        if a.is_null() || b.is_null() {
            return false;
        }
        let (ar, br) = (&*a, &*b);
        let (sa, sb) = (opt_slice(ar.r, ar.n as usize), opt_slice(br.r, br.n as usize));
        let va: Vec<(u32, u32)> = sa.iter().map(|s| (s.lo, s.hi)).collect();
        let vb: Vec<(u32, u32)> = sb.iter().map(|s| (s.lo, s.hi)).collect();
        share_superblock(&va, &vb, allowed.max(0) as u64)
    }
}
pub(crate) unsafe fn sift_rs_maint_spans_apart(spans: *const SbSpansC, n: c_int, allowed: c_int) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        if nu < 2 || spans.is_null() {
            return true;
        }
        let ss = crate::guard::opt_slice(spans, nu);
        let mut iv: Vec<(u32, u32, usize)> = Vec::new();
        for (idx, sp) in ss.iter().enumerate() {
            let r = opt_slice(sp.r, sp.n as usize);
            for s in r {
                iv.push((s.lo, s.hi, idx));
            }
        }
        spans_apart(iv, allowed.max(0) as u64)
    }
}
pub(crate) unsafe fn sift_rs_maint_cheapest_window(sel: *mut SiftSegEntry, n: c_int, fan: c_int) -> c_int {
    let nu = n.max(0) as usize;
    let fu = fan.max(1) as usize;
    if nu <= fu || sel.is_null() {
        return n;
    }
    let slice = unsafe { crate::guard::opt_slice_mut(sel, nu) };
    let bytes: Vec<u64> = slice.iter().map(|e| e.bytes).collect();
    let at = cheapest_window_start(&bytes, fu);
    slice.copy_within(at..(at + fu), 0);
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
