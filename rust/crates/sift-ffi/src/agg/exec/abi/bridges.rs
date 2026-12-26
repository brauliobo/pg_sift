//! Thin `ffi_guard`-backed C-ABI bridges for stateful C helpers moved into `#![forbid(unsafe_code)]`
//! crates (`sift-agg-exec` and `sift-agg-two`):
//! - `src/agg/unnest/month_shift.c`
//! - `src/agg/win/{func,frame_plan,spill}.c`
//! - `src/agg/topn/win_batch.c`
//! - `src/agg/two/exec_cohort.c`
//! - `src/agg/par/threads_pg_ext.c`

use crate::guard::opt_slice_mut;
use core::ffi::{CStr, c_char, c_int};
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::unnest_plan::{WinOrdItem, par_distinct_direct_slots, sort_win_ord};
use sift_agg_exec::win::frame_math::{
    FrameDesc, spill_compare_fixed_rows, spill_state_code, validate_rolling_frame,
    win_func_arg_type_ok, win_func_kind_by_name, win_func_result_oid, win_spec_order_free,
};
use sift_agg_two::cohort::{remap_coverage_masks, xdim_keys_match};

use crate::guard::run_ffi;

use crate::agg::exec::common::opt_slice;
use crate::agg::exec::win::frame::with_win_func_flags;
use crate::agg::exec::win::stream_abi::{CSiftWinFrame, CSiftWindowSpec};

// ---- win/{func,frame_plan,spill}.c ----

/// Maps a `pg_catalog` window function name to `SiftWinFuncKind`.
///
/// # Safety
/// `name` must be a valid NUL-terminated string; `kind_out` must be writable when non-null.
pub(crate) unsafe fn sift_rs_win_func_kind_by_name(
    name: *const c_char,
    kind_out: *mut u32,
) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: caller passes a valid NUL-terminated C string.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    let Some(k) = win_func_kind_by_name(bytes) else {
        return false;
    };
    if !kind_out.is_null() {
        // SAFETY: caller provides writable `kind_out`.
        unsafe { *kind_out = k };
    }
    true
}

/// Returns PostgreSQL result type OID for a window function kind over `arg_oid`.
pub(crate) fn sift_rs_win_func_result_oid(kind: u32, arg_oid: u32) -> u32 {
    win_func_result_oid(kind, arg_oid)
}

/// Validates PostgreSQL argument type OID for a window function kind.
pub(crate) fn sift_rs_win_func_arg_type_ok(kind: u32, typid: u32) -> bool {
    win_func_arg_type_ok(kind, typid)
}

/// Checks whether a `SiftWindowSpec` is invariant to intra-peer row order.
///
/// # Safety
/// `spec` must point to a valid `CSiftWindowSpec` with `spec.funcs` covering `n_funcs`.
pub(crate) unsafe fn sift_rs_win_order_free(spec: *const CSiftWindowSpec) -> bool {
    // SAFETY: `spec` and `spec.funcs` are valid per caller contract.
    unsafe {
        with_win_func_flags(
            spec,
            |fs| fs.range_frame,
            |sp, kinds, ranges| {
                let fr = FrameDesc {
                    mode: sp.frame.mode,
                    start_kind: sp.frame.start_kind,
                    end_kind: sp.frame.end_kind,
                    exclude: sp.frame.exclude,
                    start_off: sp.frame.start_off,
                    end_off: sp.frame.end_off,
                };
                win_spec_order_free(sp.has_frame, fr, kinds, ranges)
            },
        )
    }
    .unwrap_or(false)
}

/// Validates a custom `ROWS` frame for rolling execution and writes signed `(start, end)` offsets.
///
/// # Safety
/// `fr`, `start_out`, and `end_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_win_validate_rolling_frame(
    fr: *const CSiftWinFrame,
    limit: i32,
    start_out: *mut i32,
    end_out: *mut i32,
) -> bool {
    if fr.is_null() {
        return false;
    }
    // SAFETY: `fr` points to a valid `CSiftWinFrame`.
    let f = unsafe { *fr };
    let desc = FrameDesc {
        mode: f.mode,
        start_kind: f.start_kind,
        end_kind: f.end_kind,
        exclude: f.exclude,
        start_off: f.start_off,
        end_off: f.end_off,
    };
    let Some((s, e)) = validate_rolling_frame(desc, limit) else {
        return false;
    };
    if !start_out.is_null() {
        // SAFETY: caller provides writable `start_out`.
        unsafe { *start_out = s };
    }
    if !end_out.is_null() {
        // SAFETY: caller provides writable `end_out`.
        unsafe { *end_out = e };
    }
    true
}

/// Computes the spill sort state code for `SiftWinSpill`.
pub(crate) fn sift_rs_win_spill_state_code(desc: bool, nulls_first: bool, state: u8) -> i16 {
    spill_state_code(desc, nulls_first, state)
}

/// Compares two fixed-key spilled window rows (`compare_fixed_row` in `src/agg/win/spill.c`).
///
/// # Safety
/// `a`/`b` must cover `alen`/`blen` bytes; `is_float`/`desc` must cover `n_ord` entries.
pub unsafe extern "C" fn sift_rs_win_spill_cmp_fixed(
    a: *const u8,
    alen: u32,
    ak0: u64,
    b: *const u8,
    blen: u32,
    bk0: u64,
    n_ord: c_int,
    is_float: *const bool,
    desc: *const bool,
) -> c_int {
    if n_ord <= 0 || a.is_null() || b.is_null() || is_float.is_null() || desc.is_null() {
        return i32::from(ak0 > bk0) - i32::from(ak0 < bk0);
    }
    let n = n_ord as usize;
    // SAFETY: caller guarantees slice bounds match `alen`, `blen`, and `n_ord`.
    let (sa, sb, sf, sd) = unsafe {
        (
            slice::from_raw_parts(a, alen as usize),
            slice::from_raw_parts(b, blen as usize),
            slice::from_raw_parts(is_float, n),
            slice::from_raw_parts(desc, n),
        )
    };
    spill_compare_fixed_rows(sa, ak0, sb, bk0, sf, sd)
}

// ---- topn/win_batch.c ----

/// Sorts Top-N winner fetch descriptors by `(src, tid, pos)` in place.
///
/// # Safety
/// `items` must point to `n` writable `WinOrdItem` entries.
pub(crate) unsafe fn sift_rs_topn_sort_win_ord(items: *mut WinOrdItem, n: c_int) -> SiftStatus {
    // SAFETY: `run_ffi` guards panic boundary.
    unsafe {
        run_ffi(core::ptr::null_mut::<SiftErrBuf>(), || {
            sort_win_ord(opt_slice_mut(items, usize::try_from(n).unwrap_or(0)));
            Ok(())
        })
    }
}

/// C-ABI mirror of `SiftTwoGranCov` (`src/agg/unnest/cells_two.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftTwoGranCov {
    pub part_gen: u64,
    pub granule: u32,
    pub arm_mask: u32,
    pub whole_granule: bool,
    pub nmonths: u32,
    pub day_lo: *mut i32,
    pub day_hi: *mut i32,
}

const _: () = {
    assert!(core::mem::size_of::<CSiftTwoGranCov>() == 40);
};

// ---- two/exec_cohort.c ----

/// Checks whether two star-join dimension key descriptors match for shared cohort execution.
///
/// # Safety
/// Array pointers must cover `nkeys` entries when `nkeys > 0`.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_two_xdim_keys_match(
    x_mode: u32,
    y_mode: u32,
    x_nkeys: c_int,
    y_nkeys: c_int,
    x_null_safe: u32,
    y_null_safe: u32,
    keeps_fact: bool,
    require_plain_attr: bool,
    x_kx: *const c_int,
    y_kx: *const c_int,
    x_fsrc: *const u32,
    y_fsrc: *const u32,
    x_fatt: *const c_int,
    y_fatt: *const c_int,
    x_ftype: *const u32,
    y_ftype: *const u32,
) -> bool {
    if x_nkeys != y_nkeys || x_nkeys < 0 {
        return false;
    }
    let n = x_nkeys as usize;
    if n == 0 {
        return x_mode == y_mode && x_null_safe == y_null_safe;
    }
    if x_kx.is_null()
        || y_kx.is_null()
        || x_fsrc.is_null()
        || y_fsrc.is_null()
        || x_fatt.is_null()
        || y_fatt.is_null()
        || x_ftype.is_null()
        || y_ftype.is_null()
    {
        return false;
    }
    // SAFETY: caller guarantees `n` readable elements in each key array.
    unsafe {
        xdim_keys_match(
            x_mode,
            y_mode,
            x_null_safe,
            y_null_safe,
            keeps_fact,
            require_plain_attr,
            opt_slice(x_kx, n),
            opt_slice(y_kx, n),
            opt_slice(x_fsrc, n),
            opt_slice(y_fsrc, n),
            opt_slice(x_fatt, n),
            opt_slice(y_fatt, n),
            opt_slice(x_ftype, n),
            opt_slice(y_ftype, n),
        )
    }
}

/// Remaps cohort coverage arm masks from cohort indices to stream indices.
///
/// # Safety
/// `entries` must cover `nentries`; `stream_pos` must cover `ncohort`; outputs must be writable.
pub unsafe extern "C" fn sift_rs_two_remap_cov_masks(
    entries: *mut CSiftTwoGranCov,
    nentries: c_int,
    stream_pos: *const c_int,
    ncohort: c_int,
    nstream: c_int,
    all_mask_out: *mut u32,
    partial_out: *mut bool,
) -> SiftStatus {
    // SAFETY: `run_ffi` guards panic boundary.
    unsafe {
        run_ffi(core::ptr::null_mut::<SiftErrBuf>(), || {
            if nstream <= 0 || nstream > 32 || stream_pos.is_null() || ncohort <= 0 {
                return Ok(());
            }
            let pos = slice::from_raw_parts(stream_pos, ncohort as usize);
            let ents = if entries.is_null() || nentries <= 0 {
                &mut [][..]
            } else {
                slice::from_raw_parts_mut(entries, nentries as usize)
            };
            let mut masks: Vec<u32> = ents.iter().map(|e| e.arm_mask).collect();
            let (all_mask, partial) = remap_coverage_masks(&mut masks, pos, nstream as usize);
            for (ent, m) in ents.iter_mut().zip(masks) {
                ent.arm_mask = m;
            }
            if !all_mask_out.is_null() {
                *all_mask_out = all_mask;
            }
            if !partial_out.is_null() {
                *partial_out = partial;
            }
            Ok(())
        })
    }
}

// ---- par/threads_pg_ext.c ----

/// Checks direct-indexed table eligibility for single-int-key parallel `COUNT(DISTINCT)`.
///
/// # Safety
/// `direct_n_out` must be null or writable.
pub unsafe extern "C" fn sift_rs_par_distinct_direct_slots(
    lo: i64,
    hi: i64,
    has_null: bool,
    state_cap: u64,
    key_head_words: u64,
    nsum: u32,
    nmm: u32,
    direct_n_out: *mut u32,
) -> bool {
    let Some(n) = par_distinct_direct_slots(lo, hi, has_null, state_cap, key_head_words, nsum, nmm)
    else {
        return false;
    };
    if !direct_n_out.is_null() {
        // SAFETY: caller provides writable `direct_n_out`.
        unsafe { *direct_n_out = n };
    }
    true
}
