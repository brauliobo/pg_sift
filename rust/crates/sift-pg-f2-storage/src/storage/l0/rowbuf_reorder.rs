use super::rowbuf::RowArray;
use crate::c::sift_host_free;
use crate::f2::storage::common::{raw_slice, raw_slice_mut};
use crate::f2::storage::l0::rowbuf::{CRowBuf, RowBufArrays};
use crate::f2::storage::l0::rowbuf_sort::{SIFT_CELL_F8, SIFT_CELL_INT};
use core::ffi::c_int;
use core::mem::MaybeUninit;
use sift_f2_l0::rowbuf_algo::{apply_perm_copy, gather_elem_spans, plan_and_rewrite_estart};
impl<T: Copy> RowArray<'_, T> {
    fn reorder(self, n: usize, copy: impl FnOnce(&[T], &mut [T])) {
        unsafe {
            let dst = sift_pg_base::pg::entry::run(core::ptr::null_mut(), || {
                Ok(sift_pg_base::pg::mem::alloc_typed_in::<T>(
                    sift_pg_base::pg::mem::context_ptr(self.cx),
                    self.room.max(1),
                    true,
                )?)
            });
            let old = *self.slot;
            copy(raw_slice(old, n), raw_slice_mut(dst, n));
            if !old.is_null() {
                sift_host_free(old);
            }
            *self.slot = dst;
        }
    }
    fn gather(self, starts: &[u32], counts: &[u32]) {
        let n = self.room;
        self.reorder(n, |src, dst| gather_elem_spans(src, starts, counts, dst))
    }
    fn permute(self, perm: &[c_int]) {
        self.reorder(perm.len(), |src, dst| apply_perm_copy(src, perm, dst))
    }
}
fn shift<T: Copy>(array: Option<core::ptr::NonNull<T>>, src: usize, dst: usize, count: usize) {
    if let Some(p) = array {
        unsafe { raw_slice_mut(p.cast::<MaybeUninit<T>>().as_ptr(), src + count) }.copy_within(src.., dst);
    }
}
#[inline]
fn move_column(rb: &RowBufArrays, c: usize, src: usize, dst: usize, count: usize) {
    let n = rb.ncols as usize;
    unsafe {
        shift(core::ptr::NonNull::new(raw_slice(rb.isnull, n)[c]), src, dst, count);
        shift(core::ptr::NonNull::new(raw_slice(rb.tag, n)[c]), src, dst, count);
        let kind = raw_slice(rb.kinds, n)[c];
        if kind == SIFT_CELL_INT as c_int {
            shift(core::ptr::NonNull::new(raw_slice(rb.i, n)[c]), src, dst, count);
        } else if kind == SIFT_CELL_F8 as c_int {
            shift(core::ptr::NonNull::new(raw_slice(rb.f, n)[c]), src, dst, count);
        } else {
            shift(core::ptr::NonNull::new(raw_slice(rb.s, n)[c]), src, dst, count);
            shift(core::ptr::NonNull::new(raw_slice(rb.slen, n)[c]), src, dst, count);
        }
        let extra = raw_slice(rb.xpay, n)[c];
        if !extra.is_null() {
            shift(core::ptr::NonNull::new(extra), src, dst, count);
            shift(core::ptr::NonNull::new(raw_slice(rb.xplen, n)[c]), src, dst, count);
        }
    }
}
pub(crate) fn sift_rowbuf_drop_if(rb: &mut CRowBuf, mut drop_row: impl FnMut(&mut CRowBuf, c_int) -> bool) {
    unsafe {
        let n = rb.rows();
        let ncols = rb.columns();
        let ngroups = rb.ngroups.max(0) as usize;
        let mut total = if rb.estart.is_null() { Vec::new() } else { vec![0u32; ncols] };
        let mut keep = 0usize;
        for r in 0..n {
            if drop_row(rb, r as i32) {
                continue;
            }
            let buf = rb.arrays_mut();
            let groups = raw_slice(buf.groups, ngroups);
            let child_off = raw_slice(buf.child_off, ngroups + 1);
            let estarts = raw_slice(buf.estart, ncols);
            for gi in 0..ngroups {
                let g = groups[gi] as usize;
                let (c0, c1) = (child_off[gi] as usize, child_off[gi + 1] as usize);
                let es = raw_slice_mut(estarts[g], n + 1);
                let from = es[r];
                let cnt = es[r + 1] - from;
                let dst_off = total[g] as usize;
                if from as usize != dst_off && cnt > 0 {
                    for &child in &raw_slice(buf.children, c1)[c0..] {
                        move_column(buf, child as usize, from as usize, dst_off, cnt as usize);
                    }
                }
                es[keep] = total[g];
                total[g] += cnt;
            }
            if keep != r {
                shift(core::ptr::NonNull::new(buf.tid), r, keep, 1);
                shift(core::ptr::NonNull::new(buf.xmin), r, keep, 1);
                shift(core::ptr::NonNull::new(buf.cmin), r, keep, 1);
                shift(core::ptr::NonNull::new(buf.subxid), r, keep, 1);
                shift(core::ptr::NonNull::new(buf.keys), r, keep, 1);
                let parents = if buf.parent.is_null() { &[][..] } else { raw_slice(buf.parent, ncols) };
                for c in 0..ncols {
                    if parents.get(c).is_none_or(|&p| p < 0) {
                        move_column(buf, c, r, keep, 1);
                    }
                }
            }
            keep += 1;
        }
        let buf = rb.arrays_mut();
        buf.n = keep as i32;
        let groups = raw_slice(buf.groups, ngroups);
        let estarts = raw_slice(buf.estart, ncols);
        let nelem = raw_slice_mut(buf.nelem, ncols);
        for &g_i16 in groups {
            let g = g_i16 as usize;
            raw_slice_mut(estarts[g], n + 1)[keep] = total[g];
            nelem[g] = total[g];
        }
    }
}
pub fn sift_rowbuf_permute(rb: &mut CRowBuf, perm_slice: &[c_int]) {
    unsafe {
        let buf = rb.arrays_mut();
        let n = buf.n.max(0) as usize;
        let ncols = buf.ncols.max(0) as usize;
        let cap = buf.max.max(1) as usize;
        let cx = buf.cx.as_ref();
        assert_eq!(perm_slice.len(), n);
        let kinds = raw_slice(buf.kinds, ncols);
        let isnulls = raw_slice_mut(buf.isnull, ncols);
        let tags = raw_slice_mut(buf.tag, ncols);
        let is = raw_slice_mut(buf.i, ncols);
        let fs = raw_slice_mut(buf.f, ncols);
        let ss = raw_slice_mut(buf.s, ncols);
        let slens = raw_slice_mut(buf.slen, ncols);
        let xpays = raw_slice_mut(buf.xpay, ncols);
        let xplens = raw_slice_mut(buf.xplen, ncols);
        if !buf.estart.is_null() {
            let ngroups = buf.ngroups.max(0) as usize;
            let groups = raw_slice(buf.groups, ngroups);
            let child_off = raw_slice(buf.child_off, ngroups + 1);
            let nelems = raw_slice(buf.nelem, ncols);
            let estarts = raw_slice(buf.estart, ncols);
            let ecaps = raw_slice_mut(buf.ecap, ncols);
            for gi in 0..ngroups {
                let g = groups[gi] as usize;
                let (c0, c1) = (child_off[gi] as usize, child_off[gi + 1] as usize);
                let nelem = nelems[g];
                let estart = raw_slice_mut(estarts[g], n + 1);
                let (src, cnt) = plan_and_rewrite_estart(estart, &perm_slice[..n]);
                let tot = nelem as usize;
                let ecap = nelem.max(1);
                for &c_i16 in &raw_slice(buf.children, c1)[c0..] {
                    let c = c_i16 as usize;
                    RowArray { slot: &mut isnulls[c], cx, room: tot }.gather(&src, &cnt);
                    RowArray { slot: &mut tags[c], cx, room: tot }.gather(&src, &cnt);
                    if kinds[c] == SIFT_CELL_INT as c_int {
                        RowArray { slot: &mut is[c], cx, room: tot }.gather(&src, &cnt);
                    } else if kinds[c] == SIFT_CELL_F8 as c_int {
                        RowArray { slot: &mut fs[c], cx, room: tot }.gather(&src, &cnt);
                    } else {
                        RowArray { slot: &mut ss[c], cx, room: tot }.gather(&src, &cnt);
                        RowArray { slot: &mut slens[c], cx, room: tot }.gather(&src, &cnt);
                    }
                    if !xpays[c].is_null() {
                        RowArray { slot: &mut xpays[c], cx, room: tot }.gather(&src, &cnt);
                        RowArray { slot: &mut xplens[c], cx, room: tot }.gather(&src, &cnt);
                    }
                    ecaps[c] = ecap;
                }
            }
        }
        RowArray { slot: &mut buf.tid, cx, room: cap }.permute(perm_slice);
        RowArray { slot: &mut buf.xmin, cx, room: cap }.permute(perm_slice);
        RowArray { slot: &mut buf.cmin, cx, room: cap }.permute(perm_slice);
        RowArray { slot: &mut buf.subxid, cx, room: cap }.permute(perm_slice);
        RowArray { slot: &mut buf.keys, cx, room: cap }.permute(perm_slice);
        let parents = if buf.parent.is_null() { &[][..] } else { raw_slice(buf.parent, ncols) };
        for c in 0..ncols {
            if parents.get(c).is_some_and(|&p| p >= 0) {
                continue;
            }
            RowArray { slot: &mut isnulls[c], cx, room: cap }.permute(perm_slice);
            RowArray { slot: &mut tags[c], cx, room: cap }.permute(perm_slice);
            if kinds[c] == SIFT_CELL_INT as c_int {
                RowArray { slot: &mut is[c], cx, room: cap }.permute(perm_slice);
            } else if kinds[c] == SIFT_CELL_F8 as c_int {
                RowArray { slot: &mut fs[c], cx, room: cap }.permute(perm_slice);
            } else {
                RowArray { slot: &mut ss[c], cx, room: cap }.permute(perm_slice);
                RowArray { slot: &mut slens[c], cx, room: cap }.permute(perm_slice);
            }
            if !xpays[c].is_null() {
                RowArray { slot: &mut xpays[c], cx, room: cap }.permute(perm_slice);
                RowArray { slot: &mut xplens[c], cx, room: cap }.permute(perm_slice);
            }
        }
    }
}
