#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;

use sift_f2_part::{
    BumpAlloc, ByteRange, PackItem, PartHost, PartView, PartWriteOpts, PreferredExtents,
    SIFT_WIDE_FORMAT_VER, SIFT_WIDE_FORMAT_VER_1, SIFT_WIDE_FORMAT_VER_V2, SecInput, ShadowAlloc,
    SiftExtent, WideWriteOpts, is_part_consolidated, is_part_packable, is_part_small,
    move_part_tail, open_part, open_part_packed_slot, pack_fit, verify_packed_page, verify_part,
    write_packed_page, write_part, write_part_in_memory, write_wide_part,
};
use sift_f2_wire::page::{BLCKSZ, payload_page};
use sift_f2_wire::tags::{
    SIFT_PART_F21_SEC_COMP, SIFT_PART_F21_WIDE, SIFT_PART_F24_BLOCKED_SEC, SIFT_PART_FLAG_BUILT,
    SIFT_PART_FLAG_INLINE_STREAM, SIFT_PART_FLAG_PACKED_SLOT, SIFT_PARTHDR_VERSION_2_0,
    SIFT_PARTHDR_VERSION_2_1, SIFT_PARTHDR_VERSION_2_3, SIFT_PARTHDR_VERSION_2_4,
    SIFT_SEC_BLOCK_SIZE, SIFT_SEC_FLAG_BLOCKED, SIFT_SEC_FLAG_COMPRESSED, SIFT_SEC_FLAG_REQUIRED,
    SiftSectionTag,
};
use sift_granule::GranuleView;
use sift_host::{BlockNo, BlockOwnerKind, Host, RelHandle, XlogImageMode};

use common::{TrackingCompHost, build_int_granules};

#[test]
fn phd2_ver1_through_v4_roundtrip_extlist_preferred_and_tail_move() {
    let host = TrackingCompHost::shadow();
    let rel = RelHandle::null();

    // Test every PHD2 header version v1..v4 over ShadowDisk.
    for (idx, ver) in [
        SIFT_PARTHDR_VERSION_2_0,
        SIFT_PARTHDR_VERSION_2_1,
        SIFT_PARTHDR_VERSION_2_3,
        SIFT_PARTHDR_VERSION_2_4,
    ]
    .into_iter()
    .enumerate()
    {
        let part_gen = 100 + idx as u64;
        let part_id = 7 + idx as u32;
        let schema_blob = vec![0xA5u8; 256];
        let gran_blob: Vec<u8> = (0..28_000usize).map(|i| (i * 31 % 251) as u8).collect();
        let mut alloc = ShadowAlloc::new(&host.inner);

        let opts = PartWriteOpts {
            version: ver,
            part_id,
            part_gen,
            level: 1,
            ncols: 4,
            nrows: 4096,
            ngranules: 2,
            // Force indirect SIFT_PT_EXTLIST spillover.
            inline_extent_cap: Some(1),
            max_extent_blocks: 2,
            ..PartWriteOpts::default()
        };
        let secs = vec![
            SecInput::new(SiftSectionTag::SecSchema, schema_blob.clone())
                .with_flags(SIFT_SEC_FLAG_REQUIRED),
            SecInput::new(SiftSectionTag::SecGranules, gran_blob.clone()),
        ];

        let res = write_part(&host, rel, &mut alloc, &opts, secs).unwrap();
        assert_eq!(res.hdr_version, ver);
        assert!(!res.inline_stream);
        assert!(res.extlist_pages >= 1);
        assert!(res.data_pages >= 4);
        alloc.promote_all(
            res.commit_proof.as_ref().unwrap(),
            BlockOwnerKind::PartData,
            part_gen,
        );
        host.inner.assert_strict_conservation();

        let opened = open_part(&host, rel, res.header_blk, part_gen, part_id).unwrap();
        assert_eq!(opened.hdr.version, ver);
        assert_eq!(opened.hdr.part_gen, part_gen);
        assert_eq!(opened.extlist_pages.len() as u32, res.extlist_pages);
        verify_part(&host, rel, &opened).unwrap();

        assert_eq!(
            opened
                .read_section(&host, rel, SiftSectionTag::SecSchema as u16)
                .unwrap()
                .unwrap(),
            schema_blob
        );
        assert_eq!(
            opened
                .read_section(&host, rel, SiftSectionTag::SecGranules as u16)
                .unwrap()
                .unwrap(),
            gran_blob
        );

        // Exercise scatter-gather read_ranges across multiple pages.
        let mut scatter = vec![0u8; 600];
        let gsec = opened.section_tag(SiftSectionTag::SecGranules).unwrap();
        opened
            .read_ranges(
                &host,
                rel,
                &[
                    ByteRange {
                        off: gsec.off + 100,
                        len: 200,
                        dst_off: 0,
                    },
                    ByteRange {
                        off: gsec.off + 17_000,
                        len: 400,
                        dst_off: 200,
                    },
                ],
                &mut scatter,
            )
            .unwrap();
        assert_eq!(&scatter[..200], &gran_blob[100..300]);
        assert_eq!(&scatter[200..600], &gran_blob[17_000..17_400]);
    }

    // Verify Format 2.0 rejects non-zero fmt21_flags.
    let mut bad_alloc = BumpAlloc::new(0);
    let mem = TrackingCompHost::mem();
    let bad_opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_0,
        fmt21_flags: SIFT_PART_F21_SEC_COMP,
        ..PartWriteOpts::default()
    };
    assert!(write_part(&mem, rel, &mut bad_alloc, &bad_opts, vec![]).is_err());

    // Exercise PreferredExtents + move_part_tail on MemHost.
    let mem = TrackingCompHost::mem();
    let mut bump = BumpAlloc::new(100);
    let pref_blocks = vec![SiftExtent::new(10, 4)];
    let mut pref_alloc = PreferredExtents::new(&mut bump, &pref_blocks);
    let payload: Vec<u8> = (0..18_000usize).map(|i| (i % 199) as u8).collect();
    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_gen: 55,
        part_id: 3,
        max_extent_blocks: 2,
        ..PartWriteOpts::default()
    };
    let wres = write_part(
        &mem,
        rel,
        &mut pref_alloc,
        &opts,
        vec![SecInput::new(SiftSectionTag::SecGranules, payload.clone())],
    )
    .unwrap();
    assert_eq!(pref_alloc.taken_blocks(), 4);
    assert!(!pref_alloc.has_preferred());

    let p = open_part(&mem, rel, wres.header_blk, 55, 3).unwrap();
    assert!(p.extents.iter().any(|e| e.start < 20));
    let tail_cut = 12u32;
    let tail_pages: u32 = p
        .extents
        .iter()
        .map(|e| {
            let end = e.start + e.nblocks;
            end.saturating_sub(e.start.max(tail_cut))
        })
        .sum();
    let mut move_alloc = BumpAlloc::new(200);
    let replacement = vec![SiftExtent::new(50, tail_pages)];
    let moved = move_part_tail(&mem, rel, &mut move_alloc, &p, tail_cut, &replacement).unwrap();
    let p2 = open_part(&mem, rel, moved.header_blk, 55, 3).unwrap();
    verify_part(&mem, rel, &p2).unwrap();
    assert_eq!(
        p2.read_section(&mem, rel, SiftSectionTag::SecGranules as u16)
            .unwrap()
            .unwrap(),
        payload
    );
    assert!(moved.freed.iter().any(|e| e.start == p.header_blk));

    // Exercise in-memory part builder.
    let mem_part = write_part_in_memory(
        &mem,
        rel,
        &opts,
        vec![SecInput::new(
            SiftSectionTag::SecSchema,
            b"hello-mem".to_vec(),
        )],
    )
    .unwrap();
    assert!(mem_part.is_inline_stream());
    assert_eq!(
        mem_part
            .read_section(&mem, rel, SiftSectionTag::SecSchema as u16)
            .unwrap()
            .unwrap(),
        b"hello-mem"
    );
}

#[test]
fn sfbs_blocked_and_whole_section_compression_and_corruption() {
    let host = TrackingCompHost::mem();
    let rel = RelHandle::null();
    let mut alloc = BumpAlloc::new(1);

    // 200 KiB compressible payload (> 3 x 64 KiB blocks -> triggers SFBS blocked compression).
    let mut preagg_raw = Vec::with_capacity(200_000);
    for blk in 0..4u8 {
        for rep in 0..50_000usize {
            // Long runs that RLE compresses tightly while remaining distinguishable per block.
            let val = if rep % 64 < 60 {
                blk + 10
            } else {
                (rep & 0xFF) as u8
            };
            preagg_raw.push(val);
        }
    }
    // 2 KiB compressible SEC_MERGEABLE_STATS -> triggers whole-section compression.
    let mut mstats_raw = vec![0x42u8; 2048];
    mstats_raw[1024..1040].copy_from_slice(b"distinct-payload");

    let opts = PartWriteOpts {
        version: SIFT_PARTHDR_VERSION_2_4,
        part_gen: 77,
        part_id: 2,
        compress_sections: true,
        ..PartWriteOpts::default()
    };
    let res = write_part(
        &host,
        rel,
        &mut alloc,
        &opts,
        vec![
            SecInput::new(SiftSectionTag::SecPreagg, preagg_raw.clone()),
            SecInput::new(SiftSectionTag::SecMergeableStats, mstats_raw.clone()),
        ],
    )
    .unwrap();
    assert_ne!(res.fmt21_flags & SIFT_PART_F24_BLOCKED_SEC, 0);
    assert_ne!(res.fmt21_flags & SIFT_PART_F21_SEC_COMP, 0);

    let part = open_part(&host, rel, res.header_blk, 77, 2).unwrap();
    let psec = *part.section_tag(SiftSectionTag::SecPreagg).unwrap();
    let msec = *part.section_tag(SiftSectionTag::SecMergeableStats).unwrap();
    assert_ne!(psec.flags & SIFT_SEC_FLAG_BLOCKED, 0);
    assert_ne!(msec.flags & SIFT_SEC_FLAG_COMPRESSED, 0);
    assert_eq!(
        part.section_length(&host, rel, &psec).unwrap(),
        preagg_raw.len() as u64
    );
    assert_eq!(
        part.section_length(&host, rel, &msec).unwrap(),
        mstats_raw.len() as u64
    );

    // Slice read inside block 2 ONLY (offset 2*65536 + 100, len 256):
    // must decode ONLY 1 block out of 4!
    let mut dir = part.open_blocked_dir(&host, rel, &psec).unwrap();
    assert_eq!(dir.nblocks(), 4);
    let slice_off = 2 * u64::from(SIFT_SEC_BLOCK_SIZE) + 100;
    let mut slice_buf = vec![0u8; 256];
    dir.read_slice(&host, &psec, slice_off, &mut slice_buf, |off, dst| {
        part.read_section_raw(&host, rel, &psec, off, dst)
    })
    .unwrap();
    assert_eq!(
        slice_buf.as_slice(),
        &preagg_raw[slice_off as usize..slice_off as usize + 256]
    );
    assert_eq!(dir.stats().blocks_decoded, 1);

    // Repeated read in same block hits the 4-slot LRU cache (0 extra decodes).
    let mut slice_buf2 = vec![0u8; 128];
    dir.read_slice(&host, &psec, slice_off + 32, &mut slice_buf2, |off, dst| {
        part.read_section_raw(&host, rel, &psec, off, dst)
    })
    .unwrap();
    assert_eq!(dir.stats().blocks_decoded, 1);
    assert_eq!(dir.stats().cache_hits, 1);

    // Full decompression + full part verification.
    assert_eq!(
        part.read_section(&host, rel, SiftSectionTag::SecPreagg as u16)
            .unwrap()
            .unwrap(),
        preagg_raw
    );
    assert_eq!(
        part.read_section(&host, rel, SiftSectionTag::SecMergeableStats as u16)
            .unwrap()
            .unwrap(),
        mstats_raw
    );
    verify_part(&host, rel, &part).unwrap();

    // Corrupt a byte inside one SFBS data block page and confirm verify_part rejects it.
    let corrupt_blk = part.page_block(0).unwrap();
    let mut page = [0u8; BLCKSZ];
    host.read_page(rel, corrupt_blk, &mut page).unwrap();
    page[128] ^= 0xFF;
    host.inner.put_page(corrupt_blk, page);
    assert!(verify_part(&host, rel, &part).is_err());
}

#[test]
fn sfwp_ver1_v2_v3_wide_parts_selective_column_io_zero_untouched_blocks() {
    for &wide_ver in &[
        SIFT_WIDE_FORMAT_VER_1,
        SIFT_WIDE_FORMAT_VER_V2,
        SIFT_WIDE_FORMAT_VER,
    ] {
        let host = TrackingCompHost::shadow();
        let rel = RelHandle::null();
        let mut alloc = ShadowAlloc::new(&host.inner);

        // 4 columns, 6 granules x 1024 rows = 6144 rows so each column stream
        // occupies multiple distinct 8 KiB physical blocks!
        let ngranules = 6u32;
        let ncols = 4usize;
        let rows_per_gran = 1024usize;
        let (gdir_bytes, gran_bytes, _descs) = build_int_granules(ngranules, ncols, rows_per_gran);

        let wopts = WideWriteOpts {
            part: PartWriteOpts {
                version: SIFT_PARTHDR_VERSION_2_4,
                part_id: 9,
                part_gen: 300 + u64::from(wide_ver),
                level: 1,
                ncols: ncols as u16,
                nrows: (ngranules as u64) * (rows_per_gran as u64),
                ngranules,
                granule_rows: rows_per_gran as u32,
                fmt21_flags: SIFT_PART_F21_WIDE,
                ..PartWriteOpts::default()
            },
            wide_version: wide_ver,
            granule_bytes_target: 32_768,
        };

        let res = write_wide_part(
            &host,
            rel,
            &mut alloc,
            &wopts,
            vec![
                SecInput::new(SiftSectionTag::SecGranuleDir, gdir_bytes),
                SecInput::new(SiftSectionTag::SecGranules, gran_bytes.clone()),
            ],
        )
        .unwrap();
        assert_ne!(res.fmt21_flags & SIFT_PART_F21_WIDE, 0);
        alloc.promote_all(
            res.commit_proof.as_ref().unwrap(),
            BlockOwnerKind::PartData,
            wopts.part.part_gen,
        );
        host.inner.assert_strict_conservation();

        // Open part & inspect stream physical block ranges.
        let part = open_part(&host, rel, res.header_blk, wopts.part.part_gen, 9).unwrap();
        assert!(part.is_wide());
        let wp = part.wide.as_ref().unwrap();
        assert_eq!(wp.meta.version, wide_ver);
        assert!(!wp.marks.is_empty());

        // Compute strictly-interior physical blocks belonging ONLY to column streams
        // other than column 2 (i.e. stream_id != 3; stream_id 0=_tid, 1=col0, 2=col1, 3=col2, 4=col3).
        let stream_blocks = |slot: usize| -> BTreeSet<u32> {
            let loc = wp.streams[slot];
            let mut set = BTreeSet::new();
            if loc.phys_len > 0 {
                let p0 = payload_page(loc.phys_off);
                let p1 = payload_page(loc.phys_off + loc.phys_len - 1);
                for p in p0..=p1 {
                    set.insert(part.page_block(p).unwrap());
                }
            }
            set
        };
        let hdr_blks = stream_blocks(0);
        let target_col2_blks = stream_blocks(4); // slot = stream_id(3) + 1 = 4 (col 2 chunk index 3)
        let mut forbidden_blks = BTreeSet::new();
        for other_slot in [1usize, 2, 3, 5] {
            for blk in stream_blocks(other_slot) {
                if !hdr_blks.contains(&blk) && !target_col2_blks.contains(&blk) {
                    forbidden_blks.insert(blk);
                }
            }
        }
        assert!(
            !forbidden_blks.is_empty(),
            "expected multi-page untouched column streams"
        );

        // Reset read tracker, open PartView, and read ONLY column 2 (chunk index 3) across ALL granules!
        host.reset_reads();
        let view = PartView::new(&host, rel, part.clone());
        for g in 0..ngranules {
            let (gd, lg) = view.load_granule_chunks(g, &[3]).unwrap();
            let gv = GranuleView::open(lg.record_bytes(), Some(&gd), None).unwrap();
            let (vals, nulls) = gv.decode_ints(2, &host.inner).unwrap();
            assert_eq!(vals.len(), rows_per_gran);
            assert!(nulls.iter().all(|&n| !n));
        }

        let touched = host.read_blocks();
        let leaked: Vec<u32> = touched.intersection(&forbidden_blks).copied().collect();
        assert!(
            leaked.is_empty(),
            "SFWP v{wide_ver}: selective column read touched forbidden blocks of other columns: {leaked:?}"
        );

        // Verify full byte-for-byte parity of SEC_GRANULES and full wide check().
        let full_grans = part
            .read_section(&host, rel, SiftSectionTag::SecGranules as u16)
            .unwrap()
            .unwrap();
        assert_eq!(full_grans, gran_bytes);
        verify_part(&host, rel, &part).unwrap();

        // Prefetch page list for column 2 only must stay strictly within target stream pages.
        let want = [false, false, true, false];
        let pref = wp
            .prefetch_pages(&host, rel, &part, &[[0, ngranules]], Some(&want), false, 64)
            .unwrap();
        assert!(!pref.is_empty());
        for p in pref {
            let blk = part.page_block(p).unwrap();
            assert!(target_col2_blks.contains(&blk));
        }
    }
}

#[test]
fn sfpk_packed_inline_parts_zero_extra_io_and_corruption() {
    let host = TrackingCompHost::shadow();
    let rel = RelHandle::null();

    // Build 4 tiny inline-stream parts in memory and pack them into 1 SFPK page.
    let mut items = Vec::new();
    let mut payloads = Vec::new();
    for i in 0..4u32 {
        let part_gen = 500 + u64::from(i);
        let pid = 10 + i;
        let data = format!("packed-inline-part-payload-{i}").into_bytes();
        let opts = PartWriteOpts {
            version: SIFT_PARTHDR_VERSION_2_4,
            part_gen,
            part_id: pid,
            level: 1,
            ncols: 2,
            nrows: 16,
            ngranules: 1,
            ..PartWriteOpts::default()
        };
        let p = write_part_in_memory(
            &host,
            rel,
            &opts,
            vec![SecInput::new(SiftSectionTag::SecSchema, data.clone())],
        )
        .unwrap();
        assert!(p.is_inline_stream());
        items.push(PackItem::from_part(&p).unwrap());
        payloads.push((part_gen, pid, data));
    }

    assert_eq!(pack_fit(&items), 4);
    assert!(is_part_packable(1, 0, false, 1500));
    assert!(!is_part_packable(0, 0, false, 1500));
    assert!(is_part_packable(0, SIFT_PART_FLAG_PACKED_SLOT, false, 5000));
    assert!(!is_part_packable(1, 0, true, 100));
    assert!(is_part_consolidated(1, SIFT_PART_FLAG_BUILT));
    assert!(!is_part_small(1, SIFT_PART_FLAG_BUILT, 1024));
    assert!(is_part_small(1, 0, 1024));

    let mut alloc = ShadowAlloc::new(&host.inner);
    let packed_blk = write_packed_page(&host, rel, &mut alloc, &items).unwrap();
    let lsn_before = host.inner.current_lsn();
    assert!(lsn_before >= 1);
    // CommitProof isn't returned by write_packed_page, verify readable while allocated or commit via dummy:
    // Actually ShadowDisk allows reading AllocatedUncommitted directly!
    let pp = verify_packed_page(&host, rel, packed_blk).unwrap();
    assert_eq!(pp.nslots, 4);

    // Reading ANY slot touches ONLY packed_blk (1 page, ZERO extra data I/O!).
    for (slot_idx, (part_gen, pid, expected)) in payloads.iter().enumerate() {
        host.reset_reads();
        let opened =
            open_part_packed_slot(&host, rel, packed_blk, *part_gen, *pid, slot_idx as u8).unwrap();
        assert!(opened.is_packed);
        assert_eq!(opened.pack_slot, slot_idx as u8);
        assert_ne!(opened.hdr.flags & SIFT_PART_FLAG_INLINE_STREAM, 0);
        assert!(opened.owned_blocks().is_empty());
        let got = opened
            .read_section(&host, rel, SiftSectionTag::SecSchema as u16)
            .unwrap()
            .unwrap();
        assert_eq!(&got, expected);
        let blks = host.read_blocks();
        assert_eq!(blks.len(), 1);
        assert!(blks.contains(&packed_blk));
    }

    // Wrong slot hint or missing part_gen fails cleanly.
    assert!(open_part_packed_slot(&host, rel, packed_blk, 500, 10, 2).is_err());
    assert!(open_part(&host, rel, packed_blk, 9999, 10).is_err());

    // Corrupt packed page payload and verify checksum failure.
    let mut bad_page = [0u8; BLCKSZ];
    host.read_page(rel, packed_blk, &mut bad_page).unwrap();
    bad_page[300] ^= 0x55;
    let mut x = host.inner.xlog_start(rel).unwrap();
    host.inner
        .xlog_stage_page(
            x,
            rel,
            BlockNo::new(packed_blk),
            XlogImageMode::FullImage,
            &bad_page,
        )
        .unwrap();
    host.inner.xlog_finish(x).unwrap();
    let _ = &mut x;
    assert!(verify_packed_page(&host, rel, packed_blk).is_err());
    alloc.rollback();
}
