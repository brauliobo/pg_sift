#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Unit tests for safe Rust GPU scan planner and blob unwrapper in `sift-gpu`.

use sift_gpu::scan_plan::{
    GpuTopnCand, VK_AK_COUNT_STAR, VK_AK_MIN_F, VK_AK_SUM_I, VK_MODE_DENSE, VK_MODE_HASH,
    VK_MODE_UNGROUPED, choose_agg_kernel, decode_gpu_acc, estimate_distinct_pairs, gpu_host_budget,
    hash_table_bytes, job_cache_bytes, job_end, kernel_label, plan_dense_groups, resident_share,
    select_top_k_cands, sort_topn_cands, status_reason, take_distinct_count,
};
use sift_gpu::unwrap::{BlobUnwrapOutcome, unwrap_codec_blob};
use sift_gpu::{SIFT_VK_HOST_MAX_BYTES, SIFT_VK_HOST_MIN_BYTES};

#[test]
fn scan_plan_routing_batching_acc_decode_and_topn_cands() {
    assert_eq!(gpu_host_budget(0), SIFT_VK_HOST_MIN_BYTES);
    assert_eq!(gpu_host_budget(i32::MAX), SIFT_VK_HOST_MAX_BYTES);

    let est = [100u32, 100, 100, 100];
    assert_eq!(job_end(&est, 0, 4, 10, 250), 2);
    assert_eq!(job_end(&est, 0, 4, 2, 1000), 2);
    assert_eq!(job_end(&est, 0, 4, 10, 50), 1);

    let dp = plan_dense_groups(2, &[0, 1], &[true, true], &[10, 0], &[19, 4], 1024).unwrap();
    assert_eq!(dp.span, [11, 6]);
    assert_eq!(dp.total, 66);
    assert_eq!(dp.kmin, [10, 0]);

    let ch_dense = choose_agg_kernel(1, &[0], &[true], &[0], &[9], 100_000, 0.0, 1024);
    assert_eq!(ch_dense.mode, VK_MODE_DENSE);
    assert_eq!(ch_dense.groups, 11.0);
    let ch_ungrp = choose_agg_kernel(0, &[], &[], &[], &[], 100_000, 0.0, 1024);
    assert_eq!(ch_ungrp.mode, VK_MODE_UNGROUPED);
    let ch_hash = choose_agg_kernel(1, &[0], &[false], &[0], &[0], 100_000, 500.0, 1024);
    assert_eq!(ch_hash.mode, VK_MODE_HASH);
    assert_eq!(ch_hash.est_groups, 750);

    assert!(hash_table_bytes(10_000, 2, 3) >= 32_768 * 14 * 8);
    assert!(job_cache_bytes(256 << 20, 16 << 20, 128 << 20) > 0);
    assert!((resident_share(&[1, 0, 1, 1]) - 0.75).abs() < 1e-12);
    assert_eq!(resident_share(&[]), 0.0);

    let (pairs, est_g) = estimate_distinct_pairs(1_000_000, 10, true, 0, 98);
    assert_eq!(pairs, 1000);
    assert!(est_g >= 1024);

    assert_eq!(decode_gpu_acc(VK_AK_COUNT_STAR, [42, 0, 0]).n, 42);
    let sum_dec = decode_gpu_acc(VK_AK_SUM_I, [100, 1, 5]);
    assert_eq!(sum_dec.n, 5);
    assert_eq!(sum_dec.v0, 4_294_967_396);
    assert_eq!(sum_dec.v1, 0);
    let f_bits = (-3.5f64).to_bits();
    let encoded_f = (f_bits ^ ((f_bits as i64 >> 63) as u64 >> 1)) as i64;
    let f_dec = decode_gpu_acc(VK_AK_MIN_F, [encoded_f, 0, 1]);
    assert_eq!(f64::from_bits(f_dec.v0), -3.5);

    let mut dslot = (1i64 << 50) + 17;
    assert_eq!(take_distinct_count(&mut dslot), 17);
    assert_eq!(dslot, 1i64 << 50);

    let mut cands = [
        GpuTopnCand {
            key: 50,
            isnull: false,
            ..Default::default()
        },
        GpuTopnCand {
            key: 0,
            isnull: true,
            ..Default::default()
        },
        GpuTopnCand {
            key: 10,
            isnull: false,
            ..Default::default()
        },
        GpuTopnCand {
            key: 30,
            isnull: false,
            ..Default::default()
        },
    ];
    select_top_k_cands(&mut cands, 2, false, false);
    let mut top2 = cands[..2].to_vec();
    sort_topn_cands(&mut top2, false, false);
    assert_eq!([top2[0].key, top2[1].key], [10, 30]);

    assert_eq!(kernel_label(VK_MODE_DENSE), "dense");
    assert_eq!(status_reason(1), Some("the device was lost"));
    assert_eq!(status_reason(99), None);
}

#[test]
fn unwrap_codec_blob_passthrough_and_bss_rewrite() {
    // Minimal valid CONST blob: 24-byte header + 16-byte CONST node + 8-byte tail
    let mut const_blob = vec![0u8; 24 + 16 + 8];
    const_blob[4..8].copy_from_slice(&4u32.to_ne_bytes());
    const_blob[24] = 1; // SIFT_CCN_CONST
    let out = unwrap_codec_blob(&const_blob, |_, _| Ok(())).unwrap();
    assert_eq!(out, BlobUnwrapOutcome::Unchanged);

    // BSS node (kind=11, bw=2, rows=4, base=100, values=[100, 101, 102, 103])
    let mut bss_blob = vec![0u8; 24 + 16 + 8 + 8];
    bss_blob[4..8].copy_from_slice(&4u32.to_ne_bytes());
    bss_blob[24] = 11; // SIFT_CCN_BSS
    bss_blob[25] = 2; // bw = 2
    bss_blob[32..40].copy_from_slice(&100u64.to_ne_bytes());
    // low plane = [0, 1, 2, 3], high plane = [0, 0, 0, 0]
    bss_blob[40..44].copy_from_slice(&[0, 1, 2, 3]);
    let rewritten = unwrap_codec_blob(&bss_blob, |_, _| Ok(())).unwrap();
    match rewritten {
        BlobUnwrapOutcome::Rewritten(buf) => {
            assert_eq!(buf[24], 3); // SIFT_CCN_FORBYTE
            assert_eq!(buf[25], 1); // bw narrowed to 1 byte (range 0..=3)
            let lo = i64::from_ne_bytes(buf[32..40].try_into().unwrap());
            assert_eq!(lo, 100);
            assert_eq!(&buf[40..44], &[0, 1, 2, 3]);
        }
        BlobUnwrapOutcome::Unchanged => panic!("expected BSS blob to be rewritten"),
    }

    assert!(unwrap_codec_blob(&[0u8; 10], |_, _| Ok(())).is_err());
}
