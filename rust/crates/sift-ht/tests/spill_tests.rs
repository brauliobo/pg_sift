use std::collections::HashMap;

use sift_host::{MemHost, SiftError};
use sift_ht::{
    GroupSpill, HtConfig, InlineKey16, RecShape, SaltedHt, TwoLevelHt, hash_inline_key,
    hash_wide_key, spill_buffer_bytes, spill_partitions_for_budget,
};

fn key16(id: u64) -> InlineKey16 {
    InlineKey16::new(id, id.wrapping_mul(13).wrapping_add(3))
}

#[test]
fn group_spill_tight_memhost_budget_multi_pass_parity() -> Result<(), SiftError> {
    let host = MemHost::new();
    // Tight budget (~32 KiB) forces per-partition mode AND multi-pass recursive splitting during replay.
    host.set_budget_bytes(32 * 1024);

    let cfg = HtConfig::inline(64).with_ext_stride(16);
    let shape = RecShape::from_config(cfg);
    let mut spill = GroupSpill::with_mem_store(&host, shape);
    assert!(spill.nparts() <= 32);
    assert!(spill_buffer_bytes(32 * 1024) > 0);

    let mut expected: HashMap<u64, (i64, i64, i64, i64, u64)> = HashMap::new();

    // Flush 6 partial batches with overlapping keys to exercise merging across puts.
    for round in 0..6u64 {
        let mut partial = SaltedHt::with_config(cfg)?;
        for i in 0..1_200u64 {
            let id = (i + round * 300) % 2_400;
            let k = key16(id);
            let h = hash_inline_key(k.words[0], k.words[1]);
            let v = ((round as i64) * 100) + ((i % 97) as i64) - 40;
            let out = partial.upsert(h, k)?;
            if let Some(idx) = out.index() {
                if out.is_inserted() {
                    partial.slot_mut(idx).agg.init_cmsm();
                }
                partial.slot_mut(idx).agg.add_cmsm(v);
                let ext = partial.ext_bytes_mut(idx);
                let cur = u64::from_le_bytes([
                    ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
                ]);
                ext[..8].copy_from_slice(&(cur + 3).to_le_bytes());
            }
            let e = expected.entry(id).or_insert((0, 0, i64::MAX, i64::MIN, 0));
            e.0 += 1;
            e.1 = e.1.wrapping_add(v);
            e.2 = e.2.min(v);
            e.3 = e.3.max(v);
            e.4 += 3;
        }
        spill.put_ht(&host, &partial)?;
    }

    // Replay with an extra-tight replay budget (12 KiB) so partitions must recursively split.
    let mut iter = spill.into_iter(12 * 1024)?;
    let mut got: HashMap<u64, (i64, i64, i64, i64, u64)> = HashMap::new();
    let mut tables_emitted = 0usize;

    while let Some(ht) = iter.next_table(&host, |dst, dst_ext, src, src_ext| {
        dst.agg.merge_cmsm(&src.agg);
        let a = u64::from_le_bytes([
            dst_ext[0], dst_ext[1], dst_ext[2], dst_ext[3], dst_ext[4], dst_ext[5], dst_ext[6],
            dst_ext[7],
        ]);
        let b = u64::from_le_bytes([
            src_ext[0], src_ext[1], src_ext[2], src_ext[3], src_ext[4], src_ext[5], src_ext[6],
            src_ext[7],
        ]);
        dst_ext[..8].copy_from_slice(&(a + b).to_le_bytes());
    })? {
        tables_emitted += 1;
        for (idx, s) in ht.iter() {
            let ext = ht.ext_bytes(idx);
            let ext_val = u64::from_le_bytes([
                ext[0], ext[1], ext[2], ext[3], ext[4], ext[5], ext[6], ext[7],
            ]);
            let prev = got.insert(
                s.key.words[0],
                (
                    s.agg.i64_at(0),
                    s.agg.i64_at(1),
                    s.agg.i64_at(2),
                    s.agg.i64_at(3),
                    ext_val,
                ),
            );
            // Each group must appear in exactly one replayed table (never duplicated).
            assert!(prev.is_none());
        }
    }

    let stats = iter.stats();
    assert!(tables_emitted > 1);
    assert!(
        stats.max_depth >= 1,
        "expected recursive multi-pass split, stats={stats:?}"
    );
    assert_eq!(got, expected);
    Ok(())
}

#[test]
fn group_spill_single_file_chunk_chain_wide_keys() -> Result<(), SiftError> {
    let host = MemHost::new();
    // Large enough budget to activate single-file 256-bucket chunk-chain mode (nparts == 256).
    let buf_budget = 16 * 1024 * 1024;
    assert_eq!(spill_partitions_for_budget(buf_budget), 256);

    let cfg = HtConfig::wide(64);
    let shape = RecShape::from_config(cfg);
    let mut spill = GroupSpill::with_mem_budget(shape, buf_budget);
    assert_eq!(spill.nparts(), 256);

    let mut expected: HashMap<(String, u64), (i64, i64)> = HashMap::new();
    for round in 0..4u64 {
        let mut ht = SaltedHt::with_config(cfg)?;
        for i in 0..1_500u64 {
            let kstr = format!("property-key-{:04}", (i + round * 250) % 1_800);
            let nulls = i % 4;
            let h = hash_wide_key(kstr.as_bytes(), nulls);
            let v = (round as i64 + 1) * 5;
            let out = ht.upsert_wide(h, kstr.as_bytes(), nulls)?;
            if let Some(idx) = out.index() {
                if out.is_inserted() {
                    ht.slot_mut(idx).agg.init_cmsm();
                }
                ht.slot_mut(idx).agg.add_cmsm(v);
            }
            let e = expected.entry((kstr, nulls)).or_insert((0, 0));
            e.0 += 1;
            e.1 += v;
        }
        spill.put_ht(&host, &ht)?;
    }
    spill.flush()?;
    // Single-file chunk-chain mode uses only 1 open BufFile for all 256 buckets!
    assert_eq!(spill.open_files(), 1);

    let mut iter = spill.into_iter(256 * 1024)?;
    let mut got: HashMap<(String, u64), (i64, i64)> = HashMap::new();
    while let Some(ht) = iter.next_table(&host, |dst, _, src, _| {
        dst.agg.merge_cmsm(&src.agg);
    })? {
        for (idx, s) in ht.iter() {
            let kstr = String::from_utf8_lossy(ht.wide_key_bytes(idx)).into_owned();
            let prev = got.insert((kstr, s.wide_nulls()), (s.agg.i64_at(0), s.agg.i64_at(1)));
            assert!(prev.is_none());
        }
    }
    assert_eq!(got, expected);
    Ok(())
}

#[test]
fn group_spill_skew_hash_collision_sort_fallback() -> Result<(), SiftError> {
    let host = MemHost::new();
    let cfg = HtConfig::inline(64);
    let shape = RecShape::from_config(cfg);
    let mut spill = GroupSpill::with_mem_budget(shape, 64 * 1024);

    // Every single group shares the exact same 64-bit hash -> cannot separate by hash bits.
    let same_hash = 0xDEAD_BEEF_CAFE_BABEu64;
    let mut expected: HashMap<u64, (i64, i64)> = HashMap::new();

    for round in 0..3u64 {
        let mut ht = SaltedHt::with_config(cfg)?;
        for id in 0..400u64 {
            let k = key16(id);
            let v = (round as i64) + (id as i64);
            let out = ht.upsert(same_hash, k)?;
            if let Some(idx) = out.index() {
                if out.is_inserted() {
                    ht.slot_mut(idx).agg.init_cmsm();
                }
                ht.slot_mut(idx).agg.add_cmsm(v);
            }
            let e = expected.entry(id).or_insert((0, 0));
            e.0 += 1;
            e.1 += v;
        }
        spill.put_ht(&host, &ht)?;
    }

    // Force tight replay budget (10 KiB) -> hits skew / sort-run fallback and streams exact groups.
    let mut iter = spill.into_iter(10 * 1024)?;
    let mut got: HashMap<u64, (i64, i64)> = HashMap::new();
    while let Some(ht) = iter.next_table(&host, |dst, _, src, _| {
        dst.agg.merge_cmsm(&src.agg);
    })? {
        for (_, s) in ht.iter() {
            let prev = got.insert(s.key.words[0], (s.agg.i64_at(0), s.agg.i64_at(1)));
            assert!(prev.is_none());
        }
    }

    assert!(iter.stats().sort_fallbacks >= 1);
    assert_eq!(got, expected);
    Ok(())
}

#[test]
fn twolevel_lru_eviction_and_spill_replay_parity() -> Result<(), SiftError> {
    let host = MemHost::new();
    let cfg = HtConfig::inline(64);
    let shape = RecShape::from_config(cfg);

    let mut tl = TwoLevelHt::with_threshold(cfg, 256)?;
    let mut spill = GroupSpill::with_mem_budget(shape, 16 * 1024 * 1024);
    let mut expected: HashMap<u64, (i64, i64)> = HashMap::new();

    let target_mem = 600 * 1024;
    for i in 0..8_000u64 {
        let id = i % 3_500;
        let k = key16(id);
        let h = hash_inline_key(k.words[0], k.words[1]);
        let v = (i % 53) as i64 - 20;
        let out = tl.upsert(h, k)?;
        if let Some(loc) = out.loc()
            && let Some(slot) = tl.slot_mut(loc)
        {
            if out.is_inserted() {
                slot.agg.init_cmsm();
            }
            slot.agg.add_cmsm(v);
        }
        let e = expected.entry(id).or_insert((0, 0));
        e.0 += 1;
        e.1 += v;

        if tl.is_two_level() && tl.memory_bytes() > target_mem {
            let _ = tl.evict_coldest(&host, &mut spill, target_mem / 2)?;
        }
    }

    assert!(tl.evictions() > 0);
    assert!(tl.has_any_spilled());

    // Flush only spilled buckets first, harvest unspilled resident groups directly, then replay spill.
    tl.flush_to_spill(&host, &mut spill, true)?;

    let mut got: HashMap<u64, (i64, i64)> = HashMap::new();
    tl.for_each_slot(|_, s| {
        let prev = got.insert(s.key.words[0], (s.agg.i64_at(0), s.agg.i64_at(1)));
        assert!(prev.is_none());
    });

    let mut iter = spill.into_iter(256 * 1024)?;
    while let Some(ht) = iter.next_table(&host, |dst, _, src, _| {
        dst.agg.merge_cmsm(&src.agg);
    })? {
        for (_, s) in ht.iter() {
            let prev = got.insert(s.key.words[0], (s.agg.i64_at(0), s.agg.i64_at(1)));
            assert!(prev.is_none());
        }
    }

    assert_eq!(got, expected);
    Ok(())
}

#[test]
fn group_spill_honors_memhost_cancellation() -> Result<(), SiftError> {
    let host = MemHost::new();
    let cfg = HtConfig::inline(64);
    let shape = RecShape::from_config(cfg);
    let mut spill = GroupSpill::with_mem_budget(shape, 64 * 1024);

    let mut ht = SaltedHt::with_config(cfg)?;
    for i in 0..200u64 {
        let _ = ht.upsert(hash_inline_key(i, i + 1), key16(i))?;
    }

    host.set_canceled(true);
    let err = spill.put_ht(&host, &ht);
    assert_eq!(err, Err(SiftError::Canceled));
    Ok(())
}
