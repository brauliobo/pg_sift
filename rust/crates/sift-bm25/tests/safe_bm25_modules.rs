use sift_bm25::bitmap::{
    BlobKind, ContainerType, EncodeOpts, check_blob_cstr, chunk_check_cstr,
    chunk_decode_array_into, chunk_encode_with_scan, decode_keylist_cstr, encode_blob, sift_tid,
};
use sift_bm25::dict::block::{
    dict_prefix_successor_into, dict_root_range, dict_wildcard_prefix_into, validate_dict_geometry,
};
use sift_bm25::estimate_cache::{EstimateCache, EstimateVal};
use sift_bm25::merge_policy::{
    MergePlanSeg, RunLimits, RunMetric, build_block_runs, build_count_groups, build_group_end,
    build_group_runs, build_relax_df_limit, merge_irreducible_count, merge_reducible_counts,
    merge_same_tier, merge_tier, merge_window_fit, pick_merge_plan,
};
use sift_bm25::planner_math::{
    SIFT_AT_EQ, SIFT_AT_GE, SIFT_AT_GT, SIFT_AT_LE, SIFT_AT_LT, attr_commute_op,
    attr_op_from_btree_strat, compute_bm25_index_work,
};
use sift_bm25::posting::phrase::{
    keyspool_decode_one, keyspool_encode_into, phrase_match_n, phrase_match2, pos_decode_into,
    pos_next_record,
};
use sift_bm25::rank::{Bm25Params, bound_u8, tf_encode_slice, topk_push_by, topk_sort_by};
use sift_bm25::wbuf_codec::{
    WbufTermSize, wbuf_bloom_add, wbuf_bloom_has, wbuf_fit_piece, wbuf_terms_pos_inlineable,
};

#[test]
fn bitmap_ffi_wrap_and_keylist_roundtrip() {
    let tids = [
        sift_tid(0, 1),
        sift_tid(0, 5),
        sift_tid(12, 3),
        sift_tid(300, 9),
    ];
    let list_blob = encode_blob(
        &tids,
        None,
        None,
        &EncodeOpts {
            kind: Some(BlobKind::List),
            ..EncodeOpts::default()
        },
    );
    assert!(check_blob_cstr(&list_blob).is_none());
    assert_eq!(decode_keylist_cstr(&list_blob).unwrap(), tids);
    assert!(check_blob_cstr(&list_blob[..2]).is_some());

    let pm = [1u64 | (1u64 << 3), 0, 0, 0];
    let mut om = [0u64; 16];
    om[0] = 0b1011;
    om[8] = 0b100;
    let sz = chunk_encode_with_scan(&pm, &om, 4, 4, ContainerType::Array, None);
    let mut buf = vec![0u8; sz];
    assert_eq!(
        chunk_encode_with_scan(&pm, &om, 4, 4, ContainerType::Array, Some(&mut buf)),
        sz
    );
    assert!(chunk_check_cstr(&buf).is_none());
    let mut pages = [0u64; 4];
    let mut grp_buf = vec![0u8; 64];
    chunk_decode_array_into(&buf[4..], 4, 1, &mut pages, &mut grp_buf).unwrap();
    assert_eq!(pages, pm);
    assert_eq!(grp_buf[0], 0b1011);
    assert_eq!(grp_buf[1], 0b100);
}

#[test]
fn dict_block_helpers_geometry_root_successor_wildcard() {
    assert_eq!(
        validate_dict_geometry(100, 500, 600, 16 * 3, 648, 1, 80, false).unwrap(),
        3
    );
    assert!(validate_dict_geometry(100, 500, 601, 16 * 3, 649, 1, 80, false).is_err());

    let roots = [10u64, 20, 20, 20, 50];
    assert_eq!(dict_root_range(&roots, 20), (0, 4));
    assert_eq!(dict_root_range(&roots, 25), (3, 4));
    assert_eq!(dict_root_range(&roots, 5), (0, 0));

    let mut out = [0u8; 16];
    assert_eq!(dict_prefix_successor_into(b"ab\xff", &mut out), Some(2));
    assert_eq!(&out[..2], b"ac");
    assert_eq!(dict_prefix_successor_into(b"\xff\xff", &mut out), None);

    let wlen = dict_wildcard_prefix_into(br"foo\*bar*baz", &mut out);
    assert_eq!(&out[..wlen], b"foo*bar");
}

#[test]
fn merge_policy_and_build_run_planning() {
    assert_eq!(merge_tier(100, 100, 4), 0);
    assert_eq!(merge_tier(400, 100, 4), 1);
    assert_eq!(merge_tier(1600, 100, 4), 2);
    assert!(merge_same_tier(&[100, 200, 399], 100, 4));
    assert!(!merge_same_tier(&[100, 400], 100, 4));

    let mut sizes = [50u64, 60, 120, 500];
    assert_eq!(merge_irreducible_count(&mut sizes, 200), 1);
    assert_eq!(merge_reducible_counts(&[50, 60, 120, 500], 200), (3, 1));
    assert_eq!(merge_window_fit(&[50, 60, 120, 500], 0, 4, 200), 2);

    let segs = vec![
        MergePlanSeg {
            bytes: 100,
            ndocs: 10,
            dirty: false,
        };
        4
    ];
    assert_eq!(
        pick_merge_plan(&segs, 4, 4, 100, 4, 1000, 1000, false, false),
        (0, 4)
    );

    let runs = [
        RunMetric {
            ndocs: 10,
            maxdf: 5,
            maxblob: 50,
            dict: 20,
            level: 1,
        },
        RunMetric {
            ndocs: 10,
            maxdf: 5,
            maxblob: 50,
            dict: 20,
            level: 0,
        },
        RunMetric {
            ndocs: 10,
            maxdf: 5,
            maxblob: 50,
            dict: 20,
            level: 0,
        },
    ];
    assert_eq!(build_block_runs(&runs, i32::MAX), 2);
    let lim = RunLimits {
        docs: 100,
        df: 10,
        blob: 1000,
        dict: 1000,
    };
    assert_eq!(build_group_runs(&runs, 0, 4, lim), 2);
    assert_eq!(build_group_end(&runs, 0, lim), 2);
    assert_eq!(build_count_groups(&runs, lim), 2);
    let relaxed = build_relax_df_limit(&runs, lim, 1, 2).unwrap();
    assert_eq!(relaxed.df, 20);
}

#[test]
fn pos_phrase_rank_and_keyspool() {
    // Multi-pos record: first pos = 3 (v0 = (3<<1)|1 = 7), count = 3 (v1 = 1), gaps = 1 (+1->5), 3 (+1->9)
    let rec = [7u8, 1, 1, 3];
    let (used, cnt, last) = pos_next_record(&rec).unwrap();
    assert_eq!((used, cnt, last), (4, 3, 9));
    let mut decoded = [0u32; 3];
    pos_decode_into(&rec, &mut decoded);
    assert_eq!(decoded, [3, 5, 9]);

    let keys = [sift_tid(0, 1), sift_tid(0, 7), sift_tid(2, 3)];
    let mut kbuf = [0u8; 64];
    let (mut enc_last, mut maxoff) = (0u64, 0u32);
    let klen = keyspool_encode_into(&keys, &mut enc_last, &mut maxoff, &mut kbuf);
    assert_eq!(maxoff, 7);
    let (mut at, mut dec_last) = (0usize, 0u64);
    for &expect in &keys {
        assert_eq!(
            keyspool_decode_one(&kbuf[..klen], &mut at, &mut dec_last),
            Some(expect)
        );
    }

    assert!(phrase_match2(&[2, 10, 20], 0, &[5, 11, 25], 1));
    assert!(!phrase_match2(&[2, 10], 0, &[4, 15], 1));
    let mut starts = [0u32; 4];
    assert!(phrase_match_n(
        &[&[1, 10], &[2, 11], &[3, 12]],
        &[0, 1, 2],
        &mut starts
    ));

    let params = Bm25Params::new(1.2, 0.75, 100.0);
    assert!(bound_u8(&params, 5, 50) > bound_u8(&params, 1, 200));

    let tf = [1u8, 1, 3, 20, 1];
    let (mut l1, mut nib, mut esc) = ([0u8; 2], [0u8; 4], [0u8; 4]);
    let (mut rank, mut nib_pos, mut esc_pos) = (0u32, 0u32, 0u32);
    tf_encode_slice(
        &mut l1,
        &mut nib,
        &mut esc,
        &mut rank,
        &mut nib_pos,
        &mut esc_pos,
        &tf,
    );
    assert_eq!((rank, nib_pos, esc_pos), (5, 2, 1));
    assert_eq!(esc[0], 3);

    let mut hits = [(0u64, 0.0f32); 3];
    let mut n = 0usize;
    let better = |a: &(u64, f32), b: &(u64, f32)| a.1 > b.1 || (a.1 == b.1 && a.0 < b.0);
    for &(k, s) in &[(1, 1.0), (2, 3.0), (3, 2.0), (4, 5.0)] {
        topk_push_by(&mut hits, &mut n, 3, (k, s), better);
    }
    topk_sort_by(&mut hits[..n], better);
    assert_eq!(hits, [(4, 5.0), (2, 3.0), (3, 2.0)]);
}

#[test]
fn estimate_cache_wbuf_and_planner_math() {
    let mut cache = EstimateCache::new();
    let est1 = EstimateVal {
        docs: 10.0,
        postings: 25.0,
        terms: 2.0,
        range_terms: 0.0,
        ndocs: 100.0,
    };
    let est2 = EstimateVal { docs: 40.0, ..est1 };
    assert!(cache.store(b"locA:q1", est1, 1024, 1, false));
    assert!(cache.store(b"locB:q2", est2, 1024, 2, false));
    assert_eq!(cache.oldest_tick(), 1);
    assert_eq!(cache.find(b"locA:q1", 10), Some(est1));
    assert_eq!(cache.oldest_tick(), 2);
    assert!(cache.evict_one());
    assert_eq!(cache.find(b"locB:q2", 11), None);
    assert_eq!(cache.drop_prefix(b"locA"), 1);
    assert!(cache.is_empty());

    let mut bloom = [0u64; 4];
    wbuf_bloom_add(&mut bloom, 0x1234_5678);
    assert!(wbuf_bloom_has(&bloom, 0x1234_5678));
    let terms = [
        WbufTermSize {
            term_len: 5,
            pos_len: 2,
            has_pos_ptr: true,
        },
        WbufTermSize {
            term_len: 6,
            pos_len: 1,
            has_pos_ptr: true,
        },
    ];
    assert!(wbuf_terms_pos_inlineable(&terms, 0, 4096));
    let fit = wbuf_fit_piece(256, &terms, 0, true);
    assert_eq!(fit.count, 2);
    assert_eq!(fit.term_bytes, 11);
    assert_eq!(fit.pos_bytes, 3);
    assert!(!fit.has_empty);

    let work = compute_bm25_index_work(5.0, 2.0, 1000.0, 4.0, 1.0, 0.0025, 8192.0);
    assert!(work.dict_cost > 0.0 && work.total_cost >= work.dict_cost);
    assert_eq!(attr_commute_op(SIFT_AT_LT), SIFT_AT_GT);
    assert_eq!(attr_commute_op(SIFT_AT_LE), SIFT_AT_GE);
    assert_eq!(attr_op_from_btree_strat(3), SIFT_AT_EQ);
}

#[test]
fn inv_buf_postw_tf_ops_walk_doc_sort_and_facet_logic() {
    use sift_bm25::bitmap::ContainerType;
    use sift_bm25::doc_sort::{
        DocOccurrence, accum_doc_field_dl, coalesce_occurrence, decode_event, encode_event,
        fill_step_varints,
    };
    use sift_bm25::facet_logic::{
        FacetQSb, add_page_plan, count_rows_total, forward_dict_threshold, grp_has_key,
        prepare_trim_keep, qsb_lower_bound,
    };
    use sift_bm25::inv_buf::{
        INV_OK, INV_POOL_BLOCK, InvExecState, InvPlanState, InvTerm, InvTermCursor, InvTermInput,
        SortTerm, add_doc_exec, encode_spill_docs_chunk, encode_spill_term_chunk, plan_add_doc,
        read_term_chunk, resolve_terms, sort_terms,
    };
    use sift_bm25::planner_math::{
        PushdownSpan, btree_descent_cost, filter_estimate_finish, saop_descents, semi_set_insert,
        semi_set_sort, span_correlate, span_intersect, span_union,
    };
    use sift_bm25::posting::phrase::{pos_block_span, pos_find_record};
    use sift_bm25::posting::postw_logic::{
        CBmw128, CGroupScore, add_prep, bmw_add_batch, encode_blob_into, plan_encode,
    };
    use sift_bm25::posting::tf_ops::{
        CGroupBounds, escapes_from, expand_bounds, fill_uniform_bounds, l1_count, post_check_mem,
        stream_finish_layout,
    };
    use sift_bm25::walk_verify::{
        BoundHeap, CLive2BoundEntry, apply_live2_bounds, df_class, grp_block_mask,
        verify_live2_bounds, walk_check_dl_row, walk_check_tids, walk_term_prefix,
    };

    // inv_buf roundtrip: resolve -> plan -> add_doc -> sort -> read_term_chunk -> spill
    let mut docs = vec![0u64; 16];
    let mut ndocs = 0u32;
    let mut sum_dl = 0u64;
    let mut pos_bytes = 0u64;
    let mut inv_terms = vec![InvTerm::default(); 16];
    let mut nterms = 0u32;
    let mut slots = vec![0u64; 32];
    let mask = 31u32;
    let mut tbytes = vec![0u8; 256];
    let mut tlen = 0usize;
    let mut blk0 = vec![0u8; INV_POOL_BLOCK];
    let mut used_blocks = 0u64;
    let mut pool_next = 0u64;
    let mut term_full = false;

    let mut inp = [
        InvTermInput {
            term: b"beta",
            hash: 11,
            tf: 2,
            pos: None,
            r#ref: 0,
        },
        InvTermInput {
            term: b"alpha",
            hash: 22,
            tf: 1,
            pos: None,
            r#ref: 0,
        },
    ];
    assert_eq!(
        resolve_terms(&slots, mask, &inv_terms[..0], &[], &mut inp),
        2
    );
    let ps = InvPlanState {
        key: (1u64 << 16) | 1,
        last_doc_key: 0,
        dl: 3,
        ndocs,
        maxdocs: 16,
        nterms,
        maxterms: 16,
        mask,
        tlen,
        tcap: 256,
        nblocks: 0,
        maxblocks: 1,
        pool_next: 0,
        pool_max: 64,
        positions: false,
    };
    let plan = plan_add_doc(&ps, &inv_terms[..0], &inp);
    assert_eq!(plan.status, INV_OK);
    assert_eq!(plan.need_nblocks, 1);
    {
        let mut blks: [&mut [u8]; 1] = [&mut blk0];
        let mut st = InvExecState {
            docs: &mut docs,
            ndocs: &mut ndocs,
            sum_dl: &mut sum_dl,
            pos_bytes: &mut pos_bytes,
            terms: &mut inv_terms,
            nterms: &mut nterms,
            slots: &mut slots,
            mask,
            tbytes: &mut tbytes,
            tlen: &mut tlen,
            blocks: &mut blks,
            used_blocks: &mut used_blocks,
            pool_next: &mut pool_next,
            term_full: &mut term_full,
            maxdf_full: 1000,
            positions: false,
        };
        assert_eq!(add_doc_exec(&mut st, ps.key, 3, false, &mut inp), INV_OK);
    }
    assert_eq!((ndocs, nterms, sum_dl, used_blocks), (1, 2, 3, 1));
    let mut sorted = [SortTerm::default(); 2];
    sort_terms(&inv_terms[..2], &tbytes[..tlen], &mut sorted);
    assert_eq!(sorted[0].idx, 1); // "alpha" < "beta"
    let mut cur = InvTermCursor::new(&inv_terms[0]);
    let (mut ks, mut tfs, mut dls, mut pls) = ([0u64; 4], [0u8; 4], [0u16; 4], [0u32; 4]);
    let mut ptmp = Vec::new();
    let blks_ro: [&[u8]; 1] = [&blk0];
    let n = read_term_chunk(
        &blks_ro,
        &docs[..1],
        &[],
        0,
        b'b',
        &mut cur,
        &mut ks,
        &mut tfs,
        &mut dls,
        &mut ptmp,
        &mut pls,
    );
    assert_eq!((n, ks[0], tfs[0], dls[0]), (1, ps.key, 2, 3));
    let mut spill_buf = Vec::new();
    let mut prev_k = 0u64;
    let mut sfdl = [0u64; 0];
    assert_eq!(
        encode_spill_docs_chunk(
            &docs[..1],
            0,
            64,
            &mut prev_k,
            false,
            0,
            0,
            &[],
            &[],
            &[],
            &mut sfdl,
            &mut spill_buf
        ),
        1
    );
    assert!(!spill_buf.is_empty());
    let mut cur2 = InvTermCursor::new(&inv_terms[0]);
    let mut prev_k2 = 0u64;
    let (sn, pb) = encode_spill_term_chunk(
        &blks_ro,
        &docs[..1],
        &[],
        0,
        b'b',
        &mut cur2,
        &mut prev_k2,
        64,
        &mut spill_buf,
    );
    assert_eq!((sn, pb), (1, 0));

    // postw_logic + tf_ops roundtrip
    let pkeys = [(1u64 << 16) | 1, (1u64 << 16) | 2, (2u64 << 16) | 1];
    let ptf = [1u8, 3, 20];
    let pdl = [10u16, 20, 30];
    let mut pbounds = [0u8; 3];
    let mut open_start = 0u32;
    assert_eq!(
        add_prep(
            0,
            0,
            &pkeys,
            &ptf,
            &pdl,
            false,
            false,
            1.2,
            0.75,
            20.0,
            &mut pbounds,
            &mut open_start
        ),
        0
    );
    let mut bmw_cur = CBmw128::default();
    let mut bmw_in = 0u32;
    let mut bmw_out = Vec::new();
    bmw_add_batch(&ptf, &pdl, false, &mut bmw_cur, &mut bmw_in, &mut bmw_out);
    assert_eq!((bmw_in, bmw_cur.max_tf, bmw_cur.min_dl), (3, 20, 10));
    let eplan = plan_encode(
        &pkeys,
        &ptf,
        2,
        1,
        8192,
        ContainerType::Auto,
        true,
        true,
        false,
        false,
        0,
    );
    let mut blob = vec![0u8; eplan.total as usize];
    assert!(encode_blob_into(
        &eplan,
        &pkeys,
        &ptf,
        &pbounds,
        2,
        ContainerType::Auto,
        true,
        true,
        &[],
        bmw_cur,
        bmw_in,
        false,
        &[],
        &[],
        &mut blob
    ));
    let l1_off = ((eplan.clen + 3) & !3) as usize;
    let nib_off = l1_off + 1;
    let esc_off = nib_off + 1;
    assert!(post_check_mem(
        3,
        eplan.flags,
        2,
        eplan.clen,
        &[],
        &[],
        Some(&blob),
        0,
        None,
        &[],
        &[],
        &[],
        &[],
        Some(l1_off),
        Some(nib_off),
        Some(esc_off)
    ));
    // Regression: ALL_TF1 term where nib/esc pointers sit past blob end must not panic.
    let tf1_blob = vec![0u8; 8];
    assert!(post_check_mem(
        3,
        0x04,
        0,
        8,
        &[],
        &[],
        Some(&tf1_blob),
        0,
        None,
        &[],
        &[],
        &[],
        &[],
        Some(8),
        Some(9),
        Some(9)
    ));
    assert_eq!(l1_count(&[0b0000_0110], 0, 3), 2);
    assert_eq!(escapes_from(&[0xf1], 0, 2), 1);
    let mut ub = [CGroupBounds::default(); 2];
    fill_uniform_bounds(&mut ub, None, 10, 99);
    assert_eq!((ub[0].gid, ub[1].gid, ub[1].bound), (10, 11, 99));
    let mut eb = [CGroupBounds::default(); 1];
    expand_bounds(
        &[5 << 8],
        &[CGroupScore {
            bound: 77,
            flags: 0,
            blk_mask: 0x0003,
            ..CGroupScore::default()
        }],
        &[],
        &mut eb,
    );
    assert_eq!(
        (eb[0].gid, eb[0].blk_bound[0], eb[0].blk_bound[2]),
        (5, 77, 0)
    );
    assert!(stream_finish_layout(0x04, 10, 0, 0, 100, 100).is_some());

    // walk_verify
    let mut heap = BoundHeap::new(2);
    heap.push(
        CLive2BoundEntry {
            post_off: 20,
            sb: 2,
            pad: 0,
            blk: [5; 16],
        },
        10,
    );
    heap.push(
        CLive2BoundEntry {
            post_off: 10,
            sb: 1,
            pad: 0,
            blk: [3; 16],
        },
        50,
    );
    heap.push(
        CLive2BoundEntry {
            post_off: 30,
            sb: 3,
            pad: 0,
            blk: [7; 16],
        },
        30,
    );
    let drained = heap.drain_sorted();
    assert_eq!(drained.len(), 2);
    assert_eq!((drained[0].post_off, drained[1].post_off), (10, 30));
    assert_eq!(verify_live2_bounds(&drained, 0, 10), (-1, 0));
    let mut out_blk = [0u8; 16];
    assert!(apply_live2_bounds(&drained, 10, 1, &[10; 16], &mut out_blk));
    assert_eq!(out_blk[0], 3);
    assert_eq!(df_class(100), 3);
    let (mut wd_n, mut wd_s) = (0u64, 0u64);
    assert!(
        walk_check_dl_row(
            &[0b101, 0, 0, 0, 0, 0, 0, 0],
            &[4, 0, 6],
            true,
            &mut wd_n,
            &mut wd_s
        )
        .is_ok()
    );
    assert_eq!((wd_n, wd_s), (2, 10));
    assert_eq!(walk_term_prefix(Some(b"abc"), b"abd", true, false), Some(2));
    assert!(walk_check_tids(&[(1u64 << 16) | 1, (1u64 << 16) | 2], 0, 0, 0).is_ok());
    // Regression: grp_block_mask must copy sub-8-byte widths (w = 1, 2, 4).
    let mut tm = [[0u64; 8]; 16];
    assert!(grp_block_mask(&[1, 0, 0, 0], &[0x35, 0x02], 2, 0, &mut tm));
    assert_eq!(tm[0][0], 0x0235);

    // doc_sort + facet_logic + pushdown + semi_set + pos helpers
    let mut slot = DocOccurrence::default();
    let mut evicted = DocOccurrence::default();
    assert!(!coalesce_occurrence(
        &mut slot,
        b"a\x00b",
        5,
        true,
        &mut evicted
    ));
    assert!(!coalesce_occurrence(
        &mut slot,
        b"a\x00b",
        8,
        true,
        &mut evicted
    ));
    assert_eq!((slot.count, slot.step), (2, 3));
    let mut enc_buf = [0u8; 64];
    let elen = encode_event(&slot, &mut enc_buf);
    let mut dec = DocOccurrence::default();
    assert!(decode_event(&enc_buf[..elen], &mut dec));
    assert_eq!((dec.len, dec.pos, dec.count, dec.step), (3, 5, 2, 3));
    assert_eq!(&dec.term[..3], b"a\x00b");
    let mut vbuf = [0u8; 32];
    assert_eq!(fill_step_varints(3, 4, &mut vbuf), (1, 4));
    let mut fdl = [0u16; 2];
    accum_doc_field_dl(b"\x10hello", 5, 2, 255, 65535, &mut fdl);
    assert_eq!(fdl, [5, 0]);

    let rows = [[0b111u64, 0, 0, 0, 0, 0, 0, 0]];
    assert_eq!(count_rows_total(&rows), 3);
    assert!(grp_has_key(&[1, 0, 0, 0], &rows, 2));
    let qsbs = [
        FacetQSb {
            sb: 2,
            row: 0,
            pages: [1, 0, 0, 0],
        },
        FacetQSb {
            sb: 5,
            row: 1,
            pages: [1, 0, 0, 0],
        },
    ];
    assert_eq!(qsb_lower_bound(&qsbs, 0, 3), 1);
    assert!(add_page_plan(1, 0, 0, 0, 0, 0, 0, 100, 4096, 48, 48, 64).0);
    assert_eq!(prepare_trim_keep(0, 10, 16, 16, 4096, 48, 48, 64, 8), 0);
    assert!(forward_dict_threshold(false, 1, 0, 0, 0, 100, 10) >= 1);

    let sp = span_correlate(
        span_intersect(
            PushdownSpan { lo: 0.2, hi: 0.8 },
            span_union(
                PushdownSpan { lo: 0.1, hi: 0.5 },
                PushdownSpan { lo: 0.4, hi: 0.6 },
            ),
        ),
        -0.5,
    );
    assert!(sp.lo >= 0.0 && sp.hi <= 1.0);
    assert!(btree_descent_cost(1000.0, 2, 0.0025) > 0.0);
    assert!(saop_descents(100.0, 0.5, 10.0) >= 1.0);
    let (sel, cost, _, _) =
        filter_estimate_finish(100.0, 1000.0, 100.0, 20.0, 5.0, 0.8, 1000.0, 0.01, sp, 0.1);
    assert!(sel > 0.0 && cost > 5.0);
    let mut sset = [0i64; 8];
    let mut sslots = [0u32; 16];
    let mut snset = 0usize;
    assert_eq!(
        semi_set_insert(&mut sset, &mut snset, 8, &mut sslots, 15, 42),
        0
    );
    assert_eq!(
        semi_set_insert(&mut sset, &mut snset, 8, &mut sslots, 15, 7),
        0
    );
    assert_eq!(
        semi_set_insert(&mut sset, &mut snset, 8, &mut sslots, 15, 42),
        0
    );
    semi_set_sort(&mut sset[..snset]);
    assert_eq!(&sset[..snset], &[7, 42]);

    assert_eq!(pos_block_span(10, 30, true, 100, 50, 0), Some((10, 20, 32)));
    assert_eq!(pos_find_record(&[4u8, 10u8], 1), Some((1, 1, 1)));
}
