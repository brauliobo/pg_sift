use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{SiftMaxHeapC, SiftScopeNewestC, SiftTopKHeapC, SiftTopKOrderC};
use crate::f2::cube::{pfree, regrow_in, try_regrow_in};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftStatus};
use sift_f2_cube::heap_alg::{
    MaxHeapView, TopKEntry, TopKNewest, TopKOrderView, newest_cmp, topk_depth, topk_encode_wire, topk_excl_mask,
    topk_insert_sift_up, topk_offer_full, topk_truncated, topk_wants,
};
use sift_pg_base::guard::opt_slice;
impl TopKEntry for SiftScopeNewestC {
    #[inline]
    fn as_newest(&self) -> TopKNewest {
        TopKNewest { time: self.time, gidx: self.gidx, row_ord: self.row_ord }
    }
    #[inline]
    fn from_newest(v: TopKNewest) -> Self {
        Self { time: v.time, gidx: v.gidx, row_ord: v.row_ord }
    }
}
#[inline]
unsafe fn order_view(order: Option<&SiftTopKOrderC>) -> Option<TopKOrderView<'_>> {
    let o = order?;
    unsafe {
        if o.nparts == 0 || o.base.is_null() || o.rank.is_null() {
            return None;
        }
        Some(TopKOrderView { base: opt_slice(o.base, o.nparts as usize), rank: opt_slice(o.rank, o.nparts as usize) })
    }
}
impl SiftMaxHeapC {
    pub unsafe fn grow(&mut self, cap: u32) -> Result<(), sift_host::SiftError> {
        if cap <= self.cap {
            return Ok(());
        }
        let bytes = cap as usize * size_of::<u32>();
        let old = self.cap as usize;
        let extra = cap as usize - old;
        unsafe {
            self.ord = try_regrow_in(sift_pg_base::pg::context(ptr::null_mut()), self.ord.cast(), bytes, false)?
                .as_ptr()
                .cast();
            self.pos = try_regrow_in(sift_pg_base::pg::context(ptr::null_mut()), self.pos.cast(), bytes, false)?
                .as_ptr()
                .cast();
            sift_pg_base::zero::zero_slice(self.ord.add(old), extra);
            sift_pg_base::zero::fill_bytes(self.pos.add(old), 0xff, extra);
        }
        self.cap = cap;
        Ok(())
    }

    pub unsafe fn release(&mut self) {
        let heap = core::mem::take(self);
        unsafe {
            pfree(heap.ord);
            pfree(heap.pos);
        }
    }

    unsafe fn update(&mut self, f: impl FnOnce(&mut MaxHeapView<'_>)) {
        let cap = self.cap as usize;
        let size = unsafe { opt_slice(self.size, cap) };
        let ord = unsafe { sift_pg_base::guard::opt_slice_mut(self.ord, cap) };
        let pos = unsafe { sift_pg_base::guard::opt_slice_mut(self.pos, cap) };
        let mut view = MaxHeapView { n: self.n, cmps: self.cmps, size, ord, pos };
        f(&mut view);
        self.n = view.n;
        self.cmps = view.cmps;
    }

    pub unsafe fn set(&mut self, k: u32) {
        unsafe { self.update(|v| v.set(k)) };
    }

    pub unsafe fn remove(&mut self, k: u32) {
        unsafe { self.update(|v| v.remove(k)) };
    }

    pub unsafe fn top(&self) -> u32 {
        if self.n == 0 { u32::MAX } else { unsafe { *self.ord } }
    }
}
pub fn sift_newest_cmp(ar: &SiftScopeNewestC, br: &SiftScopeNewestC) -> i32 {
    newest_cmp(&ar.as_newest(), &br.as_newest())
}
pub unsafe fn sift_rs_f2a_topk_order_add(
    o: &mut SiftTopKOrderC,
    cx: &HostMemCtx,
    base: u32,
    rank: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let or = &mut *o;
        if or.nparts > 0 && opt_slice(or.base, or.nparts as usize)[or.nparts as usize - 1] >= base {
            return Err(crate::err_of(SiftStatus::ErrInvariant, "scope ring: part at granule below the last"));
        }
        if or.nparts == or.cap {
            or.cap = (or.cap * 2).max(16);
            let bytes = (or.cap as usize) * size_of::<u32>();
            or.base = regrow_in(cx.as_ptr(), or.base.cast::<u8>(), bytes).cast::<u32>();
            or.rank = regrow_in(cx.as_ptr(), or.rank.cast::<u8>(), bytes).cast::<u32>();
        }
        let idx = or.nparts as usize;
        or.base.add(idx).write(base);
        or.rank.add(idx).write(rank);
        or.nparts += 1;
    }
    Ok(())
}
pub fn sift_topk_truncated(hr: &SiftTopKHeapC) -> bool {
    topk_truncated(hr.invalid, hr.dropped, hr.depth)
}
pub fn sift_topk_invalidate(hr: &mut SiftTopKHeapC) {
    hr.n = 0;
    hr.dropped = true;
    hr.invalid = true;
    hr.excl_bits = 0;
}
pub unsafe fn sift_topk_wants(hr: &mut SiftTopKHeapC, time: i64) -> bool {
    let root_time = if hr.n > 0 { unsafe { hr.e.as_ref() }.map(|e| e.time) } else { None };
    topk_wants(hr.invalid, hr.n, hr.depth, root_time, &mut hr.dropped, time)
}
pub unsafe fn sift_topk_offer_excl(hr: &mut SiftTopKHeapC, time: i64, gidx: u32, row_ord: u32, excl: bool) {
    unsafe {
        if hr.invalid {
            return;
        }
        let cand = TopKNewest { time, gidx, row_ord };
        let depth = topk_depth(hr.depth);
        let ord = order_view(hr.order.as_ref());
        if hr.n < depth {
            let idx = hr.n as usize;
            hr.n += 1;
            if idx as u32 == hr.cap {
                hr.cap = (hr.cap * 4).max(4).min(depth);
                let bytes = (hr.cap as usize) * size_of::<SiftScopeNewestC>();
                hr.e = crate::cube::common::regrow_in(core::ptr::null_mut(), hr.e.cast::<u8>(), bytes)
                    .cast::<SiftScopeNewestC>();
            }
            let entries = sift_pg_base::guard::opt_slice_mut(hr.e, hr.n as usize);
            topk_insert_sift_up(entries, &mut hr.excl_bits, ord, idx, cand, excl);
        } else {
            hr.dropped = true;
            let entries = sift_pg_base::guard::opt_slice_mut(hr.e, hr.n as usize);
            topk_offer_full(entries, hr.n as usize, &mut hr.excl_bits, ord, cand, excl);
        }
    }
}
pub unsafe fn sift_topk_release(hr: &mut SiftTopKHeapC) {
    unsafe {
        pfree(hr.e);
        hr.e = ptr::null_mut();
        hr.n = 0;
        hr.cap = 0;
        hr.excl_bits = 0;
    }
}
unsafe fn heap_entries(h: &SiftTopKHeapC) -> &[SiftScopeNewestC] {
    unsafe { opt_slice(h.e, h.n as usize) }
}
pub unsafe fn sift_topk_excl_mask(h: &SiftTopKHeapC) -> u64 {
    unsafe { topk_excl_mask(heap_entries(h), h.excl_bits, order_view(h.order.as_ref())) }
}
pub unsafe fn sift_rs_f2a_topk_write(
    h: &SiftTopKHeapC,
    wide: bool,
    out: &mut dyn ScopeOut,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let mut encoded = Vec::new();
    unsafe { topk_encode_wire(heap_entries(h), order_view(h.order.as_ref()), wide, &mut encoded) }
        .map_err(|msg| crate::err_of(SiftStatus::ErrInvariant, msg))?;
    out.append(&encoded)?;
    *n_out = h.n;
    Ok(())
}
