//! Live C-ABI FFI exports for `src/col/f2/agg/unnest/{dict_emit,two_stream_spine,two_stream_par_fold}.c`.

use core::ptr;
use core::slice;

use sift_f2_agg::unnest::two_stream_exec::{
    build_rollup_dag, dict_resolve_todo, dict_scatter_keep, fill_dense_mask, gather_dict_fixed,
    is_outer_fixed_type, is_outer_int_type, par_arm_cap, spine_ht_insert, spine_ht_probe,
};
use sift_vec::VEC_WORDS;

/// Direct live C-ABI export of `sift_two_stream_outer_int_type` (`two_stream_spine.c`).
pub extern "C" fn sift_two_stream_outer_int_type(t: u32) -> bool {
    is_outer_int_type(t)
}

/// Direct live C-ABI export of `sift_two_stream_outer_fixed_type` (`two_stream_spine.c`).
pub extern "C" fn sift_two_stream_outer_fixed_type(t: u32) -> bool {
    is_outer_fixed_type(t)
}

/// # Safety
/// `ht` must hold `ht_mask + 1` entries; `jk` must hold `nskeys` entries.
pub unsafe extern "C" fn sift_rs_two_stream_spine_ht_insert(
    ht: *mut u32,
    ht_mask: u32,
    jk: *const i64,
    nskeys: i32,
    jv: u32,
    r: u32,
) {
    if ht.is_null() || jk.is_null() || nskeys <= 0 {
        return;
    }
    // SAFETY: caller guarantees `ht` has `ht_mask + 1` entries and `jk` has `nskeys` entries.
    unsafe {
        spine_ht_insert(
            slice::from_raw_parts_mut(ht, ht_mask as usize + 1),
            ht_mask,
            slice::from_raw_parts(jk, nskeys as usize),
            jv,
            r,
        );
    }
}

/// # Safety
/// All pointers must match their declared lengths.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_two_stream_spine_ht_probe(
    ht: *const u32,
    ht_mask: u32,
    join_keys: *const i64,
    join_valid: *const u32,
    nrows: u32,
    nskeys: i32,
    svals: *const i64,
    svalid: u32,
) -> i64 {
    if ht.is_null()
        || join_keys.is_null()
        || join_valid.is_null()
        || svals.is_null()
        || nrows == 0
        || nskeys <= 0
    {
        return -1;
    }
    let nk = nskeys as usize;
    // SAFETY: caller guarantees valid slices.
    unsafe {
        spine_ht_probe(
            slice::from_raw_parts(ht, ht_mask as usize + 1),
            ht_mask,
            slice::from_raw_parts(join_keys, (nrows as usize) * nk),
            slice::from_raw_parts(join_valid, nrows as usize),
            nk,
            slice::from_raw_parts(svals, nk),
            svalid,
        )
    }
}

/// # Safety
/// All arrays must hold `narms` (`<= 32`) entries; `nroots_out` and `nchildren_out` must be writable.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_two_stream_build_rollup_dag(
    key_masks: *const u32,
    notnulls: *const u32,
    narms: i32,
    rollup_parent_out: *mut i8,
    roots_out: *mut u8,
    children_out: *mut u8,
    nroots_out: *mut i32,
    nchildren_out: *mut i32,
) {
    if key_masks.is_null()
        || notnulls.is_null()
        || rollup_parent_out.is_null()
        || roots_out.is_null()
        || children_out.is_null()
        || nroots_out.is_null()
        || nchildren_out.is_null()
        || narms <= 0
    {
        return;
    }
    let n = (narms as usize).min(32);
    // SAFETY: caller guarantees `key_masks` and `notnulls` hold `n` entries.
    let km = unsafe { slice::from_raw_parts(key_masks, n) };
    // SAFETY: caller guarantees `notnulls` holds `n` entries.
    let nn = unsafe { slice::from_raw_parts(notnulls, n) };
    let dag = build_rollup_dag(km, nn);
    // SAFETY: output buffers have at least `n` bytes and scalar pointers are writable.
    unsafe {
        ptr::copy_nonoverlapping(dag.rollup_parent.as_ptr(), rollup_parent_out, n);
        ptr::copy_nonoverlapping(dag.roots.as_ptr(), roots_out, dag.nroots);
        ptr::copy_nonoverlapping(dag.children.as_ptr(), children_out, dag.nchildren);
        *nroots_out = dag.nroots as i32;
        *nchildren_out = dag.nchildren as i32;
    }
}

/// # Safety
/// All slices must match their declared bounds.
pub unsafe extern "C" fn sift_rs_unnest_dict_scatter_keep(
    codes: *const u32,
    valid0: *const u64,
    dict_n: u32,
    dict_keep: *const u64,
    elem_lo: u32,
    elem_hi: u32,
    batch_keep: *mut u64,
) {
    if codes.is_null() || dict_keep.is_null() || batch_keep.is_null() || elem_lo >= elem_hi {
        return;
    }
    let hi = elem_hi as usize;
    let dwords = (dict_n as usize + 1).div_ceil(64);
    let bwords = hi.div_ceil(64);
    // SAFETY: caller guarantees valid buffers covering `0..elem_hi` and `0..=dict_n`.
    let cs = unsafe { slice::from_raw_parts(codes, hi) };
    let v0 = (!valid0.is_null()).then(|| {
        // SAFETY: caller guarantees `valid0` covers `hi` bits.
        unsafe { slice::from_raw_parts(valid0, bwords) }
    });
    // SAFETY: caller guarantees `dict_keep` covers `dict_n + 1` bits.
    let dk = unsafe { slice::from_raw_parts(dict_keep, dwords) };
    // SAFETY: caller guarantees `batch_keep` has `bwords` words.
    let bk = unsafe { slice::from_raw_parts_mut(batch_keep, bwords) };
    dict_scatter_keep(cs, v0, dict_n, dk, elem_lo as usize, hi, bk);
}

/// # Safety
/// All pointers must satisfy their documented lengths.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_unnest_dict_resolve_todo(
    eidx: *const u32,
    m: u32,
    codes: *const u32,
    valid0: *const u64,
    _n_elems: u32,
    dict_n: u32,
    codes_out: *mut u32,
    e0_valid: *mut u64,
    seen: *mut u8,
    todo: *mut u32,
    elem0_all_valid_out: *mut bool,
) -> u32 {
    if eidx.is_null()
        || codes.is_null()
        || codes_out.is_null()
        || seen.is_null()
        || todo.is_null()
        || elem0_all_valid_out.is_null()
    {
        return 0;
    }
    let mu = m as usize;
    if mu == 0 {
        if !e0_valid.is_null() {
            // SAFETY: `e0_valid` has `VEC_WORDS` entries.
            unsafe { slice::from_raw_parts_mut(e0_valid, VEC_WORDS) }.fill(0);
        }
        // SAFETY: `elem0_all_valid_out` is writable.
        unsafe {
            *elem0_all_valid_out = true;
        }
        return 0;
    }
    let dn = dict_n as usize + 1;
    // SAFETY: caller guarantees `eidx` has `mu` entries.
    let ei = unsafe { slice::from_raw_parts(eidx, mu) };
    let max_e = ei
        .iter()
        .copied()
        .filter(|&e| e != u32::MAX)
        .max()
        .map_or(0usize, |e| e as usize + 1)
        .max(1);
    // SAFETY: `codes` covers every valid index in `ei`.
    let cs = unsafe { slice::from_raw_parts(codes, max_e) };
    let v0 = if valid0.is_null() {
        None
    } else {
        // SAFETY: `valid0` covers every valid index in `ei`.
        Some(unsafe { slice::from_raw_parts(valid0, max_e.div_ceil(64)) })
    };
    // SAFETY: `codes_out` has `m` writable entries.
    let co = unsafe { slice::from_raw_parts_mut(codes_out, mu) };
    let e0v = if e0_valid.is_null() {
        None
    } else {
        // SAFETY: `e0_valid` has `VEC_WORDS` entries.
        Some(unsafe { slice::from_raw_parts_mut(e0_valid, VEC_WORDS) })
    };
    // SAFETY: `seen` and `todo` have `dict_n + 1` entries.
    let sn = unsafe { slice::from_raw_parts_mut(seen, dn) };
    // SAFETY: `todo` has at least `dict_n + 1` entries.
    let td = unsafe { slice::from_raw_parts_mut(todo, dn) };
    let (ntodo, all_valid) = dict_resolve_todo(ei, cs, v0, dict_n, co, e0v, sn, td);
    // SAFETY: `elem0_all_valid_out` is writable.
    unsafe {
        *elem0_all_valid_out = all_valid;
    }
    ntodo as u32
}

/// # Safety
/// All pointers must match their declared lengths (`width * (dict_n + 1)` and `width * m`).
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_unnest_dict_gather_fixed(
    dict_data: *const u8,
    dict_valid: *const u64,
    dict_n: u32,
    codes_out: *const u32,
    m: u32,
    width: usize,
    out_data: *mut u8,
    out_valid: *mut u64,
) -> bool {
    if dict_data.is_null()
        || codes_out.is_null()
        || out_data.is_null()
        || out_valid.is_null()
        || width == 0
    {
        return true;
    }
    let dn = dict_n as usize + 1;
    let mu = m as usize;
    // SAFETY: caller guarantees valid source and destination buffers.
    let dd = unsafe { slice::from_raw_parts(dict_data, dn * width) };
    let dv = if dict_valid.is_null() {
        None
    } else {
        // SAFETY: `dict_valid` covers `dict_n + 1` bits.
        Some(unsafe { slice::from_raw_parts(dict_valid, dn.div_ceil(64)) })
    };
    // SAFETY: `codes_out` has `m` entries.
    let co = unsafe { slice::from_raw_parts(codes_out, mu) };
    // SAFETY: `out_data` holds `m * width` bytes and `out_valid` holds `VEC_WORDS` words.
    let od = unsafe { slice::from_raw_parts_mut(out_data, mu * width) };
    // SAFETY: `out_valid` holds `VEC_WORDS` words.
    let ov = unsafe { &mut *out_valid.cast::<[u64; VEC_WORDS]>() };
    gather_dict_fixed(dd, dv, co, width, od, ov)
}

/// # Safety
/// `mask` must point to `VEC_WORDS` writable `u64`s.
pub unsafe extern "C" fn sift_rs_unnest_fill_dense_mask(mask: *mut u64, m: u32) {
    if mask.is_null() {
        return;
    }
    // SAFETY: caller guarantees `mask` has `VEC_WORDS` entries.
    fill_dense_mask(unsafe { &mut *mask.cast::<[u64; VEC_WORDS]>() }, m as usize);
}

pub extern "C" fn sift_rs_two_stream_par_arm_cap(
    budget: u64,
    narms: i32,
    cell_sz: usize,
    max_cap: u32,
) -> u32 {
    par_arm_cap(budget, narms, cell_sz, max_cap)
}
