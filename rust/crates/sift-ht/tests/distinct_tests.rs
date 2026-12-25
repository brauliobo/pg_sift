use std::collections::{HashMap, HashSet};

use sift_host::{MemHost, SiftError};
use sift_ht::{
    CanonF64KeyOps, DictSeen, DictSrc, DistinctKey, DistinctSet, DistinctTier, DistinctU64,
    FUSED_MAX_ARMS, FusedDistinct, GenericInterner, KeyOps, MemSpillStore, TieredConfig, TieredSet,
    hash_bytes,
};

#[test]
fn distinct_set_multi_slot_and_multi_level_spill_parity() -> Result<(), SiftError> {
    let host = MemHost::new();
    // Tight 16 KiB budget forces multi-level spilling across 6 slots.
    let mut d = DistinctSet::new(16 * 1024);
    let mut ref_sets: Vec<HashSet<Vec<u8>>> = (0..6).map(|_| HashSet::new()).collect();

    for i in 0..12_000u64 {
        let slot = (i % 6) as u32;
        let payload = format!("entity-{}-{}", slot, i % 1_750);
        d.add(&host, slot, payload.as_bytes())?;
        ref_sets[slot as usize].insert(payload.into_bytes());
    }

    assert!(d.has_spilled());
    let mut visited: Vec<HashSet<Vec<u8>>> = (0..6).map(|_| HashSet::new()).collect();
    let mut dup_seen = false;
    d.finish_with_visitor(&host, |slot, key| {
        if !visited[slot as usize].insert(key.to_vec()) {
            dup_seen = true;
        }
    })?;

    assert!(
        !dup_seen,
        "finish_with_visitor must emit every distinct key exactly once"
    );
    assert!(d.stats().spilled_records > 0);
    assert!(d.stats().max_level >= 1);
    for slot in 0..6u32 {
        assert_eq!(d.count(slot), ref_sets[slot as usize].len() as u64);
        assert_eq!(visited[slot as usize], ref_sets[slot as usize]);
    }
    assert_eq!(
        d.total_count(),
        ref_sets.iter().map(|s| s.len() as u64).sum::<u64>()
    );
    Ok(())
}

#[test]
fn distinct_key_canonicalization_f64_decimal_and_tuples() -> Result<(), SiftError> {
    let host = MemHost::new();
    let mut d = DistinctSet::new(64 * 1024);

    // -0.0 == +0.0 and distinct NaN payloads collapse to one distinct key.
    let mut k1 = DistinctKey::new();
    k1.push_f64(0.0);
    let mut k2 = DistinctKey::new();
    k2.push_f64(-0.0);
    assert_eq!(k1, k2);

    let mut kn1 = DistinctKey::new();
    kn1.push_f64(f64::NAN);
    let mut kn2 = DistinctKey::new();
    kn2.push_f64(f64::from_bits(0x7FF8_0000_0000_0123));
    assert_eq!(kn1, kn2);

    // Decimal 1.0 == 1.00 and 0.00 == 0.
    let mut kd1 = DistinctKey::new();
    kd1.push_decimal(10, 1);
    let mut kd2 = DistinctKey::new();
    kd2.push_decimal(100, 2);
    assert_eq!(kd1, kd2);

    let mut kz1 = DistinctKey::new();
    kz1.push_decimal(0, 0);
    let mut kz2 = DistinctKey::new();
    kz2.push_decimal(0, 4);
    assert_eq!(kz1, kz2);

    // Multi-column tuple distinguishes (NULL, "a") from ("a", NULL) and ("ab", "") from ("a", "b").
    let mut t1 = DistinctKey::new();
    t1.push_null();
    t1.push_bytes(b"a");
    let mut t2 = DistinctKey::new();
    t2.push_bytes(b"a");
    t2.push_null();
    let mut t3 = DistinctKey::new();
    t3.push_bytes(b"ab");
    t3.push_bytes(b"");
    let mut t4 = DistinctKey::new();
    t4.push_bytes(b"a");
    t4.push_bytes(b"b");

    for k in [
        &k1, &k2, &kn1, &kn2, &kd1, &kd2, &kz1, &kz2, &t1, &t2, &t3, &t4,
    ] {
        d.add_key(&host, 0, k)?;
    }
    d.finish(&host)?;
    // Unique keys: {0.0, NaN, 1.0, dec(0), t1, t2, t3, t4} = 8 distinct keys.
    assert_eq!(d.count(0), 8);
    Ok(())
}

#[test]
fn tiered_set_four_tier_promotions_and_exact_parity() -> Result<(), SiftError> {
    let host = MemHost::new();
    let cfg = TieredConfig {
        open_hash_limit: 64,
        compressed_byte_limit: 2_048,
        budget_bytes: 16 * 1024,
        run_stage_cap: 64,
    };
    let mut ts = TieredSet::with_config(MemSpillStore::new(), cfg);
    let mut expected: HashSet<u64> = HashSet::new();

    // Tier 0: Inline (0..=8 distinct values, 0 heap bytes, includes 0 and u64::MAX).
    assert_eq!(ts.tier(), DistinctTier::Inline);
    assert_eq!(ts.memory_bytes(), 0);
    let initial = [0u64, 42, u64::MAX, 42, 7, 100, 0, 200, 300, 400];
    ts.insert_batch(&host, &initial)?;
    for &v in &initial {
        expected.insert(v);
    }
    assert_eq!(expected.len(), 8);
    assert_eq!(ts.tier(), DistinctTier::Inline);
    assert_eq!(ts.memory_bytes(), 0);
    assert_eq!(ts.count(), 8);

    // Promote Tier 0 -> Tier 1 (OpenHash) on 9th distinct value.
    ts.insert(&host, 600)?;
    expected.insert(600);
    assert_eq!(ts.tier(), DistinctTier::OpenHash);
    assert_eq!(ts.count(), 9);

    // Stay in Tier 1 up to open_hash_limit (64), then promote to Tier 2 (CompressedRuns).
    for v in 1_000..1_080u64 {
        ts.insert(&host, v)?;
        ts.insert(&host, v)?; // duplicate
        expected.insert(v);
    }
    assert_eq!(ts.tier(), DistinctTier::CompressedRuns);
    assert_eq!(ts.count(), expected.len() as u64);

    // Dense clustered values stay compact in Tier 2 (~1 byte per delta).
    for v in 2_000..3_200u64 {
        ts.insert(&host, v)?;
        expected.insert(v);
    }
    assert_eq!(ts.tier(), DistinctTier::CompressedRuns);
    assert_eq!(ts.count(), expected.len() as u64);

    // Push past compressed_byte_limit with wide-stride values -> promotes to Tier 3 (Spillable).
    for i in 0..8_000u64 {
        let v = i.wrapping_mul(1_000_003).wrapping_add(17);
        ts.insert(&host, v)?;
        expected.insert(v);
        if i % 5 == 0 {
            ts.insert(&host, v)?;
        }
    }
    assert_eq!(ts.tier(), DistinctTier::Spillable);

    ts.add_nan();
    assert!(ts.has_nan());

    let mut visited = HashSet::new();
    ts.visit_values(&host, |v| {
        assert!(visited.insert(v));
    })?;
    assert_eq!(visited, expected);
    assert_eq!(ts.finish(&host)?, expected.len() as u64);
    assert_eq!(ts.finish_with_nan(&host)?, expected.len() as u64 + 1);
    Ok(())
}

#[test]
fn fused_distinct_64_arm_exact_parity_open_and_radix() {
    // Low radix_cap (256) forces escalation from open-addressed table -> 64 radix buckets.
    let mut fused = FusedDistinct::with_radix_cap(8 * 1024 * 1024, 256);
    let mut ref_arms: HashMap<u32, Vec<HashSet<u64>>> = HashMap::new();

    let n_rows = 25_000u64;
    let mut gids = Vec::with_capacity(512);
    let mut vals = Vec::with_capacity(512);
    let mut masks = Vec::with_capacity(512);

    for i in 0..n_rows {
        let gid = (i % 32) as u32;
        let val = (i.wrapping_mul(73) ^ (i >> 3)) % 1_500;
        // Exercise all 64 arms, including bit 0, bit 63, multi-arm overlaps, and empty masks.
        let arm_a = (i % FUSED_MAX_ARMS as u64) as u32;
        let arm_b = ((i * 7 + 13) % FUSED_MAX_ARMS as u64) as u32;
        let mask = if i % 19 == 0 {
            0u64
        } else if i % 11 == 0 {
            u64::MAX
        } else {
            (1u64 << arm_a) | (1u64 << arm_b) | (1u64 << 63)
        };

        gids.push(gid);
        vals.push(val);
        masks.push(mask);

        if mask != 0 {
            let entry = ref_arms
                .entry(gid)
                .or_insert_with(|| (0..FUSED_MAX_ARMS).map(|_| HashSet::new()).collect());
            let mut m = mask;
            while m != 0 {
                let arm = m.trailing_zeros() as usize;
                entry[arm].insert(val);
                m &= m - 1;
            }
        }

        if gids.len() == 512 {
            let accepted = fused.add_batch(&gids, &vals, &masks);
            assert_eq!(accepted, gids.len());
            gids.clear();
            vals.clear();
            masks.clear();
        }
    }
    if !gids.is_empty() {
        assert_eq!(fused.add_batch(&gids, &vals, &masks), gids.len());
    }

    assert!(
        fused.is_radix_mode(),
        "expected escalation to 64 radix buckets"
    );

    let counts = fused.arm_counts();
    assert_eq!(counts.len(), ref_arms.len());
    for (gid, expected_sets) in &ref_arms {
        let got = counts.get(gid);
        assert!(got.is_some());
        if let Some(arr) = got {
            for arm in 0..FUSED_MAX_ARMS {
                assert_eq!(
                    arr[arm],
                    expected_sets[arm].len() as u64,
                    "mismatch for gid={gid} arm={arm}"
                );
            }
        }
    }

    // Verify drain yields each distinct (gid, val) exactly once with identical total pairs.
    let mut drained_pairs: HashMap<(u32, u64), u64> = HashMap::new();
    fused.drain(|gid, val, mask| {
        let prev = drained_pairs.insert((gid, val), mask);
        assert!(prev.is_none());
    });
    assert!(!drained_pairs.is_empty());

    // Verify tight-budget batch rejection on FusedDistinct & DistinctU64.
    let mut tight_fused = FusedDistinct::with_radix_cap(4096, 128);
    let tgids: Vec<u32> = (0..2_000).map(|i| i % 8).collect();
    let tvals: Vec<u64> = (0..2_000).collect();
    let tmasks: Vec<u64> = vec![1; 2_000];
    let took = tight_fused.add_batch(&tgids, &tvals, &tmasks);
    assert!(took > 0 && took < 2_000);

    let mut du = DistinctU64::new(2048);
    assert!(du.add(0));
    assert!(du.add(0));
    assert_eq!(du.len(), 1);
    let vals_u64: Vec<u64> = (0..1_000).collect();
    let accepted = du.add_batch(&vals_u64);
    assert!(accepted > 0 && accepted < 1_000);
}

#[test]
fn dict_seen_multi_part_dedup_and_spillover() -> Result<(), SiftError> {
    let host = MemHost::new();

    // Build two part dictionaries with overlapping strings in different code orders.
    let make_dict = |gen_id: u64, words: &[&str]| -> (Vec<u32>, Vec<u8>, u64) {
        let mut offsets = vec![0u32];
        let mut bytes = Vec::new();
        for w in words {
            bytes.extend_from_slice(w.as_bytes());
            offsets.push(bytes.len() as u32);
        }
        (offsets, bytes, gen_id)
    };

    let (off1, bytes1, gen1) = make_dict(1, &["alpha", "beta", "gamma", "delta"]);
    let (off2, bytes2, gen2) = make_dict(2, &["delta", "epsilon", "alpha", "zeta"]);
    let src1 = DictSrc {
        gen_id: gen1,
        offsets: &off1,
        bytes: &bytes1,
    };
    let src2 = DictSrc {
        gen_id: gen2,
        offsets: &off2,
        bytes: &bytes2,
    };

    // Case 1: Fits in DictSeen -> exact() returns Some(count) with zero spillover.
    let mut ds = DictSeen::new(64 * 1024);
    let mut spilled = Vec::new();
    let codes1 = [0u32, 1, 2, 0, 3]; // alpha, beta, gamma, alpha, delta
    let take1 = [0b10111u64]; // rows 0, 1, 2, 4 (skip row 3)
    let valid1 = [0b10101u64]; // rows 0, 2, 4 -> alpha, gamma, delta
    assert!(ds.add_batch(&src1, &codes1, &take1, Some(&valid1), 5, |s| {
        spilled.push(s.to_vec())
    }));
    ds.add_whole_part(&src2, |s| spilled.push(s.to_vec()));
    let exact = ds.exact(|s| spilled.push(s.to_vec()));
    assert_eq!(exact, Some(5)); // {alpha, gamma, delta, epsilon, zeta}
    assert!(spilled.is_empty());

    // Case 2: Tight cap forces spillover into DistinctSet while preserving exact count.
    let mut tight = DictSeen::with_exact_cap(64);
    let mut exact_sink = DistinctSet::new(64 * 1024);
    let mut expected = HashSet::new();

    for part in 1..=10u64 {
        let words: Vec<String> = (0..30)
            .map(|i| format!("dict-val-{:03}", (i + part * 7) % 100))
            .collect();
        let word_refs: Vec<&str> = words.iter().map(String::as_str).collect();
        let (off, bytes, gen_id) = make_dict(part, &word_refs);
        let src = DictSrc {
            gen_id,
            offsets: &off,
            bytes: &bytes,
        };
        for w in &words {
            expected.insert(w.clone().into_bytes());
        }
        tight.add_whole_part(&src, |s| {
            let _ = exact_sink.add(&host, 0, s);
        });
    }
    assert!(tight.has_emitted());
    tight.drain(|s| {
        let _ = exact_sink.add(&host, 0, s);
    });
    exact_sink.finish(&host)?;
    assert_eq!(exact_sink.count(0), expected.len() as u64);
    Ok(())
}

#[derive(Copy, Clone, Debug)]
struct CaseInsensitiveOps;

impl KeyOps for CaseInsensitiveOps {
    type Key<'a> = str;
    type Owned = String;

    fn hash_key(&self, key: &str) -> u32 {
        let lower = key.to_ascii_lowercase();
        let h = hash_bytes(lower.as_bytes());
        (h ^ (h >> 32)) as u32
    }

    fn eq_owned(&self, owned: &String, key: &str) -> bool {
        owned.eq_ignore_ascii_case(key)
    }

    fn to_owned(&self, key: &str) -> String {
        key.to_owned()
    }

    fn owned_bytes(&self, owned: &String) -> usize {
        owned.len()
    }
}

#[test]
fn generic_interner_bytes_f64_and_custom_ops() -> Result<(), SiftError> {
    let mut interner = GenericInterner::new();
    interner.presize(512);

    let mut codes = HashMap::new();
    for i in 0..2_000u32 {
        let s = format!("key-string-{:04}", i % 600);
        let c = interner.intern_str(&s)?;
        assert!(c >= 1);
        if let Some(&prev) = codes.get(&s) {
            assert_eq!(c, prev);
        } else {
            codes.insert(s.clone(), c);
        }
        assert_eq!(interner.find_str(&s), Some(c));
        assert_eq!(interner.get_bytes(c), Some(s.as_bytes()));
    }
    assert_eq!(interner.len(), 600);
    assert!(interner.memory_bytes() > 0);
    interner.reset();
    assert!(interner.is_empty());
    assert_eq!(interner.find_str("key-string-0000"), None);

    // Canonical f64 interner: -0.0 == +0.0 and NaN == NaN.
    let mut f64_int = GenericInterner::with_ops(CanonF64KeyOps);
    let c_pos_zero = f64_int.intern(&0.0)?;
    let c_neg_zero = f64_int.intern(&-0.0)?;
    assert_eq!(c_pos_zero, c_neg_zero);
    let c_nan1 = f64_int.intern(&f64::NAN)?;
    let c_nan2 = f64_int.intern(&f64::from_bits(0x7FF8_0000_0000_0777))?;
    assert_eq!(c_nan1, c_nan2);
    assert_eq!(f64_int.len(), 2);

    // Custom case-insensitive collation KeyOps + work_mem limit.
    let mut ci = GenericInterner::with_ops(CaseInsensitiveOps).with_max_bytes(2048);
    let c1 = ci.intern("Lisbon")?;
    let c2 = ci.intern("LISBON")?;
    let c3 = ci.intern("lisbon")?;
    assert_eq!(c1, c2);
    assert_eq!(c2, c3);
    assert_eq!(ci.len(), 1);
    assert!(ci.code_hash(c1).is_some());
    Ok(())
}
