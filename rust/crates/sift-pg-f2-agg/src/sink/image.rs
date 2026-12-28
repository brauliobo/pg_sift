use crate::consts::ARRAY_END;
pub(crate) use crate::leaf::ops::{
    SiftF2ePgPullImageFinishArgs, sift_f2e_pg_pull_image_finish, sift_f2e_pg_pull_image_view,
    sift_f2e_pg_pull_read_and_patch_images,
};
use crate::sink::slice::make_strview;
use crate::source::predicate_sets::CSiftArrImg;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_pg_agg_exec::{CSiftStrView, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::abi::consts::SIFT_ARR_TEXT;
use sift_pg_table::col::api::{sift_arr_img_next, sift_arr_img_open};
use sift_vec::VEC_PAD;
const ARRAY_NULL: i32 = 1;
/// C-ABI mirror of `SiftStrCell` (`src/col/granule/granule.h`).
pub use sift_pg_base::abi::sift_types::CSiftStrCell;
#[derive(Copy, Clone, Debug)]
pub struct CPullImageView {
    pub n: u32,
    pub leaf: c_int,
    pub image_kind: u32,
    pub poison: *mut u64,
}
use sift_pg_agg_exec::sift_host_alloc_huge;
#[inline]
unsafe fn bit_set(bits: *mut u64, i: u32) {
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
    unsafe {
        let mut a = CSiftArrImg {
            p: ptr::null(),
            len: 0,
            pos: 0,
            idx: 0,
            nitems: 0,
            nullmap: ptr::null(),
            kind: 0,
        };
        let (mut ep, mut elen, mut v) = (ptr::null(), 0u32, 0i64);
        let _ = sift_arr_img_open(
            ptr::from_mut(&mut a).cast(),
            kind,
            img.p.cast::<u8>(),
            img.len,
        );
        let step = loop {
            let st =
                sift_arr_img_next(ptr::from_mut(&mut a).cast(), &mut ep, &mut elen, &mut v) as i32;
            if st <= ARRAY_END {
                break st;
            }
            if st != ARRAY_NULL {
                bit_set(valid, at);
                if kind == SIFT_ARR_TEXT {
                    *sval.add(at as usize) = make_strview(ep.cast::<c_char>(), elen);
                } else {
                    *ival.add(at as usize) = v;
                }
            }
            at += 1;
        };
        step == ARRAY_END
    }
}
unsafe fn load_pull_image_view(p: *mut c_void, g: c_int) -> CPullImageView {
    let mut iv = CPullImageView {
        n: 0,
        leaf: -1,
        image_kind: 0,
        poison: ptr::null_mut(),
    };
    unsafe { sift_f2e_pg_pull_image_view(p, g, &mut iv) };
    iv
}
pub unsafe fn sift_f2_pull_image_elems(
    p: *mut c_void,
    g: c_int,
    img: *const CSiftStrCell,
    tag: *const u8,
) {
    unsafe {
        if p.is_null() {
            return;
        }
        let iv = load_pull_image_view(p, g);
        let n = iv.n;
        let words = n.div_ceil(64);
        let text = iv.image_kind == SIFT_ARR_TEXT;
        use crate::common::host_alloc_typed;
        let (lengths, offsets, blocks, doc_valid) = (
            host_alloc_typed::<u32>(ptr::null_mut(), (n as usize) + 1, 4, true),
            host_alloc_typed::<u32>(ptr::null_mut(), (n as usize) + 1, 4, false),
            host_alloc_typed::<u32>(ptr::null_mut(), (words as usize) + 1, 4, false),
            host_alloc_typed::<u64>(ptr::null_mut(), (words as usize) + 1, 8, true),
        );
        if lengths.is_null() || offsets.is_null() || blocks.is_null() || doc_valid.is_null() {
            return;
        }
        let (imgs, tags) = (
            sift_pg_base::guard::opt_slice(img, n as usize),
            sift_pg_base::guard::opt_slice(tag, n as usize),
        );
        let mut total = 0u32;
        for r in 0..n as usize {
            *offsets.add(r) = total;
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
            let opened = tags[r] == 0
                && sift_arr_img_open(
                    ptr::from_mut(&mut a).cast(),
                    iv.image_kind,
                    imgs[r].p.cast::<u8>(),
                    imgs[r].len,
                );
            if !opened || a.nitems > u32::MAX - total {
                bit_set(iv.poison, r as u32);
                continue;
            }
            bit_set(doc_valid, r as u32);
            *lengths.add(r) = a.nitems;
            total += a.nitems;
        }
        *offsets.add(n as usize) = total;
        for b in 0..=words {
            let idx = (b.saturating_mul(64)).min(n) as usize;
            *blocks.add(b as usize) = *offsets.add(idx);
        }
        let elem_w = if text {
            size_of::<CSiftStrView>()
        } else {
            size_of::<i64>()
        };
        let data_bytes = (total as usize).max(1) * elem_w + VEC_PAD;
        let valid_bytes = ((total as usize).div_ceil(64) + 1) * size_of::<u64>();
        let mut eb = sift_abi::SiftErrBuf::default();
        let data = sift_host_alloc_huge(ptr::null_mut(), data_bytes, 64, true, &mut eb);
        let valid =
            sift_host_alloc_huge(ptr::null_mut(), valid_bytes, 8, true, &mut eb).cast::<u64>();
        if data.is_null() || valid.is_null() {
            return;
        }
        for (r, img_cell) in imgs.iter().enumerate().take(n as usize) {
            let is_doc = ((*doc_valid.add(r >> 6)) >> (r & 63)) & 1 != 0;
            if is_doc {
                let at = *offsets.add(r);
                if !put_elems(
                    img_cell,
                    iv.image_kind,
                    at,
                    data.cast::<i64>(),
                    data.cast::<CSiftStrView>(),
                    valid,
                ) {
                    bit_set(iv.poison, r as u32);
                }
            }
        }
        let child_type = if text { SVEC_STRVIEW } else { SVEC_I64 };
        sift_f2e_pg_pull_image_finish(SiftF2ePgPullImageFinishArgs {
            p,
            g,
            n,
            total,
            doc_valid,
            blocks,
            lengths,
            offsets,
            data,
            valid,
            child_type,
        });
    }
}
pub unsafe fn sift_f2_pull_image_group(p: *mut c_void, g: c_int) {
    unsafe {
        if p.is_null() {
            return;
        }
        let iv = load_pull_image_view(p, g);
        let nalloc = (iv.n as usize).max(1);
        let img: *mut CSiftStrCell =
            crate::common::host_alloc_typed(ptr::null_mut(), nalloc, 8, false);
        let tag: *mut u8 = crate::common::host_alloc_typed(ptr::null_mut(), nalloc, 1, false);
        if img.is_null() || tag.is_null() {
            return;
        }
        sift_f2e_pg_pull_read_and_patch_images(
            p,
            iv.leaf,
            img,
            tag,
            SiftErrBuf::uninit_header().as_mut_ptr(),
        );
        sift_f2_pull_image_elems(p, g, img, tag);
    }
}
