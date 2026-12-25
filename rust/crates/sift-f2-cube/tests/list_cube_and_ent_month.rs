#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestLz4Host;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::ent_month::{
    EntityMonthAcc, EntityMonthReader, SIFT_EM_DM_WIDE_LEN, SiftEmDayMasks,
};
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SLC_CELL_SIZE, SLC_GROUP_SIZE, SLC_HDR_SIZE,
    SLC_KEY_ENTRY_SIZE, SiftScopeListCubeGroup, merge_list_cubes,
};
use sift_f2_cube::shape::{ScopeRowInput, SiftScopeShape, scope_day_start};

#[test]
fn slc1_list_cube_build_read_invalidate_and_merge() {
    let host = TestLz4Host::default();
    assert_eq!(SLC_GROUP_SIZE, 22);
    assert_eq!(SLC_HDR_SIZE, 64);
    assert_eq!(SLC_KEY_ENTRY_SIZE, 32);
    assert_eq!(SLC_CELL_SIZE, 96);

    let groups = [
        SiftScopeListCubeGroup {
            parent_leaf: 3,
            nstr: 2,
            nval: 1,
            complete: 1,
            str_leaf: [4, 5, 0],
            val_leaf: [6, 0],
            val_is_float: [1, 0],
        },
        SiftScopeListCubeGroup {
            parent_leaf: 8,
            nstr: 1,
            nval: 1,
            complete: 1,
            str_leaf: [9, 0, 0],
            val_leaf: [10, 0],
            val_is_float: [1, 0],
        },
    ];

    // Source 1
    let mut b1 = ListCubeBuilder::new(&groups);
    for i in 0..40 {
        let tag = if i % 2 == 0 {
            b"breakfast".as_slice()
        } else {
            b"pool".as_slice()
        };
        let sent = b"positive".as_slice();
        b1.add(0, 100, 312, &[Some(tag), Some(sent)], &[Some(4.5)]);
        b1.add(0, 200, 312, &[Some(tag), None], &[Some(3.0)]);
    }
    b1.add(1, 100, 312, &[Some(b"wifi")], &[Some(2.0)]);
    let slc1 = b1.finish(Some(&host)).unwrap().unwrap();

    // Source 2 (overlapping key 100 + new key 300; group 1 sees NaN -> invalidated!)
    let mut b2 = ListCubeBuilder::new(&groups);
    b2.add(
        0,
        100,
        312,
        &[Some(b"breakfast"), Some(b"positive")],
        &[Some(5.5)],
    );
    b2.add(0, 300, 313, &[Some(b"spa"), Some(b"neutral")], &[Some(4.0)]);
    b2.add(1, 100, 312, &[Some(b"wifi")], &[Some(f64::NAN)]); // invalidates group 1
    let slc2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&slc1, &slc2], Some(&host))
        .unwrap()
        .unwrap();
    let reader = ListCubeReader::open(&merged).unwrap();
    assert_eq!(reader.groups[0].complete, 1);
    assert_eq!(reader.groups[1].complete, 0); // ANDed across sources!
    let dict = reader.read_dict().unwrap();
    assert!(dict.contains(&b"breakfast".as_slice()));
    assert!(dict.contains(&b"spa".as_slice()));

    let cells_100 = reader.read_key(100, Some(&host)).unwrap();
    assert_eq!(cells_100.len(), 2); // breakfast + pool for group 0 (group 1 dropped)
    let bf_id = dict.iter().position(|&s| s == b"breakfast").unwrap() as i32;
    let bf_cell = cells_100.iter().find(|c| c.str_id[0] == bf_id).unwrap();
    assert_eq!(bf_cell.elem_count, 21); // 20 from src1 + 1 from src2
    assert_eq!(bf_cell.val_count[0], 21);
    assert!((bf_cell.val_sum[0] - (20.0 * 4.5 + 5.5)).abs() < 1e-9);
    assert!((bf_cell.val_min[0] - 4.5).abs() < 1e-9);
    assert!((bf_cell.val_max[0] - 5.5).abs() < 1e-9);

    let cells_300 = reader.read_key(300, Some(&host)).unwrap();
    assert_eq!(cells_300.len(), 1);
    assert_eq!(cells_300[0].month, 313);
}

#[test]
fn entity_month_daymasks_legacy_vs_wide_255_sentinel() {
    // Legacy (<= 32 measures) -> tag < 255.
    let mut dm_lo = SiftEmDayMasks {
        valid: true,
        day_mask: 0b1011,
        ..Default::default()
    };
    dm_lo.meas_day_mask[0] = 0b1011; // full
    dm_lo.meas_day_mask[5] = 0b0010; // partial
    dm_lo.skip_mask.set(7);
    let mut buf_lo = Vec::new();
    let tag_lo = dm_lo.encode(32, &mut buf_lo);
    assert!(tag_lo > 0 && tag_lo < SIFT_EM_DM_WIDE_LEN);
    assert_eq!(usize::from(tag_lo), buf_lo.len());
    let dec_lo = SiftEmDayMasks::decode(&buf_lo, false).unwrap();
    assert_eq!(dec_lo.day_mask, 0b1011);
    assert_eq!(dec_lo.meas_day_mask[0], 0b1011);
    assert_eq!(dec_lo.meas_day_mask[5], 0b0010);
    assert!(dec_lo.skip_mask.test(7));

    // Wide (> 32 measures up to 128) -> tag == 255 sentinel!
    let mut dm_hi = SiftEmDayMasks {
        valid: true,
        day_mask: 0b11100,
        ..Default::default()
    };
    dm_hi.meas_day_mask[2] = 0b11100; // full
    dm_hi.meas_day_mask[45] = 0b00100; // partial (>= 32!)
    dm_hi.meas_day_mask[119] = 0b11100; // full (>= 64!)
    dm_hi.skip_mask.set(127);
    let mut buf_hi = Vec::new();
    let tag_hi = dm_hi.encode(128, &mut buf_hi);
    assert_eq!(tag_hi, SIFT_EM_DM_WIDE_LEN);
    let wire_len = SiftEmDayMasks::wire_len(&buf_hi, 0, tag_hi).unwrap();
    assert_eq!(wire_len, buf_hi.len());
    let dec_hi = SiftEmDayMasks::decode(&buf_hi, true).unwrap();
    assert_eq!(dec_hi.day_mask, 0b11100);
    assert_eq!(dec_hi.meas_day_mask[2], 0b11100);
    assert_eq!(dec_hi.meas_day_mask[45], 0b00100);
    assert_eq!(dec_hi.meas_day_mask[119], 0b11100);
    assert!(dec_hi.skip_mask.test(127));
}

#[test]
fn entity_month_over_32_measures_hash_partition_spill_and_dynamic_em_cursor() {
    let host = TestLz4Host::default();
    let nmeas = 96u16; // > 32 and > 64 measures!
    let mut float_meas = SiftMeasMask::ZERO;
    float_meas.set(10);
    float_meas.set(70);
    let shape = SiftScopeShape {
        nmeas,
        ndims: 1,
        float_meas,
        bin_meas: SiftMeasMask::ZERO,
        nrollups: 0,
        ndsets: 0,
        minmax: true,
        dim_bins: false,
        ..SiftScopeShape::default()
    };

    // Tight in-memory slot limit (4 slots) + 4 hash partitions forces `em_part_row`
    // and `em_replay_row` to spill/replay 96-measure `SiftMeasMask` rows AND multi-run merge!
    let mut spilled = EntityMonthAcc::new(shape, None, 4, 4, None, None).unwrap();
    let mut reference = EntityMonthAcc::new(shape, None, 1024, 0, None, None).unwrap();

    let base_day = 2000i32;
    for ent in 1..=24i64 {
        for rep in 0..4i32 {
            let day = base_day + (rep % 3);
            let ts = scope_day_start(day) + 3_600_000_000;
            let mut meas = vec![None; usize::from(nmeas)];
            // Populate measures below 32, between 32..64, and above 64!
            meas[3] = Some(Ok(ent * 10 + i64::from(rep)));
            meas[10] = Some(Ok(((ent as f64) * 0.5).to_bits() as i64));
            meas[45] = Some(Ok(ent * 100));
            meas[70] = Some(Ok(((rep as f64) + 1.25).to_bits() as i64));
            meas[95] = Some(Ok(ent + i64::from(rep)));
            if rep == 3 {
                meas[80] = Some(Err(())); // SIFT_MEAS_ASIDE on measure 80!
            }
            let dims = [ent % 5];
            let row = ScopeRowInput {
                time: Some(ts),
                meas: &meas,
                dims: &dims,
                dsets: &[],
            };
            spilled.add_row(ent, 1, 0, &row, Some(&host)).unwrap();
            reference.add_row(ent, 1, 0, &row, Some(&host)).unwrap();
        }
    }

    assert!(
        spilled.part_rows_spilled > 0,
        "expected hash-partition row spills"
    );
    let spilled_sec = spilled.finish(Some(&host)).unwrap();
    let ref_sec = reference.finish(Some(&host)).unwrap();
    assert!(
        spilled.spill_count >= 2,
        "expected multiple sorted spill runs"
    );
    assert_eq!(reference.last_merge_cursor_scratch_len, usize::from(nmeas));

    let r_spill = EntityMonthReader::open(&spilled_sec).unwrap();
    let r_ref = EntityMonthReader::open(&ref_sec).unwrap();
    assert_eq!(r_spill.hdr.nentries, r_ref.hdr.nentries);
    assert_eq!(r_spill.hdr.nentries, 24);

    for i in 0..r_spill.hdr.nentries {
        let es = r_spill.entry(i).unwrap();
        let er = r_ref.entry(i).unwrap();
        assert_eq!(es.entity_id, er.entity_id);
        assert_eq!(es.month_id, er.month_id);
        assert_eq!(es.day_mask_len, SIFT_EM_DM_WIDE_LEN);

        let cs = r_spill.read_entry_cube(&es, Some(&host)).unwrap();
        let cr = r_ref.read_entry_cube(&er, Some(&host)).unwrap();
        assert_eq!(cs.row_count, cr.row_count);
        for m in [3usize, 10, 45, 70, 80, 95] {
            assert_eq!(
                cs.leaf[m].sum, cr.leaf[m].sum,
                "entity {} meas {m}",
                es.entity_id
            );
            assert_eq!(
                cs.leaf[m].sum_f.to_bits(),
                cr.leaf[m].sum_f.to_bits(),
                "entity {} float meas {m}",
                es.entity_id
            );
            assert_eq!(cs.leaf[m].zflags, cr.leaf[m].zflags);
        }
    }

    // Query day presence on high measures (45, 80, 95).
    let mut query_mask = SiftMeasMask::ZERO;
    query_mask.set(45);
    query_mask.set(80);
    query_mask.set(95);
    let pres = r_spill
        .query_day_presence(12, base_day, base_day + 2, true, false, query_mask)
        .unwrap();
    assert!(pres.any_row);
    assert!(pres.present_mask.test(45));
    assert!(pres.present_mask.test(95));
    assert!(pres.skip_mask.test(80));
}
