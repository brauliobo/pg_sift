//! Rust-backed SQL test suites for `sift._test_agg_explain`, `sift._test_topn*`,
//! `sift._test_f64_order`, and `sift._test_window_tail_tie` (`#[cfg(feature = "testing")]`).

use core::ffi::{CStr, c_char};
use core::mem::MaybeUninit;
use std::sync::Mutex;

use crate::abi::spec::CSiftAggExplainStats;
use crate::host::{
    sift_rs_tourn_create, sift_rs_tourn_drop, sift_rs_tourn_expand_end, sift_rs_tourn_finish,
    sift_rs_tourn_merge, sift_rs_tourn_next, sift_rs_tourn_offer, sift_rs_tourn_pop_step,
    sift_rs_tourn_push, sift_rs_tourn_stats,
};
use crate::shared::plan::order_tournament::SiftRsTournament;
use crate::win::plan_exports::{CSiftWinZone, sift_win_tail_tie_first};
use core::ptr;
use sift_abi::SiftErrBuf;
use sift_agg_exec::topn::tourn::{TournUnitKind, f64_order_i64};
use sift_planner::tourn_sched::{
    SiftTopNSchedTok, SiftTopNWinRow, SiftTournBound, SiftTournKey, SiftTournSpec, SiftTournStats,
};

use crate::test::pg::SiftTestPgArgs;
use crate::test::pg::TestResult;
use crate::test::pg::fc_arg;
use crate::test::pg::fc_bool;
use crate::test::pg::fc_f64;
use crate::test::pg::fc_i32;
use crate::test::pg::fc_i64;
use crate::test::pg::fc_string;
use crate::test::pg::form_tuple;
use crate::test::pg::init_srf;
use crate::test::pg::pg_op;
use crate::test::pg::pg_raise;
use crate::test::pg::read_bool_arr;
use crate::test::pg::read_i64_arr;
use crate::test::pg::srf_put;
use crate::test::pg::str_to_text_datum;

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
        p0: (&raw const st).cast_mut().cast(),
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
    let frontier = fc_bool(fcinfo, 14, err)?;
    let mut spec = SiftTournSpec {
        nkeys: keys.len() as u8,
        offset,
        limit,
        with_ties,
        ..Default::default()
    };
    for j in 0..keys.len() {
        spec.keys[j] = SiftTournKey {
            desc: descs[j],
            nulls_first: nfirst[j],
        };
    }
    let budget = crate::test::pg::pg_work_mem_kb(err)? as u64 * 256;
    let mut pool = Vec::new();
    let workers = workers as usize;
    let mut theta = 0;
    let part_span = gran_rows * g_per_part;
    let partn_span = part_span * p_per_partn;
    let mut st = SiftTournStats::default();
    // SAFETY: worker handles own their tournaments until all winners have been read.
    unsafe {
        for _ in 0..workers {
            let mut t = ptr::null_mut();
            check_status(sift_rs_tourn_create(&spec, budget, &mut t, err))?;
            pool.push(Worker(t));
        }
        let push =
            |t, kind: TournUnitKind, slot: usize, g: usize, from: usize, to: usize, bound| {
                let b0 = range_bound(&keys, 0, from, to.min(unit_rows));
                let b1 = (keys.len() > 1).then(|| range_bound(&keys, 1, from, to.min(unit_rows)));
                check_res(
                    sift_rs_tourn_push(
                        t,
                        kind as u8,
                        slot as u32,
                        g as u32,
                        0,
                        &b0,
                        b1.as_ref().map_or(ptr::null(), ptr::from_ref),
                        bound,
                        ptr::null_mut(),
                        ptr::null_mut(),
                    ),
                    err,
                )
            };
        for p in 0..unit_rows.div_ceil(partn_span) {
            push(
                pool[p % workers].0,
                TournUnitKind::Partition,
                p,
                0,
                p * partn_span,
                (p + 1) * partn_span,
                theta,
            )?;
        }
        let leader = pool[0].0;
        if unit_rows < nrows {
            check_res(
                sift_rs_tourn_push(
                    leader,
                    TournUnitKind::L0Slab as u8,
                    0,
                    0,
                    0,
                    ptr::null(),
                    ptr::null(),
                    0,
                    ptr::null_mut(),
                    ptr::null_mut(),
                ),
                err,
            )?;
        }
        loop {
            let mut active = false;
            for worker in &pool {
                let t = worker.0;
                let mut tok = SiftTopNSchedTok::default();
                let mut base = 0;
                let action = sift_rs_tourn_pop_step(t, theta, &mut tok, &mut base);
                if action == 0 {
                    continue;
                }
                active = true;
                if action == 1 {
                    continue;
                }
                let slot = tok.part_slot as usize;
                let g = tok.local_g as usize;
                let first = slot * g_per_part;
                let end = (first + g_per_part).min(unit_rows.div_ceil(gran_rows));
                let push_gran =
                    |k, g| push(t, k, slot, g, g * gran_rows, (g + 1) * gran_rows, theta);
                if action == 2 {
                    if tok.kind == TournUnitKind::Partition as u8 {
                        for part in slot * p_per_partn
                            ..((slot + 1) * p_per_partn).min(unit_rows.div_ceil(part_span))
                        {
                            push(
                                t,
                                TournUnitKind::Part,
                                part,
                                0,
                                part * part_span,
                                (part + 1) * part_span,
                                theta,
                            )?;
                        }
                    } else if frontier {
                        push_gran(
                            TournUnitKind::KeyFrontier,
                            if descs[0] { end - 1 } else { first },
                        )?;
                    } else {
                        for gran in first..end {
                            push_gran(TournUnitKind::Granule, gran)?;
                        }
                    }
                    sift_rs_tourn_expand_end(t, base);
                    continue;
                }
                if action == 3 {
                    let next = if descs[0] {
                        g.checked_sub(1)
                    } else {
                        Some(g + 1)
                    };
                    if let Some(next) = next.filter(|n| (first..end).contains(n)) {
                        push_gran(TournUnitKind::KeyFrontier, next)?;
                    }
                }
                let rows = if tok.kind == TournUnitKind::L0Slab as u8 {
                    unit_rows..nrows
                } else {
                    g * gran_rows..((g + 1) * gran_rows).min(unit_rows)
                };
                for r in rows {
                    if !keep[r] {
                        continue;
                    }
                    let mut row = SiftTopNWinRow {
                        tid: r as u64,
                        ..Default::default()
                    };
                    for (j, (vals, nulls)) in keys.iter().enumerate() {
                        if nulls[r] {
                            row.nulls |= 1 << j;
                        } else {
                            row.key[j] = vals[r];
                        }
                    }
                    let mut update = 0;
                    check_res(
                        sift_rs_tourn_offer(t, &row, ptr::null_mut(), &mut update, ptr::null_mut()),
                        err,
                    )?;
                    if workers > 1 {
                        theta = theta.max(update);
                    }
                }
            }
            if !active {
                break;
            }
        }
        for worker in &pool {
            if worker.0 != leader {
                check_status(sift_rs_tourn_merge(leader, worker.0, ptr::null_mut(), err))?;
            }
            let stats = &*sift_rs_tourn_stats(worker.0);
            st.partitions_pruned += stats.partitions_pruned;
            st.parts_pruned += stats.parts_pruned;
            st.granules_pruned += stats.granules_pruned;
            st.granules_scanned += stats.granules_scanned;
            st.early_terminated |= stats.early_terminated;
        }
        check_res(sift_rs_tourn_finish(leader), err)?;
        for i in 1.. {
            let mut w = SiftTopNWinRow::default();
            let mut has = false;
            check_res(sift_rs_tourn_next(leader, &mut w, &mut has), err)?;
            if !has {
                break;
            }
            srf_put(rsi, &[i, w.tid + 1], &[false, false], err)?;
        }
    }
    if let Ok(mut guard) = LAST_TOPN_STATS.lock() {
        *guard = Some(st);
    }
    Ok((0, false))
}

struct Worker(*mut SiftRsTournament);
impl Drop for Worker {
    fn drop(&mut self) {
        // SAFETY: each worker owns one handle from sift_rs_tourn_create.
        unsafe { sift_rs_tourn_drop(self.0.cast()) }
    }
}

fn check_status(st: sift_abi::SiftStatus) -> TestResult<()> {
    if st.is_ok() { Ok(()) } else { Err(st) }
}

fn check_res(res: Result<(), sift_host::SiftError>, err: *mut SiftErrBuf) -> TestResult<()> {
    match res {
        Ok(()) => Ok(()),
        Err(e) => {
            // SAFETY: `err` is caller-provided error buffer for this FFI call.
            unsafe { sift_pg_base::guard::write_error(err, &e) };
            Err(e.status())
        }
    }
}

fn range_bound(
    keys: &[(Vec<i64>, Vec<bool>)],
    col: usize,
    from: usize,
    to: usize,
) -> SiftTournBound {
    let mut b = SiftTournBound {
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
