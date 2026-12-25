//! Thin C-ABI FFI shims for `sift_planner::{plan_tail_ops,join_pair_period}` backing
//! `src/agg/plan/{all_rewrite,date_shift,filter,having_filter,rows_out,shared_reduce_build}.c`
//! and `src/agg/join/{pairs,period}.c`.

use core::ffi::{c_char, c_int};

use sift_abi::pg::INT8OID;
use sift_planner::plan_tail_ops::{
    DimKeyId, plan_date_shift_keys, plan_dim_wide_ref_slot, relkind_notnull_eligible,
    upsert_bounded_slot, upsert_dim_key_slot, upsert_unbinned_col_key,
};

use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::agg2_planner_ffi::star_abi::SIFT_STAR_MAX_PAY;
use crate::planner_ir_ffi::guard_or;
use crate::r3_aex_ffi::agg_abi::{
    CSiftAggSpec, CSiftAggXDim, SIFT_AGG_MAX_FCOLS, SIFT_AGG_MAX_KEYS, SIFT_STAR_MAX_KEYS,
};

/// C-ABI mirror of `SiftAvgOuterPlan` (`src/agg/plan/tail_ops_rs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAvgOuterPlan {
    pub num_cast: u8,
    pub den_to_float8: bool,
    pub zero_is_float8: bool,
}

/// C-ABI mirror of `SiftBoundsRangePlan` (`src/agg/plan/tail_ops_rs.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBoundsRangePlan {
    pub date_last_finite_day: i32,
    pub cmp_strategy: i32,
    pub flags: [c_char; 3],
    pub int_max_nullif_width: u8,
    pub date_hi_flags: [c_char; 3],
    pub need_date_lo_arm: bool,
    pub date_lo_unbounded: bool,
    pub need_date_hi_arm: bool,
}

#[inline]
fn col_same(a: &CSiftAggCol, b: &CSiftAggCol) -> bool {
    a.attno == b.attno
        && a.typid == b.typid
        && a.jleaf == b.jleaf
        && a.jmember == b.jmember
        && a.jtype == b.jtype
        && a.jsonb_cast == b.jsonb_cast
        && a.jint == b.jint
        && a.src == b.src
        && a.dim == b.dim
        && a.slot == b.slot
        && a.derive == b.derive
}

/// Returns `true` when `(relkind, catt)` is eligible to prove NOT NULL across inheritance.
pub extern "C" fn sift_rs_pt_notnull_relkind_ok(relkind: c_char, catt: i16) -> bool {
    guard_or(false, || relkind_notnull_eligible(relkind as u8, catt))
}

/// Validates and appends injective date-shift keys (`base`, optional `shift`) into `spec->key`.
///
/// # Safety
/// `spec`, `base_col`, `append_base_out`, and `append_shift_out` must be valid pointers; when
/// `shift_col` is non-null it must point to a valid `CSiftAggCol`. `spec.key` must have room for
/// `SIFT_AGG_MAX_KEYS` entries.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_pt_date_shift_place_keys(
    spec: *mut CSiftAggSpec,
    base_col: *const CSiftAggCol,
    has_base: bool,
    shift_col: *const CSiftAggCol,
    has_shift_var: bool,
    append_base_out: *mut bool,
    append_shift_out: *mut bool,
) -> bool {
    guard_or(false, || {
        // SAFETY: null-checked pointers supplied by caller.
        let (Some(sp), Some(bc)) = (unsafe { spec.as_mut() }, unsafe { base_col.as_ref() }) else {
            return false;
        };
        if sp.key.is_null() || sp.nkeys < 0 || (sp.nkeys as usize) > SIFT_AGG_MAX_KEYS {
            return false;
        }
        // SAFETY: `shift_col` is null-checked via `as_ref()`.
        let sc_opt = unsafe { shift_col.as_ref() };
        let (has_shift, s_derive, s_src) = match sc_opt {
            Some(sc) => (true, sc.derive, sc.src),
            None => (false, 0, 0),
        };
        let Some(plan) = plan_date_shift_keys(
            sp.nkeys as usize,
            SIFT_AGG_MAX_KEYS,
            bc.derive,
            bc.typid,
            has_base,
            has_shift,
            s_derive,
            s_src,
            has_shift_var,
        ) else {
            return false;
        };
        if plan.append_base {
            // SAFETY: `sp.nkeys < SIFT_AGG_MAX_KEYS` verified by `plan_date_shift_keys`.
            unsafe { *sp.key.add(sp.nkeys as usize) = *bc };
            sp.nkeys += 1;
        }
        if plan.append_shift
            && let Some(sc) = sc_opt
        {
            // SAFETY: `sp.nkeys < SIFT_AGG_MAX_KEYS` verified by `plan_date_shift_keys`.
            unsafe { *sp.key.add(sp.nkeys as usize) = *sc };
            sp.nkeys += 1;
        }
        if !append_base_out.is_null() {
            // SAFETY: caller guarantees `append_base_out` is writable.
            unsafe { *append_base_out = plan.append_base };
        }
        if !append_shift_out.is_null() {
            // SAFETY: caller guarantees `append_shift_out` is writable.
            unsafe { *append_shift_out = plan.append_shift };
        }
        true
    })
}

/// Deduplicates or appends a derived filter column in `spec->fcol`, returning its 1-based slot
/// (`0` if `spec->fcol` is full or invalid).
pub(crate) fn upsert_fcol_rs(sp: &mut CSiftAggSpec, c: &CSiftAggCol) -> c_int {
    if sp.nfcols < 0 || (sp.nfcols as usize) > SIFT_AGG_MAX_FCOLS {
        return 0;
    }
    let n = sp.nfcols as usize;
    let existing = sp.fcol[..n].iter().position(|f| col_same(f, c));
    let Some((idx, is_new)) = upsert_bounded_slot(n, SIFT_AGG_MAX_FCOLS, existing) else {
        return 0;
    };
    sp.fcol[idx] = *c;
    if is_new {
        sp.nfcols = (idx + 1) as c_int;
    }
    (idx + 1) as c_int
}

/// Commits an upserted `CSiftAggCol` into `sp.key` and returns its slot index (or `-1`).
///
/// # Safety
/// `sp.key` must be non-null and hold at least `SIFT_AGG_MAX_KEYS` writable entries.
#[inline]
unsafe fn commit_spec_key_slot(
    sp: &mut CSiftAggSpec,
    c: &CSiftAggCol,
    plan: Option<(usize, bool)>,
) -> c_int {
    let Some((idx, is_new)) = plan else {
        return -1;
    };
    if is_new {
        // SAFETY: caller guarantees `sp.key` covers `SIFT_AGG_MAX_KEYS` and `idx < SIFT_AGG_MAX_KEYS`.
        unsafe { *sp.key.add(idx) = *c };
        sp.nkeys = (idx + 1) as c_int;
    }
    idx as c_int
}

#[inline]
fn dim_key_id(c: &CSiftAggCol) -> DimKeyId {
    DimKeyId {
        src: c.src,
        dim: c.dim,
        slot: c.slot,
        attno: c.attno,
    }
}

/// Deduplicates or appends a dimension key column in `spec->key`, returning key index (`-1` if full).
pub(crate) fn rows_upsert_dim_key_rs(sp: &mut CSiftAggSpec, c: &CSiftAggCol) -> c_int {
    if sp.key.is_null() || sp.nkeys < 0 || (sp.nkeys as usize) > SIFT_AGG_MAX_KEYS {
        return -1;
    }
    let n = sp.nkeys as usize;
    let mut ids = [DimKeyId {
        src: 0,
        dim: 0,
        slot: 0,
        attno: 0,
    }; SIFT_AGG_MAX_KEYS];
    for (i, slot) in ids.iter_mut().enumerate().take(n) {
        // SAFETY: `i < n <= SIFT_AGG_MAX_KEYS` within `sp.key`.
        *slot = dim_key_id(unsafe { &*sp.key.add(i) });
    }
    let plan = upsert_dim_key_slot(&ids[..n], SIFT_AGG_MAX_KEYS, dim_key_id(c));
    // SAFETY: `sp.key` is non-null with `SIFT_AGG_MAX_KEYS` slots.
    unsafe { commit_spec_key_slot(sp, c, plan) }
}

/// Finds an unbinned `spec->key` slot matching `col`, optionally appending it when `allow_insert`.
pub(crate) fn rows_upsert_col_key_rs(
    sp: &mut CSiftAggSpec,
    c: &CSiftAggCol,
    allow_insert: bool,
) -> c_int {
    if sp.key.is_null()
        || sp.nkeys < 0
        || (sp.nkeys as usize) > SIFT_AGG_MAX_KEYS
        || sp.nbins < 0
        || (sp.nbins as usize) > SIFT_AGG_MAX_KEYS
    {
        return -1;
    }
    let (n, nb) = (sp.nkeys as usize, sp.nbins as usize);
    let mut binned = [0i32; SIFT_AGG_MAX_KEYS];
    for (i, dst) in binned.iter_mut().enumerate().take(nb) {
        *dst = sp.bin[i].key;
    }
    let plan = upsert_unbinned_col_key(n, SIFT_AGG_MAX_KEYS, &binned[..nb], allow_insert, |k| {
        // SAFETY: `k < n <= SIFT_AGG_MAX_KEYS` within `sp.key`.
        col_same(unsafe { &*sp.key.add(k) }, c)
    });
    // SAFETY: `sp.key` is non-null with `SIFT_AGG_MAX_KEYS` slots.
    unsafe { commit_spec_key_slot(sp, c, plan) }
}

/// Reuses or allocates a `prow_ref` payload slot on `d` for a wide varlena dimension column.
pub(crate) fn rows_dim_wide_ref_slot_rs(
    d: &mut CSiftAggXDim,
    varattno: i16,
    typlen: i16,
    is_new_out: &mut bool,
) -> c_int {
    if d.nkeys < 0
        || (d.nkeys as usize) > SIFT_STAR_MAX_KEYS
        || d.npay < 0
        || (d.npay as usize) > SIFT_STAR_MAX_PAY
    {
        return -1;
    }
    let nk = d.nkeys as usize;
    let np = d.npay as usize;
    let mut kcols = [(0i16, 0u32); SIFT_STAR_MAX_KEYS];
    for (i, dst) in kcols.iter_mut().enumerate().take(nk) {
        *dst = (d.kcol[i], d.kvarno[i]);
    }
    let mut pcols = [(0i16, 0u32); SIFT_STAR_MAX_PAY];
    for (i, dst) in pcols.iter_mut().enumerate().take(np) {
        *dst = (d.pcol[i], d.pvarno[i]);
    }
    let Some((slot, is_new)) = plan_dim_wide_ref_slot(
        varattno,
        typlen,
        &kcols[..nk],
        &pcols[..np],
        d.prow_ref,
        SIFT_STAR_MAX_PAY,
    ) else {
        return -1;
    };
    if is_new {
        d.pcol[slot] = 0;
        d.ptype[slot] = INT8OID;
        d.pvarno[slot] = 0;
        d.pres[slot] = 0;
        d.prow_ref |= 1u32 << slot;
        d.npay = (slot + 1) as c_int;
    }
    *is_new_out = is_new;
    slot as c_int
}
