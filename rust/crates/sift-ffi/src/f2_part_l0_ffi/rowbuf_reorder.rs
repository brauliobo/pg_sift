//! C-ABI FFI exports for `SiftRowBuf` row drop and permutation (`src/col/f2/rowbuf/rowbuf.h`),
//! replacing `src/col/f2/rowbuf/reorder.c`.

use core::ffi::{c_int, c_void};
use core::ptr;
use core::slice;

use sift_f2_l0::rowbuf_algo::{
    apply_perm_copy, gather_elem_spans, plan_and_rewrite_estart, trailing_sub_run_start,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;

use crate::c_host::sift_host_free;
use crate::f2_part_l0_ffi::host_alloc_raw;
use crate::f2_part_l0_ffi::rowbuf_sort::{SIFT_CELL_F8, SIFT_CELL_INT, SiftRowBuf};
use crate::r3_f2_gp_ffi::{raw_slice, raw_slice_mut};

pub type SiftRowDrop =
    unsafe extern "C" fn(rb: *mut SiftRowBuf, r: c_int, arg: *mut c_void) -> bool;

#[inline]
unsafe fn is_child(rb: &SiftRowBuf, c: usize) -> bool {
    if rb.parent.is_null() {
        return false;
    }
    // SAFETY: `c < rb.ncols` inside `rb.parent`.
    unsafe { *rb.parent.add(c) >= 0 }
}

#[inline]
unsafe fn release_ptr<T>(p: *mut T) {
    if !p.is_null() {
        // SAFETY: `p` was allocated via host memory context (`palloc` / `sift_host_alloc`).
        unsafe { sift_host_free(p.cast()) };
    }
}

unsafe fn alloc_array_in<T>(rb: &SiftRowBuf, count: usize, zero: bool) -> *mut T {
    let bytes = count.max(1) * core::mem::size_of::<T>();
    let align = core::mem::align_of::<T>().max(8);
    // SAFETY: allocates inside `rb.cx` via `sift_host_alloc` without longjmp.
    unsafe { host_alloc_raw(rb.cx, bytes, align, zero).cast::<T>() }
}

unsafe fn gather_array_in<T: Copy>(
    rb: &SiftRowBuf,
    slot: *mut *mut T,
    src_start: &[u32],
    cnt: &[u32],
    total: usize,
) {
    let cap = total.max(1);
    // SAFETY: allocates `cap` zeroed `T`s, gathers spans from `*slot`, and frees old buffer.
    unsafe {
        let dst_ptr = alloc_array_in::<T>(rb, cap, true);
        let old = *slot;
        gather_elem_spans(
            raw_slice(old, total),
            src_start,
            cnt,
            raw_slice_mut(dst_ptr, total),
        );
        release_ptr(old);
        *slot = dst_ptr;
    }
}

unsafe fn gather_column(rb: &mut SiftRowBuf, c: usize, src_start: &[u32], cnt: &[u32], total: u32) {
    let cap = total.max(1);
    let tot = total as usize;
    // SAFETY: `c < rb.ncols`; gathers all element arrays of child column `c` and updates `ecap[c]`.
    unsafe {
        gather_array_in(rb, rb.isnull.add(c), src_start, cnt, tot);
        gather_array_in(rb, rb.tag.add(c), src_start, cnt, tot);
        let kind = *rb.kinds.add(c);
        if kind == SIFT_CELL_INT {
            gather_array_in(rb, rb.i.add(c), src_start, cnt, tot);
        } else if kind == SIFT_CELL_F8 {
            gather_array_in(rb, rb.f.add(c), src_start, cnt, tot);
        } else {
            gather_array_in(rb, rb.s.add(c), src_start, cnt, tot);
            gather_array_in(rb, rb.slen.add(c), src_start, cnt, tot);
        }
        if !(*rb.xpay.add(c)).is_null() {
            gather_array_in(rb, rb.xpay.add(c), src_start, cnt, tot);
            gather_array_in(rb, rb.xplen.add(c), src_start, cnt, tot);
        }
        *rb.ecap.add(c) = cap;
    }
}

unsafe fn reorder_elements(rb: &mut SiftRowBuf, perm: &[c_int]) {
    let n = rb.n as usize;
    let ngroups = rb.ngroups.max(0) as usize;
    for gi in 0..ngroups {
        // SAFETY: `gi < rb.ngroups`; rewrites `estart[g]` via safe helper and gathers child cols.
        unsafe {
            let g = *rb.groups.add(gi) as usize;
            let c0 = *rb.child_off.add(gi) as usize;
            let c1 = *rb.child_off.add(gi + 1) as usize;
            let nelem = *rb.nelem.add(g);
            let estart = raw_slice_mut(*rb.estart.add(g), n + 1);
            let (src, cnt) = plan_and_rewrite_estart(estart, &perm[..n]);
            for k in c0..c1 {
                let child = *rb.children.add(k) as usize;
                gather_column(rb, child, &src, &cnt, nelem);
            }
        }
    }
}

#[inline]
unsafe fn copy_slot_if_nonnull<T: Copy>(p: *mut T, dst: usize, src: usize) {
    if !p.is_null() {
        // SAFETY: caller guarantees `dst` and `src` are in bounds when `p` is non-null.
        unsafe { *p.add(dst) = *p.add(src) };
    }
}

unsafe fn move_row(rb: &mut SiftRowBuf, dst: usize, src: usize) {
    // SAFETY: `dst` and `src` are in `0..rb.n`; each metadata array is copied when non-null.
    unsafe {
        copy_slot_if_nonnull(rb.tid, dst, src);
        copy_slot_if_nonnull(rb.xmin, dst, src);
        copy_slot_if_nonnull(rb.cmin, dst, src);
        copy_slot_if_nonnull(rb.subxid, dst, src);
        copy_slot_if_nonnull(rb.keys, dst, src);
    }
    for c in 0..rb.ncols.max(0) as usize {
        // SAFETY: checks whether column `c` is a child column.
        if unsafe { is_child(rb, c) } {
            continue;
        }
        // SAFETY: top-level column `c` arrays hold at least `rb.n` entries.
        unsafe {
            *(*rb.isnull.add(c)).add(dst) = *(*rb.isnull.add(c)).add(src);
            *(*rb.tag.add(c)).add(dst) = *(*rb.tag.add(c)).add(src);
            let kind = *rb.kinds.add(c);
            if kind == SIFT_CELL_INT {
                *(*rb.i.add(c)).add(dst) = *(*rb.i.add(c)).add(src);
            } else if kind == SIFT_CELL_F8 {
                *(*rb.f.add(c)).add(dst) = *(*rb.f.add(c)).add(src);
            } else {
                *(*rb.s.add(c)).add(dst) = *(*rb.s.add(c)).add(src);
                *(*rb.slen.add(c)).add(dst) = *(*rb.slen.add(c)).add(src);
            }
            if !(*rb.xpay.add(c)).is_null() {
                *(*rb.xpay.add(c)).add(dst) = *(*rb.xpay.add(c)).add(src);
                *(*rb.xplen.add(c)).add(dst) = *(*rb.xplen.add(c)).add(src);
            }
        }
    }
}

#[repr(C)]
struct SubMove {
    sub: u32,
    to: u32,
}

unsafe extern "C" fn sub_drops(rb: *mut SiftRowBuf, r: c_int, arg: *mut c_void) -> bool {
    // SAFETY: `rb` and `arg` are valid for the duration of `sift_rowbuf_drop_sub`.
    let (buf, m) = unsafe { (&mut *rb, &*arg.cast::<SubMove>()) };
    // SAFETY: `r` is in `0..buf.n`.
    let slot = unsafe { &mut *buf.subxid.add(r as usize) };
    if *slot != m.sub {
        return false;
    }
    if m.to == 0 {
        return true;
    }
    *slot = m.to;
    false
}

/// # Safety
/// `rb` must point to a valid `SiftRowBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_drop_sub(
    rb: *mut SiftRowBuf,
    sub: u32,
    to: u32,
    ordered: bool,
) -> c_int {
    if rb.is_null() {
        return 0;
    }
    if !ordered {
        let mut m = SubMove { sub, to };
        // SAFETY: `m` lives on the stack for the duration of `sift_rowbuf_drop_if`.
        return unsafe {
            sift_rowbuf_drop_if(rb, Some(sub_drops), (&mut m as *mut SubMove).cast())
        };
    }
    // SAFETY: caller guarantees valid `rb`; slices `subxid[..n]`.
    let buf = unsafe { &mut *rb };
    let n = buf.n.max(0) as usize;
    // SAFETY: `buf.subxid` holds `n` entries.
    let subxids = unsafe { raw_slice_mut(buf.subxid, n) };
    let first = trailing_sub_run_start(subxids, sub);
    if to != 0 {
        subxids[first..n].fill(to);
        return 0;
    }
    let dropped = (n - first) as c_int;
    if dropped == 0 {
        return 0;
    }
    for gi in 0..buf.ngroups.max(0) as usize {
        // SAFETY: `gi < buf.ngroups` and `first <= buf.n`.
        unsafe {
            let g = *buf.groups.add(gi) as usize;
            *buf.nelem.add(g) = *(*buf.estart.add(g)).add(first);
        }
    }
    buf.n = first as c_int;
    dropped
}

/// # Safety
/// `rb` must point to a valid `SiftRowBuf`; `drop` must be a valid non-longjmping callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_drop_if(
    rb: *mut SiftRowBuf,
    drop: Option<SiftRowDrop>,
    arg: *mut c_void,
) -> c_int {
    let Some(drop_fn) = drop else {
        return 0;
    };
    if rb.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `rb`.
    let buf = unsafe { &mut *rb };
    let n = buf.n.max(0) as usize;
    let ncols = buf.ncols.max(0) as usize;
    let ngroups = buf.ngroups.max(0) as usize;
    let mut total = if buf.estart.is_null() {
        Vec::new()
    } else {
        vec![0u32; ncols]
    };
    let mut keep = 0usize;
    let mut dropped: c_int = 0;

    for r in 0..n {
        // SAFETY: caller guarantees `drop_fn` does not longjmp or invalidate `rb`.
        if unsafe { drop_fn(buf as *mut SiftRowBuf, r as c_int, arg) } {
            dropped += 1;
            continue;
        }
        for gi in 0..ngroups {
            // SAFETY: `gi < ngroups`, `r < n`.
            let (g, c0, c1, from, cnt) = unsafe {
                let g = *buf.groups.add(gi) as usize;
                let c0 = *buf.child_off.add(gi) as usize;
                let c1 = *buf.child_off.add(gi + 1) as usize;
                let es = *buf.estart.add(g);
                let from = *es.add(r);
                let cnt = *es.add(r + 1) - from;
                (g, c0, c1, from, cnt)
            };
            let dst_off = total[g] as usize;
            if from as usize != dst_off && cnt > 0 {
                let from_u = from as usize;
                let cnt_u = cnt as usize;
                for k in c0..c1 {
                    // SAFETY: child column `c` element slices are within bounds.
                    unsafe {
                        let c = *buf.children.add(k) as usize;
                        ptr::copy(
                            (*buf.isnull.add(c)).add(from_u),
                            (*buf.isnull.add(c)).add(dst_off),
                            cnt_u,
                        );
                        ptr::copy(
                            (*buf.tag.add(c)).add(from_u),
                            (*buf.tag.add(c)).add(dst_off),
                            cnt_u,
                        );
                        let kind = *buf.kinds.add(c);
                        if kind == SIFT_CELL_INT {
                            ptr::copy(
                                (*buf.i.add(c)).add(from_u),
                                (*buf.i.add(c)).add(dst_off),
                                cnt_u,
                            );
                        } else if kind == SIFT_CELL_F8 {
                            ptr::copy(
                                (*buf.f.add(c)).add(from_u),
                                (*buf.f.add(c)).add(dst_off),
                                cnt_u,
                            );
                        } else {
                            ptr::copy(
                                (*buf.s.add(c)).add(from_u),
                                (*buf.s.add(c)).add(dst_off),
                                cnt_u,
                            );
                            ptr::copy(
                                (*buf.slen.add(c)).add(from_u),
                                (*buf.slen.add(c)).add(dst_off),
                                cnt_u,
                            );
                        }
                        if !(*buf.xpay.add(c)).is_null() {
                            ptr::copy(
                                (*buf.xpay.add(c)).add(from_u),
                                (*buf.xpay.add(c)).add(dst_off),
                                cnt_u,
                            );
                            ptr::copy(
                                (*buf.xplen.add(c)).add(from_u),
                                (*buf.xplen.add(c)).add(dst_off),
                                cnt_u,
                            );
                        }
                    }
                }
            }
            // SAFETY: `keep <= r < n`.
            unsafe { *(*buf.estart.add(g)).add(keep) = total[g] };
            total[g] += cnt;
        }
        if keep != r {
            // SAFETY: `keep < r < n`.
            unsafe { move_row(buf, keep, r) };
        }
        keep += 1;
    }
    buf.n = keep as c_int;
    for gi in 0..ngroups {
        // SAFETY: `gi < ngroups` and `keep <= n`.
        unsafe {
            let g = *buf.groups.add(gi) as usize;
            *(*buf.estart.add(g)).add(keep) = total[g];
            *buf.nelem.add(g) = total[g];
        }
    }
    dropped
}

/// # Safety
/// `rb` must be valid with `0 <= row < rb.n` and no element groups.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_drop_at(rb: *mut SiftRowBuf, row: c_int) {
    if rb.is_null() || row < 0 {
        return;
    }
    // SAFETY: caller guarantees valid `rb`.
    let buf = unsafe { &mut *rb };
    if row >= buf.n {
        return;
    }
    let last = buf.n - 1;
    if row != last {
        // SAFETY: `row` and `last` are in `0..buf.n`.
        unsafe { move_row(buf, row as usize, last as usize) };
    }
    buf.n -= 1;
}

unsafe fn permute_slice<T: Copy>(
    cx: *mut sift_abi::HostMemCtx,
    cap: usize,
    n: usize,
    slot: *mut *mut T,
    perm: &[c_int],
) {
    let bytes = cap.max(1) * core::mem::size_of::<T>();
    let align = core::mem::align_of::<T>().max(8);
    // SAFETY: allocates `cap` `T`s, copies permuted `n` entries via safe helper, frees old buffer.
    unsafe {
        let to = host_alloc_raw(cx, bytes, align, false).cast::<T>();
        let old = *slot;
        apply_perm_copy(raw_slice(old, n), &perm[..n], raw_slice_mut(to, n));
        release_ptr(old);
        *slot = to;
    }
}

/// # Safety
/// `rb` must be valid; `perm` must hold a valid permutation of `0..rb.n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rowbuf_permute(rb: *mut SiftRowBuf, perm: *const c_int) {
    if rb.is_null() || perm.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `rb`.
    let buf = unsafe { &mut *rb };
    let n = buf.n.max(0) as usize;
    let cap = buf.max.max(1) as usize;
    let cx = buf.cx;
    // SAFETY: caller guarantees `perm` holds `n` readable entries.
    let perm_slice = unsafe { slice::from_raw_parts(perm, n) };

    if !buf.estart.is_null() {
        // SAFETY: reorders element arrays before top-level arrays.
        unsafe { reorder_elements(buf, perm_slice) };
    }
    // SAFETY: permutes each top-level row metadata array in `cx`.
    unsafe {
        permute_slice(cx, cap, n, &mut buf.tid, perm_slice);
        permute_slice(cx, cap, n, &mut buf.xmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.cmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.subxid, perm_slice);
        permute_slice::<[u8; SIFT_BOUND_BYTES]>(cx, cap, n, &mut buf.keys, perm_slice);
    }
    for c in 0..buf.ncols.max(0) as usize {
        // SAFETY: checks whether column `c` is a child column.
        if unsafe { is_child(buf, c) } {
            continue;
        }
        // SAFETY: permutes top-level column `c` arrays in `cx`.
        unsafe {
            permute_slice(cx, cap, n, buf.isnull.add(c), perm_slice);
            permute_slice(cx, cap, n, buf.tag.add(c), perm_slice);
            let kind = *buf.kinds.add(c);
            if kind == SIFT_CELL_INT {
                permute_slice(cx, cap, n, buf.i.add(c), perm_slice);
            } else if kind == SIFT_CELL_F8 {
                permute_slice(cx, cap, n, buf.f.add(c), perm_slice);
            } else {
                permute_slice(cx, cap, n, buf.s.add(c), perm_slice);
                permute_slice(cx, cap, n, buf.slen.add(c), perm_slice);
            }
            if !(*buf.xpay.add(c)).is_null() {
                permute_slice(cx, cap, n, buf.xpay.add(c), perm_slice);
                permute_slice(cx, cap, n, buf.xplen.add(c), perm_slice);
            }
        }
    }
}
