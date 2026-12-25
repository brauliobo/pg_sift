//! Live C-ABI replacement for `src/agg/pipe_payload.c` (110 LOC).
//!
//! Thread-safe payload gather and pair-batch materialization for `SiftAggPipe`.
//! Allocation paths (`batch_new`, `level_of` on miss) use `alloc_pg_bytes` so
//! zero `siglongjmp` unwinds cross Rust frames; already-allocated cloned pipes
//! used on compute threads never touch PostgreSQL.

use crate::agg2_planner_ffi::star_abi::SSC_STR;
use crate::agg2_planner_ffi::star_probe::{
    sift_star_gather_bits, sift_star_gather_datum, sift_star_gather_str,
};
use crate::flip5_agg_exec::gather::{sift_gather_width, sift_vec_gather, sift_vec_gather_nan};
use crate::r3_aex_ffi::group_rows_abi::SIFT_VEC_ALIGN;
use crate::r3_aex_ffi::group_rows_abi::SIFT_VEC_PAD;
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg_exec_f2_ffi::{CSiftVec, SVEC_DATUM, SVEC_STRVIEW};
use crate::agg1_exec_ffi::alloc_pg_bytes;
use crate::agg2_planner_ffi::star_abi::CSiftStarDim;

use super::agg_abi::{CSiftAggPipe, CSiftAggPipeBatch};

#[allow(clashing_extern_declarations)]
unsafe extern "C" {
    fn sift_agg_pipe_level_of(p: *mut CSiftAggPipe, l: i32) -> *mut CSiftAggPipeBatch;
}

/// Rust entrypoint for `sift_agg_pipe_batch_new`.
///
/// # Safety
/// `p` and `out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_pipe_batch_new(
    p: *mut CSiftAggPipe,
    own_from: i32,
    out: *mut *mut CSiftAggPipeBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `p` points to a valid `SiftAggPipe` and allocations live in `p.cx`.
    unsafe {
        let p = &*p;
        let cx = p.cx;
        let nslots = p.nslots as usize;
        let types = p.r#type;

        let alloc_z = |bytes: usize, align: usize| -> Result<*mut u8, SiftStatus> {
            let ptr = alloc_pg_bytes(cx, bytes, align, true, err).cast::<u8>();
            if ptr.is_null() {
                Err(SiftStatus::ErrOom)
            } else {
                Ok(ptr)
            }
        };
        let Ok(b_raw) = alloc_z(
            size_of::<CSiftAggPipeBatch>(),
            align_of::<CSiftAggPipeBatch>(),
        ) else {
            return SiftStatus::ErrOom;
        };
        let b = b_raw.cast::<CSiftAggPipeBatch>();
        let Ok(vec) = alloc_z(nslots * size_of::<CSiftVec>(), 8) else {
            return SiftStatus::ErrOom;
        };
        let Ok(valid) = alloc_z(nslots * VEC_WORDS * size_of::<u64>(), 8) else {
            return SiftStatus::ErrOom;
        };
        let Ok(nan) = alloc_z(nslots * VEC_WORDS * size_of::<u64>(), 8) else {
            return SiftStatus::ErrOom;
        };
        let Ok(data_raw) = alloc_z(nslots * size_of::<*mut u8>(), 8) else {
            return SiftStatus::ErrOom;
        };
        let data = data_raw.cast::<*mut u8>();
        (*b).vec = vec.cast();
        (*b).valid = valid.cast();
        (*b).nan = nan.cast();
        (*b).data = data;

        for s in (own_from.max(0) as usize)..nslots {
            let t = *types.add(s);
            let w = sift_gather_width(t);
            let buf = alloc_pg_bytes(cx, VEC_LEN * w + SIFT_VEC_PAD, SIFT_VEC_ALIGN, false, err);
            if buf.is_null() {
                return SiftStatus::ErrOom;
            }
            *data.add(s) = buf.cast();
        }
        (*b).bs = &raw mut (*b).own;
        *out = b;
    }
    SiftStatus::Ok
}

/// Rust entrypoint for `sift_agg_pipe_level_of`.
///
/// # Safety
/// `p` and `out` must be valid; `err` valid or null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_agg_pipe_level_of(
    p: *mut CSiftAggPipe,
    l: i32,
    out: *mut *mut CSiftAggPipeBatch,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `l` is a valid pipe level index in `0..=SIFT_STAR_MAX_DIMS`.
    unsafe {
        let idx = l as usize;
        let cur = (*p).lvl[idx];
        if !cur.is_null() {
            *out = cur;
            return SiftStatus::Ok;
        }
        let own_from = if l == 0 { (*p).nfact } else { 0 };
        let mut nb = ptr::null_mut();
        let st = sift_rs_agg_pipe_batch_new(p, own_from, &mut nb, err);
        if !st.is_ok() {
            return st;
        }
        (*p).lvl[idx] = nb;
        *out = nb;
    }
    SiftStatus::Ok
}

/// Gathers payload columns of dimension `d` into batch `b` (thread-safe).
///
/// # Safety
/// `p`, `dim`, `b`, `dim_row` must be valid pointers.
pub unsafe extern "C" fn sift_agg_pipe_gather_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    dim_row: *const u32,
    n: u32,
) {
    // SAFETY: `p`, `dim`, `b`, and `dim_row` are valid pointers.
    unsafe {
        let p = &*p;
        let dim_ref = &*dim;
        let b = &mut *b;
        let xdim = &(*(*p.spec).ext).dim[d as usize];
        let npay = xdim.npay;
        let pay_base = p.pay_slot[d as usize];

        for c in 0..npay {
            let s = (pay_base + c) as usize;
            let valid = b.valid.add(s * VEC_WORDS);
            let slot_type = *p.r#type.add(s);
            let slot_data = *b.data.add(s);
            let mut vec: CSiftVec = core::mem::zeroed();
            vec.data = slot_data.cast();
            vec.valid = valid;
            vec.len = n as u16;
            vec.all_valid = false;
            vec.dense = true;
            vec.r#type = slot_type;

            if slot_type == SVEC_STRVIEW {
                sift_star_gather_str(dim.cast(), c, dim_row, n as u16, slot_data.cast(), valid);
            } else if slot_type == SVEC_DATUM && dim_ref.shape.pcls[c as usize] == SSC_STR {
                sift_star_gather_datum(dim.cast(), c, dim_row, n as u16, slot_data.cast(), valid);
            } else {
                sift_star_gather_bits(dim.cast(), c, dim_row, n as u16, slot_data.cast(), valid);
            }
            if slot_type == SVEC_DATUM {
                vec.typid = xdim.ptype[c as usize];
                vec.typlen = *p.typlen.add(s);
                vec.typbyval = *p.typbyval.add(s);
            }
            *b.vec.add(s) = vec;
        }
    }
}

/// Null-fills payload columns of dimension `d` (thread-safe).
///
/// # Safety
/// `p`, `dim`, `b` must be valid pointers.
pub unsafe extern "C" fn sift_agg_pipe_null_payload(
    p: *mut CSiftAggPipe,
    d: i32,
    dim: *const CSiftStarDim,
    b: *mut CSiftAggPipeBatch,
    n: u32,
) {
    // SAFETY: reads `npay` and zeroes `p->dim_row[0..n]` before gathering.
    unsafe {
        let xdim = &(*(*(*p).spec).ext).dim[d as usize];
        if xdim.npay == 0 {
            return;
        }
        let dim_row = (*p).dim_row;
        ptr::write_bytes(dim_row, 0, n as usize);
        sift_agg_pipe_gather_payload(p, d, dim, b, dim_row, n);
    }
}

/// Gathers `m` pairs `idx[0..m]` from `b` into `nb` for slots `0..own` (thread-safe).
///
/// # Safety
/// `p`, `nb`, `b`, `idx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_pipe_pairs_of(
    p: *const CSiftAggPipe,
    nb: *mut CSiftAggPipeBatch,
    b: *const CSiftAggPipeBatch,
    own: i32,
    idx: *const u32,
    m: u32,
) {
    // SAFETY: `p`, `nb`, `b`, and `idx` are valid pointers.
    unsafe {
        let p = &*p;
        let b_ref = &*b;
        let nb_ref = &mut *nb;

        for s in 0..(own.max(0) as usize) {
            let src = b_ref.vec.add(s);
            if !(*src).data.is_null() {
                sift_vec_gather(
                    nb_ref.vec.add(s),
                    nb_ref.valid.add(s * VEC_WORDS),
                    (*nb_ref.data.add(s)).cast(),
                    src,
                    idx,
                    m,
                );
                sift_vec_gather_nan(
                    nb_ref.vec.add(s),
                    nb_ref.nan.add(s * VEC_WORDS),
                    src,
                    idx,
                    m,
                );
            }
        }
        let own_sel = &mut nb_ref.own;
        own_sel.mask = [0u64; VEC_WORDS];
        let pre_mask = p.pre_mask;
        let lvl0 = p.lvl[0].cast_const();
        for i in 0..(m as usize) {
            own_sel.mask[i >> 6] |= 1u64 << (i & 63);
            if pre_mask != 0 {
                let r = *idx.add(i) as usize;
                nb_ref.root_idx[i] = if ptr::eq(b, lvl0) {
                    r as u16
                } else {
                    b_ref.root_idx[r]
                };
            }
        }
        own_sel.n_raw = m as u16;
        own_sel.n_active = m as u16;
        own_sel.all_active = true;
        own_sel.has_sel = false;
    }
}

/// Builds the pair batch for dimension `d` (thread-safe when level `d + 1` is pre-allocated).
///
/// # Safety
/// `p`, `b`, `idx`, `dim_row` must be valid pointers.
pub unsafe extern "C" fn sift_agg_pipe_pairs_batch(
    p: *mut CSiftAggPipe,
    d: i32,
    b: *const CSiftAggPipeBatch,
    idx: *const u32,
    dim_row: *const u32,
    m: u32,
) -> *mut CSiftAggPipeBatch {
    // SAFETY: level `d + 1` is fetched or allocated; pay_slot and dim are valid for `d`.
    unsafe {
        let mut nb = (*p).lvl[(d + 1) as usize];
        if nb.is_null() {
            nb = sift_agg_pipe_level_of(p, d + 1);
        }
        let own = (*p).pay_slot[d as usize];
        let dim = (*p).dim[d as usize];
        sift_agg_pipe_pairs_of(p, nb, b, own, idx, m);
        sift_agg_pipe_gather_payload(p, d, dim, nb, dim_row, m);
        nb
    }
}
