//! C-ABI FFI cutover for `src/col/f2/sink/ext_image.c` (`col/f2/sink/ext_int.h`):
//! - `sift_f2_pull_image_elems`
//! - `sift_f2_pull_image_group`

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_pull_image_finish, sift_f2e_pg_pull_image_view,
    sift_f2e_pg_pull_read_and_patch_images,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_vec::VEC_PAD;

use crate::agg_exec_f2_ffi::{CSiftStrView, SVEC_I64, SVEC_STRVIEW};
use crate::am_table_ffi::col_api::sift_arr_img_next;
use crate::am_table_ffi::col_api::sift_arr_img_open;
use crate::f2e_f2agg_ffi::pred_ext::CSiftArrImg;
use crate::r3_f2as_ffi::sink_ext_slice::make_strview;
use sift_abi::SiftErrBuf;

const SIFT_ARR_TEXT: u32 = 1;
use crate::f2::agg::consts::SIFT_ARR_END;
const SIFT_ARR_NULL: i32 = 1;

/// C-ABI mirror of `SiftStrCell` (`src/col/granule/granule.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftStrCell {
    pub p: *const c_char,
    pub len: u32,
    pub isnull: bool,
}

/// Extracted `SiftF2Pull` fields for image-array group decoding.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPullImageView {
    pub n: u32,
    pub leaf: c_int,
    pub image_kind: u32,
    pub poison: *mut u64,
}

unsafe extern "C" {
    fn sift_host_alloc_huge(
        cx: *mut sift_abi::HostMemCtx,
        bytes: usize,
        align: usize,
        zero: bool,
        err: *mut sift_abi::SiftErrBuf,
    ) -> *mut c_void;

}

#[inline]
unsafe fn bit_set(bits: *mut u64, i: u32) {
    // SAFETY: caller guarantees `i >> 6` is within `bits`.
    unsafe { *bits.add((i >> 6) as usize) |= 1u64 << (i & 63) };
}

unsafe fn put_elems(
    img: &CSiftStrCell,
    kind: u32,
    mut at: u32,
    ival: *mut i64,
    sval: *mut CSiftStrView,
    valid: *mut u64,
) -> bool {
    let mut a = CSiftArrImg {
        p: ptr::null(),
        len: 0,
        pos: 0,
        idx: 0,
        nitems: 0,
        nullmap: ptr::null(),
        kind: 0,
    };
    let mut ep: *const u8 = ptr::null();
    let mut elen = 0u32;
    let mut v = 0i64;
    // SAFETY: opens array image.
    let _ = unsafe {
        sift_arr_img_open(
            ptr::from_mut(&mut a).cast(),
            kind,
            img.p.cast::<u8>(),
            img.len,
        )
    };
    let step = loop {
        // SAFETY: steps through image elements.
        let st =
            unsafe { sift_arr_img_next(ptr::from_mut(&mut a).cast(), &mut ep, &mut elen, &mut v) }
                as i32;
        if st <= SIFT_ARR_END {
            break st;
        }
        if st != SIFT_ARR_NULL {
            // SAFETY: `at` is within allocated element range.
            unsafe { bit_set(valid, at) };
            if kind == SIFT_ARR_TEXT {
                // SAFETY: `at` is within `sval`.
                unsafe { *sval.add(at as usize) = make_strview(ep.cast::<c_char>(), elen) };
            } else {
                // SAFETY: `at` is within `ival`.
                unsafe { *ival.add(at as usize) = v };
            }
        }
        at += 1;
    };
    step == SIFT_ARR_END
}

unsafe fn load_pull_image_view(p: *mut c_void, g: c_int) -> CPullImageView {
    let mut iv = CPullImageView {
        n: 0,
        leaf: -1,
        image_kind: 0,
        poison: ptr::null_mut(),
    };
    // SAFETY: non-throwing accessor.
    unsafe { sift_f2e_pg_pull_image_view(p, g, &mut iv) };
    iv
}

/// Decodes elements from detoasted array images `img[0..p->n]` for pull group `g`
/// (`sift_f2_pull_image_elems`).
///
/// # Safety
/// `p`, `img`, and `tag` must be valid for `p->n` rows.
pub unsafe fn sift_f2_pull_image_elems(
    p: *mut c_void,
    g: c_int,
    img: *const CSiftStrCell,
    tag: *const u8,
) {
    if p.is_null() {
        return;
    }
    // SAFETY: non-throwing accessor.
    let iv = unsafe { load_pull_image_view(p, g) };
    let n = iv.n;
    let words = n.div_ceil(64);
    let text = iv.image_kind == SIFT_ARR_TEXT;

    use crate::f2::agg::common::host_alloc_typed;
    // SAFETY: allocates group layout buffers in `CurrentMemoryContext`.
    let (lengths, offsets, blocks, doc_valid) = unsafe {
        (
            host_alloc_typed::<u32>(ptr::null_mut(), (n as usize) + 1, 4, true),
            host_alloc_typed::<u32>(ptr::null_mut(), (n as usize) + 1, 4, false),
            host_alloc_typed::<u32>(ptr::null_mut(), (words as usize) + 1, 4, false),
            host_alloc_typed::<u64>(ptr::null_mut(), (words as usize) + 1, 8, true),
        )
    };
    if lengths.is_null() || offsets.is_null() || blocks.is_null() || doc_valid.is_null() {
        return;
    }

    // SAFETY: caller guarantees `img` holds `n as usize` readable elements when non-null.
    let imgs = unsafe { crate::guard::opt_slice(img, n as usize) };
    // SAFETY: caller guarantees `tag` holds `n as usize` readable elements when non-null.
    let tags = unsafe { crate::guard::opt_slice(tag, n as usize) };

    let mut total = 0u32;
    for r in 0..n as usize {
        // SAFETY: `r <= n` within `offsets`.
        unsafe { *offsets.add(r) = total };
        if tags[r] == 0 && imgs[r].isnull {
            continue;
        }
        let mut a = CSiftArrImg {
            p: ptr::null(),
            len: 0,
            pos: 0,
            idx: 0,
            nitems: 0,
            nullmap: ptr::null(),
            kind: 0,
        };
        // SAFETY: inspects array image header.
        let opened = tags[r] == 0
            && unsafe {
                sift_arr_img_open(
                    ptr::from_mut(&mut a).cast(),
                    iv.image_kind,
                    imgs[r].p.cast::<u8>(),
                    imgs[r].len,
                )
            };
        if !opened || a.nitems > u32::MAX - total {
            // SAFETY: sets poison bit `r`.
            unsafe { bit_set(iv.poison, r as u32) };
            continue;
        }
        // SAFETY: sets `doc_valid` bit `r` and `lengths[r]`.
        unsafe {
            bit_set(doc_valid, r as u32);
            *lengths.add(r) = a.nitems;
        }
        total += a.nitems;
    }
    // SAFETY: `n` is within `offsets`.
    unsafe { *offsets.add(n as usize) = total };
    for b in 0..=words {
        let idx = (b.saturating_mul(64)).min(n) as usize;
        // SAFETY: `b <= words` and `idx <= n`.
        unsafe { *blocks.add(b as usize) = *offsets.add(idx) };
    }

    let elem_w = if text {
        size_of::<CSiftStrView>()
    } else {
        size_of::<i64>()
    };
    let data_bytes = (total as usize).max(1) * elem_w + VEC_PAD;
    let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
    let mut eb = sift_abi::SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc_huge` wraps `MCXT_ALLOC_HUGE | MCXT_ALLOC_ZERO` in `SIFT_HOST_TRY`.
    let data = unsafe { sift_host_alloc_huge(ptr::null_mut(), data_bytes, 64, true, &mut eb) };
    // SAFETY: allocates huge zeroed validity bitmap.
    let valid = unsafe { sift_host_alloc_huge(ptr::null_mut(), valid_bytes, 8, true, &mut eb) }
        .cast::<u64>();
    if data.is_null() || valid.is_null() {
        return;
    }

    for (r, img_cell) in imgs.iter().enumerate().take(n as usize) {
        // SAFETY: `(r >> 6)` is within `doc_valid`.
        let is_doc = (unsafe { *doc_valid.add(r >> 6) } >> (r & 63)) & 1 != 0;
        if is_doc {
            // SAFETY: `r < n` within `offsets`.
            let at = unsafe { *offsets.add(r) };
            // SAFETY: decodes elements of `img_cell` into `data` starting at `at`.
            if !unsafe {
                put_elems(
                    img_cell,
                    iv.image_kind,
                    at,
                    data.cast::<i64>(),
                    data.cast::<CSiftStrView>(),
                    valid,
                )
            } {
                // SAFETY: marks row `r` poison.
                unsafe { bit_set(iv.poison, r as u32) };
            }
        }
    }

    let child_type = if text { SVEC_STRVIEW } else { SVEC_I64 };
    // SAFETY: writes layout fields onto `p->grp[g]`.
    unsafe {
        sift_f2e_pg_pull_image_finish(
            p, g, n, total, doc_valid, blocks, lengths, offsets, data, valid, child_type,
        );
    }
}

/// Reads granule image strings + tags, applies col_delta patches, and decodes elements
/// (`sift_f2_pull_image_group`).
///
/// # Safety
/// `p` must be a valid `SiftF2Pull`.
pub unsafe fn sift_f2_pull_image_group(p: *mut c_void, g: c_int) {
    if p.is_null() {
        return;
    }
    // SAFETY: non-throwing accessor.
    let iv = unsafe { load_pull_image_view(p, g) };
    let nalloc = (iv.n as usize).max(1);
    // SAFETY: allocates `img` and `tag` scratch buffers in `CurrentMemoryContext`.
    let img: *mut CSiftStrCell = unsafe {
        crate::f2::agg::compat::f2e_f2agg_ffi::host_alloc_typed(ptr::null_mut(), nalloc, 8, false)
    };
    // SAFETY: allocates `tag` scratch buffer.
    let tag: *mut u8 = unsafe {
        crate::f2::agg::compat::f2e_f2agg_ffi::host_alloc_typed(ptr::null_mut(), nalloc, 1, false)
    };
    if img.is_null() || tag.is_null() {
        return;
    }
    // SAFETY: PG_TRY-guarded C hook reads granule strings/tags and applies col_delta patches.
    unsafe {
        sift_f2e_pg_pull_read_and_patch_images(
            p,
            iv.leaf,
            img,
            tag,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        )
    };
    // SAFETY: decodes elements into `p->grp[g]`.
    unsafe { sift_f2_pull_image_elems(p, g, img, tag) };
}
