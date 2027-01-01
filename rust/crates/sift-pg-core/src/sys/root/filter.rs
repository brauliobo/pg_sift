use super::{
    HostArray, SIFT_BLK_PAGES, SIFT_OFFMASK_WORDS, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SB_SHIFT, host_alloc_in,
};
use crate::guard::{opt_slice, opt_slice_mut};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_col_am::filter::{copy_page_offmask, filter_extract_block, filter_sb_has_tid, set_tbm_offsets};
use sift_host::SiftError;

pub use sift_pg_base::abi::engine::{SiftFilter, SiftFilterSB};
#[inline]
const fn block_sb(blk: u32) -> u32 {
    blk >> SIFT_SB_SHIFT
}
#[inline]
const fn key_block(key: u64) -> u32 {
    (key >> 16) as u32
}
#[inline]
pub unsafe fn host_alloc_typed<T>(mcxt: *mut sift_abi::HostMemCtx, count: usize, zero: bool) -> *mut T {
    if count == 0 {
        return ptr::null_mut();
    }
    unsafe { host_alloc_in(mcxt, count * size_of::<T>(), align_of::<T>(), zero) }.cast::<T>()
}
impl<'a, T> HostArray<'a, T> {
    /// The capacity is the number of slots owned by this filter.
    unsafe fn append_slot(mut self, cap: &mut i64, val: T) -> Result<&'a mut T, SiftError> {
        self.reserve_one(cap)?;
        unsafe {
            let slot = self.storage.add(self.len);
            slot.write(val);
            Ok(&mut *slot)
        }
    }
}
#[derive(Debug)]
pub struct FilterBuilder<'a>(&'a mut SiftFilter);
impl<'a> FilterBuilder<'a> {
    /// # Safety
    /// The filter owns both arrays in a live memory context throughout this borrow.
    pub unsafe fn borrow(f: &'a mut SiftFilter) -> Self {
        Self(f)
    }
    fn open_sb(&mut self, sb: u32) -> Result<usize, SiftError> {
        let f = &mut *self.0;
        unsafe {
            if f.nsb > 0 {
                let last = &*f.sb.add((f.nsb - 1) as usize);
                if last.sb == sb {
                    return Ok(f.nsb as usize - 1);
                }
            }
            let init = SiftFilterSB {
                sb,
                row: f.nrow as u32,
                pages: [0; SIFT_PAGEMASK_WORDS],
                lossy: [0; SIFT_PAGEMASK_WORDS],
            };
            HostArray::borrow(f.mcxt, &mut f.sb, f.nsb as usize).append_slot(&mut f.capsb, init)?;
            f.nsb += 1;
            Ok(f.nsb as usize - 1)
        }
    }
    fn new_row(&mut self) -> Result<&mut [u64; SIFT_OFFMASK_WORDS], SiftError> {
        let f = &mut *self.0;
        unsafe {
            let slot = HostArray::borrow(f.mcxt, &mut f.row, f.nrow as usize)
                .append_slot(&mut f.caprow, [0; SIFT_OFFMASK_WORDS])?;
            f.nrow += 1;
            Ok(slot)
        }
    }
    fn add_page(
        &mut self,
        blk: u32,
        lossy: bool,
        fill: impl FnOnce(&mut [u64; SIFT_OFFMASK_WORDS]) -> i64,
    ) -> Result<(), SiftError> {
        let page = blk as usize & (SIFT_SB_PAGES - 1);
        let bit = 1u64 << (page & 63);
        let sb = self.open_sb(block_sb(blk))?;
        if lossy {
            self.0.lossy_pages += 1;
        } else {
            let row = self.new_row()?;
            let count = fill(row);
            self.0.tuples += count;
            self.0.exact_pages += 1;
        }
        let fs = unsafe { &mut *self.0.sb.add(sb) };
        fs.pages[page / 64] |= bit;
        if lossy {
            fs.lossy[page / 64] |= bit;
        }
        Ok(())
    }
    pub fn add_tbm_page(&mut self, blk: u32, lossy: bool, offs: &[u16], maxbytes: u64) -> Result<(), SiftError> {
        let row_bytes = size_of::<[u64; SIFT_OFFMASK_WORDS]>() as u64;
        let maxrows = (maxbytes / row_bytes).min(u64::from(u32::MAX)) as i64;
        let lossy = lossy || self.0.nrow >= maxrows;
        if lossy || !offs.is_empty() {
            self.add_page(blk, lossy, |row| {
                set_tbm_offsets(row, offs);
                offs.len() as i64
            })?;
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_filter_create(mcxt: *mut HostMemCtx) -> *mut SiftFilter {
    unsafe {
        let f_ptr = host_alloc_typed::<SiftFilter>(mcxt, 1, true);
        let Some(f) = f_ptr.as_mut() else {
            return ptr::null_mut();
        };
        f.mcxt = mcxt;
        f_ptr
    }
}
pub unsafe extern "C" fn sift_filter_add_page(f: *mut SiftFilter, blk: u32, offmask: *const u64) {
    unsafe {
        let (Some(filt), Some(mask_arr)) = (f.as_mut(), offmask.cast::<[u64; SIFT_OFFMASK_WORDS]>().as_ref()) else {
            return;
        };
        sift_pg_base::pg::error::callback_result(
            FilterBuilder::borrow(filt).add_page(blk, false, |row| copy_page_offmask(row, mask_arr)),
        );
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
#[derive(Debug)]
pub struct FilterRows<'a> {
    sbs: &'a [SiftFilterSB],
    rows: &'a [[u64; SIFT_OFFMASK_WORDS]],
}
impl<'a> FilterRows<'a> {
    /// # Safety
    /// Both arrays are initialized and remain readable for the borrow.
    pub unsafe fn borrow(f: &'a SiftFilter) -> Self {
        unsafe { Self { sbs: opt_slice(f.sb, f.nsb.max(0) as usize), rows: opt_slice(f.row, f.nrow.max(0) as usize) } }
    }
    pub fn has(&self, key: u64) -> bool {
        let blk = key_block(key);
        let Ok(idx) = self.sbs.binary_search_by_key(&block_sb(blk), |e| e.sb) else {
            return false;
        };
        let fs = &self.sbs[idx];
        let page = blk as usize & (SIFT_SB_PAGES - 1);
        filter_sb_has_tid(&fs.pages, &fs.lossy, fs.row, self.rows, page, (key & 0xffff) as usize)
    }
}
pub unsafe extern "C" fn sift_filter_block(
    f: *const SiftFilter,
    fs: *const SiftFilterSB,
    b: i32,
    out: *mut [u64; SIFT_OFFMASK_WORDS],
) {
    unsafe {
        let (Some(filt), Some(sb), out_sl) = (f.as_ref(), fs.as_ref(), opt_slice_mut(out, SIFT_BLK_PAGES)) else {
            return;
        };
        if out_sl.is_empty() {
            return;
        }
        let rows = opt_slice(filt.row, filt.nrow.max(0) as usize);
        filter_extract_block(&sb.pages, &sb.lossy, sb.row, rows, b as usize, SIFT_BLK_PAGES, out_sl);
    }
}
