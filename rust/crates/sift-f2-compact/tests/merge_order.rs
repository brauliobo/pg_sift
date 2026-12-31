use sift_f2_compact::merge_order::{MergeOrder, key_order};

#[test]
fn inputs_come_in_the_order_of_their_lower_bounds() {
    assert_eq!(key_order(&[[20u8], [10], [30], [10]]), [1, 3, 0, 2]);
    assert!(key_order::<[u8; 1]>(&[]).is_empty());
}

#[test]
fn the_merge_reads_the_input_with_the_least_bound() {
    let mut order = MergeOrder::new([[20u8], [10], [10]]);
    assert_eq!(order.next_input(), Some(1));
    assert!(order.under(&[[5], [11]]) && !order.under(&[[10]]) && !order.under(&[]));
    order.read(1, &[[15], [25], [12]]);
    assert_eq!(order.next_input(), Some(2));
    order.set_done(2, true);
    assert_eq!(order.next_input(), Some(0));
    order.read(0, &[[1]]);
    assert!(order.under(&[[21]]) && !order.under(&[[20]]));
    order.set_done(0, true);
    assert_eq!(order.next_input(), Some(1));
    order.set_done(1, true);
    assert_eq!(order.next_input(), None);
    assert!(!order.under(&[[255]]));
}
