#![cfg(feature = "host-pg")]

use sift_pg_f2_storage::storage::root::F2StoreExt;
use sift_pg_table::types::CSiftF2Store;

fn zeroed_store() -> CSiftF2Store {
    // SAFETY: `CSiftF2Store` is a `#[repr(C)]` struct whose zero bit-pattern is valid (null pointers, zero counts).
    unsafe { core::mem::zeroed() }
}

#[test]
fn zeroed_store_returns_empty_slices_and_none_refs() {
    let mut store = zeroed_store();
    assert_eq!(store.ncols_usize(), 0);
    assert_eq!(store.natts_usize(), 0);
    assert_eq!(store.nkey_usize(), 0);
    assert_eq!(store.nscopes_usize(), 0);
    assert_eq!(store.nconns_usize(), 0);
    assert_eq!(store.npackers_usize(), 0);
    assert!(store.cx_ref().is_none());
    assert!(store.row_cx_ref().is_none());
    assert!(store.schema_ref().is_none());
    assert!(store.key_cols_slice().is_empty());
    assert!(store.kinds_slice().is_empty());
    assert!(store.hints_slice().is_empty());
    assert!(store.scales_slice().is_empty());
    assert!(store.parent_slice().is_empty());
    assert!(store.leaf_attno_slice().is_empty());
    assert!(store.key_leaf_slice().is_empty());
    assert!(store.key_len_slice().is_empty());
    assert!(store.key_attno_slice().is_empty());
    assert!(store.opfamily_slice().is_empty());
    assert!(store.eq_opno_slice().is_empty());

    // Negative counts clamp to zero rather than wrapping.
    store.ncols = -5;
    store.natts = -3;
    store.nkey = -2;
    store.nscopes = -1;
    store.nconns = -4;
    store.npackers = -7;
    assert_eq!(store.ncols_usize(), 0);
    assert_eq!(store.natts_usize(), 0);
    assert_eq!(store.nkey_usize(), 0);
    assert_eq!(store.nscopes_usize(), 0);
    assert_eq!(store.nconns_usize(), 0);
    assert_eq!(store.npackers_usize(), 0);
    assert!(store.key_cols_slice().is_empty());
    assert!(store.kinds_slice().is_empty());
}

#[test]
fn populated_store_borrows_exact_slices_and_clamps_key_cols() {
    let mut kinds = [1i32, 2, 3];
    let mut hints = [10u8, 20, 30];
    let mut scales = [0u8, 2, 4];
    let mut parent = [-1i16, 0, 1];
    let mut leaf_attno = [1i16, 2, 3];
    let mut key_leaf = [true, false, true];
    let mut key_len = [8u16, 0, 16];
    let mut key_attno = [1i16, 0, 3];
    let mut opfamily = [100u32, 200, 300];
    let mut eq_opno = [101u32, 201, 301];

    let mut store = zeroed_store();
    store.ncols = 3;
    store.natts = 2;
    store.nkey = 2;
    store.key_cols = [0, 2, 0, 0, 0, 0, 0, 0];
    store.kinds = kinds.as_mut_ptr();
    store.hints = hints.as_mut_ptr();
    store.scales = scales.as_mut_ptr();
    store.parent = parent.as_mut_ptr();
    store.leaf_attno = leaf_attno.as_mut_ptr();
    store.key_leaf = key_leaf.as_mut_ptr();
    store.key_len = key_len.as_mut_ptr();
    store.key_attno = key_attno.as_mut_ptr();
    store.opfamily = opfamily.as_mut_ptr();
    store.eq_opno = eq_opno.as_mut_ptr();

    assert_eq!(store.ncols_usize(), 3);
    assert_eq!(store.natts_usize(), 2);
    assert_eq!(store.key_cols_slice(), &[0, 2]);
    assert_eq!(store.kinds_slice(), &[1, 2, 3]);
    assert_eq!(store.hints_slice(), &[10, 20, 30]);
    assert_eq!(store.scales_slice(), &[0, 2, 4]);
    assert_eq!(store.parent_slice(), &[-1, 0, 1]);
    assert_eq!(store.leaf_attno_slice(), &[1, 2, 3]);
    assert_eq!(store.key_leaf_slice(), &[true, false, true]);
    assert_eq!(store.key_len_slice(), &[8, 0, 16]);
    assert_eq!(store.key_attno_slice(), &[1, 0, 3]);
    assert_eq!(store.opfamily_slice(), &[100, 200, 300]);
    assert_eq!(store.eq_opno_slice(), &[101, 201, 301]);

    // `key_cols_slice` clamps out-of-range `nkey` to the fixed array length (8).
    store.nkey = 99;
    assert_eq!(store.key_cols_slice().len(), 8);
}
