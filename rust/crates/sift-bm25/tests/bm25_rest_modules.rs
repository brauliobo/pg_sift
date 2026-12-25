//! Unit tests for safe BM25 build planning, run shrinking & cut selection,
//! fallback scoring, facet buffer record codec, planner/cscan rules, walk
//! verification, and posting cursor planning.

use sift_abi::pg::{
    BOOLOID, DATEOID, INT2OID, INT4OID, INT8OID, TEXTOID, TIMESTAMPOID, TIMESTAMPTZOID,
};
use sift_bm25::build_plan::{
    TsvectorHost, admit_range_writers, build_bounds, build_budget_split, build_participant_min,
    build_phase_name, build_serial_budgets, compute_parallel_layout, count_explicit_fields,
    decode_tsvector, derive_key_field_names, escape_tsvec_lexeme, estimate_doc_alloc_bytes,
    format_tsvec_positions, merge_range_bytes, runs_score_ref_avgdl, stitch_leader_budget,
};
use sift_bm25::facet_buf::{
    facet_buf_decode_rec, facet_buf_encode_rec, facet_buf_key, facet_buf_key_sb, facet_buf_sort_kb,
};
use sift_bm25::planner_math::{SIFT_AT_EQ, SIFT_AT_LT, SIFT_AT_NE};
use sift_bm25::planner_rules::{
    CScanTotals, SIFT_AT_IN, SIFT_AT_NOT_IN, SIFT_HYB_BM25_TO_COL, SIFT_MODE_RANKED,
    SIFT_MODE_UNORDERED, attr_saop_op, attr_semi_sj_safe, attr_semi_worthwhile, attr_type_compat,
    cscan_accum_totals, cscan_attr_array_action, cscan_heap_superblocks, cscan_in_gate,
    cscan_limit_hint, cscan_start_plan, plan_use_limit_params, planner_late_quals_k,
    planner_match_groups, post_returning_score_idx, step_stamp_failure_meta, tie_hybrid_k,
    tie_limit_rows, tie_ranked_scan_ok,
};
use sift_bm25::posting::postw_logic::CGroupScore;
use sift_bm25::posting::tf_ops::{
    post_blob_len, post_bmw128_ub_params, post_bounds_span_plan, post_count_blkbound_rows,
    post_cursor_buf_size, post_stream_preferred, post_validate_inline,
};
use sift_bm25::runs_ops::{
    SampleHead, SampleStreamHost, compute_runs_cuts, compute_seg_sample_vols, encode_dump_docs,
    encode_dump_postings, encode_dump_term, plan_shrink_runs,
};
use sift_bm25::score_fallback::{
    FbClauseBucket, FbClauseState, FbDocHost, fb_classify_clauses, fb_path_costs,
    fb_select_key_index,
};
use sift_bm25::walk_verify::{
    CPartStats, verify_group_bounds, verify_live_legacy, verify_pos_record_meta,
    walk_finalize_parts,
};
use sift_bm25::{SIFT_BLKS_PER_SB, SIFT_MAX_FIELDS, SIFT_MAX_TERM_BYTES};
use sift_host::SiftError;

#[test]
fn build_plan_budgets_bounds_and_field_names() {
    assert_eq!(build_phase_name(1), Some("initializing"));
    assert_eq!(build_phase_name(5), Some("writing segments"));
    assert_eq!(build_phase_name(99), None);

    assert_eq!(build_bounds(100, 1), Vec::<u32>::new());
    assert_eq!(build_bounds(100, 4), vec![25, 50, 75]);
    assert_eq!(build_bounds(2, 5), vec![1]);

    let min_mem = build_participant_min(true, 100_000, 50_000, 98_304, 8192, 8192);
    assert_eq!(min_mem, 2 * 8192 + 6 * 8192 + 8 * 8192 + 100_000);

    let (nw, scan, spool) = build_budget_split(64 << 20, 4, 512 << 10, 8192).unwrap();
    assert_eq!(nw, 4);
    assert_eq!(scan & 7, 0);
    assert!(spool > 0);
    assert_eq!(build_budget_split(128 << 10, 4, 512 << 10, 8192), None);

    let lay = compute_parallel_layout(64 << 20, scan, spool, 4, true, false, 1024, 24, 8192, |b| b);
    assert_eq!(lay.participants, 5);
    assert_eq!(lay.partitions, 8);
    assert_eq!(lay.unique_offset, 1024);
    assert_eq!(lay.parts_offset, 1024 + 24 * 5 * 8);
    assert_eq!(lay.queue_offset & 7, 0);
    assert_eq!(lay.shared_size, lay.queue_offset + 4 * 8192);

    let (res, ws, inv_b) = build_serial_budgets(16 << 20, true, false, 64 << 10, 8192);
    assert_eq!(res, (2 << 20) & !7);
    assert_eq!(ws, (16 << 20) - res);
    assert_eq!(inv_b, ws / 8);

    let est = estimate_doc_alloc_bytes(2, &[104, 204], &[64, 128], &[false, true], 4, 8192);
    assert_eq!(est, (204 + 128 + 8192) + (1 + 100 + 200 + 8192));

    let mut fdl = [[0u64; SIFT_MAX_FIELDS]; 2];
    fdl[0][0] = 30;
    fdl[1][0] = 70;
    let (avg, favg) = runs_score_ref_avgdl(&[4, 6], &[100, 200], &fdl, &[1, 1], false);
    assert!((avg - 30.0).abs() < 1e-6);
    assert!((favg[0] - 10.0).abs() < 1e-6);

    let (wmem, adm) = admit_range_writers(4, 4 << 20, 1 << 20, &[100_000, 150_000]);
    assert_eq!(wmem, (1 << 20) + 1_000_000);
    assert_eq!(adm, 4);

    assert_eq!(
        stitch_leader_budget(4 << 20, true, 1 << 20, true, false),
        3 << 20
    );
    assert_eq!(
        stitch_leader_budget(4 << 20, true, 1 << 20, false, false),
        0
    );
    assert_eq!(
        stitch_leader_budget(4 << 20, false, 1 << 20, false, false),
        2 << 20
    );
    assert_eq!(merge_range_bytes(64 << 20, 0), 4 << 20);
    assert_eq!(merge_range_bytes(2 << 20, 0), 512 * 1024);
    assert_eq!(merge_range_bytes(64 << 20, 12345), 12345);

    assert_eq!(count_explicit_fields(b""), 0);
    assert_eq!(count_explicit_fields(b"title,body"), 2);
    assert_eq!(
        derive_key_field_names(&[b"Title", b"123col", b"!!!", b"title", b"f4"], 256),
        b"title,_123col,f3,f4,f5"
    );
    // Overflow triggers f1,f2,... fallback
    assert_eq!(
        derive_key_field_names(&[b"longcolumnname1", b"longcolumnname2"], 10),
        b"f1,f2"
    );
}

struct MemTsvec {
    bytes: Vec<u8>,
    out: Vec<u8>,
}

impl TsvectorHost for MemTsvec {
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
    fn read_datum(&mut self, off: i32, dst: &mut [u8]) -> Result<(), SiftError> {
        let s = off as usize;
        dst.copy_from_slice(&self.bytes[s..s + dst.len()]);
        Ok(())
    }
    fn write_text(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.out.extend_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn tsvector_decoding_matches_pg_format() {
    assert_eq!(escape_tsvec_lexeme(b"a'b\\c"), b"'a''b\\\\c'");
    // weight 3 -> 'A' ('D'-3), weight 0 -> none
    assert_eq!(format_tsvec_positions(&[(3 << 14) | 5, 12]), b":5A,12");

    // Build a synthetic binary tsvector with 2 entries:
    // Entry 0: "a'b" (len 3, pos 0, haspos=true), positions [pos=2 weight=2 ('B')]
    // Entry 1: "cat" (len 3, pos 8, haspos=false)
    let mut raw = Vec::new();
    raw.extend_from_slice(&2i32.to_ne_bytes());
    let pack_we = |haspos: bool, len: u32, pos: u32| -> u32 {
        #[cfg(target_endian = "little")]
        {
            u32::from(haspos) | ((len & 0x7ff) << 1) | (pos << 12)
        }
        #[cfg(target_endian = "big")]
        {
            (u32::from(haspos) << 31) | ((len & 0x7ff) << 20) | (pos & 0xfffff)
        }
    };
    raw.extend_from_slice(&pack_we(true, 3, 0).to_ne_bytes());
    raw.extend_from_slice(&pack_we(false, 3, 8).to_ne_bytes());
    // Data section: "a'b" (3 bytes) + 1 pad byte -> aligned at 4: u16 count=1, u16 pos=(2<<14)|2
    raw.extend_from_slice(b"a'b\0");
    raw.extend_from_slice(&1u16.to_ne_bytes());
    raw.extend_from_slice(&((2u16 << 14) | 2u16).to_ne_bytes());
    // At data offset 8: "cat"
    raw.extend_from_slice(b"cat");

    let mut host = MemTsvec {
        bytes: raw,
        out: Vec::new(),
    };
    decode_tsvector(&mut host).unwrap();
    assert_eq!(host.out, b"'a''b':2B 'cat'");
}

struct MockSamples {
    runs: Vec<(u64, Vec<SampleHead>)>,
    pos: Vec<usize>,
    emitted: Vec<Vec<u64>>,
}

impl SampleStreamHost for MockSamples {
    fn init_run(&mut self, run_idx: usize) -> Result<(u64, u64, Option<SampleHead>), SiftError> {
        let (end, ref list) = self.runs[run_idx];
        self.pos[run_idx] = 1;
        Ok((list.len() as u64, end, list.first().cloned()))
    }
    fn next_sample(&mut self, run_idx: usize) -> Result<Option<SampleHead>, SiftError> {
        let i = self.pos[run_idx];
        let list = &self.runs[run_idx].1;
        if i < list.len() {
            self.pos[run_idx] = i + 1;
            Ok(Some(list[i].clone()))
        } else {
            Ok(None)
        }
    }
    fn emit_starts(&mut self, starts: &[u64]) -> Result<(), SiftError> {
        self.emitted.push(starts.to_vec());
        Ok(())
    }
    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }
}

#[test]
fn runs_ops_shrink_cuts_and_dump_encoding() {
    let (steps, final_order) = plan_shrink_runs(&[10, 40, 20, 30, 5], 2, 3);
    assert_eq!(steps.len(), 2);
    // First step picks smallest 2 (n = min(3, 5 - 2 + 1) = 3 -> 5, 10, 20 => sum 35)
    assert_eq!(steps[0].inputs, vec![4, 0, 2]);
    // Second step picks remaining smallest 2 (30, 35 => sum 65) leaving 2 runs (40 and 65)
    assert_eq!(steps[1].inputs.len(), 2);
    assert_eq!(final_order.len(), 2);

    let mut ms = MockSamples {
        runs: vec![
            (
                1000,
                vec![
                    SampleHead {
                        term: b"a".to_vec(),
                        physical: 10,
                        logical: 0,
                    },
                    SampleHead {
                        term: b"d".to_vec(),
                        physical: 50,
                        logical: 500,
                    },
                ],
            ),
            (
                1000,
                vec![
                    SampleHead {
                        term: b"b".to_vec(),
                        physical: 20,
                        logical: 0,
                    },
                    SampleHead {
                        term: b"d".to_vec(),
                        physical: 60,
                        logical: 500,
                    },
                ],
            ),
        ],
        pos: vec![0, 0],
        emitted: Vec::new(),
    };
    let res = compute_runs_cuts(&mut ms, 2, 500, 4).unwrap();
    assert_eq!(res.total_samples, 4);
    assert!(!res.cuts.is_empty());
    assert_eq!(ms.emitted.len(), res.cuts.len() + 1);

    let vols = compute_seg_sample_vols(&[100, 350], &[10, 5], 500, 32);
    assert_eq!(vols, vec![250 + 320, 150 + 160]);

    let mut buf = Vec::new();
    let mut prev = 0u64;
    encode_dump_docs(&mut prev, &[10, 15], &[3, 7], &[2, 5], 1, &mut buf);
    assert_eq!(prev, 15);
    assert!(!buf.is_empty());

    buf.clear();
    encode_dump_term(b"hi", 4, true, &mut buf);
    assert_eq!(&buf[1..3], b"hi");

    buf.clear();
    let mut pprev = 0u64;
    encode_dump_postings(
        &mut pprev,
        &[5, 9],
        &[1, 3],
        &[4, 8],
        Some(&[0xaa, 0xbb, 0xcc]),
        &[1, 2],
        &mut buf,
    );
    assert_eq!(pprev, 9);
    assert!(!buf.is_empty());
}

struct MockFbDoc {
    ntok: usize,
    fdl: [usize; 2],
    tfs: Vec<(Vec<u8>, i32)>,
    leaf_tfs: Vec<i32>,
    gate_ok: bool,
}

impl FbDocHost for MockFbDoc {
    fn ntokens(&self) -> usize {
        self.ntok
    }
    fn field_dl(&mut self, field: u8) -> usize {
        self.fdl[(field - 1) as usize]
    }
    fn term_tf(&mut self, term: &[u8]) -> i32 {
        self.tfs
            .iter()
            .find(|(t, _)| t.as_slice() == term)
            .map_or(0, |(_, tf)| *tf)
    }
    fn leaf_tf(&mut self, node_id: usize) -> Result<i32, SiftError> {
        Ok(self.leaf_tfs[node_id])
    }
    fn node_match(&mut self, _gate_id: usize) -> Result<bool, SiftError> {
        Ok(self.gate_ok)
    }
}

#[test]
fn score_fallback_corpus_and_plan_helpers() {
    let mut cl = FbClauseState::new(1.2, 0.75);
    cl.add_node_leaf(0, 0, 1.0);
    cl.add_phrase_terms(
        1,
        &[b"foo", b"bar", b"foo"],
        1,
        2.0,
        true,
        SIFT_MAX_TERM_BYTES,
    );
    assert_eq!(cl.leaves.len(), 3); // 1 node leaf + 2 unique phrase words
    assert_eq!(cl.fmask, 1);

    let mut d1 = MockFbDoc {
        ntok: 10,
        fdl: [4, 0],
        tfs: vec![
            (vec![0x10, b'f', b'o', b'o'], 2),
            (vec![0x10, b'b', b'a', b'r'], 1),
        ],
        leaf_tfs: vec![3],
        gate_ok: true,
    };
    let mut d2 = MockFbDoc {
        ntok: 20,
        fdl: [6, 0],
        tfs: vec![],
        leaf_tfs: vec![0],
        gate_ok: false,
    };
    cl.count_doc(&mut d1).unwrap();
    cl.count_doc(&mut d2).unwrap();
    assert_eq!(cl.ndocs, 2);
    assert_eq!(cl.sum_dl, 30);
    assert_eq!(cl.sum_fdl[0], 10);
    cl.weigh();
    let s1 = cl.score_doc(&mut d1).unwrap();
    let s2 = cl.score_doc(&mut d2).unwrap();
    assert!(s1 > 0.0);
    assert_eq!(s2, 0.0);

    assert_eq!(
        fb_select_key_index(&[(20, false), (15, true), (10, true)]),
        10
    );
    assert_eq!(fb_select_key_index(&[(20, false), (10, false)]), 10);
    let buckets = fb_classify_clauses(
        &[1, 0, 2, 1],
        &[false, false, false, true],
        &[true, false, false, false],
        1,
    );
    assert_eq!(
        buckets,
        vec![
            (1, FbClauseBucket::Secure),
            (0, FbClauseBucket::Cut),
            (3, FbClauseBucket::Skip),
            (2, FbClauseBucket::Cut),
        ]
    );
    let (st, tot) = fb_path_costs(10.0, 100.0, 20.0, 0.0025, 0.01);
    assert!((st - 45.0).abs() < 1e-9);
    assert!((tot - 45.2).abs() < 1e-9);
}

#[test]
fn facet_buf_planner_rules_walk_and_posting_helpers() {
    let k = facet_buf_key(300, 5);
    assert_eq!(facet_buf_key_sb(k), 300 >> 8);
    let mut buf = [0u8; 64];
    assert_eq!(
        facet_buf_encode_rec(10, 1, b"x", 1, &mut buf),
        (facet_buf_key(10, 1), None)
    );
    let (k2, sz) = facet_buf_encode_rec(300, 5, b"cat", 1, &mut buf);
    assert_eq!(sz, Some(11));
    assert_eq!(facet_buf_decode_rec(&buf[..11], 1), None);
    assert_eq!(facet_buf_decode_rec(&buf[..11], 2), Some((k2, &b"cat"[..])));
    assert_eq!(facet_buf_sort_kb(512), 256);
    assert_eq!(facet_buf_sort_kb(64), 64);

    assert!(attr_type_compat(INT4OID, INT8OID));
    assert!(!attr_type_compat(BOOLOID, INT4OID));
    assert!(!attr_type_compat(DATEOID, TIMESTAMPOID));
    assert!(attr_type_compat(TIMESTAMPTZOID, TIMESTAMPTZOID));
    assert!(!attr_type_compat(INT2OID, TEXTOID));
    assert_eq!(attr_saop_op(true, SIFT_AT_EQ), SIFT_AT_IN);
    assert_eq!(attr_saop_op(false, SIFT_AT_NE), SIFT_AT_NOT_IN);
    assert_eq!(attr_saop_op(true, SIFT_AT_LT), -1);
    assert!(attr_semi_worthwhile(100.0, 10, 4096, 8192));
    assert!(!attr_semi_worthwhile(0.0, 10, 4096, 8192));
    assert!(attr_semi_sj_safe(
        4, true, false, false, false, false, false, true, false, true
    ));
    assert!(!attr_semi_sj_safe(
        1, false, false, true, false, false, false, false, false, false
    ));

    assert!(plan_use_limit_params(
        false,
        0,
        SIFT_MODE_RANKED,
        false,
        false
    ));
    assert!(!plan_use_limit_params(
        false,
        10,
        SIFT_MODE_RANKED,
        false,
        false
    ));
    assert!(!plan_use_limit_params(
        false,
        0,
        SIFT_MODE_UNORDERED,
        false,
        false
    ));
    assert_eq!(post_returning_score_idx(b"sift_returning_score_0"), Some(0));
    assert_eq!(
        post_returning_score_idx(b"sift_returning_score_42"),
        Some(42)
    );
    assert_eq!(post_returning_score_idx(b"sift_returning_score_x"), None);

    assert_eq!(tie_limit_rows(10, 5, 100), Some(15));
    assert_eq!(tie_limit_rows(i64::MAX, 1, 100), None);
    assert_eq!(tie_hybrid_k(0, true, 5, 20), Some(20));
    assert_eq!(tie_hybrid_k(SIFT_HYB_BM25_TO_COL, true, 5, 20), None);
    assert!(tie_ranked_scan_ok(SIFT_MODE_RANKED, 10, 0, false, false));
    assert_eq!(planner_late_quals_k(20, 10, 100.0), Some(20));
    assert_eq!(planner_late_quals_k(20, 10, 80.0), None);
    assert_eq!(planner_match_groups(&[2, 1, 2], &[1, 2]), Some(vec![0, 1]));
    assert_eq!(planner_match_groups(&[2], &[1]), None);

    assert_eq!(cscan_limit_hint(&[Some(10), Some(5)], 100), 15);
    assert_eq!(cscan_limit_hint(&[Some(10), None], 100), 0);
    assert_eq!(cscan_limit_hint(&[Some(90), Some(50)], 100), 100);
    assert_eq!(cscan_attr_array_action(SIFT_AT_NOT_IN, false, 3, true), 2);
    assert_eq!(cscan_attr_array_action(SIFT_AT_IN, false, 0, false), 2);
    assert_eq!(cscan_attr_array_action(SIFT_AT_NOT_IN, false, 0, false), 1);
    assert_eq!(
        cscan_start_plan(SIFT_MODE_RANKED, 0, true, 10, false, false, 5, 100),
        (true, 6)
    );
    assert!(cscan_in_gate(10.0, 100.0, 50.0));
    assert_eq!(cscan_heap_superblocks(257), 2);

    let mut tot = CScanTotals::default();
    cscan_accum_totals(
        &mut tot, true, 1, 2, 3, 4, 5, 6, true, 7, 8, true, 9, 10, 11,
    );
    assert_eq!((tot.searches, tot.heap_pages, tot.filter_lossy), (1, 8, 11));
    assert_eq!(step_stamp_failure_meta(0x1000 | 3, 9), (0x1000 | 4, 10));
    assert_eq!(
        step_stamp_failure_meta(0xff, u32::MAX - 1),
        (0xff, u32::MAX - 1)
    );

    // Walk verify extensions
    assert!(verify_live_legacy(1, 1, 3, 1, 0, &[0], &[0b0000_0111], false).is_ok());
    assert_eq!(
        verify_live_legacy(1, 1, 3, 1, 0, &[0], &[0b0000_1111], false),
        Err((2, 0))
    );
    assert!(verify_pos_record_meta(true, 2, 10, 2, 9, false));
    assert!(!verify_pos_record_meta(true, 2, 10, 2, 10, false));
    let mut blks = [255u8; SIFT_BLKS_PER_SB];
    assert!(
        verify_group_bounds(
            1.2,
            0.75,
            10.0,
            &[1 << 16 | 1],
            &[1],
            &[10],
            255,
            255,
            &blks
        )
        .is_ok()
    );
    blks[0] = 0;
    assert!(
        verify_group_bounds(
            1.2,
            0.75,
            10.0,
            &[1 << 16 | 1],
            &[1],
            &[10],
            255,
            255,
            &blks
        )
        .is_err()
    );
    let mut ps = CPartStats {
        dict_terms: 10,
        ..CPartStats::default()
    };
    walk_finalize_parts(&mut ps, 100, 500, 300, 200, 1000, 50, 2, 100);
    assert_eq!(
        (ps.docmap_attr, ps.docmap_dir, ps.dictidx, ps.dict_blocks),
        (100, 300, 166, 990)
    );

    // Posting helpers
    assert_eq!(post_blob_len(0x08, 100, 30), Some(70));
    assert_eq!(post_blob_len(0x08, 20, 30), None);
    assert!(post_stream_preferred(0, 100, 10_000, 8192, false));
    assert!(!post_stream_preferred(0x02, 2, 10_000, 8192, false));
    assert_eq!(post_cursor_buf_size(0x02, 2), 2 * 64 + 64);
    assert!(post_validate_inline(
        0x02,
        2,
        &[(1 << 16) | 1, (1 << 16) | 2]
    ));
    assert!(!post_validate_inline(0x02, 1, &[1 << 16]));
    let gs = [
        CGroupScore {
            flags: 0x02,
            ..Default::default()
        },
        CGroupScore::default(),
    ];
    assert_eq!(post_count_blkbound_rows(&gs), 1);
    assert!(post_bmw128_ub_params(0, 200, 200, 2, 1.2, 0.75, 10.0).is_some());
    assert_eq!(post_bounds_span_plan(true, 2000, 10, 50), (1, 41));
    assert_eq!(post_bounds_span_plan(true, 2000, 50, 10), (-1, 0));
}
