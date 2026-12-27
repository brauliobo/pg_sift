//! Parallel unnest leader callbacks (`par_next_batch`, `par_elem_keep`, `par_fold_slot`, `par_redo`).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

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
    elem_vecs, expand_unnest_loop, fold_heap_fallback, unnest_materialize_dict_inner,
};
use crate::host::sift_r3_rs_pull_begin;
use crate::host::sift_r3_rs_pull_end;
use crate::host::sift_r3_rs_pull_next;
use crate::shared::CSiftF2ElemStream;
use crate::shared::CSiftF2ExtBatch;
use crate::shared::CSiftUnnestIn;
use crate::shared::CSiftVec;
use sift_abi::agg::SVEC_DICT32;

/// # Safety
/// `u`, `bp`, `cols`, `mask`, and `err` must be valid.
pub(crate) unsafe fn par_next_batch(
    u: &mut CUnRun,
    bp: &mut *const CSiftF2ExtBatch,
    cols: &mut *const CSiftVec,
    mask: &mut [u64; VEC_WORDS],
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    loop {
        let mut b_ptr: *const CSiftF2ExtBatch = ptr::null();
        // SAFETY: direct Rust `sift_r3_rs_pull_next`.
        crate::check_status(unsafe { sift_r3_rs_pull_next(u.pull, &mut b_ptr, err) })?;
        *bp = b_ptr;
        if b_ptr.is_null() {
            return Ok(false);
        }
        check_interrupts(err)?;
        // SAFETY: `b_ptr` is non-null.
        let b = unsafe { &*b_ptr };
        let words = (b.n as usize).div_ceil(64);
        u.pulled += 1;
        if u.pulled > u.seen {
            unsafe { (*u.stats).batches += 1 };
        }
        u.bs.mask.fill(0);
        unsafe { ptr::copy_nonoverlapping(b.live, u.bs.mask.as_mut_ptr(), words) };
        if (b.n & 63) != 0 {
            u.bs.mask[words - 1] &= (1u64 << (b.n & 63)) - 1;
        }
        if u.pre_vet.npred > 0 && !unsafe { restrict_pre_vet(u, b) } {
            continue;
        }
        if u.has_where {
            unsafe { restrict_where(u, b) };
        }
        let mut sk = false;
        crate::check_status(unsafe { star_filter(u, b, &mut sk, err) })?;
        if !sk {
            continue;
        }
        let mut va = 0u16;
        crate::check_status(unsafe { vet_rows(u, b, &mut va, err) })?;
        if va == 0 {
            continue;
        }
        mask[..words].copy_from_slice(&u.bs.mask[..words]);
        mask[words..].fill(0);
        if u.pulled > u.seen {
            unsafe { (*u.stats).rows += u64::from(u.bs.n_active) };
        }
        unsafe { MemoryContextReset(u.bcx) };
        for (i, &c) in unsafe { sift_pg_base::guard::opt_slice(u.cols, u.ncols as usize) }
            .iter()
            .enumerate()
        {
            if c.mask > 0 {
                unsafe { presence_column(u, i, b) };
            } else if c.month {
                let mut mv: CSiftVec = unsafe { core::mem::zeroed() };
                crate::check_status(unsafe {
                    u_pg_un_month_col(
                        &mut u.em,
                        i as c_int,
                        b.col.add(i),
                        b.n,
                        mask.as_ptr(),
                        u.bcx,
                        &mut mv,
                        err,
                    )
                })?;
                unsafe { *u.fv.add(i) = mv };
            } else {
                unsafe { *u.fv.add(i) = *b.col.add(i) };
            }
        }
        *cols = u.fv;
        // SAFETY: `b.elem` has stream 0.
        let es0 = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
        let mut hm = [0u64; VEC_WORDS];
        for w in 0..words {
            hm[w] = mask[w] & unsafe { *es0.poison.add(w) };
            mask[w] &= !hm[w];
        }
        if u.pulled > u.seen {
            crate::check_status(unsafe {
                fold_heap_fallback(u, b, u.fv, &hm, words, true, false, err)
            })?;
            crate::check_status(unsafe { heap_flush_inner(u, u.fv, err) })?;
        }
        if mask.iter().any(|&w| w != 0) {
            return Ok(true);
        }
    }
}

/// # Safety
/// `u`, `b`, and `err` must be valid.
pub(crate) unsafe fn par_elem_keep(
    u: &mut CUnRun,
    b: &CSiftF2ExtBatch,
    err: *mut SiftErrBuf,
) -> Result<*const u64, SiftStatus> {
    if u.eev.is_null() {
        return Ok(ptr::null());
    }
    let es0 = unsafe { &*b.elem.cast::<CSiftF2ElemStream>() };
    let mut ev: [CSiftVec; UN_XELEM_COLS] = unsafe { core::mem::zeroed() };
    crate::check_status(unsafe { elem_vecs(u, 0, es0, &mut ev, err) })?;
    if ev[0].r#type == SVEC_DICT32 {
        let mut dk: *const u64 = ptr::null();
        crate::check_status(unsafe { dict_elem_keep(u, b, &ev, &mut dk, err) })?;
        if !dk.is_null() {
            return Ok(dk);
        }
    }
    for c in 0..(u.nel.max(0) as usize) {
        if ev[c].r#type == SVEC_DICT32 {
            crate::check_status(unsafe {
                unnest_materialize_dict_inner(
                    u,
                    0,
                    c as c_int,
                    es0,
                    es0.elem_lo,
                    es0.elem_hi,
                    &mut ev[c],
                    err,
                )
            })?;
        }
    }
    let kw = (es0.n_elems as usize).div_ceil(64) + 1;
    let k = unsafe { pg_alloc_slice::<u64>(u.bcx, kw, true, err) }?;
    let (lo, hi) = unsafe { (*es0.layout.offsets, *es0.layout.offsets.add(b.n as usize)) };
    crate::check_status(unsafe {
        u_pg_elem_eval(u.eev, ev.as_ptr(), lo, hi, ptr::null(), k, err)
    })?;
    Ok(k)
}

/// # Safety
/// `u`, `sl`, and `err` must be valid.
pub(crate) unsafe fn par_fold_slot(
    u: &mut CUnRun,
    sl: &UnParSlotFull,
    err: *mut SiftErrBuf,
) -> SiftStatus {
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
        left: unsafe { (*u.x).elem.left },
    };
    let mut none = [0u64; VEC_WORDS];
    u.parent_match_mask = 0;
    unsafe {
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

/// # Safety
/// `u` and `err` must be valid.
pub(crate) unsafe fn par_redo(u: &mut CUnRun, err: *mut SiftErrBuf) -> SiftStatus {
    crate::try_status!(unsafe { sift_r3_rs_pull_end(u.pull, err) });
    unsafe { dict_reset_inner(u) };
    u.mat_gen = 0;
    crate::try_status!(unsafe {
        sift_r3_rs_pull_begin(u.host.cast(), u.snap, &u.ps, &mut u.pull, err)
    });
    u.seen = u.pulled;
    u.pulled = 0;
    SiftStatus::Ok
}
