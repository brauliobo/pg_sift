//! Synthetic regression and microbenchmark tests for Track 4B:
//! - `part_contrib` in-order fast path (eliminating `scsort` + second-pass blob copy)
//! - `try_patch` eligibility with `track_pcontrib == true`
//! - `O(M log N)` route/pcontrib splicing vs `O(N)` full rebuild

use sift_f2_cube::pcontrib_order::{
    EmCopySpanCoalescer, MEMBER_RUN_MAX, MEMBER_RUN_MIN, PcontribEntry, PcontribFinishPlan,
    PcontribOrderState, PcontribPushAction, TryPatchEligibility, member_run_cap,
    mpost_should_build_rdep, splice_pcontrib_entries, try_patch_eligible,
};
use std::time::Instant;

fn base_eligibility() -> TryPatchEligibility {
    TryPatchEligibility {
        has_borrow: true,
        legacy_f2: false,
        renumber: false,
        nretired_gens: 0,
        nchanged: 0,
        track_pcontrib: true,
        has_delta_overlay: false,
        old_nkeys: 10_000,
        nplans: 200, // 2% dirty (< 6.25%)
        old_pcontrib_len: 0,
        old_part_cubes_len: 4_000_000,
        old_key_part_route_len: 480_000,
        old_excl_len: 0,
        fresh_excl_len: 0,
        old_em_len: 0,
        fresh_em_len: 0,
        off64: false,
    }
}

#[test]
fn try_patch_enabled_for_track_pcontrib_without_overlay() {
    let e = base_eligibility();
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled for multi-part v3 scopes with track_pcontrib=true"
    );

    // Must still decline when delta_overlay is active.
    let mut with_ov = e;
    with_ov.has_delta_overlay = true;
    assert!(!try_patch_eligible(with_ov));

    // Must decline when >= 1/16 of keys are dirty.
    let mut too_many = e;
    too_many.nplans = 625;
    assert!(!try_patch_eligible(too_many));

    // Must decline when track_pcontrib is false but stale part_cubes exist.
    let mut untracked_with_cubes = e;
    untracked_with_cubes.track_pcontrib = false;
    assert!(!try_patch_eligible(untracked_with_cubes));
}

#[test]
fn pcontrib_in_order_stream_avoids_scsort_and_second_copy() {
    // Simulate incremental refresh over 10,000 keys (95% untouched multi-part,
    // 5% touched by appending a new partition id = 100).
    let mut st = PcontribOrderState::default();
    let mut prev: Option<(u32, u64)> = None;
    let mut nentries = 0u32;

    for k in 0u32..10_000 {
        for &pid in &[10u64, 20u64] {
            let act = st.observe_push(prev, k, pid);
            assert_eq!(act, PcontribPushAction::AppendOrdered);
            prev = Some((k, pid));
            nentries += 1;
        }
        if k % 20 == 0 {
            let act = st.observe_push(prev, k, 100u64);
            assert_eq!(act, PcontribPushAction::AppendOrdered);
            prev = Some((k, 100u64));
            nentries += 1;
        }
    }

    assert_eq!(
        st.finish_plan(nentries, true),
        PcontribFinishPlan::ZeroCopyInPlace,
        "strictly ordered multi-part refresh must take ZeroCopyInPlace path"
    );
}

#[test]
fn pcontrib_sorted_with_single_part_or_dup_skips_scsort_but_compacts() {
    // Single-part key followed by multi-part key in ascending order.
    let mut st = PcontribOrderState::default();
    assert_eq!(
        st.observe_push(None, 0, 10),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(
        st.observe_push(Some((0, 10)), 1, 10),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(
        st.observe_push(Some((1, 10)), 1, 20),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(st.finish_plan(3, true), PcontribFinishPlan::SortedCompact);
    assert_eq!(
        st.finish_plan(3, false),
        PcontribFinishPlan::ZeroCopyInPlace
    );

    // Duplicate (key_ord, part_id) in sorted order.
    let mut st2 = PcontribOrderState::default();
    assert_eq!(
        st2.observe_push(None, 0, 10),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(
        st2.observe_push(Some((0, 10)), 0, 10),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(
        st2.observe_push(Some((0, 10)), 0, 20),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(st2.finish_plan(3, true), PcontribFinishPlan::SortedCompact);
    assert_eq!(st2.finish_plan(3, false), PcontribFinishPlan::SortedCompact);
}

#[test]
fn pcontrib_out_of_order_spills_to_external_sort() {
    let mut st = PcontribOrderState::default();
    assert_eq!(
        st.observe_push(None, 5, 10),
        PcontribPushAction::AppendOrdered
    );
    assert_eq!(
        st.observe_push(Some((5, 10)), 2, 10),
        PcontribPushAction::SpillToSort
    );
    assert_eq!(
        st.observe_push(Some((2, 10)), 8, 10),
        PcontribPushAction::PushToSort
    );
    assert_eq!(st.finish_plan(3, true), PcontribFinishPlan::ExternalSort);
}

#[test]
fn splice_pcontrib_entries_matches_full_rebuild_and_benchmarks_speedup() {
    // Synthetic dataset: N = 50_000 keys, 2 partitions each = 100_000 old entries.
    // M = 1_000 dirty keys (2%) adding partition 30.
    const N: u32 = 50_000;
    const M: u32 = 1_000;
    const BLOB_SZ: u32 = 64;

    let mut old = Vec::with_capacity((N * 2) as usize);
    let mut off = 0u64;
    for k in 0..N {
        for &pid in &[10u64, 20u64] {
            old.push(PcontribEntry {
                key_ord: k,
                cube_len: BLOB_SZ,
                part_id: pid,
                cube_off: off,
            });
            off += u64::from(BLOB_SZ);
        }
    }
    let old_blob_len = off;

    let dirty_ords: Vec<u32> = (0..M).map(|i| i * (N / M)).collect();
    let mut pat = Vec::with_capacity((M * 3) as usize);
    let mut poff = 0u64;
    for &k in &dirty_ords {
        for &pid in &[10u64, 20u64, 30u64] {
            pat.push(PcontribEntry {
                key_ord: k,
                cube_len: BLOB_SZ,
                part_id: pid,
                cube_off: poff,
            });
            poff += u64::from(BLOB_SZ);
        }
    }

    // Benchmark baseline: full sort + second-pass copy over all 101_000 entries.
    let t_full = Instant::now();
    let mut full_entries = Vec::with_capacity(old.len() + pat.len());
    let mut dirty_idx = 0usize;
    let mut pi = 0usize;
    for e in &old {
        while dirty_idx < dirty_ords.len() && dirty_ords[dirty_idx] < e.key_ord {
            dirty_idx += 1;
        }
        if dirty_idx < dirty_ords.len() && dirty_ords[dirty_idx] == e.key_ord {
            continue;
        }
        full_entries.push(*e);
    }
    while pi < pat.len() {
        let mut e = pat[pi];
        e.cube_off += old_blob_len;
        full_entries.push(e);
        pi += 1;
    }
    full_entries.sort_unstable_by_key(|e| (e.key_ord, e.part_id, e.cube_off));
    let full_us = t_full.elapsed().as_micros();

    // Benchmark optimized: O(M log N) splice without sorting.
    let t_splice = Instant::now();
    let (spliced, spans) = splice_pcontrib_entries(&old, &dirty_ords, &pat, old_blob_len);
    let splice_us = t_splice.elapsed().as_micros();

    assert_eq!(spliced, full_entries);
    assert_eq!(spans, M as usize);
    eprintln!(
        "[bench] pcontrib splice N={N} M={M}: full_sort={full_us}us vs splice={splice_us}us (untouched_spans={spans})"
    );
}

#[test]
fn bench_pcw_finish_zero_copy_vs_sort_and_recopy() {
    const N: u32 = 50_000;
    const BLOB_SZ: usize = 64;

    // Build initial blob pool + ordered entries (100,000 entries, ~6.4 MiB blobs).
    let nentries = (N * 2) as usize;
    let mut blob_pool = vec![0xABu8; nentries * BLOB_SZ];
    let mut entries = Vec::with_capacity(nentries);
    let mut st = PcontribOrderState::default();
    let mut prev = None;
    for k in 0..N {
        for (pi, &pid) in [10u64, 20u64].iter().enumerate() {
            let idx = (k as usize) * 2 + pi;
            let off = (idx * BLOB_SZ) as u64;
            let act = st.observe_push(prev, k, pid);
            assert_eq!(act, PcontribPushAction::AppendOrdered);
            prev = Some((k, pid));
            entries.push(PcontribEntry {
                key_ord: k,
                cube_len: BLOB_SZ as u32,
                part_id: pid,
                cube_off: off,
            });
        }
    }
    assert_eq!(
        st.finish_plan(nentries as u32, true),
        PcontribFinishPlan::ZeroCopyInPlace
    );

    // Baseline: sort all entries + second-pass copy of all blobs into dst_blob + append dir.
    let t_base = Instant::now();
    let mut sorted = entries.clone();
    sorted.sort_unstable_by_key(|e| (e.key_ord, e.part_id, e.cube_off));
    let mut dst_blob = Vec::with_capacity(blob_pool.len() + sorted.len() * 24 + 16);
    for e in &sorted {
        let s = e.cube_off as usize;
        dst_blob.extend_from_slice(&blob_pool[s..s + (e.cube_len as usize)]);
    }
    let base_dir_off = dst_blob.len() as u64;
    for e in &sorted {
        dst_blob.extend_from_slice(&e.key_ord.to_le_bytes());
        dst_blob.extend_from_slice(&e.cube_len.to_le_bytes());
        dst_blob.extend_from_slice(&e.part_id.to_le_bytes());
        dst_blob.extend_from_slice(&e.cube_off.to_le_bytes());
    }
    dst_blob.extend_from_slice(&base_dir_off.to_le_bytes());
    let base_us = t_base.elapsed().as_micros();

    // Optimized ZeroCopyInPlace: append dir + header directly to existing blob_pool.
    let t_opt = Instant::now();
    let opt_dir_off = blob_pool.len() as u64;
    blob_pool.reserve(entries.len() * 24 + 16);
    for e in &entries {
        blob_pool.extend_from_slice(&e.key_ord.to_le_bytes());
        blob_pool.extend_from_slice(&e.cube_len.to_le_bytes());
        blob_pool.extend_from_slice(&e.part_id.to_le_bytes());
        blob_pool.extend_from_slice(&e.cube_off.to_le_bytes());
    }
    blob_pool.extend_from_slice(&opt_dir_off.to_le_bytes());
    let opt_us = t_opt.elapsed().as_micros();

    assert_eq!(
        blob_pool, dst_blob,
        "ZeroCopyInPlace output must be bit-identical"
    );
    eprintln!(
        "[bench] pcw_finish N={N} ({nentries} entries, 6.4MiB): sort+recopy={base_us}us vs zero_copy_in_place={opt_us}us"
    );
}

#[test]
fn try_patch_enabled_with_entity_month() {
    let mut e = base_eligibility();
    e.old_em_len = 512_000;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled when old_em_len > 0"
    );

    e.fresh_em_len = 8_192;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled when both old_em_len > 0 and fresh_em_len > 0"
    );

    e.old_em_len = 0;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled when fresh_em_len > 0"
    );

    // Must still decline when excl sections are present.
    let mut with_excl = e;
    with_excl.old_excl_len = 64;
    assert!(!try_patch_eligible(with_excl));

    // Must allow off64 (4-9 GB scopes) once off64 gate is removed.
    let mut with_off64 = e;
    with_off64.off64 = true;
    assert!(
        try_patch_eligible(with_off64),
        "try_patch must be enabled for off64 scopes"
    );
}

#[test]
fn try_patch_enabled_with_off64_large_scope() {
    let mut e = base_eligibility();
    e.off64 = true;
    e.old_nkeys = 100_000;
    e.nplans = 1_000; // 1% dirty (< 6.25%)
    e.old_part_cubes_len = 5_000_000_000; // ~5 GB scope
    e.old_key_part_route_len = 64_000_000;
    e.old_em_len = 128_000_000;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled for 4-9 GB off64 scopes"
    );

    let mut with_excl = e;
    with_excl.fresh_excl_len = 64;
    assert!(!try_patch_eligible(with_excl));

    let mut with_ov = e;
    with_ov.has_delta_overlay = true;
    assert!(!try_patch_eligible(with_ov));

    let mut with_retired = e;
    with_retired.nretired_gens = 1;
    assert!(!try_patch_eligible(with_retired));
}

#[test]
fn em_span_coalescing_matches_per_cube_copy_and_benchmarks_speedup() {
    // Synthetic dataset: 20,000 old (entity, month) cubes + 200 fresh entries
    // interleaved every 100 keys (100 collisions merged + 100 new keys inserted).
    const N_OLD: usize = 20_000;
    const STEP: usize = 100;
    const CUBE_SZ: usize = 48;

    let mut old_blob = Vec::with_capacity(N_OLD * CUBE_SZ);
    let mut old_entries: Vec<(i64, u64, u64)> = Vec::with_capacity(N_OLD);
    for i in 0..N_OLD {
        let off = old_blob.len() as u64;
        for b in 0..CUBE_SZ {
            old_blob.push(((i.wrapping_mul(31) + b) & 0xFF) as u8);
        }
        // Even entity keys: 0, 2, 4, ...
        old_entries.push(((i as i64) * 2, off, CUBE_SZ as u64));
    }

    let mut fresh_blob = Vec::new();
    let mut fresh_entries: Vec<(i64, u64, u64)> = Vec::new();
    for j in 0..(N_OLD / STEP) {
        let off = fresh_blob.len() as u64;
        for b in 0..CUBE_SZ {
            fresh_blob.push(((j.wrapping_mul(17) + b + 7) & 0xFF) as u8);
        }
        // Alternate between colliding key (even) and new key (odd).
        let key = if j % 2 == 0 {
            ((j * STEP) as i64) * 2
        } else {
            ((j * STEP) as i64) * 2 + 1
        };
        fresh_entries.push((key, off, CUBE_SZ as u64));
    }

    let srcs: [&[u8]; 2] = [&old_blob, &fresh_blob];

    // Baseline: 1 stream_range copy per untouched cube.
    let t_base = Instant::now();
    let mut base_out = Vec::with_capacity(old_blob.len() + fresh_blob.len());
    let mut base_offs = Vec::with_capacity(N_OLD + fresh_entries.len());
    let mut base_calls = 0usize;
    let (mut oi, mut fi) = (0usize, 0usize);
    while oi < old_entries.len() || fi < fresh_entries.len() {
        let take_old = fi >= fresh_entries.len()
            || (oi < old_entries.len() && old_entries[oi].0 < fresh_entries[fi].0);
        let take_fresh = oi >= old_entries.len()
            || (fi < fresh_entries.len() && fresh_entries[fi].0 < old_entries[oi].0);
        if take_old {
            let (k, off, len) = old_entries[oi];
            let dst_off = base_out.len() as u64;
            base_out.extend_from_slice(&srcs[0][off as usize..(off + len) as usize]);
            base_offs.push((k, dst_off, len));
            base_calls += 1;
            oi += 1;
        } else if take_fresh {
            let (k, off, len) = fresh_entries[fi];
            let dst_off = base_out.len() as u64;
            base_out.extend_from_slice(&srcs[1][off as usize..(off + len) as usize]);
            base_offs.push((k, dst_off, len));
            base_calls += 1;
            fi += 1;
        } else {
            // Merge collision: XOR payloads as synthetic cube merge.
            let (k, o_off, len) = old_entries[oi];
            let (_, f_off, _) = fresh_entries[fi];
            let dst_off = base_out.len() as u64;
            for b in 0..(len as usize) {
                base_out.push(srcs[0][o_off as usize + b] ^ srcs[1][f_off as usize + b]);
            }
            base_offs.push((k, dst_off, len));
            oi += 1;
            fi += 1;
        }
    }
    let base_us = t_base.elapsed().as_micros();

    // Optimized: coalesce contiguous untouched spans.
    let t_opt = Instant::now();
    let mut opt_out = Vec::with_capacity(old_blob.len() + fresh_blob.len());
    let mut opt_offs = Vec::with_capacity(N_OLD + fresh_entries.len());
    let mut opt_calls = 0usize;
    let mut coal = EmCopySpanCoalescer::new();
    let (mut oi, mut fi) = (0usize, 0usize);
    while oi < old_entries.len() || fi < fresh_entries.len() {
        let take_old = fi >= fresh_entries.len()
            || (oi < old_entries.len() && old_entries[oi].0 < fresh_entries[fi].0);
        let take_fresh = oi >= old_entries.len()
            || (fi < fresh_entries.len() && fresh_entries[fi].0 < old_entries[oi].0);
        if take_old || take_fresh {
            let (src_idx, k, off, len) = if take_old {
                let (k, off, len) = old_entries[oi];
                oi += 1;
                (0usize, k, off, len)
            } else {
                let (k, off, len) = fresh_entries[fi];
                fi += 1;
                (1usize, k, off, len)
            };
            let (flush_prev, dst_off) = coal.push(src_idx, off, len, opt_out.len() as u64);
            if let Some(sp) = flush_prev {
                opt_out.extend_from_slice(
                    &srcs[sp.src_idx][sp.src_off as usize..(sp.src_off + sp.len) as usize],
                );
                opt_calls += 1;
            }
            opt_offs.push((k, dst_off, len));
        } else {
            if let Some(sp) = coal.flush() {
                opt_out.extend_from_slice(
                    &srcs[sp.src_idx][sp.src_off as usize..(sp.src_off + sp.len) as usize],
                );
                opt_calls += 1;
            }
            let (k, o_off, len) = old_entries[oi];
            let (_, f_off, _) = fresh_entries[fi];
            let dst_off = opt_out.len() as u64;
            for b in 0..(len as usize) {
                opt_out.push(srcs[0][o_off as usize + b] ^ srcs[1][f_off as usize + b]);
            }
            opt_offs.push((k, dst_off, len));
            oi += 1;
            fi += 1;
        }
    }
    if let Some(sp) = coal.flush() {
        opt_out.extend_from_slice(
            &srcs[sp.src_idx][sp.src_off as usize..(sp.src_off + sp.len) as usize],
        );
        opt_calls += 1;
    }
    let opt_us = t_opt.elapsed().as_micros();

    assert_eq!(
        opt_out, base_out,
        "coalesced em payload must be byte-identical"
    );
    assert_eq!(
        opt_offs, base_offs,
        "coalesced em offsets must be identical"
    );
    // 20,000 old + 200 fresh (100 merged, 100 inserted):
    // <= 201 old spans + 100 fresh spans = <= 301 total calls (vs 20,000 baseline calls).
    let old_spans_upper = (N_OLD / STEP) + 1;
    assert!(
        opt_calls <= old_spans_upper + 100,
        "expected <= {} coalesced copy calls, got {}",
        old_spans_upper + 100,
        opt_calls
    );
    eprintln!(
        "[bench] em_merge N_OLD={N_OLD} fresh=200: per_cube={base_us}us ({base_calls} calls) vs coalesced={opt_us}us ({opt_calls} calls)"
    );
}

#[test]
fn member_run_cap_and_mpost_rdep_thresholds() {
    assert_eq!(member_run_cap(256 * 1024), MEMBER_RUN_MIN);
    assert_eq!(member_run_cap(6 * 1024 * 1024), MEMBER_RUN_MIN);
    assert_eq!(member_run_cap(8 * 1024 * 1024), MEMBER_RUN_MIN);
    assert_eq!(
        member_run_cap(16 * 1024 * 1024),
        (16 * 1024 * 1024 / 128 / 6) as u32
    );
    assert_eq!(member_run_cap(64 * 1024 * 1024), MEMBER_RUN_MAX);

    assert!(!mpost_should_build_rdep(1, 10));
    assert!(!mpost_should_build_rdep(3, 10));
    assert!(mpost_should_build_rdep(4, 10));
    assert!(!mpost_should_build_rdep(4, 0));
}

#[test]
fn try_patch_enabled_for_nchanged_nonzero() {
    let mut e = base_eligibility();
    e.nchanged = 1;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled when nchanged > 0"
    );

    e.nchanged = 50;
    assert!(
        try_patch_eligible(e),
        "try_patch must be enabled for multi-member membership churn"
    );

    // Must still decline when retired_gens > 0.
    let mut with_retired = e;
    with_retired.nretired_gens = 1;
    assert!(!try_patch_eligible(with_retired));

    // Must still decline when >= 1/16 of keys are dirty.
    let mut too_many = e;
    too_many.nplans = 625;
    assert!(!try_patch_eligible(too_many));

    // Must still decline when delta_overlay is active.
    let mut with_ov = e;
    with_ov.has_delta_overlay = true;
    assert!(!try_patch_eligible(with_ov));
}
