#![forbid(unsafe_code)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Durable `TransformLog` (`TRMR` / `TRME` v1..v2 + bit-58 per-column lineage
//! digests / `TRMC` corrections) write, multi-hop resolution, `DerivedLedger` &
//! `sift-f2-scope-store::LineageLog` handoffs, `TransformRootCache`, pruning,
//! and corruption rejection tests on `ShadowDisk`.

use std::collections::HashSet;
use std::sync::Arc;

use sift_f2_compact::{
    CompactLineageView, CompactResult, CorrRowBuf, HybClassItem, HybridDictPlan, HybridOutGran,
    SIFT_CLNG_GRAN_COL_LINEAGE, SIFT_CLNG_GRANULE_MAP, SIFT_CLNG_WHOLE_PARTS, TransformDraft,
    TransformRootCache, TransformRootData, append_transform_drafts, build_folded_granule_state,
    digest_rowbuf_cols, match_col_lineage, prune_transform_log, read_transform_event,
    read_transform_root, resolve_preagg_lineage, to_scope_lineage_log, verify_transform_log,
};
use sift_f2_derived::{DerivedLedger, DerivedRecord, PartDesc};
use sift_f2_fsm::FsmHorizons;
use sift_f2_l0::{Cell, PartSpec, RowBuf};
use sift_f2_manifest::{
    CheckOptions, ManifestEngine, SiftManifestScopeRef, SiftPartDesc, check_manifest,
};
use sift_f2_wire::caps::{
    SIFT_COMPAT_PART_TAIL, SIFT_F2_FMT_2_5, SiftAmKind, SiftDerivedLinkEntry,
};
use sift_f2_wire::transform_log::{
    SIFT_TRANSFORM_EVENT_MAGIC, SIFT_TRANSFORM_ROOT_MAGIC, SIFT_TRANSFORM_VERSION,
    SIFT_TRANSFORM_VERSION_V2, SIFT_XFORM_F_COL_LINEAGE, SIFT_XFORM_F_EXACT_RUNS,
    SIFT_XFORM_STATE_GRAN_FOLD, SiftTransformColDigest, SiftTransformDirEntry, SiftTransformDirHdr,
    SiftTransformOutEntry, SiftTransformRoot, SiftTransformState, TransformEventWire,
    xform_state_pack_cols,
};
use sift_granule::{ColKind, DictKind, GranuleDesc, PartDict};
use sift_host::{RelHandle, ShadowDisk};

fn init_disk() -> (ShadowDisk, RelHandle, FsmHorizons) {
    let disk = ShadowDisk::new();
    let rel = RelHandle::null();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);
    let _ = engine
        .init_relation(
            SiftAmKind::Col,
            SIFT_F2_FMT_2_5,
            SIFT_COMPAT_PART_TAIL,
            0,
            1,
            0,
        )
        .unwrap();
    let horizons = FsmHorizons {
        horizon_xid: 10_000,
        next_xid: 20_000,
        ..FsmHorizons::default()
    };
    (disk, rel, horizons)
}

fn desc(gen_id: u64, nrows: u64, ngranules: u32) -> SiftPartDesc {
    SiftPartDesc {
        part_gen: gen_id,
        nrows,
        ngranules,
        ..SiftPartDesc::default()
    }
}

fn make_dict(col: u16, strs: &[&str]) -> PartDict {
    let mut off = vec![0u32];
    let mut bytes = Vec::new();
    for s in strs {
        bytes.extend_from_slice(s.as_bytes());
        off.push(bytes.len() as u32);
    }
    PartDict {
        col,
        kind: DictKind::Str,
        off,
        bytes,
        fsst: None,
    }
}

#[test]
fn transform_log_multihop_v2_digests_resolve_scope_handoff_and_prune() {
    let (disk, rel, horizons) = init_disk();
    let engine = ManifestEngine::on_shadow_disk(&disk, rel);

    // Build bit-58 per-column content digests for two versions of a granule where col 1 changed.
    let spec = PartSpec::simple(vec![ColKind::Int, ColKind::Str], vec![0]);
    let mut rb_before = RowBuf::new(&spec);
    let mut rb_after = RowBuf::new(&spec);
    for i in 1..=4 {
        let c1 = vec![Cell::int(i), Cell::str_val("old")];
        let c2 = vec![Cell::int(i), Cell::str_val("new")];
        rb_before
            .add_row(i as u64, 2, 0, 0, spec.row_key(&c1, i as u64), &c1, None)
            .unwrap();
        rb_after
            .add_row(i as u64, 2, 0, 0, spec.row_key(&c2, i as u64), &c2, None)
            .unwrap();
    }
    let src_digests = digest_rowbuf_cols(&disk, &rb_before, &spec).unwrap();
    let out_digests = digest_rowbuf_cols(&disk, &rb_after, &spec).unwrap();
    assert_eq!(src_digests[0].hash_lo, out_digests[0].hash_lo);
    assert_ne!(src_digests[1].hash_lo, out_digests[1].hash_lo);

    // Match rewritten granule via bit-58 digests.
    let item = HybClassItem {
        part_idx: 0,
        granule: 0,
        rewrite: true,
        src_nrows: 4,
        src_col_digests: Some(src_digests),
        ..HybClassItem::default()
    };
    let mut out_gran = HybridOutGran {
        is_pass: false,
        has_lineage_src: false,
        has_col_lineage: false,
        src_part: 0,
        src_g: 0,
        col_diff_bloom: 0,
        out_col_digests: Some(out_digests),
        epoch_id: 0,
        gd: GranuleDesc {
            nrows: 4,
            ..GranuleDesc::default()
        },
        key_lo: [0; 40],
        key_hi: [0; 40],
        raw_rec: Vec::new(),
        zones: Vec::new(),
    };
    match_col_lineage(&[item], 0, 0, 2, std::slice::from_mut(&mut out_gran));
    assert!(out_gran.has_col_lineage);
    assert_ne!(out_gran.col_diff_bloom, 0);

    // Hop 1 (TRME v2 + dict remap + TRMC corr): parts [10, 11] -> part 20.
    let dp1 = HybridDictPlan::build(
        0,
        &[
            vec![None, Some(make_dict(1, &["a", "b"]))],
            vec![None, Some(make_dict(1, &["b", "c"]))],
        ],
        2,
    );
    let pass_gran = HybridOutGran {
        is_pass: true,
        has_lineage_src: true,
        has_col_lineage: false,
        src_part: 1,
        src_g: 0,
        col_diff_bloom: 0,
        out_col_digests: None,
        epoch_id: 0,
        gd: GranuleDesc {
            nrows: 4,
            ..GranuleDesc::default()
        },
        key_lo: [0; 40],
        key_hi: [0; 40],
        raw_rec: Vec::new(),
        zones: Vec::new(),
    };
    let mut draft1 = TransformDraft::capture_hybrid(
        1,
        &[desc(10, 4, 1), desc(11, 4, 1)],
        &desc(20, 8, 2),
        &[out_gran, pass_gran],
        Some(&dp1),
        &CompactResult::default(),
        true,
    );
    let mut cbuf = CorrRowBuf::new(true);
    let mut dead = sift_f2_compact::DeadBits::with_granules(1);
    dead.set_dead(0, 0, 4);
    cbuf.capture_dead(&rb_before, 10, 0, &dead);
    draft1.attach_corr_buf(&cbuf);

    let (ref1, root1) = append_transform_drafts(&engine, &[draft1], 1, 2, &horizons).unwrap();
    assert_eq!(root1.dir.len(), 1);
    assert_eq!(root1.find_output(20), Some((0, 0)));
    assert_eq!(verify_transform_log(&engine).unwrap(), 1);

    // Verify TRME v2 + TRMC round-trip on disk.
    let dec1 = read_transform_event(&disk, rel, &root1.dir[0], true).unwrap();
    assert_eq!(dec1.event.hdr.version, SIFT_TRANSFORM_VERSION_V2);
    assert_ne!(dec1.event.hdr.flags & SIFT_XFORM_F_COL_LINEAGE, 0);
    assert_eq!(dec1.event.col_digests.len(), 2);
    assert_eq!(dec1.corrs.as_ref().unwrap().corrs.len(), 1);

    // Hop 2 (TRME v1 concat with dict remap): parts [20, 12] -> part 30.
    let dp2 = HybridDictPlan::build(
        0,
        &[
            vec![None, Some(make_dict(1, &["a", "b", "c"]))],
            vec![None, Some(make_dict(1, &["c", "d"]))],
        ],
        2,
    );
    let g2 = |sp: u16, sg: u32| HybridOutGran {
        is_pass: true,
        has_lineage_src: true,
        has_col_lineage: false,
        src_part: sp,
        src_g: sg,
        col_diff_bloom: 0,
        out_col_digests: None,
        epoch_id: 0,
        gd: GranuleDesc {
            nrows: 4,
            ..GranuleDesc::default()
        },
        key_lo: [0; 40],
        key_hi: [0; 40],
        raw_rec: Vec::new(),
        zones: Vec::new(),
    };
    let draft2 = TransformDraft::capture_hybrid(
        1,
        &[desc(20, 8, 2), desc(12, 4, 1)],
        &desc(30, 12, 3),
        &[g2(0, 0), g2(0, 1), g2(1, 0)],
        Some(&dp2),
        &CompactResult::default(),
        false,
    );
    let (ref2, root2) = append_transform_drafts(&engine, &[draft2], 2, 3, &horizons).unwrap();
    assert_ne!(ref1.header_blk, ref2.header_blk);
    assert_eq!(root2.dir.len(), 2);
    assert_eq!(root2.max_seq_at_version(2), 1);
    assert_eq!(root2.max_seq_at_version(3), 2);

    // Multi-hop backward resolution against DerivedLedger holding base parts {10, 11, 12}!
    let mut prev_ledger = DerivedLedger::default();
    for g in [10u64, 11, 12] {
        prev_ledger.records.push(DerivedRecord {
            link: SiftDerivedLinkEntry {
                src_gen: g,
                ..SiftDerivedLinkEntry::default()
            },
            part: PartDesc::default(),
            granule: 0,
            payload_slice: 0,
            lookup_stamp: Default::default(),
        });
    }
    let view = resolve_preagg_lineage(&disk, rel, &root2, 30, 3, 12, Some(&prev_ledger))
        .unwrap()
        .unwrap();
    assert_eq!(view.sources.len(), 3);
    let src_gens: Vec<u64> = view.sources.iter().map(|s| s.src_gen).collect();
    assert_eq!(src_gens, vec![10, 11, 12]);
    assert_ne!(view.hdr.flags & SIFT_CLNG_WHOLE_PARTS, 0);
    assert_ne!(view.hdr.flags & SIFT_CLNG_GRANULE_MAP, 0);
    assert_eq!(view.grans.len(), 3);
    assert_ne!(view.grans[0].flags & SIFT_CLNG_GRAN_COL_LINEAGE, 0);
    // Composed dict map for part 11 (["b", "c"] -> [1, 2] in part 20 -> [1, 2] in part 30).
    let (map11, unmapped) = view.dict_map(1, 1);
    assert!(!unmapped);
    assert_eq!(map11, Some(&[1u32, 2][..]));
    // Composed dict map for part 12 (["c", "d"] -> [2, 3] in part 30).
    let (map12, unmapped12) = view.dict_map(2, 1);
    assert!(!unmapped12);
    assert_eq!(map12, Some(&[2u32, 3][..]));

    // Round-trip CLNG binary encoding.
    let clng_bytes = view.encode_clng();
    let clng_dec = CompactLineageView::decode_clng(&clng_bytes).unwrap();
    assert_eq!(clng_dec.sources, view.sources);
    assert_eq!(clng_dec.grans, view.grans);

    // Zero-decode scope LineageLog handoff.
    let scope_log = to_scope_lineage_log(&disk, rel, &root2).unwrap();
    assert_eq!(scope_log.events.len(), 2);
    assert_eq!(scope_log.events[0].old_parts.len(), 2);
    assert_eq!(scope_log.events[1].new_parts[0].part_gen, 30);

    // Prune event 1 while keeping event 2 (min_preagg_version = 2 -> keeps manifest_after > 2).
    let mut named = HashSet::new();
    let pruned = prune_transform_log(&engine, &mut named, 2, u64::MAX, &horizons).unwrap();
    assert_eq!(pruned, 1);
    let (_, root_after) = read_transform_root(&engine).unwrap().unwrap();
    assert_eq!(root_after.dir.len(), 1);
    assert_eq!(root_after.dir[0].seq, 2);
    assert_eq!(root_after.dir_hdr.retired_seq, 1);

    // Prune remaining event and verify FSM reclaim + check_manifest cleanly passes!
    let pruned2 = prune_transform_log(&engine, &mut named, u64::MAX, u64::MAX, &horizons).unwrap();
    assert_eq!(pruned2, 1);
    assert!(read_transform_root(&engine).unwrap().is_none());
    engine.fsm().reclaim(&horizons).unwrap();
    check_manifest(
        &disk,
        rel,
        engine.fsm(),
        CheckOptions {
            check_fsm: true,
            check_orphans: true,
        },
    )
    .unwrap();
}

#[test]
fn transform_root_cache_lru_repoint_and_corruption_rejection() {
    let mut cache = TransformRootCache::new(1024);
    let make_root = |seq: u64| {
        Arc::new(TransformRootData {
            root: SiftTransformRoot {
                magic: SIFT_TRANSFORM_ROOT_MAGIC,
                version: SIFT_TRANSFORM_VERSION,
                next_seq: seq + 1,
                first_seq: 1,
                last_seq: seq,
                ..SiftTransformRoot::default()
            },
            dir_hdr: SiftTransformDirHdr {
                ndir: 1,
                nout_idx: 1,
                retired_seq: 0,
            },
            dir: vec![SiftTransformDirEntry {
                seq,
                event_gen: seq * 10,
                header_blk: 42,
                flags: 0,
                manifest_after: seq,
            }],
            out_idx: vec![SiftTransformOutEntry {
                out_gen: seq * 100,
                dir_idx: 0,
                dst_idx: 0,
            }],
        })
    };
    let sref = |blk: u32, gen_id: u64| SiftManifestScopeRef {
        header_blk: blk,
        scope_ord: 65534,
        flags: 4,
        pad: 0,
        meta_gen: gen_id,
    };

    let r1 = make_root(1);
    cache.install(10, 5, 100, sref(20, 1), Arc::clone(&r1));
    assert!(cache.lookup_dir(10, 5, 100).is_some());
    assert!(cache.lookup_part(10, 20, 1).is_some());
    assert!(cache.lookup_dir(10, 6, 100).is_none());

    // Repoint updates ref without discarding cached Arc.
    cache.repoint(10, &sref(20, 1), &sref(25, 1));
    assert!(cache.lookup_part(10, 25, 1).is_some());

    // Fill cache past 1024 bytes to verify bounded LRU eviction.
    for rel_key in 100..120 {
        cache.install(rel_key, 1, 1, sref(rel_key as u32, 1), make_root(rel_key));
    }
    let st = cache.stats();
    assert!(st.evictions > 0);
    assert!(st.bytes <= 1024);

    // Corruption rejection on TRMR root & TRME v2 & folded GranuleStateSec.
    let good_root = r1.encode().unwrap();
    assert_eq!(TransformRootData::decode(&good_root).unwrap().dir.len(), 1);
    let mut bad_magic = good_root.clone();
    bad_magic[0] ^= 0x55;
    assert!(TransformRootData::decode(&bad_magic).is_err());
    let mut bad_ver = good_root.clone();
    bad_ver[4] = 99;
    assert!(TransformRootData::decode(&bad_ver).is_err());
    assert!(TransformRootData::decode(&good_root[..50]).is_err());

    // Synthesize GranuleStateSec from TRME v2 with SIFT_XFORM_STATE_GRAN_FOLD.
    let ev = TransformEventWire {
        hdr: sift_f2_wire::transform_log::SiftTransformEvent {
            magic: SIFT_TRANSFORM_EVENT_MAGIC,
            version: SIFT_TRANSFORM_VERSION_V2,
            flags: SIFT_XFORM_F_EXACT_RUNS | SIFT_XFORM_F_COL_LINEAGE,
            ..Default::default()
        },
        srcs: vec![sift_f2_wire::transform_log::SiftTransformPart {
            generation: 10,
            rows: 4,
            ngranules: 1,
            ..Default::default()
        }],
        outs: vec![sift_f2_wire::transform_log::SiftTransformPart {
            generation: 20,
            rows: 4,
            ngranules: 1,
            ..Default::default()
        }],
        runs: Vec::new(),
        states: vec![SiftTransformState {
            src_idx: 0,
            granule: 0,
            dv_gen: 7,
            delta_cut: 99,
            delta_hash_lo: 0x04,
            delta_hash_hi: xform_state_pack_cols(0, 1),
            ndead: 0,
            flags: SIFT_XFORM_STATE_GRAN_FOLD,
        }],
        dicts: Vec::new(),
        codes: Vec::new(),
        col_digests: vec![SiftTransformColDigest {
            attnum: 2,
            reserved: [0; 3],
            hash_lo: 0x1111,
            hash_hi: 0x2222,
        }],
    };
    let encoded_ev = ev.encode().unwrap();
    let decoded_ev = TransformEventWire::decode(&encoded_ev).unwrap();
    let gs = build_folded_granule_state(
        &decoded_ev,
        &[sift_f2_compact::CompactLineageSrc {
            src_gen: 10,
            ngranules: 1,
            ..Default::default()
        }],
    )
    .unwrap();
    assert_eq!(gs.entries.len(), 1);
    assert_eq!(gs.cols.len(), 1);
    assert_eq!(gs.cols[0].attnum, 2);
}
