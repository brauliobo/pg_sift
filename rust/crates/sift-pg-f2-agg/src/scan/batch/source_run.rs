use super::bridge::{agg_in_vec, morsel_next_impl};
use super::source::{Cursor, HeapVet, JoinSrc, SrcCols, src_col_width};
use crate::common::{err_failed, err_status, host_alloc_in};
use crate::scan::fill::pg_scan::{pg_list_len, pg_list_nth, sift_host_pg_mcxt_reset};
use crate::scan::fill::{F2ScanBatch, SIFT_VEC_ALIGN, text_view_at};
use crate::source::datum_sink::sift_r3_rs_f2_table_datum;
use crate::source::pred::CColView;
use crate::stats::colstat::sift_agg_vet_f2_row;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, NUMERICOID};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::source_merge::{compare_sort_keys, slice_bitmask_words};
use sift_pg_agg_exec::CSiftStrView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::frame::global as pg_global;
use sift_pg_f2_storage::manifest::core_ext_vis::{sift_rs_vis_f2_desc, sift_vis_f2_begin};
use sift_pg_f2_storage::storage::abi::structs::CSiftF2Store;
use sift_pg_f2_storage::storage::l0::zone_verdict::SiftColDef;
use sift_pg_f2_storage::storage::leaf;
use sift_vec::{VEC_LEN, VEC_WORDS};
unsafe fn vet_row(v: *mut HeapVet, c: *mut Cursor, err: *mut SiftErrBuf) -> bool {
    unsafe {
        let bv = crate::views::ScanBatchView::from_ref(&(*c).b);
        let addr = bv.tid((*c).row as usize).unwrap_or(0);
        let blk = (addr >> 16) as u32;
        if blk != (*c).vm_blk && (bv.part().is_none() || (*c).guard.part_gen != bv.part_gen()) {
            let _ = crate::guard::run_ffi(err, || {
                sift_rs_vis_f2_desc(ptr::addr_of_mut!((*c).guard), (*c).b.part)
            });
            return_on_error!(err, false);
        }
        sift_agg_vet_f2_row(
            ptr::addr_of_mut!((*v).vet).cast(),
            ptr::addr_of_mut!((*c).guard).cast(),
            ptr::addr_of_mut!((*c).vm_blk),
            ptr::addr_of_mut!((*c).vm_visible),
            addr,
        )
    }
}
unsafe fn cursor_advance(c: *mut Cursor, err: &mut SiftErrBuf) -> bool {
    unsafe {
        loop {
            let bv = crate::views::ScanBatchView::from_ref(&(*c).b);
            (*c).row += 1;
            while ((*c).row as usize) < bv.n() {
                if bv.is_live((*c).row as usize) {
                    return true;
                }
                (*c).row += 1;
            }
            let mut more = false;
            let st = leaf::preaggregate::f2_store_part_next(
                (*c).part,
                ptr::addr_of_mut!((*c).b).cast(),
                &mut more,
                err,
            );
            if !st.is_ok() || err_failed(err) || !more {
                return false;
            }
            (*c).row = -1;
        }
    }
}
fn cur_before(st: &CSiftF2Store, a: &Cursor, b: &Cursor) -> bool {
    unsafe {
        let nk = st.nkey.max(0) as usize;
        let mut an = [false; SIFT_KEY_ORDER_MAX];
        let mut bn = [false; SIFT_KEY_ORDER_MAX];
        let mut av = [0i64; SIFT_KEY_ORDER_MAX];
        let mut bv = [0i64; SIFT_KEY_ORDER_MAX];
        for k in 0..nk {
            let kc = st.key_cols[k] as usize;
            let x = &*a.b.views.add(kc);
            let y = &*b.b.views.add(kc);
            an[k] = *x.isnull.add(a.row as usize);
            bn[k] = *y.isnull.add(b.row as usize);
            if !an[k] {
                av[k] = *x.i.add(a.row as usize);
            }
            if !bn[k] {
                bv[k] = *y.i.add(b.row as usize);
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
unsafe fn cur_heap_push(
    st: &CSiftF2Store,
    heap: *mut *mut Cursor,
    mut idx: usize,
    val: *mut Cursor,
) {
    unsafe {
        *heap.add(idx) = val;
        while idx > 0 {
            let parent = (idx - 1) / 2;
            if cur_before(st, &**heap.add(idx), &**heap.add(parent)) {
                ptr::swap(heap.add(idx), heap.add(parent));
                idx = parent;
            } else {
                break;
            }
        }
    }
}
unsafe fn cur_heap_sift_down(
    st: &CSiftF2Store,
    heap: *mut *mut Cursor,
    mut idx: usize,
    len: usize,
) {
    unsafe {
        loop {
            let l = 2 * idx + 1;
            if l >= len {
                break;
            }
            let r = l + 1;
            let best = if r < len && cur_before(st, &**heap.add(r), &**heap.add(l)) {
                r
            } else {
                l
            };
            if cur_before(st, &**heap.add(best), &**heap.add(idx)) {
                ptr::swap(heap.add(idx), heap.add(best));
                idx = best;
            } else {
                break;
            }
        }
    }
}
unsafe fn cursor_start(
    s: *mut JoinSrc,
    part: *mut sift_abi::handles::SiftPart,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let c = host_alloc_in((*s).run_cx, size_of::<Cursor>(), 8, true).cast::<Cursor>();
        if c.is_null() {
            return;
        }
        (*c).part = part.cast();
        (*c).row = -1;
        (*c).vm_blk = INVALID_BLOCK_NUMBER;
        if !(*s).vet.is_null() {
            sift_vis_f2_begin(
                ptr::addr_of_mut!((*c).guard),
                (*s).rel,
                (*(*s).vet).manifest_ver,
            );
        }
        if cursor_advance(c, err) {
            let nh = (*s).nheap as usize;
            (*s).nheap += 1;
            cur_heap_push(&*(*s).store, (*s).heap_of, nh, c);
        }
    }
}
unsafe fn run_refill(s: *mut JoinSrc, err: *mut SiftErrBuf) -> bool {
    unsafe {
        let cur_len = pg_list_len((*s).run.cast()) as c_int;
        if (*s).next_part == cur_len {
            let _ = sift_host_pg_mcxt_reset((*s).run_cx, err);
            return_on_error!(err, false);
            let mut run = (*s).scan;
            (*s).run =
                if leaf::preaggregate::f2_store_scan_next_run(&mut run, (*s).sorted, &mut *err)
                    .is_ok()
                {
                    run.cast()
                } else {
                    ptr::null_mut()
                };
            return_on_error!(err, false);
            (*s).next_part = 0;
            let nlen = pg_list_len((*s).run.cast());
            (*s).heap_of = host_alloc_in(
                (*s).run_cx,
                nlen.max(1) * size_of::<*mut Cursor>(),
                8,
                false,
            )
            .cast::<*mut Cursor>();
            if (*s).run.is_null() {
                return false;
            }
        }
        let rlen = pg_list_len((*s).run.cast()) as c_int;
        loop {
            let idx = (*s).next_part;
            (*s).next_part += 1;
            let part = pg_list_nth((*s).run.cast(), idx as usize);
            cursor_start(s, part.cast(), &mut *err);
            return_on_error!(err, false);
            if !((*s).sorted && (*s).next_part < rlen) {
                break;
            }
        }
        true
    }
}
unsafe fn merge_top(s: *mut JoinSrc, err: &mut SiftErrBuf) -> *mut Cursor {
    unsafe {
        while (*s).nheap == 0 {
            if !run_refill(s, err) || err_failed(err) {
                return ptr::null_mut();
            }
        }
        *(*s).heap_of
    }
}
unsafe fn merge_pop(s: *mut JoinSrc, err: *mut SiftErrBuf) {
    unsafe {
        let c = *(*s).heap_of;
        if !cursor_advance(c, &mut *err) {
            return_on_error!(err);
            (*s).nheap -= 1;
            *(*s).heap_of = *(*s).heap_of.add((*s).nheap as usize);
        }
        if (*s).nheap > 0 {
            cur_heap_sift_down(&*(*s).store, (*s).heap_of, 0, (*s).nheap as usize);
        }
    }
}
unsafe fn put_col(
    s: *mut JoinSrc,
    o: *mut SrcCols,
    i: usize,
    cv: &CColView,
    r: usize,
    n: usize,
    err: *mut SiftErrBuf,
) {
    unsafe {
        let ic = &(*s).in_r.col[i];
        let leaf = *(*s).leaf.add(i) as usize;
        if ic.r#type == SVEC_DATUM {
            let (mut d, mut ok) = (0usize, false);
            let defs = (*(*(*s).store).schema).cols.cast::<SiftColDef>();
            sift_r3_rs_f2_table_datum(
                defs.add(leaf),
                ic.typid,
                (*s).typlen[i],
                (*s).bare[i],
                cv,
                r as i32,
                (*o).cx,
                &mut d,
                &mut ok,
                &mut *err,
            );
            return_on_error!(err);
            if ok {
                *(*o).valid[i].add(n >> 6) |= 1u64 << (n & 63);
            }
            *(*o).data[i].cast::<u64>().add(n) = d as u64;
            return;
        }
        let valid = !*cv.isnull.add(r);
        if !valid && !cv.tag.is_null() && *cv.tag.add(r) != 0 {
            if ic.typid != NUMERICOID || *cv.tag.add(r) != SIFT_COLTAG_UNSURE {
                let defs = (*(*(*s).store).schema).cols.cast::<SiftColDef>();
                let _ = leaf::primitives::Ereport {
                    arg0: (*defs.add(leaf)).name.cast_mut().cast(),
                    ..Default::default()
                }
                .call(&mut *err);
                return;
            }
            *(*o).nan[i].add(n >> 6) |= 1u64 << (n & 63);
            (*o).has_nan[i] = true;
        }
        if valid {
            *(*o).valid[i].add(n >> 6) |= 1u64 << (n & 63);
        }
        match ic.r#type {
            SVEC_I32 => {
                *(*o).data[i].cast::<i32>().add(n) = if valid { *cv.i.add(r) as i32 } else { 0 };
            }
            SVEC_BOOL => {
                *(*o).data[i].cast::<u8>().add(n) = u8::from(valid && *cv.i.add(r) != 0);
            }
            SVEC_F64 => {
                *(*o).data[i].cast::<f64>().add(n) = if valid { *cv.f.add(r) } else { 0.0 };
            }
            SVEC_STRVIEW => {
                let mut sv = if valid {
                    text_view_at(cv, r, (*s).in_r.is_table)
                } else {
                    CSiftStrView::empty()
                };
                if sv.len > 12 {
                    let own = host_alloc_in((*o).cx, sv.len as usize, 1, false).cast::<c_char>();
                    if !own.is_null() {
                        sift_pg_base::guard::copy_opt(sv.u.ptr, own, sv.len as usize);
                        sv.u.ptr = own;
                    }
                }
                *(*o).data[i].cast::<CSiftStrView>().add(n) = sv;
            }
            _ => {
                *(*o).data[i].cast::<i64>().add(n) = if valid { *cv.i.add(r) } else { 0 };
            }
        }
    }
}
unsafe fn put_mask(o: *mut SrcCols, m: usize, cv: &CColView, r: usize, n: usize) {
    unsafe {
        let valid = !*cv.isnull.add(r);
        if valid {
            *(*o).mvalid[m].add(n >> 6) |= 1u64 << (n & 63);
            if *cv.i.add(r) != 0 {
                *(*o).mbits[m].add(n >> 6) |= 1u64 << (n & 63);
            }
        }
    }
}
unsafe fn put_row_cols(
    s: *mut JoinSrc,
    dst: *mut SrcCols,
    views: *const CColView,
    r: usize,
    n: usize,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            put_col(
                s,
                dst,
                i,
                &*views.add(*(*s).leaf.add(i) as usize),
                r,
                n,
                err,
            );
            return_on_error!(err, false);
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            put_mask(dst, m, &*views.add(*(*s).mask_leaf.add(m) as usize), r, n);
        }
        true
    }
}
unsafe fn batch_start(s: *mut JoinSrc, err: &mut SiftErrBuf) {
    unsafe {
        let _ = sift_host_pg_mcxt_reset((*s).out.cx, err);
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut((*s).out.valid[i], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut((*s).out.nan[i], VEC_WORDS).fill(0);
            (*s).out.has_nan[i] = false;
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            sift_pg_base::guard::opt_slice_mut((*s).out.mbits[m], VEC_WORDS).fill(0);
            sift_pg_base::guard::opt_slice_mut((*s).out.mvalid[m], VEC_WORDS).fill(0);
        }
    }
}
#[inline]
unsafe fn finish_out_vec(s: *mut JoinSrc, i: usize, n: usize) {
    unsafe {
        (*s).vec[i] = agg_in_vec(
            &(*s).in_r.col[i],
            (*s).out.data[i].cast(),
            (*s).out.valid[i],
            if (*s).out.has_nan[i] {
                (*s).out.nan[i]
            } else {
                ptr::null()
            },
            n as u16,
            (*s).typlen[i],
            (*s).typbyval[i],
        );
    }
}
pub(super) unsafe fn batch_fill(s: *mut JoinSrc, err: *mut SiftErrBuf) -> c_int {
    unsafe {
        let mut n = 0usize;
        batch_start(s, &mut *err);
        return_on_error!(err, 0);
        while n < VEC_LEN {
            let c = merge_top(s, &mut *err);
            if err_failed(err) || c.is_null() {
                break;
            }
            let keep = (*s).vet.is_null() || vet_row((*s).vet, c, err);
            return_on_error!(err, 0);
            if keep {
                let r = (*c).row as usize;
                if !put_row_cols(s, ptr::addr_of_mut!((*s).out), (*c).b.views, r, n, err) {
                    return 0;
                }
                (*s).tag[n] = *(*c).b.tid.add(r);
                n += 1;
            }
            merge_pop(s, err);
            return_on_error!(err, 0);
        }
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            finish_out_vec(s, i, n);
        }
        n as c_int
    }
}
unsafe extern "C" fn par_gran_sink_cb(arg: *mut c_void, b: *const F2ScanBatch) {
    sift_pg_base::ffi_catch_or!((), {
        unsafe {
            pg_global::call(|eb| {
                let Some(bv) = crate::views::ScanBatchView::from_raw(b) else {
                    return SiftStatus::Ok;
                };
                let s = arg.cast::<JoinSrc>();
                let bn = bv.n();
                let words = bn.div_ceil(64).max(1);
                let gcx = (*s).gran.cx;
                (*s).par_tag =
                    host_alloc_in(gcx, bn.max(1) * size_of::<u64>(), 8, false).cast::<u64>();
                let bm_bytes = words * size_of::<u64>();
                for i in 0..((*s).in_r.ncols.max(0) as usize) {
                    let w = src_col_width((*s).in_r.col[i].r#type);
                    (*s).gran.data[i] =
                        host_alloc_in(gcx, bn.max(1) * w, SIFT_VEC_ALIGN, true).cast();
                    (*s).gran.valid[i] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                    (*s).gran.nan[i] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                    (*s).gran.has_nan[i] = false;
                }
                for m in 0..((*s).in_r.nmasks.max(0) as usize) {
                    (*s).gran.mbits[m] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                    (*s).gran.mvalid[m] = host_alloc_in(gcx, bm_bytes, 8, true).cast();
                }
                let mut n = 0usize;
                for r in 0..bn {
                    if !bv.is_live(r) {
                        continue;
                    }
                    if !put_row_cols(s, ptr::addr_of_mut!((*s).gran), bv.views_ptr(), r, n, eb) {
                        return err_status(eb);
                    }
                    *(*s).par_tag.add(n) = bv.tid(r).unwrap_or(0);
                    n += 1;
                }
                (*s).par_nrows = n as c_int;
                (*s).par_pos = 0;
                SiftStatus::Ok
            });
        }
    })
}
pub(super) unsafe fn par_batch_fill(s: *mut JoinSrc, err: *mut SiftErrBuf) -> c_int {
    unsafe {
        while (*s).par_pos >= (*s).par_nrows {
            let mut g = 0u32;
            let pref = morsel_next_impl(ptr::addr_of_mut!((*s).par_cur), (*s).par, &mut g);
            if pref.is_null() {
                return 0;
            }
            (*s).par_nrows = 0;
            (*s).par_pos = 0;
            let _ = sift_host_pg_mcxt_reset((*s).gran.cx, err);
            return_on_error!(err, 0);
            let _ = leaf::preaggregate::f2_store_scan_morsel(
                (*s).scan,
                pref.cast_mut().cast(),
                (par_gran_sink_cb as *const u8).cast_mut().cast(),
                s.cast(),
                g,
                1,
                &mut *err,
            );
            return_on_error!(err, 0);
        }
        batch_start(s, &mut *err);
        return_on_error!(err, 0);
        let p0 = (*s).par_pos as usize;
        let n = VEC_LEN.min(((*s).par_nrows as usize) - p0);
        let src_words = (p0 + n).div_ceil(64);
        let dst_words = n.div_ceil(64);
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            let w = src_col_width((*s).in_r.col[i].r#type);
            sift_pg_base::guard::copy_opt(
                (*s).gran.data[i].cast::<u8>().add(p0 * w),
                (*s).out.data[i].cast::<u8>(),
                n * w,
            );
            let _ = slice_bitmask_words(
                opt_slice((*s).gran.valid[i], src_words),
                p0,
                n,
                opt_slice_mut((*s).out.valid[i], dst_words),
            );
            if (*s).gran.has_nan[i]
                && slice_bitmask_words(
                    opt_slice((*s).gran.nan[i], src_words),
                    p0,
                    n,
                    opt_slice_mut((*s).out.nan[i], dst_words),
                )
            {
                (*s).out.has_nan[i] = true;
            }
            finish_out_vec(s, i, n);
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            let _ = slice_bitmask_words(
                opt_slice((*s).gran.mvalid[m], src_words),
                p0,
                n,
                opt_slice_mut((*s).out.mvalid[m], dst_words),
            );
            let _ = slice_bitmask_words(
                opt_slice((*s).gran.mbits[m], src_words),
                p0,
                n,
                opt_slice_mut((*s).out.mbits[m], dst_words),
            );
        }
        sift_pg_base::guard::copy_opt((*s).par_tag.add(p0), (*s).tag.as_mut_ptr(), n);
        (*s).par_pos += n as c_int;
        n as c_int
    }
}
