#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use common::TestLz4Host;
use sift_f2_cube::SiftMeasMask;
use sift_f2_cube::list_cube::{
    ListCubeBuilder, ListCubeReader, SLC_CELL_SIZE, SLC_GROUP_SIZE, SLC_HDR_SIZE,
    SLC_KEY_ENTRY_SIZE, SiftScopeListCubeGroup, merge_list_cubes,
};
use sift_f2_cube::shape::scope_day_start;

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
