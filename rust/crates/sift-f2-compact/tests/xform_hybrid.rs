use sift_f2_compact::hybrid_emit::EmitInPartMeta;
use sift_f2_compact::hybrid_emit::EmitOutGranMeta;
use sift_f2_compact::hybrid_emit::ExcRaw;
use sift_f2_compact::hybrid_emit::RangeZoneRaw;
use sift_f2_compact::hybrid_emit::RowVerRaw;
use sift_f2_compact::hybrid_emit::TStrideRaw;
use sift_f2_compact::hybrid_emit::ZoneRaw;
use sift_f2_compact::hybrid_emit::assemble_emit_granule_meta;
use sift_f2_compact::hybrid_emit::point_leaf_has_exception;
use sift_f2_compact::hybrid_ops::{
    EmitGranSummary, RemapChunkRef, assemble_point_dir_wire, build_remap_granule_layout,
    choose_subrange_splits, classify_granule_xids, compute_emit_dir_layout, compute_time_strides,
    compute_zone_f8, compute_zone_int, hybrid_granule_xid_passable, hybrid_parts_disjoint,
    hybrid_pass_should_freeze, merge_derived_dicts, pack_str_dict_flat, plan_hyb_fill_chunks,
    serialize_derived_dict,
};
use sift_f2_compact::hybrid_splice::PreaggBudgetState;
use sift_f2_compact::hybrid_splice::SpliceCellErr;
use sift_f2_compact::hybrid_splice::SpliceCubeInfo;
use sift_f2_compact::hybrid_splice::SpliceRemapCtx;
use sift_f2_compact::hybrid_splice::assemble_derived_list_wire;
use sift_f2_compact::hybrid_splice::splice_cells_in_place;
use sift_f2_compact::root_cache::{CacheExtent, RelLocator, RootCache, ScopeRefKey};
use sift_f2_compact::visit::CompactVisit;
use sift_f2_compact::xform_draft::DraftDictInput;
use sift_f2_compact::xform_draft::DraftSrcInput;
use sift_f2_compact::xform_draft::FoldedRowInput;
use sift_f2_compact::xform_draft::build_draft_core;
use sift_f2_compact::xform_draft::build_fold_corrections;
use sift_f2_compact::xform_draft::build_legacy_lineage_fallback;
use sift_f2_compact::xform_draft::encode_corr_section_wire;
use sift_f2_compact::xform_draft::should_skip_noop_drafts;
use sift_f2_compact::xform::ResolveHost;
use sift_f2_compact::xform::RootDirData;
use sift_f2_compact::xform::XformEventData;
use sift_f2_compact::xform::check_has_folded_events;
use sift_f2_compact::xform::collect_source_gens_bfs;
use sift_f2_compact::xform::compute_prune_plan;
use sift_f2_compact::xform::max_seq_at_manifest_version;
use sift_f2_compact::xform::resolve_preagg_chain;
use sift_f2_compact::xform_wire::{OutIdxEntry, build_root_part_wire, parse_corr_bytes_layout};
use sift_f2_wire::transform_log::{
    SIFT_XFORM_F_DELTA_FOLDED, SIFT_XFORM_F_EXACT_RUNS, SiftTransformDirEntry, SiftTransformPart,
    SiftTransformRun,
};
use sift_host::SiftError;

fn dir_to_bytes(dir: &[SiftTransformDirEntry]) -> Vec<u8> {
    let mut b = Vec::with_capacity(dir.len() * 32);
    for e in dir {
        b.extend_from_slice(&e.seq.to_le_bytes());
        b.extend_from_slice(&e.event_gen.to_le_bytes());
        b.extend_from_slice(&e.header_blk.to_le_bytes());
        b.extend_from_slice(&e.flags.to_le_bytes());
        b.extend_from_slice(&e.manifest_after.to_le_bytes());
    }
    b
}

fn mk_root_wire(dir: &[SiftTransformDirEntry], outs: &[OutIdxEntry]) -> Vec<u8> {
    let db = dir_to_bytes(dir);
    build_root_part_wire(42, 10, 0, &db, dir.len() as u32, &[], 0, outs, &[])
}

#[test]
fn root_cache_install_lookup_pin_evict_and_repoint() {
    let mut cache = RootCache::new();
    let loc_a = RelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 100,
    };
    let loc_b = RelLocator {
        spc_oid: 1,
        db_oid: 2,
        rel_number: 200,
    };
    let dir = [SiftTransformDirEntry {
        seq: 1,
        event_gen: 7,
        header_blk: 12,
        flags: 0,
        manifest_after: 5,
    }];
    let outs = [OutIdxEntry {
        out_gen: 99,
        dir_idx: 0,
        dst_idx: 0,
    }];
    let wire = mk_root_wire(&dir, &outs);
    let sref_a = ScopeRefKey {
        scope_ord: 0,
        flags: 1,
        pad: 0,
        header_blk: 55,
        meta_gen: 10,
    };
    let exts = [CacheExtent {
        start: 55,
        nblocks: 2,
    }];

    let pin_a = cache
        .install(loc_a, 10, 50, sref_a, &wire, &exts, 1 << 20, 1, true)
        .expect("valid root wire")
        .expect("pinned");
    let pin_id = pin_a.pin_id;
    let raw_ptr = pin_a.raw.as_ptr();
    assert_eq!(pin_a.layout.ndir, 1);
    assert_eq!(pin_a.extents, &exts);
    assert_eq!(cache.oldest_evictable_tick(), u64::MAX);

    let hit = cache.lookup_fast(loc_a, 10, 50, 2).expect("fast hit");
    let hit_pin = hit.pin_id;
    assert_eq!(hit.raw.as_ptr(), raw_ptr);
    cache.release_pin(hit_pin, 3);

    let sref_b = ScopeRefKey {
        header_blk: 88,
        meta_gen: 20,
        ..sref_a
    };
    cache
        .install(loc_b, 20, 80, sref_b, &wire, &[], 1 << 20, 4, false)
        .expect("valid root wire");
    assert_eq!(cache.oldest_evictable_tick(), 4);
    assert!(cache.evict_one());
    assert!(cache.lookup_by_ref(loc_b, 88, 20, None, 5).is_none());

    let sref_a2 = ScopeRefKey {
        header_blk: 66,
        ..sref_a
    };
    cache.repoint(loc_a, sref_a.header_blk, sref_a.meta_gen, sref_a2, u32::MAX);
    let hit2 = cache
        .lookup_by_ref(loc_a, 66, 10, Some((11, 51)), 6)
        .expect("repointed hit");
    let hit2_pin = hit2.pin_id;
    assert_eq!(hit2.scope_ref.header_blk, 66);
    cache.release_pin(hit2_pin, 7);

    cache.invalidate(loc_a);
    assert!(cache.lookup_fast(loc_a, 11, 51, 8).is_none());
    cache.release_pin(pin_id, 9);
    assert_eq!(cache.total_bytes(), 0);
}

struct MockResolveHost {
    root: RootDirData,
    events: Vec<XformEventData>,
}

impl ResolveHost for MockResolveHost {
    fn read_cached_part_event(
        &mut self,
        _part_gen: u64,
        _header_blk: u32,
    ) -> Result<Option<XformEventData>, SiftError> {
        Ok(None)
    }
    fn read_root(&mut self) -> Result<Option<RootDirData>, SiftError> {
        Ok(Some(self.root.clone()))
    }
    fn read_event(
        &mut self,
        entry: &SiftTransformDirEntry,
        _load_corrs: bool,
    ) -> Result<Option<XformEventData>, SiftError> {
        let idx = entry.seq.saturating_sub(1) as usize;
        Ok(self.events.get(idx).cloned())
    }
    fn read_part_event(&mut self) -> Result<Option<XformEventData>, SiftError> {
        Ok(None)
    }
    fn ledger_has_src(&mut self, _gen_val: u64) -> Result<bool, SiftError> {
        Ok(false)
    }
}

#[test]
fn xform_ops_resolve_bfs_and_prune() {
    let dir = vec![
        SiftTransformDirEntry {
            seq: 1,
            event_gen: 1001,
            header_blk: 10,
            flags: u32::from(SIFT_XFORM_F_EXACT_RUNS),
            manifest_after: 2,
        },
        SiftTransformDirEntry {
            seq: 2,
            event_gen: 1002,
            header_blk: 11,
            flags: u32::from(SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_DELTA_FOLDED),
            manifest_after: 5,
        },
    ];
    let out_idx = vec![
        OutIdxEntry {
            out_gen: 20,
            dir_idx: 0,
            dst_idx: 0,
        },
        OutIdxEntry {
            out_gen: 30,
            dir_idx: 1,
            dst_idx: 0,
        },
    ];
    let rv = RootDirData {
        next_seq: 3,
        retired_seq: 0,
        dir,
        out_idx,
    };
    assert_eq!(max_seq_at_manifest_version(&rv.dir, 2), 1);
    assert_eq!(max_seq_at_manifest_version(&rv.dir, 5), 2);

    let ev0 = XformEventData {
        flags: SIFT_XFORM_F_EXACT_RUNS,
        srcs: vec![SiftTransformPart {
            generation: 10,
            dv_gen: 0,
            rows: 100,
            ndead: 0,
            ngranules: 2,
            flags: 0,
            delta_digest: 0,
        }],
        outs: vec![SiftTransformPart {
            generation: 20,
            dv_gen: 0,
            rows: 100,
            ndead: 0,
            ngranules: 2,
            flags: 0,
            delta_digest: 0,
        }],
        runs: vec![SiftTransformRun {
            src_idx: 0,
            dst_idx: 0,
            src_first: 0,
            dst_first: 0,
            count: 2,
            flags: 0,
        }],
        ..Default::default()
    };
    let ev1 = XformEventData {
        flags: SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_DELTA_FOLDED,
        srcs: vec![SiftTransformPart {
            generation: 20,
            dv_gen: 0,
            rows: 100,
            ndead: 0,
            ngranules: 2,
            flags: 0,
            delta_digest: 0,
        }],
        outs: vec![SiftTransformPart {
            generation: 30,
            dv_gen: 0,
            rows: 100,
            ndead: 0,
            ngranules: 2,
            flags: 0,
            delta_digest: 0,
        }],
        runs: vec![SiftTransformRun {
            src_idx: 0,
            dst_idx: 0,
            src_first: 0,
            dst_first: 0,
            count: 2,
            flags: 0,
        }],
        ..Default::default()
    };

    let mut host = MockResolveHost {
        root: rv.clone(),
        events: vec![ev0, ev1],
    };
    let (folded, _rows) = check_has_folded_events(&mut host, &[20], true, false).expect("check");
    assert!(folded);

    let resolved = resolve_preagg_chain(&mut host, 30, 11, 2, 100, true, false)
        .expect("ok")
        .expect("resolved");
    assert_eq!(resolved.hdr.nsources, 1);

    let bfs = collect_source_gens_bfs(&mut host, 30).expect("bfs");
    assert_eq!(bfs, Some(vec![20, 10]));

    let prune =
        compute_prune_plan(&rv, &[30], 5, 1, |de| host.read_event(de, false)).expect("prune");
    assert!(prune.changed);
    assert_eq!(prune.kept_dir.len(), 1);
    assert_eq!(prune.kept_dir[0].seq, 2);
}

#[test]
fn xform_draft_ops_core_and_corrections() {
    let srcs = [DraftSrcInput {
        part_gen: 5,
        dv_gen: 0,
        nrows: 50,
        ndead: 0,
        ngranules: 1,
        has_dv: false,
        dv_settled: true,
        folded: false,
        delta_digest: 0,
    }];
    let dicts = [DraftDictInput {
        src_idx: 0,
        leaf: 1,
        identity: false,
        check_identity: false,
        codes: &[2, 0, 1],
    }];
    let mut visits = Vec::new();
    let built = build_draft_core(
        &srcs,
        &dicts,
        true,
        None,
        &[],
        &[],
        9,
        50,
        0,
        1,
        true,
        false,
        true,
        None,
        false,
        &mut |visit| visits.push(visit),
    );
    assert_eq!(
        visits,
        [
            CompactVisit::FinalizeDraftFoldState,
            CompactVisit::FinalizeDraftConcatRuns
        ]
    );
    assert_eq!(built.srcs.len(), 1);
    assert_eq!(built.outs[0].generation, 9);
    assert_eq!(built.dicts.len(), 1);
    assert_eq!(built.codes, vec![2, 0, 1]);

    let (corrs, payload) = build_fold_corrections(
        0,
        &[FoldedRowInput {
            old_gen: 5,
            tid: 123,
            old_granule: 0,
            old_row: 7,
            flags: 1,
        }],
    );
    let corr_bytes = vec![0u8; corrs.len() * 40];
    let corr_wire = encode_corr_section_wire(corrs.len() as u32, false, &corr_bytes, &payload);
    let parsed = parse_corr_bytes_layout(&corr_wire, 1).expect("valid TRMC");
    assert_eq!(parsed.ncorrections, 1);
    assert_eq!(parsed.payload_bytes, 16);

    assert!(should_skip_noop_drafts(false, false, &[(0, 0, 0)]));
    assert!(!should_skip_noop_drafts(true, false, &[(0, 0, 0)]));
    let (fb_hdr, fb_srcs) = build_legacy_lineage_fallback(&[11, 22], true, true, 100);
    assert_eq!(fb_srcs.len(), 2);
    assert_eq!(fb_hdr.nsources, 2);
}

#[test]
fn hybrid_ops_layout_zones_dicts_and_splice() {
    let mut lo0 = [0u8; 40];
    let mut hi0 = [0u8; 40];
    let mut lo1 = [0u8; 40];
    let mut hi1 = [0u8; 40];
    lo0[0] = 1;
    hi0[0] = 5;
    lo1[0] = 6;
    hi1[0] = 9;
    assert!(hybrid_parts_disjoint(&[0, 0], &[lo0, lo1], &[hi0, hi1]));
    lo1[0] = 5;
    assert!(!hybrid_parts_disjoint(&[0, 0], &[lo0, lo1], &[hi0, hi1]));

    assert!(hybrid_granule_xid_passable(1, 2, false, false, 0));
    assert!(!hybrid_granule_xid_passable(0, 2, true, true, 0));
    assert!(hybrid_pass_should_freeze(1 << 4, true, 1));

    let zi = compute_zone_int(&[10, -4, 99], Some(&[0, 0, 1]), 0);
    assert_eq!((zi.min, zi.max, zi.nnull), (-4, 10, 1));
    let zf = compute_zone_f8(&[1.5, f64::NAN, -2.25], Some(&[0, 0, 0]), 0);
    assert_eq!((zf.fmin, zf.fmax, zf.nnull), (-2.25, 1.5, 0));
    let strides = compute_time_strides(&[10, 20, 5, 30], Some(&[0, 1, 0, 0]));
    assert_eq!(strides, vec![(5, 30)]);
    let xsum = classify_granule_xids(&[2, 2, 2], &[0, 0, 0]);
    assert!(xsum.all_frozen);

    let refs = [
        RemapChunkRef {
            off: 0,
            len: 0,
            enc: 19,
            flags: 0,
            nnonnull: 4,
        },
        RemapChunkRef {
            off: 0,
            len: 0,
            enc: 5,
            flags: 0,
            nnonnull: 4,
        },
    ];
    let bodies: [(&[u8], &[u8]); 2] = [(&[1, 2, 3, 4], &[]), (&[5, 6], &[7, 8, 9])];
    let lay = build_remap_granule_layout(4, &refs, &bodies, true).expect("layout");
    let rec = lay.record.expect("record bytes");
    assert_eq!(&rec[0..4], &0x4752_4E32u32.to_le_bytes());
    assert_eq!(u16::from_le_bytes([rec[4], rec[5]]), 4);
    assert_eq!(u16::from_le_bytes([rec[6], rec[7]]), 2);
    assert_eq!(u32::from_le_bytes([rec[16], rec[17], rec[18], rec[19]]), 48);
    assert_eq!(lay.tid_end, 52);
    assert_eq!(lay.data_len, 64);

    let grans = [
        EmitGranSummary {
            is_pass: true,
            src_part: 0,
            src_g: 0,
            data_len: 100,
            nrows: 10,
            flags: 1,
            min_xid: 2,
            max_xid: 2,
        },
        EmitGranSummary {
            is_pass: false,
            src_part: 0,
            src_g: 0,
            data_len: 120,
            nrows: 15,
            flags: 1,
            min_xid: 2,
            max_xid: 2,
        },
    ];
    let ed = compute_emit_dir_layout(&grans, &[1]);
    assert_eq!(ed.nrows, 25);
    assert!(!ed.all_concat);
    let mut cur_at = 0u32;
    let (_reset, chunks) = plan_hyb_fill_chunks(&[0, 104], &[100, 120], &mut cur_at, 0, 224);
    assert_eq!(chunks.len(), 2);
    assert!(choose_subrange_splits(1, 0, 8, &[100, 120], &[lo0, lo1], &[hi0, hi1], 16).is_empty());

    let (merged, maps) =
        merge_derived_dicts(&[vec![b"b", b"a"], vec![b"c", b"a"]], 1 << 20).expect("merged");
    assert!(!merged.is_empty());
    assert_eq!(maps[0], vec![1, 0]);
    assert_eq!(maps[1], vec![2, 0]);
    assert!(serialize_derived_dict(&[b"alpha", b"beta"]).is_some());
    let (offs, bytes) = pack_str_dict_flat(&[b"hi", b"yo"]);
    assert_eq!(offs, vec![0, 2, 4]);
    assert_eq!(bytes, b"hiyo");
    let pdir = assemble_point_dir_wire(&[[0u8; 32]], b"BODY");
    assert_eq!(&pdir[0..4], b"PNTD");

    let mut cell = vec![0u8; 24];
    cell[16..24].copy_from_slice(&1u64.to_le_bytes());
    let cube = SpliceCubeInfo {
        cell_size: 24,
        ndims: 1,
        dim_kind: &[2],
        dim_leaf: &[0],
        ndist_refs: 0,
        bin_meas: 0,
        dist_leaf: &[],
    };
    let cmap = [10u32, 20u32];
    let rctx = SpliceRemapCtx {
        ncols: 1,
        code_maps: &[Some(&cmap)],
        map_identity: &[false],
        derived_codes: [None, None],
    };
    let mut dist_append = Vec::new();
    splice_cells_in_place(
        &mut cell,
        1,
        &cube,
        &[],
        0,
        0,
        &mut dist_append,
        Some(&rctx),
    )
    .expect("remap ok");
    assert_eq!(u64::from_le_bytes(cell[16..24].try_into().unwrap()), 20);
    cell[16..24].copy_from_slice(&99u64.to_le_bytes());
    assert!(matches!(
        splice_cells_in_place(
            &mut cell,
            1,
            &cube,
            &[],
            0,
            0,
            &mut dist_append,
            Some(&rctx)
        ),
        Err(SpliceCellErr::MissingDictCode { .. })
    ));

    let mut budget = PreaggBudgetState::new(1024);
    budget.add_granule(100_000, 1000, 4);
    assert!(budget.fits(false, 2000));
    budget.record_use(false, false, 2000);
    assert_eq!(budget.used[0], 2000);
    let dlst =
        assemble_derived_list_wire([0u8; 168], Some(b"x > 0"), &[b"DICT"], b"PAG2").expect("dlst");
    assert!(dlst.len() > 168);

    let mut exc: ExcRaw = [0; 16];
    exc[0..4].copy_from_slice(&0u32.to_le_bytes());
    exc[4..6].copy_from_slice(&3u16.to_le_bytes());
    let mut rz: RangeZoneRaw = [0; 48];
    rz[0..4].copy_from_slice(&0u32.to_le_bytes());
    let in_meta = [EmitInPartMeta {
        ngranules: 1,
        zones: &[[7u8; 24]],
        excs: &[exc],
        rzs: &[rz],
        tstride_sec: None,
    }];
    let out_meta = [EmitOutGranMeta {
        is_pass: true,
        src_part: 0,
        src_g: 0,
        gd_flags: 1,
        gd_nrows: 10,
        zones: &[],
        excs: &[],
        rzs: &[],
        tstrides: &[],
        vers: &[],
    }];
    let asm = assemble_emit_granule_meta(&in_meta, &out_meta, 1, false);
    assert_eq!(asm.zones.len(), 1);
    assert_eq!(asm.excs.len(), 1);
    assert_eq!(asm.rzs.len(), 1);
    assert!(point_leaf_has_exception(&[&[exc]], &[(true, 0, 0, &[])], 3));
    assert!(!point_leaf_has_exception(
        &[&[exc]],
        &[(true, 0, 0, &[])],
        4
    ));
    let _unused: (ZoneRaw, TStrideRaw, RowVerRaw) = ([0; 24], [0; 16], [0; 8]);
}
