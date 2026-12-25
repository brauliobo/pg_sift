#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use sift_granule::{ColKind, CompressTier};
use sift_host::MemHost;

use sift_f2_l0::{
    BulkStageBuilder, Cell, ClusterGate, ConflictSource, DelVec, DvMark, GranuleBuf, KeyBound,
    LoserTree, MvccSnapshot, P1WorkerSummary, PartPin, PartSpec, PendDelIndex, PinCache, RowBuf,
    RowBufCursor, SIFT_F2_POINT_READS, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, SIFT_UNIQ_FILTER_MAGIC,
    SbbfUniqPrefilter, StaticXidOracle, UniqChecker, UniqFilter, UniqKey, UniqPartProbe,
    UniqShmRegistry, UniqSlabProbe, UniqVerdict, build_slab_uniq_filter, cluster_rows,
    cluster_rows_gated, hilbert2d, merge_p1_summaries, morton2d, morton3d, pack_tid,
    validate_emitted_part,
};

#[test]
fn rowbuf_sort_cluster_and_gbuf_lazy_point_promotion() {
    let mut spec = PartSpec::simple(
        vec![ColKind::Int, ColKind::Str, ColKind::F8, ColKind::Int],
        vec![0],
    );
    spec.sort_flags[0] = (SIFT_KEY_DESC | SIFT_KEY_NULLS_FIRST) as u8;

    let mut rb = RowBuf::new(&spec);
    let rows = [
        (
            pack_tid(1, 1),
            Cell::int(10),
            Cell::str_val("b"),
            Cell::f8(1.0),
            Cell::int(2),
        ),
        (
            pack_tid(1, 2),
            Cell::null(),
            Cell::str_val("n"),
            Cell::f8(f64::NAN),
            Cell::int(1),
        ),
        (
            pack_tid(1, 3),
            Cell::int(30),
            Cell::str_val("a"),
            Cell::f8(2.5),
            Cell::int(1),
        ),
        (
            pack_tid(1, 4),
            Cell::int(10),
            Cell::str_val("a"),
            Cell::f8(0.5),
            Cell::int(1),
        ),
    ];
    for (tid, c0, c1, c2, c3) in rows {
        let cells = [c0, c1, c2, c3];
        rb.add_row(tid, 10, 0, 0, spec.row_key(&cells, tid), &cells, None)
            .unwrap();
    }
    assert!(rb.sort(&spec));
    // NULLS FIRST -> row with NULL comes first, then DESC: 30, 10 (tid 1,1), 10 (tid 1,4).
    assert!(rb.cell(0, 0).isnull);
    assert_eq!(rb.cell(0, 1).i, 30);
    assert_eq!(rb.cell(0, 2).i, 10);
    assert_eq!(rb.tid[2], pack_tid(1, 1));
    assert_eq!(rb.tid[3], pack_tid(1, 4));
    // Verify KeyBound byte-order matches sort order.
    for r in 1..rb.len() {
        assert!(rb.keys[r - 1] <= rb.keys[r]);
    }

    // Clustering on tie runs improves grouping.
    let unkeyed = PartSpec::simple(vec![ColKind::Int, ColKind::Int, ColKind::Str], vec![]);
    let mut crb = RowBuf::new(&unkeyed);
    for i in 0..64i64 {
        let tid = pack_tid(2, (i + 1) as u16);
        let cat = i % 4;
        let sub = (i / 4) % 2;
        crb.add_row(
            tid,
            10,
            0,
            0,
            KeyBound::ZERO,
            &[Cell::int(cat), Cell::int(sub), Cell::str_val("x")],
            None,
        )
        .unwrap();
    }
    assert!(cluster_rows(&mut crb, &unkeyed, CompressTier::WarmL1));
    let mut gate = ClusterGate::default();
    let _ = cluster_rows_gated(&mut crb, &unkeyed, CompressTier::ColdL2, &mut gate);
    assert_eq!(gate.probes, 1);

    // Space-filling helpers sanity.
    assert_eq!(morton2d(1, 0), 1);
    assert_eq!(morton2d(0, 1), 2);
    assert_eq!(morton3d(1, 1, 1), 7);
    assert_ne!(hilbert2d(0, 0, 4), hilbert2d(3, 2, 4));

    // GBuf + PinCache + lazy point-read promotion after SIFT_F2_POINT_READS (64).
    let host = MemHost::new();
    let (raw_gran, gdesc) = crb
        .encode_granule_slice(&unkeyed, 0, crb.len(), CompressTier::WarmL1, &host)
        .expect("encode granule");

    let mut pin = PartPin::new(1, 99, vec![gdesc]);
    pin.set_dv_coverage(50, 1, 128, vec![0b10]); // granule 0 clean, granule 1 dirty
    assert!(!pin.granule_may_be_dirty(0));
    assert!(pin.granule_may_be_dirty(1));

    let mut cache = PinCache::new(2);
    let arc_pin = cache.insert(Arc::new(pin));
    assert!(cache.get(1, 99).is_some());
    cache.insert(Arc::new(PartPin::new(2, 1, vec![])));
    cache.insert(Arc::new(PartPin::new(3, 1, vec![])));
    assert_eq!(cache.len(), 2);

    let mut gb = GranuleBuf::open_lazy(Some(arc_pin), 0, raw_gran, unkeyed.kinds.clone(), &host)
        .expect("open lazy gbuf");
    let target_tid = crb.tid[17];
    assert_eq!(gb.row_of(target_tid), Some(17));

    // First 64 point reads stay lazy; 65th promotes column 0 to full decoded cache!
    for i in 0..SIFT_F2_POINT_READS {
        let (cell, promoted) = gb.cell(0, i % 64, &host).unwrap();
        assert!(!promoted);
        assert_eq!(cell.i, crb.cell(0, (i as usize) % 64).i);
    }
    let (cell, promoted) = gb.cell(0, 5, &host).unwrap();
    assert!(promoted);
    assert_eq!(cell.i, crb.cell(0, 5).i);
    assert!(gb.approx_bytes() > 0);
}

#[test]
fn loser_tree_p1_summary_and_bulk_stage_builder() {
    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str, ColKind::F8], vec![0]);

    // 1. K-way LoserTree merge across 11 sorted runs.
    let mut runs = Vec::new();
    let mut expected = Vec::new();
    for run in 0..11i64 {
        let mut rb = RowBuf::new(&spec);
        for j in 0..25i64 {
            let k = j * 11 + run;
            let tid = pack_tid(10 + run as u32, (j + 1) as u16);
            let cells = [
                Cell::int(k),
                Cell::str_val(&format!("cat-{}", k % 5)),
                Cell::f8(k as f64),
            ];
            rb.add_row(tid, 10, 0, 0, spec.row_key(&cells, tid), &cells, None)
                .unwrap();
            expected.push(k);
        }
        runs.push(rb);
    }
    expected.sort_unstable();

    let cursors: Vec<RowBufCursor<'_>> = runs.iter().map(|r| RowBufCursor::new(r, &spec)).collect();
    let mut lt = LoserTree::new(cursors);
    let mut merged = Vec::new();
    let mut exhausted_count = 0usize;
    while let Some((idx, cur)) = lt.winner() {
        merged.push(runs[idx].cell(0, cur.pos).i);
        if lt.advance().is_some() {
            exhausted_count += 1;
        }
    }
    assert_eq!(merged, expected);
    assert_eq!(exhausted_count, 11);

    // 2. P1WorkerSummary observe + wire round-trip + multi-worker merge.
    let mut w0 = P1WorkerSummary::new(&spec, 1);
    let mut w1 = P1WorkerSummary::new(&spec, 2);
    w0.observe_rowbuf(&runs[0]);
    w1.observe_rowbuf(&runs[1]);
    let w0_round = P1WorkerSummary::deserialize(&w0.serialize()).expect("p1 deserialize");
    assert_eq!(w0_round.total_rows, 25);
    let shared = merge_p1_summaries(&spec, &[w0_round, w1]);
    assert_eq!(shared.total_rows, 50);
    assert!(shared.dict_code(1, b"cat-0").is_some());
    assert_eq!(shared.int_bounds[0], Some((0, 24 * 11 + 1)));

    // 3. BulkStageBuilder multi-run emit + DelVec + UniqFilter + validation.
    let host = MemHost::new();
    let mut oracle = StaticXidOracle::new();
    oracle.commit(30);
    oracle.commit(31);

    let mut builder =
        BulkStageBuilder::new(spec.clone(), 40, CompressTier::WarmL1).with_unique_cols(vec![0]);
    for i in (0..150i64).rev() {
        let part_id = if i < 75 { 1 } else { 2 };
        let tid = pack_tid(part_id, (i + 1) as u16);
        let del = if i % 25 == 0 { Some((31, 0)) } else { None };
        builder
            .add_row(
                part_id,
                tid,
                30,
                0,
                &[
                    Cell::int(i),
                    Cell::str_val(&format!("s{i}")),
                    Cell::f8(i as f64 * 0.25),
                ],
                del,
            )
            .unwrap();
    }
    let parts = builder.emit_parts(100, &host, &oracle).expect("emit parts");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].nrows, 75);
    assert_eq!(parts[1].nrows, 75);
    assert!(parts[0].delvec.is_some());
    assert!(parts[0].uniq_filter.is_some());
    validate_emitted_part(&parts[0], &spec, &host).unwrap();

    // Validation rejects tampered nrows.
    let mut bad = parts[0].clone();
    bad.nrows += 1;
    assert!(validate_emitted_part(&bad, &spec, &host).is_err());

    // Duplicate key during unique bulk build must fail cleanly.
    let mut dup_builder =
        BulkStageBuilder::new(spec.clone(), 16, CompressTier::HotL0).with_unique_cols(vec![0]);
    dup_builder
        .add_row(
            1,
            pack_tid(1, 1),
            30,
            0,
            &[Cell::int(42), Cell::str_val("a"), Cell::f8(1.0)],
            None,
        )
        .unwrap();
    dup_builder
        .add_row(
            1,
            pack_tid(1, 2),
            30,
            0,
            &[Cell::int(42), Cell::str_val("b"), Cell::f8(2.0)],
            None,
        )
        .unwrap();
    assert!(dup_builder.emit_parts(1, &host, &oracle).is_err());
}

#[test]
fn uniq_checker_uflt_sbbf_bloom_accuracy_and_mvcc_conflicts() {
    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let mut oracle = StaticXidOracle::new();
    oracle.commit(10);
    oracle.commit(11);
    oracle.abort(12);
    // xid 13 stays in progress

    // Build a committed part of 2000 unique keys with both UFLT and SBBF prefilters.
    let mut part_rb = RowBuf::new(&spec);
    let mut uflt = UniqFilter::new(2000);
    let mut sbbf = SbbfUniqPrefilter::new(2000);
    for i in 0..2000i64 {
        let tid = pack_tid(100 + (i / 100) as u32, (i % 100 + 1) as u16);
        let cells = [Cell::int(i), Cell::str_val(&format!("k{i}"))];
        let uk = UniqKey::from_cells(1, &[cells[0].clone()], &[ColKind::Int]);
        assert!(uk.is_inline());
        uflt.insert_fp(uk.fp64);
        sbbf.insert_fp(uk.fp64);
        part_rb
            .add_row(tid, 10, 0, 0, spec.row_key(&cells, tid), &cells, None)
            .unwrap();
    }

    // Wire round-trip of UFLT ("UFLT" v1).
    let uflt_raw = uflt.encode();
    assert_eq!(
        u32::from_le_bytes(uflt_raw[0..4].try_into().unwrap()),
        SIFT_UNIQ_FILTER_MAGIC
    );
    let uflt_dec = UniqFilter::decode(&uflt_raw).expect("decode UFLT");
    assert_eq!(uflt_dec, uflt);

    // Zero false negatives on all 2000 inserted keys, and low FPR on 2000 disjoint keys!
    for i in 0..2000i64 {
        let uk = UniqKey::from_cells(1, &[Cell::int(i)], &[ColKind::Int]);
        assert!(uflt_dec.may_contain_fp(uk.fp64));
        assert!(sbbf.may_contain_fp(uk.fp64));
    }
    let mut uflt_fp = 0usize;
    let mut sbbf_fp = 0usize;
    for i in 100_000..102_000i64 {
        let uk = UniqKey::from_cells(1, &[Cell::int(i)], &[ColKind::Int]);
        if uflt_dec.may_contain_fp(uk.fp64) {
            uflt_fp += 1;
        }
        if sbbf.may_contain_fp(uk.fp64) {
            sbbf_fp += 1;
        }
    }
    assert!(uflt_fp < 100, "UFLT FPR too high: {uflt_fp}/2000");
    assert!(sbbf_fp < 60, "SBBF FPR too high: {sbbf_fp}/2000");

    // Delete key 50 via DelVec and key 51 via PendDelIndex -> both must allow re-insertion!
    let grows = vec![2000u16];
    let dv = DelVec::new(1, 1, 1)
        .merge_marks(
            &[DvMark {
                granule: 0,
                row: 50,
                xmax: 11,
                cmax: 0,
            }],
            1,
            &grows,
            &oracle,
        )
        .unwrap();
    let pdel = PendDelIndex::build(&[part_rb.tid[51]]);

    // Build an L0 slab containing key 5000 (committed) and key 5001 (aborted).
    let mut slab_rb = RowBuf::new(&spec);
    slab_rb
        .add_row(
            pack_tid(500, 1),
            10,
            0,
            0,
            KeyBound::ZERO,
            &[Cell::int(5000), Cell::str_val("s")],
            None,
        )
        .unwrap();
    slab_rb
        .add_row(
            pack_tid(500, 2),
            12,
            0,
            0,
            KeyBound::ZERO,
            &[Cell::int(5001), Cell::str_val("a")],
            None,
        )
        .unwrap();
    let (slab_filter, _) = build_slab_uniq_filter(1, &slab_rb, &[0], &[ColKind::Int]);

    // Build SHM registry with an in-progress insert (xid 13, key 6000) and aborted (xid 12, key 6001).
    let reg = UniqShmRegistry::new();
    let k6000 = UniqKey::from_cells(1, &[Cell::int(6000)], &[ColKind::Int]);
    let k6001 = UniqKey::from_cells(1, &[Cell::int(6001)], &[ColKind::Int]);
    reg.reserve(&k6000, 13, pack_tid(600, 1));
    reg.reserve(&k6001, 12, pack_tid(600, 2));

    let snap = MvccSnapshot::at(20);
    let mut checker = UniqChecker::new(1, vec![0], vec![ColKind::Int]);
    let slabs = [UniqSlabProbe {
        filter: &slab_filter,
        rows: &slab_rb,
        pdel: None,
    }];
    let parts = [UniqPartProbe {
        part_id: 1,
        uflt: Some(&uflt_dec),
        sbbf: Some(&sbbf),
        rows: &part_rb,
        delvec: Some(&dv),
        pdel: Some(&pdel),
    }];

    // NULLS DISTINCT allows NULL.
    let knull = checker.make_key(&[Cell::null(), Cell::str_val("x")]);
    assert_eq!(
        checker.check(
            &knull,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::NullDistinct
    );

    // Live committed key in part -> Duplicate.
    let k42 = checker.make_key(&[Cell::int(42), Cell::str_val("x")]);
    assert_eq!(
        checker.check(
            &k42,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Duplicate {
            conflict_tid: part_rb.tid[42],
            conflict_xid: 10,
            source: ConflictSource::CommittedPart { part_id: 1 },
        }
    );

    // Deleted via DelVec (50) and PendingDel (51) -> Unique!
    let k50 = checker.make_key(&[Cell::int(50), Cell::str_val("x")]);
    let k51 = checker.make_key(&[Cell::int(51), Cell::str_val("x")]);
    assert_eq!(
        checker.check(
            &k50,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Unique
    );
    assert_eq!(
        checker.check(
            &k51,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Unique
    );

    // Slab committed duplicate (5000) vs aborted (5001).
    let k5000 = checker.make_key(&[Cell::int(5000), Cell::str_val("x")]);
    let k5001 = checker.make_key(&[Cell::int(5001), Cell::str_val("x")]);
    assert_eq!(
        checker.check(
            &k5000,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Duplicate {
            conflict_tid: pack_tid(500, 1),
            conflict_xid: 10,
            source: ConflictSource::L0Slab,
        }
    );
    assert_eq!(
        checker.check(
            &k5001,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Unique
    );

    // SHM registry in-progress conflict (6000) vs aborted (6001) -> then release xid 13!
    assert_eq!(
        checker.check(
            &k6000,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::InProgressConflict {
            conflict_tid: pack_tid(600, 1),
            conflict_xid: 13,
            source: ConflictSource::ShmRegistry,
        }
    );
    assert_eq!(
        checker.check(
            &k6001,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Unique
    );
    reg.release(1, 13);
    assert_eq!(
        checker.check(
            &k6000,
            15,
            pack_tid(999, 1),
            Some(&reg),
            &slabs,
            &parts,
            &snap,
            &oracle
        ),
        UniqVerdict::Unique
    );
    assert!(checker.bloom_skips > 0);
    assert!(checker.slab_skips > 0);
}
