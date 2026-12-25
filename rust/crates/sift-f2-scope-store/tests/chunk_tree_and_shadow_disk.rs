#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! `SCT2` v4..v6 CoW chunk tree wire parity, byte-plane transposition,
//! entity-month chunk lookup, `ScopeCowDir` repack thresholds, tail relocation,
//! corruption rejection, and deterministic crash-at-LSN recovery on `ShadowDisk`.

mod common;

use core::mem::{offset_of, size_of};

use sift_f2_cube::assemble::{EmitScopeOptions, ScopeObject, emit_scope_object};
use sift_f2_cube::ent_month::{EntityMonthAcc, EntityMonthReader};
use sift_f2_cube::shape::{ScopeRowInput, SiftScopeNeedMask, USECS_PER_DAY};
use sift_f2_wire::tags::SiftSectionTag;
use sift_host::{RelHandle, ShadowDisk};

use sift_f2_scope_store::{
    ChunkCowPlanner, ChunkTree, ChunkTreePackOptions, ChunkTreeStore, HotCache, LineageEventHdr,
    LineageFoldedRow, LineageGranMap, LineageLogHdr, LineagePartRef, PartMapEntry, RelLocatorKey,
    SIFT_SCOPE_COW_VERSION, SIFT_SCOPE_CTREE_VER, SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
    SIFT_SCOPE_CTREE_VER_V4, ScopeChunkDirEntry, ScopeChunkExtent, ScopeChunkTreeHdr, ScopeCowDir,
    ScopeCowSpan, ScopeDeltaJournalHdr, ScopeEmSpan, ScopeKeyRangeChunk, ScopeOptSubEntry,
    ScopePlaneSpan, ScopeSubChunk, chunk_planes, extent_slots_for_version, planes_move,
};

#[test]
fn c_abi_wire_struct_sizes_and_offsets() {
    assert_eq!(size_of::<ScopeChunkExtent>(), 24);
    assert_eq!(offset_of!(ScopeChunkExtent, chunk_gen), 0);
    assert_eq!(offset_of!(ScopeChunkExtent, header_blk), 16);
    assert_eq!(size_of::<ScopeChunkDirEntry>(), 48);
    assert_eq!(offset_of!(ScopeChunkDirEntry, cold), 24);
    assert_eq!(size_of::<ScopeSubChunk>(), 16);
    assert_eq!(offset_of!(ScopeSubChunk, crc), 12);
    assert_eq!(size_of::<ScopeOptSubEntry>(), 32);
    assert_eq!(offset_of!(ScopeOptSubEntry, blob_off), 8);
    assert_eq!(offset_of!(ScopeOptSubEntry, crc), 24);
    assert_eq!(size_of::<ScopeKeyRangeChunk>(), 80);
    assert_eq!(offset_of!(ScopeKeyRangeChunk, hot_off), 16);
    assert_eq!(offset_of!(ScopeKeyRangeChunk, cold_off), 24);
    assert_eq!(size_of::<ScopeChunkTreeHdr>(), 64);
    assert_eq!(offset_of!(ScopeChunkTreeHdr, magic), 0);
    assert_eq!(offset_of!(ScopeChunkTreeHdr, version), 4);
    assert_eq!(offset_of!(ScopeChunkTreeHdr, chunks_off), 40);
    assert_eq!(size_of::<ScopeEmSpan>(), 40);
    assert_eq!(size_of::<ScopeCowSpan>(), 56);
    assert_eq!(size_of::<ScopePlaneSpan>(), 12);
    assert_eq!(size_of::<ScopeDeltaJournalHdr>(), 64);
    assert_eq!(offset_of!(ScopeDeltaJournalHdr, base_part_gen), 8);
    assert_eq!(offset_of!(ScopeDeltaJournalHdr, total_delta_bytes), 40);
    assert_eq!(size_of::<PartMapEntry>(), 16);
    assert_eq!(size_of::<LineageLogHdr>(), 16);
    assert_eq!(size_of::<LineagePartRef>(), 32);
    assert_eq!(size_of::<LineageGranMap>(), 32);
    assert_eq!(size_of::<LineageFoldedRow>(), 24);
    assert_eq!(size_of::<LineageEventHdr>(), 40);

    // Extent slot counts: v4 = 2n+3, v5 = 2n+5, v6 = 2n+6.
    assert_eq!(extent_slots_for_version(SIFT_SCOPE_CTREE_VER_V4, 8), 19);
    assert_eq!(extent_slots_for_version(SIFT_SCOPE_CTREE_VER, 8), 21);
    assert_eq!(
        extent_slots_for_version(SIFT_SCOPE_CTREE_VER_OPT_SPLIT, 8),
        22
    );
}

#[test]
fn byte_plane_transposition_round_trip() {
    let nrec = 29usize;
    let width = 12usize;
    let src: Vec<u8> = (0..(nrec * width))
        .map(|i| ((i * 37 + 13) & 0xFF) as u8)
        .collect();
    let mut transposed = vec![0u8; src.len()];
    let mut restored = vec![0u8; src.len()];

    planes_move(&mut transposed, &src, nrec, width, true);
    assert_ne!(transposed, src);
    planes_move(&mut restored, &transposed, nrec, width, false);
    assert_eq!(restored, src);

    // Clipped span transposition on a sub-window.
    let spans = [ScopePlaneSpan {
        off: 8,
        nrec: 10,
        width: 8,
    }];
    let buf: Vec<u8> = (0..120u8).collect();
    let mut fwd = vec![0u8; 64];
    let mut inv = vec![0u8; 64];
    assert!(chunk_planes(&mut fwd, &buf[16..80], 16, 64, &spans, true));
    assert!(chunk_planes(&mut inv, &fwd, 16, 64, &spans, false));
    assert_eq!(&inv[..], &buf[16..80]);
}

#[test]
fn sct2_v4_v5_v6_pack_read_cursor_reuse_and_entity_month() {
    let host = common::TestCompHost;
    let shape = common::make_test_shape(4, 2, 1);

    // Build realistic multi-key summary + EntityMonth (`EMN2`) section.
    let mut keys = Vec::new();
    let mut em_acc = EntityMonthAcc::new(shape, None, 128, 0, None, None).unwrap();
    for k in 0..48i64 {
        let mut rows = Vec::new();
        for r in 0..8i64 {
            let ts = (r + 1) * USECS_PER_DAY;
            let v0 = k * 10 + r;
            let v1 = k * 3 + r * 2;
            rows.push((ts, v0, v1));
            let meas = [Some(Ok(v0)), Some(Ok(v1)), Some(Ok(v0)), Some(Ok(v1))];
            let dims = [v0 % 5, (v0 + 1) % 5];
            let dsets = [Some(v0)];
            let row_in = ScopeRowInput {
                time: Some(ts),
                meas: &meas,
                dims: &dims,
                dsets: &dsets,
            };
            em_acc.add_row(1000 + k, 0, 0, &row_in, None).unwrap();
        }
        keys.push(common::make_key_summary(shape, k * 10, &rows));
    }
    let em_bytes = em_acc.finish(None).unwrap();
    assert!(!em_bytes.is_empty());

    // Emit Format 2.5 raw object with OptStream v2 (`SEC_SCOPE_OPT_DIR`) + `EMN2`.
    let raw_v6 = emit_scope_object(
        &keys,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        Some(&em_bytes),
        None,
    )
    .unwrap();

    // Test v4 and v5 on non-opt-dir objects, and v6 + CoW EM spans on opt-split object.
    let raw_flat = emit_scope_object(
        &keys,
        EmitScopeOptions {
            opt_stream_v2: false,
            use_opt_streams: false,
            topk_wide: false,
        },
        None,
        None,
        None,
    )
    .unwrap();

    for ver in [SIFT_SCOPE_CTREE_VER_V4, SIFT_SCOPE_CTREE_VER] {
        let opts = ChunkTreePackOptions {
            version: ver,
            target_chunks: 4,
            ..ChunkTreePackOptions::default()
        };
        let tree = ChunkTree::pack(&raw_flat, &opts, None, Some(&host)).unwrap();
        assert_eq!(tree.hdr.version, ver);
        tree.verify(Some(&host)).unwrap();
        assert_eq!(tree.read_all(None, Some(&host)).unwrap(), raw_flat);
    }

    // Pack v6 with CoW EM spans + key ranges.
    let key_ranges = vec![
        (0, 110, 0, 12),
        (120, 230, 12, 12),
        (240, 350, 24, 12),
        (360, 470, 36, 12),
    ];
    let opts_v6 = ChunkTreePackOptions {
        version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
        target_chunks: 4,
        enable_cow: true,
        key_ranges: key_ranges.clone(),
        ..ChunkTreePackOptions::default()
    };
    let tree = ChunkTree::pack(&raw_v6, &opts_v6, None, Some(&host)).unwrap();
    assert_eq!(tree.hdr.version, SIFT_SCOPE_CTREE_VER_OPT_SPLIT);
    assert_eq!(tree.extent_slots(), 2 * 4 + 6);
    assert!(!tree.em_spans.is_empty());
    assert_eq!(tree.find_chunks_for_key(250), vec![2]);
    tree.verify(Some(&host)).unwrap();

    // Verify full read + cursor navigation + HotCache population.
    let hc = HotCache::new(1024 * 1024);
    let decoded_raw = tree.read_all(Some(&hc), Some(&host)).unwrap();
    assert_eq!(decoded_raw, raw_v6);
    assert!(hc.stats().sub_entries > 0);

    // Cursor read across chunk boundaries.
    let mut cur = tree.cursor();
    cur.seek(17).unwrap();
    let mut mid = vec![0u8; 257];
    cur.read(&mut mid, Some(&hc), Some(&host)).unwrap();
    assert_eq!(&mid[..], &raw_v6[17..17 + 257]);
    assert!(hc.stats().hits > 0);

    // Verify decoded EM section through EntityMonthReader matches original entities.
    let opened = ScopeObject::open(decoded_raw, None).unwrap();
    let em_sec = opened.section_slice(0x040F).unwrap();
    let em_reader = EntityMonthReader::open(em_sec).unwrap();
    assert_eq!(em_reader.hdr.nentries, 48);
    let cube0 = opened
        .read_key_cube(0, SiftScopeNeedMask::ALL, None)
        .unwrap();
    assert_eq!(cube0.row_count, 8);

    // Incremental CoW pack reusing clean chunks (only chunk 3 marked dirty).
    let opts_reuse = ChunkTreePackOptions {
        version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
        target_chunks: 4,
        chunk_dirty: Some(vec![false, false, false, true]),
        enable_cow: true,
        key_ranges,
        ..ChunkTreePackOptions::default()
    };
    let tree2 = ChunkTree::pack(&raw_v6, &opts_reuse, Some(&tree), Some(&host)).unwrap();
    assert_eq!(tree2.pack_stats.reused_chunks, 3);
    assert_eq!(tree2.pack_stats.rewritten_chunks, 1);
    assert!(tree2.pack_stats.opt_dir_blocks_reused > 0);
    tree2.verify(Some(&host)).unwrap();
    assert_eq!(tree2.read_all(None, Some(&host)).unwrap(), raw_v6);
}

#[test]
fn cow_dir_wire_and_repack_policy() {
    let host = common::TestCompHost;
    let tag = SiftSectionTag::SecScopeCowChunk as u16;
    let dir = ScopeCowDir {
        len: 3000,
        version: SIFT_SCOPE_COW_VERSION,
        spans: vec![
            ScopeCowSpan {
                off: 0,
                len: 1000,
                part_gen: 10,
                part_bytes: 2500, // 1000 / 2500 = 40% live (< 50% -> triggers repack)
                header_blk: 5,
                crc: 0x1111,
                tag,
                pad: 0,
                part_off: 0,
                part_slot: 0,
                part_len: 2500,
            },
            ScopeCowSpan {
                off: 1000,
                len: 1500,
                part_gen: 11,
                part_bytes: 1600,
                header_blk: 9,
                crc: 0x2222,
                tag,
                pad: 0,
                part_off: 0,
                part_slot: 1,
                part_len: 1600,
            },
        ],
    };
    let encoded = dir.encode(Some(&host));
    let decoded = ScopeCowDir::decode(&encoded, 99, 1, 500, Some(&host)).unwrap();
    assert_eq!(decoded, dir);
    assert!(decoded.has_range(0, 2500, tag));
    assert!(!decoded.has_range(0, 2600, tag));

    let copied = ChunkCowPlanner::copy_reused_spans(&decoded, 0, 2500, tag, 5000).unwrap();
    assert_eq!(copied.len(), 2);
    assert_eq!(copied[0].off, 5000);
    assert_eq!(copied[1].off, 6000);

    let stats = ChunkCowPlanner::evaluate_dead_bytes(&decoded);
    assert!(stats.any_part_under_half_live);
    assert!(stats.needs_repack);
    assert_eq!(stats.live_bytes, 2500);
    assert_eq!(stats.total_bytes, 4100);
    assert_eq!(stats.dead_bytes, 1600);
}

#[test]
fn shadow_disk_persistence_tail_relocation_and_crash_at_every_lsn() {
    let host = common::TestCompHost;
    let shape = common::make_test_shape(4, 1, 0);
    let keys_v1: Vec<_> = (0..64i64)
        .map(|k| common::make_key_summary(shape, k, &[(USECS_PER_DAY, k * 5, k * 7)]))
        .collect();
    let keys_v2: Vec<_> = (0..64i64)
        .map(|k| {
            common::make_key_summary(
                shape,
                k,
                &[(USECS_PER_DAY, k * 5, k * 7), (2 * USECS_PER_DAY, 100, 200)],
            )
        })
        .collect();

    let raw1 = emit_scope_object(
        &keys_v1,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        None,
    )
    .unwrap();
    let raw2 = emit_scope_object(
        &keys_v2,
        EmitScopeOptions {
            opt_stream_v2: true,
            use_opt_streams: true,
            topk_wide: false,
        },
        None,
        None,
        None,
    )
    .unwrap();

    let opts = ChunkTreePackOptions {
        version: SIFT_SCOPE_CTREE_VER_OPT_SPLIT,
        target_chunks: 4,
        ..ChunkTreePackOptions::default()
    };
    let tree1 = ChunkTree::pack(&raw1, &opts, None, Some(&host)).unwrap();
    let tree2 = ChunkTree::pack(&raw2, &opts, Some(&tree1), Some(&host)).unwrap();

    let disk = ShadowDisk::new();
    disk.set_replay_zero_hole(true);
    let store = ChunkTreeStore::new(&disk, RelHandle::null(), 1);
    let loc = RelLocatorKey {
        spc_oid: 1663,
        db_oid: 5,
        rel_number: 42,
    };

    // Commit v1 to ShadowDisk.
    let ref1 = store.write_tree(&tree1, 10).unwrap();
    disk.assert_strict_conservation();
    let read1 = store.read_tree(ref1.root_blk, 10, loc).unwrap();
    assert_eq!(read1.read_all(None, Some(&host)).unwrap(), raw1);

    // Commit v2 (CoW update leaving v1 intact until quarantined).
    let ref2 = store.write_tree(&tree2, 11).unwrap();
    disk.assert_strict_conservation();
    let read2 = store.read_tree(ref2.root_blk, 11, loc).unwrap();
    assert_eq!(read2.read_all(None, Some(&host)).unwrap(), raw2);

    // Free v1 blocks (creating free low-block slots), then relocate v2 tail blocks down!
    for &ext in &ref1.data_extents {
        let q = disk.quarantine_extent(ext, 50);
        disk.reclaim_quarantined(q, 100).unwrap();
    }
    let q_root1 =
        disk.quarantine_extent(sift_host::ExtentRange::new(ref1.root_blk, 1).unwrap(), 50);
    disk.reclaim_quarantined(q_root1, 100).unwrap();

    let cut = ref2.root_blk.as_u32();
    let reloc = store
        .relocate_tail(&ref2, cut, 12, 200, loc)
        .unwrap()
        .expect("tail relocation must move blocks >= cut");
    assert!(reloc.moved_blocks >= 2);
    assert!(reloc.relocated.root_blk.as_u32() < cut);
    disk.assert_strict_conservation();
    let read_reloc = store.read_tree(reloc.relocated.root_blk, 12, loc).unwrap();
    assert_eq!(read_reloc.read_all(None, Some(&host)).unwrap(), raw2);

    // Crash-at-every-WAL-LSN recovery verification:
    // - At every LSN in [ref1.commit_lsn .. ref2.commit_lsn), v1 is readable and verified!
    // - At every LSN >= ref2.commit_lsn (up to relocation), v2 is readable and verified!
    // - At the final LSN, relocated gen 12 is readable and verified!
    let lsns = disk.snapshot_lsns();
    assert!(lsns.len() >= 3);
    for lsn in lsns {
        let crashed = disk.clone_at_lsn(lsn).unwrap();
        let crashed_store = ChunkTreeStore::new(&crashed, RelHandle::null(), 1);
        if lsn >= reloc.relocated.commit_lsn {
            let t = crashed_store
                .read_tree(reloc.relocated.root_blk, 12, loc)
                .unwrap();
            t.verify(Some(&host)).unwrap();
            assert_eq!(t.read_all(None, Some(&host)).unwrap(), raw2);
        } else if lsn >= ref2.commit_lsn {
            let t = crashed_store.read_tree(ref2.root_blk, 11, loc).unwrap();
            t.verify(Some(&host)).unwrap();
            assert_eq!(t.read_all(None, Some(&host)).unwrap(), raw2);
        } else if lsn >= ref1.commit_lsn {
            let t = crashed_store.read_tree(ref1.root_blk, 10, loc).unwrap();
            t.verify(Some(&host)).unwrap();
            assert_eq!(t.read_all(None, Some(&host)).unwrap(), raw1);
        }
    }
}

#[test]
fn corruption_rejection_on_sct2_headers_crcs_and_cow() {
    let host = common::TestCompHost;
    let shape = common::make_test_shape(2, 0, 0);
    let keys: Vec<_> = (0..16i64)
        .map(|k| common::make_key_summary(shape, k, &[(USECS_PER_DAY, k, k * 2)]))
        .collect();
    let raw = emit_scope_object(&keys, EmitScopeOptions::default(), None, None, None).unwrap();
    let tree = ChunkTree::pack(&raw, &ChunkTreePackOptions::default(), None, Some(&host)).unwrap();

    // 1. Corrupt SCT2 magic.
    let mut bad_magic = tree.packed.clone();
    bad_magic[0] ^= 0xFF;
    assert!(ChunkTree::open(bad_magic, None, RelLocatorKey::default(), 1).is_err());

    // 2. Corrupt SCT2 version.
    let mut bad_ver = tree.packed.clone();
    bad_ver[4] = 99;
    assert!(ChunkTree::open(bad_ver, None, RelLocatorKey::default(), 1).is_err());

    // 3. Corrupt hot_hdr CRC32C payload byte.
    let mut bad_hdr = tree.packed.clone();
    let hdr_pos = tree.hdr.hot_hdr_off as usize;
    bad_hdr[hdr_pos] ^= 0x55;
    let opened_bad_hdr = ChunkTree::open(bad_hdr, None, RelLocatorKey::default(), 1).unwrap();
    assert!(opened_bad_hdr.verify(Some(&host)).is_err());

    // 4. Corrupt a data chunk payload byte.
    let mut bad_chunk = tree.packed.clone();
    let cpos = (tree.chunks[0].hot_off as usize) + 20;
    if cpos < bad_chunk.len() {
        bad_chunk[cpos] ^= 0xAA;
        let opened_bad = ChunkTree::open(bad_chunk, None, RelLocatorKey::default(), 1).unwrap();
        assert!(opened_bad.verify(Some(&host)).is_err());
    }

    // 5. Reject invalid ScopeCowDir version & mismatched local length.
    let bad_cow = vec![0u8; 16];
    assert!(ScopeCowDir::decode(&bad_cow, 1, 1, 0, Some(&host)).is_err());
}
