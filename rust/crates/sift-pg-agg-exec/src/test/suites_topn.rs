//! Rust-backed SQL test suites for `sift._test_agg_explain`, `sift._test_topn*`,
//! `sift._test_f64_order`, and `sift._test_window_tail_tie` (`#[cfg(feature = "testing")]`).

use core::ffi::{CStr, c_char};
use core::mem::MaybeUninit;
use std::sync::Mutex;

use sift_abi::SiftErrBuf;
use sift_agg_exec::topn::tourn::{
    SiftTournSpec, SiftTournStats, SiftTournament, TopNWinRow, TournBound, TournKeyOrder,
    TournUnitKind, f64_order_i64,
};

use crate::abi::spec::CSiftAggExplainStats;
use crate::win::plan_exports::{CSiftWinZone, sift_win_tail_tie_first};

use crate::test::pg_host::{
    SiftTestPgArgs, TestResult, fc_arg, fc_bool, fc_f64, fc_i32, fc_i64, fc_string, form_tuple,
    init_srf, pg_op, pg_raise, read_bool_arr, read_i64_arr, srf_put, str_to_text_datum,
};

static LAST_TOPN_STATS: Mutex<Option<SiftTournStats>> = Mutex::new(None);

pub fn run_agg_explain(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let scenario = fc_i32(fcinfo, 0, err)?;
    let fmt = fc_string(fcinfo, 1, err)?;
    let (_, v_null, nargs) = fc_arg(fcinfo, 2, err)?;
    let verbose = nargs > 2 && !v_null && fc_bool(fcinfo, 2, err)?;
    // SAFETY: zero-initialized `CSiftAggExplainStats` is valid.
    let mut st: CSiftAggExplainStats = unsafe { MaybeUninit::zeroed().assume_init() };
    let mut workers = 4i32;
    match scenario {
        1 => {
            st.parts_scanned = 4;
            st.parts_pruned_key = 188;
            st.parts_pruned_time = 8;
            st.l0_slabs_read = 1;
            st.grans_scanned = 62;
            st.grans_pruned_zone = 410;
            st.grans_pruned_skip = 118;
            st.grans_pruned_dict = 12;
            st.grans_preagg = 48;
            st.cfilt_grans_total = 62;
            st.cfilt_grans_hit = 57;
            st.cfilt_dict = 38;
            st.cfilt_rle = 14;
            st.cfilt_forbit = 8;
            st.cfilt_fsst = 2;
            st.late_mat_saved_bytes = 19_293_798;
            st.aio_batches = 14;
            st.aio_blocks = 112;
            st.peak_mem_bytes = 2_936_012;
            st.budget_mem_bytes = 4_194_304;
            st.group_mode = c"Global accumulator".as_ptr();
        }
        2 => {
            workers = 0;
            st.scope_l2_hits = 1;
            st.scope_topk_ring_rows = 20;
            st.aio_batches = 1;
            st.aio_blocks = 3;
            st.peak_mem_bytes = 131_072;
            st.budget_mem_bytes = 4_194_304;
        }
        3 => {
            workers = 0;
            st.bm25_hits = 312;
            st.hybrid_col_grans = 4;
            st.cfilt_grans_total = 4;
            st.cfilt_grans_hit = 4;
            st.cfilt_forbit = 4;
            st.late_mat_saved_bytes = 1_258_291;
            st.aio_batches = 2;
            st.aio_blocks = 9;
            st.peak_mem_bytes = 421_888;
            st.budget_mem_bytes = 4_194_304;
        }
        _ => {
            st.parts_scanned = 6;
            st.parts_pruned_time = 194;
            st.grans_scanned = 112;
            st.grans_pruned_zone = 68;
            st.grans_pruned_skip = 84;
            st.cfilt_grans_total = 112;
            st.cfilt_grans_hit = 99;
            st.cfilt_rle = 44;
            st.cfilt_forbit = 68;
            st.sip_probes = 800_000;
            st.sip_passed = 11_200;
            st.sip_grans_pruned = 84;
            st.sip_bytes = 65_536;
            st.aio_batches = 22;
            st.aio_blocks = 240;
            st.peak_mem_bytes = 4_089_446;
            st.budget_mem_bytes = 4_194_304;
            st.spill_count = 1;
            st.spill_bytes = 1_258_291;
            st.group_mode = c"Hash table".as_ptr();
            st.fallback_reason = c"Stored aggregates skipped (join key filter on 'entity_id' cannot use the stored summary)".as_ptr();
        }
    }
    let mut a = SiftTestPgArgs {
        p0: (&st as *const CSiftAggExplainStats).cast_mut().cast(),
        n0: workers,
        b0: fmt == "json",
        b1: verbose,
        ..Default::default()
    };
    pg_op(10, &mut a, err)?;
    // SAFETY: `a.p1` is a NUL-terminated C string in `es->str->data`.
    let out = unsafe { CStr::from_ptr(a.p1.cast::<c_char>()) }.to_string_lossy();
    Ok((str_to_text_datum(&out, err)?, false))
}

pub fn run_topn(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let rsi = init_srf(fcinfo, err)?;
    let workers = fc_i32(fcinfo, 13, err)?;
    if !(1..=8).contains(&workers) {
        return Err(pg_raise(0, "1 to 8 workers", err));
    }
    let mut keys: Vec<(Vec<i64>, Vec<bool>)> = Vec::new();
    for j in 0..3 {
        let (_, isnull, _) = fc_arg(fcinfo, j, err)?;
        if !isnull {
            keys.push(read_i64_arr(fcinfo, j, err)?);
        }
    }
    let nrows = keys.first().map_or(0, |(v, _)| v.len());
    for (v, _) in &keys {
        if v.len() != nrows {
            return Err(pg_raise(0, "the key arrays differ in length", err));
        }
    }
    let (keep, _) = read_bool_arr(fcinfo, 3, err)?;
    let (descs, _) = read_bool_arr(fcinfo, 4, err)?;
    let (nfirst, _) = read_bool_arr(fcinfo, 5, err)?;
    let gran_rows = fc_i32(fcinfo, 6, err)?.max(1) as usize;
    let g_per_part = fc_i32(fcinfo, 7, err)?.max(1) as usize;
    let p_per_partn = fc_i32(fcinfo, 8, err)?.max(1) as usize;
    let l0_rows = fc_i32(fcinfo, 9, err)?.max(0) as usize;
    let unit_rows = nrows.saturating_sub(l0_rows);
    let limit = fc_i64(fcinfo, 10, err)?.max(0) as u64;
    let offset = fc_i64(fcinfo, 11, err)?.max(0) as u64;
    let with_ties = fc_bool(fcinfo, 12, err)?;
    let orders: Vec<TournKeyOrder> = (0..keys.len())
        .map(|j| TournKeyOrder {
            desc: descs.get(j).copied().unwrap_or(false),
            nulls_first: nfirst.get(j).copied().unwrap_or(false),
        })
        .collect();
    let spec = SiftTournSpec::new(&orders, offset, limit, with_ties);
    let mut t = SiftTournament::new(spec);
    let part_span = gran_rows * g_per_part;
    let partn_span = part_span * p_per_partn;
    let npartns = unit_rows.div_ceil(partn_span);
    for p in 0..npartns {
        let from = p * partn_span;
        push_range(
            &mut t,
            &keys,
            TournUnitKind::Partition,
            p as u32,
            0,
            p as u32,
            from,
            ((p + 1) * partn_span).min(unit_rows),
        );
    }
    if unit_rows < nrows {
        t.push_unit(TournUnitKind::L0Slab, 0, 0, 0, TournBound::unknown(), None);
    }
    while let Some(tok) = t.pop_unit() {
        let idx = tok.part_idx as usize;
        if tok.kind == TournUnitKind::Partition as u8 {
            for i in 0..p_per_partn {
                let from = idx * partn_span + i * part_span;
                if from >= unit_rows {
                    break;
                }
                let pidx = (idx * p_per_partn + i) as u32;
                push_range(
                    &mut t,
                    &keys,
                    TournUnitKind::Part,
                    pidx,
                    0,
                    pidx,
                    from,
                    (from + part_span).min(unit_rows),
                );
            }
        } else if tok.kind == TournUnitKind::Part as u8 {
            for i in 0..g_per_part {
                let from = idx * part_span + i * gran_rows;
                if from >= unit_rows {
                    break;
                }
                let gidx = (idx * g_per_part + i) as u32;
                push_range(
                    &mut t,
                    &keys,
                    TournUnitKind::Granule,
                    tok.part_slot,
                    gidx,
                    gidx,
                    from,
                    (from + gran_rows).min(unit_rows),
                );
            }
        } else if tok.kind == TournUnitKind::Granule as u8
            || tok.kind == TournUnitKind::L0Slab as u8
        {
            let (from, to) = if tok.kind == TournUnitKind::L0Slab as u8 {
                (unit_rows, nrows)
            } else {
                let f = idx * gran_rows;
                (f, (f + gran_rows).min(unit_rows))
            };
            for r in from..to {
                if !keep.get(r).copied().unwrap_or(true) {
                    continue;
                }
                let mut row = TopNWinRow {
                    tid: r as u64,
                    ..Default::default()
                };
                for (j, (vals, nulls)) in keys.iter().enumerate() {
                    if nulls[r] {
                        row.nulls |= 1u8 << j;
                    } else {
                        row.key[j] = vals[r];
                    }
                }
                t.offer(row);
            }
        }
    }
    let st = t.stats();
    if let Ok(mut guard) = LAST_TOPN_STATS.lock() {
        *guard = Some(st);
    }
    let winners = t.finish();
    for (i, w) in winners.iter().enumerate() {
        let row = [(i + 1) as u64, w.tid + 1];
        srf_put(rsi, &row, &[false, false], err)?;
    }
    Ok((0, false))
}

fn push_range(
    t: &mut SiftTournament,
    keys: &[(Vec<i64>, Vec<bool>)],
    kind: TournUnitKind,
    part_slot: u32,
    local_g: u32,
    idx: u32,
    from: usize,
    to: usize,
) {
    let b0 = range_bound(keys, 0, from, to);
    let b1 = (keys.len() > 1).then(|| range_bound(keys, 1, from, to));
    t.push_unit(kind, part_slot, local_g, idx, b0, b1);
}

fn range_bound(keys: &[(Vec<i64>, Vec<bool>)], col: usize, from: usize, to: usize) -> TournBound {
    let mut b = TournBound {
        min: i64::MAX,
        max: i64::MIN,
        has_null: false,
        all_null: true,
        known: true,
    };
    let (vals, nulls) = &keys[col];
    for r in from..to {
        if nulls[r] {
            b.has_null = true;
        } else {
            b.all_null = false;
            b.min = b.min.min(vals[r]);
            b.max = b.max.max(vals[r]);
        }
    }
    b
}

pub fn run_topn_stats(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let st = LAST_TOPN_STATS
        .lock()
        .ok()
        .and_then(|g| *g)
        .unwrap_or_default();
    let vals = [
        st.partitions_pruned,
        st.parts_pruned,
        st.granules_pruned,
        st.granules_scanned,
        u64::from(st.early_terminated),
    ];
    let nulls = [false; 5];
    Ok((form_tuple(fcinfo, &vals, &nulls, err)?, false))
}

pub fn run_f64_order(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let f = fc_f64(fcinfo, 0, err)?;
    Ok((f64_order_i64(f) as u64, false))
}

pub fn run_window_tail_tie(
    fcinfo: *mut sift_abi::HostCallInfo,
    err: *mut SiftErrBuf,
) -> TestResult<(u64, bool)> {
    let (vals, nulls) = read_i64_arr(fcinfo, 0, err)?;
    let gr = fc_i32(fcinfo, 1, err)?;
    if vals.is_empty() || gr <= 0 {
        return Err(pg_raise(
            0,
            "at least one row and a granule of at least one row",
            err,
        ));
    }
    let gr = gr as usize;
    let ng = vals.len().div_ceil(gr);
    let mut zones = Vec::with_capacity(ng);
    for g in 0..ng {
        let to = vals.len().min((g + 1) * gr);
        let mut z = CSiftWinZone {
            min: i64::MAX,
            max: i64::MIN,
            has_null: false,
            all_null: true,
        };
        for r in (g * gr)..to {
            z.has_null |= nulls[r];
            z.all_null &= nulls[r];
            if !nulls[r] {
                z.min = z.min.min(vals[r]);
                z.max = z.max.max(vals[r]);
            }
        }
        zones.push(z);
    }
    // SAFETY: `zones` covers `ng` valid `CSiftWinZone` entries.
    let idx = unsafe { sift_win_tail_tie_first(zones.as_ptr(), ng as u32) };
    Ok((u64::from(idx), false))
}
