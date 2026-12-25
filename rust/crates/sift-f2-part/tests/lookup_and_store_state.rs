//! Unit tests for safe Rust `sift-f2-part::{lookup, store_state}` modules.

use sift_f2_part::lookup::{
    DerivedHdrErr, DerivedListHdrCheck, RawCubeShape, RouteViewFields, SIFT_DERIVED_LEAF_BASE,
    SIFT_DERIVED_MAGIC, SIFT_DERIVED_VERSION, SIFT_PDIM_DICT32, SIFT_PDIM_INT64,
    SIFT_PDIM_NULLFLAG, SIFT_PREAGG_MAX_DIMS, SIFT_PREAGG_MAX_MEAS, build_raw_cube_dims,
    compute_route_view_hash, cube_has_lookup_out_dim, raw_cube_same_payload, route_find_payload,
    route_plan_folds, sort_preagg_group_cells, validate_derived_list_hdr,
};
use sift_f2_part::store_state::{
    JPATH_CACHE_SLOTS, JpathLocalCache, PredChunkCand, STORE_XACT_MAX, StoreAttField,
    StoreXactLookup, StoreXactSlot, StoreXactTable, compute_att_sig, compute_idx_sig, inval_hits,
    plan_whole_granule_chunks,
};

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

    let (ndims, rleaf, rkind, map) =
        build_raw_cube_dims(3, &out_leaf, &out_kind, 4, 7, 2, 2, 10).expect("raw dims");
    // Prefix sorted: leaves 2, 4 (fk), 5; then raw_dim[0]=10, raw_dim[1]=11; then bypass=7.
    assert_eq!(ndims, 6);
    assert_eq!(&rleaf[..6], &[2, 4, 5, 10, 11, 7]);
    assert_eq!(
        &rkind[..6],
        &[
            SIFT_PDIM_INT64,
            SIFT_PDIM_INT64,
            SIFT_PDIM_INT64,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_DICT32,
            SIFT_PDIM_NULLFLAG
        ]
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
    let mut cells = [
        group_cell(1, 1, &[5]),
        group_cell(2, 0, &[20]),
        group_cell(3, 0, &[-3]),
    ]
    .concat();
    sort_preagg_group_cells(&mut cells, 3, 144);
    let sorted = [
        group_cell(3, 0, &[-3]),
        group_cell(2, 0, &[20]),
        group_cell(1, 1, &[5]),
    ];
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
    assert_eq!(
        validate_derived_list_hdr(&hdr, 236, 4),
        Err(DerivedHdrErr::PreaggOutOfBounds)
    );
    hdr.preagg_off = 176;
    hdr.n_out = 3;
    assert_eq!(
        validate_derived_list_hdr(&hdr, 240, 4),
        Err(DerivedHdrErr::InvalidFields)
    );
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
        StoreXactLookup::NeedsVerify {
            slot,
            handle,
            need_att,
            need_idx,
            ..
        } => {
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
    assert_eq!(
        tbl.find_from(1000 + STORE_XACT_MAX as u32, 1, 1, 0),
        StoreXactLookup::Miss
    );
    tbl.clear();
    assert_eq!(
        tbl.find_from(1001 + STORE_XACT_MAX as u32, 1, 1, 0),
        StoreXactLookup::Miss
    );

    // 64-slot JpathLocalCache ring eviction.
    let mut jc = JpathLocalCache::new();
    for i in 0..(JPATH_CACHE_SLOTS + 3) {
        jc.store(&(i as u64).to_le_bytes(), i % 2 == 0);
    }
    assert_eq!(jc.lookup(&0u64.to_le_bytes()), None);
    assert_eq!(
        jc.lookup(&((JPATH_CACHE_SLOTS + 2) as u64).to_le_bytes()),
        Some(true)
    );

    // Whole-granule chunk planner.
    let cands = [
        PredChunkCand {
            chunk_idx: 1,
            off: 100,
            len: 500,
            eligible: true,
        },
        PredChunkCand {
            chunk_idx: 2,
            off: 20_000,
            len: 500,
            eligible: true,
        },
    ];
    assert_eq!(plan_whole_granule_chunks(&cands, 0, 64, false), None);
    assert_eq!(
        plan_whole_granule_chunks(&cands, 0, 64, true),
        Some(vec![1, 2])
    );
}

#[test]
fn lookup_codecs_dict_raw_cube_and_deps_pool() {
    use sift_f2_part::lookup_codecs::{
        SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_SLOT_BYPASS, SIFT_LOOKUP_RAW_MAGIC,
        SIFT_LOOKUP_RAW_VERSION, encode_pooled_deps_ref, finalize_deps_slot_offsets,
        lookup_dict_decode_validate, lookup_dict_write_wire, lookup_raw_decode_validate,
        order_copied_dims_cells, serialize_deps_string_pool,
    };
    use sift_f2_part::lookup_deps_writer::DepsSlot;

    let (wire, rank) = lookup_dict_write_wire(&[(b"zebra", 0), (b"apple", 1), (b"mango", 2)]);
    assert_eq!(rank, vec![2, 0, 1]);
    let (n, off_pos, str_pos) = lookup_dict_decode_validate(&wire, true).expect("valid dict");
    assert_eq!((n, off_pos, str_pos), (3, 4, 20));

    // Build a valid SEC_LOOKUP_RAW_CUBE section with 1 dict + 16-byte dummy preagg.
    let mut raw = Vec::new();
    let dict_off = 40u32;
    let dict_len = wire.len() as u32;
    let pad = ((8 - ((dict_off as usize + wire.len()) & 7)) & 7) as u32;
    let preagg_off = dict_off + dict_len + pad;
    raw.extend_from_slice(&SIFT_LOOKUP_RAW_MAGIC.to_le_bytes());
    raw.extend_from_slice(&SIFT_LOOKUP_RAW_VERSION.to_le_bytes());
    raw.extend_from_slice(&0u16.to_le_bytes());
    raw.extend_from_slice(&1u32.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&1u16.to_le_bytes());
    raw.extend_from_slice(&dict_off.to_le_bytes());
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&dict_len.to_le_bytes());
    raw.extend_from_slice(&0u32.to_le_bytes());
    raw.extend_from_slice(&preagg_off.to_le_bytes());
    raw.extend_from_slice(&16u32.to_le_bytes());
    raw.extend_from_slice(&wire);
    raw.resize(preagg_off as usize + 16, 0);
    let dec = lookup_raw_decode_validate(&raw).expect("raw cube ok");
    assert_eq!((dec.n_raw, dec.dicts[0].n), (1, 3));

    // Order copied dims: keys and null bits move, the rest of the header stays.
    let mut cells = group_cell(7, 0b10, &[11, 22]);
    let mut df = [0i8; 16];
    df[0] = 1;
    df[1] = 0;
    order_copied_dims_cells(&mut cells, 0, 1, 144, 2, &df);
    assert_eq!(cells, group_cell(7, 0b01, &[22, 11]));

    // Deps pooled ref + string pool + slot relocation.
    let mut rbuf = Vec::new();
    encode_pooled_deps_ref(&mut rbuf, -5, [1, 2, 0, 300]);
    assert!(!rbuf.is_empty());
    let pwire = serialize_deps_string_pool(&[b"foo", b"barbaz"], 101);
    // pad4 = 3 -> pool_off = 104, pool_len = 4 + 3*4 + 9 = 25, trailer = 16 -> total 44.
    assert_eq!(pwire.len(), 3 + 25 + 16);
    let full = DepsSlot {
        nfks: 4,
        nmaps: 2,
        fk_codec: SIFT_LDEP_CODEC_FIXED64,
        map_codec: SIFT_LDEP_CODEC_FIXED64,
        fk_off: 16,
        map_off: 32,
        refs_off: 48,
        refs_len: 12,
        flags: 2,
        ..DepsSlot::default()
    };
    let mut slots = [DepsSlot::default(), full];
    finalize_deps_slot_offsets(&mut slots, 100);
    assert_eq!((slots[0].flags, slots[1].flags), (SIFT_LDEP_SLOT_BYPASS, 2));
    assert_eq!(
        (slots[1].fk_off, slots[1].map_off, slots[1].refs_off),
        (116, 132, 148)
    );
}
