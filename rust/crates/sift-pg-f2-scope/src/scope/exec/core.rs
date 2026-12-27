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
pub extern "C" fn sift_scope_quarter_of(month_id: i32) -> i32 {
    quarter_of_month(month_id)
}
pub extern "C" fn sift_scope_quarter_end(quarter_id: i32) -> i64 {
    quarter_end(quarter_id)
}
pub unsafe fn sift_f2_scope_dim_set_match(
    set: *const SiftScopeDimSetC,
    neg: bool,
    kind: u32,
    v: i64,
    inexact: *mut bool,
) -> bool {
    unsafe {
        if set.is_null() {
            return false;
        }
        let s = &*set;
        let vals = crate::guard::opt_slice(s.vals, s.n as usize);
        let spec = DimSetSpec {
            vals,
            has_null: s.has_null,
            missing: s.missing,
            empty: s.empty,
        };
        match dim_set_match(&spec, neg, kind == 1, v) {
            DimFilterMatch::Match => true,
            DimFilterMatch::NoMatch => false,
            DimFilterMatch::Inexact => {
                sift_pg_base::guard::write_opt(inexact, true);
                false
            }
        }
    }
}
pub unsafe extern "C" fn sift_rs_scope_bin_band_rows(bin_n: *const u64, nnull: u64, bm: u8) -> u64 {
    if bin_n.is_null() {
        return 0;
    }
    let b = unsafe { &*bin_n.cast::<[u64; 5]>() };
    bin_band_rows(b, nnull, bm)
}
pub unsafe extern "C" fn sift_rs_scope_sort_dedup_i64(vals: *mut i64, n: i32) -> i32 {
    if vals.is_null() || n <= 0 {
        return 0;
    }
    let sl = unsafe { slice::from_raw_parts_mut(vals, n as usize) };
    sort_dedup_i64(sl) as i32
}
pub unsafe extern "C" fn sift_rs_scope_subset_sorted(
    sub: *const i64,
    nsub: i32,
    sup: *const i64,
    nsup: i32,
) -> bool {
    let (a, b) = unsafe {
        (
            crate::guard::opt_slice(sub, nsub as usize),
            crate::guard::opt_slice(sup, nsup as usize),
        )
    };
    subset_sorted_i64(a, b)
}
pub unsafe extern "C" fn sift_rs_scope_intersect_keys(
    named: *const i64,
    nnamed: u32,
    got: *const i64,
    ngot: u32,
    out_keys: *mut i64,
    out_got_idx: *mut u32,
) -> u32 {
    unsafe {
        if named.is_null() || got.is_null() || out_keys.is_null() || nnamed == 0 || ngot == 0 {
            return 0;
        }
        let (sn, sg) = (
            slice::from_raw_parts(named, nnamed as usize),
            slice::from_raw_parts(got, ngot as usize),
        );
        let cap = (nnamed.min(ngot)) as usize;
        let mut keys_tmp = vec![0i64; cap];
        let mut idx_tmp = if out_got_idx.is_null() {
            None
        } else {
            Some(vec![0usize; cap])
        };
        let n = intersect_sorted_keys(sn, sg, &mut keys_tmp, idx_tmp.as_deref_mut());
        ptr::copy_nonoverlapping(keys_tmp.as_ptr(), out_keys, n);
        if let Some(ref iv) = idx_tmp {
            for (k, &v) in iv.iter().enumerate().take(n) {
                *out_got_idx.add(k) = v as u32;
            }
        }
        n as u32
    }
}
pub unsafe extern "C" fn sift_rs_scope_lc_dict_find(
    nstrings: u32,
    offs: *const u32,
    data: *const u8,
    needle: *const u8,
    needle_len: usize,
) -> i32 {
    unsafe {
        if offs.is_null() || nstrings == 0 {
            return -2;
        }
        let o = slice::from_raw_parts(offs, nstrings as usize + 1);
        let data_len = o[nstrings as usize] as usize;
        let (d, s) = (
            crate::guard::opt_slice(data, data_len),
            crate::guard::opt_slice(needle, needle_len),
        );
        lc_dict_find(o, d, s)
    }
}
pub extern "C" fn sift_rs_scope_lc_table_new(naggs: i32) -> *mut c_void {
    let tab = Box::new(ListCubeExecTable::new(naggs.max(1) as usize));
    Box::into_raw(tab).cast()
}
pub unsafe extern "C" fn sift_rs_scope_lc_table_drop(ptr: *mut c_void) {
    if !ptr.is_null() {
        drop(unsafe { Box::from_raw(ptr.cast::<ListCubeExecTable>()) });
    }
}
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
    unsafe {
        if ptr.is_null() || cells.is_null() || ncells == 0 {
            return;
        }
        let (tab, cs) = (
            &mut *ptr.cast::<ListCubeExecTable>(),
            slice::from_raw_parts(cells, ncells as usize),
        );
        let gs = if !group_strs.is_null() && ngroup_strs > 0 {
            slice::from_raw_parts(group_strs, usize::from(ngroup_strs))
        } else {
            &[]
        };
        let flts = if !filters.is_null() && nfilters > 0 {
            slice::from_raw_parts(filters, usize::from(nfilters))
        } else {
            &[]
        };
        let aggs = crate::guard::opt_slice(agg_descs, naggs as usize);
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
}
pub unsafe extern "C" fn sift_rs_scope_lc_table_view(
    ptr: *const c_void,
    keys_out: *mut *const LcGroupKeyC,
    aggs_out: *mut *const LcAggAccC,
) -> u32 {
    unsafe {
        if ptr.is_null() {
            return 0;
        }
        let tab = &*ptr.cast::<ListCubeExecTable>();
        if !keys_out.is_null() {
            *keys_out = tab.keys.as_ptr();
        }
        if !aggs_out.is_null() {
            *aggs_out = tab.aggs.as_ptr();
        }
        tab.keys.len() as u32
    }
}
pub unsafe extern "C" fn sift_rs_scope_topn_sort(rows: *mut TopRowC, n: i32, tie_desc: bool) {
    if rows.is_null() || n <= 1 {
        return;
    }
    let sl = unsafe { slice::from_raw_parts_mut(rows, n as usize) };
    topn_sort_rows(sl, tie_desc);
}
pub unsafe extern "C" fn sift_rs_scope_topn_merge(
    stream_ptrs: *const *const TopRowC,
    stream_lens: *const i32,
    nstreams: i32,
    limit: i32,
    tie_desc: bool,
    dedup: bool,
    out_rows: *mut TopRowC,
) -> i32 {
    unsafe {
        if stream_ptrs.is_null()
            || stream_lens.is_null()
            || out_rows.is_null()
            || nstreams <= 0
            || limit <= 0
        {
            return 0;
        }
        let (ptrs, lens) = (
            slice::from_raw_parts(stream_ptrs, nstreams as usize),
            slice::from_raw_parts(stream_lens, nstreams as usize),
        );
        let mut slices: Vec<&[TopRowC]> = Vec::with_capacity(nstreams as usize);
        for (&p, &l) in ptrs.iter().zip(lens.iter()) {
            if !p.is_null() && l > 0 {
                slices.push(slice::from_raw_parts(p, l as usize));
            }
        }
        let merged = topn_merge_kway(&slices, limit as usize, tie_desc, dedup);
        sift_pg_base::guard::write_slice(out_rows, merged.as_ref());
        merged.len() as i32
    }
}
