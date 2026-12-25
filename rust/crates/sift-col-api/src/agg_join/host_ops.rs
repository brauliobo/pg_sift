//! Pure-Rust helpers for `src/agg/join/host.c`:
//! connected-index found-proof key filtering, lookup-read stat accumulation,
//! and batch-puller / residual-filter bitmask helpers.

/// Maximum unkept changed keys probed against the parent heap before falling back.
pub const FOUND_MAX_PROBES: u32 = 2048;

/// Returns whether a scan spec/fact can use connected-index existence proofs.
#[inline]
pub const fn found_serves(
    has_index: bool,
    has_conn_ops: bool,
    is_rows: bool,
    is_unnest: bool,
    has_resid: bool,
) -> bool {
    has_index && has_conn_ops && !is_rows && !is_unnest && !has_resid
}

/// Checks whether every payload column matches the key column for planned proof eligibility.
pub fn found_pay_cols_match(pcols: &[i16], kcol0: i16) -> bool {
    pcols.iter().all(|&p| p == kcol0)
}

/// Collects unkept changed keys that need parent heap verification into `probe_out`.
///
/// Returns `Some(nprobe)` if within [`FOUND_MAX_PROBES`], or `None` if too many keys changed.
pub fn found_collect_probes(keys: &[i64], kept: &[bool], probe_out: &mut [i64]) -> Option<u32> {
    let n = keys.len().min(kept.len());
    let mut np = 0u32;
    for i in 0..n {
        if !kept[i] {
            if np >= FOUND_MAX_PROBES {
                return None;
            }
            if (np as usize) < probe_out.len() {
                probe_out[np as usize] = keys[i];
            }
            np += 1;
        }
    }
    Some(np)
}

/// Builds the list of present keys from `changed` keys (`kept[i]` or `probed_ok[j]`).
pub fn found_filter_present(
    keys: &[i64],
    kept: &[bool],
    probed_ok: &[bool],
    present_out: &mut [i64],
) -> u32 {
    let n = keys.len().min(kept.len());
    let mut j = 0usize;
    let mut out_n = 0usize;
    for i in 0..n {
        let keep = if kept[i] {
            true
        } else {
            let ok = probed_ok.get(j).copied().unwrap_or(false);
            j += 1;
            ok
        };
        if keep && out_n < present_out.len() {
            present_out[out_n] = keys[i];
            out_n += 1;
        }
    }
    out_n as u32
}

/// Accumulates `SiftLookupReads` counters from one `PlanState` node's instrumentation.
#[allow(clippy::too_many_arguments)]
pub fn accum_lookup_reads(
    is_table_or_index_scan: bool,
    is_index_scan: bool,
    ntuples: f64,
    nfiltered1: f64,
    nfiltered2: f64,
    nloops: f64,
    read: &mut f64,
    loaded: &mut f64,
    index_scans: &mut f64,
) {
    if is_table_or_index_scan {
        *read += ntuples + nfiltered1 + nfiltered2;
        *loaded += ntuples;
    }
    if is_index_scan {
        *index_scans += nloops;
    }
}

/// Computes the active-row bitmask word `w` for a `SiftPipeBatch` of `nrows` rows.
#[inline]
pub const fn batch_active_word(
    all_active: bool,
    mask_word: u64,
    w: u32,
    nwords: u32,
    nrows: u16,
) -> u64 {
    if !all_active {
        return mask_word;
    }
    let rem = (nrows & 63) as u32;
    if w + 1 < nwords || rem == 0 {
        !0u64
    } else {
        (1u64 << rem) - 1
    }
}
