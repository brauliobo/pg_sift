use super::{
    SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT,
    host_alloc_in, host_grow_copy,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_col_am::filter::{
    copy_page_offmask, filter_extract_block, filter_sb_has_tid, set_tbm_offsets,
};
const FILTER_INIT_CAP: i64 = 64;
pub use sift_pg_base::abi::engine::{SiftFilter, SiftFilterSB};
#[inline]
const fn block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}
#[inline]
const fn key_block(key: u64) -> u32 {
    (key >> 16) as u32
}
pub unsafe fn grow_c_array<T>(
    mcxt: *mut sift_abi::HostMemCtx,
    ptr: &mut *mut T,
    len: usize,
    new_cap: usize,
) -> bool {
    let old_bytes = if ptr.is_null() {
        0
    } else {
        len * size_of::<T>()
    };
    let new_bytes = new_cap * size_of::<T>();
    let grown =
        unsafe { host_grow_copy(mcxt, (*ptr).cast(), old_bytes, new_bytes, align_of::<T>()) }
            .cast::<T>();
    if grown.is_null() {
        return false;
    }
    *ptr = grown;
    true
}
#[inline]
pub unsafe fn host_alloc_typed<T>(
    mcxt: *mut sift_abi::HostMemCtx,
    count: usize,
    zero: bool,
) -> *mut T {
    unsafe { host_alloc_in(mcxt, count * size_of::<T>(), align_of::<T>(), zero) }.cast::<T>()
}
unsafe fn append_slot<'a, T>(
    mcxt: *mut HostMemCtx,
    ptr: &'a mut *mut T,
    len: &mut i64,
    cap: &mut i64,
    val: T,
) -> Option<&'a mut T> {
    unsafe {
        if *len == *cap {
            let new_cap = cap.saturating_mul(2).max(FILTER_INIT_CAP);
            if !(grow_c_array(mcxt, ptr, *len as usize, new_cap as usize)) {
                return None;
            }
            *cap = new_cap;
        }
        let idx = *len as usize;
        *len += 1;
        let slot = &mut *ptr.add(idx);
        *slot = val;
        Some(slot)
    }
}
unsafe fn open_sb(f: &mut SiftFilter, sb: u32) -> Option<&mut SiftFilterSB> {
    unsafe {
        if f.nsb > 0 {
            let last = &mut *f.sb.add((f.nsb - 1) as usize);
            if last.sb == sb {
                return Some(last);
            }
        }
        let init = SiftFilterSB {
            sb,
            row: f.nrow as u32,
            pages: [0; SIFT_PAGEMASK_WORDS],
            lossy: [0; SIFT_PAGEMASK_WORDS],
        };
        append_slot(f.mcxt, &mut f.sb, &mut f.nsb, &mut f.capsb, init)
    }
}
fn new_row(f: &mut SiftFilter) -> Option<&mut [u64; SIFT_OFFMASK_WORDS]> {
    unsafe {
        append_slot(
            f.mcxt,
            &mut f.row,
            &mut f.nrow,
            &mut f.caprow,
            [0; SIFT_OFFMASK_WORDS],
        )
    }
}
pub unsafe extern "C" fn sift_filter_create(mcxt: *mut HostMemCtx) -> *mut SiftFilter {
    unsafe {
        let f_ptr = host_alloc_typed::<SiftFilter>(mcxt, 1, true);
        let Some(f) = f_ptr.as_mut() else {
            return ptr::null_mut();
        };
        f.mcxt = mcxt;
        f.capsb = FILTER_INIT_CAP;
        f.caprow = FILTER_INIT_CAP;
        f.sb = host_alloc_typed::<SiftFilterSB>(mcxt, FILTER_INIT_CAP as usize, false);
        f.row =
            host_alloc_typed::<[u64; SIFT_OFFMASK_WORDS]>(mcxt, FILTER_INIT_CAP as usize, false);
        f_ptr
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_filter_add_tbm_page(
    f: *mut SiftFilter,
    blockno: u32,
    lossy_in: bool,
    offs: *const u16,
    n: i32,
    maxbytes: u64,
) {
    unsafe {
        let Some(filt) = f.as_mut() else {
            return;
        };
        let row_bytes = size_of::<[u64; SIFT_OFFMASK_WORDS]>() as u64;
        let maxrows = (maxbytes / row_bytes).min(u64::from(u32::MAX)) as i64;
        let lossy = lossy_in || filt.nrow >= maxrows;
        if !lossy && n <= 0 {
            return;
        }
        let page = (blockno as usize) & (SIFT_SB_PAGES - 1);
        let bit = 1u64 << (page & 63);
        let Some(fs) = open_sb(filt, block_sb(blockno)) else {
            return;
        };
        if let Some(pw) = fs.pages.get_mut(page / 64) {
            *pw |= bit;
        }
        if lossy {
            if let Some(lw) = fs.lossy.get_mut(page / 64) {
                *lw |= bit;
            }
            filt.lossy_pages += 1;
            return;
        }
        let (Some(row), offs_sl) = (new_row(filt), opt_slice(offs, n.max(0) as usize)) else {
            return;
        };
        set_tbm_offsets(row, offs_sl);
        filt.exact_pages += 1;
        filt.tuples += offs_sl.len() as i64;
    }
}
pub unsafe extern "C" fn sift_filter_add_page(f: *mut SiftFilter, blk: u32, offmask: *const u64) {
    unsafe {
        let (Some(filt), Some(mask_arr)) = (
            f.as_mut(),
            offmask.cast::<[u64; SIFT_OFFMASK_WORDS]>().as_ref(),
        ) else {
            return;
        };
        let page = (blk as usize) & (SIFT_SB_PAGES - 1);
        let Some(fs) = open_sb(filt, block_sb(blk)) else {
            return;
        };
        fs.pages[page / 64] |= 1u64 << (page & 63);
        let Some(row) = new_row(filt) else {
            return;
        };
        filt.tuples += copy_page_offmask(row, mask_arr);
        filt.exact_pages += 1;
    }
}
pub unsafe extern "C" fn sift_filter_sb(f: *const SiftFilter, sb: u32) -> *const SiftFilterSB {
    unsafe {
        let Some(filt) = f.as_ref() else {
            return ptr::null();
        };
        let sbs = opt_slice(filt.sb, filt.nsb.max(0) as usize);
        match sbs.binary_search_by_key(&sb, |e| e.sb) {
            Ok(idx) => &raw const sbs[idx],
            Err(_) => ptr::null(),
        }
    }
}
pub unsafe fn sift_filter_has(f: *const SiftFilter, key: u64) -> bool {
    unsafe {
        let Some(filt) = f.as_ref() else {
            return false;
        };
        let blk = key_block(key);
        let (sbs, rows) = (
            opt_slice(filt.sb, filt.nsb.max(0) as usize),
            opt_slice(filt.row, filt.nrow.max(0) as usize),
        );
        let Ok(idx) = sbs.binary_search_by_key(&block_sb(blk), |e| e.sb) else {
            return false;
        };
        let fs = &sbs[idx];
        let page = (blk as usize) & (SIFT_SB_PAGES - 1);
        filter_sb_has_tid(
            &fs.pages,
            &fs.lossy,
            fs.row,
            rows,
            page,
            (key & 0xFFFF) as usize,
        )
    }
}
pub unsafe extern "C" fn sift_filter_block(
    f: *const SiftFilter,
    fs: *const SiftFilterSB,
    b: i32,
    out: *mut [u64; SIFT_OFFMASK_WORDS],
) {
    unsafe {
        let (Some(filt), Some(sb), out_sl) =
            (f.as_ref(), fs.as_ref(), opt_slice_mut(out, SIFT_BLK_PAGES))
        else {
            return;
        };
        if out_sl.is_empty() {
            return;
        }
        let rows = opt_slice(filt.row, filt.nrow.max(0) as usize);
        filter_extract_block(
            &sb.pages,
            &sb.lossy,
            sb.row,
            rows,
            b as usize,
            SIFT_BLK_PAGES,
            out_sl,
        );
    }
}
