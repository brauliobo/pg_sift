use crate::abi::vec::CSiftBatchSel;
use crate::c::sift_host_free;
use crate::views::SelView;
use core::ffi::c_int;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::mem::alloc_typed_in;
use sift_vec::{PIVOT_MAX_FILTERS, VEC_LEN, VEC_WORDS, pivot_transpose64};

type Mask = [u64; VEC_WORDS];

#[repr(C)]
#[derive(Debug)]
pub struct CSiftFilterMasks {
    cx: *mut HostMemCtx,
    nfilters: usize,
    n_raw: u16,
    rows_valid: bool,
    sliced: bool,
    active: Mask,
    bits: *mut Mask,
    base_bits: *mut Mask,
    rows: [u64; VEC_LEN],
}

/// # Safety
/// The host context must remain live through all mask operations and the final free.
pub unsafe fn sift_fmasks_create(cx: *mut HostMemCtx, nfilters: c_int) -> Result<*mut CSiftFilterMasks, SiftError> {
    let nf = nfilters.clamp(0, PIVOT_MAX_FILTERS as i32) as usize;
    unsafe {
        let m = alloc_typed_in::<CSiftFilterMasks>(cx, 1, true)?;
        let bits = alloc_typed_in::<Mask>(cx, nf.max(1), true).inspect_err(|_| sift_host_free(m))?;
        (*m).cx = cx;
        (*m).nfilters = nf;
        (*m).bits = bits;
        Ok(m)
    }
}

impl CSiftFilterMasks {
    fn filters(&self) -> &[Mask] {
        unsafe { crate::guard::opt_slice(self.bits, self.nfilters) }
    }

    pub fn evaluate(&mut self, bs: &CSiftBatchSel) -> (&Mask, &mut [Mask]) {
        self.n_raw = bs.n_raw;
        SelView::new(bs).copy_mask_to(&mut self.active);
        self.sliced = false;
        self.rows_valid = false;
        (&self.active, unsafe { crate::guard::opt_slice_mut(self.bits, self.nfilters) })
    }

    pub fn slice(&mut self, bs: &CSiftBatchSel) -> Result<(), SiftError> {
        if self.base_bits.is_null() {
            self.base_bits = alloc_typed_in(self.cx, self.nfilters.max(1), true)?;
        }
        let base = unsafe { crate::guard::opt_slice_mut(self.base_bits, self.nfilters) };
        let bits = unsafe { crate::guard::opt_slice_mut(self.bits, self.nfilters) };
        if !self.sliced {
            base.copy_from_slice(bits);
            self.sliced = true;
        }
        self.n_raw = bs.n_raw;
        let words = SelView::new(bs).copy_mask_to(&mut self.active);
        for (src, dst) in base.iter().zip(bits) {
            for w in 0..words {
                dst[w] = src[w] & self.active[w];
            }
            dst[words..].fill(0);
        }
        self.rows_valid = false;
        Ok(())
    }

    #[inline]
    pub fn bits(&self, f: c_int) -> &Mask {
        &self.filters()[f as usize]
    }

    pub fn rows(&mut self) -> &[u64] {
        let n_raw = usize::from(self.n_raw).min(VEC_LEN);
        if !self.rows_valid {
            let bits = unsafe { crate::guard::opt_slice(self.bits, self.nfilters) };
            for w in 0..n_raw.div_ceil(64) {
                let mut block = [0u64; 64];
                for (slot, filter) in block.iter_mut().zip(bits) {
                    *slot = filter[w];
                }
                pivot_transpose64(&mut block);
                self.rows[w * 64..(w + 1) * 64].copy_from_slice(&block);
            }
            self.rows_valid = true;
        }
        &self.rows[..n_raw]
    }

    pub fn union_rows(&self, mut clauses: u64, bs: &CSiftBatchSel, dst: &mut CSiftBatchSel) {
        let sel = SelView::new(bs);
        let src = sel.mask();
        dst.mask.fill(0);
        while clauses != 0 {
            let bits = self.bits(clauses.trailing_zeros() as i32);
            clauses &= clauses - 1;
            for w in 0..sel.words() {
                dst.mask[w] |= bits[w] & src[w];
            }
        }
        dst.n_active = dst.mask[..sel.words()].iter().map(|word| word.count_ones() as u16).sum();
        dst.n_raw = bs.n_raw;
        dst.all_active = dst.n_active == dst.n_raw;
        dst.has_sel = false;
    }
}

pub unsafe extern "C" fn sift_fmasks_bits(m: *const CSiftFilterMasks, f: c_int) -> *const u64 {
    let Some(m) = (unsafe { m.as_ref() }) else {
        return ptr::null();
    };
    usize::try_from(f).ok().and_then(|i| m.filters().get(i)).map_or(ptr::null(), |mask| mask.as_ptr())
}

/// # Safety
/// Pass the live allocation returned by `sift_fmasks_create` once, after all borrows end.
pub unsafe fn sift_fmasks_free(m: *mut CSiftFilterMasks) {
    if !m.is_null() {
        unsafe {
            sift_pg_base::guard::free_opt((*m).bits);
            sift_pg_base::guard::free_opt((*m).base_bits);
            sift_host_free(m);
        }
    }
}
