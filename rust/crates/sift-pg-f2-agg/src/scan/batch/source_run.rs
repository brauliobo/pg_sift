use super::bridge::{agg_in_vec, morsel_next_impl};
use super::source::{Cursor, HeapVet, JoinSrc, SrcCols, src_col_width};
use crate::common::{call_eb, host_alloc_in, result_to_status};
use crate::scan::fill::pg_scan::{pg_list_len, pg_list_nth, sift_host_pg_mcxt_reset};
use crate::scan::fill::{F2ScanBatch, SIFT_VEC_ALIGN, text_view_at};
use crate::source::datum_sink::sift_r3_rs_f2_table_datum;
use crate::source::pred::CColView;
use crate::stats::colstat::sift_agg_vet_f2_row;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, NUMERICOID};
use sift_f2_agg::scan::source_merge::{compare_sort_keys, slice_bitmask_words};
use sift_host::SiftError;
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::manifest::core_ext_vis::{sift_rs_vis_f2_desc, sift_vis_f2_begin};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::{VEC_LEN, VEC_WORDS};
#[inline]
unsafe fn set_bit(bm: *mut u64, bit: usize) {
    if let Some(w) = unsafe { opt_slice_mut(bm, (bit >> 6) + 1) }.last_mut() {
        *w |= 1u64 << (bit & 63);
    }
}
#[inline]
unsafe fn elem_or<T: Copy>(p: *const T, i: usize, d: T) -> T {
    unsafe { opt_slice(p, i + 1).last().copied().unwrap_or(d) }
}
unsafe fn vet_row(v: &mut HeapVet, c: &mut Cursor) -> Result<bool, SiftError> {
    unsafe {
        let bv = crate::views::ScanBatchView::from_ref(&c.b);
        let addr = bv.tid(c.row as usize).unwrap_or(0);
        let blk = (addr >> 16) as u32;
        if blk != c.vm_blk && (bv.part().is_none() || c.guard.part_gen != bv.part_gen()) {
            sift_rs_vis_f2_desc(&raw mut c.guard, c.b.part)?;
        }
        Ok(sift_agg_vet_f2_row(
            (&raw mut v.vet).cast(),
            (&raw mut c.guard).cast(),
            &raw mut c.vm_blk,
            &raw mut c.vm_visible,
            addr,
        ))
    }
}
unsafe fn cursor_advance(c: &mut Cursor) -> Result<bool, SiftError> {
    unsafe {
        loop {
            let bv = crate::views::ScanBatchView::from_ref(&c.b);
            c.row += 1;
            while (c.row as usize) < bv.n() {
                if bv.is_live(c.row as usize) {
                    return Ok(true);
                }
                c.row += 1;
            }
            let mut more = false;
            sift_pg_base::pg::error::pg_try(|eb| {
                leaf::preaggregate::f2_store_part_next(c.part, (&raw mut c.b).cast(), &mut more, eb)
            })?;
            if !more {
                return Ok(false);
            }
            c.row = -1;
        }
    }
}
fn cur_before(st: &CSiftF2Store, a: &Cursor, b: &Cursor) -> bool {
    unsafe {
        let nk = st.nkey.max(0) as usize;
        let (ar, br) = (a.row as usize, b.row as usize);
        let mut an = [false; SIFT_KEY_ORDER_MAX];
        let mut bn = [false; SIFT_KEY_ORDER_MAX];
        let mut av = [0i64; SIFT_KEY_ORDER_MAX];
        let mut bv = [0i64; SIFT_KEY_ORDER_MAX];
        for k in 0..nk {
            let kc = st.key_cols[k] as usize;
            if let (Some(x), Some(y)) =
                (opt_slice(a.b.views, kc + 1).last(), opt_slice(b.b.views, kc + 1).last())
            {
                an[k] = elem_or(x.isnull, ar, true);
                bn[k] = elem_or(y.isnull, br, true);
                if !an[k] {
                    av[k] = elem_or(x.i, ar, 0);
                }
                if !bn[k] {
                    bv[k] = elem_or(y.i, br, 0);
                }
            }
        }
        compare_sort_keys(
            &st.spec.sort_flags[..nk],
            &an[..nk],
            &av[..nk],
            &bn[..nk],
            &bv[..nk],
        ) < 0
    }
}
fn cur_heap_push(st: &CSiftF2Store, heap: &mut [*mut Cursor], val: *mut Cursor) {
    let Some(last) = heap.last_mut() else {
        return;
    };
    *last = val;
    let mut idx = heap.len() - 1;
    while idx > 0 {
        let parent = (idx - 1) / 2;
        if unsafe { cur_before(st, &*heap[idx], &*heap[parent]) } {
            heap.swap(idx, parent);
            idx = parent;
        } else {
            break;
        }
    }
}
fn cur_heap_sift_down(st: &CSiftF2Store, heap: &mut [*mut Cursor], mut idx: usize) {
    let len = heap.len();
    loop {
        let l = 2 * idx + 1;
        if l >= len {
            break;
        }
        let r = l + 1;
        let best = if r < len && unsafe { cur_before(st, &*heap[r], &*heap[l]) } {
            r
        } else {
            l
        };
        if unsafe { cur_before(st, &*heap[best], &*heap[idx]) } {
            heap.swap(idx, best);
            idx = best;
        } else {
            break;
        }
    }
}
unsafe fn cursor_start(
    s: &mut JoinSrc,
    part: *mut sift_abi::handles::SiftPart,
) -> Result<(), SiftError> {
    unsafe {
        let c_ptr = host_alloc_in(s.run_cx, size_of::<Cursor>(), 8, true).cast::<Cursor>();
        if c_ptr.is_null() {
            return Ok(());
        }
        let c = &mut *c_ptr;
        c.part = part.cast();
        c.row = -1;
        c.vm_blk = INVALID_BLOCK_NUMBER;
        if let Some(vet) = s.vet.as_ref() {
            sift_vis_f2_begin(&raw mut c.guard, s.rel, vet.manifest_ver);
        }
        if cursor_advance(c)? {
            s.nheap += 1;
            cur_heap_push(&*s.store, opt_slice_mut(s.heap_of, s.nheap as usize), c_ptr);
        }
        Ok(())
    }
}
unsafe fn run_refill(s: &mut JoinSrc) -> Result<bool, SiftError> {
    unsafe {
        let cur_len = pg_list_len(s.run.cast()) as c_int;
        if s.next_part == cur_len {
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.run_cx, eb))?;
            let mut run = s.scan;
            sift_pg_base::pg::error::pg_try(|eb| {
                leaf::preaggregate::f2_store_scan_next_run(&mut run, s.sorted, eb)
            })?;
            s.run = run.cast();
            s.next_part = 0;
            let nlen = pg_list_len(s.run.cast());
            s.heap_of = host_alloc_in(s.run_cx, nlen.max(1) * size_of::<*mut Cursor>(), 8, false)
                .cast::<*mut Cursor>();
            if s.run.is_null() {
                return Ok(false);
            }
        }
        let rlen = pg_list_len(s.run.cast()) as c_int;
        loop {
            let idx = s.next_part;
            s.next_part += 1;
            let part = pg_list_nth(s.run.cast(), idx as usize);
            cursor_start(s, part.cast())?;
            if !(s.sorted && s.next_part < rlen) {
                break;
            }
        }
        Ok(true)
    }
}
unsafe fn merge_top(s: &mut JoinSrc) -> Result<*mut Cursor, SiftError> {
    unsafe {
        while s.nheap == 0 {
            if !run_refill(s)? {
                return Ok(ptr::null_mut());
            }
        }
        Ok(*s.heap_of)
    }
}
unsafe fn merge_pop(s: &mut JoinSrc) -> Result<(), SiftError> {
    unsafe {
        let heap = opt_slice_mut(s.heap_of, s.nheap as usize);
        let Some(&top) = heap.first() else {
            return Ok(());
        };
        if !cursor_advance(&mut *top)? {
            s.nheap -= 1;
            heap[0] = heap[s.nheap as usize];
        }
        if s.nheap > 0 {
            cur_heap_sift_down(&*s.store, &mut heap[..s.nheap as usize], 0);
        }
        Ok(())
    }
}
unsafe fn put_col(
    s: &JoinSrc,
    o: &mut SrcCols,
    i: usize,
    leaf: usize,
    cv: &CColView,
    r: usize,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        let ic = &s.in_r.col[i];
        let store = &*s.store;
        let schema = &*store.schema;
        let defs: *const SiftColDef = schema.cols.cast();
        if ic.r#type == SVEC_DATUM {
            let (mut d, mut ok) = (0usize, false);
            call_eb(|eb| {
                sift_r3_rs_f2_table_datum(
                    defs.add(leaf),
                    ic.typid,
                    s.typlen[i],
                    s.bare[i],
                    cv,
                    r as i32,
                    o.cx,
                    &mut d,
                    &mut ok,
                    &mut *eb,
                );
            })?;
            if ok {
                set_bit(o.valid[i], n);
            }
            ptr::write_unaligned(o.data[i].cast::<u64>().add(n), d as u64);
            return Ok(());
        }
        let valid = !elem_or(cv.isnull, r, true);
        let tag = elem_or(cv.tag, r, 0);
        if !valid && tag != 0 {
            if ic.typid != NUMERICOID || tag != SIFT_COLTAG_UNSURE {
                let name = opt_slice(defs, leaf + 1).last().map_or(ptr::null(), |d| d.name);
                return sift_pg_base::pg::error::pg_try(|eb| {
                    leaf::primitives::Ereport {
                        arg0: name.cast_mut(),
                        ..Default::default()
                    }
                    .call(eb)
                });
            }
            set_bit(o.nan[i], n);
            o.has_nan[i] = true;
        }
        if valid {
            set_bit(o.valid[i], n);
        }
        match ic.r#type {
            SVEC_I32 => {
                let v = if valid { elem_or(cv.i, r, 0) as i32 } else { 0 };
                ptr::write_unaligned(o.data[i].cast::<i32>().add(n), v);
            }
            SVEC_BOOL => {
                let dst: *mut u8 = o.data[i].cast();
                if let Some(slot) = opt_slice_mut(dst, n + 1).last_mut() {
                    *slot = u8::from(valid && elem_or(cv.i, r, 0) != 0);
                }
            }
            SVEC_F64 => {
                let v = if valid { elem_or(cv.f, r, 0.0) } else { 0.0 };
                ptr::write_unaligned(o.data[i].cast::<f64>().add(n), v);
            }
            SVEC_STRVIEW => {
                let mut sv = if valid { text_view_at(cv, r, s.in_r.is_table) } else { CSiftStrView::empty() };
                if sv.len > 12 {
                    let own = host_alloc_in(o.cx, sv.len as usize, 1, false).cast::<c_char>();
                    if !own.is_null() {
                        sift_pg_base::guard::copy_opt(sv.u.ptr, own, sv.len as usize);
                        sv.u.ptr = own;
                    }
                }
                let dst: *mut CSiftStrView = o.data[i].cast();
                if let Some(slot) = opt_slice_mut(dst, n + 1).last_mut() {
                    *slot = sv;
                }
            }
            _ => {
                let v = if valid { elem_or(cv.i, r, 0) } else { 0 };
                ptr::write_unaligned(o.data[i].cast::<i64>().add(n), v);
            }
        }
        Ok(())
    }
}
unsafe fn put_mask(o: &mut SrcCols, m: usize, cv: &CColView, r: usize, n: usize) {
    unsafe {
        if !elem_or(cv.isnull, r, true) {
            set_bit(o.mvalid[m], n);
            if elem_or(cv.i, r, 0) != 0 {
                set_bit(o.mbits[m], n);
            }
        }
    }
}
unsafe fn put_row_cols(
    s: &JoinSrc,
    dst: &mut SrcCols,
    views: *const CColView,
    r: usize,
    n: usize,
) -> Result<(), SiftError> {
    unsafe {
        for (i, &lf) in opt_slice(s.leaf, s.in_r.ncols.max(0) as usize).iter().enumerate() {
            if let Some(cv) = opt_slice(views, (lf as usize) + 1).last() {
                put_col(s, dst, i, lf as usize, cv, r, n)?;
            }
        }
        for (m, &lf) in opt_slice(s.mask_leaf, s.in_r.nmasks.max(0) as usize).iter().enumerate() {
            if let Some(cv) = opt_slice(views, (lf as usize) + 1).last() {
                put_mask(dst, m, cv, r, n);
            }
        }
        Ok(())
    }
}
unsafe fn batch_start(s: &mut JoinSrc) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.out.cx, eb))?;
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.out.valid[i], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.out.nan[i], VEC_WORDS).fill(0);
            s.out.has_nan[i] = false;
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut(s.out.mbits[m], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut(s.out.mvalid[m], VEC_WORDS).fill(0);
        }
        Ok(())
    }
}
#[inline]
fn finish_out_vec(s: &mut JoinSrc, i: usize, n: usize) {
    s.vec[i] = agg_in_vec(
        &s.in_r.col[i],
        s.out.data[i].cast(),
        s.out.valid[i],
        if s.out.has_nan[i] {
            s.out.nan[i]
        } else {
            ptr::null()
        },
        n as u16,
        s.typlen[i],
        s.typbyval[i],
    );
}
pub(super) unsafe fn batch_fill(s: &mut JoinSrc) -> Result<c_int, SiftError> {
    unsafe {
        let mut n = 0usize;
        batch_start(s)?;
        loop {
            if n >= VEC_LEN {
                break;
            }
            let c_ptr = merge_top(s)?;
            if c_ptr.is_null() {
                break;
            }
            let c = &mut *c_ptr;
            let keep = match s.vet.as_mut() {
                Some(v) => vet_row(v, c)?,
                None => true,
            };
            if keep {
                let r = c.row as usize;
                let out_ptr = &raw mut s.out;
                put_row_cols(s, &mut *out_ptr, c.b.views, r, n)?;
                s.tag[n] = elem_or(c.b.tid, r, 0);
                n += 1;
            }
            merge_pop(s)?;
        }
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            finish_out_vec(s, i, n);
        }
        Ok(n as c_int)
    }
}
unsafe extern "C" fn par_gran_sink_cb(arg: *mut c_void, b: *const F2ScanBatch) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            pg_global::call(|eb| {
                let res = (|| -> Result<(), SiftError> {
                    let Some(bv) = crate::views::ScanBatchView::from_raw(b) else {
                        return Ok(());
                    };
                    let s = &mut *arg.cast::<JoinSrc>();
                    let bn = bv.n();
                    let words = bn.div_ceil(64).max(1);
                    let gcx = s.gran.cx;
                    s.par_tag =
                        host_alloc_in(gcx, bn.max(1) * size_of::<u64>(), 8, false).cast::<u64>();
                    let bm_bytes = words * size_of::<u64>();
                    for i in 0..(s.in_r.ncols.max(0) as usize) {
                        let w = src_col_width(s.in_r.col[i].r#type);
                        s.gran.data[i] =
                            host_alloc_in(gcx, bn.max(1) * w, SIFT_VEC_ALIGN, true).cast();
                        s.gran.valid[i] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                        s.gran.nan[i] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                        s.gran.has_nan[i] = false;
                    }
                    for m in 0..(s.in_r.nmasks.max(0) as usize) {
                        s.gran.mbits[m] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                        s.gran.mvalid[m] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                    }
                    let mut n = 0usize;
                    let gran_ptr = &raw mut s.gran;
                    let par_tag = opt_slice_mut(s.par_tag, bn);
                    for r in 0..bn {
                        if !bv.is_live(r) {
                            continue;
                        }
                        put_row_cols(s, &mut *gran_ptr, bv.views_ptr(), r, n)?;
                        if let Some(slot) = par_tag.get_mut(n) {
                            *slot = bv.tid(r).unwrap_or(0);
                        }
                        n += 1;
                    }
                    s.par_nrows = n as c_int;
                    s.par_pos = 0;
                    Ok(())
                })();
                let _ = SiftStatus::Ok;
                result_to_status(eb, res)
            });
        }
    })
}
pub(super) unsafe fn par_batch_fill(s: &mut JoinSrc) -> Result<c_int, SiftError> {
    unsafe {
        while s.par_pos >= s.par_nrows {
            let mut g = 0u32;
            let pref = morsel_next_impl(&raw mut s.par_cur, s.par, &mut g);
            if pref.is_null() {
                return Ok(0);
            }
            s.par_nrows = 0;
            s.par_pos = 0;
            sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(s.gran.cx, eb))?;
            let s_ptr = ptr::from_mut(s).cast();
            sift_pg_base::pg::error::pg_try(|eb| {
                leaf::preaggregate::f2_store_scan_morsel(
                    s.scan,
                    crate::common::host_arg(pref),
                    crate::common::host_arg(par_gran_sink_cb as *const u8),
                    s_ptr,
                    g,
                    1,
                    eb,
                )
            })?;
        }
        batch_start(s)?;
        let p0 = s.par_pos as usize;
        let n = VEC_LEN.min((s.par_nrows as usize) - p0);
        let src_words = (p0 + n).div_ceil(64);
        let dst_words = n.div_ceil(64);
        for i in 0..(s.in_r.ncols.max(0) as usize) {
            let w = src_col_width(s.in_r.col[i].r#type);
            sift_pg_base::guard::copy_opt(
                s.gran.data[i].cast::<u8>().add(p0 * w),
                s.out.data[i].cast::<u8>(),
                n * w,
            );
            let _ = slice_bitmask_words(
                opt_slice(s.gran.valid[i], src_words),
                p0,
                n,
                opt_slice_mut(s.out.valid[i], dst_words),
            );
            if s.gran.has_nan[i]
                && slice_bitmask_words(
                    opt_slice(s.gran.nan[i], src_words),
                    p0,
                    n,
                    opt_slice_mut(s.out.nan[i], dst_words),
                )
            {
                s.out.has_nan[i] = true;
            }
            finish_out_vec(s, i, n);
        }
        for m in 0..(s.in_r.nmasks.max(0) as usize) {
            let _ = slice_bitmask_words(
                opt_slice(s.gran.mvalid[m], src_words),
                p0,
                n,
                opt_slice_mut(s.out.mvalid[m], dst_words),
            );
            let _ = slice_bitmask_words(
                opt_slice(s.gran.mbits[m], src_words),
                p0,
                n,
                opt_slice_mut(s.out.mbits[m], dst_words),
            );
        }
        sift_pg_base::guard::copy_opt(s.par_tag.add(p0), s.tag.as_mut_ptr(), n);
        s.par_pos += n as c_int;
        Ok(n as c_int)
    }
}
