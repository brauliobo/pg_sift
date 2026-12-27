//! Thin C-ABI bridges for `src/agg/par/{radix_test,pin_pg,node_pg_ext,path_pg,exec_pg_ext,threads_pg}.c`
//! backed by `#![forbid(unsafe_code)]` `sift_agg_exec::par::exec_helpers`.

use core::ffi::c_int;
use core::slice;

use sift_agg_exec::par::exec::RadixOutRec;
use sift_agg_exec::par::exec::UnitZoneEntry;
use sift_agg_exec::par::exec::apply_int_qual_mask;
use sift_agg_exec::par::exec::par_col_ns;
use sift_agg_exec::par::exec::par_presize_slots;
use sift_agg_exec::par::exec::par_qual_int_types_ok;
use sift_agg_exec::par::exec::par_read_rows;
use sift_agg_exec::par::exec::par_scan_and_serial_ms;
use sift_agg_exec::par::exec::par_text_key_ns;
use sift_agg_exec::par::exec::par_threads_take;
use sift_agg_exec::par::exec::par_unnest_rows;
use sift_agg_exec::par::exec::par_unnest_threads_ok;
use sift_agg_exec::par::exec::radix_test_gen_row;
use sift_agg_exec::par::exec::radix_test_verify;
use sift_agg_exec::par::exec::radix_test_wide_key;
use sift_agg_exec::par::exec::reduce_unit_zones;
use sift_agg_exec::par::exec::sort_and_reindex_stream_units;
use sift_agg_exec::par::exec::split_batch_mask_half;
use sift_agg_exec::par::exec::stream_units_arena_cap;

use crate::common::opt_slice;

/// C-ABI mirror of `SiftI128` (`src/agg/vec.h`, size 16, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftI128Radix {
    pub lo: u64,
    pub hi: i64,
}

/// C-ABI mirror of `SiftStateSum128` (`src/agg/planning.h`, size 32, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftStateSum128 {
    pub sum: CSiftI128Radix,
    pub n: i64,
    pub pad: i64,
}

/// C-ABI mirror of `OutRec` (`src/agg/par/radix_test.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CRadixOutRec {
    pub id: u64,
    pub cnt: i64,
    pub sum: i64,
    pub mn: i64,
    pub mx: i64,
    pub s: CSiftStateSum128,
    pub dist: u64,
    pub key_ok: bool,
}

/// Generates one deterministic test row for `src/agg/par/radix_test.c`.
///
/// # Safety
/// `id_out`, `v_out`, `d_out` must be writable when non-null.
pub unsafe extern "C" fn sift_rs_radix_test_gen_row(
    seed: u64,
    groups: u32,
    mode: u32,
    r: u64,
    id_out: *mut u64,
    v_out: *mut i64,
    d_out: *mut u64,
) {
    let row = radix_test_gen_row(seed, groups, mode, r);
    // SAFETY: caller provides writable output pointers.
    unsafe {
        sift_pg_base::guard::write_opt(id_out, row.id);
        sift_pg_base::guard::write_opt(v_out, row.v);
        sift_pg_base::guard::write_opt(d_out, row.d);
    }
}

/// Builds the 24-byte wide key and null mask for `radix_test.c`.
///
/// # Safety
/// `buf_out` must cover 24 writable bytes; `nulls_out` must be writable.
pub unsafe extern "C" fn sift_rs_radix_test_wide_key(
    id: u64,
    buf_out: *mut u8,
    nulls_out: *mut u64,
) {
    let (buf, nulls) = radix_test_wide_key(id);
    // SAFETY: caller provides 24-byte `buf_out` and writable `nulls_out`.
    unsafe {
        if !buf_out.is_null() {
            slice::from_raw_parts_mut(buf_out, 24).copy_from_slice(&buf);
        }
        sift_pg_base::guard::write_opt(nulls_out, nulls);
    }
}

/// Verifies collected `OutRec` rows against the deterministic reference in safe Rust.
///
/// # Safety
/// `recs` must cover `nrecs` readable `OutRec` entries when `nrecs > 0`.
pub unsafe extern "C" fn sift_rs_radix_test_verify(
    seed: u64,
    groups: u32,
    mode: u32,
    nrows: u32,
    n_parts: u32,
    total_rows_scanned: u64,
    recs: *const CRadixOutRec,
    nrecs: u32,
) -> i64 {
    // SAFETY: caller guarantees `recs` covers `nrecs` elements.
    let raw = unsafe { opt_slice(recs, nrecs as usize) };
    let mut got: Vec<RadixOutRec> = raw
        .iter()
        .map(|r| RadixOutRec {
            id: r.id,
            cnt: r.cnt,
            sum: r.sum,
            mn: r.mn,
            mx: r.mx,
            s_n: r.s.n,
            s_lo: r.s.sum.lo,
            s_hi: r.s.sum.hi,
            dist: r.dist,
            key_ok: r.key_ok,
        })
        .collect();
    radix_test_verify(
        seed,
        groups,
        mode,
        nrows,
        n_parts,
        total_rows_scanned,
        &mut got,
    )
}

/// Applies an integer `ParQual` to `active` in place.
///
/// # Safety
/// `active`, `isnull[..n]`, `ivals[..n]`, and `nact_out` must be valid; `tag` may be null.
pub unsafe fn sift_rs_par_apply_int_qual(
    n: u32,
    active: *mut u64,
    isnull: *const bool,
    tag: *const u8,
    ivals: *const i64,
    op: u32,
    ival: i64,
    nact_out: *mut u32,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if active.is_null() || isnull.is_null() || ivals.is_null() || nact_out.is_null() {
            return false;
        }
        let words = (n as usize).div_ceil(64);
        let nu = n as usize;
        let (act, nul, vals, tags) = (
            slice::from_raw_parts_mut(active, words),
            slice::from_raw_parts(isnull, nu),
            slice::from_raw_parts(ivals, nu),
            if tag.is_null() {
                None
            } else {
                Some(slice::from_raw_parts(tag, nu))
            },
        );
        match apply_int_qual_mask(n, act, nul, tags, vals, op, ival) {
            Some(new_nact) => {
                *nact_out = new_nact;
                true
            }
            None => false,
        }
    }
}

/// Checks whether `(var_oid, const_oid)` is a supported integer/time `ParQual` pair.
pub fn sift_rs_par_qual_int_types_ok(var_oid: u32, const_oid: u32) -> bool {
    par_qual_int_types_ok(var_oid, const_oid)
}

/// Reduces `ngran` granule zones into a unit-level best bound for `write_page`.
///
/// # Safety
/// `zones` must cover `ngran` entries; `best_out` must be writable when non-null.
pub unsafe fn sift_rs_par_reduce_unit_zones(
    zones: *const UnitZoneEntry,
    ngran: u32,
    desc: bool,
    nulls_first: bool,
    best_out: *mut i64,
) -> bool {
    // SAFETY: caller guarantees `zones` covers `ngran` entries.
    let entries = unsafe { opt_slice(zones, ngran as usize) };
    let Some(best) = reduce_unit_zones(entries, desc, nulls_first) else {
        return false;
    };
    // SAFETY: caller guarantees `best_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(best_out, best) };
    true
}

/// Computes spool arena capacity for `sift_agg_par_stream_units`.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_par_stream_arena_cap(
    zord: bool,
    has_hdr: bool,
    part_ref_bytes: usize,
    hov: usize,
    budget: usize,
    fixed_base: usize,
    plan_window: usize,
    blcksz: usize,
    max_arena: usize,
) -> usize {
    stream_units_arena_cap(
        zord,
        has_hdr,
        part_ref_bytes,
        hov,
        budget,
        fixed_base,
        plan_window,
        blcksz,
        max_arena,
    )
}

/// Sorts packed streamed unit records by zone bound and rewrites `start` sequentially.
///
/// # Safety
/// `src` and `dst` must cover `nrefs * stride` non-overlapping bytes.
pub unsafe fn sift_rs_par_sort_stream_units(
    src: *const u8,
    dst: *mut u8,
    stride: usize,
    nrefs: u64,
    desc: bool,
) {
    let n = nrefs as usize;
    let total = n.saturating_mul(stride);
    if src.is_null() || dst.is_null() || total == 0 {
        return;
    }
    // SAFETY: caller provides non-overlapping `src` and `dst` buffers of `total` bytes.
    let (s, d) = unsafe {
        (
            slice::from_raw_parts(src, total),
            slice::from_raw_parts_mut(dst, total),
        )
    };
    sort_and_reindex_stream_units(s, d, stride, n, desc);
}

/// Splits a `SiftBatchSel` bitmask in half for `batch_to_local`.
///
/// # Safety
/// `mask`, `half_a`, `half_b` must cover `ceil(n_raw/64)` words; `na_out`/`nb_out` writable.
pub unsafe fn sift_rs_par_split_batch_half(
    n_raw: u16,
    n_active: u16,
    mask: *const u64,
    half_a: *mut u64,
    half_b: *mut u64,
    na_out: *mut u16,
    nb_out: *mut u16,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let words = (n_raw as usize).div_ceil(64);
        if mask.is_null() || half_a.is_null() || half_b.is_null() || words == 0 {
            return;
        }
        let (m, ha, hb) = (
            slice::from_raw_parts(mask, words),
            slice::from_raw_parts_mut(half_a, words),
            slice::from_raw_parts_mut(half_b, words),
        );
        let (na, nb) = split_batch_mask_half(n_raw, n_active, m, ha, hb);

        sift_pg_base::guard::write_opt(na_out, na);
        sift_pg_base::guard::write_opt(nb_out, nb);
    }
}

/// Computes the capped presize slot count for `par_lpresize`.
pub fn sift_rs_par_presize_slots(
    budget: u64,
    dist_budget: u64,
    slot_entry_bytes: u64,
    n: u64,
) -> u32 {
    par_presize_slots(budget, dist_budget, slot_entry_bytes, n)
}

/// Computes `read_rows` for `src/agg/par/path_pg.c`.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_par_read_rows(
    is_table: bool,
    tid_range: bool,
    rel_rows: f64,
    rel_tuples: f64,
    prune_sel: f64,
    has_sc: bool,
    answered: f64,
    budget_rows: f64,
    rows_in_units: f64,
    fb: bool,
) -> f64 {
    par_read_rows(
        is_table,
        tid_range,
        rel_rows,
        rel_tuples,
        prune_sel,
        has_sc,
        answered,
        budget_rows,
        rows_in_units,
        fb,
    )
}

/// Computes `unnest_rows` for `src/agg/par/path_pg.c`.
#[allow(clippy::too_many_arguments)]
pub fn sift_rs_par_unnest_rows(
    fr: f64,
    has_unnest: bool,
    semi: bool,
    left: bool,
    has_stats: bool,
    mean: f64,
    null_rows: u64,
    total_rows: u64,
) -> f64 {
    par_unnest_rows(
        fr, has_unnest, semi, left, has_stats, mean, null_rows, total_rows,
    )
}

/// Computes `col_ns` for `src/agg/par/path_pg.c`.
pub fn sift_rs_par_col_ns(has_derive: bool, is_text_attr: bool, tns: f64, nns: f64) -> f64 {
    par_col_ns(has_derive, is_text_attr, tns, nns)
}

/// Computes `(scan_ms, serial_ms)` for `src/agg/par/path_pg.c`.
///
/// # Safety
/// `serial_out` must be null or writable.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_par_scan_ms(
    tups: f64,
    tq: f64,
    pr: f64,
    ns: f64,
    ens: f64,
    rr: f64,
    rscale: f64,
    groups: f64,
    cold_ns_val: f64,
    serial_out: *mut f64,
) -> f64 {
    let (scan_ms, serial_ms) =
        par_scan_and_serial_ms(tups, tq, pr, ns, ens, rr, rscale, groups, cold_ns_val);
    // SAFETY: caller guarantees `serial_out` is writable when non-null.
    unsafe { sift_pg_base::guard::write_opt(serial_out, serial_ms) };
    scan_ms
}

/// Returns `tk` (text key ns) for `scan_ms_of`.
pub fn sift_rs_par_text_key_ns(groups: f64) -> f64 {
    par_text_key_ns(groups)
}

/// Evaluates `unnest_threads_ok` eligibility (`src/agg/par/path_pg.c`).
///
/// # Safety
/// All array pointers must cover their declared lengths when non-zero.
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_par_unnest_threads_ok(
    has_unnest: bool,
    is_table: bool,
    nparts: c_int,
    group_leaf: c_int,
    pool_threads: c_int,
    elem_fn: u32,
    disallowed_flags: bool,
    naggs: c_int,
    nkeys: c_int,
    max_word_aggs: c_int,
    max_keys: c_int,
    ndims: c_int,
    dim_modes: *const u32,
    dim_disallowed: *const bool,
    key_class_ok: *const u32,
    key_disallowed: *const bool,
    agg_kinds: *const u32,
    agg_typids: *const u32,
    agg_disallowed: *const bool,
    exact_float: bool,
) -> bool {
    // SAFETY: caller provides slices covering `ndims`, `nkeys`, and `naggs`.
    unsafe {
        par_unnest_threads_ok(
            has_unnest,
            is_table,
            nparts,
            group_leaf,
            pool_threads,
            elem_fn,
            disallowed_flags,
            naggs,
            nkeys,
            max_word_aggs,
            max_keys,
            opt_slice(dim_modes, ndims.max(0) as usize),
            opt_slice(dim_disallowed, ndims.max(0) as usize),
            opt_slice(key_class_ok, nkeys.max(0) as usize),
            opt_slice(key_disallowed, nkeys.max(0) as usize),
            opt_slice(agg_kinds, naggs.max(0) as usize),
            opt_slice(agg_typids, naggs.max(0) as usize),
            opt_slice(agg_disallowed, naggs.max(0) as usize),
            exact_float,
        )
    }
}

/// Evaluates `threads_take` (`src/agg/par/path_pg.c`).
pub fn sift_rs_par_threads_take(
    has_preagg: bool,
    has_morsels: bool,
    pin_wanted: bool,
    par_wanted: bool,
    unnest_ok: bool,
    granules: f64,
    items_min: f64,
) -> bool {
    par_threads_take(
        has_preagg,
        has_morsels,
        pin_wanted,
        par_wanted,
        unnest_ok,
        granules,
        items_min,
    )
}
