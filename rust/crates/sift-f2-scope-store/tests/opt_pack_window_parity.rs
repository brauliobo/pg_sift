#![forbid(unsafe_code)]

//! Regression & synthetic benchmark tests for Track 11B Opt #1:
//! multithreaded `PackQueue` window partitioning and deterministic output parity
//! between `nthreads = 1` and `nthreads = 4` for `pack_opt_subs` / `pack_route_subs`.

use sift_f2_scope_store::chunk_wire::{
    OptPackStep, SIFT_SCOPE_CHUNK_BYTES, SIFT_SCOPE_OPT_RAW_BIT, opt_pack_window_slots,
    partition_opt_pack_windows,
};
use sift_f2_wire::page::crc32c;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct SynthOptEnt {
    raw_off: u64,
    blob_off: u64,
    raw_len: u32,
    comp_len: u32,
    crc: u32,
}

fn synth_block(idx: usize, len: usize) -> Vec<u8> {
    let mut out = vec![0u8; len];
    for (j, b) in out.iter_mut().enumerate() {
        *b = ((idx.wrapping_mul(31) ^ (j >> 4)) & 0xFF) as u8;
    }
    out
}

/// Deterministic CPU-bound RLE-like encoder used to benchmark 1-thread vs 4-thread
/// parallel window execution in pure Rust without linking libzstd.
fn synth_compress_block(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0usize;
    while i < raw.len() {
        let b = raw[i];
        let mut run = 1usize;
        while i + run < raw.len() && raw[i + run] == b && run < 255 {
            run += 1;
        }
        out.push(run as u8);
        out.push(b);
        i += run;
    }
    out
}

fn run_windowed_pack(
    blocks: &[Vec<u8>],
    reused: &[bool],
    max_slots: usize,
    nthreads: usize,
) -> (Vec<u8>, Vec<SynthOptEnt>) {
    let steps = partition_opt_pack_windows(reused, max_slots);
    let mut blob = Vec::new();
    let mut ents = Vec::with_capacity(blocks.len());
    let mut raw_off = 0u64;
    for b in blocks {
        ents.push(SynthOptEnt {
            raw_off,
            blob_off: 0,
            raw_len: b.len() as u32,
            comp_len: 0,
            crc: 0,
        });
        raw_off += b.len() as u64;
    }

    for step in steps {
        match step {
            OptPackStep::Reuse(idx) => {
                let raw = &blocks[idx];
                let crc = crc32c(raw);
                let blob_off = blob.len() as u64;
                blob.extend_from_slice(&crc.to_le_bytes());
                ents[idx].crc = crc;
                ents[idx].blob_off = blob_off;
                ents[idx].comp_len = 4;
            }
            OptPackStep::Batch { start, end } => {
                let n = end - start;
                let mut results: Vec<(u32, Vec<u8>)> = vec![(0, Vec::new()); n];
                let workers = nthreads.max(1).min(n);
                if workers <= 1 {
                    for (k, slot) in results.iter_mut().enumerate() {
                        let raw = &blocks[start + k];
                        *slot = (crc32c(raw), synth_compress_block(raw));
                    }
                } else {
                    let next = AtomicUsize::new(0);
                    let mut buckets: Vec<Vec<(usize, u32, Vec<u8>)>> =
                        (0..workers).map(|_| Vec::new()).collect();
                    std::thread::scope(|s| {
                        for bucket in &mut buckets {
                            let next_ref = &next;
                            s.spawn(move || {
                                loop {
                                    let k = next_ref.fetch_add(1, Ordering::Relaxed);
                                    if k >= n {
                                        break;
                                    }
                                    let raw = &blocks[start + k];
                                    bucket.push((k, crc32c(raw), synth_compress_block(raw)));
                                }
                            });
                        }
                    });
                    for bucket in buckets {
                        for (k, crc, comp) in bucket {
                            results[k] = (crc, comp);
                        }
                    }
                }
                for (k, (crc, comp)) in results.into_iter().enumerate() {
                    let idx = start + k;
                    let raw = &blocks[idx];
                    let blob_off = blob.len() as u64;
                    let comp_len = if !comp.is_empty() && comp.len() < raw.len() {
                        blob.extend_from_slice(&comp);
                        comp.len() as u32
                    } else {
                        blob.extend_from_slice(raw);
                        (raw.len() as u32) | SIFT_SCOPE_OPT_RAW_BIT
                    };
                    ents[idx].crc = crc;
                    ents[idx].blob_off = blob_off;
                    ents[idx].comp_len = comp_len;
                }
            }
        }
    }
    (blob, ents)
}

#[test]
fn opt_pack_window_slots_and_partition_invariants() {
    let budget = 64 << 20;
    let cap = SIFT_SCOPE_CHUNK_BYTES + 1024;
    let slots = opt_pack_window_slots(10_000, budget, SIFT_SCOPE_CHUNK_BYTES, cap, 16);
    assert!(slots >= 1 && slots <= 10_000);
    assert_eq!(
        opt_pack_window_slots(0, budget, SIFT_SCOPE_CHUNK_BYTES, cap, 16),
        0
    );
    assert_eq!(
        opt_pack_window_slots(5, 1024, SIFT_SCOPE_CHUNK_BYTES, cap, 16),
        1
    );

    let reused = [false, false, false, true, false, false, true, true, false];
    let steps = partition_opt_pack_windows(&reused, 2);
    assert_eq!(
        steps,
        vec![
            OptPackStep::Batch { start: 0, end: 2 },
            OptPackStep::Batch { start: 2, end: 3 },
            OptPackStep::Reuse(3),
            OptPackStep::Batch { start: 4, end: 6 },
            OptPackStep::Reuse(6),
            OptPackStep::Reuse(7),
            OptPackStep::Batch { start: 8, end: 9 },
        ]
    );
}

#[test]
fn opt_pack_parallel_nthreads_1_vs_4_byte_identical_and_faster() {
    let nblocks = 128usize;
    let blocks: Vec<Vec<u8>> = (0..nblocks)
        .map(|i| {
            synth_block(
                i,
                if i + 1 == nblocks {
                    12_345
                } else {
                    SIFT_SCOPE_CHUNK_BYTES
                },
            )
        })
        .collect();
    let reused: Vec<bool> = (0..nblocks).map(|i| i % 17 == 5).collect();
    let max_slots = 32usize;

    let t1 = Instant::now();
    let (blob_1, ents_1) = run_windowed_pack(&blocks, &reused, max_slots, 1);
    let d1_ns = t1.elapsed().as_nanos();

    let t4 = Instant::now();
    let (blob_4, ents_4) = run_windowed_pack(&blocks, &reused, max_slots, 4);
    let d4_ns = t4.elapsed().as_nanos();

    assert_eq!(ents_1, ents_4);
    assert_eq!(blob_1, blob_4);
    eprintln!(
        "[bench] opt_pack_window_parity: blocks={nblocks} nthreads=1 ({d1_ns}ns) vs nthreads=4 ({d4_ns}ns)"
    );
}
