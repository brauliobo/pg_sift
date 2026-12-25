#![allow(clippy::unwrap_used, clippy::expect_used)]

//! End-to-end portable BM25 engine tests over `sift_host::MemHost`:
//! - `FMT1..FMT11` segment write/read parity + `format > 11` unsupported guard
//! - Full SiftQL search (boolean, phrase, prefix, fuzzy, regex, multi-field boosts)
//! - Block-Max WAND unit & block skipping parity against exhaustive scoring
//! - Document deletion + persisted `live2` `BND2` bound tightening + torn-write FNV-1a fallback
//! - `MemHost` interrupt cancellation (`SiftError::Canceled`)
//! - Spillable `InvBuf` -> `Run` -> `merge_runs` and multi-segment `merge_segments` parity

use sift_abi::SIFT_RS_BLCKSZ;
use sift_bm25::SIFT_FIELD_SEP;
use sift_bm25::analyze::{Analyzer, AnalyzerConfig, Stemmer};
use sift_bm25::bitmap::sift_tid;
use sift_bm25::posting::ScoreRef;
use sift_bm25::query::{analyze_query, parse_query};
use sift_bm25::rank::{count_matches, search_topk};
use sift_bm25::runs_merge::{
    InvBuf, MergePolicy, merge_irreducible, merge_pick, merge_runs, merge_segments, merge_tier,
};
use sift_bm25::segment::live::{Live2BoundsHdr, read_live2_header};
use sift_bm25::segment::{
    SIFT_BM25_SEGFMT_MAX, SIFT_SEG_DIRTY, SIFT_SEGFMT_F21, SIFT_SEGFMT_FMT11, SIFT_SEGFMT_PACKED,
    SIFT_SEGFMT_POSBLK, SIFT_SEGFMT_RANKBITS, SegmentReader,
};
use sift_bm25::stream::{MemPageStore, SIFT_PAGE_DATA_OFFSET, payload_off, payload_page};
use sift_host::{Host, MemHost, RelHandle, SiftError};

fn make_doc_text(sb: u32, idx: u32) -> String {
    if sb == 0 && idx == 0 {
        "rust rust rust rust rust engine".to_owned()
    } else if sb == 0 && idx < 4 {
        "rust search engine fast portable bm25".to_owned()
    } else if sb == 1 && idx == 0 {
        "rust fast search benchmark".to_owned()
    } else {
        // Long document with single occurrence -> low BM25 score
        let filler = "alpha beta gamma delta epsilon zeta eta theta iota kappa ".repeat(4);
        format!("rust {filler} doc{sb}_{idx}")
    }
}

#[test]
fn format_ladder_fmt1_to_fmt11_and_fmt12_unsupported_guard() {
    let host = MemHost::new();
    let mut store = MemPageStore::new(&host, 2);
    let mut analyzer = Analyzer::new(AnalyzerConfig::new(true, true, Stemmer::En));
    analyzer.set_positions(true);
    let score_ref = ScoreRef::default();

    for (gen_idx, &fmt) in [
        SIFT_SEGFMT_RANKBITS,
        SIFT_SEGFMT_PACKED,
        SIFT_SEGFMT_POSBLK,
        SIFT_SEGFMT_F21,
        SIFT_SEGFMT_FMT11,
    ]
    .iter()
    .enumerate()
    {
        let mut inv = InvBuf::new(1024 * 1024, true, 0);
        let shared_vocab: String = (0..60).map(|i| format!("prefix_term_{i:03} ")).collect();
        inv.add_text(
            sift_tid(0, 1),
            &analyzer,
            format!("fast search engine {shared_vocab}").as_bytes(),
        )
        .unwrap();
        inv.add_text(
            sift_tid(1, 2),
            &analyzer,
            format!("portable rust bm25 search {shared_vocab}").as_bytes(),
        )
        .unwrap();
        inv.add_text(
            sift_tid(256, 1),
            &analyzer,
            format!("search engine fast {shared_vocab}").as_bytes(),
        )
        .unwrap();
        let entry = inv
            .write_segment(&mut store, (gen_idx + 1) as u64, score_ref, fmt, None)
            .unwrap();
        assert_eq!(entry.format, fmt);

        let mut seg = SegmentReader::open(&host, RelHandle::null(), entry).unwrap();
        assert_eq!(seg.fmt, fmt);
        assert_eq!(seg.dict.fst.is_some(), fmt >= SIFT_SEGFMT_F21);

        let q = analyze_query(&parse_query("\"fast search\"").unwrap(), &analyzer).unwrap();
        let (hits, _) = search_topk(std::slice::from_mut(&mut seg), &q, 1.2, 0.75, 10).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].key, sift_tid(0, 1));

        // Exercise FST1 / dict expansion for prefix, fuzzy, wildcard, regex in search_topk
        for (qtext, expected_count) in [
            ("port*", 1),
            ("portabl~1", 1),
            ("f*st", 2),
            ("/bm[0-9]+/", 1),
        ] {
            let qe = analyze_query(&parse_query(qtext).unwrap(), &analyzer).unwrap();
            assert_eq!(
                count_matches(std::slice::from_mut(&mut seg), &qe).unwrap(),
                expected_count,
                "fmt={fmt} query={qtext}"
            );
        }

        // Verify FMT1 rankbits & FMT2+ live2 deletion parity
        assert!(seg.delete_key(&mut store, sift_tid(0, 1)).unwrap());
        assert_eq!(
            count_matches(std::slice::from_mut(&mut seg), &q).unwrap(),
            0
        );

        // Verify FMT12+ forward-compat guard
        let mut future_entry = entry;
        future_entry.format = SIFT_BM25_SEGFMT_MAX + 1;
        let err = SegmentReader::open(&host, RelHandle::null(), future_entry).unwrap_err();
        assert!(matches!(err, SiftError::Unsupported { .. }));
    }
}

#[test]
fn end_to_end_index_wand_skip_delete_bnd2_torn_write_and_merge_parity() {
    let host = MemHost::new();
    let mut store = MemPageStore::new(&host, 2);
    let mut analyzer = Analyzer::new(AnalyzerConfig::default());
    analyzer.set_positions(true);
    let score_ref = ScoreRef::default();

    // Build a multi-superblock FMT11 segment (10 superblocks, 80 docs per SB = 800 docs)
    // with grouped_min_df = 64 so "rust" uses GROUPED + blk_bound + BMW128 + FST1!
    let mut inv = InvBuf::new(8 * 1024 * 1024, true, 0);
    for sb in 0..10u32 {
        for i in 0..80u32 {
            // Spread across all 16 scoring blocks (pages 0..255)
            let pg = (i * 3) % 256;
            let off = ((i % 4) + 1) as u16;
            let key = sift_tid((sb << 8) + pg, off);
            let text = make_doc_text(sb, i);
            inv.add_text(key, &analyzer, text.as_bytes()).unwrap();
        }
    }
    let entry = inv
        .write_segment(&mut store, 1, score_ref, SIFT_SEGFMT_FMT11, Some(64))
        .unwrap();

    let mut seg = SegmentReader::open(&host, RelHandle::null(), entry).unwrap();
    assert!(seg.dict.fst.is_some());

    // 1. WAND top-k search skips low-bound blocks/superblocks while matching exhaustive top-k bit-for-bit!
    let q_rust = analyze_query(&parse_query("rust").unwrap(), &analyzer).unwrap();
    let (top3, wand_stats) =
        search_topk(std::slice::from_mut(&mut seg), &q_rust, 1.2, 0.75, 3).unwrap();
    let (all_hits, _) =
        search_topk(std::slice::from_mut(&mut seg), &q_rust, 1.2, 0.75, 1000).unwrap();
    assert_eq!(all_hits.len(), 800);
    assert_eq!(top3, all_hits[..3]);
    assert_eq!(top3[0].key, sift_tid(0, 1)); // highest-tf short doc
    assert!(
        wand_stats.blocks_skipped > 0,
        "expected Block-Max WAND to skip blocks, got {wand_stats:?}"
    );
    assert!(
        wand_stats.bmw_unit_skips > 0,
        "expected Block-Max WAND to skip cold superblocks, got {wand_stats:?}"
    );

    // 2. Delete the hottest document (sb 0, pg 0, off 1) and refresh persisted BND2 bounds!
    let hot_key = sift_tid(0, 1);
    let term_info = seg.lookup(b"rust").unwrap().unwrap();
    let orig_bounds = seg.open_postings(&term_info, false).unwrap().bounds();
    let orig_sb0_blk0 = orig_bounds[0].blk_bound[0];

    assert!(seg.delete_key(&mut store, hot_key).unwrap());
    assert!(!seg.delete_key(&mut store, hot_key).unwrap()); // idempotent
    assert_ne!(seg.entry.flags & SIFT_SEG_DIRTY, 0);

    let n_overridden = seg.refresh_bounds(&mut store, score_ref).unwrap();
    assert!(
        n_overridden > 0,
        "expected BND2 bound override entry for dirty SB 0"
    );

    let tightened = seg
        .apply_live_bounds(term_info.post_off, 0, &orig_bounds[0].blk_bound)
        .unwrap()
        .expect("SB 0 should have a persisted BND2 override");
    assert!(
        tightened[0] < orig_sb0_blk0,
        "expected tightened bound {} < disk bound {}",
        tightened[0],
        orig_sb0_blk0
    );

    // Re-open segment fresh from MemHost to prove BND2 persisted on disk pages!
    let mut seg_reopened = SegmentReader::open(&host, RelHandle::null(), seg.entry).unwrap();
    let (top3_after_del, _) = search_topk(
        std::slice::from_mut(&mut seg_reopened),
        &q_rust,
        1.2,
        0.75,
        3,
    )
    .unwrap();
    assert!(!top3_after_del.iter().any(|h| h.key == hot_key));
    assert_eq!(
        count_matches(std::slice::from_mut(&mut seg_reopened), &q_rust).unwrap(),
        799
    );

    // 3. Simulate a torn BND2 write (flip one byte in the persisted BND2 entry array)
    //    and verify FNV-1a checksum catches it and safely falls back to on-disk bounds!
    let run = seg_reopened.live_run();
    let h = read_live2_header(&run, &host, RelHandle::null()).unwrap();
    let corrupt_off = h.bounds_off() + (Live2BoundsHdr::WIRE_SIZE as u64) + 16;
    let corrupt_blk = run.first_blk + payload_page(corrupt_off);
    let mut page = [0u8; SIFT_RS_BLCKSZ];
    host.read_page(RelHandle::null(), corrupt_blk, &mut page)
        .unwrap();
    page[SIFT_PAGE_DATA_OFFSET + payload_off(corrupt_off)] ^= 0xFF;
    host.put_page(corrupt_blk, page);

    let mut seg_torn = SegmentReader::open(&host, RelHandle::null(), seg.entry).unwrap();
    assert!(
        seg_torn
            .apply_live_bounds(term_info.post_off, 0, &orig_bounds[0].blk_bound)
            .unwrap()
            .is_none(),
        "torn BND2 checksum must fall back cleanly to on-disk bounds"
    );
    // Search results remain 100% identical despite torn BND2!
    let (top3_torn, _) =
        search_topk(std::slice::from_mut(&mut seg_torn), &q_rust, 1.2, 0.75, 3).unwrap();
    assert_eq!(top3_torn, top3_after_del);

    // 4. Create a second segment, merge both segments (compacting away deleted doc),
    //    and assert bit-identical search results before vs after merge!
    let mut inv2 = InvBuf::new(1024 * 1024, true, 0);
    inv2.add_text(
        sift_tid(20 << 8, 1),
        &analyzer,
        b"rust search engine blazing",
    )
    .unwrap();
    inv2.add_text(sift_tid(20 << 8, 2), &analyzer, b"rust portable engine")
        .unwrap();
    let entry2 = inv2
        .write_segment(&mut store, 2, score_ref, SIFT_SEGFMT_FMT11, None)
        .unwrap();

    let seg1_for_cmp = SegmentReader::open(&host, RelHandle::null(), seg.entry).unwrap();
    let seg2_for_cmp = SegmentReader::open(&host, RelHandle::null(), entry2).unwrap();
    let mut two_segs = vec![seg1_for_cmp, seg2_for_cmp];
    let (pre_merge_hits, _) = search_topk(&mut two_segs, &q_rust, 1.2, 0.75, 10).unwrap();

    let merged_entry = merge_segments(
        &mut two_segs,
        &mut store,
        3,
        score_ref,
        SIFT_SEGFMT_FMT11,
        Some(64),
    )
    .unwrap()
    .unwrap();
    assert_eq!(merged_entry.ndocs, 801); // 799 live + 2 new
    assert_eq!(merged_entry.flags & SIFT_SEG_DIRTY, 0);

    let mut merged_seg = SegmentReader::open(&host, RelHandle::null(), merged_entry).unwrap();
    let (post_merge_hits, _) = search_topk(
        std::slice::from_mut(&mut merged_seg),
        &q_rust,
        1.2,
        0.75,
        10,
    )
    .unwrap();
    assert_eq!(pre_merge_hits.len(), post_merge_hits.len());
    for (a, b) in pre_merge_hits.iter().zip(post_merge_hits.iter()) {
        assert_eq!(a.key, b.key);
        assert!(
            (a.score - b.score).abs() < 1e-5,
            "score mismatch for key {}: pre={} post={}",
            a.key,
            a.score,
            b.score
        );
    }

    // 5. Host interrupt cancellation check
    host.set_canceled(true);
    let canceled = search_topk(std::slice::from_mut(&mut merged_seg), &q_rust, 1.2, 0.75, 5);
    assert_eq!(canceled, Err(SiftError::Canceled));
    host.set_canceled(false);
}

#[test]
fn spill_runs_multifield_and_tiered_merge_policy() {
    let host = MemHost::new();
    let mut store = MemPageStore::new(&host, 2);
    let cfg = AnalyzerConfig::new(true, true, Stemmer::None)
        .with_synthetic(2, "title,body")
        .unwrap();
    let mut analyzer = Analyzer::new(cfg);
    analyzer.set_positions(true);
    let score_ref = ScoreRef::default();

    // Force spill to OS temp file by setting a tiny 128-byte spool budget!
    let mut inv = InvBuf::new(256, true, 2);
    let mut runs = Vec::new();
    for d in 0..30u32 {
        let key = sift_tid(d / 4, ((d % 4) + 1) as u16);
        let text = if d % 5 == 0 {
            format!(
                "Rust Guide{}portable bm25 search engine {d}",
                SIFT_FIELD_SEP as char
            )
        } else {
            format!(
                "Database Note{}rust storage layout {d}",
                SIFT_FIELD_SEP as char
            )
        };
        let full = inv.add_text(key, &analyzer, text.as_bytes()).unwrap();
        if full {
            let run = inv.spill(128).unwrap();
            assert!(run.is_spilled());
            runs.push(run);
        }
    }
    if !inv.is_empty() {
        runs.push(inv.spill(128).unwrap());
    }
    assert!(runs.len() >= 2);

    let entry = merge_runs(
        &mut runs,
        &mut store,
        10,
        score_ref,
        SIFT_SEGFMT_FMT11,
        None,
    )
    .unwrap();
    assert_eq!(entry.ndocs, 30);

    let mut seg = SegmentReader::open(&host, RelHandle::null(), entry).unwrap();
    assert_eq!(seg.nfields(), 2);

    // Field-scoped query + prefix_index fast lookup
    let q_title = analyze_query(&parse_query("title:rust").unwrap(), &analyzer).unwrap();
    let (thits, _) = search_topk(std::slice::from_mut(&mut seg), &q_title, 1.2, 0.75, 50).unwrap();
    assert_eq!(thits.len(), 6); // d = 0, 5, 10, 15, 20, 25

    let q_pfx = analyze_query(&parse_query("po*").unwrap(), &analyzer).unwrap();
    assert!(q_pfx.root.gram); // prefix_len == 2 -> synthetic gram lookup!
    let (phits, _) = search_topk(std::slice::from_mut(&mut seg), &q_pfx, 1.2, 0.75, 50).unwrap();
    assert_eq!(phits.len(), 6);

    // Tiered merge policy checks
    let policy = MergePolicy {
        tier_base: 1024,
        fanin: 4,
        dead_pct: 25,
        max_merge_bytes: 20_000,
    };
    assert_eq!(merge_tier(500, 1024, 4), 0);
    assert_eq!(merge_tier(4096, 1024, 4), 1);
    assert_eq!(merge_tier(16384, 1024, 4), 2);

    let mut entries = Vec::new();
    for i in 0..4u64 {
        let mut e = entry;
        e.seg_gen = i + 1;
        e.bytes = 2000;
        entries.push(e);
    }
    let picked = merge_pick(&policy, &entries, &[30, 30, 30, 30], false);
    assert_eq!(picked.len(), 4);

    // Dead lone-segment rewrite trigger
    let mut dead_e = entry;
    dead_e.flags |= SIFT_SEG_DIRTY;
    dead_e.ndocs = 100;
    let picked_dead = merge_pick(&policy, &[dead_e], &[70], false); // 30% dead >= 25%
    assert_eq!(picked_dead.len(), 1);
    assert_eq!(merge_irreducible(&entries, 3000), 4);
}
