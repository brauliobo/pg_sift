use sift_table_f1::cost::{
    MAX_HEAP_TUPLES_PER_PAGE, add_col_price, bitmap_price, index_price, seq_cost_add,
    window_distinct,
};

#[test]
fn table_cost_model_invariants() {
    assert_eq!(
        window_distinct(10.0, 1000.0, false),
        MAX_HEAP_TUPLES_PER_PAGE as f64
    );
    assert_eq!(window_distinct(0.5, 1000.0, true), 1.0);
    assert!(window_distinct(-0.5, 1000.0, true) > 1.0);

    let (mut block_us, mut fetch_us) = (0.0, 0.0);
    add_col_price(0, 10.0, &mut block_us, &mut fetch_us);
    add_col_price(1, 10.0, &mut block_us, &mut fetch_us);
    add_col_price(2, 10.0, &mut block_us, &mut fetch_us);
    assert!(block_us > 20.0 && fetch_us > 650.0);

    let ios = index_price(true, 0.75, 10_000.0, 100.0, 0.0, block_us, fetch_us);
    let idx_rand = index_price(false, 0.0, 10_000.0, 100.0, 0.0, block_us, fetch_us);
    let idx_ord = index_price(false, 0.0, 10_000.0, 100.0, 1.0, block_us, fetch_us);
    assert!(ios > 0.0);
    assert!(idx_rand > idx_ord);
    assert!(bitmap_price(10_000.0, 100.0, block_us) > 0.0);
    assert!(seq_cost_add(10_000.0, 500.0, 10_000.0) > 0.0);
}
