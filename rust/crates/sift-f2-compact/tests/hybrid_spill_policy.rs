#![forbid(unsafe_code)]

//! Regression & synthetic benchmark tests for Track 11B Finding 4:
//! single-pass sequential `BufFile` spill for remapped pass granules when
//! `sift_mem_used >= 75%` budget in `sift_compact_hybrid_write`.

use sift_f2_compact::hybrid_ops::{
    HYBRID_BUFFILE_SEG_MASK, HYBRID_BUFFILE_SEG_SHIFT, HybridRemapStore, HybridSpillCursor,
    hybrid_remap_store_policy,
};
use std::time::Instant;

fn synth_remap_record(granule_idx: usize, payload_len: usize) -> Vec<u8> {
    let mut out = vec![0u8; payload_len];
    let mut state = (granule_idx as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ 0x517C_C1B7_2722_0A95;
    for chunk in out.chunks_exact_mut(8) {
        state ^= state >> 12;
        state ^= state << 25;
        state ^= state >> 27;
        chunk.copy_from_slice(&state.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out
}

#[test]
fn hybrid_remap_store_policy_threshold_and_null_tracker() {
    let budget = 256 * 1024 * 1024;
    let thresh = (budget * 3) / 4;
    assert_eq!(
        hybrid_remap_store_policy(true, 0, budget),
        HybridRemapStore::CacheInMem
    );
    assert_eq!(
        hybrid_remap_store_policy(true, thresh - 1, budget),
        HybridRemapStore::CacheInMem
    );
    assert_eq!(
        hybrid_remap_store_policy(true, thresh, budget),
        HybridRemapStore::SpillToFile
    );
    assert_eq!(
        hybrid_remap_store_policy(true, budget, budget),
        HybridRemapStore::SpillToFile
    );
    assert_eq!(
        hybrid_remap_store_policy(false, 0, budget),
        HybridRemapStore::SpillToFile
    );
    assert_eq!(
        hybrid_remap_store_policy(true, 0, 0),
        HybridRemapStore::SpillToFile
    );
}

#[test]
fn hybrid_spill_cursor_offsets_and_segment_rollover() {
    let mut cur = HybridSpillCursor::new();
    let seg = 1u64 << HYBRID_BUFFILE_SEG_SHIFT;

    let o0 = cur.alloc(4096);
    assert_eq!(o0, 0);
    assert_eq!(HybridSpillCursor::seek_pos(o0), (0, 0));

    let o1 = cur.alloc(8192);
    assert_eq!(o1, 4096);
    assert_eq!(HybridSpillCursor::seek_pos(o1), (0, 4096));
    assert_eq!(cur.granules_spilled, 2);

    // Cross 1 GiB PG BufFile segment boundary.
    assert_eq!(
        HybridSpillCursor::seek_pos(seg - 1),
        (0, HYBRID_BUFFILE_SEG_MASK as i64)
    );
    assert_eq!(HybridSpillCursor::seek_pos(seg), (1, 0));
    assert_eq!(HybridSpillCursor::seek_pos(2 * seg + 12345), (2, 12345));
}

#[test]
fn single_pass_spill_avoids_second_remap_pass_and_matches_bytes() {
    let budget = 64 * 1024 * 1024;
    let mem_used = (budget * 3) / 4; // >= 75% budget -> SpillToFile
    let ngranules = 128usize;
    let lens: Vec<usize> = (0..ngranules).map(|g| 4096 + (g % 7) * 512).collect();

    // Baseline (before Track 11B): discard rec in interleave_side, remap again in hyb_fill_cb.
    let mut baseline_remap_calls = 0usize;
    let t0 = Instant::now();
    let mut baseline_out = Vec::new();
    for (g, &len) in lens.iter().enumerate() {
        let _discarded = synth_remap_record(g, len);
        baseline_remap_calls += 1;
    }
    for (g, &len) in lens.iter().enumerate() {
        let rec = synth_remap_record(g, len);
        baseline_remap_calls += 1;
        baseline_out.extend_from_slice(&rec);
    }
    let baseline_ns = t0.elapsed().as_nanos();

    // Optimized (Track 11B): single-pass remap + sequential spill, then seek+read in hyb_fill_cb.
    let mut spill_remap_calls = 0usize;
    let mut spill_file = Vec::new();
    let mut cur = HybridSpillCursor::new();
    let mut meta: Vec<(Option<Vec<u8>>, bool, u64, u32)> = Vec::with_capacity(ngranules);

    let t1 = Instant::now();
    for (g, &len) in lens.iter().enumerate() {
        let policy = hybrid_remap_store_policy(true, mem_used, budget);
        let rec = synth_remap_record(g, len);
        spill_remap_calls += 1;
        match policy {
            HybridRemapStore::CacheInMem => {
                meta.push((Some(rec), false, 0, len as u32));
            }
            HybridRemapStore::SpillToFile => {
                let off = cur.alloc(len as u32);
                spill_file.extend_from_slice(&rec);
                meta.push((None, true, off, len as u32));
            }
        }
    }
    let mut spill_out = Vec::with_capacity(baseline_out.len());
    for (cached, spilled, off, data_len) in &meta {
        if let Some(buf) = cached {
            spill_out.extend_from_slice(buf);
        } else if *spilled {
            let (fileno, foff) = HybridSpillCursor::seek_pos(*off);
            let abs = ((fileno as u64) << HYBRID_BUFFILE_SEG_SHIFT) + (foff as u64);
            spill_out.extend_from_slice(&spill_file[abs as usize..(abs as usize) + (*data_len as usize)]);
        }
    }
    let spill_ns = t1.elapsed().as_nanos();

    assert_eq!(baseline_remap_calls, ngranules * 2);
    assert_eq!(spill_remap_calls, ngranules);
    assert_eq!(cur.granules_spilled, ngranules as u32);
    assert_eq!(cur.next_off as usize, spill_file.len());
    assert_eq!(spill_out, baseline_out);
    eprintln!(
        "[bench] hybrid_spill: granules={ngranules} baseline_calls={baseline_remap_calls} ({baseline_ns}ns) single_pass_calls={spill_remap_calls} ({spill_ns}ns)"
    );
}
