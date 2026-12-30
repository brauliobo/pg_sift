use sift_agg_vexpr::gid::{SMALL_N, map_slots};
use sift_vec::VEC_LEN;

#[test]
fn sparse_rows_keep_first_seen_ids_and_counts() {
    let mut storage = [0u8; VEC_LEN];
    let addresses: Vec<_> = storage.iter_mut().map(core::ptr::from_mut).collect();
    for n in [0, 1, 8, 9, SMALL_N, SMALL_N + 1, VEC_LEN] {
        for distinct in [1, 8, 9, 17, VEC_LEN] {
            let rows: Vec<_> = (0..n).map(|i| (VEC_LEN - 1 - i) as u16).collect();
            let slots: Vec<_> = (0..n).map(|i| addresses[i % distinct]).collect();
            let mut ids = [u32::MAX; VEC_LEN];
            let mut unique = vec![core::ptr::null_mut(); n];
            let mut counts = vec![-1; n];
            let ng = map_slots(&slots, &rows, &mut ids, &mut unique, &mut counts);
            assert_eq!(ng, n.min(distinct));
            assert_eq!(unique[..ng], addresses[..ng]);
            assert!(ids[..VEC_LEN - n].iter().all(|&id| id == u32::MAX));
            for (i, &row) in rows.iter().enumerate() {
                assert_eq!(ids[usize::from(row)] as usize, i % distinct);
            }
            for (id, &count) in counts[..ng].iter().enumerate() {
                assert_eq!(count as usize, (n - id).div_ceil(distinct));
            }
        }
    }
}
