//! Live C-ABI FFI cutover for `src/col/f2/agg/scope/run_ext.c`.
//!
//! Moves all extended dimension filtering, PK lookup, hash-bucketed dim aggregation,
//! month-stream reading, merged-key k-way reading, and summary-open measure planning
//! into Rust while keeping PG Datum conversions/allocations behind `SIFT_HOST_TRY` hooks.

use core::ffi::c_void;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::r3_exec::{
    SAGG_COUNT_DISTINCT, SCOPE_COL_DIM, SCOPE_COL_KEY, SCOPE_COL_KEY_REL_GROUP, SCOPE_COL_MEMBER,
    SCOPE_COL_MONTH, SCOPE_COL_PERIOD, SIFT_SCOPE_DIM_DICT_UNSEEN, SIFT_SCOPE_DIM_NULL,
    SIFT_SDIM_DICT, ScopeAggAccState, eval_dim_fclause_cell, eval_dim_filter_cell, fmix64,
    scope_col_decode,
};
use sift_f2_cube::shape::SIFT_SCOPE_DIMS_CAP;

#[allow(clippy::too_many_arguments)]
fn match_dim_cell_check_inex(
    sp: *const c_void,
    sc: *mut c_void,
    dx: *const c_void,
    ext: *const c_void,
    keys: *const i64,
    dim_slot: &[i32; SIFT_SCOPE_DIMS_CAP],
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> Result<Option<bool>, SiftStatus> {
    let mut inex = false;
    let matched = crate::r3_f2su_ffi::scope_map_dim::match_and_resolve_dim_cell(
        sp,
        sc,
        dx,
        ext,
        keys,
        dim_slot,
        false,
        &mut [],
        &mut [],
        &mut inex,
        err,
    )?;
    if inex {
        // SAFETY: `inexact` is writable.
        unsafe { *inexact = true };
        return Ok(None);
    }
    Ok(Some(matched))
}

use crate::f2_storage::cube::{
    SiftScopeCubeAccC, SiftScopeGroupBinsC, SiftScopeGroupExtC, SiftScopeGroupMC, SiftScopeShapeC,
};
use crate::f2f_scope_unnest_ffi::scope_core::sift_f2_scope_dim_set_match;
use crate::r3_f2su_ffi::{
    Datum, R3ScopeAggDesc, R3ScopeDimFilterDesc, R3ScopeSpecInfo, ScopeAggAccC, check_interrupts,
    r3_pg_scope_col_at, r3_pg_scope_dim_filter_desc, r3_pg_scope_fclause_info,
    r3_pg_scope_join_filter_match, r3_pg_scope_spec_info, scope_rec_size, scope_rec_view,
};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3PkTableView {
    pub n_out: i32,
    pub pk_mask: u32,
    pub pk_used: *const u8,
    pub pk_keys: *const i64,
    pub pk_vals: *const Datum,
    pub pk_nulls: *const bool,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct R3DimGroupMeta {
    pub dim: i32,
    pub join: i32,
    pub attr: i32,
    pub left_join: bool,
    pub is_dict: bool,
    pub null_val: Datum,
    pub null_isnull: bool,
}

pub(crate) use crate::r3_f2su_ffi::scope_run::r3_compat::*;

/// MurmurHash3 finalizer matching C `sift_fmix64` (`src/core/hash.h`),
/// used by `pg_dim_fetch.c` when populating `SiftScopeJoinExt.pk_keys`.
#[inline]
const fn c_sift_fmix64(mut x: u64) -> u64 {
    x ^= x >> 33;
    x = x.wrapping_mul(0xff51_afd7_ed55_8ccd);
    x ^= x >> 33;
    x = x.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    x ^ (x >> 33)
}

/// Direct live export of `sift_f2_scope_ext_pk_lookup`.
///
/// # Safety
/// `ext`, `val_out`, and `null_out` must be valid pointers.
pub unsafe extern "C" fn sift_f2_scope_ext_pk_lookup(
    ext: *const c_void,
    join_idx: i32,
    pk: i64,
    attr_idx: i32,
    val_out: *mut Datum,
    null_out: *mut bool,
) -> bool {
    if ext.is_null() {
        return false;
    }
    let mut v = R3PkTableView::default();
    // SAFETY: `ext` is valid and `join_idx` is in bounds.
    unsafe { r3_pg_scope_pk_table_view(ext, join_idx, &mut v) };
    if v.pk_used.is_null() || v.pk_keys.is_null() {
        return false;
    }
    let cap = (v.pk_mask as usize) + 1;
    // SAFETY: `pk_used` and `pk_keys` hold `cap` entries.
    let used = unsafe { slice::from_raw_parts(v.pk_used, cap) };
    // SAFETY: `pk_keys` holds `cap` entries.
    let keys = unsafe { slice::from_raw_parts(v.pk_keys, cap) };
    let mut h = (c_sift_fmix64(pk as u64) as u32) & v.pk_mask;
    while used[h as usize] != 0 {
        if keys[h as usize] == pk {
            let idx = (h as usize) * (v.n_out as usize) + (attr_idx as usize);
            // SAFETY: `val_out`, `null_out`, `pk_vals[idx]`, `pk_nulls[idx]` are valid.
            unsafe {
                *val_out = *v.pk_vals.add(idx);
                *null_out = *v.pk_nulls.add(idx);
            }
            return true;
        }
        h = (h + 1) & v.pk_mask;
    }
    false
}

/// Direct live export of `sift_f2_scope_ext_cell_matches` (zero PG throws).
///
/// # Safety
/// `sp`, `sc`, `dx`, `keys`, `dim_slot`, `inexact` must be valid pointers.
pub unsafe extern "C" fn sift_f2_scope_ext_cell_matches(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: *mut bool,
) -> bool {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    for f in 0..info.ndim_filters {
        let mut flt = R3ScopeDimFilterDesc {
            dim: 0,
            op: 0,
            neg: false,
            ival: 0,
            kind: 0,
            str_code: 0,
            str_missing: false,
            join_keys: ptr::null(),
            join_nkeys: 0,
            set_ptr: ptr::null(),
        };
        // SAFETY: `f < info.ndim_filters`.
        unsafe { r3_pg_scope_dim_filter_desc(sp, sc, dx, f, &mut flt) };
        // SAFETY: `dim_slot[flt.dim]` is a valid index into `keys`.
        let slot = unsafe { *dim_slot.add(flt.dim as usize) } as usize;
        // SAFETY: `keys[slot]` is valid.
        let v = unsafe { *keys.add(slot) };
        let jkeys = if !flt.join_keys.is_null() && flt.join_nkeys > 0 {
            // SAFETY: `join_keys` holds `join_nkeys` sorted `i64`s.
            unsafe { slice::from_raw_parts(flt.join_keys, flt.join_nkeys as usize) }
        } else {
            &[]
        };
        let res = eval_dim_filter_cell(
            flt.op,
            flt.neg,
            flt.ival,
            flt.kind,
            v,
            flt.str_code,
            flt.str_missing,
            jkeys,
            |inex| {
                // SAFETY: `flt.set_ptr` is a valid `SiftScopeDimSetC`.
                unsafe { sift_f2_scope_dim_set_match(flt.set_ptr, flt.neg, flt.kind, v, inex) }
            },
        );
        match res {
            None => {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = true;
                }
                return false;
            }
            Some(false) => return false,
            Some(true) => {}
        }
    }
    true
}

/// Direct live export of `sift_f2_scope_ext_filter_matches` (zero PG throws).
///
/// # Safety
/// `sp`, `sc`, `dx`, `keys`, `dim_slot`, `inexact` must be valid pointers (`ext` may be null).
pub unsafe extern "C" fn sift_f2_scope_ext_filter_matches(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    ext: *const c_void,
    j: i32,
    fc: i32,
    keys: *const i64,
    dim_slot: *const i32,
    inexact: *mut bool,
) -> bool {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    let mut ds = [-1i32; SIFT_SCOPE_DIMS_CAP];
    // SAFETY: `dim_slot` holds `SIFT_SCOPE_DIMS_CAP` entries.
    unsafe {
        ptr::copy_nonoverlapping(dim_slot, ds.as_mut_ptr(), SIFT_SCOPE_DIMS_CAP);
    }
    let max_slot = ds.iter().copied().filter(|&s| s >= 0).max().unwrap_or(0) as usize;
    // SAFETY: `keys` holds at least `max_slot + 1` entries.
    let key_sl = unsafe { slice::from_raw_parts(keys, max_slot + 1) };
    let mut fc_code = 0i64;
    let mut fc_missing = false;
    if !ext.is_null() {
        // SAFETY: `ext` is valid and `j` is in bounds.
        unsafe { r3_pg_scope_fclause_info(ext, j, &mut fc_code, &mut fc_missing) };
    }
    match eval_dim_fclause_cell(
        fc,
        !ext.is_null(),
        key_sl,
        &ds,
        &info.dim_kinds,
        fc_code,
        fc_missing,
        |idx, v| {
            // SAFETY: non-throwing lookup on `join_filter_refs[idx]`.
            unsafe { r3_pg_scope_join_filter_match(sp, dx, ext, idx as i32, v) }
        },
    ) {
        None => {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            false
        }
        Some(b) => b,
    }
}

/// Resolves all `sp->ngroup_dims` output dimension datums (`sift_f2_scope_resolve_dim_out`).
///
/// # Safety
/// All pointers must be valid for their documented sizes.
pub unsafe extern "C" fn sift_rs_scope_resolve_dim_out(
    sp: *const c_void,
    sc: *const c_void,
    ext: *const c_void,
    keys: *const i64,
    dim_slot: *const i32,
    rvals: *mut Datum,
    rnulls: *mut bool,
    inexact: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    for s in 0..info.ngroup_dims {
        let mut gm = R3DimGroupMeta::default();
        // SAFETY: `s < info.ngroup_dims`.
        unsafe { r3_pg_scope_dim_group_meta(sp, sc, ext, s, &mut gm) };
        // SAFETY: `dim_slot[gm.dim]` is a valid key index.
        let slot = unsafe { *dim_slot.add(gm.dim as usize) } as usize;
        // SAFETY: `keys[slot]` is valid.
        let dv = unsafe { *keys.add(slot) };
        let mut val: Datum = 0;
        let mut isnull = false;
        if gm.join == -2 {
            // SAFETY: evaluates derived dim expression under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                r3_pg_scope_eval_derived_dim(
                    sc,
                    ext,
                    s,
                    keys,
                    dim_slot,
                    &mut val,
                    &mut isnull,
                    inexact,
                    err,
                )
            });
            // SAFETY: `inexact` is valid.
            if unsafe { *inexact } {
                // SAFETY: `ok_out` is writable.
                unsafe {
                    *ok_out = false;
                }
                return SiftStatus::Ok;
            }
        } else if gm.join < 0 {
            if gm.is_dict && dv == SIFT_SCOPE_DIM_DICT_UNSEEN {
                // SAFETY: `inexact` and `ok_out` are writable.
                unsafe {
                    *inexact = true;
                    *ok_out = false;
                }
                return SiftStatus::Ok;
            }
            // SAFETY: converts dim group datum under `SIFT_HOST_TRY`.
            crate::try_status!(unsafe {
                r3_pg_scope_dim_group_datum(sp, sc, s, dv, &mut val, &mut isnull, err)
            });
        } else {
            let attr_idx = gm.attr - 2;
            // SAFETY: `ext` is valid.
            let found = dv != SIFT_SCOPE_DIM_NULL
                && unsafe {
                    sift_f2_scope_ext_pk_lookup(ext, gm.join, dv, attr_idx, &mut val, &mut isnull)
                };
            if !found {
                if !gm.left_join {
                    // SAFETY: `ok_out` is writable.
                    unsafe {
                        *ok_out = false;
                    }
                    return SiftStatus::Ok;
                }
                val = gm.null_val;
                isnull = gm.null_isnull;
            }
        }
        // SAFETY: `rvals[s]` and `rnulls[s]` are writable.
        unsafe {
            *rvals.add(s as usize) = val;
            *rnulls.add(s as usize) = isnull;
        }
    }
    // SAFETY: `ok_out` is writable.
    unsafe {
        *ok_out = true;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn ext_accumulate_aggs(
    sp: *const c_void,
    sc: *const c_void,
    dx: *const c_void,
    ext: *const c_void,
    aggs_desc: &[R3ScopeAggDesc],
    shape: SiftScopeShapeC,
    keys: *const i64,
    dim_slot: *const i32,
    cnt: u64,
    gm: *const SiftScopeGroupMC,
    ge: *const SiftScopeGroupExtC,
    gb: *const SiftScopeGroupBinsC,
    aggs_out: &mut [ScopeAggAccC],
    has_rows: &mut bool,
    inexact: &mut bool,
) {
    *has_rows = true;
    for (j, a) in aggs_desc.iter().enumerate() {
        if a.fclause != 0 {
            // SAFETY: `sift_f2_scope_ext_filter_matches` is pure non-throwing Rust.
            let matched = unsafe {
                sift_f2_scope_ext_filter_matches(
                    sp, sc, dx, ext, j as i32, a.fclause, keys, dim_slot, inexact,
                )
            };
            if *inexact {
                return;
            }
            if !matched {
                continue;
            }
        }
        let (m_nn, m_sum, m_sum_f, is_float, ext_mm, bin_cnt) =
            crate::r3_f2su_ffi::scope_map_dim::extract_dim_group_meas(
                shape, gm, ge, gb, a.attno, cnt, a.kind, a.fclause, true,
            );
        let mut st: ScopeAggAccState = aggs_out[j].to_state();
        if !crate::r3_f2su_ffi::acc_dim_group_exact(
            &mut st, a.kind, a.fclause, false, false, cnt, 0, m_nn, m_sum, m_sum_f, is_float,
            ext_mm, bin_cnt,
        ) {
            *inexact = true;
            return;
        }
        aggs_out[j] = ScopeAggAccC::from_state(st);
    }
}

struct ExtBucket {
    gkey: i64,
    out_vals: Vec<Datum>,
    out_nulls: Vec<bool>,
    has_rows: bool,
    aggs: Vec<ScopeAggAccC>,
}

fn find_or_insert_i64(
    buckets: &mut Vec<ExtBucket>,
    ht: &mut [u32],
    gkey: i64,
    naggs: usize,
) -> usize {
    let mask = (ht.len() - 1) as u32;
    let mut h = (fmix64(gkey as u64) as u32) & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        if buckets[idx].gkey == gkey {
            return idx;
        }
        h = (h + 1) & mask;
    }
    let idx = buckets.len();
    buckets.push(ExtBucket {
        gkey,
        out_vals: Vec::new(),
        out_nulls: Vec::new(),
        has_rows: false,
        aggs: vec![ScopeAggAccC::default(); naggs.max(1)],
    });
    ht[h as usize] = (idx + 1) as u32;
    idx
}

fn find_or_insert_ext(
    ext: *const c_void,
    ngroup_key_dims: usize,
    buckets: &mut Vec<ExtBucket>,
    ht: &mut [u32],
    vals: &[Datum],
    nulls: &[bool],
    naggs: usize,
    err: *mut SiftErrBuf,
) -> Result<usize, SiftStatus> {
    let hash = crate::r3_f2su_ffi::scope_map_dim::hash_group_datums(
        ext,
        ngroup_key_dims,
        vals,
        nulls,
        0,
        err,
    )?;
    let mask = (ht.len() - 1) as u32;
    let mut h = hash & mask;
    while ht[h as usize] != 0 {
        let idx = (ht[h as usize] - 1) as usize;
        let b = &buckets[idx];
        if crate::r3_f2su_ffi::scope_map_dim::group_datums_eq(
            ext,
            ngroup_key_dims,
            &b.out_vals,
            &b.out_nulls,
            vals,
            nulls,
            err,
        )? {
            return Ok(idx);
        }
        h = (h + 1) & mask;
    }
    let idx = buckets.len();
    buckets.push(ExtBucket {
        gkey: 0,
        out_vals: vals.to_vec(),
        out_nulls: nulls.to_vec(),
        has_rows: false,
        aggs: vec![ScopeAggAccC::default(); naggs.max(1)],
    });
    ht[h as usize] = (idx + 1) as u32;
    Ok(idx)
}

/// Live C-ABI cutover of `dim_emit_common` (`sift_f2_scope_dim_emit` & `sift_f2_scope_dim_ext_emit`).
///
/// # Safety
/// All pointers must be valid; `ext` may be null for `sift_f2_scope_dim_emit`.
pub unsafe extern "C" fn sift_rs_scope_dim_emit_common(
    sp: *const c_void,
    sc: *mut c_void,
    dx: *const c_void,
    ext: *const c_void,
    cube: *const SiftScopeCubeAccC,
    key: Datum,
    bucket: i32,
    grain: u32,
    emit_fn: *const c_void,
    arg: *mut c_void,
    inexact: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut info = R3ScopeSpecInfo::default();
    // SAFETY: `sp` and `sc` are valid.
    unsafe { r3_pg_scope_spec_info(sp, sc, &mut info) };
    if info.map_each {
        // SAFETY: delegates to Rust map_dim_emit.
        return unsafe {
            crate::r3_f2su_ffi::scope_map_dim::sift_rs_scope_map_dim_emit(
                sp, sc, dx, ext, cube, key, bucket, grain, emit_fn, arg, inexact, err,
            )
        };
    }
    // SAFETY: `cube` is valid.
    let c = unsafe { &*cube };
    let naggs = info.naggs.max(0) as usize;
    let is_scalar_no_dim = !info.by_key
        && !info.by_month
        && info.ngroup_dims == 0
        && !info.grouped_const
        && info.nkey_rel_groups == 0;
    if c.row_count == 0 {
        if is_scalar_no_dim {
            let zero_aggs = vec![ScopeAggAccC::default(); naggs.max(1)];
            // SAFETY: emits zero row via C hook under `SIFT_HOST_TRY`.
            return unsafe {
                r3_pg_scope_emit_row_ext(
                    sp,
                    sc,
                    ext,
                    c.shape,
                    key,
                    bucket,
                    grain,
                    0,
                    ptr::null(),
                    ptr::null(),
                    false,
                    zero_aggs.as_ptr(),
                    emit_fn,
                    arg,
                    err,
                )
            };
        }
        return SiftStatus::Ok;
    }

    let Some((sd_ptr, nk, dim_slot, _has_dist)) =
        crate::r3_f2su_ffi::scope_map_dim::setup_dim_view(sp, ext, cube)
    else {
        // SAFETY: `inexact` is writable.
        unsafe {
            *inexact = true;
        }
        return SiftStatus::Ok;
    };
    let aggs_desc = crate::r3_f2su_ffi::scope_map_dim::read_aggs_desc(sp, naggs);

    // SAFETY: `sd_ptr` is valid.
    let sd = unsafe { &*sd_ptr };
    let rsz = scope_rec_size(&c.shape, nk);
    let mut inex = false;

    if info.ngroup_dims == 0 {
        let mut single_aggs = vec![ScopeAggAccC::default(); naggs.max(1)];
        let mut single_has_rows = false;
        for i in 0..sd.ngroups {
            if let Err(st) = check_interrupts(err) {
                return st;
            }
            // SAFETY: `i < sd.ngroups` and `sd.groups` holds `ngroups * rsz` bytes.
            let rv = unsafe {
                scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(i as usize * rsz), nk)
            };
            if rv.cnt == 0 {
                continue;
            }
            let matched = match match_dim_cell_check_inex(
                sp, sc, dx, ext, rv.keys, &dim_slot, inexact, err,
            ) {
                Ok(Some(v)) => v,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
            if !matched {
                continue;
            }
            ext_accumulate_aggs(
                sp,
                sc,
                dx,
                ext,
                &aggs_desc,
                c.shape,
                rv.keys,
                dim_slot.as_ptr(),
                rv.cnt,
                rv.gm,
                rv.ge,
                rv.gb,
                &mut single_aggs,
                &mut single_has_rows,
                &mut inex,
            );
            if inex {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = true;
                }
                return SiftStatus::Ok;
            }
        }
        if single_has_rows || is_scalar_no_dim {
            // SAFETY: emits row via C hook under `SIFT_HOST_TRY`.
            return unsafe {
                r3_pg_scope_emit_row_ext(
                    sp,
                    sc,
                    ext,
                    c.shape,
                    key,
                    bucket,
                    grain,
                    0,
                    ptr::null(),
                    ptr::null(),
                    single_has_rows,
                    single_aggs.as_ptr(),
                    emit_fn,
                    arg,
                    err,
                )
            };
        }
        return SiftStatus::Ok;
    }

    let ngd = info.ngroup_dims as usize;
    let mut gmetas = Vec::with_capacity(ngd);
    for s in 0..ngd {
        let mut gm = R3DimGroupMeta::default();
        // SAFETY: `s < ngd`.
        unsafe { r3_pg_scope_dim_group_meta(sp, sc, ext, s as i32, &mut gm) };
        gmetas.push(gm);
    }

    let mut ht_cap = 16usize;
    while ht_cap < (sd.ngroups as usize) * 2 {
        ht_cap *= 2;
    }
    let mut ht = vec![0u32; ht_cap];
    let mut buckets: Vec<ExtBucket> = Vec::with_capacity((sd.ngroups as usize).min(256));
    let mut rvals = vec![0usize; ngd];
    let mut rnulls = vec![false; ngd];

    for i in 0..sd.ngroups {
        if let Err(st) = check_interrupts(err) {
            return st;
        }
        // SAFETY: `i < sd.ngroups`.
        let rv =
            unsafe { scope_rec_view(&c.shape, sd.groups.cast::<u8>().add(i as usize * rsz), nk) };
        if rv.cnt == 0 {
            continue;
        }
        for gm in &gmetas {
            if gm.join < 0 && gm.is_dict {
                let dslot = dim_slot[gm.dim as usize] as usize;
                // SAFETY: `rv.keys[dslot]` is valid.
                if unsafe { *rv.keys.add(dslot) } == SIFT_SCOPE_DIM_DICT_UNSEEN {
                    // SAFETY: `inexact` is writable.
                    unsafe {
                        *inexact = true;
                    }
                    return SiftStatus::Ok;
                }
            }
        }
        let b_idx = if ext.is_null() {
            let matched = match match_dim_cell_check_inex(
                sp, sc, dx, ext, rv.keys, &dim_slot, inexact, err,
            ) {
                Ok(Some(v)) => v,
                Ok(None) => return SiftStatus::Ok,
                Err(st) => return st,
            };
            if !matched {
                continue;
            }
            let dslot = dim_slot[gmetas[0].dim as usize] as usize;
            // SAFETY: `rv.keys[dslot]` is valid.
            let gkey = unsafe { *rv.keys.add(dslot) };
            find_or_insert_i64(&mut buckets, &mut ht, gkey, naggs)
        } else {
            let ok = match crate::r3_f2su_ffi::scope_map_dim::match_and_resolve_dim_cell(
                sp,
                sc,
                dx,
                ext,
                rv.keys,
                &dim_slot,
                true,
                &mut rvals,
                &mut rnulls,
                &mut inex,
                err,
            ) {
                Ok(v) => v,
                Err(st) => return st,
            };
            if inex {
                // SAFETY: `inexact` is writable.
                unsafe {
                    *inexact = true;
                }
                return SiftStatus::Ok;
            }
            if !ok {
                continue;
            }
            match find_or_insert_ext(
                ext,
                info.ngroup_key_dims as usize,
                &mut buckets,
                &mut ht,
                &rvals,
                &rnulls,
                naggs,
                err,
            ) {
                Ok(idx) => idx,
                Err(st) => return st,
            }
        };
        let b = &mut buckets[b_idx];
        ext_accumulate_aggs(
            sp,
            sc,
            dx,
            ext,
            &aggs_desc,
            c.shape,
            rv.keys,
            dim_slot.as_ptr(),
            rv.cnt,
            rv.gm,
            rv.ge,
            rv.gb,
            &mut b.aggs,
            &mut b.has_rows,
            &mut inex,
        );
        if inex {
            // SAFETY: `inexact` is writable.
            unsafe {
                *inexact = true;
            }
            return SiftStatus::Ok;
        }
    }

    for b in &buckets {
        if !b.has_rows {
            continue;
        }
        let ov_ptr = if ext.is_null() {
            ptr::null()
        } else {
            b.out_vals.as_ptr()
        };
        let on_ptr = if ext.is_null() {
            ptr::null()
        } else {
            b.out_nulls.as_ptr()
        };
        // SAFETY: emits row via C hook under `SIFT_HOST_TRY`.
        crate::try_status!(unsafe {
            r3_pg_scope_emit_row_ext(
                sp,
                sc,
                ext,
                c.shape,
                key,
                bucket,
                grain,
                b.gkey,
                ov_ptr,
                on_ptr,
                b.has_rows,
                b.aggs.as_ptr(),
                emit_fn,
                arg,
                err,
            )
        });
    }
    let _ = (
        SCOPE_COL_KEY,
        SCOPE_COL_MONTH,
        SCOPE_COL_MEMBER,
        SCOPE_COL_DIM,
        SCOPE_COL_KEY_REL_GROUP,
        SCOPE_COL_PERIOD,
        scope_col_decode,
        r3_pg_scope_col_at,
        SIFT_SDIM_DICT,
        SAGG_COUNT_DISTINCT,
    );
    SiftStatus::Ok
}
