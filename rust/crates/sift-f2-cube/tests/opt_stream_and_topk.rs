#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestLz4Host;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::assemble::{
    EmitScopeOptions, ScopeObject, emit_scope_object, refresh_patch_topk,
};
use sift_f2_cube::builder::BuiltKeySummary;
use sift_f2_cube::dayblock::SiftScopeDayTable;
use sift_f2_cube::opt_stream::{
    OPT_V2_SUBCHUNK_BYTES, OptStreamReader, OptStreamSources, OptWriters,
    SIFT_OPT_STREAM_MAGIC_DSET, SIFT_OPT_STREAM_MAGIC_GROUP, pack_v2_subchunks,
    should_seed_opt_writers, verify_opt_stream_v1, verify_opt_stream_v2,
};
use sift_f2_cube::ring_io::{
    FlatSection, SIFT_SEC_TOPK_BLOCKS, ScopeNewest, SecCursor, TopKSection, decode_topk_ring,
    encode_topk_ring, open_topk_section, topk_append_blocks, write_topk_section,
};
use sift_f2_cube::shape::{
    SIFT_SCOPE_KEY_BLOCK, ScopeRowInput, SiftScopeCubeAcc, SiftScopeNeedMask, SiftScopeShape,
    USECS_PER_DAY,
};
use sift_f2_cube::wire::{decode_cube_ext, encode_cube_ex};
use std::collections::BTreeMap;

fn sample_cube_with_dsets_and_dims(key: i64) -> SiftScopeCubeAcc {
    let shape = SiftScopeShape {
        nmeas: 6,
        ndims: 2,
        float_meas: SiftMeasMask::bit(1),
        bin_meas: SiftMeasMask::ZERO,
        nrollups: 0,
        ndsets: 2,
        minmax: true,
        dim_bins: false,
        ..SiftScopeShape::default()
    };
    let mut acc = SiftScopeCubeAcc::new(shape).unwrap();
    for r in 0..8i64 {
        let meas = [
            Some(Ok(key + r)),
            Some(Ok(((key + r) as f64 * 0.5).to_bits() as i64)),
            Some(Ok(r * 10)),
            None,
            Some(Ok(100 + r)),
            Some(Ok(-r)),
        ];
        let dims = [r % 3, (key + r) % 4];
        let dsets = [Some(key * 100 + r), Some(key * 1000 - r)];
        let row = ScopeRowInput {
            time: Some(USECS_PER_DAY * (500 + r)),
            meas: &meas,
            dims: &dims,
            dsets: &dsets,
        };
        acc.add_row(&row, None);
    }
    acc.sort();
    acc
}

#[test]
fn opt_stream_v1_and_v2_roundtrip_64k_subchunks_and_4_slot_lru() {
    let host = TestLz4Host::default();
    let nframes = 600u32; // Spans 3 restart blocks (256 frames each) + > 64 KiB payload.

    // Build OptStream v1 & v2 over identical frames.
    let mut w_v1 = OptWriters::new(2 * 1024 * 1024, None, false);
    let mut w_v2 = OptWriters::new(2 * 1024 * 1024, None, true);
    let mut encoded_v1 = Vec::new();
    let mut encoded_v2 = Vec::new();

    for i in 0..nframes {
        let cube = sample_cube_with_dsets_and_dims(i64::from(i));
        let mut c1 = Vec::new();
        encode_cube_ex(&cube, Some(&mut w_v1), 128, Some(&host), &mut c1).unwrap();
        encoded_v1.push((cube.clone(), c1));

        let mut c2 = Vec::new();
        encode_cube_ex(&cube, Some(&mut w_v2), 128, Some(&host), &mut c2).unwrap();
        encoded_v2.push((cube, c2));
    }

    // Verify v1 sections & LRU hits.
    let dset_v1 = w_v1.dset.emit_v1(Some(&host)).unwrap();
    let grp_v1 = w_v1.group.emit_v1(Some(&host)).unwrap();
    verify_opt_stream_v1(&dset_v1, SIFT_OPT_STREAM_MAGIC_DSET).unwrap();
    verify_opt_stream_v1(&grp_v1, SIFT_OPT_STREAM_MAGIC_GROUP).unwrap();

    let mut src_v1 = OptStreamSources {
        dset: Some(OptStreamReader::open_v1(&dset_v1, SIFT_OPT_STREAM_MAGIC_DSET).unwrap()),
        group: Some(OptStreamReader::open_v1(&grp_v1, SIFT_OPT_STREAM_MAGIC_GROUP).unwrap()),
    };
    for (orig, bytes) in &encoded_v1 {
        let dec = decode_cube_ext(
            bytes,
            SiftScopeNeedMask::ALL,
            Some(&mut src_v1),
            Some(&host),
        )
        .unwrap();
        assert_eq!(dec.row_count, orig.row_count);
        assert_eq!(dec.dsets, orig.dsets);
        assert_eq!(dec.dims[0].groups.len(), orig.dims[0].groups.len());
    }
    let d_reader = src_v1.dset.as_ref().unwrap();
    assert_eq!(d_reader.cache_misses, 3); // 3 restart blocks for 600 frames
    assert_eq!(d_reader.cache_hits, u64::from(nframes) - 3);

    // Verify v2 separated SEC_SCOPE_OPT_DIR + 64 KiB sub-chunks.
    let v2 = w_v2.emit_v2(Some(&host)).unwrap();
    verify_opt_stream_v2(&v2.dset_payload, &v2.opt_dir, SIFT_OPT_STREAM_MAGIC_DSET).unwrap();
    verify_opt_stream_v2(&v2.group_payload, &v2.opt_dir, SIFT_OPT_STREAM_MAGIC_GROUP).unwrap();
    assert!(v2.group_payload.len() > OPT_V2_SUBCHUNK_BYTES);

    let (d_sub_bytes, d_sub_descs) = pack_v2_subchunks(&v2.dset_payload, Some(&host));
    let (g_sub_bytes, g_sub_descs) = pack_v2_subchunks(&v2.group_payload, Some(&host));
    assert!(g_sub_descs.len() >= 2);

    let mut src_v2 = OptStreamSources {
        dset: Some(
            OptStreamReader::open_v2(
                &d_sub_bytes,
                &v2.opt_dir,
                SIFT_OPT_STREAM_MAGIC_DSET,
                Some(&d_sub_descs),
            )
            .unwrap(),
        ),
        group: Some(
            OptStreamReader::open_v2(
                &g_sub_bytes,
                &v2.opt_dir,
                SIFT_OPT_STREAM_MAGIC_GROUP,
                Some(&g_sub_descs),
            )
            .unwrap(),
        ),
    };
    for (orig, bytes) in &encoded_v2 {
        let dec = decode_cube_ext(
            bytes,
            SiftScopeNeedMask::ALL,
            Some(&mut src_v2),
            Some(&host),
        )
        .unwrap();
        assert_eq!(dec.row_count, orig.row_count);
        assert_eq!(dec.dsets, orig.dsets);
        assert_eq!(dec.dims[1].groups.len(), orig.dims[1].groups.len());
    }
}

#[test]
fn opt_writers_seed_below_50_percent_dirty_keys_7db70655d5() {
    let host = TestLz4Host::default();
    assert!(should_seed_opt_writers(26, 100)); // 26% dirty -> seed! (fixes 25% cliff)
    assert!(should_seed_opt_writers(49, 100));
    assert!(!should_seed_opt_writers(50, 100));
    assert!(!should_seed_opt_writers(51, 100));
    assert!(!should_seed_opt_writers(0, 0));

    // Seed an OptStream v2 writer from an old v2 stream and append new frames.
    let mut old_w = OptWriters::new(1024 * 1024, None, true);
    let old_ord0 = old_w.dset.append(b"old-dset-0", Some(&host)).unwrap();
    let old_ord1 = old_w.dset.append(b"old-dset-1", Some(&host)).unwrap();
    let _ = old_w.group.append(b"old-grp-0", Some(&host)).unwrap();
    assert_eq!((old_ord0, old_ord1), (0, 1));
    let old_v2 = old_w.emit_v2(Some(&host)).unwrap();

    // 26% dirty -> must seed and preserve old ordinals 0..1 while appending at ordinal 2.
    let mut seeded_w = OptWriters::new(1024 * 1024, None, true);
    assert!(
        seeded_w
            .maybe_seed(
                26,
                100,
                &old_v2.dset_payload,
                &old_v2.group_payload,
                Some(&old_v2.opt_dir)
            )
            .unwrap()
    );
    let new_ord = seeded_w.dset.append(b"new-dset-2", Some(&host)).unwrap();
    assert_eq!(new_ord, 2);
    let merged_v2 = seeded_w.emit_v2(Some(&host)).unwrap();
    verify_opt_stream_v2(
        &merged_v2.dset_payload,
        &merged_v2.opt_dir,
        SIFT_OPT_STREAM_MAGIC_DSET,
    )
    .unwrap();
    let mut r = OptStreamReader::open_v2(
        &merged_v2.dset_payload,
        &merged_v2.opt_dir,
        SIFT_OPT_STREAM_MAGIC_DSET,
        None,
    )
    .unwrap();
    assert_eq!(r.read_frame(0, Some(&host)).unwrap(), b"old-dset-0");
    assert_eq!(r.read_frame(1, Some(&host)).unwrap(), b"old-dset-1");
    assert_eq!(r.read_frame(2, Some(&host)).unwrap(), b"new-dset-2");
}

#[test]
fn multiblock_topk_refresh_and_patch_zero_fence_crossings_820e929caa() {
    let host = TestLz4Host::default();
    let nkeys = SIFT_SCOPE_KEY_BLOCK * 2 + 40; // 552 keys -> 3 key blocks (> 256 keys!)
    let mut old_rings = Vec::with_capacity(nkeys);
    for k in 0..nkeys {
        let entries: Vec<ScopeNewest> = (0..8u32)
            .map(|r| ScopeNewest {
                time: 10_000_000 - i64::from(r) * 100 - (k as i64),
                gidx: (k as u32) % 100,
                row_ord: r,
            })
            .collect();
        let mut buf = Vec::new();
        encode_topk_ring(&entries, false, &mut buf);
        old_rings.push(buf);
    }

    let enc_old = write_topk_section(&old_rings, Some(&host));
    assert_eq!(enc_old.flags, SIFT_SEC_TOPK_BLOCKS);
    let mut old_sec =
        open_topk_section(enc_old.bytes, enc_old.flags, nkeys, 1, Some(&host)).unwrap();
    let TopKSection::KeyBlocked(ref mut old_blocks) = old_sec else {
        panic!("expected KeyBlocked for > 256 keys");
    };
    assert_eq!(old_blocks.block_count(), 3);

    // Reading strictly within a block succeeds; attempting to cross a fence returns CorruptData.
    let first_blk_len = (old_blocks.fences()[1].raw_off - old_blocks.fences()[0].raw_off) as usize;
    let mut cross_buf = vec![0u8; first_blk_len + 12];
    let err = old_blocks
        .read_within_block(0, 0, &mut cross_buf, Some(&host))
        .unwrap_err();
    assert!(err.to_string().contains("crosses its key block"));

    // Build a multi-block (> 256 keys!) patch TopKSection too — the exact rc18-2 reproducer!
    let npatch = SIFT_SCOPE_KEY_BLOCK + 35; // 291 patch keys -> 2 key blocks!
    let mut pat_rings = Vec::with_capacity(npatch);
    for k in 0..npatch {
        let entries = vec![
            ScopeNewest {
                time: 20_000_000 - (k as i64),
                gidx: 500 + (k as u32),
                row_ord: 3,
            },
            ScopeNewest {
                time: 19_999_000 - (k as i64),
                gidx: 500 + (k as u32),
                row_ord: 2,
            },
        ];
        let mut buf = Vec::new();
        encode_topk_ring(&entries, false, &mut buf);
        pat_rings.push(buf);
    }
    let enc_pat = write_topk_section(&pat_rings, Some(&host));
    assert_eq!(enc_pat.flags, SIFT_SEC_TOPK_BLOCKS);
    let mut pat_sec =
        open_topk_section(enc_pat.bytes, enc_pat.flags, npatch, 1, Some(&host)).unwrap();

    // Patching multi-block patch onto multi-block old succeeds with ZERO fence crossings!
    let (merged_bytes, merged_flags, delta) =
        topk_append_blocks(&mut old_sec, &mut pat_sec, Some(&host)).unwrap();
    let mut merged = open_topk_section(merged_bytes, merged_flags, nkeys, 1, Some(&host)).unwrap();

    // Verify untouched old keys across all 3 blocks AND newly appended patch keys!
    for check_k in [0usize, 255, 256, 511, 551] {
        let mut got = vec![0u8; old_rings[check_k].len()];
        merged
            .read_ring_at(enc_old.key_offsets[check_k], &mut got, Some(&host))
            .unwrap();
        assert_eq!(got, old_rings[check_k]);
    }
    for check_p in [0usize, 255, 256, npatch - 1] {
        let mut got = vec![0u8; pat_rings[check_p].len()];
        merged
            .read_ring_at(delta + enc_pat.key_offsets[check_p], &mut got, Some(&host))
            .unwrap();
        let decoded = decode_topk_ring(&got, 2, false).unwrap();
        assert_eq!(decoded[0].time, 20_000_000 - check_p as i64);
        assert_eq!(decoded[0].gidx, 500 + check_p as u32);
    }

    // Also verify end-to-end `ScopeObject` emit + `refresh_patch_topk` + `SecCursor` flat read.
    let make_summaries = |count: usize, base_key: i64| -> Vec<BuiltKeySummary> {
        (0..count)
            .map(|i| {
                let cube = sample_cube_with_dsets_and_dims(base_key + i as i64);
                let mut ring = Vec::new();
                encode_topk_ring(
                    &[ScopeNewest {
                        time: 5_000_000 + i as i64,
                        gidx: i as u32,
                        row_ord: 0,
                    }],
                    false,
                    &mut ring,
                );
                BuiltKeySummary {
                    scope_key: base_key + i as i64,
                    all_cube: cube,
                    months: BTreeMap::new(),
                    days: SiftScopeDayTable::default(),
                    l1_nodes: Vec::new(),
                    topk_ring_bytes: ring,
                    topk_count: 1,
                    l2_from_l1: false,
                }
            })
            .collect()
    };

    let old_obj_bytes = emit_scope_object(
        &make_summaries(300, 1000),
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        Some(&host),
    )
    .unwrap();
    let pat_obj_bytes = emit_scope_object(
        &make_summaries(270, 5000),
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        Some(&host),
    )
    .unwrap();
    let mut old_obj = ScopeObject::open(old_obj_bytes, Some(&host)).unwrap();
    let mut pat_obj = ScopeObject::open(pat_obj_bytes, Some(&host)).unwrap();
    let res = refresh_patch_topk(&mut old_obj, &mut pat_obj, 90, Some(&host)).unwrap();
    assert!(res.opt_writers_seeded); // 90 / 300 = 30% < 50%!

    // Verify `SecCursor` works smoothly on `FlatSection` (and cannot even compile on `TopKBlocks`).
    let mut cur = SecCursor::wrap(
        FlatSection::new((0..10_000).map(|i| (i & 0xFF) as u8).collect()),
        512,
    );
    let mut out = [0u8; 64];
    cur.read_at(4090, &mut out).unwrap();
    assert_eq!(out[0], (4090 & 0xFF) as u8);
    assert_eq!(out[63], ((4090 + 63) & 0xFF) as u8);
}
