use crate::c::sift_host_free;
use crate::f2::storage::common::{host_alloc_raw, raw_slice, raw_slice_mut};
use crate::f2::storage::l0::rowbuf::{CRowBuf, RowBufArrays};
use crate::f2::storage::l0::rowbuf_sort::{SIFT_CELL_F8, SIFT_CELL_INT};
use core::ffi::{c_int, c_void};
use core::mem::MaybeUninit;
use sift_f2_l0::rowbuf_algo::{apply_perm_copy, gather_elem_spans, plan_and_rewrite_estart};
use sift_f2_l0::wire::SIFT_BOUND_BYTES;
pub type SiftRowDrop = unsafe fn(rb: *mut CRowBuf, r: c_int, arg: *mut c_void) -> bool;
unsafe fn gather_array_in<T: Copy>(rb: &RowBufArrays, slot: *mut *mut T, src_start: &[u32], cnt: &[u32], total: usize) {
    let bytes = total.max(1) * core::mem::size_of::<T>();
    let align = core::mem::align_of::<T>().max(8);
    unsafe {
        let dst_ptr = host_alloc_raw(rb.cx.as_ref(), bytes, align, true).cast::<T>();
        let old = *slot;
        gather_elem_spans(raw_slice(old, total), src_start, cnt, raw_slice_mut(dst_ptr, total));
        if !old.is_null() {
            sift_host_free(old);
        }
        *slot = dst_ptr;
    }
}
unsafe fn shift<T: Copy>(p: *mut T, src: usize, dst: usize, count: usize) {
    if p.is_null() {
        return;
    }
    unsafe { raw_slice_mut(p.cast::<MaybeUninit<T>>(), src + count) }.copy_within(src..src + count, dst);
}
#[inline]
unsafe fn move_column(rb: &RowBufArrays, c: usize, src: usize, dst: usize, count: usize) {
    let n = rb.ncols as usize;
    unsafe {
        shift(raw_slice(rb.isnull, n)[c], src, dst, count);
        shift(raw_slice(rb.tag, n)[c], src, dst, count);
        let kind = raw_slice(rb.kinds, n)[c];
        if kind == SIFT_CELL_INT as c_int {
            shift(raw_slice(rb.i, n)[c], src, dst, count);
        } else if kind == SIFT_CELL_F8 as c_int {
            shift(raw_slice(rb.f, n)[c], src, dst, count);
        } else {
            shift(raw_slice(rb.s, n)[c], src, dst, count);
            shift(raw_slice(rb.slen, n)[c], src, dst, count);
        }
        let extra = raw_slice(rb.xpay, n)[c];
        if !extra.is_null() {
            shift(extra, src, dst, count);
            shift(raw_slice(rb.xplen, n)[c], src, dst, count);
        }
    }
}
pub(crate) unsafe fn sift_rowbuf_drop_if(rb: *mut CRowBuf, drop: Option<SiftRowDrop>, arg: *mut c_void) -> c_int {
    unsafe {
        let Some(drop_fn) = drop else {
            return 0;
        };
        if rb.is_null() {
            return 0;
        }
        let n = (&*rb).rows();
        let ncols = (&*rb).columns();
        let ngroups = (&*rb).ngroups.max(0) as usize;
        let mut total = if (&*rb).estart.is_null() { Vec::new() } else { vec![0u32; ncols] };
        let mut keep = 0usize;
        let mut dropped: c_int = 0;
        for r in 0..n {
            if drop_fn(rb, r as i32, arg) {
                dropped += 1;
                continue;
            }
            let buf = (&mut *rb).arrays_mut();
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
                shift(buf.tid, r, keep, 1);
                shift(buf.xmin, r, keep, 1);
                shift(buf.cmin, r, keep, 1);
                shift(buf.subxid, r, keep, 1);
                shift(buf.keys, r, keep, 1);
                for c in 0..ncols {
                    if buf.parent.is_null() || *buf.parent.add(c) < 0 {
                        move_column(buf, c, r, keep, 1);
                    }
                }
            }
            keep += 1;
        }
        let buf = (&mut *rb).arrays_mut();
        buf.n = keep as i32;
        for gi in 0..ngroups {
            let g = *buf.groups.add(gi) as usize;
            *(*buf.estart.add(g)).add(keep) = total[g];
            *buf.nelem.add(g) = total[g];
        }
        dropped
    }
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
        let to = host_alloc_raw(cx.as_ref(), bytes, align, false).cast::<T>();
        let old = *slot;
        apply_perm_copy(raw_slice(old, n), &perm[..n], raw_slice_mut(to, n));
        if !old.is_null() {
            sift_host_free(old);
        }
        *slot = to;
    }
}
pub unsafe fn sift_rowbuf_permute(rb: *mut CRowBuf, perm: *const c_int) {
    unsafe {
        if rb.is_null() || perm.is_null() {
            return;
        }
        let buf = (&mut *rb).arrays_mut();
        let n = buf.n.max(0) as usize;
        let cap = buf.max.max(1) as usize;
        let cx = buf.cx;
        let perm_slice = sift_pg_base::guard::opt_slice(perm, n);
        if !buf.estart.is_null() {
            let ngroups = buf.ngroups.max(0) as usize;
            for gi in 0..ngroups {
                let g = *buf.groups.add(gi) as usize;
                let c0 = *buf.child_off.add(gi) as usize;
                let c1 = *buf.child_off.add(gi + 1) as usize;
                let nelem = *buf.nelem.add(g);
                let estart = raw_slice_mut(*buf.estart.add(g), n + 1);
                let (src, cnt) = plan_and_rewrite_estart(estart, &perm_slice[..n]);
                let tot = nelem as usize;
                let ecap = nelem.max(1);
                for k in c0..c1 {
                    let c = *buf.children.add(k) as usize;
                    gather_array_in(buf, buf.isnull.add(c), &src, &cnt, tot);
                    gather_array_in(buf, buf.tag.add(c), &src, &cnt, tot);
                    let kind = *buf.kinds.add(c);
                    if kind == SIFT_CELL_INT as c_int {
                        gather_array_in(buf, buf.i.add(c), &src, &cnt, tot);
                    } else if kind == SIFT_CELL_F8 as c_int {
                        gather_array_in(buf, buf.f.add(c), &src, &cnt, tot);
                    } else {
                        gather_array_in(buf, buf.s.add(c), &src, &cnt, tot);
                        gather_array_in(buf, buf.slen.add(c), &src, &cnt, tot);
                    }
                    if !(*buf.xpay.add(c)).is_null() {
                        gather_array_in(buf, buf.xpay.add(c), &src, &cnt, tot);
                        gather_array_in(buf, buf.xplen.add(c), &src, &cnt, tot);
                    }
                    *buf.ecap.add(c) = ecap;
                }
            }
        }
        permute_slice(cx, cap, n, &mut buf.tid, perm_slice);
        permute_slice(cx, cap, n, &mut buf.xmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.cmin, perm_slice);
        permute_slice(cx, cap, n, &mut buf.subxid, perm_slice);
        permute_slice::<[u8; SIFT_BOUND_BYTES]>(cx, cap, n, &mut buf.keys, perm_slice);
        for c in 0..buf.ncols.max(0) as usize {
            if !buf.parent.is_null() && *buf.parent.add(c) >= 0 {
                continue;
            }
            permute_slice(cx, cap, n, buf.isnull.add(c), perm_slice);
            permute_slice(cx, cap, n, buf.tag.add(c), perm_slice);
            let kind = *buf.kinds.add(c);
            if kind == SIFT_CELL_INT as c_int {
                permute_slice(cx, cap, n, buf.i.add(c), perm_slice);
            } else if kind == SIFT_CELL_F8 as c_int {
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
