//! Live C-ABI FFI exports for `src/col/f2/agg/scope/{bin_band,dim_set,cover,keys,window,merge,run_list_cube,topn}.c`.

use core::ffi::c_void;
use core::{ptr, slice};

use sift_f2_agg::scope::exec::{
    LcAggAccC, LcAggDescC, LcCellC, LcFilterDescC, LcGroupKeyC, ListCubeExecTable, TopRowC,
    bin_band_rows, intersect_sorted_keys, lc_dict_find, quarter_end, quarter_of_month,
    sort_dedup_i64, subset_sorted_i64, topn_merge_kway, topn_sort_rows,
};
use sift_f2_agg::two_scope::{DimFilterMatch, DimSetSpec, dim_set_match};

/// C-ABI mirror of `SiftScopeDimSet` (`src/col/f2/agg/ffi.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeDimSetC {
    pub vals: *mut i64,
    pub n: i32,
    pub has_null: bool,
    pub missing: bool,
    pub empty: bool,
}

/// Direct live C-ABI export of `sift_scope_quarter_of` (`scope/window.c`).
pub extern "C" fn sift_scope_quarter_of(month_id: i32) -> i32 {
    quarter_of_month(month_id)
}

/// Direct live C-ABI export of `sift_scope_quarter_end` (`scope/window.c`).
pub extern "C" fn sift_scope_quarter_end(quarter_id: i32) -> i64 {
    quarter_end(quarter_id)
}

/// Direct live C-ABI export of `sift_f2_scope_dim_set_match` (`scope/dim_set.c`).
///
/// # Safety
/// `set` and `inexact` must be valid pointers; `set.vals` must be valid for `set.n` elements when `set.n > 0`.
pub unsafe fn sift_f2_scope_dim_set_match(
    set: *const SiftScopeDimSetC,
    neg: bool,
    kind: u32,
    v: i64,
    inexact: *mut bool,
) -> bool {
    if set.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `set` is a valid `SiftScopeDimSetC` pointer.
    let s = unsafe { &*set };
    // SAFETY: caller guarantees `s.vals` holds `s.n as usize` readable elements when non-null.
    let vals = unsafe { crate::guard::opt_slice(s.vals, s.n as usize) };
    let spec = DimSetSpec {
        vals,
        has_null: s.has_null,
        missing: s.missing,
        empty: s.empty,
    };
    // SIFT_SDIM_DICT == 1 in `col/f2/cube/record.h`.
    match dim_set_match(&spec, neg, kind == 1, v) {
        DimFilterMatch::Match => true,
        DimFilterMatch::NoMatch => false,
        DimFilterMatch::Inexact => {
            if !inexact.is_null() {
                // SAFETY: caller guarantees `inexact` is writable.
                unsafe {
                    *inexact = true;
                }
            }
            false
        }
    }
}

/// # Safety
/// `bin_n` must point to 5 `u64`s.
pub unsafe extern "C" fn sift_rs_scope_bin_band_rows(bin_n: *const u64, nnull: u64, bm: u8) -> u64 {
    if bin_n.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `bin_n` points to 5 `u64`s.
    let b = unsafe { &*bin_n.cast::<[u64; 5]>() };
    bin_band_rows(b, nnull, bm)
}

/// # Safety
/// `vals` must point to `n` writable `i64`s when `n > 0`.
pub unsafe extern "C" fn sift_rs_scope_sort_dedup_i64(vals: *mut i64, n: i32) -> i32 {
    if vals.is_null() || n <= 0 {
        return 0;
    }
    // SAFETY: caller guarantees `vals` holds `n` writable `i64`s.
    let sl = unsafe { slice::from_raw_parts_mut(vals, n as usize) };
    sort_dedup_i64(sl) as i32
}

/// # Safety
/// `sub` and `sup` must be valid for `nsub` and `nsup` elements respectively.
pub unsafe extern "C" fn sift_rs_scope_subset_sorted(
    sub: *const i64,
    nsub: i32,
    sup: *const i64,
    nsup: i32,
) -> bool {
    // SAFETY: caller guarantees `sub` holds `nsub as usize` readable elements when non-null.
    // SAFETY: caller guarantees `sup` holds `nsup as usize` readable elements when non-null.
    let (a, b) = unsafe {
        (
            crate::guard::opt_slice(sub, nsub as usize),
            crate::guard::opt_slice(sup, nsup as usize),
        )
    };
    subset_sorted_i64(a, b)
}

/// # Safety
/// `named` (length `nnamed`), `got` (length `ngot`), `out_keys` (length >= `min(nnamed, ngot)`),
/// and optional `out_got_idx` (length >= `min(nnamed, ngot)`) must be valid.
pub unsafe extern "C" fn sift_rs_scope_intersect_keys(
    named: *const i64,
    nnamed: u32,
    got: *const i64,
    ngot: u32,
    out_keys: *mut i64,
    out_got_idx: *mut u32,
) -> u32 {
    if named.is_null() || got.is_null() || out_keys.is_null() || nnamed == 0 || ngot == 0 {
        return 0;
    }
    // SAFETY: caller guarantees valid slices.
    let (sn, sg) = unsafe {
        (
            slice::from_raw_parts(named, nnamed as usize),
            slice::from_raw_parts(got, ngot as usize),
        )
    };
    let cap = (nnamed.min(ngot)) as usize;
    let mut keys_tmp = vec![0i64; cap];
    let mut idx_tmp = if out_got_idx.is_null() {
        None
    } else {
        Some(vec![0usize; cap])
    };
    let n = intersect_sorted_keys(sn, sg, &mut keys_tmp, idx_tmp.as_deref_mut());
    // SAFETY: `out_keys` has capacity `>= cap >= n`.
    unsafe {
        ptr::copy_nonoverlapping(keys_tmp.as_ptr(), out_keys, n);
    }
    if let Some(ref iv) = idx_tmp {
        for (k, &v) in iv.iter().enumerate().take(n) {
            // SAFETY: `out_got_idx` has capacity `>= cap >= n`.
            unsafe {
                *out_got_idx.add(k) = v as u32;
            }
        }
    }
    n as u32
}

// ---- List-Cube FFI (`scope/run_list_cube.c`) ----

/// # Safety
/// `offs` (length `nstrings + 1`), `data` (length `offs[nstrings]`), and `needle` (length `needle_len`) must be valid.
pub unsafe extern "C" fn sift_rs_scope_lc_dict_find(
    nstrings: u32,
    offs: *const u32,
    data: *const u8,
    needle: *const u8,
    needle_len: usize,
) -> i32 {
    if offs.is_null() || nstrings == 0 {
        return -2;
    }
    // SAFETY: `offs` has `nstrings + 1` entries.
    let o = unsafe { slice::from_raw_parts(offs, nstrings as usize + 1) };
    let data_len = o[nstrings as usize] as usize;
    // SAFETY: caller guarantees `data` holds `data_len` readable elements when non-null.
    // SAFETY: caller guarantees `needle` holds `needle_len` readable elements when non-null.
    let (d, s) = unsafe {
        (
            crate::guard::opt_slice(data, data_len),
            crate::guard::opt_slice(needle, needle_len),
        )
    };
    lc_dict_find(o, d, s)
}

pub extern "C" fn sift_rs_scope_lc_table_new(naggs: i32) -> *mut c_void {
    let tab = Box::new(ListCubeExecTable::new(naggs.max(1) as usize));
    Box::into_raw(tab).cast()
}

/// # Safety
/// `ptr` must be null or returned by `sift_rs_scope_lc_table_new`.
pub unsafe extern "C" fn sift_rs_scope_lc_table_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        // SAFETY: `ptr` came from `Box::into_raw`.
        drop(unsafe { Box::from_raw(ptr.cast::<ListCubeExecTable>()) });
    }
}

/// # Safety
/// All pointers must be valid for their declared lengths.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_scope_lc_table_fold(
    ptr: *mut c_void,
    scope_key: i64,
    cells: *const LcCellC,
    ncells: u32,
    lc_group_idx: u8,
    ranged: bool,
    first_month: i32,
    last_month: i32,
    by_key: bool,
    by_month: bool,
    grain: u32,
    group_strs: *const u8,
    ngroup_strs: u8,
    filters: *const LcFilterDescC,
    nfilters: u8,
    agg_descs: *const LcAggDescC,
    naggs: i32,
) {
    if ptr.is_null() || cells.is_null() || ncells == 0 {
        return;
    }
    // SAFETY: `ptr` is a valid `ListCubeExecTable`.
    // SAFETY: `cells` holds `ncells` valid `LcCellC`s.
    let (tab, cs) = unsafe {
        (
            &mut *ptr.cast::<ListCubeExecTable>(),
            slice::from_raw_parts(cells, ncells as usize),
        )
    };
    let gs = if !group_strs.is_null() && ngroup_strs > 0 {
        // SAFETY: `group_strs` holds `ngroup_strs` entries.
        unsafe { slice::from_raw_parts(group_strs, usize::from(ngroup_strs)) }
    } else {
        &[]
    };
    let flts = if !filters.is_null() && nfilters > 0 {
        // SAFETY: `filters` holds `nfilters` entries.
        unsafe { slice::from_raw_parts(filters, usize::from(nfilters)) }
    } else {
        &[]
    };
    // SAFETY: caller guarantees `agg_descs` holds `naggs as usize` readable elements when non-null.
    let aggs = unsafe { crate::guard::opt_slice(agg_descs, naggs as usize) };
    tab.fold_cells(
        scope_key,
        cs,
        lc_group_idx,
        ranged,
        first_month,
        last_month,
        by_key,
        by_month,
        grain,
        gs,
        flts,
        aggs,
    );
}

/// # Safety
/// `ptr`, `keys_out`, and `aggs_out` must be valid pointers.
pub unsafe extern "C" fn sift_rs_scope_lc_table_view(
    ptr: *const c_void,
    keys_out: *mut *const LcGroupKeyC,
    aggs_out: *mut *const LcAggAccC,
) -> u32 {
    if ptr.is_null() {
        return 0;
    }
    // SAFETY: `ptr` is a valid `ListCubeExecTable`.
    let tab = unsafe { &*ptr.cast::<ListCubeExecTable>() };
    if !keys_out.is_null() {
        // SAFETY: `keys_out` is writable.
        unsafe {
            *keys_out = tab.keys.as_ptr();
        }
    }
    if !aggs_out.is_null() {
        // SAFETY: `aggs_out` is writable.
        unsafe {
            *aggs_out = tab.aggs.as_ptr();
        }
    }
    tab.keys.len() as u32
}

// ---- Top-N Sort & K-Way Merge FFI (`scope/topn.c`) ----

/// # Safety
/// `rows` must hold `n` writable `TopRowC` entries when `n > 0`.
pub unsafe extern "C" fn sift_rs_scope_topn_sort(rows: *mut TopRowC, n: i32, tie_desc: bool) {
    if rows.is_null() || n <= 1 {
        return;
    }
    // SAFETY: caller guarantees `rows` holds `n` writable `TopRowC` entries.
    let sl = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
    topn_sort_rows(sl, tie_desc);
}

/// K-way merges `nstreams` pre-sorted `TopRowC` arrays into `out_rows[0..limit]`.
///
/// # Safety
/// `stream_ptrs` and `stream_lens` must hold `nstreams` entries; `out_rows` must hold `limit` writable entries.
pub unsafe extern "C" fn sift_rs_scope_topn_merge(
    stream_ptrs: *const *const TopRowC,
    stream_lens: *const i32,
    nstreams: i32,
    limit: i32,
    tie_desc: bool,
    dedup: bool,
    out_rows: *mut TopRowC,
) -> i32 {
    if stream_ptrs.is_null()
        || stream_lens.is_null()
        || out_rows.is_null()
        || nstreams <= 0
        || limit <= 0
    {
        return 0;
    }
    // SAFETY: caller guarantees `stream_ptrs` and `stream_lens` hold `nstreams` entries.
    // SAFETY: caller guarantees `stream_lens` holds `nstreams` entries.
    let (ptrs, lens) = unsafe {
        (
            slice::from_raw_parts(stream_ptrs, nstreams as usize),
            slice::from_raw_parts(stream_lens, nstreams as usize),
        )
    };
    let mut slices: Vec<&[TopRowC]> = Vec::with_capacity(nstreams as usize);
    for (&p, &l) in ptrs.iter().zip(lens.iter()) {
        if !p.is_null() && l > 0 {
            // SAFETY: caller guarantees each stream pointer holds `l` valid `TopRowC` entries.
            slices.push(unsafe { slice::from_raw_parts(p, l as usize) });
        }
    }
    let merged = topn_merge_kway(&slices, limit as usize, tie_desc, dedup);
    // SAFETY: `out_rows` has capacity `limit >= merged.len()`.
    unsafe {
        sift_pg_base::guard::write_slice(out_rows, merged.as_ref());
    }
    merged.len() as i32
}
