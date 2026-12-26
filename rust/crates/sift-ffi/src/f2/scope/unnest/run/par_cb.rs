//! Parallel unnest leader callbacks (`par_next_batch`, `par_elem_keep`, `par_fold_slot`, `par_redo`).

use core::ffi::c_int;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::VEC_WORDS;

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DICT32};
use crate::agg2_planner_ffi::unnest_core::CSiftUnnestIn;
use crate::f2::scope::legacy_r3::check_interrupts;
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
use crate::r3_f2as_ffi::agg_small::CSiftF2ExtBatch;
use crate::r3_f2as_ffi::sink_ext_core::{sift_r3_rs_pull_begin, sift_r3_rs_pull_end};
use crate::r3_f2as_ffi::sink_ext_granule::sift_r3_rs_pull_next;
use crate::r3_f2as_ffi::sink_ext_slice::CSiftF2ElemStream;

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
        let st = unsafe { sift_r3_rs_pull_next(u.pull, &mut b_ptr, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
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
        let st = unsafe { star_filter(u, b, &mut sk, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !sk {
            continue;
        }
        let mut va = 0u16;
        let st = unsafe { vet_rows(u, b, &mut va, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if va == 0 {
            continue;
        }
        mask[..words].copy_from_slice(&u.bs.mask[..words]);
        mask[words..].fill(0);
        if u.pulled > u.seen {
            unsafe { (*u.stats).rows += u64::from(u.bs.n_active) };
        }
        unsafe { MemoryContextReset(u.bcx) };
        for i in 0..(u.ncols as usize) {
            let c = unsafe { *u.cols.add(i) };
            if c.mask > 0 {
                unsafe { presence_column(u, i, b) };
            } else if c.month {
                let mut mv: CSiftVec = unsafe { core::mem::zeroed() };
                let st = unsafe {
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
                };
                if st != SiftStatus::Ok {
                    return Err(st);
                }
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
            let st = unsafe { fold_heap_fallback(u, b, u.fv, &hm, words, true, false, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            let st = unsafe { heap_flush_inner(u, u.fv, err) };
            if st != SiftStatus::Ok {
                return Err(st);
            }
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
    let st = unsafe { elem_vecs(u, 0, es0, &mut ev, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
    if ev[0].r#type == SVEC_DICT32 {
        let mut dk: *const u64 = ptr::null();
        let st = unsafe { dict_elem_keep(u, b, &ev, &mut dk, err) };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if !dk.is_null() {
            return Ok(dk);
        }
    }
    for c in 0..(u.nel.max(0) as usize) {
        if ev[c].r#type == SVEC_DICT32 {
            let st = unsafe {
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
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
    }
    let kw = (es0.n_elems as usize).div_ceil(64) + 1;
    let k = unsafe { pg_alloc_slice::<u64>(u.bcx, kw, true, err) }?;
    let (lo, hi) = unsafe { (*es0.layout.offsets, *es0.layout.offsets.add(b.n as usize)) };
    let st = unsafe { u_pg_elem_eval(u.eev, ev.as_ptr(), lo, hi, ptr::null(), k, err) };
    if st != SiftStatus::Ok {
        return Err(st);
    }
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
    crate::try_status!(unsafe { sift_r3_rs_pull_begin(u.host, u.snap, &u.ps, &mut u.pull, err) });
    u.seen = u.pulled;
    u.pulled = 0;
    SiftStatus::Ok
}
