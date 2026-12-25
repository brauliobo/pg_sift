//! Thin FFI shims bridging `dims.c`, `ent.c`, and `slot.c` algorithms to
//! `#![forbid(unsafe_code)]` `sift-f2-scope-store::{dims_decode, ent_slot_alg}`.

use core::ffi::c_void;
use core::slice;

use sift_f2_scope_store::dims_decode::{
    decode_arr_flags_coded, decode_dict_dim_coded_rows, decode_int_dim_rows,
    decode_key_exists_rows, match_flag_bits, slab_arr_flags_tags_exact, slab_dict_tags_exact,
    zones_key_exists_selective,
};
use sift_f2_scope_store::ent_slot_alg::{
    LeafShapeAcc, TailRow, ZoneStep, bisect_slot_range, dedup_nonnull_i64,
    extract_replaced_granule_rows, mark_dead_flags, match_single_day_measures,
    rewrite_overflow_nulls, select_tail_ring_topk, u16_in_sorted,
};
use sift_f2_scope_store::over_exec::scale_time;

use super::list_lineage_ffi::opt_some_slice;
use super::map_cells::CSiftStrCell;
use super::scope_state_ffi::opt_slice;
use crate::f2a_cube_ffi::abi::SiftScopeTailC;

/// Decodes integer dimension values for full or `at`-selected rows (`decode_int_dim`).
///
/// # Safety
/// `vals`, `nulls` must span `nr`; `at` (if non-null) and `out` must span `nsel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_decode_int_dim(
    vals: *const i64,
    nulls: *const bool,
    nr: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: caller provides valid slices for `nr` and `nsel`.
    unsafe {
        decode_int_dim_rows(
            opt_slice(vals, nr as usize),
            opt_slice(nulls, nr as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}

/// Decodes dictionary-coded dimension rows using `cmap` (`decode_dict_dim`).
///
/// # Safety
/// `codes`/`nulls` span `nr`; `cmap` spans `ndict`; `at` (if non-null) and `out` span `nsel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_decode_dict_coded(
    codes: *const u32,
    nulls: *const bool,
    nr: u32,
    cmap: *const i64,
    ndict: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: caller provides valid slices.
    unsafe {
        decode_dict_dim_coded_rows(
            opt_slice(codes, nr as usize),
            opt_slice(nulls, nr as usize),
            opt_slice(cmap, ndict as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}

/// Decodes key-exists dimension rows (`decode_key_exists_dim`).
///
/// # Safety
/// `kp` and optional `pnl` span `nr`; `at` (if non-null) and `out` span `nsel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_decode_key_exists(
    kp: *const bool,
    pnl: *const bool,
    nr: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: caller provides valid slices.
    unsafe {
        decode_key_exists_rows(
            opt_slice(kp, nr as usize),
            opt_some_slice(pnl, nr as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}

/// Matches a string against up to 3 flag strings (`match_flag_bits`).
///
/// # Safety
/// Non-null pointers must be valid for their respective lengths.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_match_flag_bits(
    s: *const u8,
    len: u32,
    fstr: *const *const u8,
    flen: *const u32,
    nf: u8,
) -> u8 {
    // SAFETY: caller passes valid flag arrays of length `nf <= 3`.
    unsafe {
        let target = opt_slice(s, len as usize);
        let nf_u = usize::from(nf).min(3);
        let mut flags: [Option<&[u8]>; 3] = [None; 3];
        for (b, slot) in flags.iter_mut().take(nf_u).enumerate() {
            let p = *fstr.add(b);
            if !p.is_null() {
                *slot = Some(opt_slice(p, *flen.add(b) as usize));
            }
        }
        match_flag_bits(target, &flags[..nf_u])
    }
}

/// Decodes `ARR_FLAGS` dimension rows from coded elements (`decode_arr_flags_dim`).
///
/// # Safety
/// All non-null pointers must span their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_decode_arr_flags_coded(
    eoff: *const u32,
    nr: u32,
    codes: *const u32,
    cnull: *const bool,
    ne: u32,
    fbit: *const u8,
    ndict: u32,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: caller provides valid slices.
    unsafe {
        decode_arr_flags_coded(
            slice::from_raw_parts(eoff, (nr as usize) + 1),
            opt_slice(codes, ne as usize),
            opt_slice(cnull, ne as usize),
            opt_slice(fbit, ndict as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}

/// Decodes `ARR_FLAGS` dimension rows from raw `SiftStrCell` elements (`decode_arr_flags_dim`).
///
/// # Safety
/// All non-null pointers must span their declared lengths.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_decode_arr_flags_cells(
    eoff: *const u32,
    nr: u32,
    cells: *const CSiftStrCell,
    ne: u32,
    fstr: *const *const u8,
    flen: *const u32,
    nf: u8,
    at: *const u16,
    nsel: u32,
    out: *mut i64,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: caller provides valid slices.
    unsafe {
        let eo = slice::from_raw_parts(eoff, (nr as usize) + 1);
        let cs = opt_slice(cells, ne as usize);
        let nf_u = usize::from(nf).min(3);
        let mut flags: [Option<&[u8]>; 3] = [None; 3];
        for (b, slot) in flags.iter_mut().take(nf_u).enumerate() {
            let p = *fstr.add(b);
            if !p.is_null() {
                *slot = Some(opt_slice(p, *flen.add(b) as usize));
            }
        }
        let sel = opt_some_slice(at, nsel as usize);
        let dst = slice::from_raw_parts_mut(out, nsel as usize);
        for (i, d) in dst.iter_mut().enumerate() {
            let row = sel.map_or(i, |a| usize::from(a[i]));
            let mut m = 0u8;
            for c in &cs[eo[row] as usize..eo[row + 1] as usize] {
                if !c.isnull {
                    m |= match_flag_bits(opt_slice(c.p, c.len as usize), &flags[..nf_u]);
                }
            }
            *d = i64::from(m);
        }
    }
}

/// Checks `DICT` slab tag exactness (`dim_slab_exact`).
///
/// # Safety
/// `tags` must span `nrows` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dim_slab_dict_exact(tags: *const u8, nrows: u32) -> bool {
    // SAFETY: `tags` spans `nrows`.
    slab_dict_tags_exact(unsafe { opt_slice(tags, nrows as usize) })
}

/// Checks `ARR_FLAGS` slab parent and element tag exactness (`dim_slab_exact`).
///
/// # Safety
/// `estart` spans `nrows + 1`; optional `ptags` spans `nrows`; optional `etags` spans `estart[nrows]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dim_slab_arr_exact(
    nrows: u32,
    estart: *const u32,
    ptags: *const u8,
    etags: *const u8,
) -> bool {
    if nrows == 0 {
        return true;
    }
    // SAFETY: slices valid for their declared ranges.
    unsafe {
        let es = slice::from_raw_parts(estart, (nrows as usize) + 1);
        let ne = es[nrows as usize] as usize;
        slab_arr_flags_tags_exact(
            nrows as usize,
            es,
            opt_some_slice(ptags, nrows as usize),
            opt_some_slice(etags, ne),
        )
    }
}

/// Checks key-exists selectivity across granule zones (`sift_f2s_dim_key_exists_selective`).
///
/// # Safety
/// `nrows` and `zflags` must span `n`.
pub(crate) unsafe fn sift_rs_f2b_dim_kex_selective(
    nrows: *const u16,
    zflags: *const u32,
    n: u32,
) -> bool {
    // SAFETY: `nrows` and `zflags` span `n`.
    unsafe {
        zones_key_exists_selective(opt_slice(nrows, n as usize), opt_slice(zflags, n as usize))
    }
}

/// Top-K newest-row selector for `src_tail_ring` (`ent.c`).
///
/// # Safety
/// `vals` and `nulls` span `nrows`; `out` spans at least `max`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_tail_ring_topk(
    vals: *const i64,
    nulls: *const u8,
    nrows: u32,
    max: u32,
    out: *mut SiftScopeTailC,
) -> u32 {
    if nrows == 0 || max == 0 {
        return 0;
    }
    // SAFETY: `vals`/`nulls` span `nrows`, `out` spans `max`.
    let (vs, nls) = unsafe {
        (
            opt_slice(vals, nrows as usize),
            opt_slice(nulls, nrows as usize),
        )
    };
    let cap = (nrows as usize).min(max as usize);
    let mut tmp = vec![TailRow::default(); cap];
    let n = select_tail_ring_topk(vs, nls, max as usize, &mut tmp);
    // SAFETY: `out` has room for at least `n <= cap <= max`.
    let dst = unsafe { slice::from_raw_parts_mut(out, n) };
    for (d, s) in dst.iter_mut().zip(tmp.iter().take(n)) {
        d.time = s.time;
        d.row_ord = s.row;
        d.pad0 = 0;
    }
    n as u32
}

/// Filters non-null members, sorts ascending, and deduplicates (`src_runs` in `ent.c`).
///
/// # Safety
/// `vals`/`nulls` span `n`; `out` spans at least `n`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_dedup_nonnull_i64(
    vals: *const i64,
    nulls: *const u8,
    n: u32,
    out: *mut i64,
) -> u32 {
    if n == 0 {
        return 0;
    }
    // SAFETY: `vals`/`nulls` span `n`; `out` spans `n`.
    let uniq =
        unsafe { dedup_nonnull_i64(opt_slice(vals, n as usize), opt_slice(nulls, n as usize)) };
    if !uniq.is_empty() {
        // SAFETY: `uniq.len() <= n`.
        unsafe { slice::from_raw_parts_mut(out, uniq.len()).copy_from_slice(&uniq) };
    }
    uniq.len() as u32
}

/// Scales `n` timestamps in place by `unit` (`scaled_ints` in `ent.c`).
///
/// # Safety
/// `vals` must span `n` writable `i64`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_scale_i64_inplace(vals: *mut i64, n: u32, unit: i64) {
    if unit == 1 || n == 0 || vals.is_null() {
        return;
    }
    // SAFETY: `vals` spans `n`.
    for v in unsafe { slice::from_raw_parts_mut(vals, n as usize) } {
        *v = scale_time(*v, unit);
    }
}

/// Binary-searches sorted `u16` row array (`sift_f2s_has_row` in `ent.c`).
///
/// # Safety
/// `rows` must span `n` when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_has_u16_row(rows: *const u16, n: u32, row: u32) -> bool {
    // SAFETY: `rows` spans `n`.
    u16_in_sorted(unsafe { opt_slice(rows, n as usize) }, row)
}

/// Marks dead-row flags from sorted ordinals (`decode_flag_dead` in `ent.c`).
///
/// # Safety
/// `ords` spans `nd`; `flags` spans `nrows`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_mark_dead_flags(
    ords: *const u16,
    nd: u32,
    flags: *mut u8,
    nrows: u32,
) {
    if nrows == 0 {
        return;
    }
    // SAFETY: slices valid for declared counts.
    unsafe {
        mark_dead_flags(
            opt_slice(ords, nd as usize),
            slice::from_raw_parts_mut(flags, nrows as usize),
        );
    }
}

/// Rewrites overflow-chunk measure nulls (`decode_sel` in `ent.c`).
///
/// # Safety
/// `orig_null`/`out` span `nsel`; `tags` spans `nrows`; optional `at` spans `nsel`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_rewrite_overflow_nulls(
    orig_null: *const u8,
    tags: *const u8,
    nrows: u32,
    at: *const u16,
    nsel: u32,
    out: *mut u8,
) {
    if nsel == 0 {
        return;
    }
    // SAFETY: slices valid for declared counts.
    unsafe {
        rewrite_overflow_nulls(
            opt_slice(orig_null, nsel as usize),
            opt_slice(tags, nrows as usize),
            opt_some_slice(at, nsel as usize),
            slice::from_raw_parts_mut(out, nsel as usize),
        );
    }
}

/// Exact C ABI descriptor for one `LeafShapeAcc` update (`include_zone` / `sift_f2s_leaf_shape`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CLeafShapeAcc {
    pub nrows: u64,
    pub nnull: u64,
    pub nzones: u64,
    pub nrise: u64,
    pub min: i64,
    pub max: i64,
    pub prev: i64,
    pub has_range: bool,
    pub started: bool,
    pub present: bool,
    pub absent: bool,
    pub pad: u32,
}

/// Folds one granule zone into `acc` (`include_zone` / `sift_f2s_leaf_shape`).
///
/// # Safety
/// `acc` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_leaf_shape_step(
    acc: *mut CLeafShapeAcc,
    nrows: u32,
    nnull: u32,
    zflags: u32,
    zmin: i64,
    zmax: i64,
) {
    // SAFETY: `acc` is valid.
    let a = unsafe { &mut *acc };
    let mut cur = LeafShapeAcc {
        nrows: a.nrows,
        nnull: a.nnull,
        nzones: a.nzones,
        nrise: a.nrise,
        min: a.min,
        max: a.max,
        prev: a.prev,
        has_range: a.has_range,
        started: a.started,
        present: a.present,
        absent: a.absent,
    };
    cur.include(ZoneStep {
        nrows,
        nnull,
        flags: zflags,
        min: zmin,
        max: zmax,
    });
    a.nrows = cur.nrows;
    a.nnull = cur.nnull;
    a.nzones = cur.nzones;
    a.nrise = cur.nrise;
    a.min = cur.min;
    a.max = cur.max;
    a.prev = cur.prev;
    a.has_range = cur.has_range;
    a.started = cur.started;
    a.present = cur.present;
    a.absent = cur.absent;
}

/// Binary-searches `SiftF2ScopeSlot` array by `base` (`sift_f2s_slot_of` in `slot.c`).
///
/// # Safety
/// `slots_base` must point to `n` elements of stride `slot_stride`; optional `slot_order` spans `n`.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f2b_slot_bisect(
    slots_base: *const u8,
    slot_stride: usize,
    base_off: usize,
    ng_off: usize,
    phys_first_off: usize,
    slot_order: *const i32,
    n: u32,
    gidx: u32,
    slot_idx_out: *mut u32,
    phys_g_out: *mut u32,
) -> bool {
    if n == 0 || slots_base.is_null() {
        return false;
    }
    let ord = if slot_order.is_null() {
        None
    } else {
        // SAFETY: `slot_order` spans `n`.
        Some(unsafe { slice::from_raw_parts(slot_order, n as usize) })
    };
    let found = bisect_slot_range(n as usize, gidx, |mid| {
        let idx = ord.map_or(mid, |o| o[mid] as usize);
        // SAFETY: `idx` is a valid slot index and field offsets come from C `offsetof`.
        unsafe {
            let p = slots_base.add(idx * slot_stride);
            let base = p.add(base_off).cast::<u32>().read();
            let ng = p.add(ng_off).cast::<u32>().read();
            let pf = p.add(phys_first_off).cast::<u32>().read();
            (idx, base, ng, pf)
        }
    });
    match found {
        Some((idx, pg)) => {
            // SAFETY: outputs are valid.
            unsafe {
                *slot_idx_out = idx as u32;
                *phys_g_out = pg;
            }
            true
        }
        None => false,
    }
}

/// Extracts replaced row ordinals for granule `g` (`granule_excl_mode` in `slot.c`).
///
/// # Safety
/// `replaced` spans `nreplaced`; `out` spans `cap`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_extract_replaced_rows(
    replaced: *const u64,
    nreplaced: u32,
    g: u32,
    out: *mut u16,
    cap: u32,
) -> u32 {
    // SAFETY: slices valid for declared lengths.
    unsafe {
        extract_replaced_granule_rows(
            opt_slice(replaced, nreplaced as usize),
            g,
            slice::from_raw_parts_mut(out, cap as usize),
        ) as u32
    }
}

/// Exact C ABI mirror of `SiftByteRange` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftByteRange {
    pub off: u64,
    pub len: u32,
    pub dst_off: u32,
}

/// Matches scope measure leaves to a 0-dim preagg cube (`sift_f2s_preagg_single_day` in `slot.c`).
///
/// # Safety
/// `scope_phys`/`out_idx` span `nmeas`; `cube_leaves` spans `ncube_meas`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_match_single_day_meas(
    scope_phys: *const i32,
    nmeas: u32,
    cube_leaves: *const u16,
    ncube_meas: u32,
    out_idx: *mut i32,
) -> bool {
    // SAFETY: slices valid for declared counts.
    unsafe {
        match_single_day_measures(
            opt_slice(scope_phys, nmeas as usize),
            opt_slice(cube_leaves, ncube_meas as usize),
            slice::from_raw_parts_mut(out_idx, nmeas as usize),
        )
    }
}

/// Unused-void sentinel helper to keep `c_void` clean if extended.
#[inline]
pub(crate) fn _void_ptr_is_null(p: *const c_void) -> bool {
    p.is_null()
}
