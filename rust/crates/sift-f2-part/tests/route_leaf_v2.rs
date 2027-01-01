//! Synthetic regression and benchmark tests for hash-sharded `SEC_LOOKUP_ROUTE` (`LKRT` v2).

use std::time::Instant;

use sift_f2_part::lookup::route_engine::{
    RouteHdrIdentity, RouteLeafData, RouteViewEngine, SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD,
    SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS, SIFT_LOOKUP_ROUTE_VERSION, SIFT_LOOKUP_ROUTE_VERSION_V2,
    build_route_leaf_section, build_route_leaf_section_with_version, collect_unique_live_payloads, encode_v2_leaf,
    plan_route_finish, validate_route_leaf_header,
};
use sift_f2_part::rdep::{RdepBuilder, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, SIFT_RDEP_DOMAIN_LOOKUP_MAP};

fn test_id() -> RouteHdrIdentity {
    RouteHdrIdentity {
        spec64: 0x0001_0002_0003_0004,
        entity_relid: 1001,
        entity_jrnl_oid: 1002,
        lookup_relid: 2001,
        lookup_jrnl_oid: 2002,
        entity_rel_loc: [1, 2, 3],
        entity_jrnl_loc: [4, 5, 6],
        lookup_rel_loc: [7, 8, 9],
        lookup_jrnl_loc: [10, 11, 12],
        view_hash: 0xABCD_1234,
    }
}

fn build_synthetic_rdeps(npayloads: usize, spec64: u64) -> Vec<Vec<u8>> {
    let mut blobs = Vec::with_capacity(npayloads);
    for p in 0..npayloads {
        let mut rb = RdepBuilder::new(0);
        // Each payload depends on 2 entity keys and 1 map hash key spread across a wide keyspace.
        let eid_a = (p as i64) * 7 + 11;
        let eid_b = ((p % 1000) as i64) * 13 + 3;
        let mh = ((p as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ 0x55AA_33CC;
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, eid_a, 0);
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec64, eid_b, 0);
        rb.add_hash(SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec64, mh, 0);
        let buf = rb.finish(1).expect("rdep finish").expect("non-empty rdep");
        blobs.push(buf);
    }
    blobs
}

fn affected_set(engine: &RouteViewEngine, bm: &[u8], gens: &[u64]) -> Vec<u64> {
    gens.iter().copied().filter(|&g| !engine.payload_clean(bm, g)).collect()
}

#[test]
fn v2_20k_payload_parity_selective_shards_and_speedup() {
    let npayloads: usize = 20_000;
    let id = test_id();
    let pairs: Vec<(u64, u32)> = (0..npayloads).map(|i| ((i as u64) + 100, i as u32)).collect();
    let live = collect_unique_live_payloads(&pairs);
    let plan = plan_route_finish(&live, &[], 8);
    let blobs = build_synthetic_rdeps(npayloads, id.spec64);
    let fresh_rdeps: Vec<(u32, Option<Option<&[u8]>>)> =
        blobs.iter().enumerate().map(|(i, b)| (i as u32, Some(Some(b.as_slice())))).collect();

    let sec_flat = build_route_leaf_section_with_version(id, &plan, &[], &fresh_rdeps, 0, SIFT_LOOKUP_ROUTE_VERSION, 1)
        .unwrap()
        .expect("v1 section");
    let sec_v2 = build_route_leaf_section_with_version(
        id,
        &plan,
        &[],
        &fresh_rdeps,
        0,
        SIFT_LOOKUP_ROUTE_VERSION_V2,
        SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS,
    )
    .unwrap()
    .expect("v2 section");
    let sec_auto = build_route_leaf_section(id, &plan, &[], &fresh_rdeps, 0).unwrap().expect("auto section");

    let hdr_flat = validate_route_leaf_header(&sec_flat).expect("valid v1 hdr");
    let hdr_v2 = validate_route_leaf_header(&sec_v2).expect("valid v2 hdr");
    let hdr_auto = validate_route_leaf_header(&sec_auto).expect("valid auto hdr");
    assert_eq!(hdr_flat.version, SIFT_LOOKUP_ROUTE_VERSION);
    assert_eq!(hdr_v2.version, SIFT_LOOKUP_ROUTE_VERSION_V2);
    assert_eq!(hdr_v2.nshards(), SIFT_LOOKUP_ROUTE_V2_DEFAULT_SHARDS);
    assert_eq!(hdr_auto.version, SIFT_LOOKUP_ROUTE_VERSION_V2);
    assert!(npayloads > SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD);

    let leaf_flat = RouteLeafData::from_section(&sec_flat, &id).expect("decode v1");
    let leaf_v2 = RouteLeafData::from_section(&sec_v2, &id).expect("decode v2");

    // 5 dirty keys: 3 entity IDs + 2 map hashes.
    let dirty_eids: [i64; 3] = [42 * 7 + 11, 1337 * 7 + 11, (250 % 1000) * 13 + 3];
    let dirty_mhs: [i64; 2] = [
        ((500u64.wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ 0x55AA_33CC) as i64,
        ((15_000u64.wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ 0x55AA_33CC) as i64,
    ];

    let mut eng_flat = RouteViewEngine::default();
    eng_flat.push_leaf(leaf_flat);
    let mut eng_v2 = RouteViewEngine::default();
    eng_v2.push_leaf(leaf_v2.clone());

    let (ex1, bm1) = eng_flat.affected_bitmap(b"k1", false, true, false, false, true, &dirty_eids, &dirty_mhs).unwrap();
    let (ex2, bm2) = eng_v2.affected_bitmap(b"k1", false, true, false, false, true, &dirty_eids, &dirty_mhs).unwrap();
    assert!(ex1 && ex2);
    let bm1 = bm1.expect("bm1").to_vec();
    let bm2 = bm2.expect("bm2").to_vec();
    assert_eq!(bm1, bm2, "v1 and v2 affected bitmaps must match identically");

    let gens: Vec<u64> = pairs.iter().map(|&(g, _)| g).collect();
    let aff1 = affected_set(&eng_flat, &bm1, &gens);
    let aff2 = affected_set(&eng_v2, &bm2, &gens);
    assert_eq!(aff1, aff2);
    assert!(!aff1.is_empty());
    for &gen_id in &gens {
        assert_eq!(eng_v2.cached_payload_clean(b"k1", gen_id), eng_v2.payload_clean(&bm2, gen_id));
    }
    let (exact, _) = eng_v2.affected_bitmap(b"inexact", false, false, false, true, true, &[], &[]).unwrap();
    assert!(!exact);
    assert!(!eng_v2.cached_payload_clean(b"inexact", gens[0]));

    // Verify selective shard decode touches <= 5 out of 16 shards.
    let mut probe_bm = vec![0u8; (npayloads + 7) / 8 + 1];
    let shards_read = leaf_v2.mark_affected(&mut probe_bm, &dirty_eids, &dirty_mhs).unwrap();
    assert_eq!(leaf_v2.hdr.nshards(), 16);
    assert!((1..=5).contains(&shards_read), "expected 1 to 5 of 16 shards read, got {shards_read}");

    // Micro-benchmark: compare uncached probe latency of v1 vs v2 over 40 probes.
    let iters = 40u32;
    let t1 = Instant::now();
    for i in 0..iters {
        let key = i.to_le_bytes();
        let _ = eng_flat.affected_bitmap(&key, false, true, false, false, true, &dirty_eids, &dirty_mhs).unwrap();
    }
    let dt_flat = t1.elapsed();

    let t2 = Instant::now();
    for i in 0..iters {
        let key = i.to_le_bytes();
        let _ = eng_v2.affected_bitmap(&key, false, true, false, false, true, &dirty_eids, &dirty_mhs).unwrap();
    }
    let dt_v2 = t2.elapsed();
    assert!(gens.iter().all(|&gen_id| !eng_v2.cached_payload_clean(b"k1", gen_id)));

    eprintln!(
        "LKRT 20k-payload probe ({} iters, 5 dirty keys): v1={:?} v2={:?} (shards={}/{}, speedup={:.2}x)",
        iters,
        dt_flat,
        dt_v2,
        shards_read,
        leaf_v2.hdr.nshards(),
        dt_flat.as_secs_f64() / dt_v2.as_secs_f64().max(1e-9),
    );
}

#[test]
fn flat_and_sharded_mixed_leaf_coexistence_and_folding() {
    let id = test_id();

    // Small leaf (64 payloads <= 4096) stays v1 automatically.
    let small_pairs: Vec<(u64, u32)> = (0..64).map(|i| (1000 + i as u64, i as u32)).collect();
    let small_live = collect_unique_live_payloads(&small_pairs);
    let small_plan = plan_route_finish(&small_live, &[], 8);
    let small_blobs = build_synthetic_rdeps(64, id.spec64);
    let small_fresh: Vec<(u32, Option<Option<&[u8]>>)> =
        small_blobs.iter().enumerate().map(|(i, b)| (i as u32, Some(Some(b.as_slice())))).collect();
    let sec_small = build_route_leaf_section(id, &small_plan, &[], &small_fresh, 0).unwrap().expect("small v1");
    let leaf_flat = RouteLeafData::from_section(&sec_small, &id).expect("decode small v1");
    assert_eq!(leaf_flat.hdr.version, SIFT_LOOKUP_ROUTE_VERSION);

    // Large leaf (4100 payloads > 4096) auto-upgrades to v2; include 1 candidate-only payload.
    let large_n = SIFT_LOOKUP_ROUTE_V2_AUTO_THRESHOLD + 4;
    let large_pairs: Vec<(u64, u32)> = (0..large_n).map(|i| (10_000 + i as u64, i as u32)).collect();
    let large_live = collect_unique_live_payloads(&large_pairs);
    let large_plan = plan_route_finish(&large_live, &[], 8);
    let large_blobs = build_synthetic_rdeps(large_n, id.spec64);
    let mut large_fresh: Vec<(u32, Option<Option<&[u8]>>)> =
        large_blobs.iter().enumerate().map(|(i, b)| (i as u32, Some(Some(b.as_slice())))).collect();
    large_fresh[0] = (0, None); // candidate-only fallback payload
    let sec_large = build_route_leaf_section(id, &large_plan, &[], &large_fresh, 0).unwrap().expect("large v2");
    let leaf_v2 = RouteLeafData::from_section(&sec_large, &id).expect("decode large v2");
    assert_eq!(leaf_v2.hdr.version, SIFT_LOOKUP_ROUTE_VERSION_V2);
    assert!(leaf_v2.hdr.has_candidate_only());

    // Mixed v1 + v2 coexistence in RouteViewEngine.
    let mut engine = RouteViewEngine::default();
    engine.push_leaf(leaf_flat.clone());
    engine.push_leaf(leaf_v2.clone());

    let dirty_eid_small = 5 * 7 + 11; // hits payload 5 in small v1 leaf AND payload 5 in large v2 leaf
    let (exact, bm) = engine.affected_bitmap(b"mix", false, true, false, true, true, &[dirty_eid_small], &[]).unwrap();
    assert!(exact);
    let bm = bm.expect("mixed bm").to_vec();
    assert!(!engine.payload_clean(&bm, 1005));
    assert!(!engine.payload_clean(&bm, 10_005));
    // Candidate-only payload 10_000 must always be marked affected.
    assert!(!engine.payload_clean(&bm, 10_000));
    // Unrelated payload remains clean.
    assert!(engine.payload_clean(&bm, 1006));
    assert!(engine.payload_clean(&bm, 10_006));

    // Fold both v1 and v2 prior leaves into a single leaf (max_leaves = 1 forces folding).
    let mut combined_pairs = small_pairs.clone();
    combined_pairs.extend_from_slice(&large_pairs);
    let combined_live = collect_unique_live_payloads(&combined_pairs);
    let fold_plan = plan_route_finish(&combined_live, &[leaf_flat, leaf_v2], 1);
    let folded_sec = build_route_leaf_section(
        id,
        &fold_plan,
        &[RouteLeafData::from_section(&sec_small, &id).unwrap(), RouteLeafData::from_section(&sec_large, &id).unwrap()],
        &[],
        0,
    )
    .unwrap()
    .expect("folded v2");
    let folded_leaf = RouteLeafData::from_section(&folded_sec, &id).expect("decode folded");
    assert_eq!(folded_leaf.hdr.version, SIFT_LOOKUP_ROUTE_VERSION_V2);
    assert_eq!(folded_leaf.payload_gens.len(), small_pairs.len() + large_pairs.len());

    let mut folded_eng = RouteViewEngine::default();
    folded_eng.push_leaf(folded_leaf);
    let (ex_f, bm_f) =
        folded_eng.affected_bitmap(b"mix", false, true, false, true, true, &[dirty_eid_small], &[]).unwrap();
    assert!(ex_f);
    let bm_f = bm_f.expect("folded bm").to_vec();
    assert!(!folded_eng.payload_clean(&bm_f, 1005));
    assert!(!folded_eng.payload_clean(&bm_f, 10_005));
    assert!(!folded_eng.payload_clean(&bm_f, 10_000));
    assert!(folded_eng.payload_clean(&bm_f, 1006));
    assert!(folded_eng.payload_clean(&bm_f, 10_006));
}

#[test]
fn v2_rejects_invalid_shard_counts_and_truncated_directory() {
    let id = test_id();
    // Invalid shard counts: 0, 8, 15, 24, 128.
    for bad_n in [0usize, 8, 15, 24, 128] {
        let bufs = vec![None; bad_n];
        assert!(encode_v2_leaf(id, &[1, 2, 3], &bufs, false).is_none());
    }

    // Valid empty-rdep v2 leaf (16 shards, all None) roundtrips cleanly.
    let empty_bufs = vec![None; 16];
    let sec = encode_v2_leaf(id, &[10, 20, 30], &empty_bufs, false).expect("empty v2");
    let leaf = RouteLeafData::from_section(&sec, &id).expect("decode empty v2");
    assert_eq!(leaf.hdr.version, SIFT_LOOKUP_ROUTE_VERSION_V2);
    assert_eq!(leaf.hdr.nshards(), 16);

    // Corrupt a valid v2 section by truncating inside the shard directory.
    let mut rb = RdepBuilder::new(0);
    rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, id.spec64, 77, 0);
    let mut shard_bufs: Vec<Option<Vec<u8>>> = vec![None; 16];
    shard_bufs[3] = rb.finish(1).unwrap();
    let valid = encode_v2_leaf(id, &[10], &shard_bufs, false).expect("valid v2");
    assert!(RouteLeafData::from_section(&valid, &id).is_some());
    assert!(RouteLeafData::from_section(&valid[..valid.len() - 4], &id).is_none());
}

#[test]
fn damaged_postings_stop_the_probe_and_the_fold() {
    let id = test_id();
    let blobs = build_synthetic_rdeps(8, id.spec64);
    let pairs: Vec<(u64, u32)> = (0..8).map(|i| (u64::from(i) + 100, i)).collect();
    let live = collect_unique_live_payloads(&pairs);
    let plan = plan_route_finish(&live, &[], 8);
    let fresh: Vec<(u32, Option<Option<&[u8]>>)> = (0..).zip(blobs.iter().map(|b| Some(Some(b.as_slice())))).collect();
    for (version, nshards) in [(SIFT_LOOKUP_ROUTE_VERSION, 1), (SIFT_LOOKUP_ROUTE_VERSION_V2, 16)] {
        let build = |fresh, prior: &[RouteLeafData], plan| {
            build_route_leaf_section_with_version(id, plan, prior, fresh, 0, version, nshards)
        };
        let section = build(&fresh, &[], &plan).unwrap().unwrap();
        let mut leaf = RouteLeafData::from_section(&section, &id).unwrap();
        damage_encodings(&mut leaf.rdep_data);
        assert!(leaf.mark_affected(&mut [0; 2], &[11], &[]).is_err());
        let mut engine = RouteViewEngine::default();
        engine.push_leaf(leaf.clone());
        assert!(engine.affected_bitmap(b"k", false, true, false, true, true, &[11], &[]).is_err());
        let prior = [leaf];
        let fold =
            plan_route_finish(&collect_unique_live_payloads(&[pairs.clone(), vec![(500, 8)]].concat()), &prior, 1);
        assert!(build(&[(8, None)], &prior, &fold).is_err());
        assert!(build(&[(0, Some(Some(&blobs[0][..8])))], &[], &plan).is_err());
    }
}

/// Gives every entry of every directory in `bytes` an encoding that does not exist.
fn damage_encodings(bytes: &mut [u8]) {
    let starts: Vec<usize> = (0..bytes.len() - 32).step_by(8).filter(|&at| bytes[at..].starts_with(b"RDEP")).collect();
    assert!(!starts.is_empty());
    for at in starts {
        let entries = u32::from_le_bytes(bytes[at + 8..at + 12].try_into().unwrap()) as usize;
        (0..entries).for_each(|i| bytes[at + 32 + i * 32 + 23] = 9);
    }
}
