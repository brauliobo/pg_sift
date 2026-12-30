//! Synthetic regression and micro-benchmark tests for Track 9D query execution
//! speedups: contiguous month-range reads and hoisted dimension-emit metadata.

use std::collections::BTreeSet;
use std::time::Instant;

use sift_f2_cube::shape::{scope_day_of, scope_month_end, scope_month_start, scope_year_start};
use sift_f2_scope_store::delta_plan::{distinct_candidate_month_range, distinct_candidate_months};

#[derive(Clone, Debug, PartialEq, Eq)]
struct SynthMonthCell {
    month_id: i32,
    m1_sum: i64,
    m2_cnt: u64,
    dset: BTreeSet<i64>,
}

fn encode_v3_month_blob(cells: &[SynthMonthCell]) -> Vec<u8> {
    let mut out = Vec::new();
    for c in cells {
        out.extend_from_slice(&c.month_id.to_ne_bytes());
        let payload_len = (16 + c.dset.len() * 8) as u32;
        out.extend_from_slice(&payload_len.to_ne_bytes());
        out.extend_from_slice(&c.m1_sum.to_ne_bytes());
        out.extend_from_slice(&c.m2_cnt.to_ne_bytes());
        for &id in &c.dset {
            out.extend_from_slice(&id.to_ne_bytes());
        }
    }
    out
}

fn decode_cell_payload(payload: &[u8]) -> (i64, u64, Vec<i64>) {
    let m1 = i64::from_ne_bytes(payload[0..8].try_into().unwrap());
    let m2 = u64::from_ne_bytes(payload[8..16].try_into().unwrap());
    let mut ids = Vec::with_capacity((payload.len() - 16) / 8);
    for chunk in payload[16..].chunks_exact(8) {
        ids.push(i64::from_ne_bytes(chunk.try_into().unwrap()));
    }
    (m1, m2, ids)
}

fn synth_month_table(lo_mo: i32, hi_mo: i32) -> Vec<SynthMonthCell> {
    let mut out = Vec::new();
    for mo in lo_mo..=hi_mo {
        // Leave every 5th month sparse to test missing-month handling.
        if mo.rem_euclid(5) == 3 {
            continue;
        }
        let mut dset = BTreeSet::new();
        for k in 0..4i64 {
            dset.insert(i64::from(mo) * 10 + k);
        }
        out.push(SynthMonthCell {
            month_id: mo,
            m1_sum: i64::from(mo) * 100 + 7,
            m2_cnt: (mo.rem_euclid(12) as u64) + 1,
            dset,
        });
    }
    out
}

fn multi_pass_dir_read(
    dir: &[SynthMonthCell],
    months: &[i32],
    probes: &mut usize,
) -> (i64, u64, BTreeSet<i64>) {
    let (mut m1, mut m2, mut dset) = (0i64, 0u64, BTreeSet::new());
    for &mo in months {
        if mo == i32::MIN {
            for c in dir {
                *probes += 1;
                m1 += c.m1_sum;
                m2 += c.m2_cnt;
                dset.extend(&c.dset);
            }
            continue;
        }
        let (mut lo, mut hi) = (0usize, dir.len());
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            *probes += 1;
            if dir[mid].month_id == mo {
                m1 += dir[mid].m1_sum;
                m2 += dir[mid].m2_cnt;
                dset.extend(&dir[mid].dset);
                break;
            } else if dir[mid].month_id < mo {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
    }
    (m1, m2, dset)
}

fn single_pass_dir_read(
    dir: &[SynthMonthCell],
    mo_lo: i32,
    mo_hi: i32,
    probes: &mut usize,
) -> (i64, u64, BTreeSet<i64>) {
    let (mut m1, mut m2, mut dset) = (0i64, 0u64, BTreeSet::new());
    if mo_lo == i32::MIN {
        for c in dir {
            *probes += 1;
            m1 += c.m1_sum;
            m2 += c.m2_cnt;
            dset.extend(&c.dset);
        }
        return (m1, m2, dset);
    }
    let (mut lo, mut hi) = (0usize, dir.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        *probes += 1;
        if dir[mid].month_id < mo_lo {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    for c in &dir[lo..] {
        *probes += 1;
        if c.month_id > mo_hi {
            break;
        }
        m1 += c.m1_sum;
        m2 += c.m2_cnt;
        dset.extend(&c.dset);
    }
    (m1, m2, dset)
}

fn multi_pass_blob_read(
    blob: &[u8],
    nmonths: usize,
    months: &[i32],
    entries_scanned: &mut usize,
) -> (i64, u64, BTreeSet<i64>) {
    let (mut m1, mut m2, mut dset) = (0i64, 0u64, BTreeSet::new());
    for &want in months {
        let mut pos = 0usize;
        for _ in 0..nmonths {
            let mid = i32::from_ne_bytes(blob[pos..pos + 4].try_into().unwrap());
            let clen = u32::from_ne_bytes(blob[pos + 4..pos + 8].try_into().unwrap()) as usize;
            pos += 8;
            *entries_scanned += 1;
            if want == i32::MIN || mid == want {
                let (s, c, ids) = decode_cell_payload(&blob[pos..pos + clen]);
                m1 += s;
                m2 += c;
                dset.extend(ids);
            }
            pos += clen;
        }
    }
    (m1, m2, dset)
}

fn single_pass_blob_read(
    blob: &[u8],
    nmonths: usize,
    mo_lo: i32,
    mo_hi: i32,
    entries_scanned: &mut usize,
) -> (i64, u64, BTreeSet<i64>) {
    let (mut m1, mut m2, mut dset) = (0i64, 0u64, BTreeSet::new());
    let mut pos = 0usize;
    for _ in 0..nmonths {
        let mid = i32::from_ne_bytes(blob[pos..pos + 4].try_into().unwrap());
        let clen = u32::from_ne_bytes(blob[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        *entries_scanned += 1;
        if mo_lo == i32::MIN || (mid >= mo_lo && mid <= mo_hi) {
            let (s, c, ids) = decode_cell_payload(&blob[pos..pos + clen]);
            m1 += s;
            m2 += c;
            dset.extend(ids);
        }
        pos += clen;
    }
    (m1, m2, dset)
}

#[test]
fn distinct_candidate_months_contiguous_and_month_range_equivalence() {
    // 2023-01 ..= 2025-12 (36 months)
    let lo_mo = (2023 - 2000) * 12;
    let hi_mo = (2025 - 2000) * 12 + 11;
    let dir = synth_month_table(lo_mo, hi_mo);
    let blob = encode_v3_month_blob(&dir);

    // Windows covering 1-, 2-, 6-, 12-, and 13-month spans, including year boundaries.
    let windows: Vec<(i32, i32, usize)> = vec![
        // 1-month: 2024-02 (leap year)
        (
            scope_day_of(scope_month_start((2024 - 2000) * 12 + 1)),
            scope_day_of(scope_month_end((2024 - 2000) * 12 + 1) - 1),
            1,
        ),
        // 2-month across year boundary: 2023-12 .. 2024-01
        (
            scope_day_of(scope_month_start((2023 - 2000) * 12 + 11)) + 5,
            scope_day_of(scope_month_start((2024 - 2000) * 12)) + 10,
            2,
        ),
        // 6-month across year boundary: 2024-10 .. 2025-03
        (
            scope_day_of(scope_month_start((2024 - 2000) * 12 + 9)) + 2,
            scope_day_of(scope_month_start((2025 - 2000) * 12 + 2)) + 15,
            6,
        ),
        // 12-month full year: 2024-01 .. 2024-12
        (
            scope_day_of(scope_year_start(2024)),
            scope_day_of(scope_month_end((2024 - 2000) * 12 + 11) - 1),
            12,
        ),
        // 12-month rolling across year boundary: 2023-07 .. 2024-06
        (
            scope_day_of(scope_month_start((2023 - 2000) * 12 + 6)),
            scope_day_of(scope_month_end((2024 - 2000) * 12 + 5) - 1),
            12,
        ),
        // 14-month (> 12 => i32::MIN all-months sentinel)
        (
            scope_day_of(scope_month_start((2023 - 2000) * 12 + 10)),
            scope_day_of(scope_month_start((2024 - 2000) * 12 + 11)) + 10,
            1,
        ),
    ];

    let mut total_multi_dir = 0usize;
    let mut total_single_dir = 0usize;
    let mut total_multi_blob = 0usize;
    let mut total_single_blob = 0usize;

    for &(w_dlo, w_dhi, expect_len) in &windows {
        let months = distinct_candidate_months(w_dlo, w_dhi);
        let (mo_lo, mo_hi) = distinct_candidate_month_range(w_dlo, w_dhi);
        assert_eq!(months.len(), expect_len);
        if months == [i32::MIN] {
            assert_eq!((mo_lo, mo_hi), (i32::MIN, i32::MIN));
        } else {
            for pair in months.windows(2) {
                assert_eq!(pair[1], pair[0] + 1, "candidate months must be contiguous");
            }
            assert_eq!((mo_lo, mo_hi), (months[0], *months.last().unwrap()));
        }

        let ref_dir = multi_pass_dir_read(&dir, &months, &mut total_multi_dir);
        let got_dir = single_pass_dir_read(&dir, mo_lo, mo_hi, &mut total_single_dir);
        assert_eq!(ref_dir, got_dir);

        let ref_blob = multi_pass_blob_read(&blob, dir.len(), &months, &mut total_multi_blob);
        let got_blob =
            single_pass_blob_read(&blob, dir.len(), mo_lo, mo_hi, &mut total_single_blob);
        assert_eq!(ref_blob, got_blob);
        assert_eq!(got_dir, got_blob);
    }

    // Single-pass must do strictly fewer directory probes and blob scans than M-pass.
    assert!(total_single_dir < total_multi_dir);
    assert!(total_single_blob * 4 < total_multi_blob);

    // Quick micro-benchmark on 12-month window (1000 iterations).
    let (w12_lo, w12_hi, _) = windows[3];
    let m12 = distinct_candidate_months(w12_lo, w12_hi);
    let (mo_lo, mo_hi) = (m12[0], *m12.last().unwrap());

    let t0 = Instant::now();
    let mut sink = 0i64;
    let mut p_before = 0usize;
    for _ in 0..1000 {
        let (s, _, _) = multi_pass_blob_read(&blob, dir.len(), &m12, &mut p_before);
        sink = sink.wrapping_add(s);
    }
    let dt_multi = t0.elapsed();

    let t1 = Instant::now();
    let mut p_after = 0usize;
    for _ in 0..1000 {
        let (s, _, _) = single_pass_blob_read(&blob, dir.len(), mo_lo, mo_hi, &mut p_after);
        sink = sink.wrapping_sub(s);
    }
    let dt_single = t1.elapsed();
    assert_eq!(sink, 0);
    assert_eq!(p_before, p_after * 12);
    let _ = (dt_multi, dt_single);
}

#[test]
fn prepared_dim_emit_hoisting_equivalence_and_meta_call_reduction() {
    // Synthetic spec with 4 dims (dim1..dim4), 2 filters, 3 filtered aggs (m1..m3),
    // and 2 PK-joined output dims across 1000 groups.
    const NGROUPS: usize = 1000;
    const NFILTERS: usize = 2;
    const NAGGS: usize = 3;
    const NGD: usize = 2;

    let pk_table: Vec<(i64, i64)> = (0..64i64).map(|k| (k, k * 100 + 3)).collect();
    let groups: Vec<[i64; 4]> = (0..NGROUPS as i64)
        .map(|i| [i % 64, (i * 3) % 64, i % 7, i % 5])
        .collect();

    let eval_group = |keys: &[i64; 4],
                      filters: &[(usize, i64)],
                      fclauses: &[(usize, i64)],
                      pks: &[&[(i64, i64)]]|
     -> Option<([i64; NGD], [u64; NAGGS])> {
        for &(d, forbid) in filters {
            if keys[d] == forbid {
                return None;
            }
        }
        let mut out_dim = [0i64; NGD];
        for s in 0..NGD {
            let pk = keys[s];
            let (_, v) = pks[s].iter().copied().find(|&(k, _)| k == pk)?;
            out_dim[s] = v;
        }
        let mut acc = [0u64; NAGGS];
        for (j, &(d, want)) in fclauses.iter().enumerate() {
            if keys[d] == want {
                acc[j] = 1;
            }
        }
        Some((out_dim, acc))
    };

    // Unhoisted: re-reads spec, filters, fclauses, gmetas, pk_views on every group.
    let mut meta_calls_before = 0usize;
    let mut sum_before = [0u64; NAGGS];
    let mut dim_xor_before = 0i64;
    for g in &groups {
        meta_calls_before += 1; // read_spec_info
        let filters = [(2usize, 6i64), (3usize, 4i64)];
        meta_calls_before += NFILTERS; // read_dim_filter_desc
        let fclauses = [(2usize, 1i64), (3usize, 2i64), (2usize, 3i64)];
        meta_calls_before += NAGGS; // pg_scope_fclause_info
        let pks = [pk_table.as_slice(), pk_table.as_slice()];
        meta_calls_before += NGD * 2; // pg_scope_dim_group_meta + pg_scope_pk_table_view
        if let Some((od, acc)) = eval_group(g, &filters, &fclauses, &pks) {
            dim_xor_before ^= od[0] ^ od[1];
            for j in 0..NAGGS {
                sum_before[j] += acc[j];
            }
        }
    }

    // Hoisted PreparedDimEmit: fetches metadata once before the 0..NGROUPS loop.
    let mut meta_calls_after = 0usize;
    meta_calls_after += 1; // read_spec_info
    let filters = [(2usize, 6i64), (3usize, 4i64)];
    meta_calls_after += NFILTERS;
    let fclauses = [(2usize, 1i64), (3usize, 2i64), (2usize, 3i64)];
    meta_calls_after += NAGGS;
    let pks = [pk_table.as_slice(), pk_table.as_slice()];
    meta_calls_after += NGD * 2;

    let mut sum_after = [0u64; NAGGS];
    let mut dim_xor_after = 0i64;
    for g in &groups {
        if let Some((od, acc)) = eval_group(g, &filters, &fclauses, &pks) {
            dim_xor_after ^= od[0] ^ od[1];
            for j in 0..NAGGS {
                sum_after[j] += acc[j];
            }
        }
    }

    assert_eq!(sum_before, sum_after);
    assert_eq!(dim_xor_before, dim_xor_after);
    assert_eq!(meta_calls_before, meta_calls_after * NGROUPS);
}
