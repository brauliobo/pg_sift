//! Live C-ABI exports for `src/agg/par/tseries.h`, replacing `src/agg/par/tseries.c` (202 LOC).
//!
//! Thin FFI boundary delegating window masking, validity bitmaps, selection extraction,
//! and null-aware/non-null batch packing to `#![forbid(unsafe_code)]`
//! `sift_agg_exec::tseries_fast`.

use core::ffi::{CStr, c_char, c_int};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;
use sift_pg_core::sys::runtime::shm_par::sift_err_fill;

use sift_agg_exec::tseries_fast::{
    TSeriesPackErr, tseries_extract_sel, tseries_pack_key_nonnull, tseries_pack_null_aware,
    tseries_pack_sum_nonnull, tseries_valid_from_isnull, tseries_window_mask,
};
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::abi::vec::{CSiftBatchSel, SVEC_I64};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::win::datebin::sift_datebin_batch;
use crate::win::tseries::CSiftDateBin;

use crate::group::cmp::CSiftArena;

use crate::consts::SIFT_ARENA_ALIGN;
use crate::shared::plan_consts::SDB_OK;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SIFT_ERR_ARENA_FULL;
#[allow(unused_imports)]
use sift_pg_base::abi::consts::SIFT_ERR_SERIAL;
use sift_pg_base::abi::consts::SIFT_VEC_PAD;

/// C-ABI mirror of `SiftTsKey` (`src/agg/par/tseries.h`, size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTsKey {
    pub at: c_int,
    pub binned: bool,
    pub bin: CSiftDateBin,
}

/// C-ABI mirror of `SiftTsShape` prefix (`src/agg/par/tseries.h`, `nk`/`key`/`nsum`/`sum_at`/`ncount`/`count_at`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTsShape {
    pub nk: c_int,
    pub key: [CSiftTsKey; 32],
    pub nsum: c_int,
    pub sum_at: [c_int; 64],
    pub ncount: c_int,
    pub count_at: [c_int; 64],
}

/// C-ABI mirror of `SiftParCol` (`src/agg/par/tseries.h`, size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParCol {
    pub v: *const i64,
    pub isnull: *const bool,
}

/// C-ABI mirror of `SiftParGroupBatch` (`src/agg/par/group.h`, size 1040).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftParGroupBatch {
    pub n: u32,
    pub key: [*const u64; 33],
    pub str_cols: [*const core::ffi::c_void; 32],
    pub arg: [*const u64; 64],
}

/// C-ABI mirror of `SiftErr` (`src/core/par/arena.h`, size 120).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftErr {
    pub code: u32,
    pub arg0: u32,
    pub arg1: u32,
    pub hint: *const c_char,
    pub msg: [c_char; 96],
}

#[inline]
unsafe fn arena_full(a: &CSiftArena, err: *mut CSiftErr) -> bool {
    // SAFETY: `sift_err_fill` copies the NUL-terminated message into `err`.
    unsafe {
        sift_err_fill(
            err.cast(),
            SIFT_ERR_ARENA_FULL,
            0,
            a.cap.saturating_sub(a.used) as u32,
            c"the arena of the thread has no room for a granule".as_ptr(),
        );
    }
    false
}

#[inline]
unsafe fn serial_err(err: *mut CSiftErr, msg: &CStr) -> bool {
    // SAFETY: `sift_err_fill` copies `msg` into `err`.
    unsafe { sift_err_fill(err.cast(), SIFT_ERR_SERIAL, 0, 0, msg.as_ptr()) };
    false
}

unsafe fn bin_column(
    k: &CSiftTsKey,
    c: &CSiftParCol,
    active: &[u64],
    n: usize,
    a: &mut CSiftArena,
    err: *mut CSiftErr,
) -> *const i64 {
    let bs_p = a
        .alloc(size_of::<CSiftBatchSel>(), SIFT_ARENA_ALIGN, false)
        .cast::<CSiftBatchSel>();
    let valid_p = a
        .alloc(VEC_WORDS * size_of::<u64>(), SIFT_ARENA_ALIGN, false)
        .cast::<u64>();
    let bins_p = a
        .alloc(
            n.max(1) * size_of::<i64>() + SIFT_VEC_PAD,
            SIFT_ARENA_ALIGN,
            false,
        )
        .cast::<i64>();
    if bs_p.is_null() || valid_p.is_null() || bins_p.is_null() {
        // SAFETY: records arena full error.
        unsafe { arena_full(a, err) };
        return ptr::null();
    }
    // SAFETY: `bs_p`, `valid_p`, and `c.isnull[..n]` are valid per caller contract.
    let (bs, valid, isnull_all) = unsafe {
        (
            &mut *bs_p,
            slice::from_raw_parts_mut(valid_p, VEC_WORDS),
            slice::from_raw_parts(c.isnull, n),
        )
    };
    let mut at = 0usize;
    while at < n {
        let cnt = (n - at).min(VEC_LEN);
        let n_act = tseries_window_mask(&active[at / 64..], cnt, &mut bs.mask);
        bs.n_raw = cnt as u16;
        bs.all_active = false;
        bs.has_sel = false;
        bs.n_active = n_act;
        if n_act == 0 {
            at += VEC_LEN;
            continue;
        }
        tseries_valid_from_isnull(&isnull_all[at..at + cnt], valid);
        let mut err_row = 0u32;
        // SAFETY: `c.v[at..at+cnt]` and `bins_p[at..at+cnt]` are valid for `sift_datebin_batch`.
        let st = unsafe {
            let in_vec = CSiftVec {
                data: c.v.add(at).cast_mut().cast(),
                valid: valid_p,
                sel: ptr::null_mut(),
                len: cnt as u16,
                all_valid: false,
                dense: false,
                r#type: SVEC_I64,
                scale: 0,
                dict: ptr::null(),
                nan: ptr::null(),
                typid: 0,
                typlen: 0,
                typbyval: false,
            };
            sift_datebin_batch(&k.bin, bs, &in_vec, bins_p.add(at), &mut err_row)
        };
        if st != SDB_OK {
            // SAFETY: records serial fallback error.
            unsafe { serial_err(err, c"a bin that raises is the scan's") };
            return ptr::null();
        }
        at += VEC_LEN;
    }
    bins_p
}

#[inline]
unsafe fn col_isnull_slice<'a>(c: &CSiftParCol, n: usize) -> &'a [bool] {
    if n == 0 || c.isnull.is_null() {
        &[]
    } else {
        // SAFETY: `c.isnull` has `n` readable bools.
        unsafe { slice::from_raw_parts(c.isnull, n) }
    }
}

/// Prepares a time-series batch for parallel worker aggregation (`sift_tseries_batch`).
///
/// # Safety
/// All pointer arguments must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tseries_batch(
    sh: *const CSiftTsShape,
    col: *const CSiftParCol,
    active: *const u64,
    nact: u32,
    n: c_int,
    a: *mut CSiftArena,
    err: *mut CSiftErr,
    out: *mut CSiftParGroupBatch,
) -> bool {
    let n_usize = n.max(0) as usize;
    let nact_usize = nact as usize;
    let words = n_usize.div_ceil(64);
    // SAFETY: `sh`, `a`, and `active[..words]` are valid per caller contract.
    let (shape, arena, act_s) = unsafe {
        (
            &*sh,
            &mut *a,
            if words == 0 {
                &[]
            } else {
                slice::from_raw_parts(active, words)
            },
        )
    };
    let nk = shape.nk as usize;
    let nsum = shape.nsum as usize;
    let ncount = shape.ncount as usize;
    let mut bins = [ptr::null::<i64>(); 32];
    let mut key = [ptr::null_mut::<u64>(); 32];
    let mut sum = [ptr::null_mut::<u64>(); 64];

    for j in 0..nk {
        key[j] = arena
            .alloc(nact_usize * size_of::<u64>(), 8, false)
            .cast::<u64>();
        if key[j].is_null() {
            // SAFETY: records arena full.
            return unsafe { arena_full(arena, err) };
        }
        if shape.key[j].binned {
            // SAFETY: `col[shape.key[j].at]` is valid.
            let bp = unsafe {
                bin_column(
                    &shape.key[j],
                    &*col.add(shape.key[j].at as usize),
                    act_s,
                    n_usize,
                    arena,
                    err,
                )
            };
            if bp.is_null() {
                return false;
            }
            bins[j] = bp;
        }
    }
    for slot in sum.iter_mut().take(nsum) {
        *slot = arena
            .alloc(nact_usize * size_of::<u64>(), 8, false)
            .cast::<u64>();
        if slot.is_null() {
            // SAFETY: records arena full.
            return unsafe { arena_full(arena, err) };
        }
    }

    // SAFETY: checks whether any participating column contains NULLs.
    let any_null = unsafe {
        (0..nk)
            .any(|j| col_isnull_slice(&*col.add(shape.key[j].at as usize), n_usize).contains(&true))
            || (0..nsum).any(|m| {
                col_isnull_slice(&*col.add(shape.sum_at[m] as usize), n_usize).contains(&true)
            })
            || (0..ncount).any(|c| {
                col_isnull_slice(&*col.add(shape.count_at[c] as usize), n_usize).contains(&true)
            })
    };

    if any_null {
        // SAFETY: constructs slices for all participating input/output columns once at boundary.
        let res = unsafe {
            let mut count_nulls = [&[][..]; 64];
            for (c, dst) in count_nulls.iter_mut().enumerate().take(ncount) {
                *dst = col_isnull_slice(&*col.add(shape.count_at[c] as usize), n_usize);
            }
            let mut sum_vals = [&[][..]; 64];
            let mut sum_nulls = [&[][..]; 64];
            let mut sum_out: [&mut [u64]; 64] = core::array::from_fn(|_| &mut [][..]);
            for m in 0..nsum {
                let sc = &*col.add(shape.sum_at[m] as usize);
                sum_vals[m] = slice::from_raw_parts(sc.v, n_usize);
                sum_nulls[m] = col_isnull_slice(sc, n_usize);
                sum_out[m] = slice::from_raw_parts_mut(sum[m], nact_usize);
            }
            let mut key_vals = [&[][..]; 32];
            let mut key_nulls = [&[][..]; 32];
            let mut key_out: [&mut [u64]; 32] = core::array::from_fn(|_| &mut [][..]);
            for j in 0..nk {
                let kc = &*col.add(shape.key[j].at as usize);
                let src_p = if !bins[j].is_null() { bins[j] } else { kc.v };
                key_vals[j] = slice::from_raw_parts(src_p, n_usize);
                key_nulls[j] = col_isnull_slice(kc, n_usize);
                key_out[j] = slice::from_raw_parts_mut(key[j], nact_usize);
            }
            tseries_pack_null_aware(
                act_s,
                &count_nulls[..ncount],
                &sum_vals[..nsum],
                &sum_nulls[..nsum],
                &key_vals[..nk],
                &key_nulls[..nk],
                &mut sum_out[..nsum],
                &mut key_out[..nk],
            )
        };
        if let Err(e) = res {
            let msg = match e {
                TSeriesPackErr::NullInCountedCol => c"a NULL in a counted column",
                TSeriesPackErr::NullInSummedCol => c"a NULL in a summed column",
                TSeriesPackErr::KeyCollidesWithNullWord => {
                    c"a key that is the word of the NULL key"
                }
            };
            // SAFETY: records serial fallback.
            return unsafe { serial_err(err, msg) };
        }
    } else {
        let sel_slice = if nact_usize < n_usize {
            let sp = arena
                .alloc(nact_usize.max(1) * size_of::<u32>(), 8, false)
                .cast::<u32>();
            if sp.is_null() {
                // SAFETY: records arena full.
                return unsafe { arena_full(arena, err) };
            }
            // SAFETY: `sp` holds `nact_usize` writable `u32`s.
            let sel_mut = unsafe { slice::from_raw_parts_mut(sp, nact_usize) };
            tseries_extract_sel(act_s, sel_mut);
            Some(&*sel_mut)
        } else {
            None
        };
        for (m, &dst_sum) in sum.iter().enumerate().take(nsum) {
            // SAFETY: `col[sum_at[m]].v[..n]` and `dst_sum[..nact]` are valid.
            let (src, dst) = unsafe {
                (
                    slice::from_raw_parts((*col.add(shape.sum_at[m] as usize)).v, n_usize),
                    slice::from_raw_parts_mut(dst_sum, nact_usize),
                )
            };
            tseries_pack_sum_nonnull(src, sel_slice, dst);
        }
        for j in 0..nk {
            // SAFETY: `src[..n]` and `key[j][..nact]` are valid.
            let (src, dst) = unsafe {
                let src_p = if !bins[j].is_null() {
                    bins[j]
                } else {
                    (*col.add(shape.key[j].at as usize)).v
                };
                (
                    slice::from_raw_parts(src_p, n_usize),
                    slice::from_raw_parts_mut(key[j], nact_usize),
                )
            };
            if !tseries_pack_key_nonnull(src, sel_slice, dst) {
                // SAFETY: records serial fallback.
                return unsafe { serial_err(err, c"a key that is the word of the NULL key") };
            }
        }
    }

    // SAFETY: writes output batch pointers.
    unsafe {
        (*out).n = nact;
        for (dst, &src_p) in (*out).key.iter_mut().zip(key.iter()).take(nk) {
            *dst = src_p.cast_const();
        }
        for (dst, &src_p) in (*out).arg.iter_mut().zip(sum.iter()).take(nsum) {
            *dst = src_p.cast_const();
        }
    }
    true
}

const _: () = {
    assert!(size_of::<CSiftDateBin>() == 24);
    assert!(size_of::<CSiftTsKey>() == 32);
    assert!(offset_of!(CSiftTsShape, key) == 8);
    assert!(offset_of!(CSiftTsShape, nsum) == 1032);
    assert!(offset_of!(CSiftTsShape, sum_at) == 1036);
    assert!(offset_of!(CSiftTsShape, ncount) == 1292);
    assert!(offset_of!(CSiftTsShape, count_at) == 1296);
    assert!(size_of::<CSiftParCol>() == 16);
    assert!(size_of::<CSiftParGroupBatch>() == 1040);
    assert!(offset_of!(CSiftParGroupBatch, arg) == 528);
    assert!(size_of::<CSiftErr>() == 120);
};
