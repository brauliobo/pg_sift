//! Behavioral tests for `PrefetchPlan` range coalescing, `PrefetchWindow`,
//! `TierPolicy` / `TtlPolicy` classification and catalog parsing, `TierMaint`
//! tier-out/rehydrate planning, and 2-phase safe orphan sweep.

use sift_f2_tier::{
    EMPTY_SHA256_HEX, InMemoryObjectStore, ObjectStore, PartMeta, PrefetchConfig, PrefetchPlan,
    PrefetchWindow, RawRange, SIFT_PART_EXT_EXPIRED, SIFT_PART_EXT_REMOTE,
    SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PART_FLAG_UNFROZEN,
    SIFT_TIER_BATCH_MAX, SIFT_TIER_BATCH_MIN, SIFT_TIER_DELETE_PENDING, SIFT_TIER_OBJ_V2,
    SIFT_TIER_REMOTE_ONLY, SweepGate, TierClass, TierDecision, TierMaint, TierPartRef,
    TierPolicyInput, TierRefTail, TierResult, TierStatus, TtlVerdict, classify_tier, classify_ttl,
    compute_cutoff, is_disposable_artifact, is_named_by_refs, mark_is_due, object_key,
    parse_orphan_marker, parse_tier_policy_row, parse_uri, part_eligible_for_tier, plan_ttl,
    sweep_scope, tier_batch_size, ttl_cut_gens, ttl_due_deletes, validate_tier_cache_dir,
};

#[test]
fn prefetch_plan_coalesces_within_gap_and_overfetch_and_splits_oversize() {
    // 1) Overlapping + contiguous unsorted inputs collapse to 1 exact range with 0 gap.
    let raw1 = [
        RawRange::new(2000, 1000),
        RawRange::new(0, 1500),
        RawRange::new(1500, 500),
        RawRange::new(500, 1000),
    ];
    let p1 = PrefetchPlan::plan_default(&raw1);
    assert_eq!(p1.ranges.len(), 1);
    assert_eq!(p1.ranges[0].off, 0);
    assert_eq!(p1.ranges[0].len, 3000);
    assert_eq!(p1.ranges[0].useful_bytes, 3000);
    assert_eq!(p1.ranges[0].gap_bytes, 0);

    // 2) Two 128 KiB ranges separated by 16 KiB gap (<= 64 KiB and 16 / 256 = 6.25% <= 12.5%)
    // coalesce into 1 GET!
    let k = 1024u64;
    let raw2 = [
        RawRange::new(0, 128 * k),
        RawRange::new((128 + 16) * k, 128 * k),
    ];
    let p2 = PrefetchPlan::plan_default(&raw2);
    assert_eq!(p2.ranges.len(), 1);
    assert_eq!(p2.ranges[0].len, (256 + 16) * k);
    assert_eq!(p2.total_useful_bytes(), 256 * k);
    assert_eq!(p2.total_gap_bytes(), 16 * k);

    // 3) Same 16 KiB gap between two tiny 4 KiB ranges -> 16 / 8 = 200% > 12.5% -> NOT coalesced!
    let raw3 = [RawRange::new(0, 4 * k), RawRange::new((4 + 16) * k, 4 * k)];
    let p3 = PrefetchPlan::plan_default(&raw3);
    assert_eq!(p3.ranges.len(), 2);

    // 4) Gap > 64 KiB (even with huge useful bytes) -> NOT coalesced!
    let raw4 = [
        RawRange::new(0, 1024 * k),
        RawRange::new((1024 + 65) * k, 1024 * k),
    ];
    let p4 = PrefetchPlan::plan_default(&raw4);
    assert_eq!(p4.ranges.len(), 2);

    // 5) Single 5 MiB range splits into 2 MiB + 2 MiB + 1 MiB pieces under default 2 MiB cap.
    let p5 = PrefetchPlan::plan(&[RawRange::new(0, 5 << 20)], &PrefetchConfig::default());
    assert_eq!(p5.ranges.len(), 3);
    assert_eq!(p5.ranges[0].len, 2 << 20);
    assert_eq!(p5.ranges[1].len, 2 << 20);
    assert_eq!(p5.ranges[2].len, 1 << 20);
}

#[test]
fn prefetch_window_serves_and_evicts_behind_cursor() {
    let mut win = PrefetchWindow::new();
    win.publish(100, b"hello ".to_vec());
    win.publish(106, b"world!".to_vec());
    assert!(win.is_covered(100, 6));
    assert_eq!(
        win.serve(100, 12).as_deref(),
        Some(b"hello world!".as_slice())
    );
    assert_eq!(win.stats().served_hits, 1);

    // Advance cursor past first buffer -> only first buffer evicted.
    win.advance(106);
    assert_eq!(win.stats().evicted_buffers, 1);
    assert_eq!(win.stats().ready_bytes, 6);
    assert_eq!(win.serve(100, 6), None);
    assert_eq!(win.serve(106, 6).as_deref(), Some(b"world!".as_slice()));
}

#[test]
fn tier_policy_parsing_uri_validation_and_cutoff_saturation() -> TierResult<()> {
    // Valid file://, s3://, and r2:// policies.
    let file_pol = parse_tier_policy_row(&TierPolicyInput {
        policy_id: 1,
        uri: "file:///var/lib/sift-cold/",
        endpoint: None,
        move_after_us: 7 * 86_400 * 1_000_000,
        cache_mb: 256,
        scope_id: 42,
        db_oid: 16384,
    })?;
    assert_eq!(file_pol.cache_budget_bytes(), 256u64 << 20);
    assert!(!file_pol.is_foreign_db(16384));
    assert!(file_pol.is_foreign_db(99999));

    let r2_pol = parse_tier_policy_row(&TierPolicyInput {
        policy_id: 2,
        uri: "r2://my-bucket/cold/prefix",
        endpoint: Some("https://acct.r2.cloudflarestorage.com"),
        move_after_us: 3600 * 1_000_000,
        cache_mb: 512,
        scope_id: 43,
        db_oid: 16384,
    })?;
    assert_eq!(
        r2_pol.endpoint.as_deref(),
        Some("https://acct.r2.cloudflarestorage.com")
    );

    // r2:// without endpoint is rejected.
    let r2_err = parse_tier_policy_row(&TierPolicyInput {
        policy_id: 3,
        uri: "r2://my-bucket/prefix",
        endpoint: None,
        move_after_us: 1000,
        cache_mb: 64,
        scope_id: 1,
        db_oid: 1,
    })
    .err();
    assert_eq!(r2_err.map(|e| e.status), Some(TierStatus::Uri));

    // Malformed URIs rejected.
    for bad in [
        "http://bucket/path",
        "file://relative/path",
        "s3://ab/too-short-bucket",
        "s3://valid-bucket/../escape",
        "s3://valid-bucket/a?query=1",
    ] {
        assert_eq!(
            parse_uri(bad).err().map(|e| e.status),
            Some(TierStatus::Uri)
        );
    }

    // tier_cache_dir validation.
    validate_tier_cache_dir("", Some("/var/lib/pg/data"))?;
    validate_tier_cache_dir("/mnt/nvme/sift-cache", Some("/var/lib/pg/data"))?;
    assert!(validate_tier_cache_dir("relative/cache", None).is_err());
    assert!(validate_tier_cache_dir("/mnt/nvme/../bad", None).is_err());
    assert!(validate_tier_cache_dir("/var/lib/pg/data/cache", Some("/var/lib/pg/data")).is_err());

    // Cutoff saturation matches test/unit/col/f2/tier_policy.c: never wraps to i64::MAX!
    assert_eq!(compute_cutoff(i64::MIN + 10, 100, 1), i64::MIN);
    assert_eq!(compute_cutoff(10_000, 3_000, 1_000), 7);
    assert_eq!(compute_cutoff(10_001, 3_000, 1_000), 8);

    // Dynamic batch sizing clamps to [8, 256].
    assert_eq!(tier_batch_size(0), SIFT_TIER_BATCH_MIN);
    assert_eq!(tier_batch_size(10), SIFT_TIER_BATCH_MIN);
    assert_eq!(tier_batch_size(100), 50);
    assert_eq!(tier_batch_size(10_000), SIFT_TIER_BATCH_MAX);
    Ok(())
}

fn settled_l2_part(part_gen: u64, time_min: i64, time_max: i64, byte_len: u64) -> PartMeta {
    PartMeta {
        part_gen,
        part_id: 0,
        level: 2,
        flags: SIFT_PART_FLAG_ALL_VISIBLE,
        ext_flags: 0,
        has_dv: false,
        has_local_header: true,
        has_time: true,
        time_min,
        time_max,
        max_xid: 50,
        byte_len,
        recent_hits: 0,
    }
}

#[test]
fn tier_policy_and_maint_tier_evict_and_rehydrate_decisions() -> TierResult<()> {
    let mut pol = parse_tier_policy_row(&TierPolicyInput {
        policy_id: 1,
        uri: "s3://bucket/prefix",
        endpoint: None,
        move_after_us: 1000,
        cache_mb: 128,
        scope_id: 7,
        db_oid: 100,
    })?;
    pol.warm_after_us = Some(400);
    pol.min_part_bytes = 10_000;

    let now = 2000i64; // cold_cutoff = 1000, warm_cutoff = 1600, ttl_cutoff = 500
    let hot = settled_l2_part(1, 1700, 1900, 50_000);
    let warm = settled_l2_part(2, 1100, 1500, 50_000);
    let cold_ok = settled_l2_part(3, 600, 900, 50_000);
    let cold_too_small = settled_l2_part(4, 600, 900, 1024);
    let cold_l1 = PartMeta {
        level: 1,
        ..settled_l2_part(5, 600, 900, 50_000)
    };
    let cold_packed = PartMeta {
        flags: SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_PACKED_SLOT,
        ..settled_l2_part(6, 600, 900, 50_000)
    };
    let expired_settled = settled_l2_part(7, 100, 400, 50_000);
    let expired_unfrozen = PartMeta {
        flags: SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_UNFROZEN,
        ..settled_l2_part(8, 100, 400, 50_000)
    };
    let partial_ttl = settled_l2_part(9, 400, 600, 50_000);
    let remote_hot_hits = PartMeta {
        ext_flags: SIFT_PART_EXT_REMOTE,
        has_local_header: false,
        recent_hits: 25,
        ..settled_l2_part(10, 600, 800, 50_000)
    };
    let remote_recalled = PartMeta {
        ext_flags: SIFT_PART_EXT_REMOTE,
        has_local_header: false,
        recent_hits: 1,
        ..settled_l2_part(11, 1100, 1200, 50_000)
    };
    let remote_cold_idle = PartMeta {
        ext_flags: SIFT_PART_EXT_REMOTE,
        has_local_header: false,
        recent_hits: 2,
        ..settled_l2_part(12, 600, 800, 50_000)
    };
    let stale_marked = PartMeta {
        ext_flags: SIFT_PART_EXT_EXPIRED,
        ..settled_l2_part(13, 1500, 1800, 50_000)
    };

    // Tier classification (Hot / Warm / Cold).
    assert_eq!(classify_tier(&hot, &pol, now, 1), TierClass::Hot);
    assert_eq!(classify_tier(&warm, &pol, now, 1), TierClass::Warm);
    assert_eq!(classify_tier(&cold_ok, &pol, now, 1), TierClass::Cold);
    assert_eq!(
        classify_tier(&cold_too_small, &pol, now, 1),
        TierClass::Warm
    );

    // Eligibility checks.
    assert!(part_eligible_for_tier(&cold_ok, 1000));
    assert!(!part_eligible_for_tier(&cold_l1, 1000));
    assert!(!part_eligible_for_tier(&cold_packed, 1000));
    assert!(!part_eligible_for_tier(&hot, 1000));

    // TTL classification & planning.
    assert_eq!(classify_ttl(&expired_settled, 500), TtlVerdict::Expired);
    assert_eq!(classify_ttl(&partial_ttl, 500), TtlVerdict::Partial);
    assert_eq!(classify_ttl(&hot, 500), TtlVerdict::Keep);
    let ttl_parts = [
        expired_settled,
        expired_unfrozen,
        partial_ttl,
        stale_marked,
        hot,
    ];
    let tplan = plan_ttl(&ttl_parts, 500, 100);
    assert_eq!(tplan.drop_gens, vec![7]);
    assert_eq!(tplan.mark_gens, vec![8]);
    assert_eq!(tplan.unmark_gens, vec![13]);
    assert_eq!(tplan.npartial, 1);
    assert_eq!(tplan.nkeep, 2);
    assert_eq!(ttl_cut_gens(&ttl_parts, 500, 100), vec![9]);

    // Tier-out plan skips delta partitions and foreign DBs, selects eligible parts >= min_part_bytes.
    let all_parts = [
        hot,
        warm,
        cold_ok,
        cold_too_small,
        cold_l1,
        cold_packed,
        remote_hot_hits,
        remote_recalled,
        remote_cold_idle,
    ];
    let out_plan = TierMaint::plan_tier_out(&pol, 100, &all_parts, false, now, 1);
    assert_eq!(
        out_plan
            .candidates
            .iter()
            .map(|c| c.part_gen)
            .collect::<Vec<_>>(),
        vec![3]
    );
    assert!(
        TierMaint::plan_tier_out(&pol, 100, &all_parts, true, now, 1)
            .candidates
            .is_empty()
    );
    assert!(
        TierMaint::plan_tier_out(&pol, 999, &all_parts, false, now, 1)
            .candidates
            .is_empty()
    );

    // Rehydrate plan selects hot-accessed (gen 10) and policy-recalled (gen 11), not idle cold (12).
    let reh = TierMaint::plan_rehydrate(Some(&pol), &all_parts, now, 1, 10, 0);
    assert_eq!(
        reh.candidates
            .iter()
            .map(|c| c.part_gen)
            .collect::<Vec<_>>(),
        vec![10, 11]
    );

    // Integrated per-part lifecycle decision.
    assert_eq!(
        TierMaint::decide_part(&expired_settled, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::ExpireDrop
    );
    assert_eq!(
        TierMaint::decide_part(&expired_unfrozen, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::ExpireMark
    );
    assert_eq!(
        TierMaint::decide_part(&stale_marked, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::ExpireUnmark
    );
    assert_eq!(
        TierMaint::decide_part(&cold_ok, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::TierOut
    );
    assert_eq!(
        TierMaint::decide_part(&remote_hot_hits, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::Rehydrate
    );
    assert_eq!(
        TierMaint::decide_part(&hot, Some(&pol), Some(500), now, 1, 100, 10),
        TierDecision::KeepLocal
    );

    // Due deletes helper.
    let r_due = TierPartRef {
        part_gen: 50,
        flags: SIFT_TIER_REMOTE_ONLY | SIFT_TIER_DELETE_PENDING,
        expires_at: 1000,
        ..TierPartRef::default()
    };
    let r_future = r_due.expire(1000, 3600);
    assert_eq!(ttl_due_deletes(&[r_due, r_future], 1500), vec![50]);
    Ok(())
}

#[test]
fn safe_two_phase_orphan_sweep_respects_lsn_grace_readers_and_foreign_keys() -> TierResult<()> {
    let scope = 0x42u64;
    let store = InMemoryObjectStore::new();

    let live_key = object_key(scope, 10, 0, 1, true);
    let orphan_key = object_key(scope, 10, 0, 2, true);
    let foreign_key = format!("r{scope:016x}/README-do-not-delete.txt");
    let tmp_artifact = format!("r{scope:016x}/partial-upload-123");

    for k in [&live_key, &orphan_key, &foreign_key, &tmp_artifact] {
        store.put(k, b"payload", EMPTY_SHA256_HEX)?;
    }

    let live_ref = TierPartRef {
        part_gen: 1,
        part_id: 0,
        flags: SIFT_TIER_REMOTE_ONLY | SIFT_TIER_OBJ_V2,
        byte_len: 7,
        header_len: 1,
        rel_number: 10,
        tail: TierRefTail::V2(Default::default()),
        ..TierPartRef::default()
    };
    let refs = [live_ref];
    assert!(is_named_by_refs(scope, &live_key, &refs));
    assert!(!is_named_by_refs(scope, &orphan_key, &refs));
    assert!(is_disposable_artifact(&tmp_artifact));
    assert!(!is_disposable_artifact(&foreign_key));

    // Pass 1 at t=1000, lsn=500: orphan gets marked, disposable artifact deleted, foreign untouched.
    let gate1 = SweepGate {
        now_s: 1000,
        grace_s: 3600,
        lsn: 500,
        slots_lsn: 0,
        replay_lsn: u64::MAX,
        readers_active: false,
    };
    let t1 = sweep_scope(&store, scope, &refs, &gate1)?;
    assert_eq!(t1.marked, 1);
    assert_eq!(t1.deleted, 1);
    assert!(store.head(&orphan_key).is_ok());
    assert!(store.head(&live_key).is_ok());
    assert!(store.head(&foreign_key).is_ok());
    assert_eq!(
        store.head(&tmp_artifact).err().map(|e| e.status),
        Some(TierStatus::NotFound)
    );

    // Marker key parses back accurately.
    let listing = store.list_prefix(&format!("r{scope:016x}/"), None, 32)?;
    let marker_key = listing
        .keys
        .iter()
        .find(|k| parse_orphan_marker(k).is_some())
        .cloned()
        .ok_or_else(|| sift_f2_tier::TierError::arg("missing marker"))?;
    let parsed_mark = parse_orphan_marker(&marker_key)
        .ok_or_else(|| sift_f2_tier::TierError::arg("parse marker"))?;
    assert_eq!(parsed_mark.obj_key, orphan_key);
    assert_eq!(parsed_mark.marked_s, 1000);
    assert_eq!(parsed_mark.marked_lsn, 500);

    // Pass 2: blocked by grace, lagging slot, lagging standby replay, or active readers.
    assert!(!mark_is_due(
        &SweepGate {
            now_s: 4599,
            grace_s: 3600,
            lsn: 600,
            slots_lsn: 600,
            replay_lsn: 600,
            readers_active: false,
        },
        1000,
        500
    ));
    assert!(!mark_is_due(
        &SweepGate {
            now_s: 5000,
            grace_s: 3600,
            lsn: 600,
            slots_lsn: 499,
            replay_lsn: 600,
            readers_active: false,
        },
        1000,
        500
    ));
    assert!(!mark_is_due(
        &SweepGate {
            now_s: 5000,
            grace_s: 3600,
            lsn: 600,
            slots_lsn: 600,
            replay_lsn: 499,
            readers_active: false,
        },
        1000,
        500
    ));
    let gate_blocked = SweepGate {
        now_s: 5000,
        grace_s: 3600,
        lsn: 600,
        slots_lsn: 600,
        replay_lsn: 600,
        readers_active: true,
    };
    let t2 = sweep_scope(&store, scope, &refs, &gate_blocked)?;
    assert_eq!(t2.waiting, 1);
    assert_eq!(t2.deleted, 0);
    assert!(store.head(&orphan_key).is_ok());

    // Pass 3: all gates satisfied -> deletes orphan object AND its marker; live & foreign stay!
    let gate_ready = SweepGate {
        readers_active: false,
        ..gate_blocked
    };
    let t3 = sweep_scope(&store, scope, &refs, &gate_ready)?;
    assert_eq!(t3.deleted, 1);
    assert_eq!(t3.waiting, 0);
    assert_eq!(
        store.head(&orphan_key).err().map(|e| e.status),
        Some(TierStatus::NotFound)
    );
    assert_eq!(
        store.head(&marker_key).err().map(|e| e.status),
        Some(TierStatus::NotFound)
    );
    assert!(store.head(&live_key).is_ok());
    assert!(store.head(&foreign_key).is_ok());
    Ok(())
}
