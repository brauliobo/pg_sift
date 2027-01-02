use crate::common::set_batch_rows;
use core::cell::Cell;
use core::ffi::c_int;
use sift_host::SiftError;
use sift_pg_agg_exec::gather::sift_gather_width;
use sift_pg_agg_exec::unnest::plan::CSiftUnEmit;
use sift_pg_agg_exec::{CSiftBatchSel, CSiftVec, CSiftVecParts};
use sift_pg_agg_plan::plan::views::UnnestPipeView;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_vec::{VEC_LEN, VEC_WORDS};

/// The vectors that a run hands to its groups, by slot, with the rows of their batch that count.
#[derive(Copy, Clone, Debug)]
pub struct OutCols<'r> {
    vecs: &'r [Cell<*mut CSiftVec>],
    data: &'r [Option<PgRef<'r, core::mem::MaybeUninit<u8>>>],
    valid: &'r [Option<PgRef<'r, [u64; VEC_WORDS]>>],
    types: &'r [u32],
    elem_used: &'r [bool],
    first_elem: usize,
    batch: *mut CSiftBatchSel,
}
impl<'r> OutCols<'r> {
    /// # Safety
    /// `em` is set up and stays so for `'r`. Nobody else uses its vectors, their buffers or its batch while a method of
    /// this value runs.
    pub(super) fn new(em: &'r CSiftUnEmit) -> Self {
        unsafe {
            let view = UnnestPipeView::new(em);
            let n = view.nslots();
            let (data, valid) = (view.out_data(n), view.out_valid(n));
            // SAFETY: the emitter has a vector for each slot, and this thread alone replaces them.
            let vecs = opt_slice(em.out.cast::<Cell<*mut CSiftVec>>(), n);
            // SAFETY: the pipe has a type for each slot.
            let types = view.pipe().map_or(&[][..], |pipe| opt_slice(pipe.r#type, n));
            let first_elem = em.ncols.max(0) as usize;
            Self { vecs, data, valid, types, elem_used: view.eused(), first_elem, batch: em.obs }
        }
    }
    pub(crate) fn vec(&self, slot: c_int) -> *mut CSiftVec {
        self.vecs[slot as usize].get()
    }
    /// Hands over `vec` as the values of derived column `k`.
    ///
    /// # Safety
    /// `vec` is valid until the run ends or the column gets another vector.
    pub(crate) fn replace_derived(&self, k: usize, vec: *mut CSiftVec) {
        self.vecs[self.first_elem + self.elem_used.len() + k].set(vec);
    }
    pub(crate) fn vtype(&self, slot: c_int) -> u32 {
        self.types[slot as usize]
    }
    pub(crate) fn batch(&self) -> *mut CSiftBatchSel {
        self.batch
    }
    /// Whether no row of the batch counts.
    pub(crate) fn none_active(&self) -> bool {
        // SAFETY: by `new`.
        unsafe { (*self.batch).n_active == 0 }
    }
    pub(crate) fn put(&self, slot: c_int, vec: CSiftVec) {
        // SAFETY: by `new`, each slot has a vector that nobody else uses now.
        unsafe { *self.vec(slot) = vec }
    }
    /// Makes the vector of `slot` read `n` values of `vtype` from its own buffers.
    pub(crate) fn start(&self, slot: c_int, vtype: u32, n: u32) -> Result<(), SiftError> {
        assert!(n as usize <= VEC_LEN, "more rows than a vector holds");
        assert!(sift_gather_width(vtype) <= sift_gather_width(self.vtype(slot)), "values wider than their slot");
        let (data, valid) =
            (self.data[slot as usize].as_ptr().cast::<u8>(), self.valid[slot as usize].as_ptr().cast::<u64>());
        let vec = {
            CSiftVec::from_parts(CSiftVecParts {
                data,
                valid,
                len: n as u16,
                dense: true,
                r#type: vtype,
                ..Default::default()
            })
        }?;
        self.put(slot, vec);
        Ok(())
    }
    /// Hands over the values of element column `c` when the run reads them.
    pub(crate) fn put_elem(&self, c: usize, vec: CSiftVec) {
        if self.elem_used.get(c) == Some(&true) {
            self.put((self.first_elem + c) as c_int, vec);
        }
    }
    pub(crate) fn set_rows(&self, slot: c_int, n: u32) -> Result<(), SiftError> {
        assert!(n as usize <= VEC_LEN, "more rows than a vector holds");
        // SAFETY: as for `put`.
        unsafe { set_batch_rows(&mut *self.vec(slot), n) }
    }
    pub(crate) fn clear_valid(&self, slot: c_int) {
        // SAFETY: by `new`, each slot has a bitmap for a whole vector that nobody else uses now.
        unsafe { &mut *self.valid[slot as usize].as_ptr() }.fill(0);
    }
    pub(crate) fn mark_valid(&self, slot: c_int, row: usize) {
        // SAFETY: as for `clear_valid`.
        let words = unsafe { &mut *self.valid[slot as usize].as_ptr() };
        words[row >> 6] |= 1 << (row & 63);
    }
    pub(crate) fn put_i64(&self, slot: c_int, row: usize, value: i64) {
        assert!(row < VEC_LEN && sift_gather_width(self.vtype(slot)) >= size_of::<i64>(), "a value outside its slot");
        // SAFETY: by `new`, the buffer of a slot holds `VEC_LEN` values of its type, and nobody else uses it now.
        unsafe {
            opt_slice_mut(self.data[slot as usize].as_ptr().cast::<u8>(), (row + 1) * 8)[row * 8..row * 8 + 8]
                .copy_from_slice(&value.to_ne_bytes())
        }
        self.mark_valid(slot, row);
    }
}
