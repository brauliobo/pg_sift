#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Unit tests for safe Rust GPU scan planner and blob unwrapper in `sift-gpu`.

use sift_gpu::scan_plan::{
    GpuTopnCand, VK_AK_COUNT_STAR, VK_AK_MIN_F, VK_AK_SUM_I, VK_MODE_DENSE, VK_MODE_HASH,
    VK_MODE_UNGROUPED, choose_agg_kernel, decode_gpu_acc, estimate_distinct_pairs, gpu_host_budget,
    hash_table_bytes, job_cache_bytes, job_end, kernel_label, plan_dense_groups, resident_share,
    select_top_k_cands, sort_topn_cands, status_reason, take_distinct_count,
};
use sift_gpu::unwrap::{BlobUnwrapOutcome, unwrap_codec_blob};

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
