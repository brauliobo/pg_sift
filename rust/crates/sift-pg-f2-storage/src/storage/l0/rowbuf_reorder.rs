use crate::c::sift_host_free;
use crate::f2::storage::common::{host_alloc_raw, raw_slice, raw_slice_mut};
use crate::f2::storage::l0::rowbuf_sort::{SIFT_CELL_F8, SIFT_CELL_INT, SiftRowBuf};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use core::slice;
use sift_f2_l0::rowbuf_algo::{
    apply_perm_copy, gather_elem_spans, plan_and_rewrite_estart, trailing_sub_run_start,
};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
pub type SiftRowDrop =
    unsafe extern "C" fn(rb: *mut SiftRowBuf, r: c_int, arg: *mut c_void) -> bool;
#[inline]
fn is_child(rb: &SiftRowBuf, c: usize) -> bool {
    if rb.parent.is_null() {
        return false;
    }
    unsafe { *rb.parent.add(c) >= 0 }
}
#[inline]
unsafe fn release_ptr<T>(p: *mut T) {
    if !p.is_null() {
        unsafe { sift_host_free(p) };
    }
}
fn alloc_array_in<T>(rb: &SiftRowBuf, count: usize, zero: bool) -> *mut T {
    let bytes = count.max(1) * core::mem::size_of::<T>();
    let align = core::mem::align_of::<T>().max(8);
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
fn gather_column(rb: &mut SiftRowBuf, c: usize, src_start: &[u32], cnt: &[u32], total: u32) {
    let cap = total.max(1);
    let tot = total as usize;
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
fn reorder_elements(rb: &mut SiftRowBuf, perm: &[c_int]) {
    let n = rb.n as usize;
    let ngroups = rb.ngroups.max(0) as usize;
    for gi in 0..ngroups {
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
unsafe fn shift<T: Copy>(p: *mut T, src: usize, dst: usize, count: usize) {
    if p.is_null() {
        return;
    }
    unsafe { raw_slice_mut(p.cast::<MaybeUninit<T>>(), src + count) }
        .copy_within(src..src + count, dst);
}
#[inline]
fn move_column(rb: &SiftRowBuf, c: usize, src: usize, dst: usize, count: usize) {
    let n = rb.ncols as usize;
    unsafe {
        shift(raw_slice(rb.isnull, n)[c], src, dst, count);
        shift(raw_slice(rb.tag, n)[c], src, dst, count);
        match raw_slice(rb.kinds, n)[c] {
            SIFT_CELL_INT => shift(raw_slice(rb.i, n)[c], src, dst, count),
            SIFT_CELL_F8 => shift(raw_slice(rb.f, n)[c], src, dst, count),
            _ => {
                shift(raw_slice(rb.s, n)[c], src, dst, count);
                shift(raw_slice(rb.slen, n)[c], src, dst, count);
            }
        }
        let extra = raw_slice(rb.xpay, n)[c];
        if !extra.is_null() {
            shift(extra, src, dst, count);
            shift(raw_slice(rb.xplen, n)[c], src, dst, count);
        }
    }
}
fn move_row(rb: &mut SiftRowBuf, dst: usize, src: usize) {
    unsafe {
        shift(rb.tid, src, dst, 1);
        shift(rb.xmin, src, dst, 1);
        shift(rb.cmin, src, dst, 1);
        shift(rb.subxid, src, dst, 1);
        shift(rb.keys, src, dst, 1);
        for c in 0..rb.ncols.max(0) as usize {
            if !is_child(rb, c) {
                move_column(rb, c, src, dst, 1);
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
    unsafe {
        let (buf, m) = (&mut *rb, &*arg.cast::<SubMove>());
        let slot = &mut *buf.subxid.add(r as usize);
        if *slot != m.sub {
            return false;
        }
        if m.to == 0 {
            return true;
        }
        *slot = m.to;
        false
    }
}
pub unsafe fn sift_rowbuf_drop_sub(rb: *mut SiftRowBuf, sub: u32, to: u32, ordered: bool) -> c_int {
    unsafe {
        if rb.is_null() {
            return 0;
        }
        if !ordered {
            let mut m = SubMove { sub, to };
            return sift_rowbuf_drop_if(rb, Some(sub_drops), (&raw mut m).cast());
        }
        let buf = &mut *rb;
        let n = buf.n.max(0) as usize;
        let subxids = raw_slice_mut(buf.subxid, n);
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
            let g = *buf.groups.add(gi) as usize;
            *buf.nelem.add(g) = *(*buf.estart.add(g)).add(first);
        }
        buf.n = first as c_int;
        dropped
    }
}
pub(crate) unsafe fn sift_rowbuf_drop_if(
    rb: *mut SiftRowBuf,
    drop: Option<SiftRowDrop>,
    arg: *mut c_void,
) -> c_int {
    unsafe {
        let Some(drop_fn) = drop else {
            return 0;
        };
        if rb.is_null() {
            return 0;
        }
        let buf = &mut *rb;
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
            if drop_fn(buf as *mut SiftRowBuf, r as c_int, arg) {
                dropped += 1;
                continue;
            }
            for gi in 0..ngroups {
                let (g, c0, c1, from, cnt) = {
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
                    for &child in &raw_slice(buf.children, c1)[c0..] {
                        move_column(buf, child as usize, from as usize, dst_off, cnt as usize);
                    }
                }
                *(*buf.estart.add(g)).add(keep) = total[g];
                total[g] += cnt;
            }
            if keep != r {
                move_row(buf, keep, r);
            }
            keep += 1;
        }
        buf.n = keep as c_int;
        for gi in 0..ngroups {
            {
                let g = *buf.groups.add(gi) as usize;
                *(*buf.estart.add(g)).add(keep) = total[g];
                *buf.nelem.add(g) = total[g];
            }
        }
        dropped
    }
}
pub unsafe fn sift_rowbuf_drop_at(rb: *mut SiftRowBuf, row: c_int) {
    if rb.is_null() || row < 0 {
        return;
    }
    let buf = unsafe { &mut *rb };
    if row >= buf.n {
        return;
    }
    let last = buf.n - 1;
    if row != last {
        move_row(buf, row as usize, last as usize);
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
    unsafe {
        let to = host_alloc_raw(cx, bytes, align, false).cast::<T>();
        let old = *slot;
        apply_perm_copy(raw_slice(old, n), &perm[..n], raw_slice_mut(to, n));
        release_ptr(old);
        *slot = to;
    }
}
pub unsafe fn sift_rowbuf_permute(rb: *mut SiftRowBuf, perm: *const c_int) {
    unsafe {
        if rb.is_null() || perm.is_null() {
            return;
        }
        let buf = &mut *rb;
        let n = buf.n.max(0) as usize;
        let cap = buf.max.max(1) as usize;
        let cx = buf.cx;
        let perm_slice = slice::from_raw_parts(perm, n);
        if !buf.estart.is_null() {
            reorder_elements(buf, perm_slice);
        }
        permute_slice(cx, cap, n, &mut buf.tid, perm_slice);
        permute_slice(cx, cap, n, &mut buf.xmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.cmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.subxid, perm_slice);
        permute_slice::<[u8; SIFT_BOUND_BYTES]>(cx, cap, n, &mut buf.keys, perm_slice);
        for c in 0..buf.ncols.max(0) as usize {
            if is_child(buf, c) {
                continue;
            }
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
