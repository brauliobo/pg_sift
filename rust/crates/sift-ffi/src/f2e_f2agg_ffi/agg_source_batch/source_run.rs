//! Rust migration of `src/col/f2/agg/source.c` (part 2):
//! store-scan cursor heap, row materialization, and serial/parallel batch fill.

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_STRVIEW};
use sift_abi::col::SIFT_COLTAG_UNSURE;
use sift_abi::format::SIFT_KEY_ORDER_MAX;
use sift_abi::pg::{INVALID_BLOCK_NUMBER, NUMERICOID};
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_f2_agg::scan::source_merge::{compare_sort_keys, slice_bitmask_words};
use sift_vec::{VEC_LEN, VEC_WORDS};

use super::bridge::{agg_in_vec, morsel_next_impl};
use super::source::{Cursor, HeapVet, JoinSrc, SrcCols, src_col_width};
use crate::agg_exec_f2_ffi::CSiftStrView;
use crate::agg_exec_f2_ffi::f2_proj::CSiftPartDesc;
use crate::f2_part_l0_ffi::zone_verdict::SiftColDef;
use crate::f2d_storage_ffi::abi_structs::CSiftF2Store;
use crate::f2e_f2agg_ffi::colstat::sift_agg_vet_f2_row;
use crate::f2e_f2agg_ffi::host_alloc_in;
use crate::f2e_f2agg_ffi::pred::CColView;
use crate::f2e_f2agg_ffi::scan_fill_ffi::pg_scan_host::{
    pg_list_len, pg_list_nth, sift_host_pg_mcxt_reset, sift_pg_src_store_op,
};
use crate::f2e_f2agg_ffi::scan_fill_ffi::{CSiftF2Batch, SIFT_VEC_ALIGN, text_view_at};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_f2_fm_ffi::core_ext_vis::{sift_rs_vis_f2_desc, sift_vis_f2_begin};
use crate::r3_f2_pc_ffi::pg_rs_call;
use crate::r3_f2as_ffi::agg_datum_sink::sift_r3_rs_f2_table_datum;
use crate::r3_f2as_ffi::{err_failed, err_status};

unsafe fn vet_row(v: *mut HeapVet, c: *mut Cursor, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `v` and `c` are valid.
    unsafe {
        let addr = *(*c).b.tid.add((*c).row as usize);
        let blk = (addr >> 16) as u32;
        if blk != (*c).vm_blk
            && ((*c).b.part.is_null()
                || (*c).guard.part_gen != (*(*c).b.part.cast::<CSiftPartDesc>()).part_gen)
        {
            let _ = sift_rs_vis_f2_desc(ptr::addr_of_mut!((*c).guard), (*c).b.part, err);
            if err_failed(err) {
                return false;
            }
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

unsafe fn cursor_advance(c: *mut Cursor, err: *mut SiftErrBuf) -> bool {
    // SAFETY: `c` is valid.
    unsafe {
        loop {
            (*c).row += 1;
            while (*c).row < (*c).b.n {
                let r = (*c).row as usize;
                if ((*(*c).b.live.add(r >> 6) >> (r & 63)) & 1) != 0 {
                    return true;
                }
                (*c).row += 1;
            }
            let more = !sift_pg_src_store_op(
                2,
                (*c).part,
                false,
                ptr::addr_of_mut!((*c).b).cast(),
                0,
                0,
                ptr::null(),
                ptr::null_mut(),
                err,
            )
            .is_null();
            if err_failed(err) || !more {
                return false;
            }
            (*c).row = -1;
        }
    }
}

unsafe fn cur_before(st: &CSiftF2Store, a: &Cursor, b: &Cursor) -> bool {
    // SAFETY: `st.key_cols` covers `st.nkey` and both cursors hold active rows.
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
    // SAFETY: `heap` has room for `idx + 1`.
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
    // SAFETY: `heap` covers `len`.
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

unsafe fn cursor_start(s: *mut JoinSrc, part: *mut c_void, err: *mut SiftErrBuf) {
    // SAFETY: `s` and `part` are valid.
    unsafe {
        let c = host_alloc_in(
            (*s).run_cx.cast::<HostMemCtx>(),
            size_of::<Cursor>(),
            8,
            true,
        )
        .cast::<Cursor>();
        if c.is_null() {
            return;
        }
        (*c).part = part;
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
    // SAFETY: `s` is valid.
    unsafe {
        let cur_len = pg_list_len((*s).run, err) as c_int;
        if (*s).next_part == cur_len {
            let _ = sift_host_pg_mcxt_reset((*s).run_cx, err);
            if err_failed(err) {
                return false;
            }
            (*s).run = sift_pg_src_store_op(
                1,
                (*s).scan,
                (*s).sorted,
                ptr::null_mut(),
                0,
                0,
                ptr::null(),
                ptr::null_mut(),
                err,
            );
            if err_failed(err) {
                return false;
            }
            (*s).next_part = 0;
            let nlen = pg_list_len((*s).run, err);
            (*s).heap_of = host_alloc_in(
                (*s).run_cx.cast::<HostMemCtx>(),
                nlen.max(1) * size_of::<*mut Cursor>(),
                8,
                false,
            )
            .cast::<*mut Cursor>();
            if (*s).run.is_null() {
                return false;
            }
        }
        let rlen = pg_list_len((*s).run, err) as c_int;
        loop {
            let idx = (*s).next_part;
            (*s).next_part += 1;
            let part = pg_list_nth((*s).run, idx as usize, err);
            cursor_start(s, part, err);
            if err_failed(err) {
                return false;
            }
            if !((*s).sorted && (*s).next_part < rlen) {
                break;
            }
        }
        true
    }
}

unsafe fn merge_top(s: *mut JoinSrc, err: *mut SiftErrBuf) -> *mut Cursor {
    // SAFETY: `s` is valid.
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
    // SAFETY: `s.nheap > 0`.
    unsafe {
        let c = *(*s).heap_of;
        if !cursor_advance(c, err) {
            if err_failed(err) {
                return;
            }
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
    // SAFETY: `s`, `o`, `cv` are valid.
    unsafe {
        let ic = &(*s).in_r.col[i];
        let leaf = *(*s).leaf.add(i) as usize;
        if ic.r#type == SVEC_DATUM {
            let mut d = 0usize;
            let mut ok = false;
            let defs = (*(*(*s).store).schema).cols.cast::<SiftColDef>();
            let _ = sift_r3_rs_f2_table_datum(
                defs.add(leaf),
                ic.typid,
                (*s).typlen[i],
                (*s).bare[i],
                cv,
                r as c_int,
                (*o).cx.cast::<HostMemCtx>(),
                &mut d,
                &mut ok,
                err,
            );
            if err_failed(err) {
                return;
            }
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
                let _ = sift_pg_src_store_op(
                    8,
                    (*defs.add(leaf)).name.cast_mut().cast(),
                    false,
                    ptr::null_mut(),
                    0,
                    0,
                    ptr::null(),
                    ptr::null_mut(),
                    err,
                );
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
                    let own =
                        host_alloc_in((*o).cx.cast::<HostMemCtx>(), sv.len as usize, 1, false)
                            .cast::<c_char>();
                    if !own.is_null() {
                        ptr::copy_nonoverlapping(sv.u.ptr, own, sv.len as usize);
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
    // SAFETY: `o` and `cv` are valid.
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
    // SAFETY: `s`, `dst`, `views` cover all configured leaves.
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
            if err_failed(err) {
                return false;
            }
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            put_mask(dst, m, &*views.add(*(*s).mask_leaf.add(m) as usize), r, n);
        }
        true
    }
}

unsafe fn batch_start(s: *mut JoinSrc, err: *mut SiftErrBuf) {
    // SAFETY: `s` is valid.
    unsafe {
        let _ = sift_host_pg_mcxt_reset((*s).out.cx, err);
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            ptr::write_bytes((*s).out.valid[i], 0, VEC_WORDS);
            ptr::write_bytes((*s).out.nan[i], 0, VEC_WORDS);
            (*s).out.has_nan[i] = false;
        }
        for m in 0..((*s).in_r.nmasks.max(0) as usize) {
            ptr::write_bytes((*s).out.mbits[m], 0, VEC_WORDS);
            ptr::write_bytes((*s).out.mvalid[m], 0, VEC_WORDS);
        }
    }
}

#[inline]
unsafe fn finish_out_vec(s: *mut JoinSrc, i: usize, n: usize) {
    // SAFETY: `i < (*s).in_r.ncols`.
    unsafe {
        (*s).vec[i] = agg_in_vec(
            &(*s).in_r.col[i],
            (*s).out.data[i],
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
    // SAFETY: `s` is valid.
    unsafe {
        let mut n = 0usize;
        batch_start(s, err);
        if err_failed(err) {
            return 0;
        }
        while n < VEC_LEN {
            let c = merge_top(s, err);
            if err_failed(err) || c.is_null() {
                break;
            }
            let keep = (*s).vet.is_null() || vet_row((*s).vet, c, err);
            if err_failed(err) {
                return 0;
            }
            if keep {
                let r = (*c).row as usize;
                if !put_row_cols(s, ptr::addr_of_mut!((*s).out), (*c).b.views, r, n, err) {
                    return 0;
                }
                (*s).tag[n] = *(*c).b.tid.add(r);
                n += 1;
            }
            merge_pop(s, err);
            if err_failed(err) {
                return 0;
            }
        }
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            finish_out_vec(s, i, n);
        }
        n as c_int
    }
}

unsafe extern "C" fn par_gran_sink_cb(arg: *mut c_void, b: *const CSiftF2Batch) {
    // SAFETY: invoked from `sift_f2_store_scan_morsel`; `pg_rs_call` catches PG errors cleanly.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            let s = arg.cast::<JoinSrc>();
            let bn = (*b).n.max(0) as usize;
            let words = bn.div_ceil(64).max(1);
            let gcx = (*s).gran.cx.cast::<HostMemCtx>();
            (*s).par_tag = host_alloc_in(gcx, bn.max(1) * size_of::<u64>(), 8, false).cast::<u64>();
            let bm_bytes = words * size_of::<u64>();
            for i in 0..((*s).in_r.ncols.max(0) as usize) {
                let w = src_col_width((*s).in_r.col[i].r#type);
                (*s).gran.data[i] = host_alloc_in(gcx, bn.max(1) * w, SIFT_VEC_ALIGN, true);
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
                if ((*(*b).live.add(r >> 6) >> (r & 63)) & 1) == 0 {
                    continue;
                }
                if !put_row_cols(s, ptr::addr_of_mut!((*s).gran), (*b).views, r, n, eb) {
                    return err_status(eb);
                }
                *(*s).par_tag.add(n) = *(*b).tid.add(r);
                n += 1;
            }
            (*s).par_nrows = n as c_int;
            (*s).par_pos = 0;
            SiftStatus::Ok
        });
    }
}

pub(super) unsafe fn par_batch_fill(s: *mut JoinSrc, err: *mut SiftErrBuf) -> c_int {
    // SAFETY: `s` and `s.par` are valid.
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
            if err_failed(err) {
                return 0;
            }
            let _ = sift_pg_src_store_op(
                4,
                (*s).scan,
                false,
                pref.cast_mut().cast(),
                g,
                1,
                par_gran_sink_cb as *const c_void,
                s.cast(),
                err,
            );
            if err_failed(err) {
                return 0;
            }
        }
        batch_start(s, err);
        if err_failed(err) {
            return 0;
        }
        let p0 = (*s).par_pos as usize;
        let n = VEC_LEN.min(((*s).par_nrows as usize) - p0);
        let src_words = (p0 + n).div_ceil(64);
        let dst_words = n.div_ceil(64);
        for i in 0..((*s).in_r.ncols.max(0) as usize) {
            let w = src_col_width((*s).in_r.col[i].r#type);
            ptr::copy_nonoverlapping(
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
        ptr::copy_nonoverlapping((*s).par_tag.add(p0), (*s).tag.as_mut_ptr(), n);
        (*s).par_pos += n as c_int;
        n as c_int
    }
}
