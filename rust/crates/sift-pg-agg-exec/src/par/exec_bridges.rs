use crate::common::opt_slice;
use core::ffi::c_int;
use core::slice;
use sift_agg_exec::par::exec::{
    ParScanAndSerialMsArgs, ParUnnestThreadsOkArgs, RadixOutRec, UnitZoneEntry,
    apply_int_qual_mask, par_scan_and_serial_ms, par_unnest_threads_ok, radix_test_gen_row,
    radix_test_verify, radix_test_wide_key, reduce_unit_zones, sort_and_reindex_stream_units,
    split_batch_mask_half,
};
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
pub fn sift_rs_radix_test_gen_row(
    seed: u64,
    groups: u32,
    mode: u32,
    r: u64,
    id_out: &mut u64,
    v_out: &mut i64,
    d_out: &mut u64,
) {
    let row = radix_test_gen_row(seed, groups, mode, r);

    *id_out = row.id;
    *v_out = row.v;
    *d_out = row.d;
}
pub unsafe fn sift_rs_radix_test_wide_key(id: u64, buf_out: *mut u8, nulls_out: &mut u64) {
    let (buf, nulls) = radix_test_wide_key(id);
    unsafe {
        if !buf_out.is_null() {
            slice::from_raw_parts_mut(buf_out, 24).copy_from_slice(&buf);
        }
        *nulls_out = nulls;
    }
}
pub fn sift_rs_radix_test_verify(
    seed: u64,
    groups: u32,
    mode: u32,
    nrows: u32,
    n_parts: u32,
    total_rows_scanned: u64,
    recs: &[CRadixOutRec],
) -> i64 {
    let mut got: Vec<RadixOutRec> = recs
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
#[derive(Debug)]
pub struct SiftRsParApplyIntQualArgs {
    pub n: u32,
    pub active: *mut u64,
    pub isnull: *const bool,
    pub tag: *const u8,
    pub ivals: *const i64,
    pub op: u32,
    pub ival: i64,
    pub nact_out: *mut u32,
}
pub unsafe fn sift_rs_par_apply_int_qual(
    SiftRsParApplyIntQualArgs {
        n,
        active,
        isnull,
        tag,
        ivals,
        op,
        ival,
        nact_out,
    }: SiftRsParApplyIntQualArgs,
) -> bool {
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
pub unsafe fn sift_rs_par_reduce_unit_zones(
    zones: &[UnitZoneEntry],

    desc: bool,
    nulls_first: bool,
    best_out: *mut i64,
) -> bool {
    unsafe {
        let entries = zones;
        let Some(best) = reduce_unit_zones(entries, desc, nulls_first) else {
            return false;
        };
        sift_pg_base::guard::write_opt(best_out, best);
        true
    }
}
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
    let (s, d) = unsafe {
        (
            slice::from_raw_parts(src, total),
            slice::from_raw_parts_mut(dst, total),
        )
    };
    sort_and_reindex_stream_units(s, d, stride, n, desc);
}
pub unsafe fn sift_rs_par_split_batch_half(
    n_raw: u16,
    n_active: u16,
    mask: *const u64,
    half_a: *mut u64,
    half_b: *mut u64,
    na_out: *mut u16,
    nb_out: *mut u16,
) {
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
#[derive(Debug)]
pub struct SiftRsParScanMsArgs {
    pub tups: f64,
    pub tq: f64,
    pub pr: f64,
    pub ns: f64,
    pub ens: f64,
    pub rr: f64,
    pub rscale: f64,
    pub groups: f64,
    pub cold_ns_val: f64,
    pub serial_out: *mut f64,
}
pub unsafe fn sift_rs_par_scan_ms(
    SiftRsParScanMsArgs {
        tups,
        tq,
        pr,
        ns,
        ens,
        rr,
        rscale,
        groups,
        cold_ns_val,
        serial_out,
    }: SiftRsParScanMsArgs,
) -> f64 {
    let (scan_ms, serial_ms) = par_scan_and_serial_ms(ParScanAndSerialMsArgs {
        tups,
        tq,
        pr,
        ns,
        ens,
        rr,
        rscale,
        groups,
        cold_ns_val,
    });
    unsafe { sift_pg_base::guard::write_opt(serial_out, serial_ms) };
    scan_ms
}
#[derive(Debug)]
pub struct SiftRsParUnnestThreadsOkArgs {
    pub has_unnest: bool,
    pub is_table: bool,
    pub nparts: c_int,
    pub group_leaf: c_int,
    pub pool_threads: c_int,
    pub elem_fn: u32,
    pub disallowed_flags: bool,
    pub naggs: c_int,
    pub nkeys: c_int,
    pub max_word_aggs: c_int,
    pub max_keys: c_int,
    pub ndims: c_int,
    pub dim_modes: *const u32,
    pub dim_disallowed: *const bool,
    pub key_class_ok: *const u32,
    pub key_disallowed: *const bool,
    pub agg_kinds: *const u32,
    pub agg_typids: *const u32,
    pub agg_disallowed: *const bool,
    pub exact_float: bool,
}
pub unsafe fn sift_rs_par_unnest_threads_ok(
    SiftRsParUnnestThreadsOkArgs {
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
        ndims,
        dim_modes,
        dim_disallowed,
        key_class_ok,
        key_disallowed,
        agg_kinds,
        agg_typids,
        agg_disallowed,
        exact_float,
    }: SiftRsParUnnestThreadsOkArgs,
) -> bool {
    unsafe {
        par_unnest_threads_ok(ParUnnestThreadsOkArgs {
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
            dim_modes: opt_slice(dim_modes, ndims.max(0) as usize),
            dim_disallowed: opt_slice(dim_disallowed, ndims.max(0) as usize),
            key_classes: opt_slice(key_class_ok, nkeys.max(0) as usize),
            key_disallowed: opt_slice(key_disallowed, nkeys.max(0) as usize),
            agg_kinds: opt_slice(agg_kinds, naggs.max(0) as usize),
            agg_typids: opt_slice(agg_typids, naggs.max(0) as usize),
            agg_disallowed: opt_slice(agg_disallowed, naggs.max(0) as usize),
            exact_float,
        })
    }
}
