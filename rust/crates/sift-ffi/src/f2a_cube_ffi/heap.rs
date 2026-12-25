//! Thin FFI shim for `src/col/f2/cube/heap.c` delegating heap and Top-K
//! algorithms to `#![forbid(unsafe_code)]` `sift_f2_cube::heap_alg`.

use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_cube::heap_alg::{
    MaxHeapView, TopKEntry, TopKNewest, TopKOrderView, newest_cmp, topk_depth, topk_encode_wire,
    topk_excl_mask, topk_insert_sift_up, topk_offer_full, topk_truncated, topk_wants,
};

use crate::c_host::sift_host_stringinfo_append;
use crate::f2a_cube_ffi::abi::{SiftMaxHeapC, SiftScopeNewestC, SiftTopKHeapC, SiftTopKOrderC};
use crate::f2a_cube_ffi::{palloc, pfree, regrow_in, repalloc_or_alloc, set_err};

impl TopKEntry for SiftScopeNewestC {
    #[inline]
    fn as_newest(&self) -> TopKNewest {
        TopKNewest {
            time: self.time,
            gidx: self.gidx,
            row_ord: self.row_ord,
        }
    }

    #[inline]
    fn from_newest(v: TopKNewest) -> Self {
        Self {
            time: v.time,
            gidx: v.gidx,
            row_ord: v.row_ord,
        }
    }
}

#[inline]
unsafe fn order_view<'a>(order: *const SiftTopKOrderC) -> Option<TopKOrderView<'a>> {
    if order.is_null() {
        return None;
    }
    // SAFETY: `order` is non-null and its `base`/`rank` arrays have `nparts` elements.
    unsafe {
        let o = &*order;
        if o.nparts == 0 || o.base.is_null() || o.rank.is_null() {
            return None;
        }
        Some(TopKOrderView {
            base: slice::from_raw_parts(o.base, o.nparts as usize),
            rank: slice::from_raw_parts(o.rank, o.nparts as usize),
        })
    }
}

/// # Safety
/// `h` must be valid; `size` must point to an array of at least `cap` `usize` values.
pub unsafe extern "C" fn sift_mheap_init(h: *mut SiftMaxHeapC, cap: u32, size: *const usize) {
    if h.is_null() {
        return;
    }
    let c = cap.max(1);
    let bytes = (c as usize) * size_of::<u32>();
    // SAFETY: allocates `ord` and `pos` in `CurrentMemoryContext` and initializes `*h`.
    unsafe {
        let ord = palloc(bytes, false).cast::<u32>();
        let pos = palloc(bytes, false).cast::<u32>();
        if !pos.is_null() {
            ptr::write_bytes(pos.cast::<u8>(), 0xFF, bytes);
        }
        *h = SiftMaxHeapC {
            n: 0,
            cap: c,
            cmps: 0,
            size,
            ord,
            pos,
        };
    }
}

/// # Safety
/// `h` must be initialized; `size` must be valid for `cap` entries.
pub unsafe extern "C" fn sift_mheap_grow(h: *mut SiftMaxHeapC, cap: u32, size: *const usize) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is non-null; grows `ord` and `pos` in `CurrentMemoryContext`.
    unsafe {
        let hr = &mut *h;
        hr.size = size;
        if cap <= hr.cap {
            return;
        }
        let bytes = (cap as usize) * size_of::<u32>();
        hr.ord = repalloc_or_alloc(hr.ord.cast::<c_void>(), bytes).cast::<u32>();
        hr.pos = repalloc_or_alloc(hr.pos.cast::<c_void>(), bytes).cast::<u32>();
        if !hr.pos.is_null() {
            let old = hr.cap as usize;
            let extra = (cap as usize - old) * size_of::<u32>();
            ptr::write_bytes(hr.pos.add(old).cast::<u8>(), 0xFF, extra);
        }
        hr.cap = cap;
    }
}

/// # Safety
/// `h` must be initialized.
pub unsafe extern "C" fn sift_mheap_free(h: *mut SiftMaxHeapC) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is valid and its arrays were allocated in PG `MemoryContext`.
    unsafe {
        pfree((*h).ord.cast::<c_void>());
        pfree((*h).pos.cast::<c_void>());
    }
}

/// # Safety
/// `h` must be initialized and `k < h.cap`.
pub unsafe extern "C" fn sift_mheap_set(h: *mut SiftMaxHeapC, k: u32) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is valid; `size`, `ord`, `pos` span `hr.cap` entries.
    let (hr, size, ord, pos) = unsafe {
        let hr = &mut *h;
        let cap = hr.cap as usize;
        let size = slice::from_raw_parts(hr.size, cap);
        let ord = slice::from_raw_parts_mut(hr.ord, cap);
        let pos = slice::from_raw_parts_mut(hr.pos, cap);
        (hr, size, ord, pos)
    };
    let mut view = MaxHeapView {
        n: hr.n,
        cmps: hr.cmps,
        size,
        ord,
        pos,
    };
    view.set(k);
    hr.n = view.n;
    hr.cmps = view.cmps;
}

/// # Safety
/// `h` must be initialized and `k < h.cap`.
pub unsafe extern "C" fn sift_mheap_remove(h: *mut SiftMaxHeapC, k: u32) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is valid; `size`, `ord`, `pos` span `hr.cap` entries.
    let (hr, size, ord, pos) = unsafe {
        let hr = &mut *h;
        let cap = hr.cap as usize;
        let size = slice::from_raw_parts(hr.size, cap);
        let ord = slice::from_raw_parts_mut(hr.ord, cap);
        let pos = slice::from_raw_parts_mut(hr.pos, cap);
        (hr, size, ord, pos)
    };
    let mut view = MaxHeapView {
        n: hr.n,
        cmps: hr.cmps,
        size,
        ord,
        pos,
    };
    view.remove(k);
    hr.n = view.n;
    hr.cmps = view.cmps;
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_mheap_top(h: *const SiftMaxHeapC) -> u32 {
    if h.is_null() {
        return u32::MAX;
    }
    // SAFETY: `h` is valid; if `n > 0`, `ord[0]` is initialized.
    unsafe { if (*h).n == 0 { u32::MAX } else { *(*h).ord } }
}

/// # Safety
/// `a` and `b` must be valid pointers to `SiftScopeNewestC`.
pub unsafe extern "C" fn sift_newest_cmp(
    a: *const SiftScopeNewestC,
    b: *const SiftScopeNewestC,
) -> i32 {
    // SAFETY: caller passes valid pointers.
    let (ar, br) = unsafe { (&*a, &*b) };
    newest_cmp(&ar.as_newest(), &br.as_newest())
}

/// FFI entrypoint for `sift_topk_order_add` (returns invariant error on out-of-order base).
///
/// # Safety
/// `o` must be valid; `cx` must be null or a valid `MemoryContext`.
pub unsafe extern "C" fn sift_rs_f2a_topk_order_add(
    o: *mut SiftTopKOrderC,
    cx: *mut HostMemCtx,
    base: u32,
    rank: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `o` is valid; `base` and `rank` have `nparts` initialized entries up to `cap`.
    unsafe {
        let or = &mut *o;
        if or.nparts > 0 && *or.base.add(or.nparts as usize - 1) >= base {
            return set_err(
                err,
                SiftStatus::ErrInvariant,
                "scope ring: part at granule below the last",
            );
        }
        if or.nparts == or.cap {
            or.cap = (or.cap * 2).max(16);
            let bytes = (or.cap as usize) * size_of::<u32>();
            or.base = regrow_in(cx, or.base.cast::<c_void>(), bytes).cast::<u32>();
            or.rank = regrow_in(cx, or.rank.cast::<c_void>(), bytes).cast::<u32>();
        }
        let idx = or.nparts as usize;
        *or.base.add(idx) = base;
        *or.rank.add(idx) = rank;
        or.nparts += 1;
    }
    SiftStatus::Ok
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_truncated(h: *const SiftTopKHeapC) -> bool {
    // SAFETY: `h` is valid.
    let hr = unsafe { &*h };
    topk_truncated(hr.invalid, hr.dropped, hr.depth)
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_invalidate(h: *mut SiftTopKHeapC) {
    // SAFETY: `h` is valid.
    let hr = unsafe { &mut *h };
    hr.n = 0;
    hr.dropped = true;
    hr.invalid = true;
    hr.excl_bits = 0;
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_wants(h: *mut SiftTopKHeapC, time: i64) -> bool {
    // SAFETY: `h` is valid; when `n > 0`, `hr.e` points to the root element.
    let (hr, root_time) = unsafe {
        let hr = &mut *h;
        let rt = if hr.n > 0 && !hr.e.is_null() {
            Some((*hr.e).time)
        } else {
            None
        };
        (hr, rt)
    };
    topk_wants(hr.invalid, hr.n, hr.depth, root_time, &mut hr.dropped, time)
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_offer_excl(
    h: *mut SiftTopKHeapC,
    time: i64,
    gidx: u32,
    row_ord: u32,
    excl: bool,
) {
    // SAFETY: `h` is valid.
    let hr = unsafe { &mut *h };
    if hr.invalid {
        return;
    }
    let cand = TopKNewest {
        time,
        gidx,
        row_ord,
    };
    let depth = topk_depth(hr.depth);
    // SAFETY: borrows optional part-order slices for duration of this call.
    let ord = unsafe { order_view(hr.order) };
    if hr.n < depth {
        let idx = hr.n as usize;
        hr.n += 1;
        if idx as u32 == hr.cap {
            hr.cap = (hr.cap * 4).max(4).min(depth);
            let bytes = (hr.cap as usize) * size_of::<SiftScopeNewestC>();
            // SAFETY: allocates or grows `hr.e` in `CurrentMemoryContext`.
            hr.e = unsafe { repalloc_or_alloc(hr.e.cast::<c_void>(), bytes) }
                .cast::<SiftScopeNewestC>();
        }
        // SAFETY: `hr.e` has at least `hr.n` writable elements.
        let entries = unsafe { slice::from_raw_parts_mut(hr.e, hr.n as usize) };
        topk_insert_sift_up(entries, &mut hr.excl_bits, ord, idx, cand, excl);
    } else {
        hr.dropped = true;
        // SAFETY: `hr.e` has `hr.n` initialized elements.
        let entries = unsafe { slice::from_raw_parts_mut(hr.e, hr.n as usize) };
        topk_offer_full(entries, hr.n as usize, &mut hr.excl_bits, ord, cand, excl);
    }
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_release(h: *mut SiftTopKHeapC) {
    if h.is_null() {
        return;
    }
    // SAFETY: `h` is valid; frees `hr.e` in PG `MemoryContext`.
    unsafe {
        let hr = &mut *h;
        pfree(hr.e.cast::<c_void>());
        hr.e = ptr::null_mut();
        hr.n = 0;
        hr.cap = 0;
        hr.excl_bits = 0;
    }
}

/// # Safety
/// `h` must be valid.
pub unsafe extern "C" fn sift_topk_excl_mask(h: *const SiftTopKHeapC) -> u64 {
    // SAFETY: `h` is valid; `hr.e` spans `hr.n` entries when non-empty.
    let (entries, excl_bits, ord) = unsafe {
        let hr = &*h;
        let sl = if hr.n == 0 || hr.e.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(hr.e, hr.n as usize)
        };
        (sl, hr.excl_bits, order_view(hr.order))
    };
    topk_excl_mask(entries, excl_bits, ord)
}

/// FFI entrypoint for `sift_topk_write`.
///
/// # Safety
/// `h`, `out`, and `n_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2a_topk_write(
    h: *const SiftTopKHeapC,
    wide: bool,
    out: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `h` is valid; `hr.e` spans `hr.n` entries when non-empty.
    let (entries, total_n, ord) = unsafe {
        let hr = &*h;
        let sl = if hr.n == 0 || hr.e.is_null() {
            &[][..]
        } else {
            slice::from_raw_parts(hr.e, hr.n as usize)
        };
        (sl, hr.n, order_view(hr.order))
    };
    let mut encoded = Vec::new();
    if let Err(msg) = topk_encode_wire(entries, ord, wide, &mut encoded) {
        return set_err(err, SiftStatus::ErrInvariant, msg);
    }
    if !encoded.is_empty() {
        // SAFETY: appends encoded wire bytes to PG `StringInfo` via `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            sift_host_stringinfo_append(out, encoded.as_ptr(), encoded.len(), err)
        });
    }
    if !n_out.is_null() {
        // SAFETY: `n_out` is valid and writable.
        unsafe { *n_out = total_n };
    }
    SiftStatus::Ok
}
