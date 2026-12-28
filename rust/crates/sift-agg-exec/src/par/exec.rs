//! Safe Rust helpers drained from `src/agg/par/{radix_test,pin_pg,node_pg_ext,path_pg,exec_pg_ext,threads_pg}.c`.

use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_abi::col::SIFT_COLTAG_UNKNOWN;
use sift_abi::hash::SIFT_FIB64;
use sift_abi::hash::splitmix64;
const WIDE_KEY_XOR: u64 = 0xABCD_EF01_2345_6789;
const MODE_DISTINCT: u32 = 2;
const MODE_UNGROUPED: u32 = 3;

const DICT_MAX: f64 = 65_536.0;
const COLD_GROUPS: f64 = 400_000.0;

/// One deterministically generated radix-test row (`Gen` in `src/agg/par/radix_test.c`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RadixGenRow {
    pub id: u64,
    pub v: i64,
    pub d: u64,
}

/// Generates deterministic test row `r` for `sift_test_radix_par`.
#[inline]
pub const fn radix_test_gen_row(seed: u64, groups: u32, mode: u32, r: u64) -> RadixGenRow {
    let x = splitmix64(seed.wrapping_add(r.wrapping_mul(SIFT_FIB64)));
    let y = splitmix64(x);
    let g = groups as u64;
    let id = (x % g) + 1;
    let shift = ((x >> 40) % 40) as u32;
    let v = (y as i64) >> shift;
    let d = if mode == MODE_UNGROUPED {
        (y % (g * 4)) + 1
    } else {
        ((y >> 7) % 50) + 1
    };
    RadixGenRow { id, v, d }
}

/// Builds the 24-byte wide key and null mask for `id` in `radix_test.c`.
#[inline]
pub fn radix_test_wide_key(id: u64) -> ([u8; 24], u64) {
    let b = id.wrapping_mul(SIFT_FIB64);
    let c = id ^ WIDE_KEY_XOR;
    let mut buf = [0u8; 24];
    buf[0..8].copy_from_slice(&id.to_ne_bytes());
    buf[8..16].copy_from_slice(&b.to_ne_bytes());
    buf[16..24].copy_from_slice(&c.to_ne_bytes());
    let nulls = if id.is_multiple_of(5) { 5 } else { 0 };
    (buf, nulls)
}

/// Reference output record collected in `radix_test.c`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RadixOutRec {
    pub id: u64,
    pub cnt: i64,
    pub sum: i64,
    pub mn: i64,
    pub mx: i64,
    pub s_n: i64,
    pub s_lo: u64,
    pub s_hi: i64,
    pub dist: u64,
    pub key_ok: bool,
}

/// Verifies collected parallel radix output records against the deterministic reference.
pub fn radix_test_verify(
    seed: u64,
    groups: u32,
    mode: u32,
    nrows: u32,
    n_parts: u32,
    total_rows_scanned: u64,
    got: &mut [RadixOutRec],
) -> i64 {
    let n = nrows as usize;
    let mut rows: Vec<RadixGenRow> = (0..n)
        .map(|r| {
            let mut g = radix_test_gen_row(seed, groups, mode, r as u64);
            if mode == MODE_UNGROUPED {
                g.id = 0;
            }
            g
        })
        .collect();
    sift_host::sort::sort_unstable_by(&mut rows[..], &mut |a, b| {
        a.id.cmp(&b.id).then_with(|| a.d.cmp(&b.d))
    });

    let bad = if mode == MODE_UNGROUPED {
        let total: i64 = got.iter().map(|r| r.cnt).sum();
        let mut expect: i64 = 0;
        for i in 0..n {
            if i == 0 || rows[i].d != rows[i - 1].d {
                expect += 1;
            }
        }
        i64::from(total != expect) + i64::from(got.len() != n_parts as usize)
    } else {
        sift_host::sort::sort_unstable_by_key(&mut got[..], |r| r.id);
        let mut bad: i64 = 0;
        let mut j: usize = 0;
        let distinct = mode == MODE_DISTINCT;
        let mut lo = 0usize;
        while lo < n {
            let mut hi = lo;
            while hi < n && rows[hi].id == rows[lo].id {
                hi += 1;
            }
            if j < got.len() && got[j].id == rows[lo].id {
                let o = &got[j];
                j += 1;
                let mut sum: i64 = 0;
                let mut mn = i64::MAX;
                let mut mx = i64::MIN;
                let mut wide: i128 = 0;
                let mut dist: u64 = 0;
                for i in lo..hi {
                    sum = sum.wrapping_add(rows[i].v);
                    mn = mn.min(rows[i].v);
                    mx = mx.max(rows[i].v);
                    wide = wide.wrapping_add((rows[i].v as i128) << 40);
                    if i == lo || rows[i].d != rows[i - 1].d {
                        dist += 1;
                    }
                }
                let cnt = (hi - lo) as i64;
                let ok = o.key_ok
                    && o.cnt == cnt
                    && o.sum == sum
                    && o.mn == mn
                    && o.mx == mx
                    && o.s_n == cnt
                    && o.s_lo == (wide as u64)
                    && o.s_hi == ((wide >> 64) as i64)
                    && (!distinct || o.dist == dist);
                if !ok {
                    bad += 1;
                }
            } else {
                bad += 1;
            }
            lo = hi;
        }
        bad + (got.len() - j) as i64
    };
    bad + i64::from(total_rows_scanned != nrows as u64)
}

/// Extracts active row indices from bitset `active` into `out[..]` (`u16` indices).
pub fn extract_active_u16(n: u32, active: &[u64], out: &mut [u16]) -> u32 {
    let words = (n as usize).div_ceil(64).min(active.len());
    let mut count = 0usize;
    for (w, &word) in active.iter().enumerate().take(words) {
        let mut bits = word;
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let r = (w as u32) * 64 + tz;
            if r < n && count < out.len() {
                out[count] = r as u16;
                count += 1;
            }
            bits &= bits - 1;
        }
    }
    count as u32
}

/// Evaluates an integer comparison `v <op> ival`.
#[inline]
pub const fn cmp_i64(op: u32, v: i64, ival: i64) -> bool {
    match op as i32 {
        SCMP_EQ => v == ival,
        SCMP_NE => v != ival,
        SCMP_LT => v < ival,
        SCMP_LE => v <= ival,
        SCMP_GT => v > ival,
        SCMP_GE => v >= ival,
        _ => false,
    }
}

/// Applies an integer `ParQual` over the active bitset (`par_quals_apply` int branch).
///
/// Returns `None` if an out-of-line value tag requires serial fallback; else `Some(new_nact)`.
pub fn apply_int_qual_mask(
    n: u32,
    active: &mut [u64],
    isnull: &[bool],
    tag: Option<&[u8]>,
    ivals: &[i64],
    op: u32,
    ival: i64,
) -> Option<u32> {
    let words = (n as usize).div_ceil(64).min(active.len());
    let mut nact = 0u32;
    for (w, word) in active.iter_mut().enumerate().take(words) {
        let mut bits = *word;
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let r = w * 64 + (tz as usize);
            bits &= bits - 1;
            if r >= n as usize {
                *word &= !(1u64 << tz);
                continue;
            }
            if isnull[r] {
                if let Some(tags) = tag
                    && tags[r] != SIFT_COLTAG_UNKNOWN
                {
                    return None;
                }
                *word &= !(1u64 << tz);
            } else if !cmp_i64(op, ivals[r], ival) {
                *word &= !(1u64 << tz);
            }
        }
        nact += word.count_ones();
    }
    Some(nact)
}

/// C-ABI mirror of `SiftUnitZone` (`src/core/scan_types.h`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct UnitZoneEntry {
    pub min: i64,
    pub max: i64,
    pub rows: u32,
    pub nnull: u32,
    pub loose: u32,
    pub lmin: i64,
    pub lmax: i64,
    pub exact: bool,
    pub vals: bool,
}

/// Reduces a slice of granule zones into a single unit-level best bound (`write_page`).
pub fn reduce_unit_zones(zones: &[UnitZoneEntry], desc: bool, nulls_first: bool) -> Option<i64> {
    let mut have = false;
    let mut best = if desc { i64::MIN } else { i64::MAX };
    for z in zones {
        if !z.exact || (nulls_first && z.nnull > 0) {
            return None;
        }
        if z.vals {
            let cand = if desc { z.max } else { z.min };
            best = if have {
                if desc { best.max(cand) } else { best.min(cand) }
            } else {
                cand
            };
            have = true;
        }
        if z.loose > 0 {
            let cand = if desc { z.lmax } else { z.lmin };
            best = if have {
                if desc { best.max(cand) } else { best.min(cand) }
            } else {
                cand
            };
            have = true;
        }
    }
    have.then_some(best)
}

#[derive(Debug)]
pub struct StreamUnitsArenaCapArgs {
    pub zord: bool,
    pub has_hdr: bool,
    pub part_ref_bytes: usize,
    pub hov: usize,
    pub budget: usize,
    pub fixed_base: usize,
    pub plan_window: usize,
    pub blcksz: usize,
    pub max_arena: usize,
}
/// Computes the spool arena capacity for `sift_agg_par_stream_units`.
pub const fn stream_units_arena_cap(
    StreamUnitsArenaCapArgs {
        zord,
        has_hdr,
        part_ref_bytes,
        hov,
        budget,
        fixed_base,
        plan_window,
        blcksz,
        max_arena,
    }: StreamUnitsArenaCapArgs,
) -> usize {
    if !zord || blcksz == 0 {
        return blcksz;
    }
    let raw = if has_hdr {
        if part_ref_bytes > hov {
            part_ref_bytes - hov
        } else {
            blcksz
        }
    } else {
        let mn = fixed_base.saturating_add(plan_window).saturating_add(hov);
        let sp = budget.saturating_sub(mn);
        let quarter = sp / 4;
        if quarter < max_arena {
            quarter
        } else {
            max_arena
        }
    };
    let aligned = (raw / blcksz) * blcksz;
    if aligned > blcksz { aligned } else { blcksz }
}

/// Sorts packed `[UnitRecHdr (16 B) | SiftParPartHdr (16 B) | rest]` records by zone
/// order and rewrites each record's `start` field sequentially in `dst`.
///
/// `src` and `dst` must both have length `nrefs * stride` where `stride >= 32`.
pub fn sort_and_reindex_stream_units(
    src: &[u8],
    dst: &mut [u8],
    stride: usize,
    nrefs: usize,
    desc: bool,
) {
    if nrefs == 0 || stride < 32 || src.len() < nrefs * stride || dst.len() < nrefs * stride {
        return;
    }
    let mut items: Vec<(u32, u32, i64)> = Vec::with_capacity(nrefs);
    for i in 0..nrefs {
        let off = i * stride;
        let known = u32::from_ne_bytes([src[off + 4], src[off + 5], src[off + 6], src[off + 7]]);
        let best_val = i64::from_ne_bytes([
            src[off + 8],
            src[off + 9],
            src[off + 10],
            src[off + 11],
            src[off + 12],
            src[off + 13],
            src[off + 14],
            src[off + 15],
        ]);
        items.push((i as u32, known, best_val));
    }
    sift_host::sort::sort_unstable_by(&mut items[..], &mut |a, b| {
        if a.1 != b.1 {
            return a.1.cmp(&b.1);
        }
        if a.1 != 0 && a.2 != b.2 {
            return if desc { b.2.cmp(&a.2) } else { a.2.cmp(&b.2) };
        }
        a.0.cmp(&b.0)
    });
    let mut start = 0u32;
    for (out_i, &(orig_idx, _, _)) in items.iter().enumerate() {
        let s_off = (orig_idx as usize) * stride;
        let d_off = out_i * stride;
        dst[d_off..d_off + stride].copy_from_slice(&src[s_off..s_off + stride]);
        dst[d_off..d_off + 4].copy_from_slice(&start.to_ne_bytes());
        let ngran = u32::from_ne_bytes([
            src[s_off + 16],
            src[s_off + 17],
            src[s_off + 18],
            src[s_off + 19],
        ]);
        start = start.wrapping_add(ngran);
    }
}

/// Splits an active bitset `mask` into two halves (`a`, `b`) for `batch_to_local` OOM splitting.
pub fn split_batch_mask_half(
    n_raw: u16,
    n_active: u16,
    mask: &[u64],
    half_a: &mut [u64],
    half_b: &mut [u64],
) -> (u16, u16) {
    for w in half_a.iter_mut() {
        *w = 0;
    }
    for w in half_b.iter_mut() {
        *w = 0;
    }
    let split_at = (n_active as u32).div_ceil(2);
    let words = (n_raw as usize).div_ceil(64).min(mask.len());
    let mut seen = 0u32;
    let mut na = 0u16;
    let mut nb = 0u16;
    for (w, &bits_in) in mask.iter().enumerate().take(words) {
        let mut bits = bits_in;
        while bits != 0 {
            let tz = bits.trailing_zeros();
            let r = w * 64 + (tz as usize);
            bits &= bits - 1;
            if r >= n_raw as usize {
                continue;
            }
            if seen < split_at {
                half_a[w] |= 1u64 << tz;
                na += 1;
            } else {
                half_b[w] |= 1u64 << tz;
                nb += 1;
            }
            seen += 1;
        }
    }
    (na, nb)
}

/// Computes the capped presize slot count for `par_lpresize`.
#[inline]
pub const fn par_presize_slots(
    budget: u64,
    dist_budget: u64,
    slot_entry_bytes: u64,
    n: u64,
) -> u32 {
    if budget <= dist_budget || slot_entry_bytes == 0 {
        return 0;
    }
    let rm = (budget - dist_budget) / 4 / slot_entry_bytes;
    let m = if n < rm { n } else { rm };
    if m > u32::MAX as u64 {
        u32::MAX
    } else {
        m as u32
    }
}

#[derive(Debug)]
pub struct ParReadRowsArgs {
    pub is_table: bool,
    pub tid_range: bool,
    pub rel_rows: f64,
    pub rel_tuples: f64,
    pub prune_sel: f64,
    pub has_sc: bool,
    pub answered: f64,
    pub budget_rows: f64,
    pub rows_in_units: f64,
    pub fb: bool,
}
/// Computes parallel `read_rows` estimate (`src/agg/par/path_pg.c`).
#[inline]
pub fn par_read_rows(
    ParReadRowsArgs {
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
    }: ParReadRowsArgs,
) -> f64 {
    if is_table {
        let pr = rel_tuples * prune_sel;
        return if tid_range { pr } else { rel_rows.max(pr) };
    }
    if !has_sc {
        return rel_rows.max(rel_tuples * prune_sel);
    }
    if fb && answered > 0.0 {
        return rel_rows.max(budget_rows);
    }
    if !fb && answered > 0.0 {
        return rows_in_units;
    }
    rel_rows.max(rows_in_units)
}

#[derive(Debug)]
pub struct ParUnnestRowsArgs {
    pub fr: f64,
    pub has_unnest: bool,
    pub semi: bool,
    pub left: bool,
    pub has_stats: bool,
    pub mean: f64,
    pub null_rows: u64,
    pub total_rows: u64,
}
/// Computes `unnest_rows` estimate (`src/agg/par/path_pg.c`).
#[inline]
pub fn par_unnest_rows(
    ParUnnestRowsArgs {
        fr,
        has_unnest,
        semi,
        left,
        has_stats,
        mean,
        null_rows,
        total_rows,
    }: ParUnnestRowsArgs,
) -> f64 {
    if !has_unnest || semi {
        return fr;
    }
    let pr = if has_stats && total_rows > 0 {
        let mn = mean * (1.0 - (null_rows as f64) / (total_rows as f64));
        if left { mn.max(1.0) } else { mn.max(0.0) }
    } else {
        2.0
    };
    fr * pr
}

/// Computes per-column scan nanoseconds (`col_ns` in `src/agg/par/path_pg.c`).
#[inline]
pub const fn par_col_ns(has_derive: bool, is_text_attr: bool, tns: f64, nns: f64) -> f64 {
    (if has_derive { 40.0 } else { 0.0 }) + (if is_text_attr { tns } else { nns })
}

#[derive(Debug)]
pub struct ParScanAndSerialMsArgs {
    pub tups: f64,
    pub tq: f64,
    pub pr: f64,
    pub ns: f64,
    pub ens: f64,
    pub rr: f64,
    pub rscale: f64,
    pub groups: f64,
    pub cold_ns_val: f64,
}
/// Combines scan cost components into `scan_ms` and `serial_ms` (`path_pg.c`).
#[inline]
pub fn par_scan_and_serial_ms(
    ParScanAndSerialMsArgs {
        tups,
        tq,
        pr,
        ns,
        ens,
        rr,
        rscale,
        groups,
        cold_ns_val,
    }: ParScanAndSerialMsArgs,
) -> (f64, f64) {
    let rms = rr * 2000.0 / 1e6 * rscale;
    let scan_ms = (tups * (15.0 + tq) + pr * (ns + ens)) / 1e6 + rms;
    let serial_ms = scan_ms
        + if groups >= COLD_GROUPS {
            pr * cold_ns_val / 1e6
        } else {
            0.0
        };
    (scan_ms, serial_ms)
}

/// Returns `tk` (text key ns) for `scan_ms_of`.
#[inline]
pub const fn par_text_key_ns(groups: f64) -> f64 {
    if groups <= DICT_MAX { 30.0 } else { 40.0 }
}

#[derive(Debug)]
pub struct ParUnnestThreadsOkArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub has_unnest: bool,
    pub is_table: bool,
    pub nparts: i32,
    pub group_leaf: i32,
    pub pool_threads: i32,
    pub elem_fn: u32,
    pub disallowed_flags: bool,
    pub naggs: i32,
    pub nkeys: i32,
    pub max_word_aggs: i32,
    pub max_keys: i32,
    pub dim_modes: &'a0 [u32],
    pub dim_disallowed: &'a1 [bool],
    pub key_classes: &'a2 [u32],
    pub key_disallowed: &'a3 [bool],
    pub agg_kinds: &'a4 [u32],
    pub agg_typids: &'a5 [u32],
    pub agg_disallowed: &'a6 [bool],
    pub exact_float: bool,
}
/// Evaluates `unnest_threads_ok` eligibility (`src/agg/par/path_pg.c`).
pub fn par_unnest_threads_ok(
    ParUnnestThreadsOkArgs {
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
        dim_modes,
        dim_disallowed,
        key_classes,
        key_disallowed,
        agg_kinds,
        agg_typids,
        agg_disallowed,
        exact_float,
    }: ParUnnestThreadsOkArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    // SAGG_E_UNNEST=0, RECORDSET=1, OBJECT_KEYS=4, MEMBERS=6, EACH=7, EACH_TEXT=8
    const FN_OK: [u32; 6] = [0, 1, 4, 6, 7, 8];
    // SAGG_J_INNER_EQUI=1, SAGG_J_LEFT_EQUI=2
    use sift_abi::agg::SAGG_AVG;
    use sift_abi::agg::SAGG_COUNT;
    use sift_abi::agg::SAGG_COUNT_STAR;
    use sift_abi::agg::SAGG_SUM;
    use sift_abi::pg::FLOAT8OID;
    use sift_abi::pg::INT2OID;
    use sift_abi::pg::INT4OID;
    use sift_abi::pg::INT8OID;
    use sift_abi::pg::NUMERICOID;

    if !has_unnest || is_table || nparts != 0 || group_leaf < 0 || pool_threads < 2 {
        return false;
    }
    if !FN_OK.contains(&elem_fn) || disallowed_flags {
        return false;
    }
    if naggs < 0 || (naggs == 0 && nkeys == 0) || naggs > max_word_aggs || nkeys > max_keys {
        return false;
    }
    for (&m, &bad) in dim_modes.iter().zip(dim_disallowed.iter()) {
        if (m != 1 && m != 2) || bad {
            return false;
        }
    }
    for (&cls_ok, &bad) in key_classes.iter().zip(key_disallowed.iter()) {
        if cls_ok == 0 || bad {
            return false;
        }
    }
    for ((&k, &typid), &bad) in agg_kinds
        .iter()
        .zip(agg_typids.iter())
        .zip(agg_disallowed.iter())
    {
        if bad {
            return false;
        }
        if k == SAGG_COUNT_STAR {
            continue;
        }
        if typid == NUMERICOID || (k != SAGG_COUNT && k != SAGG_SUM && k != SAGG_AVG) {
            return false;
        }
        if (k == SAGG_SUM || k == SAGG_AVG)
            && ((typid == FLOAT8OID && exact_float)
                || (typid != FLOAT8OID && typid != INT8OID && typid != INT4OID && typid != INT2OID))
        {
            return false;
        }
    }
    true
}

/// Computes `sift_agg_par_threads_share` / `threads_take` condition.
#[inline]
pub const fn par_threads_take(
    has_preagg: bool,
    has_morsels: bool,
    pin_wanted: bool,
    par_wanted: bool,
    unnest_ok: bool,
    granules: f64,
    items_min: f64,
) -> bool {
    if has_preagg || !has_morsels {
        return false;
    }
    (pin_wanted && granules >= 2.0) || ((par_wanted || unnest_ok) && granules >= items_min)
}

/// Computes `par_qual_int_types_ok` (`src/agg/par/pin_pg.c`).
#[inline]
pub const fn par_qual_int_types_ok(var_oid: u32, const_oid: u32) -> bool {
    use sift_abi::pg::DATEOID;
    use sift_abi::pg::INT2OID;
    use sift_abi::pg::INT4OID;
    use sift_abi::pg::INT8OID;
    use sift_abi::pg::TIMESTAMPOID;
    use sift_abi::pg::TIMESTAMPTZOID;
    let var_int = var_oid == INT2OID || var_oid == INT4OID || var_oid == INT8OID;
    let const_int = const_oid == INT2OID || const_oid == INT4OID || const_oid == INT8OID;
    let var_time = var_oid == DATEOID || var_oid == TIMESTAMPOID || var_oid == TIMESTAMPTZOID;
    if var_int {
        const_int
    } else if var_time {
        const_oid == var_oid
    } else {
        false
    }
}
