mod common;

use common::TestLz4Host;
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SLC_CELL_SIZE, SLC_GROUP_SIZE, SLC_HDR_SIZE,
    SLC_KEY_ENTRY_SIZE, SiftScopeListCubeGroup, merge_list_cubes,
};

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
fn slc2_day_bucketed_per_fact_and_merge() {
    let host = TestLz4Host::default();
    let groups = [SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 3,
        nval: 1,
        complete: 1,
        str_leaf: [4, 5, 6],
        val_leaf: [7, 0],
        val_is_float: [1, 0],
    }];

    let mut b1 = ListCubeBuilder::new(&groups);
    b1.set_day_bucketed(true);
    b1.set_group_bins(0, 0, [6.0, 8.0]);
    // Fact 1 (member 10, day 100): two elements in same (G0, S0) with vals 5.0 and 7.0 -> fact avg = 6.0 (bin 1: ==6.0)
    b1.add_fact(
        0,
        10,
        101,
        100,
        &[
            [Some(b"G0"), Some(b"S0"), Some(b"pos")],
            [Some(b"G0"), Some(b"S0"), Some(b"neg")],
        ],
        &[[Some(5.0), None], [Some(7.0), None]],
    );
    // Fact 2 (member 102, day 101): (G0, S0, pos, 9.0) -> fact avg = 9.0 (bin 4: >8.0)
    b1.add_fact(
        0,
        10,
        102,
        101,
        &[[Some(b"G0"), Some(b"S0"), Some(b"pos")]],
        &[[Some(9.0), None]],
    );
    let s1 = b1.finish(Some(&host)).unwrap().unwrap();

    let mut b2 = ListCubeBuilder::new(&groups);
    b2.set_day_bucketed(true);
    b2.set_group_bins(0, 0, [6.0, 8.0]);
    // Fact 3 (member 101 again, day 101): (G0, S0, pos, 7.0) -> fact avg = 7.0 (bin 2: (6,8))
    b2.add_fact(
        0,
        10,
        101,
        101,
        &[[Some(b"G0"), Some(b"S0"), Some(b"pos")]],
        &[[Some(7.0), None]],
    );
    let s2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&s1, &s2], Some(&host)).unwrap().unwrap();
    let r = ListCubeReader::open(&merged).unwrap();
    assert!(r.is_day_bucketed());
    assert!(r.has_per_fact());
    let pg = r.pf_groups().unwrap();
    assert_eq!(pg[0].val_has_null[0], 0);
    assert_eq!(pg[0].has_bins[0], 1);
    assert_eq!(pg[0].bin_cut[0], [6.0, 8.0]);

    let pk = r.read_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(pk.members, vec![101, 102]);
    // Mask 0b011 = (G0, S0) across days 100 and 101:
    let m011: Vec<_> = pk.cells.iter().filter(|c| c.str_mask == 0b011).collect();
    assert_eq!(m011.len(), 2);
    let total_facts: u64 = m011.iter().map(|c| c.fact_count).sum();
    let total_vsum: f64 = m011.iter().map(|c| c.val_fact_sum[0]).sum();
    let total_vcnt: u64 = m011.iter().map(|c| c.val_fact_count[0]).sum();
    assert_eq!(total_facts, 3);
    assert_eq!(total_vcnt, 3);
    assert!((total_vsum - (6.0 + 9.0 + 7.0)).abs() < 1e-9);
}

#[test]
fn slc2_merge_intersects_optional_lookup_group_and_preserves_kind_on_invalidate() {
    let host = TestLz4Host::default();
    let raw = SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 2,
        nval: 1,
        complete: 1,
        str_leaf: [4, 5, 0],
        val_leaf: [6, 0],
        val_is_float: [1, 0],
    };
    let lookup = SiftScopeListCubeGroup {
        parent_leaf: 3,
        nstr: 2,
        nval: 1,
        complete: 3, // complete (1) | list_lookup (2)
        str_leaf: [4, 5, 0],
        val_leaf: [6, 0],
        val_is_float: [1, 0],
    };

    // Case 1: source 1 has [raw, lookup], source 2 has only [raw] -> intersect to [raw].
    let mut b1 = ListCubeBuilder::new(&[raw, lookup]);
    b1.set_day_bucketed(true);
    b1.add_fact(
        0,
        10,
        101,
        100,
        &[[Some(b"dining"), Some(b"breakfast"), None]],
        &[[Some(8.0), None]],
    );
    b1.add_fact(
        1,
        10,
        101,
        100,
        &[[Some(b"food_drink"), Some(b"breakfast"), None]],
        &[[Some(8.0), None]],
    );
    let s1 = b1.finish(Some(&host)).unwrap().unwrap();

    let mut b2 = ListCubeBuilder::new(&[raw]);
    b2.set_day_bucketed(true);
    b2.add_fact(
        0,
        10,
        102,
        100,
        &[[Some(b"dining"), Some(b"breakfast"), None]],
        &[[Some(6.0), None]],
    );
    let s2 = b2.finish(Some(&host)).unwrap().unwrap();

    let merged = merge_list_cubes(&[&s1, &s2], Some(&host)).unwrap().unwrap();
    let r = ListCubeReader::open(&merged).unwrap();
    assert_eq!(r.groups.len(), 1);
    assert_eq!(r.groups[0].complete, 1);
    let pk = r.read_pf_key(10, Some(&host)).unwrap().unwrap();
    assert_eq!(pk.members, vec![101, 102]);
    let m011: Vec<_> = pk.cells.iter().filter(|c| c.str_mask == 0b011).collect();
    assert_eq!(m011.len(), 1);
    assert_eq!(m011[0].fact_count, 2);
    assert!((m011[0].val_fact_sum[0] - 14.0).abs() < 1e-9);

    // Case 2: source 3 invalidates its lookup group (bit 1 preserved -> complete == 2);
    // merging with source 1 succeeds and marks lookup group incomplete while keeping raw.
    let mut b3 = ListCubeBuilder::new(&[raw, lookup]);
    b3.set_day_bucketed(true);
    b3.add_fact(
        0,
        10,
        103,
        100,
        &[[Some(b"dining"), Some(b"breakfast"), None]],
        &[[Some(10.0), None]],
    );
    b3.invalidate(1);
    let s3 = b3.finish(Some(&host)).unwrap().unwrap();

    let merged2 = merge_list_cubes(&[&s1, &s3], Some(&host)).unwrap().unwrap();
    let r2 = ListCubeReader::open(&merged2).unwrap();
    assert_eq!(r2.groups.len(), 2);
    assert!(r2.groups[0].is_complete());
    assert!(!r2.groups[1].is_complete());
    assert_eq!(r2.groups[1].complete, 2);
}
