//! Unit tests for safe Rust `sift-f2-part::{lookup, store_state}` modules.

use sift_f2_part::lookup::{
    DerivedHdrErr, DerivedListHdrCheck, RawCubeShape, RouteViewFields, SIFT_DERIVED_LEAF_BASE, SIFT_DERIVED_MAGIC,
    SIFT_DERIVED_VERSION, SIFT_PDIM_DICT32, SIFT_PDIM_INT64, SIFT_PDIM_NULLFLAG, SIFT_PREAGG_MAX_DIMS,
    SIFT_PREAGG_MAX_MEAS, build_raw_cube_dims, compute_route_view_hash, cube_has_lookup_out_dim, raw_cube_same_payload,
    route_find_payload, route_plan_folds, sort_preagg_group_cells, validate_derived_list_hdr,
};
use sift_f2_part::store::state::JPATH_CACHE_SLOTS;
use sift_f2_part::store::state::JpathLocalCache;
use sift_f2_part::store::state::PredChunk;
use sift_f2_part::store::state::STORE_XACT_MAX;
use sift_f2_part::store::state::StoreAttField;
use sift_f2_part::store::state::StoreXactLookup;
use sift_f2_part::store::state::StoreXactSlot;
use sift_f2_part::store::state::StoreXactTable;
use sift_f2_part::store::state::compute_att_sig;
use sift_f2_part::store::state::compute_idx_sig;
use sift_f2_part::store::state::inval_hits;
use sift_f2_part::store::state::plan_whole_granule_chunks;

/// A `SiftPreaggGroupHdr` cell: `row_count`, `dim_null_mask`, then the keys from byte 16.
fn group_cell(rows: u64, mask: u16, keys: &[i64]) -> Vec<u8> {
    let mut cell = vec![0u8; 144];
    cell[..8].copy_from_slice(&rows.to_le_bytes());
    cell[8..10].copy_from_slice(&mask.to_le_bytes());
    for (k, key) in keys.iter().enumerate() {
        cell[16 + 8 * k..24 + 8 * k].copy_from_slice(&key.to_le_bytes());
    }
    cell
}

#[test]
fn raw_cube_dims_payload_and_cell_sort() {
    let mut out_leaf = [0u16; SIFT_PREAGG_MAX_DIMS];
    let mut out_kind = [0u8; SIFT_PREAGG_MAX_DIMS];
    out_leaf[0] = 5;
    out_kind[0] = SIFT_PDIM_INT64;
    out_leaf[1] = 10; // lookup output dim 0 (base_ncols = 10, n_out = 2)
    out_kind[1] = SIFT_PDIM_DICT32;
    out_leaf[2] = 2;
    out_kind[2] = SIFT_PDIM_INT64;
    assert!(cube_has_lookup_out_dim(3, &out_leaf, 10, 2));
    assert!(!cube_has_lookup_out_dim(1, &out_leaf, 10, 2));

    let (ndims, rleaf, rkind, map) = build_raw_cube_dims(3, &out_leaf, &out_kind, 4, 7, 2, 2, 10).expect("raw dims");
    // Prefix sorted: leaves 2, 4 (fk), 5; then raw_dim[0]=10, raw_dim[1]=11; then bypass=7.
    assert_eq!(ndims, 6);
    assert_eq!(&rleaf[..6], &[2, 4, 5, 10, 11, 7]);
    assert_eq!(
        &rkind[..6],
        &[SIFT_PDIM_INT64, SIFT_PDIM_INT64, SIFT_PDIM_INT64, SIFT_PDIM_DICT32, SIFT_PDIM_DICT32, SIFT_PDIM_NULLFLAG]
    );
    assert_eq!(map.fk_dim, 1);
    assert_eq!(map.raw_dim, [3, 4]);
    assert_eq!(map.bypass_dim, 5);
    assert_eq!(map.out_to_raw[0], 2);
    assert_eq!(map.out_to_raw[1], -1);
    assert_eq!(map.out_to_raw[2], 0);

    let mut sa = RawCubeShape {
        ndims: 1,
        nmeasures: 1,
        ndistinct: 0,
        nsketches: 0,
        flags: 0x41,
        bin_meas: 0,
        enum_leaf: 0,
        bin_cut: [0.0, 0.0],
        dim_leaf: [0; SIFT_PREAGG_MAX_DIMS],
        dim_kind: [0; SIFT_PREAGG_MAX_DIMS],
        meas_kind: [0; SIFT_PREAGG_MAX_MEAS],
        meas_leaf: [0; SIFT_PREAGG_MAX_MEAS],
    };
    let mut sb = sa;
    sb.flags = 0x00; // storage-only flags ignored
    assert!(raw_cube_same_payload(&sa, &sb));
    sb.meas_leaf[0] = 9;
    assert!(!raw_cube_same_payload(&sa, &sb));
    sa.dim_leaf[0] = SIFT_DERIVED_LEAF_BASE;
    assert!(cube_has_lookup_out_dim(1, &sa.dim_leaf, 10, 1));

    // Cell sorting by (dim_null_mask, keys): row_count moves with its cell and never orders it.
    let mut cells = [group_cell(1, 1, &[5]), group_cell(2, 0, &[20]), group_cell(3, 0, &[-3])].concat();
    sort_preagg_group_cells(&mut cells, 3, 144);
    let sorted = [group_cell(3, 0, &[-3]), group_cell(2, 0, &[20]), group_cell(1, 1, &[5])];
    assert_eq!(cells, sorted.concat());
}

#[test]
fn route_hash_search_folds_and_derived_hdr_validation() {
    let f = RouteViewFields {
        fk_leaf: 1,
        list_group1: 2,
        bypass_leaf: -1,
        n_out: 1,
        raw_key_leaf: [3, -1],
        out_attnum: [4, 0],
        entity_pk_attnum: 1,
        entity_attr_attnum: 2,
        lk_attr_attnum: 3,
        lk_key_attnum: [4, 0],
    };
    let h1 = compute_route_view_hash(&f, None);
    let h2 = compute_route_view_hash(&f, Some(b"active = true"));
    assert_ne!(h1, h2);
    assert_eq!(route_find_payload(&[10, 20, 30, 40], 30), Some(2));
    assert_eq!(route_find_payload(&[10, 20, 30, 40], 25), None);

    // Leaf 0 has 100/100 live (kept), leaf 1 has 1/10 live (folded), leaf 2 has 4/4 live (<= 2*(2+1)=6, folded).
    let (folds, size) = route_plan_folds(&[100, 1, 4], &[100, 10, 4], 2, 4);
    assert_eq!(folds, vec![false, true, true]);
    assert_eq!(size, 7);

    // Max-leaves cap forces folding newest remaining leaves.
    let (folds2, size2) = route_plan_folds(&[1000, 200, 50], &[1000, 200, 50], 1, 2);
    assert_eq!(folds2, vec![false, true, true]);
    assert_eq!(size2, 251);

    let mut hdr = DerivedListHdrCheck {
        magic: SIFT_DERIVED_MAGIC,
        version: SIFT_DERIVED_VERSION,
        flags: 0,
        entity_relid: 100,
        entity_jrnl_oid: 101,
        lookup_relid: 200,
        lookup_jrnl_oid: 201,
        fk_leaf: 0,
        list_group1: 1,
        bypass_leaf: -1,
        n_out: 1,
        raw_key_leaf: [1, -1],
        entity_pk_attnum: 1,
        entity_attr_attnum: 2,
        lk_attr_attnum: 3,
        lk_key_attnum0: 4,
        preagg_off: 176,
        preagg_len: 64,
    };
    assert_eq!(validate_derived_list_hdr(&hdr, 240, 4), Ok(()));
    hdr.preagg_off = 172; // unaligned
    assert_eq!(validate_derived_list_hdr(&hdr, 236, 4), Err(DerivedHdrErr::PreaggOutOfBounds));
    hdr.preagg_off = 176;
    hdr.n_out = 3;
    assert_eq!(validate_derived_list_hdr(&hdr, 240, 4), Err(DerivedHdrErr::InvalidFields));
}

#[test]
fn store_xact_jpath_cache_and_whole_chunk_planner() {
    assert!(inval_hits(42, 0));
    assert!(inval_hits(42, 42));
    assert!(!inval_hits(42, 99));

    let sig1 = compute_att_sig(&[StoreAttField {
        atttypid: 23,
        atttypmod: -1,
        attcollation: 0,
        attisdropped: false,
        attgenerated: 0,
        name: b"id",
    }]);
    let sig2 = compute_att_sig(&[StoreAttField {
        atttypid: 20,
        atttypmod: -1,
        attcollation: 0,
        attisdropped: false,
        attgenerated: 0,
        name: b"id",
    }]);
    assert_ne!(sig1, sig2);
    assert_eq!(compute_idx_sig(true, &[10, 20], 10, 0), 0);
    assert_ne!(compute_idx_sig(false, &[10, 20], 10, 0), 0);

    let mut tbl = StoreXactTable::new();
    tbl.keep(StoreXactSlot {
        relid: 500,
        relhash: 77,
        subid: 2,
        att_gen: 1,
        idx_gen: 1,
        att_sig: sig1,
        idx_sig: 99,
        is_index: false,
        handle: 0xDEAD,
    });
    assert_eq!(tbl.find_from(500, 1, 1, 0), StoreXactLookup::Hit(0xDEAD));
    // Generation bump triggers NeedsVerify; finish_verify refreshes or drops.
    match tbl.find_from(500, 2, 1, 0) {
        StoreXactLookup::NeedsVerify { slot, handle, need_att, need_idx, .. } => {
            assert_eq!(handle, 0xDEAD);
            assert!(need_att && !need_idx);
            assert_eq!(tbl.finish_verify(slot, handle, 2, 1, false), Some(0xDEAD));
        }
        other => panic!("expected NeedsVerify, got {other:?}"),
    }
    assert_eq!(tbl.find_from(500, 2, 1, 0), StoreXactLookup::Hit(0xDEAD));
    tbl.on_subxact_end(true, 2, 1);
    assert_eq!(tbl.find_from(500, 2, 1, 0), StoreXactLookup::Hit(0xDEAD));
    tbl.on_subxact_end(false, 1, 0);
    assert_eq!(tbl.find_from(500, 2, 1, 0), StoreXactLookup::Miss);

    for i in 0..(STORE_XACT_MAX + 2) {
        tbl.keep(StoreXactSlot {
            relid: 1000 + i as u32,
            relhash: 10 + i as u32,
            subid: 1,
            att_gen: 1,
            idx_gen: 1,
            att_sig: 0,
            idx_sig: 0,
            is_index: true,
            handle: i + 1,
        });
    }
    tbl.invalidate(10 + STORE_XACT_MAX as u32);
    assert_eq!(tbl.find_from(1000 + STORE_XACT_MAX as u32, 1, 1, 0), StoreXactLookup::Miss);
    tbl.clear();
    assert_eq!(tbl.find_from(1001 + STORE_XACT_MAX as u32, 1, 1, 0), StoreXactLookup::Miss);

    // 64-slot JpathLocalCache ring eviction.
    let mut jc = JpathLocalCache::new();
    for i in 0..(JPATH_CACHE_SLOTS + 3) {
        jc.store(&(i as u64).to_le_bytes(), i % 2 == 0);
    }
    assert_eq!(jc.lookup(&0u64.to_le_bytes()), None);
    assert_eq!(jc.lookup(&((JPATH_CACHE_SLOTS + 2) as u64).to_le_bytes()), Some(true));

    // Whole-granule chunk planner.
    let cands = [PredChunk { chunk_idx: 1, off: 100, len: 500 }, PredChunk { chunk_idx: 2, off: 20_000, len: 500 }];
    assert_eq!(plan_whole_granule_chunks(&cands, 0, 64, false), None);
    assert_eq!(plan_whole_granule_chunks(&cands, 0, 64, true), Some(vec![1, 2]));
}

#[test]
fn lookup_payload_ranges_follow_both_stamps_and_physical_slots() {
    use sift_f2_part::lookup::cache::{GranuleChanges, PlanPayloadEntry};
    let stamps = ([1; 16], [2; 16]);
    let mut entry = PlanPayloadEntry::new(10, true, stamps);
    assert_eq!(entry.clean_len(stamps, 0, 0), None);
    entry.changes(stamps, || GranuleChanges::Dirty(vec![128, 1]));
    for start in 0..10 {
        for len in 1..=10 - start {
            let clean = (start..start + len).all(|slot| slot != 7 && slot != 8);
            assert_eq!(entry.clean_len(stamps, start, len), clean.then_some(len));
        }
    }
    assert_eq!(entry.clean_len(stamps, 0, 0), None);
    assert_eq!(entry.clean_len(stamps, u32::MAX, 2), None);
    assert_eq!(entry.clean_len(([3; 16], stamps.1), 0, 1), None);
    let next = (stamps.0, [4; 16]);
    assert_eq!(entry.clean_len(next, 0, 1), None);
    entry.changes(next, || GranuleChanges::Clean);
    assert_eq!(entry.clean_len(next, 0, 0), Some(10));
    assert_eq!(entry.clean_len(next, 1, 0), None);
    entry.changes(stamps, || GranuleChanges::Unknown);
    assert_eq!(entry.clean_len(stamps, 0, 1), None);
}
