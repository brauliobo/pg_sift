//! Unit tests for safe algorithms (`proj_algo`, `scan_algo`,
//! `stage_slice`, `gbuf_algo`, `l0_stage_algo`, `delvec_algo`, `p1_observe`, `rowbuf_algo`).

use core::cmp::Ordering;

use sift_f2_l0::delvec::{SIFT_DV_BITMAP_BYTES, SIFT_DV_DELTA_MAGIC, SIFT_DV_DELTA_MAGIC32};
use sift_f2_l0::delvec_algo::{
    DV_KIND_ALL_DEAD, DV_KIND_ARRAY16, DV_KIND_BITMAP, DvDecodeErr, dv_decode_delta_chunk_hdr,
    dv_decode_delta_chunk_rows, dv_decode_granule_rows, dv_decode_granule_xmax,
    dv_gran_merge_union,
};
use sift_f2_l0::gbuf_algo::{
    DvDescSnap, dv_cov_granule_clean, dv_cov_matches, dv_desc_is_older, dv_part_takes_delta,
    tid_ht_build, tid_ht_cap, tid_row_next_hashed, tid_row_next_sorted, tids_are_sorted,
};
use sift_f2_l0::l0_stage_algo::{
    STAGE_TID_EMPTY, STAGE_TID_TOMB, del_htab_cap, del_htab_find, del_htab_rebuild,
    del_htab_remove, stage_part_htab_cap, stage_part_htab_fill, stage_part_htab_find,
    stage_tid_htab_find_exact, stage_tid_htab_find_insert, stage_tid_htab_has,
    stage_tid_htab_last_row,
};
use sift_f2_l0::p1_observe::{
    dict_hash_lookup, fast_str_slot, hll_add, hll_estimate, observe_f8_reservoir, observe_int_col,
    scan_key_presence, tags_have_exc, xorshift64,
};
use sift_f2_l0::proj_algo::{
    next_window_bounds, proj_carried_sort_unique, proj_cell_hdr, proj_cell_hdr_decode,
    proj_heap_build, proj_heap_sift_down, proj_leaves_unique, proj_mark_read_columns,
    proj_oid_fixed_orderable, win_width, window_rows, window_use_point_decode,
};
use sift_f2_l0::rowbuf_algo::{
    apply_perm_copy, build_generic_perm, build_int_keyed_perm, cmp_nulls, first_key_image_int,
    gather_elem_spans, is_already_ordered, plan_and_rewrite_estart, trailing_sub_run_start,
};
use sift_f2_l0::scan_algo::{
    TopNBound, ZONE_FLAG_FLOAT, ZONE_FLAG_HAS_NAN, ZONE_FLAG_NONE, active_bitmap_init,
    active_rows_sparse, bound_excludes, coalesce_prefetch_pages, eq_pass_selectivity,
    f64_order_i64, first_reaching_partition, last_overlapping_partition, part_skipped_bsearch,
    scan_bitmap_answers, subtract_dead_mask, time_stride_prune, zone_ordered_range,
};
use sift_f2_l0::stage_slice::{
    STAGE_ENC_CONST, STAGE_ENC_U8, STAGE_ENC_U16, all_rows_frozen, is_group_empty,
    scan_child_col_stats, scan_top_col_flags, stage_del_hash_fill, stage_del_hash_probe,
    stage_del_hash_size, stage_find_split_perm, write_child_ints, write_child_str_lens,
    write_compact_ints, write_compact_u32s, write_group_counts, write_stage_dels,
    write_top_col_meta, write_xmin_cmin,
};
use sift_f2_l0::wire::{
    INVALID_BLOCK_NO, SIFT_BOUND_BYTES, SIFT_KEY_DESC, SIFT_KEY_NULLS_FIRST, fmix64,
};

#[test]
fn proj_algo_window_heap_and_validation() {
    let iv = [1, 5, 10, 20, 30, 40];
    let nv = [false, true, false, false, false, false];
    let tv = [0, 0, 0, 0, 1, 0];
    assert_eq!(window_rows(&iv, &nv, &tv, 8, 25), (2, 5));
    assert_eq!(window_rows(&iv, &nv, &tv, 100, 200), (4, 5));

    assert_eq!(win_width(0, 4096), 64);
    assert_eq!(win_width(3, 4096), 512);
    assert_eq!(win_width(4, 4096), 4096);
    assert_eq!(next_window_bounds(false, 0, 0, 1000, 0), (0, 64));
    assert_eq!(next_window_bounds(true, 100, 100, 1000, 1), (0, 100));
    assert!(window_use_point_decode(0, 64, 1000));
    assert!(!window_use_point_decode(0, 1000, 1000));

    let mut k0 = [0u8; SIFT_BOUND_BYTES];
    let mut k1 = [0u8; SIFT_BOUND_BYTES];
    let mut k2 = [0u8; SIFT_BOUND_BYTES];
    k0[0] = 30;
    k1[0] = 10;
    k2[0] = 10;
    let keys = [k0, k1, k2];
    let tids = [100u64, 50, 25];
    let mut heap = [0, 1, 2];
    proj_heap_build(&mut heap, &keys, &tids);
    assert_eq!(heap[0], 2);
    heap[0] = heap[2];
    proj_heap_sift_down(&mut heap[..2], &keys, &tids, 0);
    assert_eq!(heap[0], 1);

    let mut pairs = [(30, 0), (10, 1), (20, 2)];
    assert!(proj_carried_sort_unique(&mut pairs));
    assert_eq!(pairs, [(10, 1), (20, 2), (30, 0)]);
    let mut dup = [(10, 0), (10, 1)];
    assert!(!proj_carried_sort_unique(&mut dup));

    let mut want = [false; 5];
    proj_mark_read_columns(&[1], Some(&[-1, -1, 0, 0, -1]), &mut want);
    assert_eq!(want, [true, true, true, true, false]);

    assert!(proj_leaves_unique(&[1, 2], &[3, 4]));
    assert!(!proj_leaves_unique(&[1, 2], &[2, 4]));
    assert_eq!(proj_oid_fixed_orderable(23), Some(true));
    assert_eq!(proj_oid_fixed_orderable(25), None);
    assert_eq!(proj_oid_fixed_orderable(9999), Some(false));
    assert_eq!(proj_cell_hdr_decode(proj_cell_hdr(true, 5)), (true, 5));
}

#[test]
fn scan_algo_bounds_bitmaps_strides_and_partitions() {
    assert!(f64_order_i64(f64::NEG_INFINITY) < f64_order_i64(-1.0));
    assert_eq!(f64_order_i64(-0.0), f64_order_i64(0.0));
    assert!(f64_order_i64(f64::INFINITY) < f64_order_i64(f64::NAN));
    assert_eq!(zone_ordered_range(0, 10, ZONE_FLAG_NONE), None);
    let (flo, fhi) = zone_ordered_range(
        (-2.5f64).to_bits(),
        3.5f64.to_bits(),
        ZONE_FLAG_FLOAT | ZONE_FLAG_HAS_NAN,
    )
    .expect("float zone");
    assert_eq!(flo, f64_order_i64(-2.5));
    assert_eq!(fhi, i64::MAX);

    let b = TopNBound {
        active: true,
        desc: false,
        nulls_first: false,
        ties: false,
        worst_null: false,
        value: 50,
    };
    assert!(bound_excludes(&b, 50, 100, 0, 0, false));
    assert!(!bound_excludes(&b, 50, 100, 0, 0, true));
    assert!(!bound_excludes(&b, 49, 100, 0, 0, false));

    let mut active = [0u64; 16];
    active_bitmap_init(None, 130, &mut active);
    assert_eq!(active[0], u64::MAX);
    assert_eq!(active[1], u64::MAX);
    assert_eq!(active[2], 0b11);
    let dead = [u64::MAX, u64::MAX, 0b01];
    assert_eq!(subtract_dead_mask(&mut active, &dead, 3), 1);

    let mut rows = [0u16; 16];
    assert_eq!(active_rows_sparse(&active, 1, 130, &mut rows), 1);
    assert_eq!(rows[0], 129);

    let mut s_act = [u64::MAX; 8];
    let pruned = time_stride_prune(&[(10, 20), (30, 40)], 25, 35, &mut s_act);
    assert_eq!(pruned, 1);
    assert_eq!(s_act[0..4], [0; 4]);
    assert_eq!(s_act[4..8], [u64::MAX; 4]);

    let mut pages = [0u64; 16];
    let np = coalesce_prefetch_pages(&[(10, 11), (13, 14), (30, 30)], 2, &mut pages);
    assert_eq!(&pages[..np], &[10, 11, 12, 13, 14, 30]);

    assert!((eq_pass_selectivity(&[(10, 19, 0), (15, 29, 0)]) - 0.05).abs() < 1e-9);
    assert!(part_skipped_bsearch(&[1, 5, 9], 5));
    assert!(!part_skipped_bsearch(&[1, 5, 9], 6));

    let mut p0_lo = [0u8; SIFT_BOUND_BYTES];
    let mut p0_hi = [0u8; SIFT_BOUND_BYTES];
    let mut p1_hi = [0u8; SIFT_BOUND_BYTES];
    p0_lo[0] = 1;
    p0_hi[0] = 10;
    p1_hi[0] = 0; // +inf
    let bounds = [(p0_lo, p0_hi), (p0_hi, p1_hi)];
    let mut q = [0u8; SIFT_BOUND_BYTES];
    q[0] = 10;
    assert_eq!(
        first_reaching_partition(2, Some(&q), |i| (&bounds[i].0, &bounds[i].1)),
        1
    );
    assert_eq!(
        last_overlapping_partition(2, 0, Some(&q), |i| (&bounds[i].0, &bounds[i].1)),
        0
    );
    assert!(scan_bitmap_answers(
        true,
        0,
        false,
        true,
        false,
        false,
        &[true, true]
    ));
    assert!(!scan_bitmap_answers(
        true,
        0,
        false,
        true,
        false,
        false,
        &[true, false]
    ));
}

#[test]
fn stage_slice_and_gbuf_algo_roundtrip() {
    let mut out = Vec::new();
    write_compact_u32s(&[7, 7, 7], None, None, 0, 3, &mut out);
    assert_eq!(out[0], STAGE_ENC_CONST);
    out.clear();
    write_compact_ints(&[100, 105, 102], None, Some(&[2, 0, 1]), 0, 3, &mut out);
    assert_eq!(out[0], STAGE_ENC_U8);
    out.clear();
    write_compact_u32s(&[10, 300], None, None, 0, 2, &mut out);
    assert_eq!(out[0], STAGE_ENC_U16);

    let (fl, an, av, ht, hx) =
        scan_top_col_flags(&[false, true], &[0, 2], Some(&[0, 4]), None, 0, 2, false);
    assert!(!an && !av && ht && hx && fl != 0);
    out.clear();
    write_top_col_meta(&[false, true], &[0, 2], None, 0, 2, an, av, ht, &mut out);
    assert_eq!(out, vec![0, 1, 0, 2]);

    let estart = [0u32, 2, 2, 4];
    let perm = [2i32, 0, 1];
    let st = scan_child_col_stats(
        &estart,
        &perm,
        0,
        3,
        &[false; 4],
        &[0; 4],
        None,
        Some(&[10, 20, 30, 40]),
        None,
    );
    assert_eq!(st.nvals, 4);
    assert_eq!((st.min_i, st.max_i), (10, 40));
    out.clear();
    write_child_ints(
        &estart,
        &perm,
        0,
        3,
        &[false; 4],
        &[10, 20, 30, 40],
        &st,
        &mut out,
    );
    assert!(!out.is_empty());

    let st_l = scan_child_col_stats(
        &estart,
        &perm,
        0,
        3,
        &[false; 4],
        &[0; 4],
        None,
        None,
        Some(&[3, 5, 3, 9]),
    );
    out.clear();
    write_child_str_lens(
        &estart,
        &perm,
        0,
        3,
        &[false; 4],
        &[3, 5, 3, 9],
        &st_l,
        &mut out,
    );
    assert!(!out.is_empty());

    assert!(all_rows_frozen(&[2, 2], &[0, 0], None, 0, 2, 2));
    assert!(!all_rows_frozen(&[2, 3], &[0, 0], None, 0, 2, 2));
    out.clear();
    write_xmin_cmin(&[10, 20], &[1, 2], Some(&[1, 0]), 0, 2, &mut out);
    assert_eq!(out.len(), 16);
    assert!(!is_group_empty(&estart, Some(&perm), 0, 3));
    out.clear();
    write_group_counts(&estart, Some(&perm), 0, 3, &mut out);
    assert!(!out.is_empty());
    out.clear();
    write_stage_dels(&[(10, 5, 1), (12, 6, 2)], 10, &mut out);
    assert_eq!(out.len(), 4 + 24);

    let tids = [11u64, 42, 99, 7];
    let sz = stage_del_hash_size(tids.len());
    let mut slots = vec![0u32; sz];
    stage_del_hash_fill(&mut slots, tids.len(), |i| tids[i]);
    assert_eq!(
        stage_del_hash_probe(&slots, sz - 1, 99, |i| tids[i]),
        Some(2)
    );
    assert_eq!(stage_del_hash_probe(&slots, sz - 1, 123, |i| tids[i]), None);

    let mut ks = [[0u8; SIFT_BOUND_BYTES]; 3];
    ks[0][0] = 30;
    ks[1][0] = 10;
    ks[2][0] = 20;
    let mut bound = [0u8; SIFT_BOUND_BYTES];
    bound[0] = 20;
    assert_eq!(stage_find_split_perm(&ks, &[1, 2, 0], 0, 3, &bound), 1);

    assert!(!tids_are_sorted(&tids));
    assert!(tids_are_sorted(&[1, 2, 2, 9]));
    let sorted = [10u64, 20, 20, 30];
    assert_eq!(tid_row_next_sorted(&sorted, 20, -1), 1);
    assert_eq!(tid_row_next_sorted(&sorted, 20, 1), 2);
    assert_eq!(tid_row_next_sorted(&sorted, 20, 2), -1);

    let cap = tid_ht_cap(tids.len());
    let mut ht = vec![0u16; cap];
    tid_ht_build(&tids, &mut ht);
    assert_eq!(tid_row_next_hashed(&tids, &ht, (cap - 1) as u32, 42, -1), 1);
    assert_eq!(tid_row_next_hashed(&tids, &ht, (cap - 1) as u32, 42, 1), -1);

    let d1 = DvDescSnap {
        dv_gen: 1,
        dv_blk: 5,
        dv_nblocks: 2,
        ndead: 10,
        flags: 0,
    };
    let d2 = DvDescSnap {
        dv_gen: 2,
        dv_blk: 6,
        dv_nblocks: 2,
        ndead: 10,
        flags: 1,
    };
    assert!(dv_part_takes_delta(&d1, 1));
    assert!(!dv_part_takes_delta(&d2, 1));
    assert!(dv_desc_is_older(&d1, &d2));
    assert!(!dv_desc_is_older(&d2, &d1));
    let no_dv = DvDescSnap {
        dv_gen: 2,
        dv_blk: INVALID_BLOCK_NO,
        dv_nblocks: 0,
        ndead: 0,
        flags: 0,
    };
    assert!(dv_desc_is_older(&no_dv, &d2));
    assert!(dv_cov_granule_clean(&[0b1010u64], 0));
    assert!(!dv_cov_granule_clean(&[0b1010u64], 1));
    assert!(dv_cov_matches(true, 7, 3, 9, 7, 3, 9, true));
    assert!(!dv_cov_matches(true, 7, 3, 8, 7, 3, 9, true));
}

#[test]
fn l0_stage_delvec_p1_and_rowbuf_algorithms() {
    // Delete hash table backward-shift removal
    let tids: Vec<u64> = (1..=32).map(|x| x * 17).collect();
    let cap = del_htab_cap(tids.len() as u32) as usize;
    let mut htab = vec![0u32; cap];
    del_htab_rebuild(&mut htab, tids.len(), |i| tids[i]);
    for (i, &t) in tids.iter().enumerate() {
        assert_eq!(del_htab_find(&htab, t, |idx| tids[idx]), i as i32);
    }
    for i in (0..tids.len()).step_by(2) {
        assert!(del_htab_remove(&mut htab, i, |idx| tids[idx]));
    }
    for (i, &t) in tids.iter().enumerate() {
        let got = del_htab_find(&htab, t, |idx| tids[idx]);
        assert_eq!(got, if i % 2 == 0 { -1 } else { i as i32 });
    }

    // Stage TID & partition hash tables
    let mut tslots = vec![(0u64, STAGE_TID_EMPTY, 0u32); 64];
    let (h1, e1) = stage_tid_htab_find_insert(64, 500, |i| tslots[i].1);
    assert!(e1);
    tslots[h1] = (500, 1, 2);
    let (h2, _) = stage_tid_htab_find_insert(64, 500, |i| tslots[i].1);
    tslots[h2] = (500, 1, 9);
    let (h3, _) = stage_tid_htab_find_insert(64, 500, |i| tslots[i].1);
    tslots[h3] = (500, STAGE_TID_TOMB, 0);
    assert!(stage_tid_htab_has(64, 500, |i| (tslots[i].0, tslots[i].1)));
    assert_eq!(
        stage_tid_htab_find_exact(64, 500, 1, 9, |i| tslots[i]),
        Some(h2)
    );
    assert_eq!(
        stage_tid_htab_last_row(64, 500, |i| tslots[i]),
        Some((1, 9))
    );

    let pcap = stage_part_htab_cap(2) as usize;
    let mut pht = vec![0u32; pcap];
    let lo0 = [1u8; SIFT_BOUND_BYTES];
    let hi0 = [2u8; SIFT_BOUND_BYTES];
    let parts = [(10u64, lo0, hi0), (20u64, hi0, [0u8; SIFT_BOUND_BYTES])];
    stage_part_htab_fill(&mut pht, parts.len(), |i| parts[i].0);
    assert_eq!(
        stage_part_htab_find(&pht, 10, &lo0, &hi0, |i| (
            parts[i].0,
            &parts[i].1,
            &parts[i].2
        )),
        Some(0)
    );

    // Delvec merge-union, granule row/xmax decode, delta chunk header
    let mut out_r = [0u16; 8];
    let mut out_x = [(0u32, 0u32); 8];
    let k = dv_gran_merge_union(
        &[1, 4, 9],
        &[(10, 1), (11, 2), (12, 3)],
        &[2, 4, 10],
        &[(20, 1), (21, 2), (22, 3)],
        &mut out_r,
        &mut out_x,
    );
    assert_eq!(&out_r[..k], &[1, 2, 4, 9, 10]);
    assert_eq!(out_x[2], (11, 2)); // keeps `g` on tie

    let mut rows_ad = [0u16; 4];
    dv_decode_granule_rows(&[], DV_KIND_ALL_DEAD, 0, 4, 4, &mut rows_ad).expect("all dead");
    assert_eq!(rows_ad, [0, 1, 2, 3]);
    let mut a16 = Vec::new();
    for v in [2u16, 7u16] {
        a16.extend_from_slice(&v.to_ne_bytes());
    }
    let mut rows_a16 = [0u16; 2];
    dv_decode_granule_rows(&a16, DV_KIND_ARRAY16, 0, 2, 10, &mut rows_a16).expect("array16");
    assert_eq!(rows_a16, [2, 7]);
    let mut bm = vec![0u8; SIFT_DV_BITMAP_BYTES];
    bm[0] = 0b0010_0100; // rows 2 and 5
    let mut rows_bm = [0u16; 2];
    dv_decode_granule_rows(&bm, DV_KIND_BITMAP, 0, 2, 10, &mut rows_bm).expect("bitmap");
    assert_eq!(rows_bm, [2, 5]);

    // RLE palette xmax decode (non-zero offset; offset 0 means absent xmax)
    let mut pal = vec![0u8; 4];
    pal.extend_from_slice(&2u16.to_ne_bytes());
    pal.extend_from_slice(&0u16.to_ne_bytes());
    pal.extend_from_slice(&100u32.to_ne_bytes());
    pal.extend_from_slice(&1u32.to_ne_bytes());
    pal.extend_from_slice(&200u32.to_ne_bytes());
    pal.extend_from_slice(&2u32.to_ne_bytes());
    pal.extend_from_slice(&[1u8, 0u8, 1u8]);
    let mut xout = [(0u32, 0u32); 3];
    dv_decode_granule_xmax(&pal, 4, false, true, 3, &mut xout).expect("rle xmax");
    assert_eq!(xout, [(200, 2), (100, 1), (200, 2)]);
    assert_eq!(
        dv_decode_granule_xmax(&[0u8; 6], 4, false, true, 1, &mut xout[..1]),
        Err(DvDecodeErr::PalOob)
    );

    // Delta chunk headers (16-bit: magic, granule_id, nmarks; 32-bit: magic, nmarks, granule_id)
    let mut hdr16 = Vec::new();
    hdr16.extend_from_slice(&SIFT_DV_DELTA_MAGIC.to_ne_bytes());
    hdr16.extend_from_slice(&5u16.to_ne_bytes());
    hdr16.extend_from_slice(&2u16.to_ne_bytes());
    hdr16.extend_from_slice(&0u16.to_ne_bytes());
    hdr16.extend_from_slice(&77u32.to_ne_bytes());
    hdr16.extend_from_slice(&3u32.to_ne_bytes());
    let p16 = dv_decode_delta_chunk_hdr(&hdr16).expect("hdr16");
    assert_eq!(
        (p16.granule_id, p16.nmarks, p16.hdr_bytes, p16.total_bytes),
        (5, 2, 16, 20)
    );
    let mut hdr32 = Vec::new();
    hdr32.extend_from_slice(&SIFT_DV_DELTA_MAGIC32.to_ne_bytes());
    hdr32.extend_from_slice(&1u16.to_ne_bytes());
    hdr32.extend_from_slice(&70_000u32.to_ne_bytes());
    hdr32.extend_from_slice(&0u16.to_ne_bytes());
    hdr32.extend_from_slice(&0u16.to_ne_bytes());
    hdr32.extend_from_slice(&88u32.to_ne_bytes());
    hdr32.extend_from_slice(&4u32.to_ne_bytes());
    let p32 = dv_decode_delta_chunk_hdr(&hdr32).expect("hdr32");
    assert_eq!(
        (p32.granule_id, p32.hdr_bytes, p32.total_bytes),
        (70_000, 20, 24)
    );
    assert_eq!(
        dv_decode_delta_chunk_rows(&a16, 2, 10).expect("chunk rows"),
        vec![2, 7]
    );

    // P1 observation & HLL
    let mut hll = [0u64; 64];
    for v in 0..1000u64 {
        hll_add(&mut hll, fmix64(v));
    }
    let est = hll_estimate(&hll);
    assert!(est > 700 && est < 1300, "hll est={est}");
    assert!(fast_str_slot(b"hello world") < 512);
    assert!(fast_str_slot(b"ab") < 512);
    assert!(tags_have_exc(&[0, 0, 1]));
    let mut any_p = false;
    let mut any_a = false;
    scan_key_presence(Some(&[false, true]), None, 2, &mut any_p, &mut any_a);
    assert!(any_p && any_a);
    let mut nn = 0;
    let mut has_r = false;
    let mut mn = 0;
    let mut mx = 0;
    let mut seen_ints = Vec::new();
    observe_int_col(
        &[5, -3, 12],
        Some(&[false, false, true]),
        3,
        &mut nn,
        &mut has_r,
        &mut mn,
        &mut mx,
        &mut [0u64; 64],
        |v| seen_ints.push(v),
    );
    assert_eq!(
        (nn, has_r, mn, mx, seen_ints),
        (2, true, -3, 5, vec![5, -3])
    );
    let mut samp = [0.0f64; 2];
    let mut ns = 0;
    let mut seen_f = 0;
    let mut nn_f = 0;
    let mut prng = 0u64;
    let _ = xorshift64(&mut prng);
    observe_f8_reservoir(
        &[1.0, 2.0, 3.0, 4.0],
        None,
        4,
        &mut samp,
        &mut ns,
        2,
        &mut seen_f,
        &mut nn_f,
        &mut prng,
    );
    assert_eq!((ns, seen_f, nn_f), (2, 4, 4));
    assert_eq!(
        dict_hash_lookup(&[-1, 2, 0, -1], 3, 1, |id| id == 0),
        Some(0)
    );

    // Rowbuf sort/reorder helpers
    assert_eq!(
        cmp_nulls(true, false, SIFT_KEY_NULLS_FIRST as u8),
        Ordering::Less
    );
    assert_eq!(cmp_nulls(true, false, 0), Ordering::Greater);
    assert_eq!(
        first_key_image_int(true, 0, SIFT_KEY_NULLS_FIRST as u8),
        i64::MIN
    );
    assert_eq!(first_key_image_int(false, 10, SIFT_KEY_DESC as u8), !10);
    let mut perm = [0i32; 3];
    let vals = [30i64, 10, 20];
    build_int_keyed_perm(
        &[false; 3],
        &vals,
        0,
        |a, b| vals[a].cmp(&vals[b]),
        &mut perm,
    );
    assert_eq!(perm, [1, 2, 0]);
    let mut gperm = [0i32; 3];
    build_generic_perm(|a, b| vals[a].cmp(&vals[b]), &mut gperm);
    assert_eq!(gperm, [1, 2, 0]);
    assert!(!is_already_ordered(3, |a, b| vals[a].cmp(&vals[b])));
    let mut dst = [0i64; 3];
    apply_perm_copy(&vals, &perm, &mut dst);
    assert_eq!(dst, [10, 20, 30]);

    let mut es = [0u32, 1, 3, 6];
    let (src_s, cnt_s) = plan_and_rewrite_estart(&mut es, &[2, 0, 1]);
    assert_eq!(es, [0, 3, 4, 6]);
    let mut gdst = [0i32; 6];
    gather_elem_spans(&[10, 20, 21, 30, 31, 32], &src_s, &cnt_s, &mut gdst);
    assert_eq!(gdst, [30, 31, 32, 10, 20, 21]);
    assert_eq!(trailing_sub_run_start(&[1, 2, 3, 3], 3), 2);
}

#[test]
fn proj_cursor_state_scan_helpers_and_bulk_del_routing() {
    use sift_f2_l0::del_route::{
        count_unresolved, dv_delta_updated_section_flags, lf_view_raced, part_may_hold_dels,
    };
    use sift_f2_l0::l0_stage_algo::{
        stage_del_run_extent, stage_dels_lower_bound, stage_subxid_runs,
    };
    use sift_f2_l0::proj_algo::{
        ProjCursorState, ProjRunMergeHeap, ProjSpans, proj_merge_lineage_ok, proj_part_reusable,
    };
    use sift_f2_l0::scan_algo::{
        apply_dead_to_live, build_col_has_exc, build_keyp_from_rowbuf, collect_payload_chunks,
        collect_pred_chunks, collect_unloaded_leaf_chunks, compute_deferred_active_mask,
        expand_point_cand_spans, filter_pdel_from_masks, filter_pdel_live_only, price_filter_prior,
        slab_batch_page_has_overlap, slab_href_any_wanted, sparse_pred_eval_order,
        split_residual_verdicts,
    };

    // ProjSpans forward and reverse
    let mut sp = ProjSpans::whole(5);
    sp.set(&[[1, 3], [4, 5]], 5);
    assert_eq!(sp.skipped(), 2);
    assert_eq!(sp.next_granule(), Some(1));
    assert_eq!(sp.next_granule(), Some(2));
    assert_eq!(sp.next_granule(), Some(4));
    assert_eq!(sp.next_granule(), None);
    sp.reverse();
    assert_eq!(sp.prev_granule(), Some(4));
    assert_eq!(sp.prev_granule(), Some(2));
    assert_eq!(sp.prev_granule(), Some(1));
    assert_eq!(sp.prev_granule(), None);

    // ProjCursorState progressive windowing
    let mut cs = ProjCursorState::new(3, false);
    cs.progressive = true;
    assert!(cs.needs_new_granule());
    assert_eq!(cs.next_granule_to_open(), Some(0));
    cs.note_granule_opened(0, 200);
    let (lo, hi, pt) = cs.begin_next_window();
    assert_eq!((lo, hi, pt), (0, 64, true));
    cs.note_window_loaded(lo, hi, pt, 64);
    assert_eq!(cs.step_row(), Some((0, 0)));
    assert_eq!(cs.step_row(), Some((1, 1)));

    // ProjRunMergeHeap
    let mut mh = ProjRunMergeHeap::with_runs(2);
    let mut ka = [0u8; SIFT_BOUND_BYTES];
    let mut kb = [0u8; SIFT_BOUND_BYTES];
    ka[0] = 20;
    kb[0] = 10;
    mh.push_initial(0, ka, 100);
    mh.push_initial(1, kb, 50);
    mh.build();
    assert_eq!(mh.peek_min(), Some(1));
    mh.pop_head();
    assert_eq!(mh.peek_min(), Some(0));

    assert!(proj_part_reusable(true, false, false, false));
    assert!(!proj_part_reusable(true, true, false, false));
    assert!(proj_merge_lineage_ok(
        true, 2, false, false, 0, 0, true, 1, 10, 10, false, 1, 0
    ));
    assert!(!proj_merge_lineage_ok(
        true, 2, false, false, 0, 0, true, 1, 10, 10, true, 0b10, 0b10
    ));

    // Scan helpers
    assert!(slab_href_any_wanted(
        &[(5u64 << 16) | 1],
        &[5],
        true,
        4u64 << 16,
        6u64 << 16,
        |_| true
    ));
    assert!(!slab_href_any_wanted(
        &[(7u64 << 16) | 1],
        &[7],
        true,
        4u64 << 16,
        6u64 << 16,
        |_| true
    ));
    let mut page = vec![0u8; 160];
    page[32..36].copy_from_slice(&104u32.to_ne_bytes()); // bytes
    page[36..38].copy_from_slice(&0u16.to_ne_bytes()); // flags
    page[40] = 5; // key_lo[0]
    page[80] = 9; // key_hi[0]
    assert!(slab_batch_page_has_overlap(
        &page,
        136,
        1,
        32,
        8,
        0,
        4,
        8,
        48,
        1,
        |lo, hi| lo[0] == 5 && hi[0] == 9
    ));

    let mut keep = [0u64; 2];
    let (has_eff, use_keep, nlive) =
        compute_deferred_active_mask(None, Some(&[0b0101]), Some(&[0b0011]), 64, &mut keep);
    assert!(has_eff && use_keep && nlive == 3 && keep[0] == 0b0111);
    assert_eq!(
        collect_unloaded_leaf_chunks(&[0, 2, 3], |c| c == 2, &[true, false, false, false, true]),
        vec![1]
    );
    let mut sl = [0u64; 1];
    let mut sm = [0u64; 1];
    let mut ra = [0u64; 1];
    let (rn, hm) =
        split_residual_verdicts(&[0b111], 1, |r| (r as u8) % 3, &mut sl, &mut sm, &mut ra);
    assert_eq!(
        (rn, hm, sl[0], sm[0], ra[0]),
        (2, true, 0b010, 0b100, 0b110)
    );
    filter_pdel_from_masks(&mut ra, &mut sl, Some(&mut sm), &[10, 20, 30], 1, |t| {
        t == 20
    });
    assert_eq!((sl[0], sm[0], ra[0]), (0, 0b100, 0b100));
    let mut sl2 = [0b111u64];
    filter_pdel_live_only(&mut sl2, &[10, 20, 30], 1, |t| t == 30);
    assert_eq!(sl2[0], 0b011);
    let mut lv = [0u64; 1];
    apply_dead_to_live(&[0b1111], Some(&[0b0101]), 1, &mut lv);
    assert_eq!(lv[0], 0b1010);
    assert_eq!(
        collect_pred_chunks(
            &[0, 2],
            &[2, 1],
            &[false, true],
            &[true, false, true, false]
        ),
        vec![1]
    );
    assert_eq!(
        collect_payload_chunks(true, false, &[1], &[2], &[false, false, false, false]),
        vec![0, 2, 3]
    );
    assert_eq!(
        build_col_has_exc(&[1, 3], 4),
        vec![false, true, false, true]
    );
    assert_eq!(
        expand_point_cand_spans(0, 10, |at| match at {
            0..=2 => 2,
            3 => 3,
            4..=7 => 7,
            _ => 10,
        }),
        vec![(2, 4), (7, 8)]
    );
    let mut kp = [false; 2];
    build_keyp_from_rowbuf(&[false, true], None, &mut kp);
    assert_eq!(kp, [true, false]);
    assert_eq!(
        price_filter_prior(true, 2, 1, 10, false, 0.8, 1.0, 1.0),
        (0.3, 0.25)
    );
    assert_eq!(sparse_pred_eval_order(3, |k| k == 0), vec![1, 2, 0]);

    // Bulk del & stage flush helpers
    assert!(part_may_hold_dels(&[10, 50], &[true, false], 40, 60));
    assert!(!part_may_hold_dels(&[10, 50], &[false, true], 40, 60));
    assert_eq!(count_unresolved(&[true, false, false]), 2);
    assert!(!lf_view_raced(
        1,
        1,
        2,
        2,
        3,
        3,
        INVALID_BLOCK_NO,
        INVALID_BLOCK_NO,
        true,
        4,
        4,
        0,
        0,
        true,
        5,
        5,
        6,
        6
    ));
    assert!(lf_view_raced(
        1,
        2,
        2,
        2,
        3,
        3,
        INVALID_BLOCK_NO,
        INVALID_BLOCK_NO,
        true,
        4,
        4,
        0,
        0,
        true,
        5,
        5,
        6,
        6
    ));
    assert_eq!(
        dv_delta_updated_section_flags(16, 32 | 64, 16),
        Some(32 | 64)
    );
    assert_eq!(dv_delta_updated_section_flags(32 | 64, 32 | 64, 16), None);

    let mut dks = [[0u8; SIFT_BOUND_BYTES]; 3];
    dks[0][0] = 1;
    dks[1][0] = 5;
    dks[2][0] = 9;
    let mut klo = [0u8; SIFT_BOUND_BYTES];
    let mut khi = [0u8; SIFT_BOUND_BYTES];
    klo[0] = 4;
    khi[0] = 9;
    let lb = stage_dels_lower_bound(3, &klo, |i| dks[i]);
    assert_eq!(lb, 1);
    assert_eq!(
        stage_del_run_extent(3, lb, &klo, &khi, |i| (dks[i], i == 1)),
        (2, 1)
    );
    assert_eq!(
        stage_subxid_runs(&[1, 1, 2, 3, 3, 3]),
        vec![(1, 2), (2, 1), (3, 3)]
    );
}
