use crate::bm25::SiftSegEntry;
use crate::maint::maint_part_kb;
use core::cell::RefCell;
use core::ffi::c_int;
use sift_f1_col::maint::DvMove;
use sift_f1_col::maint_pick::{
    SettledCut, SettledState, cheapest_window_start, dv_rekey_lookup, relocated_moves_from_recut,
    share_superblock, span_cover, spans_apart,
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
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDvMoveC {
    pub seg_gen: u64,
    pub unit: u32,
    pub nunits: u32,
    pub gen2: u64,
    pub unit2: u32,
    pub _pad: u32,
}
thread_local! {
    static SETTLED: RefCell<SettledState> = RefCell::new(SettledState::new());
}
fn with_settled_state<R>(f: impl FnOnce(&mut SettledState) -> R) -> R {
    SETTLED.with(|cell| f(&mut cell.borrow_mut()))
}
fn current_cut(work_mem_kb: c_int) -> SettledCut {
    use core::sync::atomic::Ordering;
    #[cfg(feature = "testing")]
    let segment_kb = crate::build::sift_test_col_segment_kb.load(Ordering::Relaxed);
    #[cfg(not(feature = "testing"))]
    let segment_kb = 0;
    SettledCut {
        part_kb: maint_part_kb.load(Ordering::Relaxed),
        work_mem_kb,
        segment_kb,
    }
}
pub(crate) unsafe extern "C" fn sift_rs_maint_segs_settle(
    index_oid: u32,
    work_mem_kb: c_int,
    out: *const SiftSegEntry,
    nout: c_int,
) {
    let cut = current_cut(work_mem_kb);
    let slice = unsafe { crate::guard::opt_slice(out, nout.max(0) as usize) };
    with_settled_state(|st| st.settle(index_oid, cut, slice.iter().map(|e| e.seg_gen)));
}
pub(crate) unsafe extern "C" fn sift_rs_maint_merge_settled(
    index_oid: u32,
    work_mem_kb: c_int,
    sel: *const SiftSegEntry,
    n: c_int,
) -> bool {
    let cut = current_cut(work_mem_kb);
    let slice = unsafe { crate::guard::opt_slice(sel, n.max(0) as usize) };
    with_settled_state(|st| st.is_settled(index_oid, cut, slice.iter().map(|e| e.seg_gen)))
}
pub(crate) unsafe extern "C" fn sift_rs_maint_share_superblock(
    a: *const SbSpansC,
    b: *const SbSpansC,
    allowed: c_int,
) -> bool {
    unsafe {
        if a.is_null() || b.is_null() {
            return false;
        }
        let (ar, br) = (&*a, &*b);
        let (sa, sb) = (
            crate::guard::opt_slice(ar.r, ar.n as usize),
            crate::guard::opt_slice(br.r, br.n as usize),
        );
        let va: Vec<(u32, u32)> = sa.iter().map(|s| (s.lo, s.hi)).collect();
        let vb: Vec<(u32, u32)> = sb.iter().map(|s| (s.lo, s.hi)).collect();
        share_superblock(&va, &vb, allowed.max(0) as u64)
    }
}
pub(crate) unsafe extern "C" fn sift_rs_maint_spans_apart(
    spans: *const SbSpansC,
    n: c_int,
    allowed: c_int,
) -> bool {
    unsafe {
        let nu = n.max(0) as usize;
        if nu < 2 || spans.is_null() {
            return true;
        }
        let ss = core::slice::from_raw_parts(spans, nu);
        let mut iv: Vec<(u32, u32, usize)> = Vec::new();
        for (idx, sp) in ss.iter().enumerate() {
            let r = crate::guard::opt_slice(sp.r, sp.n as usize);
            for s in r {
                iv.push((s.lo, s.hi, idx));
            }
        }
        spans_apart(iv, allowed.max(0) as u64)
    }
}
pub(crate) unsafe extern "C" fn sift_rs_maint_cheapest_window(
    sel: *mut SiftSegEntry,
    n: c_int,
    fan: c_int,
) -> c_int {
    let nu = n.max(0) as usize;
    let fu = fan.max(1) as usize;
    if nu <= fu || sel.is_null() {
        return n;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(sel, nu) };
    let bytes: Vec<u64> = slice.iter().map(|e| e.bytes).collect();
    let at = cheapest_window_start(&bytes, fu);
    slice.copy_within(at..(at + fu), 0);
    fu as c_int
}
pub(crate) unsafe extern "C" fn sift_rs_maint_span_cover(sp: *mut KeySpanC, nspan: u64) -> f64 {
    if nspan == 0 || sp.is_null() {
        return 0.0;
    }
    let slice = unsafe { core::slice::from_raw_parts_mut(sp, nspan as usize) };
    let mut pairs: Vec<(i64, i64)> = slice.iter().map(|s| (s.lo, s.hi)).collect();
    let cover = span_cover(&mut pairs);
    for (dst, (lo, hi)) in slice.iter_mut().zip(pairs) {
        dst.lo = lo;
        dst.hi = hi;
    }
    cover
}
impl From<&SiftDvMoveC> for DvMove {
    fn from(m: &SiftDvMoveC) -> Self {
        Self {
            gen_old: m.seg_gen,
            unit_old: m.unit,
            nunits: m.nunits,
            gen_new: m.gen2,
            unit_new: m.unit2,
        }
    }
}
pub(crate) unsafe fn sift_rs_dv_rekey_target(
    moves: *const SiftDvMoveC,
    nmoves: c_int,
    seg_gen: u64,
    unit: u32,
    gen2_out: *mut u64,
    unit2_out: *mut u32,
) -> bool {
    unsafe {
        let ms = crate::guard::opt_slice(moves, nmoves.max(0) as usize);
        if ms.is_empty() || gen2_out.is_null() || unit2_out.is_null() {
            return false;
        }
        let dm: Vec<DvMove> = ms.iter().map(DvMove::from).collect();
        let Some((gen2, unit2)) = dv_rekey_lookup(&dm, seg_gen, unit) else {
            return false;
        };
        *gen2_out = gen2;
        *unit2_out = unit2;
        true
    }
}
pub(crate) unsafe fn sift_rs_maint_relocated_moves(
    seg_gen: u64,
    gen2: u64,
    recut: u64,
    moves_out: *mut SiftDvMoveC,
) -> c_int {
    let moves = relocated_moves_from_recut(seg_gen, gen2, recut);
    if moves_out.is_null() {
        return 0;
    }
    let dst = unsafe { core::slice::from_raw_parts_mut(moves_out, moves.len()) };
    for (out, m) in dst.iter_mut().zip(&moves) {
        *out = SiftDvMoveC {
            seg_gen: m.gen_old,
            unit: m.unit_old,
            nunits: m.nunits,
            gen2: m.gen_new,
            unit2: m.unit_new,
            _pad: 0,
        };
    }
    moves.len() as c_int
}
