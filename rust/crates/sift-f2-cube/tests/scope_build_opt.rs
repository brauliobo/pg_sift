use sift_f2_cube::day_pack_policy::{
    DayPackMode, choose_day_pack_mode, estimate_fold_members_bytes, should_fold_members,
};
use std::collections::HashMap;
use std::time::Instant;

#[test]
fn day_pack_mode_policy_matrix() {
    let cases = [
        // (nentries, nsingletons, force_dense, expected)
        (0, 0, false, DayPackMode::DenseOnly),
        (16, 0, false, DayPackMode::DenseOnly),
        (16, 16, false, DayPackMode::SparseOnly),
        (16, 8, false, DayPackMode::TrialBoth),
        (16, 1, false, DayPackMode::TrialBoth),
        (16, 15, false, DayPackMode::TrialBoth),
        (16, 16, true, DayPackMode::DenseOnly),
        (16, 8, true, DayPackMode::DenseOnly),
        (1, 1, false, DayPackMode::SparseOnly),
        (1, 0, false, DayPackMode::DenseOnly),
    ];
    for (nentries, nsingletons, force_dense, expected) in cases {
        assert_eq!(
            choose_day_pack_mode(nentries, nsingletons, force_dense),
            expected,
            "nentries={nentries} nsingletons={nsingletons} force_dense={force_dense}"
        );
    }
}

#[test]
fn fold_members_estimator_wide_two_leg_shapes() {
    // Wide shape: 4 dims (dim1..dim4), 0 rollups, 16 measures (m1..m16), timed.
    let rows_n = 8192u32;
    let nuniq = 16u32;
    let ndims = 4u16;
    let nrollups = 0u16;
    let nmeas = 16u16;
    let rec_bytes = 1040usize;
    let budget = 64 * 1024 * 1024; // 64 MiB

    // Old constant-64 KiB heuristic for comparison:
    let old_sh_terms = usize::from(ndims) + usize::from(nrollups) + usize::from(nmeas);
    let old_est = (nuniq as usize) * (65536 + old_sh_terms * 65536 * 8);
    assert!(
        old_est > budget / 4,
        "old heuristic disabled fold_members: old_est={old_est} > budget/4={}",
        budget / 4
    );

    let est = estimate_fold_members_bytes(rows_n, nuniq, ndims, nrollups, nmeas, true, rec_bytes);
    assert!(
        est <= budget / 4,
        "row-bounded estimate should enable fold_members on 64 MiB budget: est={est}"
    );
    // Shared runs (2-leg fanout: mset_total > mset_nruns) -> enabled.
    assert!(should_fold_members(rows_n, nuniq, 128, 64, budget, est));
    // No fanout (mset_total == mset_nruns) -> disabled.
    assert!(!should_fold_members(rows_n, nuniq, 64, 64, budget, est));
    // Tight budget (2 MiB -> budget/4 = 512 KiB) -> disabled.
    assert!(!should_fold_members(
        rows_n,
        nuniq,
        128,
        64,
        2 * 1024 * 1024,
        est
    ));
    // Zero rows or zero members -> zero estimate and disabled.
    assert_eq!(
        estimate_fold_members_bytes(0, nuniq, ndims, nrollups, nmeas, true, rec_bytes),
        0
    );
    assert_eq!(
        estimate_fold_members_bytes(rows_n, 0, ndims, nrollups, nmeas, true, rec_bytes),
        0
    );
    assert!(!should_fold_members(rows_n, 0, 128, 64, budget, 0));
}

#[derive(Clone, Copy, Default)]
struct SynthDayEntry {
    day_id: i32,
    slot: u32,
    row_count: u64,
}

#[derive(Clone, Copy, Default)]
struct SynthLeaf {
    sum: i64,
    min: i64,
    max: i64,
}

fn encode_varint(out: &mut Vec<u8>, mut v: u64) {
    while v >= 0x80 {
        out.push(((v as u8) & 0x7F) | 0x80);
        v >>= 7;
    }
    out.push(v as u8);
}

fn decode_varint(buf: &[u8], pos: &mut usize) -> u64 {
    let mut out = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() {
        let b = buf[*pos];
        *pos += 1;
        out |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return out;
        }
        shift += 7;
    }
    out
}

fn synth_raw_sday_dump_bytes(entries_raw: &[u8], leaves_raw: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.extend_from_slice(&(entries_raw.len() as u32).to_ne_bytes());
    out.extend_from_slice(entries_raw);
    out.extend_from_slice(leaves_raw);
}

fn synth_raw_sday_undump_bytes<'a>(buf: &'a [u8], e_bytes: usize) -> (&'a [u8], &'a [u8]) {
    let n = u32::from_ne_bytes(buf[0..4].try_into().unwrap()) as usize;
    assert_eq!(n, e_bytes);
    (&buf[4..4 + e_bytes], &buf[4 + e_bytes..])
}

fn synth_varint_dual_format_encode(
    entries: &[SynthDayEntry],
    leaves: &[SynthLeaf],
    nmeas: usize,
    mode: DayPackMode,
    out: &mut Vec<u8>,
) {
    let mut dense = Vec::new();
    let mut sparse = Vec::new();
    if mode != DayPackMode::SparseOnly {
        encode_varint(&mut dense, entries.len() as u64);
        for e in entries {
            encode_varint(&mut dense, e.day_id as u64);
            encode_varint(&mut dense, e.row_count);
            for m in 0..nmeas {
                let l = &leaves[(e.slot as usize) * nmeas + m];
                encode_varint(&mut dense, l.sum as u64);
                encode_varint(&mut dense, l.min as u64);
                encode_varint(&mut dense, l.max as u64);
            }
        }
    }
    if mode != DayPackMode::DenseOnly {
        encode_varint(&mut sparse, entries.len() as u64);
        for e in entries {
            encode_varint(&mut sparse, e.day_id as u64);
            for m in 0..nmeas {
                let l = &leaves[(e.slot as usize) * nmeas + m];
                encode_varint(&mut sparse, l.min as u64);
            }
        }
    }
    out.clear();
    match mode {
        DayPackMode::SparseOnly => out.extend_from_slice(&sparse),
        DayPackMode::DenseOnly => out.extend_from_slice(&dense),
        DayPackMode::TrialBoth => {
            if sparse.len() < dense.len() {
                out.extend_from_slice(&sparse);
            } else {
                out.extend_from_slice(&dense);
            }
        }
    }
}

#[test]
fn bench_scope_build_opt_synthetic() {
    // 1. Raw sday dump/undump vs varint dual-format encoding across 2000 keys (30 days, 8 meas).
    let nkeys = 2000usize;
    let ndays = 30usize;
    let nmeas = 8usize;
    let entries: Vec<SynthDayEntry> = (0..ndays)
        .map(|d| SynthDayEntry {
            day_id: 9000 + d as i32,
            slot: d as u32,
            row_count: 1,
        })
        .collect();
    let leaves: Vec<SynthLeaf> = (0..(ndays * nmeas))
        .map(|i| SynthLeaf {
            sum: (i as i64) * 17,
            min: (i as i64) * 17,
            max: (i as i64) * 17,
        })
        .collect();

    let entries_raw = vec![0x2Au8; ndays * 32];
    let leaves_raw = vec![0x11u8; ndays * nmeas * 32];
    let mut raw_buf = Vec::new();
    let t0 = Instant::now();
    let mut raw_chk = 0u64;
    for _ in 0..nkeys {
        synth_raw_sday_dump_bytes(&entries_raw, &leaves_raw, &mut raw_buf);
        let (de, dl) = synth_raw_sday_undump_bytes(&raw_buf, entries_raw.len());
        raw_chk = raw_chk.wrapping_add(de.len() as u64 + dl[0] as u64);
    }
    let raw_us = t0.elapsed().as_micros();

    let mut dual_buf = Vec::new();
    let t1 = Instant::now();
    let mut dual_chk = 0u64;
    for _ in 0..nkeys {
        synth_varint_dual_format_encode(
            &entries,
            &leaves,
            nmeas,
            DayPackMode::TrialBoth,
            &mut dual_buf,
        );
        let mut pos = 0usize;
        let n = decode_varint(&dual_buf, &mut pos);
        dual_chk = dual_chk.wrapping_add(n);
    }
    let dual_us = t1.elapsed().as_micros();

    let mut single_buf = Vec::new();
    let t2 = Instant::now();
    let mut single_chk = 0u64;
    for _ in 0..nkeys {
        let mode = choose_day_pack_mode(ndays as u32, ndays as u32, false);
        assert_eq!(mode, DayPackMode::SparseOnly);
        synth_varint_dual_format_encode(&entries, &leaves, nmeas, mode, &mut single_buf);
        single_chk = single_chk.wrapping_add(single_buf.len() as u64);
    }
    let single_us = t2.elapsed().as_micros();
    assert_eq!(single_buf, dual_buf);

    // 2. Hoisted month/day cursor vs per-row map lookup across 200_000 sorted timed rows.
    let nrows = 200_000usize;
    let rows: Vec<(i32, i32, i64)> = (0..nrows)
        .map(|i| {
            let day = 9000 + (i / 1000) as i32;
            let mo = day / 30;
            (mo, day, (i % 97) as i64)
        })
        .collect();

    let mut m_lookup: HashMap<i32, i64> = HashMap::new();
    let mut d_lookup: HashMap<i32, i64> = HashMap::new();
    let t3 = Instant::now();
    for &(mo, day, val) in &rows {
        *m_lookup.entry(mo).or_insert(0) += val;
        *d_lookup.entry(day).or_insert(0) += val;
    }
    let unhoisted_us = t3.elapsed().as_micros();

    let mut m_hoist: HashMap<i32, i64> = HashMap::new();
    let mut d_hoist: HashMap<i32, i64> = HashMap::new();
    let t4 = Instant::now();
    let mut cur_mo: Option<i32> = None;
    let mut cur_mo_acc = 0i64;
    let mut cur_day: Option<i32> = None;
    let mut cur_day_acc = 0i64;
    for &(mo, day, val) in &rows {
        if cur_mo != Some(mo) {
            if let Some(prev) = cur_mo {
                *m_hoist.entry(prev).or_insert(0) += cur_mo_acc;
            }
            cur_mo = Some(mo);
            cur_mo_acc = 0;
        }
        cur_mo_acc += val;
        if cur_day != Some(day) {
            if let Some(prev) = cur_day {
                *d_hoist.entry(prev).or_insert(0) += cur_day_acc;
            }
            cur_day = Some(day);
            cur_day_acc = 0;
        }
        cur_day_acc += val;
    }
    if let Some(prev) = cur_mo {
        *m_hoist.entry(prev).or_insert(0) += cur_mo_acc;
    }
    if let Some(prev) = cur_day {
        *d_hoist.entry(prev).or_insert(0) += cur_day_acc;
    }
    let hoisted_us = t4.elapsed().as_micros();
    assert_eq!(m_lookup, m_hoist);
    assert_eq!(d_lookup, d_hoist);

    eprintln!(
        "scope_build_opt synthetic metrics: raw_sday_us={raw_us} dual_varint_us={dual_us} single_sparse_us={single_us} unhoisted_cursor_us={unhoisted_us} hoisted_cursor_us={hoisted_us} chk={raw_chk}/{dual_chk}/{single_chk}"
    );
}
