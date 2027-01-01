use crate::abi::vec::CSiftBatchSel;
use crate::c::sift_host_free;
use crate::views::SelView;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_pg_base::pg::mem::{alloc_typed_in, palloc_aligned_in_checked};
use sift_vec::{PIVOT_MAX_FILTERS, VEC_LEN, VEC_WORDS, pivot_transpose64};
/// Opaque C-ABI backing struct for `SiftFilterMasks` (`src/agg/filter/ffi.h`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterMasks {
    pub cx: *mut HostMemCtx,
    pub nfilters: c_int,
    pub n_raw: u16,
    pub rows_valid: bool,
    pub sliced: bool,
    pub active: [u64; VEC_WORDS],
    pub bits: *mut u64,
    pub base_bits: *mut u64,
    pub rows: *mut u64,
}
pub unsafe fn sift_batch_mask_copy(dst: *mut u64, bs: *const CSiftBatchSel) -> u32 {
    if dst.is_null() || bs.is_null() {
        return 0;
    }
    let (sel, out) = unsafe { (SelView::new(&*bs), crate::guard::opt_slice_mut(dst, VEC_WORDS)) };
    sel.copy_mask_to(out) as u32
}
pub unsafe fn sift_fmasks_create(
    cx: *mut HostMemCtx,
    nfilters: c_int,
) -> Result<*mut CSiftFilterMasks, sift_host::SiftError> {
    Ok(unsafe {
        let nf = nfilters.clamp(0, PIVOT_MAX_FILTERS as i32);
        let m = alloc_typed_in::<CSiftFilterMasks>(cx, 1, true)?;
        let slots = usize::try_from(nf.max(1)).unwrap_or(1);
        let bits_bytes = size_of::<u64>() * VEC_WORDS * slots;
        let rows_bytes = size_of::<u64>() * VEC_LEN;
        let bits =
            palloc_aligned_in_checked(cx, bits_bytes, 8, false).inspect_err(|_| sift_host_free(m))?.cast::<u64>();
        let rows = palloc_aligned_in_checked(cx, rows_bytes, 8, false)
            .inspect_err(|_| {
                sift_host_free(bits);
                sift_host_free(m);
            })?
            .cast::<u64>();
        let m = &mut *m;
        m.cx = cx;
        m.nfilters = nf;
        m.bits = bits;
        m.rows = rows;
        m
    })
}
pub unsafe fn sift_fmasks_eval_begin(
    m: *mut CSiftFilterMasks,
    bs: *const CSiftBatchSel,
    nfilters_out: &mut c_int,
    active_out: &mut *const u64,
    bits_out: &mut *mut u64,
) {
    unsafe {
        if m.is_null() || bs.is_null() {
            return;
        }
        let fm = &mut *m;
        fm.n_raw = (*bs).n_raw;
        sift_batch_mask_copy(fm.active.as_mut_ptr(), bs);
        *nfilters_out = fm.nfilters;

        *active_out = fm.active.as_ptr();

        *bits_out = fm.bits;
    }
}
pub unsafe fn sift_fmasks_eval_end(m: *mut CSiftFilterMasks) {
    if m.is_null() {
        return;
    }
    let fm = unsafe { &mut *m };
    fm.sliced = false;
    fm.rows_valid = false;
}
pub unsafe fn sift_fmasks_slice(m: *mut CSiftFilterMasks, bs: *const CSiftBatchSel) {
    unsafe {
        let result = (|| -> Result<(), sift_host::SiftError> {
            if m.is_null() || bs.is_null() {
                return Ok(());
            }
            let fm = &mut *m;
            fm.n_raw = (*bs).n_raw;
            let words = sift_batch_mask_copy(fm.active.as_mut_ptr(), bs) as usize;
            let slots = usize::try_from(fm.nfilters.max(1)).unwrap_or(1);
            let total_words = VEC_WORDS * slots;
            if !fm.sliced {
                if fm.base_bits.is_null() {
                    let nbytes = size_of::<u64>() * total_words;
                    fm.base_bits = palloc_aligned_in_checked(fm.cx, nbytes, 8, false)?.cast::<u64>();
                }
                crate::guard::copy_opt(fm.bits, fm.base_bits, total_words);
                fm.sliced = true;
            }
            let nf = usize::try_from(fm.nfilters.max(0)).unwrap_or(0);
            let base_all = crate::guard::opt_slice(fm.base_bits, total_words);
            let bits_all = crate::guard::opt_slice_mut(fm.bits, total_words);
            for f in 0..nf {
                let off = f * VEC_WORDS;
                let src = &base_all[off..off + VEC_WORDS];
                let dst = &mut bits_all[off..off + VEC_WORDS];
                for w in 0..words {
                    dst[w] = src[w] & fm.active[w];
                }
                if words < VEC_WORDS {
                    dst[words..VEC_WORDS].fill(0);
                }
            }
            fm.rows_valid = false;
            Ok(())
        })();
        sift_pg_base::pg::error::callback_result(result)
    }
}
pub unsafe extern "C" fn sift_fmasks_bits(m: *const CSiftFilterMasks, f: c_int) -> *const u64 {
    if m.is_null() || f < 0 {
        return ptr::null();
    }
    unsafe { (*m).bits.add((f as usize) * VEC_WORDS) }
}
pub unsafe fn sift_fmasks_rows(m: *mut CSiftFilterMasks) -> *const u64 {
    unsafe {
        if m.is_null() {
            return ptr::null();
        }
        let fm = &mut *m;
        if !fm.rows_valid {
            let n_raw = usize::from(fm.n_raw).min(VEC_LEN);
            let words = n_raw.div_ceil(64);
            let nf = usize::try_from(fm.nfilters.max(0)).unwrap_or(0);
            let bits = crate::guard::opt_slice(fm.bits, VEC_WORDS * nf.max(1));
            let rows = crate::guard::opt_slice_mut(fm.rows, VEC_LEN);
            for w in 0..words {
                let mut blk = [0u64; 64];
                for (f, slot) in blk.iter_mut().enumerate().take(nf.min(64)) {
                    *slot = bits[f * VEC_WORDS + w];
                }
                pivot_transpose64(&mut blk);
                rows[w * 64..(w + 1) * 64].copy_from_slice(&blk);
            }
            fm.rows_valid = true;
        }
        fm.rows
    }
}
pub unsafe fn sift_fmasks_union_rows(
    m: *const CSiftFilterMasks,
    clauses: u64,
    bs: *const CSiftBatchSel,
    out: *mut CSiftBatchSel,
) {
    unsafe {
        if m.is_null() || bs.is_null() || out.is_null() {
            return;
        }
        let (sel, dst) = (SelView::new(&*bs), &mut *out);
        let words = sel.words();
        let src_mask = sel.mask();
        dst.mask.fill(0);
        let mut c = clauses;
        while c != 0 {
            let f = c.trailing_zeros() as i32;
            c &= c - 1;
            let bits = sift_fmasks_bits(m, f);
            if bits.is_null() {
                continue;
            }
            let b_slice = crate::guard::opt_slice(bits, words);
            for w in 0..words {
                dst.mask[w] |= b_slice[w] & src_mask[w];
            }
        }
        let mut active = 0u32;
        for w in 0..words {
            active += dst.mask[w].count_ones();
        }
        dst.n_active = active as u16;
        dst.n_raw = sel.raw().n_raw;
        dst.all_active = dst.n_active == dst.n_raw;
        dst.has_sel = false;
    }
}
pub unsafe fn sift_fmasks_free(m: *mut CSiftFilterMasks) {
    if m.is_null() {
        return;
    }
    unsafe {
        for p in [(*m).bits.cast::<u8>(), (*m).base_bits.cast(), (*m).rows.cast(), m.cast()] {
            sift_pg_base::guard::free_opt(p);
        }
    }
}
