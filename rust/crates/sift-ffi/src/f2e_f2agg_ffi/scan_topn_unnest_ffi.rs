//! Thin C-ABI FFI shims for `proj/sort_plan.c` and
//! `unnest/{pg_dict_spine,pg_dict_map,pg_where}.c`, backed by `#![forbid(unsafe_code)]`
//! `sift_f2_agg::{scan::scan_plan, unnest::dict_pair}`.

use core::ffi::c_void;
use core::ptr;

use sift_f2_agg::scan::scan_plan::{
    sort_plan_path_costs, sort_plan_residual_read_rows, sort_plan_store_att,
};
use sift_f2_agg::unnest::dict_pair::{
    DictPairSlot, SVEC_BOOL, SVEC_I32, UDM_PAIR_HT_CAP, compute_dict_map_needs,
    compute_dict_use_budget, dict_pair_finish_batch, dict_pair_lookup_batch,
    gather_1key_dim_matches, gather_u32_indexed,
};

use crate::guard::{opt_slice, opt_slice_mut};

// ---- proj/sort_plan.c ----

/// # Safety
/// `read_rows_out` must be writable when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_sort_plan_residual_rows(
    limit: i32,
    rel_rows: f64,
    has_residual: bool,
    residual_sel: f64,
    sel_min: f64,
    max_rows: f64,
    read_rows_out: *mut f64,
) -> bool {
    let (rr, ok) = sort_plan_residual_read_rows(
        limit,
        rel_rows,
        has_residual,
        residual_sel,
        sel_min,
        max_rows,
    );
    if !read_rows_out.is_null() {
        // SAFETY: `read_rows_out` is non-null and writable.
        unsafe { *read_rows_out = rr };
    }
    ok
}

/// # Safety
/// `startup_out` and `total_out` must be writable when non-null.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_sort_plan_path_costs(
    is_table: bool,
    is_ios: bool,
    base_rows: f64,
    read_rows: f64,
    cpu_operator_cost: f64,
    cpu_tuple_cost: f64,
    table_fetch_cost_per_row: f64,
    index_fetched_pages: f64,
    allvisfrac: f64,
    spc_random: f64,
    startup_out: *mut f64,
    total_out: *mut f64,
) {
    let (sc, tc) = sort_plan_path_costs(
        is_table,
        is_ios,
        base_rows,
        read_rows,
        cpu_operator_cost,
        cpu_tuple_cost,
        table_fetch_cost_per_row,
        index_fetched_pages,
        allvisfrac,
        spc_random,
    );
    // SAFETY: writes non-null out pointers.
    unsafe {
        if !startup_out.is_null() {
            *startup_out = sc;
        }
        if !total_out.is_null() {
            *total_out = tc;
        }
    }
}

/// # Safety
/// `indexkeys` covers `ncolumns` entries when non-null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_sort_plan_store_att(
    is_table: bool,
    store_natts: i32,
    indexkeys: *const i32,
    ncolumns: i32,
    attno: i16,
) -> i32 {
    // SAFETY: `indexkeys` covers `ncolumns` entries.
    let keys = unsafe { opt_slice(indexkeys, ncolumns.max(0) as usize) };
    sort_plan_store_att(is_table, store_natts, keys, attno)
}

// ---- unnest/pg_dict_spine.c ----

/// C-ABI mirror of `UnDictPairSlot` (`src/col/f2/agg/unnest/dict_int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CUnDictPairSlot {
    pub attr_val: u64,
    pub dict_code: u32,
    pub dim_row: u32,
    pub multi: u8,
    pub used: u8,
}

fn pair_ht_from_c(ht_c: &[CUnDictPairSlot]) -> Vec<DictPairSlot> {
    ht_c.iter()
        .map(|e| DictPairSlot {
            attr_val: e.attr_val,
            dict_code: e.dict_code,
            dim_row: e.dim_row,
            multi: e.multi,
            used: e.used,
        })
        .collect()
}

fn pair_ht_to_c(ht_c: &mut [CUnDictPairSlot], ht_rs: &[DictPairSlot]) {
    for (dst, src) in ht_c.iter_mut().zip(ht_rs.iter()) {
        dst.attr_val = src.attr_val;
        dst.dict_code = src.dict_code;
        dst.dim_row = src.dim_row;
        dst.multi = src.multi;
        dst.used = src.used;
    }
}

unsafe fn unpack_attr_i64(attr_type: u32, attr_data: *const c_void, alen: usize) -> Vec<i64> {
    if attr_data.is_null() || alen == 0 {
        return vec![0i64; alen];
    }
    match attr_type {
        // SAFETY: caller guarantees `attr_data` holds `alen` elements of `attr_type`.
        SVEC_I32 => unsafe { opt_slice(attr_data.cast::<i32>(), alen) }
            .iter()
            .map(|&v| i64::from(v))
            .collect(),
        // SAFETY: caller guarantees `attr_data` holds `alen` elements of `attr_type`.
        SVEC_BOOL => unsafe { opt_slice(attr_data.cast::<u8>(), alen) }
            .iter()
            .map(|&v| i64::from(v))
            .collect(),
        // SAFETY: caller guarantees `attr_data` holds `alen` elements of `attr_type`.
        _ => unsafe { opt_slice(attr_data.cast::<i64>(), alen) }.to_vec(),
    }
}

/// # Safety
/// All array pointers must match their declared lengths and `pair_ht` must cover `UDM_PAIR_HT_CAP`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_dict_pair_lookup(
    pidx: *const u32,
    codes_out: *const u32,
    m: u32,
    dict_n: u32,
    has_kexpr: bool,
    kexpr_valid: *const u64,
    attr_type: u32,
    attr_all_valid: bool,
    attr_valid: *const u64,
    attr_data: *const c_void,
    attr_len: u32,
    pair_ht: *mut CUnDictPairSlot,
    pair_used: *mut u32,
    match_out: *mut u32,
    uniq_attr: *mut i64,
    uniq_code: *mut u32,
    uniq_slot: *mut u32,
    miss_row: *mut u16,
    miss_uid: *mut u16,
    nuniq_out: *mut u32,
    nmiss_out: *mut u32,
) -> bool {
    let mut has_multi = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        if pair_ht.is_null() || pair_used.is_null() {
            return Ok(());
        }
        let mu = m as usize;
        let alen = attr_len as usize;
        let kwords = (dict_n as usize + 1).div_ceil(64) + 1;
        // SAFETY: caller guarantees valid slices matching `m`, `attr_len`, `dict_n`, and `UDM_PAIR_HT_CAP`.
        let (p_sl, c_sl, kv_sl, av_sl, ht_c, m_out, ua, uc, us, mr, mu_sl) = unsafe {
            (
                opt_slice(pidx, mu),
                opt_slice(codes_out, mu),
                opt_slice(kexpr_valid, if has_kexpr { kwords } else { 0 }),
                opt_slice(
                    attr_valid,
                    if attr_all_valid { 0 } else { alen.div_ceil(64) },
                ),
                opt_slice_mut(pair_ht, UDM_PAIR_HT_CAP),
                opt_slice_mut(match_out, mu),
                opt_slice_mut(uniq_attr, mu),
                opt_slice_mut(uniq_code, mu),
                opt_slice_mut(uniq_slot, mu),
                opt_slice_mut(miss_row, mu),
                opt_slice_mut(miss_uid, mu),
            )
        };
        // SAFETY: `attr_data` holds `alen` values of `attr_type`.
        let attr_vals = unsafe { unpack_attr_i64(attr_type, attr_data, alen) };
        let mut ht_rs = pair_ht_from_c(ht_c);
        // SAFETY: `pair_used` is non-null.
        let mut pu = unsafe { *pair_used };
        let res = dict_pair_lookup_batch(
            p_sl,
            c_sl,
            mu,
            dict_n,
            has_kexpr,
            kv_sl,
            attr_all_valid,
            av_sl,
            &attr_vals,
            &mut ht_rs,
            &mut pu,
            m_out,
            ua,
            uc,
            us,
            mr,
            mu_sl,
        );
        pair_ht_to_c(ht_c, &ht_rs);
        // SAFETY: writes non-null out pointers.
        unsafe {
            *pair_used = pu;
            if !nuniq_out.is_null() {
                *nuniq_out = res.nuniq;
            }
            if !nmiss_out.is_null() {
                *nmiss_out = res.nmiss;
            }
        }
        has_multi = res.has_multi;
        Ok(())
    });
    has_multi
}

/// # Safety
/// All array pointers must match their declared lengths and `pair_ht` must cover `UDM_PAIR_HT_CAP`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_dict_pair_finish(
    mmatch: *const u32,
    nuniq: u32,
    unique_keys: bool,
    dim_next: *const u32,
    dim_nrows: u32,
    uniq_slot: *const u32,
    miss_row: *const u16,
    miss_uid: *const u16,
    nmiss: u32,
    pair_ht: *mut CUnDictPairSlot,
    match_out: *mut u32,
    m: u32,
) -> bool {
    let mut has_multi = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nu = nuniq as usize;
        let nm = nmiss as usize;
        let mu = m as usize;
        // SAFETY: caller guarantees valid slices.
        let (mm, dn, us, mr, muid, ht_c, mout) = unsafe {
            (
                opt_slice(mmatch, nu),
                opt_slice(dim_next, if unique_keys { 0 } else { dim_nrows as usize }),
                opt_slice(uniq_slot, nu),
                opt_slice(miss_row, nm),
                opt_slice(miss_uid, nm),
                opt_slice_mut(pair_ht, UDM_PAIR_HT_CAP),
                opt_slice_mut(match_out, mu),
            )
        };
        let mut ht_rs = pair_ht_from_c(ht_c);
        has_multi = dict_pair_finish_batch(mm, unique_keys, dn, us, mr, muid, &mut ht_rs, mout);
        pair_ht_to_c(ht_c, &ht_rs);
        Ok(())
    });
    has_multi
}

/// # Safety
/// `src` covers `src_len`; `pidx` and `dst` cover `m`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_gather_u32(
    src: *const u32,
    src_len: u32,
    pidx: *const u32,
    m: u32,
    dst: *mut u32,
) {
    // SAFETY: caller guarantees valid slices.
    unsafe {
        gather_u32_indexed(
            opt_slice(src, src_len as usize),
            opt_slice(pidx, m as usize),
            opt_slice_mut(dst, m as usize),
        );
    }
}

/// # Safety
/// `dim_row` and `dim_multi` cover `dict_cap`; `codes_out` and `match_out` cover `m`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_gather_1key(
    dim_row: *const u32,
    dim_multi: *const u8,
    dict_cap: u32,
    codes_out: *const u32,
    m: u32,
    match_out: *mut u32,
) -> bool {
    let dc = dict_cap as usize;
    let mu = m as usize;
    // SAFETY: caller guarantees valid slices.
    unsafe {
        gather_1key_dim_matches(
            opt_slice(dim_row, dc),
            opt_slice(dim_multi, dc),
            opt_slice(codes_out, mu),
            opt_slice_mut(match_out, mu),
        )
    }
}

// ---- unnest/pg_dict_map.c & pg_where.c ----

/// # Safety
/// All non-null slices must cover their declared counts.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_dict_map_needs(
    ncols: i32,
    eused0: bool,
    force_all_fact: bool,
    has_rslot_elem_use: bool,
    nan_refused: *const bool,
    direct_slots: *const i32,
    ndirect: i32,
    non_dict_dim_fslots: *const i32,
    nfslots: i32,
    on_dim_rslots: *const i32,
    non_rslots: i32,
    all_rslots: *const i32,
    nall_rslots: i32,
    fact_need_out: *mut bool,
) -> bool {
    let mut need_e0 = false;
    let _ = crate::ffi_guard!(ptr::null_mut(), {
        let nc = ncols.max(0) as usize;
        // SAFETY: caller guarantees valid slices.
        unsafe {
            need_e0 = compute_dict_map_needs(
                nc,
                eused0,
                force_all_fact,
                has_rslot_elem_use,
                opt_slice(nan_refused, nc),
                opt_slice(direct_slots, ndirect.max(0) as usize),
                opt_slice(non_dict_dim_fslots, nfslots.max(0) as usize),
                opt_slice(on_dim_rslots, non_rslots.max(0) as usize),
                opt_slice(all_rslots, nall_rslots.max(0) as usize),
                opt_slice_mut(fact_need_out, nc),
            );
        }
        Ok(())
    });
    need_e0
}

/// # Safety
/// `drv_widths` covers `ndrv`; `dim_kexpr_widths` and `dim_1key_flags` cover `ndims`.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2rs_unnest_dict_use_budget(
    dict_n: u32,
    strview_sz: u64,
    vec_pad: u64,
    pair_slot_sz: u64,
    drv_widths: *const u64,
    ndrv: i32,
    dim_kexpr_widths: *const u64,
    dim_1key_flags: *const bool,
    ndims: i32,
) -> u64 {
    let nd = ndims.max(0) as usize;
    // SAFETY: caller guarantees valid slices.
    unsafe {
        compute_dict_use_budget(
            dict_n,
            strview_sz,
            vec_pad,
            pair_slot_sz,
            opt_slice(drv_widths, ndrv.max(0) as usize),
            opt_slice(dim_kexpr_widths, nd),
            opt_slice(dim_1key_flags, nd),
        )
    }
}
