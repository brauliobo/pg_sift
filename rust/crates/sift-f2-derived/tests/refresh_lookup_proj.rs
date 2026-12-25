mod common;

use std::sync::Arc;

use sift_f2_derived::{
    DepsRefRec, DerivedCoverage, DerivedLeafInput, DerivedLedger, DirtyPlanOptions, EvalPredicate,
    GranuleDepsInput, LookupDepsReader, LookupDepsWriter, LookupDirtyView, LookupProbeCache,
    LookupRouteHdr, LookupRouteReader, PartDesc, PartDisp, ProjColumn, ProjHostVis, ProjKey,
    ProjLink, ProjOverlay, ProjScanBinding, ProjServe, ProjServeIn, ProjSpans, ProjSpec, ProjVisIn,
    ProjWhy, RdepBuilder, RdepReader, RefreshBudget, RefreshSchedulePolicy,
    SIFT_DREBUILD_COL_DELTA, SIFT_DREBUILD_DV, SIFT_DREBUILD_LOOKUP, SIFT_DREBUILD_NEW_PART,
    SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2, SIFT_LOOKUP_IMPACT_ENTITY,
    SIFT_LOOKUP_IMPACT_MAPPING, SIFT_PROJLINK_HAS_WHERE_EXC, SIFT_RDEP_DOMAIN_LOOKUP_ENTITY,
    SIFT_RDEP_DOMAIN_LOOKUP_MAP, SourcePart, TriBool, build_dirty_plan, build_span,
    build_span_level, classify_leaf, compute_tail_cut, decode_lookup_raw_cube,
    encode_lookup_raw_cube, encode_lookup_route, eval_derived_predicate, eval_pre_reclaim,
    execute_refresh_step, inspect_ledger, lookup_spec_sig, make_lookup_spec, map_key_hash,
    plan_idle_tail_relocation, plan_part_impact, proj_layout, proj_link_of, proj_spec_uses,
    proj_vis_class, split_and_bisect_dirty_plan,
};
use sift_f2_wire::caps::{SiftDerivedLinkMode, SiftDerivedState};
use sift_f2_wire::epoch_wire::{SiftConnStamp, SiftDerivedResumeCursor};
use sift_f2_wire::tags::{SIFT_PART_FLAG_ALL_VISIBLE, SIFT_PART_FLAG_DV_SETTLED};

use sift_host::ShadowDisk;

use common::{make_record, must};

fn make_source(part_id: u32, part_gen: u64, nrows: u64, nbytes: u64, ngranules: u32) -> SourcePart {
    let mut part =
        PartDesc::new_derived_payload(part_gen, 100 + part_gen as u32, nrows, nbytes, ngranules);
    part.flags = (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED) as u16;
    SourcePart {
        part,
        part_id,
        patched: false,
        col_delta_bloom: 0,
        has_lineage: false,
        lookup_dirty_granules: Vec::new(),
        lookup_kinds: 0,
    }
}

#[test]
fn dirty_plan_incremental_refresh_and_resume_watermark() {
    let template = DerivedLedger::new(
        200,
        1663,
        0x1111,
        0x2222,
        SiftDerivedState::Ready,
        SiftDerivedLinkMode::Part1To1,
    );

    // 5 base source parts across 2 partitions.
    let mut sources = vec![
        make_source(0, 10, 1000, 10_000, 4),
        make_source(0, 20, 1000, 10_000, 4),
        make_source(1, 30, 1000, 10_000, 4),
        make_source(1, 40, 1000, 10_000, 4),
        make_source(1, 50, 1000, 10_000, 4),
    ];

    // Step 1: tight budget (`scan_cap = 26_000`) admits first 2 parts (12_500 each = 25_000)
    // and defers parts 30, 40, 50 with persisted resume cursor at src_gen=30!
    let plan1 = build_dirty_plan(
        None,
        &sources,
        DirtyPlanOptions {
            allow_reuse: true,
            att_bloom: 0,
            cursor: SiftDerivedResumeCursor::default(),
            scan_cap: 26_000,
            ..DirtyPlanOptions::default()
        },
    );
    assert_eq!(plan1.dirty_parts, 5);
    assert!(plan1.plan_budget_deferred);
    assert_ne!(plan1.rebuild_reasons & SIFT_DREBUILD_NEW_PART, 0);

    let mut budget1 = RefreshBudget {
        scan_cap: 26_000,
        ..RefreshBudget::default()
    };
    let step1 = must(
        execute_refresh_step(None, &template, &plan1, 100, &mut budget1, |pp, _| {
            Ok(make_record(
                pp.source.part.part_gen,
                1000 + pp.source.part.part_gen,
                pp.source.part.header_blk,
                pp.source.part.nrows,
            ))
        }),
        "step 1",
    );
    assert!(step1.more_work);
    assert_eq!(step1.rebuilt_parts, 2);
    assert_eq!(step1.deferred_parts, 3);
    assert_eq!(step1.next_cursor.src_gen, 30);
    assert_eq!(step1.next_ledger.resume.src_gen, 30);

    // Step 2: resume from `step1.next_cursor` with enough budget to finish remaining parts.
    let plan2 = build_dirty_plan(
        Some(&step1.next_ledger),
        &sources,
        DirtyPlanOptions {
            allow_reuse: true,
            att_bloom: 0,
            cursor: step1.next_cursor,
            scan_cap: 100_000,
            ..DirtyPlanOptions::default()
        },
    );
    let mut budget2 = RefreshBudget {
        scan_cap: 100_000,
        ..RefreshBudget::default()
    };
    let step2 = must(
        execute_refresh_step(
            Some(&step1.next_ledger),
            &template,
            &plan2,
            100,
            &mut budget2,
            |pp, _| {
                Ok(make_record(
                    pp.source.part.part_gen,
                    1000 + pp.source.part.part_gen,
                    pp.source.part.header_blk,
                    pp.source.part.nrows,
                ))
            },
        ),
        "step 2",
    );
    assert!(!step2.more_work);
    assert_eq!(step2.rebuilt_parts, 3);
    assert_eq!(step2.carried_parts, 2);
    assert_eq!(step2.next_ledger.resume.src_gen, 0);
    assert_eq!(step2.next_ledger.header.synced_base_manifest_version, 100);
    assert_eq!(step2.next_ledger.records.len(), 5);
    assert_eq!(step2.next_ledger.epochs.len(), 5);
    assert_ne!(step2.next_ledger.epoch_digest, 0);

    let report = inspect_ledger(&step2.next_ledger);
    assert!(report.issues.is_empty(), "issues: {:?}", report.issues);
    assert_eq!(report.record_count, 5);

    // Step 3: incremental diff with DV change on part 20, col_delta on part 30,
    // and lookup dirty granule 2 on part 40. Parts 10 and 50 must be cleanly reused!
    sources[1].part.dv_blk = 77;
    sources[1].part.dv_gen = 9;
    sources[1].part.ndead = 12;
    sources[2].patched = true;
    sources[2].col_delta_bloom = 1u64 << 3;
    sources[3].lookup_dirty_granules = vec![2];
    sources[3].lookup_kinds = SIFT_LOOKUP_IMPACT_MAPPING;

    let plan3 = build_dirty_plan(
        Some(&step2.next_ledger),
        &sources,
        DirtyPlanOptions {
            allow_reuse: true,
            att_bloom: 1u64 << 3,
            cursor: SiftDerivedResumeCursor::default(),
            scan_cap: 0,
            ..DirtyPlanOptions::default()
        },
    );
    assert_eq!(plan3.dirty_parts, 3);
    assert!(plan3.parts[0].reuse);
    assert!(plan3.parts[4].reuse);
    assert_ne!(plan3.parts[1].rebuild_reasons & SIFT_DREBUILD_DV, 0);
    assert_ne!(plan3.parts[2].rebuild_reasons & SIFT_DREBUILD_COL_DELTA, 0);
    assert_ne!(plan3.parts[3].rebuild_reasons & SIFT_DREBUILD_LOOKUP, 0);
    assert_eq!(plan3.parts[3].dirty_granules, 1);

    let mut def = 0u16;
    assert_eq!(
        plan3.parts[0].disposition(false, &mut def),
        PartDisp::CleanCarry
    );
    assert_eq!(
        plan3.parts[1].disposition(false, &mut def),
        PartDisp::Rebuild
    );

    // Split & bisect dirty ranges for parallel workers.
    let split = split_and_bisect_dirty_plan(&plan3.parts, 6);
    assert!(split.len() >= 6);

    // Parallel span & water-filling load balancer.
    let sp = build_span(10, 1, 3);
    assert_eq!((sp.first, sp.end), (4, 7));
    let wf0 = build_span_level(10, &[5, 2, 0], 0);
    let wf1 = build_span_level(10, &[5, 2, 0], 1);
    let wf2 = build_span_level(10, &[5, 2, 0], 2);
    assert_eq!(wf0.end - wf0.first, 1);
    assert_eq!(wf1.end - wf1.first, 4);
    assert_eq!(wf2.end - wf2.first, 5);
    assert_eq!(wf2.end, 10);

    // Idle-tail relocation, schedule, coverage, and predicate eval.
    let pre = eval_pre_reclaim(100, 60, 10);
    assert!(pre.bloated && !pre.clean);
    let cut = must(compute_tail_cut(200, 120).ok_or("expected cut"), "tail cut");
    assert_eq!(cut, 120);
    let move_gens = plan_idle_tail_relocation(&step2.next_ledger, 125, 0);
    assert_eq!(move_gens, vec![1030, 1040, 1050]);

    let pol = RefreshSchedulePolicy::default();
    assert!(pol.needs_refresh(10_000, 2000, false));
    assert!(!pol.needs_refresh(10_000, 100, false));
    assert!(pol.needs_refresh(10_000, 0, true));

    assert_eq!(
        classify_leaf(&DerivedLeafInput {
            has_derived: true,
            ..DerivedLeafInput::default()
        }),
        DerivedCoverage::Direct
    );
    assert_eq!(
        classify_leaf(&DerivedLeafInput {
            has_derived: true,
            live_enabled: true,
            has_dv_delta: true,
            baseline_valid: true,
            delta_bounded: true,
            ..DerivedLeafInput::default()
        }),
        DerivedCoverage::Correct
    );
    assert_eq!(
        classify_leaf(&DerivedLeafInput {
            has_derived: true,
            has_dv_delta: true,
            live_enabled: false,
            ..DerivedLeafInput::default()
        }),
        DerivedCoverage::Refold
    );

    let pred = EvalPredicate::And(vec![
        EvalPredicate::GtI64 { col: 0, val: 10 },
        EvalPredicate::IsNotNull { col: 1 },
    ]);
    assert_eq!(
        eval_derived_predicate(&pred, &[Some(20), Some(1)]),
        TriBool::True
    );
    assert_eq!(
        eval_derived_predicate(&pred, &[None, Some(1)]),
        TriBool::Unknown
    );
    assert_eq!(
        eval_derived_predicate(&pred, &[Some(5), Some(1)]),
        TriBool::False
    );
}

#[test]
fn ldep_ver1_v2_rdep_route_raw_cube_and_impact_propagation() {
    let host = ShadowDisk::new();
    let spec = make_lookup_spec(2, 3, 4);
    let spec_sig = lookup_spec_sig(&host, 2, 3, 4);
    let mh_a = map_key_hash(&host, spec_sig, [Some(b"US"), Some(b"hotel"), None]) as i64;
    let mh_b = map_key_hash(&host, spec_sig, [Some(b"BR"), Some(b"resort"), None]) as i64;
    let mh_c = map_key_hash(&host, spec_sig, [Some(b"DE"), Some(b"hostel"), None]) as i64;

    // Build LDEP v2 with packed FK offsets, pooled refs, and embedded RDEP!
    let mut w2 = LookupDepsWriter::new(SIFT_LOOKUP_DEPS_VERSION_V2, spec, 4, true, true);
    must(
        w2.set_granule(
            0,
            GranuleDepsInput {
                bypass: true,
                ..GranuleDepsInput::default()
            },
        ),
        "set g0",
    );
    must(
        w2.set_granule(
            1,
            GranuleDepsInput {
                bypass: false,
                candidate_only: false,
                fks: (1000..1020).collect(),
                map_hashes: vec![mh_a],
                refs: vec![DepsRefRec {
                    fk: 1005,
                    keys: [Some(b"hotel".to_vec()), None],
                    outs: [Some(b"luxury".to_vec()), None],
                }],
            },
        ),
        "set g1",
    );
    must(
        w2.set_granule(
            2,
            GranuleDepsInput {
                bypass: false,
                candidate_only: false,
                fks: vec![2000, 2001, 2005],
                map_hashes: vec![mh_b],
                refs: vec![DepsRefRec {
                    fk: 2001,
                    keys: [Some(b"resort".to_vec()), None],
                    outs: [Some(b"luxury".to_vec()), None],
                }],
            },
        ),
        "set g2",
    );
    must(
        w2.set_granule(
            3,
            GranuleDepsInput {
                bypass: false,
                candidate_only: false,
                fks: vec![3000],
                map_hashes: vec![mh_c],
                refs: Vec::new(),
            },
        ),
        "set g3",
    );

    let sec_v2 = must(w2.finish(), "finish LDEP v2");
    let rd_v2 = must(LookupDepsReader::open(&sec_v2, Some(spec)), "open LDEP v2");
    assert_ne!(rd_v2.header().flags & SIFT_LDEP_HDR_REFS_POOLED, 0);
    assert_ne!(rd_v2.header().flags & SIFT_LDEP_HDR_HAS_RDEP, 0);
    assert_eq!(
        must(rd_v2.slot(1), "slot1").fk_codec,
        SIFT_LDEP_CODEC_PACKED_OFF
    );
    assert_eq!(
        must(rd_v2.decode_granule_fks(1), "fks g1"),
        (1000..1020).collect::<Vec<_>>()
    );
    let refs1 = must(rd_v2.decode_granule_refs(1, 1), "refs g1");
    assert_eq!(refs1.len(), 1);
    assert_eq!(refs1[0].fk, 1005);
    assert_eq!(refs1[0].outs[0].as_deref(), Some(b"luxury".as_slice()));

    // Impact propagation: entity 1005 + mapping mh_b -> hits granules 1 and 2, prunes 0 and 3!
    let dirty = LookupDirtyView::from_dirty_keys(
        SiftConnStamp::default(),
        SiftConnStamp::default(),
        vec![1005],
        vec![mh_b],
    );
    assert!(must(rd_v2.is_granule_pruned(0, &dirty), "prune g0"));
    assert!(!must(rd_v2.is_granule_pruned(1, &dirty), "prune g1"));
    assert!(!must(rd_v2.is_granule_pruned(2, &dirty), "prune g2"));
    assert!(must(rd_v2.is_granule_pruned(3, &dirty), "prune g3"));

    let impact = must(plan_part_impact(&rd_v2, &dirty), "plan_part_impact");
    assert_eq!(impact.dirty_granules, vec![1, 2]);
    assert_eq!(
        impact.kinds,
        SIFT_LOOKUP_IMPACT_ENTITY | SIFT_LOOKUP_IMPACT_MAPPING
    );
    assert!(!impact.reusable);

    // Also verify LDEP v1 round-trip (fixed64 + verbatim refs).
    let mut w1 = LookupDepsWriter::new(SIFT_LOOKUP_DEPS_VERSION, spec, 1, false, false);
    must(
        w1.set_granule(
            0,
            GranuleDepsInput {
                bypass: false,
                candidate_only: false,
                fks: vec![42, 99],
                map_hashes: vec![mh_a],
                refs: vec![DepsRefRec {
                    fk: 42,
                    keys: [Some(b"k".to_vec()), None],
                    outs: [Some(b"v".to_vec()), None],
                }],
            },
        ),
        "set v1 g0",
    );
    let sec_ver1 = must(w1.finish(), "finish LDEP v1");
    let rd_ver1 = must(
        LookupDepsReader::open(&sec_ver1, Some(spec)),
        "open LDEP v1",
    );
    assert_eq!(must(rd_ver1.decode_granule_fks(0), "v1 fks"), vec![42, 99]);
    assert_eq!(must(rd_ver1.decode_granule_refs(0, 1), "v1 refs").len(), 1);

    // RDEP all 4 adaptive encodings: Singleton, Delta, Runs, Bitmap.
    let mut rb = RdepBuilder::new(0);
    rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 1, 7); // singleton
    for s in [10u32, 500, 9000] {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 2, s); // delta
    }
    for s in 100..200u32 {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 3, s); // runs
    }
    for s in (0..64u32).step_by(2) {
        rb.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 4, s); // bitmap
    }
    rb.add_hash(SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec, mh_b as u64, 1);
    let rdep_bytes = must(
        must(rb.finish(10_000), "rdep finish").ok_or("none"),
        "rdep some",
    );
    let rdep = must(RdepReader::open(&rdep_bytes, true), "rdep open");
    let mut got_runs = Vec::new();
    assert!(must(
        rdep.lookup_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 3, |s| got_runs
            .push(s)),
        "lookup runs"
    ));
    assert_eq!(got_runs, (100..200u32).collect::<Vec<_>>());

    // SEC_LOOKUP_ROUTE (`LKRT`) multi-payload affected routing.
    let mut route_rdep = RdepBuilder::new(0);
    route_rdep.add_i64(SIFT_RDEP_DOMAIN_LOOKUP_ENTITY, spec, 1005, 0);
    route_rdep.add_hash(SIFT_RDEP_DOMAIN_LOOKUP_MAP, spec, mh_b as u64, 2);
    let rr_bytes = must(
        must(route_rdep.finish(3), "route rdep").ok_or("none"),
        "some",
    );
    let rhdr = LookupRouteHdr {
        spec64: spec,
        ..LookupRouteHdr::default()
    };
    let route_sec = must(
        encode_lookup_route(rhdr, &[101, 202, 303], Some(&rr_bytes)),
        "encode_lookup_route",
    );
    let route_rd = must(LookupRouteReader::open(&route_sec), "open route");
    let affected = must(route_rd.affected_payloads(&dirty), "affected payloads");
    assert_eq!(affected, vec![101, 303]);

    // SEC_LOOKUP_RAW_CUBE (`RAWC`) + zero-base-decode remap via `LookupProbeCache`.
    let raw_sec = must(
        encode_lookup_raw_cube(
            4,
            1,
            [&[b"hotel".to_vec(), b"resort".to_vec()], &[]],
            b"PAG2_DUMMY_PAYLOAD",
        ),
        "encode raw cube",
    );
    let raw_dec = must(decode_lookup_raw_cube(&raw_sec), "decode raw cube");
    assert_eq!(raw_dec.hdr.n_raw, 1);
    assert_eq!(
        raw_dec.dicts[0],
        vec![b"hotel".to_vec(), b"resort".to_vec()]
    );
    assert_eq!(raw_dec.preagg_bytes, b"PAG2_DUMMY_PAYLOAD");

    let mut cache = LookupProbeCache::default();
    cache.insert_entity(1005, b"US".to_vec());
    cache.insert_entity(2001, b"BR".to_vec());
    cache.insert_mapping([Some(b"US"), Some(b"hotel"), None], b"tier1".to_vec());
    cache.insert_mapping([Some(b"BR"), Some(b"resort"), None], b"tier1".to_vec());
    let remapped = cache.remap_raw_states(&[
        (1005, b"hotel".to_vec(), 40),
        (2001, b"resort".to_vec(), 60),
        (9999, b"unknown".to_vec(), 5),
    ]);
    assert_eq!(remapped.get(&Some(b"tier1".to_vec())), Some(&100));
    assert_eq!(remapped.get(&None), Some(&5));
}

#[test]
fn proj_overlay_freshness_spans_and_scan_binding() {
    let cols = [
        ProjColumn {
            name: "ts".to_owned(),
            kind: 1,
            scale: 0,
            numeric: true,
            boolean: false,
            usable: true,
        },
        ProjColumn {
            name: "score".to_owned(),
            kind: 2,
            scale: 0,
            numeric: true,
            boolean: false,
            usable: true,
        },
        ProjColumn {
            name: "note".to_owned(),
            kind: 3,
            scale: 0,
            numeric: false,
            boolean: false,
            usable: true,
        },
    ];
    let spec = ProjSpec {
        keys: vec![ProjKey {
            leaf: 0,
            desc: false,
            nulls_first: false,
            notnull: true,
        }],
        all_columns: false,
        include: vec![1],
    };
    assert_eq!(proj_spec_uses(&spec, &cols), vec![true, true, false]);
    let layout = proj_layout(&spec, &cols);
    assert_eq!(layout.len(), 2);

    let links = [
        ProjLink {
            src_gen: 10,
            proj_gen: 100,
            src_dv_gen: 0,
            src_ndead: 0,
            flags: 0,
        },
        ProjLink {
            src_gen: 20,
            proj_gen: 200,
            src_dv_gen: 1,
            src_ndead: 5,
            flags: 0,
        },
    ];
    assert_eq!(proj_link_of(&links, 20).map(|l| l.proj_gen), Some(200));
    assert!(proj_link_of(&links, 15).is_none());

    let vis = proj_vis_class(&ProjVisIn {
        inserts_settled: true,
        has_dv: false,
        dv_settled: true,
        heap_host: false,
        sort_kind: true,
        has_envelope: true,
        dirty_vm: false,
    });
    assert_eq!(vis, ProjHostVis::Clean);

    let mut base = PartDesc::new_derived_payload(10, 50, 1000, 8192, 8);
    base.flags = (SIFT_PART_FLAG_ALL_VISIBLE | SIFT_PART_FLAG_DV_SETTLED) as u16;
    base.tid_min = 100;
    base.tid_max = 500;

    // 1. Clean & unchanged -> Exact.
    let exact = ProjOverlay::serve_part(&ProjServeIn {
        base: &base,
        link: Some(&links[0]),
        vis: ProjHostVis::Clean,
        part_has_pend: false,
        col_delta_bloom: 0,
        proj_att_bloom: 0b11,
        proj_key_bloom: 0b01,
    });
    assert_eq!(exact.serve, ProjServe::Exact);
    assert_eq!(exact.why, ProjWhy::Served);

    // 2. Sparse deletes + pending deletes -> Overlay.
    base.dv_blk = 99;
    base.dv_gen = 2;
    base.ndead = 20; // 20 * 16 = 320 <= 1000 (sparse!)
    let mut overlay = ProjOverlay::new();
    overlay.add_dv_dead(150);
    overlay.add_pend_dead(250);
    assert!(overlay.part_meets_pend(&base));
    let ov_verdict = ProjOverlay::serve_part(&ProjServeIn {
        base: &base,
        link: Some(&links[0]),
        vis: ProjHostVis::SettledDv,
        part_has_pend: true,
        col_delta_bloom: 0b10, // non-key include column patched -> still Overlay with ColDelta why!
        proj_att_bloom: 0b11,
        proj_key_bloom: 0b01,
    });
    assert_eq!(ov_verdict.serve, ProjServe::Overlay);
    assert_eq!(ov_verdict.why, ProjWhy::ColDelta);

    // 3. Sort key column patched -> falls back to Base!
    let key_patch = ProjOverlay::serve_part(&ProjServeIn {
        base: &base,
        link: Some(&links[0]),
        vis: ProjHostVis::SettledDv,
        part_has_pend: false,
        col_delta_bloom: 0b01,
        proj_att_bloom: 0b11,
        proj_key_bloom: 0b01,
    });
    assert_eq!(key_patch.serve, ProjServe::Base);
    assert_eq!(key_patch.why, ProjWhy::ColDelta);

    // 4. WHERE exception link -> Base.
    let exc_link = ProjLink {
        flags: SIFT_PROJLINK_HAS_WHERE_EXC,
        ..links[0]
    };
    let exc_v = ProjOverlay::serve_part(&ProjServeIn {
        base: &base,
        link: Some(&exc_link),
        vis: ProjHostVis::Clean,
        part_has_pend: false,
        col_delta_bloom: 0,
        proj_att_bloom: 0b11,
        proj_key_bloom: 0b01,
    });
    assert_eq!(exc_v.serve, ProjServe::Base);
    assert_eq!(exc_v.why, ProjWhy::WhereExc);

    // 5. Span resolution (forward & reverse) + Scan binding.
    let mut spans = ProjSpans::from_spans(vec![[1, 3], [5, 7]], 8);
    assert_eq!(spans.skipped(), 4);
    let mut binding =
        ProjScanBinding::bind(ov_verdict, spans.clone(), Some(Arc::new(overlay)), None);
    let mut visited = Vec::new();
    while let Some(g) = binding.next_granule() {
        visited.push(g);
    }
    assert_eq!(visited, vec![1, 2, 5, 6]);
    assert_eq!(binding.read_granules, 4);
    assert!(binding.row_visible(120));
    assert!(!binding.row_visible(150));
    assert!(!binding.row_visible(250));

    spans.reverse();
    let mut rev_visited = Vec::new();
    while let Some(g) = spans.next_granule() {
        rev_visited.push(g);
    }
    assert_eq!(rev_visited, vec![6, 5, 2, 1]);
}
