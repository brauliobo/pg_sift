use sift_abi::agg::{SAGG_C_F64, SAGG_C_I64, SAGG_C_TEXT};
use sift_abi::pg::{FLOAT8OID, INT4OID, INT8OID, TEXTOID, VARHDRSZ};
use sift_scope_plan::predicate_map::{
    NUM_ABOVE, NUM_AT, NUM_BELOW, NUM_INSIDE, NUM_NAN, filter_num_map, filter_op_of, filter_pred_kind,
    numeric_typmod_scale,
};
use sift_scope_plan::window::{BT_EQUAL, BT_GREATER, BT_GREATER_EQUAL, BT_LESS, BT_LESS_EQUAL};

#[test]
fn predicate_map_ops_scale_and_kinds() {
    assert_eq!(numeric_typmod_scale(VARHDRSZ + 2), 2);
    assert_eq!(numeric_typmod_scale(VARHDRSZ), 0);

    assert_eq!(filter_op_of(BT_LESS), Some(2));
    assert_eq!(filter_op_of(BT_LESS_EQUAL), Some(3));
    assert_eq!(filter_op_of(BT_EQUAL), Some(0));
    assert_eq!(filter_op_of(BT_GREATER_EQUAL), Some(5));
    assert_eq!(filter_op_of(BT_GREATER), Some(4));
    assert_eq!(filter_op_of(99), None);

    // NUM_AT preserves (op, key); NUM_INSIDE/ABOVE/BELOW/NAN remap correctly.
    assert_eq!(filter_num_map(0, NUM_AT, 42), Some((0, 42)));
    assert_eq!(filter_num_map(0, NUM_INSIDE, 42), Some((6, 0)));
    assert_eq!(filter_num_map(2, NUM_ABOVE, 42), Some((3, i64::MAX)));
    assert_eq!(filter_num_map(4, NUM_BELOW, 42), Some((8, 0)));
    assert_eq!(filter_num_map(0, NUM_NAN, 42), Some((4, i64::MAX)));
    assert_eq!(filter_num_map(0, 99, 42), None);

    assert_eq!(filter_pred_kind(SAGG_C_I64, INT8OID, INT4OID, 0), Some(0));
    assert_eq!(filter_pred_kind(SAGG_C_F64, FLOAT8OID, FLOAT8OID, 0), Some(1));
    assert_eq!(filter_pred_kind(SAGG_C_TEXT, TEXTOID, TEXTOID, 0), Some(2));
    assert_eq!(filter_pred_kind(SAGG_C_TEXT, TEXTOID, TEXTOID, 2), None);
}
