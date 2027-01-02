use crate::f2::scope::unnest::dict_map::dict_reset_inner;
use crate::f2::scope::unnest::dict_map::emit::dict_elem_keep;
use crate::f2::scope::unnest::emit::heap_flush_inner;
use crate::f2::scope::unnest::par::UnParSlotFull;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::presence_column;
use crate::f2::scope::unnest::run::rows::{restrict_pre_vet, restrict_where, star_filter, vet_rows};
use crate::f2::scope::unnest::run::{elem_vecs, expand_unnest_loop, fold_heap_fallback, unnest_materialize_dict_inner};
use crate::host::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end};
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch, CSiftUnnestIn, CSiftVec};
use core::ptr::{self, NonNull};
use sift_abi::agg::SVEC_DICT32;
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_WORDS;

crate::scope::leaf::pg_safe_fns! {
/// The next batch with a row to unnest, and in `mask` the rows whose elements the workers read.
pub(crate) fn par_next_batch(
    u: &mut CUnRun,
    mask: &mut [u64; VEC_WORDS],
) -> Result<Option<NonNull<CSiftF2ExtBatch>>, SiftError> {
            loop {
            let Some(batch) = u.next_batch()? else { return Ok(None) };
            let b = batch.as_ref();
            let words = (b.n as usize).div_ceil(64);
            u.pulled += 1;
            if u.pulled > u.seen {
                (*u.stats).batches += 1;
            }
            u.bs.mask.fill(0);
            sift_pg_base::guard::copy_opt(b.live, u.bs.mask.as_mut_ptr(), words);
            if (b.n & 63) != 0 {
                u.bs.mask[words - 1] &= (1u64 << (b.n & 63)) - 1;
            }
            if u.pre_vet.npred > 0 && !restrict_pre_vet(u, b) {
                continue;
            }
            if u.has_where {
                restrict_where(u, b);
            }
            let mut sk = false;
            star_filter(u, b, &mut sk)?;
            if !sk {
                continue;
            }
            if vet_rows(u, b)? == 0 {
                continue;
            }
            mask[..words].copy_from_slice(&u.bs.mask[..words]);
            mask[words..].fill(0);
            if u.pulled > u.seen {
                (*u.stats).rows += u64::from(u.bs.n_active);
            }
            MemoryContextReset(u.bcx);
            let ncols = u.ncols.max(0) as usize;
            let bcols = u.batch_cols(b);
            for i in 0..ncols {
                let c = u.slices().cols[i];
                if c.mask > 0 {
                    presence_column(u, i, b);
                } else if c.month {
                    let mut mv = CSiftVec::default();
                    u_pg_un_month_col(&mut u.em, i as i32, &bcols[i], b.n, mask, &*u.bcx, &mut mv)?;
                    u.slices_mut().1[i] = mv;
                } else {
                    u.slices_mut().1[i] = bcols[i];
                }
            }
            let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
            let poison = crate::guard::opt_slice(es0.poison, words);
            let mut hm = [0u64; VEC_WORDS];
            for w in 0..words {
                hm[w] = mask[w] & poison[w];
                mask[w] &= !hm[w];
            }
            if u.pulled > u.seen {
                let fv_sl = u.slices().fv;
                fold_heap_fallback(u, b, fv_sl, &hm, words, true, false)?;
                heap_flush_inner(u, fv_sl)?;
            }
            if mask.iter().any(|&w| w != 0) {
                return Ok(Some(batch));
            }
        }

}
}

pub(crate) fn par_elem_keep(u: &mut CUnRun, b: &CSiftF2ExtBatch) -> Result<*const u64, SiftError> {
    unsafe {
        if u.eev.is_null() {
            return Ok(ptr::null());
        }
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
        elem_vecs(u, 0, es0, &mut ev)?;
        if ev[0].ty() == SVEC_DICT32 {
            let mut dk = ptr::null();
            dict_elem_keep(u, b, &ev, &mut dk)?;
            if !dk.is_null() {
                return Ok(dk);
            }
        }
        for c in 0..(u.nel.max(0) as usize) {
            if ev[c].ty() == SVEC_DICT32 {
                unnest_materialize_dict_inner(u, 0, c as i32, es0, es0.elem_lo, es0.elem_hi, &mut ev[c])?;
            }
        }
        let kw = (es0.n_elems as usize).div_ceil(64) + 1;
        let k = pg_alloc_slice::<u64>(u.bcx, kw, true)?;
        let offs = crate::guard::opt_slice(es0.layout.offsets, b.n as usize + 1);
        let (lo, hi) = (offs[0], offs[b.n as usize]);
        u_pg_elem_eval(&mut *u.eev, &ev[0], lo, hi, None, &mut *k)?;
        Ok(k)
    }
}

crate::scope::leaf::pg_safe_fns! {
pub(crate) fn par_fold_slot(u: &mut CUnRun, sl: &UnParSlotFull) -> Result<(), SiftError> {
            let lay = sift_abi::ffi::CSiftArrayLayout {
            n_parents: sl.base.n,
            n_elems: sl.base.nelems,
            block_elem_off: sl.base.block_off.as_ptr(),
            lengths: sl.base.lengths.as_ptr(),
            offsets: sl.base.offsets.as_ptr(),
        };
        let un_in = CSiftUnnestIn {
            lay: &lay,
            parent_mask: sl.base.mask.as_ptr(),
            elem_mask: sl.base.emask,
            poison: ptr::null(),
            doc_valid: sl.base.doc_valid.as_ptr(),
            left: (*u.x).elem.left,
        };
        let mut none = [0u64; VEC_WORDS];
        u.parent_match_mask = 0;
        expand_unnest_loop(u, &un_in, &sl.base.col, Some(&sl.base.elem[..u.nel.max(0) as usize]), &mut none, false)

}

pub(crate) fn par_redo(u: &mut CUnRun) -> Result<(), SiftError> {
            sift_r3_rs_pull_end(u.pull)?;
        dict_reset_inner(u);
        u.mat_gen = 0;
        u.pull = sift_r3_rs_pull_begin(&*u.host.cast(), u.snap, &u.ps)?;
        u.seen = u.pulled;
        u.pulled = 0;
        Ok(())

}
}
