use std::collections::HashMap;
use std::sync::Mutex;

use sift_host::SiftError;
use sift_ht::{
    HT_GROUP_WIDTH, HT_MIN_SLOTS, HtConfig, InlineKey16, SaltedHt, TWOLEVEL_BUCKETS,
    TWOLEVEL_THRESHOLD, TwoLevelHt, TwoLevelLoc, UpsertOutcome, hash_bytes, hash_inline_key,
    hash_lenpfx, hash_wide_key, hash1,
};
use sift_simd::{SimdMode, rebind_mode};

static SIMD_LOCK: Mutex<()> = Mutex::new(());

fn expected_capacity(n: usize) -> usize {
    let mut cap = HT_MIN_SLOTS;
    while n > (cap / 8) * 7 {
        cap *= 2;
    }
    cap
}

fn key16(id: u64) -> InlineKey16 {
    InlineKey16::new(id, id.wrapping_mul(7).wrapping_add(1))
}

#[test]
fn salted_growth_curve_and_load_factor_exact() -> Result<(), SiftError> {
    let mut ht = SaltedHt::new(1);
    assert_eq!(ht.capacity(), 64);
    assert_eq!(ht.grow_at(), 56);

    for n in 1..=5_000usize {
        let id = n as u64;
        let out = ht.upsert(hash1(id), key16(id))?;
        assert!(out.is_inserted());
        if let Some(idx) = out.index() {
            ht.slot_mut(idx).agg.set_i64_at(0, id as i64);
        }
        let cap = expected_capacity(n);
        assert_eq!(ht.capacity(), cap);
        assert_eq!(ht.grow_at(), (cap / 8) * 7);
        assert_eq!(ht.len(), n);
        assert!(ht.len() <= ht.grow_at());
        // Verify mirrored control tail matches prefix.
        let ctrl = ht.ctrl_bytes();
        assert_eq!(&ctrl[..HT_GROUP_WIDTH], &ctrl[cap..cap + HT_GROUP_WIDTH]);
    }

    assert_eq!(ht.iter().count(), 5_000);
    for n in 1..=5_000u64 {
        let idx = ht.find(hash1(n), key16(n));
        assert!(idx.is_some());
        if let Some(i) = idx {
            assert_eq!(ht.slot(i).agg.i64_at(0), n as i64);
        }
    }

    // Batch upsert growth boundary: 100 + 12 fits in 128 (7/8 = 112), +1 grows to 256.
    let mut bht = SaltedHt::new(1);
    let keys: Vec<InlineKey16> = (1..=113u64).map(key16).collect();
    let hashes: Vec<u64> = (1..=113u64).map(hash1).collect();
    let mut out = vec![None; 113];
    assert_eq!(
        bht.upsert_batch(&hashes[..100], &keys[..100], &mut out[..100])?,
        100
    );
    assert_eq!(bht.capacity(), 128);
    assert_eq!(
        bht.upsert_batch(&hashes[100..112], &keys[100..112], &mut out[100..112])?,
        12
    );
    assert_eq!(bht.capacity(), 128);
    assert_eq!(
        bht.upsert_batch(&hashes[112..113], &keys[112..113], &mut out[112..113])?,
        1
    );
    assert_eq!(bht.capacity(), 256);
    assert_eq!(bht.len(), 113);

    // Batch lookup parity.
    let mut found = vec![None; 113];
    bht.find_batch(&hashes, &keys, &mut found);
    assert!(found.iter().all(Option::is_some));

    bht.clear();
    assert_eq!(bht.len(), 0);
    assert_eq!(bht.iter().count(), 0);
    bht.shrink_to(64);
    assert_eq!(bht.capacity(), 64);
    Ok(())
}

#[test]
fn salted_and_twolevel_parity_0_to_100k_keys() -> Result<(), SiftError> {
    let n_keys = 100_000u64;
    let mut salted = SaltedHt::new(64);
    let mut twolevel = TwoLevelHt::new(HtConfig::inline(64))?;
    assert!(!twolevel.is_two_level());

    let mut expected: HashMap<u64, (i64, i64, i64, i64)> = HashMap::with_capacity(n_keys as usize);

    // Insert 0..100K keys (crossing TWOLEVEL_THRESHOLD = 98,304), plus updates on existing keys.
    for i in 0..n_keys {
        let k = key16(i);
        let h = hash_inline_key(k.words[0], k.words[1]);
        let val = ((i as i64).wrapping_mul(31) % 10_000) - 5_000;

        let s_out = salted.upsert(h, k)?;
        if let Some(idx) = s_out.index() {
            if s_out.is_inserted() {
                salted.slot_mut(idx).agg.init_cmsm();
            }
            salted.slot_mut(idx).agg.add_cmsm(val);
        }

        let t_out = twolevel.upsert(h, k)?;
        if let Some(loc) = t_out.loc()
            && let Some(slot) = twolevel.slot_mut(loc)
        {
            if t_out.is_inserted() {
                slot.agg.init_cmsm();
            }
            slot.agg.add_cmsm(val);
        }

        let e = expected.entry(i).or_insert((0, 0, i64::MAX, i64::MIN));
        e.0 += 1;
        e.1 = e.1.wrapping_add(val);
        e.2 = e.2.min(val);
        e.3 = e.3.max(val);
    }

    assert!(n_keys as usize > TWOLEVEL_THRESHOLD);
    assert!(twolevel.is_two_level());
    assert_eq!(twolevel.active_buckets(), TWOLEVEL_BUCKETS);
    assert_eq!(salted.len(), n_keys as usize);
    assert_eq!(twolevel.len(), n_keys as usize);

    // Second pass updating every 3rd key via batch upsert.
    let batch_size = 512usize;
    let mut hashes = Vec::with_capacity(batch_size);
    let mut keys = Vec::with_capacity(batch_size);
    let mut s_out = vec![None; batch_size];
    let mut t_out = vec![None; batch_size];

    let mut base = 0u64;
    while base < n_keys {
        hashes.clear();
        keys.clear();
        let mut vals = Vec::with_capacity(batch_size);
        while keys.len() < batch_size && base < n_keys {
            let k = key16(base);
            hashes.push(hash_inline_key(k.words[0], k.words[1]));
            keys.push(k);
            vals.push((base % 997) as i64 - 500);
            base += 3;
        }
        let m = keys.len();
        let s_added = salted.upsert_batch(&hashes[..m], &keys[..m], &mut s_out[..m])?;
        let t_added = twolevel.upsert_batch(&hashes[..m], &keys[..m], &mut t_out[..m])?;
        assert_eq!(s_added, 0);
        assert_eq!(t_added, 0);

        for j in 0..m {
            let id = keys[j].words[0];
            let v = vals[j];
            if let Some(si) = s_out[j] {
                salted.slot_mut(si).agg.add_cmsm(v);
            }
            if let Some(tl) = t_out[j]
                && let Some(slot) = twolevel.slot_mut(tl)
            {
                slot.agg.add_cmsm(v);
            }
            if let Some(e) = expected.get_mut(&id) {
                e.0 += 1;
                e.1 = e.1.wrapping_add(v);
                e.2 = e.2.min(v);
                e.3 = e.3.max(v);
            }
        }
    }

    // Verify full exact parity across all 100K keys.
    for (&id, &(cnt, sum, mn, mx)) in &expected {
        let k = key16(id);
        let h = hash_inline_key(k.words[0], k.words[1]);
        let s_idx = salted.find(h, k);
        let t_loc = twolevel.find(h, k);
        assert!(s_idx.is_some() && t_loc.is_some());
        if let (Some(si), Some(tl)) = (s_idx, t_loc) {
            let s = salted.slot(si);
            let t = twolevel.slot(tl);
            assert!(t.is_some());
            if let Some(ts) = t {
                assert_eq!(s.agg.i64_at(0), cnt);
                assert_eq!(s.agg.i64_at(1), sum);
                assert_eq!(s.agg.i64_at(2), mn);
                assert_eq!(s.agg.i64_at(3), mx);
                assert_eq!(ts.agg, s.agg);
            }
        }
    }
    Ok(())
}

#[test]
fn salted_hash_collisions_tombstones_and_resizes() -> Result<(), SiftError> {
    let mut ht = SaltedHt::new(64);
    // Force every key to share the exact same 64-bit hash (worst-case probing & salt collisions).
    let const_hash = 0xAB12_3456_7890_CDEFu64;
    let total = 300u64;

    for i in 0..total {
        let out = ht.upsert(const_hash, key16(i))?;
        assert!(out.is_inserted());
        if let Some(idx) = out.index() {
            ht.slot_mut(idx).agg.set_i64_at(0, (i * 10) as i64);
        }
    }
    assert_eq!(ht.len(), total as usize);

    // Delete all even keys, leaving tombstones across the long probe chain.
    for i in (0..total).step_by(2) {
        let removed = ht.remove(const_hash, key16(i));
        assert!(removed.is_some());
        if let Some(r) = removed {
            assert_eq!(r.agg.i64_at(0), (i * 10) as i64);
        }
        assert!(ht.find(const_hash, key16(i)).is_none());
    }
    assert_eq!(ht.len(), (total / 2) as usize);
    assert!(ht.tombstones() > 0);

    // Every odd key must still be reachable past all tombstones.
    for i in (1..total).step_by(2) {
        let idx = ht.find(const_hash, key16(i));
        assert!(idx.is_some());
        if let Some(slot_idx) = idx {
            assert_eq!(ht.slot(slot_idx).agg.i64_at(0), (i * 10) as i64);
        }
    }
    assert_eq!(ht.iter().count(), (total / 2) as usize);

    // Re-insert even keys + 400 brand new keys (reusing tombstones and triggering rehash).
    for i in (0..total).step_by(2) {
        let out = ht.upsert(const_hash, key16(i))?;
        assert!(out.is_inserted());
        if let Some(idx) = out.index() {
            ht.slot_mut(idx).agg.set_i64_at(0, (i * 100) as i64);
        }
    }
    for i in total..(total + 400) {
        let out = ht.upsert(const_hash, key16(i))?;
        assert!(out.is_inserted());
        if let Some(idx) = out.index() {
            ht.slot_mut(idx).agg.set_i64_at(0, i as i64);
        }
    }

    assert_eq!(ht.len(), (total + 400) as usize);
    assert_eq!(ht.tombstones(), 0);
    assert_eq!(ht.iter().count(), (total + 400) as usize);
    for i in 0..(total + 400) {
        assert!(ht.find(const_hash, key16(i)).is_some());
    }
    Ok(())
}

#[test]
fn salted_scalar_vs_auto_simd_bit_identical_parity() -> Result<(), SiftError> {
    let Ok(_guard) = SIMD_LOCK.lock() else {
        return Err(SiftError::Invariant {
            msg: "SIMD test lock poisoned".to_owned(),
        });
    };

    type ParitySnapshot = (Vec<(u64, i64)>, Vec<u64>);

    let run_workload = |mode: SimdMode| -> Result<ParitySnapshot, SiftError> {
        let _ = rebind_mode(mode);
        let mut ht = SaltedHt::with_config(HtConfig::inline(64).with_ext_stride(32))?;
        let mut hashes = Vec::new();
        for i in 0..4_000u64 {
            let k = key16(i % 1_200);
            let h = hash_bytes(&k.to_le_bytes());
            if i < 256 {
                hashes.push(hash_lenpfx(&k.to_le_bytes()));
            }
            let out = ht.upsert(h, k)?;
            if let Some(idx) = out.index() {
                if out.is_inserted() {
                    ht.slot_mut(idx).agg.init_cmsm();
                }
                ht.slot_mut(idx).agg.add_cmsm((i as i64) - 1000);
            }
        }
        // Delete a slice and re-insert to exercise tombstone probing under both modes.
        for i in (0..400u64).step_by(3) {
            let k = key16(i);
            let h = hash_bytes(&k.to_le_bytes());
            let _ = ht.remove(h, k);
        }
        let mut entries: Vec<(u64, i64)> = ht
            .iter()
            .map(|(_, s)| (s.key.words[0], s.agg.i64_at(1)))
            .collect();
        entries.sort_unstable();
        Ok((entries, hashes))
    };

    let (scalar_entries, scalar_hashes) = run_workload(SimdMode::Scalar)?;
    let (auto_entries, auto_hashes) = run_workload(SimdMode::Auto)?;
    let _ = rebind_mode(SimdMode::Auto);

    assert_eq!(scalar_entries, auto_entries);
    assert_eq!(scalar_hashes, auto_hashes);
    assert!(!scalar_entries.is_empty());
    Ok(())
}

#[test]
fn salted_work_mem_cap_lock_at_and_wide_keys() -> Result<(), SiftError> {
    // 64 slots take ~4,176 B; cap at 6,000 B so doubling to 128 slots (~8,336 B) hits WorkMem.
    let mut capped = SaltedHt::with_config(HtConfig::inline(64).with_max_bytes(6_000))?;
    let mut hit_work_mem = false;
    for i in 0..200u64 {
        match capped.upsert(hash1(i), key16(i)) {
            Ok(_) => {}
            Err(SiftError::WorkMem { .. }) => {
                hit_work_mem = true;
                break;
            }
            Err(e) => return Err(e),
        }
    }
    assert!(hit_work_mem);
    assert!(capped.memory_bytes() <= 6_000);

    // lock_at allows hits on existing keys while rejecting misses past limit.
    let mut locked = SaltedHt::with_config(HtConfig::inline(64).with_lock_at(10))?;
    for i in 0..10u64 {
        assert!(locked.upsert(hash1(i), key16(i))?.is_inserted());
    }
    assert_eq!(
        locked.upsert(hash1(999), key16(999))?,
        UpsertOutcome::Locked
    );
    assert!(locked.upsert(hash1(5), key16(5))?.is_found());
    assert_eq!(locked.len(), 10);

    // Wide keys with nulls and out-of-line extended state.
    let mut wide = SaltedHt::with_config(HtConfig::wide(64).with_ext_stride(48))?;
    for i in 0..500u64 {
        let key = format!("hotel-region-{:04}-segment-{}", i % 150, i % 7);
        let nulls = i % 3;
        let h = hash_wide_key(key.as_bytes(), nulls);
        let out = wide.upsert_wide(h, key.as_bytes(), nulls)?;
        if let Some(idx) = out.index() {
            let ext = wide.ext_bytes_mut(idx);
            let cur = u64::from_le_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            ext[..8].copy_from_slice(&(cur + 1).to_le_bytes());
        }
    }
    let mut total_hits = 0u64;
    for (idx, slot) in wide.iter() {
        let ext = wide.ext_bytes(idx);
        let cur = u64::from_le_bytes([
            ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
        ]);
        total_hits += cur;
        assert!(!wide.wide_key_bytes(idx).is_empty());
        assert!(slot.wide_nulls() < 3);
    }
    assert_eq!(total_hits, 500);
    Ok(())
}

#[test]
fn twolevel_parallel_zero_copy_bucket_merge() -> Result<(), SiftError> {
    let mut workers: Vec<TwoLevelHt> = (0..4)
        .map(|_| TwoLevelHt::with_threshold(HtConfig::inline(64), 128))
        .collect::<Result<Vec<_>, _>>()?;

    let mut expected: HashMap<u64, (i64, i64)> = HashMap::new();
    for (w_idx, w) in workers.iter_mut().enumerate() {
        for i in 0..1_500u64 {
            // Mix shared keys (0..500) and worker-exclusive keys to exercise both zero-copy adopt & merge.
            let id = if i < 500 {
                i
            } else {
                500 + (w_idx as u64) * 10_000 + i
            };
            let k = key16(id);
            let h = hash_inline_key(k.words[0], k.words[1]);
            let v = (w_idx as i64 + 1) * 10 + (i as i64 % 17);
            let out = w.upsert(h, k)?;
            if let Some(loc) = out.loc()
                && let Some(slot) = w.slot_mut(loc)
            {
                if out.is_inserted() {
                    slot.agg.init_cmsm();
                }
                slot.agg.add_cmsm(v);
            }
            let e = expected.entry(id).or_insert((0, 0));
            e.0 += 1;
            e.1 += v;
        }
        assert!(w.is_two_level());
    }

    let mut merged = TwoLevelHt::with_threshold(HtConfig::inline(64), 128)?;
    for w in workers {
        merged.merge_from(w, |dst, _dst_ext, src, _src_ext| {
            dst.agg.merge_cmsm(&src.agg);
        })?;
    }

    assert!(merged.is_two_level());
    assert_eq!(merged.len(), expected.len());
    for (&id, &(cnt, sum)) in &expected {
        let k = key16(id);
        let h = hash_inline_key(k.words[0], k.words[1]);
        let loc = merged.find(h, k);
        assert!(matches!(loc, Some(TwoLevelLoc::Bucket { .. })));
        if let Some(l) = loc
            && let Some(s) = merged.slot(l)
        {
            assert_eq!(s.agg.i64_at(0), cnt);
            assert_eq!(s.agg.i64_at(1), sum);
        }
    }
    Ok(())
}
