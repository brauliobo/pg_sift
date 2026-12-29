#![cfg(feature = "host-pg")]

use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_f2_scope_maint::scope::store::route_rt::pck2_cache::Pck2Cache;
use std::time::Instant;

#[unsafe(no_mangle)]
extern "C" fn sift_host_interrupt_pending() -> bool {
    false
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_check_interrupts(_err: *mut SiftErrBuf) -> SiftStatus {
    SiftStatus::Ok
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_alloc(_bytes: usize, _zero: bool, _err: *mut SiftErrBuf) -> *mut u8 {
    ptr::null_mut()
}

#[unsafe(no_mangle)]
extern "C" fn sift_host_free(_ptr: *mut u8) {}

#[unsafe(no_mangle)]
extern "C" fn sift_f2s_pg_call_sec_read_raw(
    _read: *const u8,
    _arg: *mut u8,
    _off: u64,
    _len: u64,
    _dst: *mut u8,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    SiftStatus::ErrOom
}

fn probe(cache: &mut Pck2Cache, keys: &[i64], members: &[i64]) -> Vec<bool> {
    let mut keep = vec![false; members.len()];
    cache
        .probe_members_clean(ptr::null(), keys, members, &mut keep)
        .unwrap();
    keep
}

#[test]
fn pck2_o1_monotonic_random_missing_extremes_and_eviction() {
    let mut blks = Vec::new();
    for b in 0..8i64 {
        let ms: Vec<i64> = (0..64).map(|i| b * 100 + i).collect();
        let ks: Vec<Vec<i64>> = ms
            .iter()
            .map(|&m| {
                if m % 10 == 0 {
                    vec![785, 900]
                } else {
                    vec![m % 7]
                }
            })
            .collect();
        blks.push((ms, ks));
    }
    let mut cache = Pck2Cache::from_decoded_blocks(blks, 4 * 1024 * 1024);
    let mono: Vec<i64> = (0..800).step_by(5).collect();
    let expected_785: Vec<bool> = mono.iter().map(|&m| m % 100 < 64 && m % 10 == 0).collect();
    assert_eq!(probe(&mut cache, &[785], &mono[..32]), expected_785[..32]);
    assert_eq!(probe(&mut cache, &[785], &mono[32..]), expected_785[32..]);
    assert!(cache.has_key_index(785));

    let rand_m: Vec<i64> = mono.iter().rev().copied().collect();
    let exp_rev: Vec<bool> = expected_785.iter().rev().copied().collect();
    assert_eq!(probe(&mut cache, &[785], &rand_m), exp_rev);

    assert_eq!(probe(&mut cache, &[424242], &mono), vec![false; mono.len()]);
    assert_eq!(
        probe(&mut cache, &[424242], &rand_m),
        vec![false; rand_m.len()]
    );
    assert!(cache.has_key_index(424242));

    assert_eq!(probe(&mut cache, &[785, 785], &mono), expected_785);
    let exp_multi: Vec<bool> = mono
        .iter()
        .map(|&m| m % 100 < 64 && (m % 10 == 0 || m % 7 == 3))
        .collect();
    assert_eq!(probe(&mut cache, &[785, 3], &mono), exp_multi);

    let ext_ms = vec![i64::MIN, -1_000_000, -1, 0, 1, i64::MAX - 1, i64::MAX];
    let ext_ks: Vec<Vec<i64>> = ext_ms.iter().map(|_| vec![11]).collect();
    let mut ext = Pck2Cache::from_decoded_blocks(vec![(ext_ms, ext_ks)], 4 * 1024 * 1024);
    let mut q = vec![
        i64::MIN,
        i64::MIN + 1,
        -2,
        -1,
        0,
        1,
        2,
        i64::MAX - 1,
        i64::MAX,
    ];
    for _ in 0..8 {
        assert_eq!(
            probe(&mut ext, &[11], &q),
            vec![true, false, false, true, true, true, false, true, true]
        );
        q.reverse();
        assert_eq!(
            probe(&mut ext, &[11], &q),
            vec![true, true, false, true, true, true, false, false, true]
        );
        q.reverse();
    }
    assert!(ext.key_index_is_hash_with_sentinel(11));

    let mut small = Pck2Cache::from_decoded_blocks(
        vec![((0..512).collect(), (0..512).map(|i| vec![i % 4]).collect())],
        128,
    );
    let all: Vec<i64> = (0..512).collect();
    for k in 0..4i64 {
        let got = probe(&mut small, &[k], &all);
        assert_eq!(got.iter().filter(|&&b| b).count(), 128);
        assert!(small.key_index_bytes() <= 128);
    }
    drop(small);
}

#[test]
fn pck2_o1_microbench_comparison() {
    let mut blks = Vec::new();
    for b in 0..1000i64 {
        let ms: Vec<i64> = (0..100).map(|i| b * 100 + i).collect();
        let ks: Vec<Vec<i64>> = ms
            .iter()
            .map(|&m| if m % 20 == 0 { vec![785] } else { vec![m % 19] })
            .collect();
        blks.push((ms, ks));
    }
    let mut no_idx = Pck2Cache::from_decoded_blocks(blks.clone(), 0);
    let mut with_idx = Pck2Cache::from_decoded_blocks(blks, 4 * 1024 * 1024);
    let mut members: Vec<i64> = (0..100_000).collect();
    let mut x = 0x1234_5678_9abc_def0u64;
    for i in (1..members.len()).rev() {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        let j = (x as usize) % (i + 1);
        members.swap(i, j);
    }
    let mut keep_a = vec![false; members.len()];
    let mut keep_b = vec![false; members.len()];
    with_idx
        .probe_members_clean(ptr::null(), &[785], &members, &mut keep_b)
        .unwrap();
    let t0 = Instant::now();
    for _ in 0..5 {
        no_idx
            .probe_members_clean(ptr::null(), &[785], &members, &mut keep_a)
            .unwrap();
    }
    let d_before = t0.elapsed();
    let t1 = Instant::now();
    for _ in 0..5 {
        with_idx
            .probe_members_clean(ptr::null(), &[785], &members, &mut keep_b)
            .unwrap();
    }
    let d_after = t1.elapsed();
    assert_eq!(keep_a, keep_b);
    eprintln!(
        "pck2_o1 random 5x100k probes: fallback={:?} vs o1_index={:?} ({:.2}x faster)",
        d_before,
        d_after,
        d_before.as_secs_f64() / d_after.as_secs_f64().max(1e-9)
    );
}

#[test]
fn pck2_o1_20k_members_hash32_sentinel_and_hash64_fallback() {
    let mut blks = Vec::new();
    let mut members_785 = Vec::with_capacity(20_000);
    for i in 0..20_000i64 {
        members_785.push(1_411 + i * 383);
    }
    assert!(*members_785.last().unwrap() - members_785[0] > 7_600_000);
    for chunk in members_785.chunks(100) {
        let ms = chunk.to_vec();
        let ks = vec![vec![785i64]; ms.len()];
        blks.push((ms, ks));
    }
    let mut no_idx = Pck2Cache::from_decoded_blocks(blks.clone(), 0);
    let mut with_idx = Pck2Cache::from_decoded_blocks(blks, 4 * 1024 * 1024);

    let first_batch: Vec<i64> = (0..512).map(|i| 1_411 + i * 383).collect();
    let got_first = probe(&mut with_idx, &[785], &first_batch);
    assert!(got_first.iter().all(|&b| b));
    assert_eq!(with_idx.key_index_kind(785), Some("hash32"));
    assert_eq!(with_idx.key_index_bytes(), 65_536 * 4);

    let edge_q = vec![
        i64::MIN,
        -1,
        0,
        1_410,
        1_411,
        1_411 + 383,
        *members_785.last().unwrap(),
        *members_785.last().unwrap() + 1,
        i64::from(u32::MAX),
        i64::from(u32::MAX) + 1,
        i64::MAX,
    ];
    assert_eq!(
        probe(&mut with_idx, &[785], &edge_q),
        probe(&mut no_idx, &[785], &edge_q)
    );

    let mut q_members = Vec::with_capacity(100_000);
    let mut x = 0x9E37_79B9_7F4A_7C15u64;
    for i in 0..100_000usize {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        if (i & 1) == 0 {
            q_members.push(members_785[(x as usize) % members_785.len()]);
        } else {
            q_members.push((x % 8_000_000) as i64);
        }
    }
    let mut keep_a = vec![false; q_members.len()];
    let mut keep_b = vec![false; q_members.len()];
    let t0 = Instant::now();
    for _ in 0..5 {
        no_idx
            .probe_members_clean(ptr::null(), &[785], &q_members, &mut keep_a)
            .unwrap();
    }
    let d_before = t0.elapsed();
    let t1 = Instant::now();
    for _ in 0..5 {
        with_idx
            .probe_members_clean(ptr::null(), &[785], &q_members, &mut keep_b)
            .unwrap();
    }
    let d_after = t1.elapsed();
    assert_eq!(keep_a, keep_b);
    let ns_before = d_before.as_secs_f64() * 1e9 / 500_000.0;
    let ns_after = d_after.as_secs_f64() * 1e9 / 500_000.0;
    eprintln!(
        "pck2_o1 20k-member span>7.6M 5x100k probes: fallback={:?} ({:.2} ns/probe) vs hash32={:?} ({:.2} ns/probe, {:.2}x faster)",
        d_before,
        ns_before,
        d_after,
        ns_after,
        d_before.as_secs_f64() / d_after.as_secs_f64().max(1e-9)
    );

    let sentinel_ms = vec![10, 100, i64::from(u32::MAX)];
    let sentinel_ks = vec![vec![786]; sentinel_ms.len()];
    let mut sent =
        Pck2Cache::from_decoded_blocks(vec![(sentinel_ms, sentinel_ks)], 4 * 1024 * 1024);
    let sq = vec![
        -1,
        0,
        10,
        100,
        i64::from(u32::MAX) - 1,
        i64::from(u32::MAX),
        i64::from(u32::MAX) + 1,
    ];
    for _ in 0..10 {
        assert_eq!(
            probe(&mut sent, &[786], &sq),
            vec![false, false, true, true, false, true, false]
        );
    }
    assert_eq!(sent.key_index_kind(786), Some("hash32"));
    assert!(sent.key_index_is_hash_with_sentinel(786));

    let hi64_ms = vec![
        10,
        i64::from(u32::MAX) + 1,
        i64::from(u32::MAX) + 100_000,
        i64::MAX,
    ];
    let hi64_ks = vec![vec![787]; hi64_ms.len()];
    let mut h64 = Pck2Cache::from_decoded_blocks(vec![(hi64_ms, hi64_ks)], 4 * 1024 * 1024);
    let hq = vec![
        10,
        i64::from(u32::MAX),
        i64::from(u32::MAX) + 1,
        i64::from(u32::MAX) + 100_000,
        i64::MAX,
    ];
    for _ in 0..16 {
        assert_eq!(
            probe(&mut h64, &[787], &hq),
            vec![true, false, true, true, true]
        );
    }
    assert_eq!(h64.key_index_kind(787), Some("hash64"));

    let mut dense_blks = Vec::new();
    let dense_ms: Vec<i64> = (0..70_000i64).map(|i| i * 100).collect();
    for chunk in dense_ms.chunks(100) {
        dense_blks.push((chunk.to_vec(), vec![vec![788i64]; chunk.len()]));
    }
    let mut dense = Pck2Cache::from_decoded_blocks(dense_blks, 4 * 1024 * 1024);
    let dq: Vec<i64> = (0..512).map(|i| i * 50).collect();
    let dgot = probe(&mut dense, &[788], &dq);
    assert_eq!(dgot, dq.iter().map(|&m| m % 100 == 0).collect::<Vec<_>>());
    assert_eq!(dense.key_index_kind(788), Some("bitset"));
}
