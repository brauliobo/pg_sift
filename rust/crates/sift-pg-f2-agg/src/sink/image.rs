use crate::common::call_eb;
use crate::preagg::live::sift_col_delta_patch_next;
use crate::sink::cells::make_strview;
use crate::sink::pull::{Pull, SinkCells};
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::ffi::CSiftArrayLayout;
use sift_host::SiftError;
use sift_pg_agg_exec::{CSiftStrView, SVEC_I64, SVEC_STRVIEW};
use sift_pg_base::abi::SIFT_CDCOL_IS_NULL;
use sift_pg_base::abi::consts::SIFT_ARR_TEXT;
use sift_pg_base::abi::sift_types::CSiftColDeltaPatch;
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::manifest::col_delta_overlay::{CSiftColDeltaPatchIter, sift_col_delta_patches_of};
use sift_pg_f2_storage::storage::abi::consts::SIFT_CDCOL_HAS_TAG;
use sift_pg_f2_storage::storage::granule::core::{sift_rs_granule_strs_range, sift_rs_granule_tags};
use sift_pg_f2_storage::storage::leaf::pg_mcxt_alloc;
use sift_pg_table::col::api::{SiftArrImg, SiftArrStep};

/// C-ABI mirror of `SiftStrCell` (`src/col/granule/granule.h`).
pub use sift_pg_base::abi::sift_types::CSiftStrCell;

#[inline]
fn bit_set(bits: &mut [u64], i: u32) {
    bits[(i >> 6) as usize] |= 1u64 << (i & 63);
}

unsafe fn put_elems(
    img: &CSiftStrCell,
    kind: u32,
    mut at: u32,
    ival: *mut i64,
    sval: *mut CSiftStrView,
    valid: &mut [u64],
) -> bool {
    // SAFETY: `img.p` has `img.len` bytes; `ival`/`sval` and `valid` have room for all decoded elements.
    unsafe {
        let Some(mut a) = SiftArrImg::open(kind, sift_pg_base::guard::opt_slice(img.p.cast(), img.len as usize)) else {
            return false;
        };
        loop {
            match a.step() {
                SiftArrStep::Bad => return false,
                SiftArrStep::End => return true,
                SiftArrStep::Null => {}
                SiftArrStep::Text(bytes) => {
                    bit_set(valid, at);
                    *sval.add(at as usize) = make_strview(bytes.as_ptr().cast(), bytes.len() as u32);
                }
                SiftArrStep::Integer(v) => {
                    bit_set(valid, at);
                    *ival.add(at as usize) = v;
                }
            }
            at += 1;
        }
    }
}

impl Pull {
    pub(crate) fn image_elems(&mut self, g: usize, imgs: &[CSiftStrCell], tags: &[u8]) -> Result<(), SiftError> {
        let n = self.granule.n;
        let kind = self.groups[g].spec.image;
        let words = n.div_ceil(64);
        let text = kind == SIFT_ARR_TEXT;
        let lengths = self.gran_cx.alloc_zeroed::<u32>((n as usize) + 1)?;
        let offsets = self.gran_cx.alloc_uninit::<u32>((n as usize) + 1)?.cast::<u32>();
        let blocks = self.gran_cx.alloc_uninit::<u32>((words as usize) + 1)?.cast::<u32>();
        let doc_valid = self.gran_cx.alloc_zeroed::<u64>((words as usize) + 1)?;
        // SAFETY: `lengths`, `offsets`, `blocks`, `doc_valid`, and `granule.poison` cover `n` rows.
        unsafe {
            let lengths_sl = opt_slice_mut(lengths, (n as usize) + 1);
            let offsets_sl = opt_slice_mut(offsets, (n as usize) + 1);
            let blocks_sl = opt_slice_mut(blocks, (words as usize) + 1);
            let doc_valid_sl = opt_slice_mut(doc_valid, (words as usize) + 1);
            let poison_sl = opt_slice_mut(self.granule.poison, (words as usize) + 1);
            let mut total = 0u32;
            for r in 0..n as usize {
                offsets_sl[r] = total;
                if tags[r] == 0 && imgs[r].isnull {
                    continue;
                }
                let Some(a) = (tags[r] == 0)
                    .then(|| SiftArrImg::open(kind, opt_slice(imgs[r].p.cast(), imgs[r].len as usize)))
                    .flatten()
                    .filter(|a| a.nitems <= u32::MAX - total)
                else {
                    bit_set(poison_sl, r as u32);
                    continue;
                };
                bit_set(doc_valid_sl, r as u32);
                lengths_sl[r] = a.nitems;
                total += a.nitems;
            }
            offsets_sl[n as usize] = total;
            for b in 0..=words {
                let idx = b.saturating_mul(64).min(n) as usize;
                blocks_sl[b as usize] = offsets_sl[idx];
            }
            let elem_w = if text { size_of::<CSiftStrView>() } else { size_of::<i64>() };
            let data = SinkCells::alloc_huge(&self.gran_cx, total as usize, elem_w, true)?;
            let valid_words = (total as usize).div_ceil(64) + 1;
            let valid = self.gran_cx.alloc_huge(valid_words * size_of::<u64>(), 8, true)?.cast::<u64>();
            let valid_sl = opt_slice_mut(valid, valid_words);
            for (r, img_cell) in imgs.iter().enumerate().take(n as usize) {
                let is_doc = ((doc_valid_sl[r >> 6] >> (r & 63)) & 1) != 0;
                if is_doc {
                    let at = offsets_sl[r];
                    if !put_elems(
                        img_cell,
                        kind,
                        at,
                        data.as_ptr().cast::<i64>(),
                        data.as_ptr().cast::<CSiftStrView>(),
                        valid_sl,
                    ) {
                        bit_set(poison_sl, r as u32);
                    }
                }
            }
            let child_type = if text { SVEC_STRVIEW } else { SVEC_I64 };
            let lay = CSiftArrayLayout { n_parents: n, n_elems: total, block_elem_off: blocks, lengths, offsets };
            let gr = &mut self.groups[g];
            gr.reset_granule();
            gr.has_layout = true;
            gr.lay = lay;
            gr.doc_valid = doc_valid;
            gr.n_elems = total;
            gr.every_elem = true;
            gr.child_data[0] = data.as_ptr().cast();
            gr.child_valid[0] = valid;
            gr.child_type[0] = child_type;
            Ok(())
        }
    }

    /// Reads the images of column `leaf` of the open granule, with its later single-column updates applied.
    unsafe fn read_images(&mut self, leaf: c_int, img: *mut CSiftStrCell, tag: *mut u8) -> Result<(), SiftError> {
        // SAFETY: `granule.view` is open and `img`, `tag` cover `granule.n` rows.
        unsafe {
            let view = ptr::from_mut(&mut self.granule.view);
            let n = self.granule.n as usize;
            sift_rs_granule_strs_range(&*view, leaf, 0, 0, true, sift_pg_base::guard::opt_slice_mut(img.cast(), n))?;
            sift_rs_granule_tags(&*view, leaf, sift_pg_base::guard::opt_slice_mut(tag, n))?;
            let updates = self.granule.changes;
            if updates.is_null() {
                return Ok(());
            }
            let mut patches: CSiftColDeltaPatchIter = FromZeros::new_zeroed();
            sift_col_delta_patches_of(&mut patches, updates, (leaf + 1) as i16);
            while let Some(patch) = sift_col_delta_patch_next(&mut patches).cast::<CSiftColDeltaPatch>().as_ref() {
                let (row, len) = (usize::from(patch.row_ordinal), usize::from(patch.vlen));
                let isnull = patch.flags & SIFT_CDCOL_IS_NULL != 0;
                *tag.add(row) = if patch.flags & SIFT_CDCOL_HAS_TAG != 0 { patch.tag } else { 0 };
                let copy = if isnull {
                    ptr::null_mut()
                } else {
                    call_eb(|eb| pg_mcxt_alloc(None, len.max(1), 0, false, Some(eb)))?.cast::<u8>()
                };
                if !isnull && len > 0 {
                    copy_opt(ptr::with_exposed_provenance(patch.val_bits as usize), copy, len);
                }
                *img.add(row) = CSiftStrCell { p: copy.cast(), len: len as u32, isnull };
            }
            Ok(())
        }
    }

    pub(crate) fn image_group(&mut self, g: usize) -> Result<(), SiftError> {
        let n = self.granule.n as usize;
        let img = self.gran_cx.alloc_uninit::<CSiftStrCell>(n.max(1))?.cast::<CSiftStrCell>();
        let tag = self.gran_cx.alloc_aligned(n.max(1), 1, false)?;
        let leaf = self.groups[g].spec.leaf;
        // SAFETY: `img` and `tag` are freshly allocated in `gran_cx` for `n` rows.
        unsafe { self.read_images(leaf, img, tag) }?;
        // SAFETY: `read_images` initialized `img[..n]` and `tag[..n]`.
        let (imgs, tags) = unsafe { (opt_slice(img, n), opt_slice(tag, n)) };
        self.image_elems(g, imgs, tags)
    }
}
