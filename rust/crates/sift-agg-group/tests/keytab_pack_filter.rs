//! Unit tests for safe Rust modules drained into `sift-agg-group`:
//! `keytab_ops`, `pack::inline_pack_*`, and `filter` mask/set helpers.

use sift_agg_group::filter::{
    CachedMaskMatch, bitmap_popcount, filter_mask_subset_consume, find_covering_fold_set,
    find_smallest_parent_set, map_set_key_positions, next_occupied_ctrl,
};
use sift_agg_group::keytab::STR_NULL_LEN;
use sift_agg_group::keytab::compact_inline_upsert_key;
use sift_agg_group::keytab::compact_next_occupied_slot;
use sift_agg_group::keytab::compact_str_find_off;
use sift_agg_group::keytab::compact_str_h32;
use sift_agg_group::keytab::compact_str_probe;
use sift_agg_group::keytab::compact_str_tag;
use sift_agg_group::keytab::compact_strk_slot_key;
use sift_agg_group::keytab::dist_cells_insert_u64;
use sift_agg_group::keytab::dist_cells_next_u64;
use sift_agg_group::keytab::dist_cells_next_wide;
use sift_agg_group::keytab::keytab_hash_key;
use sift_agg_group::keytab::keytab_probe;
use sift_agg_group::keytab::keytab_rehash_slots;
use sift_agg_group::keytab::{HashDict32CompactBatchArgs, hash_dict32_compact_batch};
use sift_agg_group::pack::{inline_pack_get, inline_pack_key, inline_pack_plan};

#[test]
fn keytab_compact_str_and_dist_cell_ops() {
    let h1 = keytab_hash_key(&[11, 22], false, None);
    let h2 = keytab_hash_key(&[11, 22], true, Some(b"hello"));
    let h_null = keytab_hash_key(&[11, 22], true, None);
    assert_ne!(h1, h2);
    assert_ne!(h2, h_null);

    // Build 2 entries of width ew = 5 (3 head + 2 key words)
    let ents = [h1, 0, 0, 11, 22, h2, 123, 5, 11, 22];
    let mut slots = [0u64; 8];
    keytab_rehash_slots(&ents, 5, 2, &mut slots);
    assert_eq!(
        keytab_probe(&slots, &ents, 5, h1, &[11, 22], 0, |_| false),
        Some(0)
    );
    assert_eq!(
        keytab_probe(&slots, &ents, 5, h2, &[11, 22], 5, |p| p == 123),
        Some(1)
    );
    assert_eq!(
        keytab_probe(&slots, &ents, 5, h2, &[11, 22], 5, |_| false),
        None
    );
    assert_eq!(STR_NULL_LEN, u32::MAX);

    // Compact string batch hashing & probing
    assert_eq!(compact_str_h32(0), 1);
    let tag_a = compact_str_tag(b"alpha");
    let tag_b = compact_str_tag(b"beta");
    let dict_bytes = b"alphabeta";
    let dict_off = [0u32, 5, 9];
    let codes = [0u32, 1, 0];
    let mut code_ent = [0u64; 2];
    let mut hashes = [0u64; 3];
    hash_dict32_compact_batch(HashDict32CompactBatchArgs {
        sel: &[0, 1, 2],
        all_valid: false,
        valid: Some(&[0b101]),
        codes: &codes,
        dict_off: &dict_off,
        dict_bytes,
        code_ent: &mut code_ent,
        hashes: &mut hashes,
    });
    assert_eq!(hashes[0], u64::from(tag_a));
    assert_eq!(hashes[1], 0);
    assert_eq!(hashes[2], u64::from(tag_a));
    assert_eq!(code_ent[0], u64::from(tag_a));

    let mut tab = [0u64; 16]; // cap=8, sw=2, cw=1, cshift=32
    let (base, is_empty) = compact_str_probe(&tab, 7, 1, 32, dict_bytes, tag_b, b"beta");
    assert!(is_empty);
    tab[base] = u64::from(tag_b) | (5u64 << 32);
    tab[base + 1] = 4u64 | (1u64 << 32);
    assert_eq!(compact_str_find_off(&tab, 7, 1, 32, tag_b, 5), base);
    assert_eq!(
        compact_str_probe(&tab, 7, 1, 32, dict_bytes, tag_b, b"beta"),
        (base, false)
    );
    assert_eq!(
        compact_next_occupied_slot(&tab, 8, 2, 1, 32, 0),
        Some(base / 2)
    );

    let slot_w = [42u64, 7u64 | (1u64 << 32)];
    assert_eq!(compact_strk_slot_key(&slot_w, 0, 1), (42, false));
    assert_eq!(compact_strk_slot_key(&slot_w, 1, 1), (7, true));

    let (u64s, _) = compact_inline_upsert_key(1, false, true, 99, 0);
    assert_eq!(u64s, [0, 1]);
    let (u64s2, _) = compact_inline_upsert_key(2, true, false, 11, (5u64 << 32) | 22);
    assert_eq!(u64s2, [11, 22]);

    // DistSet cell ops
    let mut cells = [0u64; 16];
    assert!(dist_cells_insert_u64(&mut cells, 100));
    assert!(!dist_cells_insert_u64(&mut cells, 100));
    assert!(dist_cells_insert_u64(&mut cells, 200));
    let mut pos = 0u32;
    let mut got = Vec::new();
    while let Some(v) = dist_cells_next_u64(&cells, true, &mut pos) {
        got.push(v);
    }
    got.sort_unstable();
    assert_eq!(got, vec![0, 100, 200]);
    let mut pos2 = 0u32;
    let mut got_w = Vec::new();
    while let Some(v) = dist_cells_next_wide(&cells, &mut pos2) {
        got_w.push(v);
    }
    got_w.sort_unstable();
    assert_eq!(got_w, vec![100, 200]);
}

#[test]
fn inline_pack_and_filter_set_helpers() {
    let widths = [2u8, 4, 4];
    let mut shifts = [0u8; 3];
    assert!(inline_pack_plan(&widths, &mut shifts));
    assert_eq!(shifts, [0, 16, 48]);
    let mut bad_shifts = [0u8; 2];
    assert!(!inline_pack_plan(&[8u8, 8], &mut bad_shifts));

    let (u64s, h) = inline_pack_key(&widths, &shifts, &[-5, 123_456, 0], 0b100);
    assert_ne!(h, 0);
    assert_eq!(inline_pack_get(2, 0, true, u64s, 0), Some(-5));
    assert_eq!(inline_pack_get(4, 16, true, u64s, 1), Some(123_456));
    assert_eq!(inline_pack_get(4, 48, true, u64s, 2), None);

    let mut fm = [0b1111u64];
    assert_eq!(
        filter_mask_subset_consume(4, &[0b0011], &mut fm),
        CachedMaskMatch::Subset {
            remaining_any: true
        }
    );
    assert_eq!(fm[0], 0b1100);
    assert_eq!(
        filter_mask_subset_consume(4, &[0b1100], &mut fm),
        CachedMaskMatch::Exact {
            remaining_any: false
        }
    );
    assert_eq!(
        filter_mask_subset_consume(4, &[0b0001], &mut fm),
        CachedMaskMatch::Miss
    );

    assert_eq!(bitmap_popcount(&[0b10101, 0b11]), 5);
    assert_eq!(next_occupied_ctrl(&[0x00, 0x00, 0x85, 0x91], 0), Some(2));
    assert_eq!(next_occupied_ctrl(&[0x00, 0x00, 0x85, 0x91], 3), Some(3));
    assert_eq!(next_occupied_ctrl(&[0x00, 0x00], 0), None);

    assert_eq!(find_covering_fold_set(&[0b01, 0b11, 0b10]), Some(1));
    assert_eq!(find_covering_fold_set(&[0b01, 0b10]), None);
    assert_eq!(
        find_smallest_parent_set(
            0b01,
            &[0b11, 0b111, 0b01],
            &[50, 10, 5],
            &[true, true, false]
        ),
        Some(1)
    );
    let mut pos_out = [-1i32; 2];
    map_set_key_positions(&[10, 20, 30], &[30, 10], &mut pos_out);
    assert_eq!(pos_out, [2, 0]);
}
