//! Thin C-ABI shims for Format 1 pre-aggregate evaluation, rollup mapping,
//! presence chunking, cube histogram binding, dict-count/range-count logic,
//! and segment fast-path tracking (`src/col/f1_engine/pg_preagg_{a,b,b_ext}.c`)
//! backed by `#![forbid(unsafe_code)]` `sift_f1_col::engine::preagg_eval`.

use core::ffi::{c_int, c_void};

use sift_f1_col::engine::preagg_eval::{
    CubeAggMeta, IntRangeBound, cube_bind_hist_slots, cube_seg_leaf_select, dict_count_implies,
    eval_cube_unit_verdict, eval_zone_tests_net, expand_presence_chunks, leaf_pred_passes_int,
    leaf_pred_passes_str_eq, leaf_pred_verdict, rollup_collect_dims, rollup_map_dims,
};

use crate::guard::{opt_slice, opt_slice_mut};

/// C-ABI descriptor matching `CubeAggMeta`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCubeAggMetaC {
    pub kind: c_int,
    pub leaf: c_int,
    pub is_float: bool,
    pub linear: bool,
    pub sketch: bool,
}

/// Evaluates `leaf_pred_verdict`.
///
/// # Safety
/// `set[..n]` must be readable when `n > 0`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_leaf_verdict(
    kind: c_int,
    op: c_int,
    val: i64,
    set: *const i64,
    n: c_int,
    has_str: bool,
    nvals: i64,
    nnull: i64,
    has_minmax: bool,
    zmin: i64,
    zmax: i64,
    overflow: bool,
) -> c_int {
    // SAFETY: `set[..n]` is readable when non-null.
    let s = unsafe { opt_slice(set, n.max(0) as usize) };
    leaf_pred_verdict(
        kind, op, val, s, has_str, nvals, nnull, has_minmax, zmin, zmax, overflow,
    )
}

/// Evaluates `leaf_pred_passes_int`.
///
/// # Safety
/// `set[..n]` must be readable when `n > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_leaf_passes_int(
    kind: c_int,
    op: c_int,
    val: i64,
    set: *const i64,
    n: c_int,
    is_null: bool,
    key: i64,
) -> bool {
    // SAFETY: `set[..n]` is readable when non-null.
    let s = unsafe { opt_slice(set, n.max(0) as usize) };
    leaf_pred_passes_int(kind, op, val, s, is_null, key)
}

/// Evaluates string equality / ANY predicate against `val_bytes[..val_len]`.
///
/// # Safety
/// `ptrs[..n]`, `lens[..n]`, and `val_bytes[..val_len]` must be readable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_leaf_passes_str_eq(
    kind: c_int,
    op: c_int,
    ptrs: *const *const u8,
    lens: *const u32,
    n: c_int,
    val_bytes: *const u8,
    val_len: u32,
) -> bool {
    let nu = n.max(0) as usize;
    // SAFETY: input pointer/length arrays are valid.
    let (ps, ls, val) = unsafe {
        (
            opt_slice(ptrs, nu),
            opt_slice(lens, nu),
            opt_slice(val_bytes, val_len as usize),
        )
    };
    let mut needles = Vec::with_capacity(nu);
    for i in 0..nu {
        // SAFETY: `ps[i]` is readable for `ls[i]` bytes.
        needles.push(unsafe { opt_slice(ps[i], ls[i] as usize) });
    }
    leaf_pred_passes_str_eq(kind, op, &needles, val)
}

/// Evaluates `sift_f1_zone_tests_net`.
///
/// # Safety
/// `kinds[..n]`, `leaves[..n]`, and `verdict_cb` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_zone_tests_net(
    kinds: *const c_int,
    leaves: *const c_int,
    n: c_int,
    verdict_cb: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
) -> c_int {
    let nu = n.max(0) as usize;
    // SAFETY: `kinds[..n]` and `leaves[..n]` are readable.
    let (ks, ls) = unsafe { (opt_slice(kinds, nu), opt_slice(leaves, nu)) };
    let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
    eval_zone_tests_net(&pairs, |i| {
        let cb = verdict_cb?;
        // SAFETY: `cb` returns `-1` for unavailable zone or `0..=2` verdict.
        let v = unsafe { cb(arg, i as c_int) };
        if v < 0 { None } else { Some(v) }
    })
}

/// Evaluates `cube_unit_verdict`.
///
/// # Safety
/// `kinds[..n]`, `leaves[..n]`, output pointers, and `verdict_cb` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_cube_unit_verdict(
    kinds: *const c_int,
    leaves: *const c_int,
    n: c_int,
    hist_leaf: c_int,
    verdict_cb: Option<unsafe extern "C" fn(*mut c_void, c_int) -> c_int>,
    arg: *mut c_void,
    except_out: *mut c_int,
    alone_out: *mut bool,
    by_group_out: *mut bool,
) -> c_int {
    let nu = n.max(0) as usize;
    // SAFETY: `kinds[..n]` and `leaves[..n]` are readable.
    let (ks, ls) = unsafe { (opt_slice(kinds, nu), opt_slice(leaves, nu)) };
    let pairs: Vec<(i32, i32)> = ks.iter().copied().zip(ls.iter().copied()).collect();
    let (v, exc, alone, by_grp) = eval_cube_unit_verdict(&pairs, hist_leaf, |i| {
        let cb = verdict_cb?;
        // SAFETY: `cb` returns `-1` for unavailable zone or `0..=2` verdict.
        let r = unsafe { cb(arg, i as c_int) };
        if r < 0 { None } else { Some(r) }
    });
    // SAFETY: output pointers are writable.
    unsafe {
        *except_out = exc;
        *alone_out = alone;
        *by_group_out = by_grp;
    }
    v
}

impl From<&SiftCubeAggMetaC> for CubeAggMeta {
    fn from(a: &SiftCubeAggMetaC) -> Self {
        Self {
            kind: a.kind,
            leaf: a.leaf,
            is_float: a.is_float,
            linear: a.linear,
            sketch: a.sketch,
        }
    }
}

/// Evaluates `cube_bind_hist`, writing bound measure slots to `slots_out[..naggs]`.
///
/// # Safety
/// All slices must have valid lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_cube_bind_hist(
    aggs: *const SiftCubeAggMetaC,
    naggs: c_int,
    key_leaf0: c_int,
    hist_leaf: c_int,
    hist_meas: *const c_int,
    has_sum: *const bool,
    has_sumf: *const bool,
    has_minmax: *const bool,
    nmeas: c_int,
    slots_out: *mut c_int,
) -> bool {
    let na = naggs.max(0) as usize;
    let nm = nmeas.max(0) as usize;
    // SAFETY: caller provides valid metadata and measure slices.
    let aslice = unsafe { opt_slice(aggs, na) };
    let metas: Vec<CubeAggMeta> = aslice.iter().map(CubeAggMeta::from).collect();
    // SAFETY: caller provides valid measure arrays of length `nm` and `slots_out[..na]`.
    let slots_opt = unsafe {
        cube_bind_hist_slots(
            &metas,
            key_leaf0,
            hist_leaf,
            opt_slice(hist_meas, nm),
            opt_slice(has_sum, nm),
            opt_slice(has_sumf, nm),
            opt_slice(has_minmax, nm),
        )
    };
    let Some(slots) = slots_opt else {
        return false;
    };
    // SAFETY: `slots_out` has capacity `na`.
    unsafe { opt_slice_mut(slots_out, na) }.copy_from_slice(&slots);
    true
}

/// Evaluates `sift_f1_cube_seg_leaf`.
///
/// # Safety
/// `pred_leaves[..npred]` must be readable when `npred > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_cube_seg_leaf(
    hist_leaf: c_int,
    hist_text: bool,
    nkeys: c_int,
    has_cal_key: bool,
    dist_leaf: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
) -> c_int {
    // SAFETY: `pred_leaves[..npred]` is readable when non-null.
    let pl = unsafe { opt_slice(pred_leaves, npred.max(0) as usize) };
    cube_seg_leaf_select(hist_leaf, hist_text, nkeys, has_cal_key, dist_leaf, pl)
}

/// Deduplicates rollup dimension leaves into `dims_out[..max_rdims]`, returning count or `0` if invalid.
///
/// # Safety
/// All slices must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_rollup_collect_dims(
    key_leaves: *const c_int,
    nkeys: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
    max_rdims: c_int,
    dims_out: *mut c_int,
) -> c_int {
    let mr = max_rdims.max(0) as usize;
    // SAFETY: input/output slices are valid.
    let (ks, ps, out) = unsafe {
        (
            opt_slice(key_leaves, nkeys.max(0) as usize),
            opt_slice(pred_leaves, npred.max(0) as usize),
            opt_slice_mut(dims_out, mr),
        )
    };
    match rollup_collect_dims(ks, ps, mr) {
        Some(dims) => {
            out[..dims.len()].copy_from_slice(&dims);
            dims.len() as c_int
        }
        None => 0,
    }
}

/// Maps key & predicate leaves into loaded rollup dim indices (`sift_f1_rollup_read`).
///
/// # Safety
/// All slices must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_rollup_map_dims(
    rdims: *const c_int,
    rhas_dict: *const bool,
    nrdims: c_int,
    key_leaves: *const c_int,
    key_text: *const bool,
    nkeys: c_int,
    pred_leaves: *const c_int,
    npred: c_int,
    kdim_out: *mut c_int,
    pdim_out: *mut c_int,
) -> bool {
    let (nr, nk, np) = (
        nrdims.max(0) as usize,
        nkeys.max(0) as usize,
        npred.max(0) as usize,
    );
    // SAFETY: all input slices match their passed lengths.
    let mapped = unsafe {
        rollup_map_dims(
            opt_slice(rdims, nr),
            opt_slice(rhas_dict, nr),
            opt_slice(key_leaves, nk),
            opt_slice(key_text, nk),
            opt_slice(pred_leaves, np),
        )
    };
    let Some((kd, pd)) = mapped else {
        return false;
    };
    // SAFETY: output slices have lengths `nk` and `np`.
    unsafe {
        opt_slice_mut(kdim_out, nk).copy_from_slice(&kd);
        opt_slice_mut(pdim_out, np).copy_from_slice(&pd);
    }
    true
}

/// Expands `SiftSrcPresence` keys/bitmap in chunks of `chunk_max`, invoking `flush_cb`.
///
/// # Safety
/// `keys[..nkeys]`, `words[..nwords*8]`, and `flush_cb` must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_presence_chunks(
    keys: *const i64,
    nkeys: u32,
    wbase: i64,
    words: *const u8,
    nwords: u64,
    chunk_max: u32,
    flush_cb: Option<unsafe extern "C" fn(*mut c_void, *const i64, u32)>,
    arg: *mut c_void,
) {
    // SAFETY: input slices are valid when non-null.
    let (ks, ws) = unsafe {
        (
            opt_slice(keys, nkeys as usize),
            opt_slice(words, (nwords as usize).saturating_mul(8)),
        )
    };
    if let Some(cb) = flush_cb {
        expand_presence_chunks(ks, wbase, ws, nwords, chunk_max.max(1) as usize, |chunk| {
            // SAFETY: `chunk` is valid for `chunk.len()` `i64`s.
            unsafe { cb(arg, chunk.as_ptr(), chunk.len() as u32) };
        });
    }
}

/// Applies B-tree strategy `strat` with `x` to `[lo, hi]` with overflow protection (`rc_bind`).
///
/// # Safety
/// `lo_io` and `hi_io` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_eng_range_narrow_int(
    strat: c_int,
    x: i64,
    lo_io: *mut i64,
    hi_io: *mut i64,
) {
    // SAFETY: `lo_io` and `hi_io` are valid.
    unsafe {
        let mut b = IntRangeBound {
            lo: *lo_io,
            hi: *hi_io,
        };
        b.apply(strat, x);
        *lo_io = b.lo;
        *hi_io = b.hi;
    }
}

/// Checks whether secondary dict-count clause is implied by primary (`dc_bind`).
///
/// # Safety
/// `d_val[..d_len]` and `o_val[..o_len]` must be readable.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eng_dc_implies(
    d_leaf: c_int,
    d_op: c_int,
    d_val: *const u8,
    d_len: u32,
    o_leaf: c_int,
    o_op: c_int,
    o_val: *const u8,
    o_len: u32,
) -> bool {
    // SAFETY: byte slices are valid.
    let (dv, ov) = unsafe {
        (
            opt_slice(d_val, d_len as usize),
            opt_slice(o_val, o_len as usize),
        )
    };
    dict_count_implies(d_leaf, d_op, dv, o_leaf, o_op, ov)
}
