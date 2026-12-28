use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::unnest::dict_map::dict_reset_inner;
use crate::f2::scope::unnest::dict_map::emit::dict_elem_keep;
use crate::f2::scope::unnest::emit::heap_flush_inner;
use crate::f2::scope::unnest::par::UnParSlotFull;
use crate::f2::scope::unnest::run::abi::*;
use crate::f2::scope::unnest::run::cols::presence_column;
use crate::f2::scope::unnest::run::rows::{
    restrict_pre_vet, restrict_where, star_filter, vet_rows,
};
use crate::f2::scope::unnest::run::{
    FoldHeapFallbackArgs, UnnestMaterializeDictInnerArgs, elem_vecs, expand_unnest_loop,
    fold_heap_fallback, unnest_materialize_dict_inner,
};
use crate::host::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end, sift_r3_rs_pull_next};
use crate::shared::{CSiftF2ElemStream, CSiftF2ExtBatch, CSiftUnnestIn, CSiftVec};
use core::ptr;
use sift_abi::agg::SVEC_DICT32;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
use sift_vec::VEC_WORDS;
pub(crate) unsafe fn par_next_batch(
    u: &mut CUnRun,
    bp: &mut *const CSiftF2ExtBatch,
    cols: &mut *const CSiftVec,
    mask: &mut [u64; VEC_WORDS],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        loop {
            let mut b_ptr = ptr::null();
            crate::check_status(sift_r3_rs_pull_next(u.pull, &mut b_ptr, err))?;
            *bp = b_ptr;
            if b_ptr.is_null() {
                return Ok(false);
            }
            check_interrupts(err)?;
            let b = &*b_ptr;
            let words = (b.n as usize).div_ceil(64);
            u.pulled += 1;
            if u.pulled > u.seen {
                (*u.stats).batches += 1;
            }
            u.bs.mask.fill(0);
            ptr::copy_nonoverlapping(b.live, u.bs.mask.as_mut_ptr(), words);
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
            crate::check_status(star_filter(u, b, &mut sk, err))?;
            if !sk {
                continue;
            }
            let mut va = 0u16;
            crate::check_status(vet_rows(u, b, &mut va, err))?;
            if va == 0 {
                continue;
            }
            mask[..words].copy_from_slice(&u.bs.mask[..words]);
            mask[words..].fill(0);
            if u.pulled > u.seen {
                (*u.stats).rows += u64::from(u.bs.n_active);
            }
            MemoryContextReset(u.bcx);
            for (i, &c) in sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize)
                .iter()
                .enumerate()
            {
                if c.mask > 0 {
                    presence_column(u, i, b);
                } else if c.month {
                    let mut mv = CSiftVec::default();
                    crate::check_status(u_pg_un_month_col(UPgUnMonthColArgs {
                        em: &mut u.em,
                        i: i as i32,
                        src: b.col.add(i),
                        n: b.n,
                        mask: mask.as_ptr(),
                        cx: u.bcx,
                        out: &mut mv,
                        err,
                    }))?;
                    *u.fv.add(i) = mv;
                } else {
                    *u.fv.add(i) = *b.col.add(i);
                }
            }
            *cols = u.fv;
            let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
            let mut hm = [0u64; VEC_WORDS];
            for w in 0..words {
                hm[w] = mask[w] & *es0.poison.add(w);
                mask[w] &= !hm[w];
            }
            if u.pulled > u.seen {
                crate::check_status({
                    let u_fv = u.fv;
                    fold_heap_fallback(FoldHeapFallbackArgs {
                        u,
                        b,
                        cols: u_fv,
                        heap_mask: &hm,
                        words,
                        check_pulled: true,
                        allow_tests: false,
                        err,
                    })
                })?;
                crate::check_status(heap_flush_inner(u, u.fv, err))?;
            }
            if mask.iter().any(|&w| w != 0) {
                return Ok(true);
            }
        }
    }
}
pub(crate) unsafe fn par_elem_keep(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    unsafe {
        if u.eev.is_null() {
            return Ok(ptr::null());
        }
        let es0 = &*b.elem.cast::<CSiftF2ElemStream>();
        let mut ev: [CSiftVec; UN_XELEM_COLS] = FromZeros::new_zeroed();
        crate::check_status(elem_vecs(u, 0, es0, &mut ev, err))?;
        if ev[0].r#type == SVEC_DICT32 {
            let mut dk = ptr::null();
            crate::check_status(dict_elem_keep(u, b, &ev, &mut dk, err))?;
            if !dk.is_null() {
                return Ok(dk);
            }
        }
        for c in 0..(u.nel.max(0) as usize) {
            if ev[c].r#type == SVEC_DICT32 {
                crate::check_status(unnest_materialize_dict_inner(
                    UnnestMaterializeDictInnerArgs {
                        u,
                        s: 0,
                        c: c as i32,
                        es: es0,
                        lo: es0.elem_lo,
                        hi: es0.elem_hi,
                        v: &mut ev[c],
                        err,
                    },
                ))?;
            }
        }
        let kw = (es0.n_elems as usize).div_ceil(64) + 1;
        let k = (pg_alloc_slice::<u64>(u.bcx, kw, true, err))?;
        let (lo, hi) = (*es0.layout.offsets, *es0.layout.offsets.add(b.n as usize));
        crate::check_status(u_pg_elem_eval(
            u.eev,
            ev.as_ptr(),
            lo,
            hi,
            ptr::null(),
            k,
            err,
        ))?;
        Ok(k)
    }
}
pub(crate) unsafe fn par_fold_slot(
    u: &mut CUnRun,
    sl: &UnParSlotFull,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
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
        expand_unnest_loop(
            u,
            &un_in,
            sl.base.col.as_ptr(),
            sl.base.elem.as_ptr(),
            none.as_mut_ptr(),
            false,
            err,
        )
    }
}
pub(crate) unsafe fn par_redo(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe {
        crate::try_status!(sift_r3_rs_pull_end(u.pull, err));
        dict_reset_inner(u);
        u.mat_gen = 0;
        crate::try_status!(sift_r3_rs_pull_begin(
            u.host.cast(),
            u.snap,
            &u.ps,
            &mut u.pull,
            err
        ));
        u.seen = u.pulled;
        u.pulled = 0;
        SiftStatus::Ok
    }
}
