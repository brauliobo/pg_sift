//! Synthetic regression and microbenchmark tests for `mpost` merge optimization:
//! - `O(N)` `MpostLayoutIndex` vs `O(N^2)` per-part linear layout scan
//! - Verbatim vs boundary decode-and-merge classification across parallel workers

use sift_f2_cube::mpost_layout::{
    MPOST_GEN_HASH_INIT, MPOST_GEN_HASH_MUL, MpostLayoutIndex, MpostMergeAction,
    MpostPartMapInput, MpostPartSummary, MpostSourcePart, MpostSpan, classify_mpost_merge_sources,
};
use std::time::Instant;

/// Reference `O(N)` per-part scan mirroring the original `sift_mpost_build_layout`.
fn build_layout_linear_ref(
    part_id: u64,
    entries: &[MpostPartMapInput],
) -> (MpostPartSummary, Vec<MpostSpan>) {
    let mut spans = Vec::new();
    let mut local = 0u32;
    let mut hash = MPOST_GEN_HASH_INIT;
    let mut base_granule = 0u32;
    for (idx, e) in entries.iter().enumerate() {
        if e.part_gen == 0 || e.ngranules == 0 || e.part_id != part_id {
            continue;
        }
        if spans.is_empty() {
            base_granule = e.base_granule_idx;
        }
        spans.push(MpostSpan {
            global_base: e.base_granule_idx,
            local_base: local,
            ngranules: e.ngranules,
            entry_idx: idx as u32,
        });
        local = local.wrapping_add(e.ngranules);
        hash = hash.wrapping_mul(MPOST_GEN_HASH_MUL)
            ^ e.part_gen
            ^ (u64::from(e.ngranules) << 32);
    }
    let summary = MpostPartSummary {
        ngranules: local,
        base_granule,
        gen_hash: hash,
        span_start: 0,
        span_count: spans.len() as u32,
    };
    (summary, spans)
}

/// Builds a synthetic `N`-part layout distributed across `nworkers` workers with
/// `nworkers - 1` straddling boundary parts (each split across two adjacent workers).
fn build_synthetic_workers(
    n_parts: usize,
    n_workers: usize,
) -> (Vec<MpostPartMapInput>, Vec<Vec<MpostSourcePart>>, Vec<u64>) {
    assert!(n_workers >= 2 && n_parts >= n_workers * 4);
    let chunk = n_parts / n_workers;
    let mut boundary_pids = Vec::with_capacity(n_workers - 1);
    for w in 1..n_workers {
        boundary_pids.push((w * chunk) as u64 + 1);
    }

    let mut out_entries = Vec::with_capacity(n_parts + boundary_pids.len());
    let mut workers: Vec<Vec<MpostSourcePart>> = vec![Vec::new(); n_workers];
    let mut gidx = 0u32;

    for p in 0..n_parts {
        let pid = (p as u64) + 1;
        let part_gen = pid.wrapping_mul(31) + 7;
        if let Some(b_idx) = boundary_pids.iter().position(|&bp| bp == pid) {
            // Split across worker b_idx (3 granules) and worker b_idx + 1 (5 granules).
            let left_g = 3u32;
            let right_g = 5u32;
            out_entries.push(MpostPartMapInput {
                part_id: pid,
                part_gen,
                base_granule_idx: gidx,
                ngranules: left_g,
            });
            let left_hash = MPOST_GEN_HASH_INIT.wrapping_mul(MPOST_GEN_HASH_MUL)
                ^ part_gen
                ^ (u64::from(left_g) << 32);
            workers[b_idx].push(MpostSourcePart {
                part_id: pid,
                ngranules: left_g,
                part_gen_hash: left_hash,
                is_v2: true,
            });
            gidx += left_g;

            let part_gen_r = part_gen + 1;
            out_entries.push(MpostPartMapInput {
                part_id: pid,
                part_gen: part_gen_r,
                base_granule_idx: gidx,
                ngranules: right_g,
            });
            let right_hash = MPOST_GEN_HASH_INIT.wrapping_mul(MPOST_GEN_HASH_MUL)
                ^ part_gen_r
                ^ (u64::from(right_g) << 32);
            workers[b_idx + 1].push(MpostSourcePart {
                part_id: pid,
                ngranules: right_g,
                part_gen_hash: right_hash,
                is_v2: true,
            });
            gidx += right_g;
        } else {
            let ng = 4u32 + (p as u32 % 5);
            out_entries.push(MpostPartMapInput {
                part_id: pid,
                part_gen,
                base_granule_idx: gidx,
                ngranules: ng,
            });
            let h = MPOST_GEN_HASH_INIT.wrapping_mul(MPOST_GEN_HASH_MUL)
                ^ part_gen
                ^ (u64::from(ng) << 32);
            let w = (p / chunk).min(n_workers - 1);
            workers[w].push(MpostSourcePart {
                part_id: pid,
                ngranules: ng,
                part_gen_hash: h,
                is_v2: true,
            });
            gidx += ng;
        }
    }

    (out_entries, workers, boundary_pids)
}

#[test]
fn mpost_layout_index_matches_linear_scan_and_classifies_verbatim() {
    let n_parts = 20_000usize;
    let n_workers = 4usize;
    let (out_entries, workers, boundary_pids) = build_synthetic_workers(n_parts, n_workers);
    assert_eq!(boundary_pids.len(), 3);

    let worker_slices: Vec<&[MpostSourcePart]> = workers.iter().map(Vec::as_slice).collect();

    // Measure O(N) indexed build + classification.
    let t0 = Instant::now();
    let idx = MpostLayoutIndex::build(&out_entries);
    let plan = classify_mpost_merge_sources(&idx, true, &worker_slices);
    let indexed_elapsed = t0.elapsed();

    assert_eq!(idx.live_pids().len(), n_parts);
    assert_eq!(plan.len(), n_parts);

    let mut n_verbatim = 0usize;
    let mut decode_pids = Vec::new();
    for entry in &plan {
        match entry.action {
            MpostMergeAction::Verbatim { .. } => n_verbatim += 1,
            MpostMergeAction::DecodeMerge => decode_pids.push(entry.part_id),
        }
    }
    assert_eq!(decode_pids, boundary_pids);
    assert_eq!(n_verbatim, n_parts - 3);

    // Verify exact parity against O(N^2) linear scan on all boundary parts plus
    // a strided sample covering the full range, and measure full O(N^2) cost.
    let t1 = Instant::now();
    let mut ref_checksum = 0u64;
    for (i, &pid) in idx.live_pids().iter().enumerate() {
        let (ref_sum, ref_spans) = build_layout_linear_ref(pid, &out_entries);
        ref_checksum ^= ref_sum.gen_hash;
        if i % 500 == 0 || boundary_pids.contains(&pid) {
            let got_sum = idx.summary(pid).expect("summary present");
            assert_eq!(got_sum.ngranules, ref_sum.ngranules);
            assert_eq!(got_sum.base_granule, ref_sum.base_granule);
            assert_eq!(got_sum.gen_hash, ref_sum.gen_hash);
            assert_eq!(got_sum.span_count, ref_sum.span_count);
            assert_eq!(idx.spans(pid), ref_spans.as_slice());
            for lg in 0..ref_sum.ngranules {
                let got_g = idx.local_to_global(pid, lg).expect("lg mapped");
                let sp = ref_spans
                    .iter()
                    .find(|s| lg >= s.local_base && lg < s.local_base + s.ngranules)
                    .expect("span");
                assert_eq!(got_g, sp.global_base + (lg - sp.local_base));
            }
        }
    }
    let linear_elapsed = t1.elapsed();
    assert_ne!(ref_checksum, 0);

    let speedup = linear_elapsed.as_secs_f64() / indexed_elapsed.as_secs_f64().max(1e-9);
    eprintln!(
        "mpost_merge_opt (N={n_parts}, workers={n_workers}, boundary=3): \
         O(N^2)={:?}, O(N)+classify={:?}, speedup={speedup:.1}x, \
         verbatim={n_verbatim}/{n_parts}",
        linear_elapsed, indexed_elapsed
    );
    assert!(
        indexed_elapsed < linear_elapsed,
        "O(N) layout index ({indexed_elapsed:?}) must beat O(N^2) scan ({linear_elapsed:?})"
    );
}

#[test]
fn mpost_classify_rejects_version_or_hash_mismatch() {
    let entries = vec![
        MpostPartMapInput {
            part_id: 10,
            part_gen: 100,
            base_granule_idx: 0,
            ngranules: 4,
        },
        MpostPartMapInput {
            part_id: 20,
            part_gen: 200,
            base_granule_idx: 4,
            ngranules: 6,
        },
        MpostPartMapInput {
            part_id: 30,
            part_gen: 300,
            base_granule_idx: 10,
            ngranules: 2,
        },
    ];
    let idx = MpostLayoutIndex::build(&entries);
    let sum10 = idx.summary(10).expect("p10");
    let sum20 = idx.summary(20).expect("p20");
    let sum30 = idx.summary(30).expect("p30");

    let w0 = vec![
        // Version mismatch (v1 source, v2 target).
        MpostSourcePart {
            part_id: 10,
            ngranules: sum10.ngranules,
            part_gen_hash: sum10.gen_hash,
            is_v2: false,
        },
        // Exact match -> verbatim.
        MpostSourcePart {
            part_id: 20,
            ngranules: sum20.ngranules,
            part_gen_hash: sum20.gen_hash,
            is_v2: true,
        },
        // Hash mismatch -> decode-merge.
        MpostSourcePart {
            part_id: 30,
            ngranules: sum30.ngranules,
            part_gen_hash: sum30.gen_hash ^ 1,
            is_v2: true,
        },
    ];

    let plan = classify_mpost_merge_sources(&idx, true, &[w0.as_slice()]);
    assert_eq!(plan.len(), 3);
    assert_eq!(plan[0].action, MpostMergeAction::DecodeMerge);
    assert_eq!(
        plan[1].action,
        MpostMergeAction::Verbatim {
            source_idx: 0,
            part_idx: 1,
        }
    );
    assert_eq!(plan[2].action, MpostMergeAction::DecodeMerge);
}
