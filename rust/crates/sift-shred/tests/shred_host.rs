//! Unit tests for `sift-shred::host_ops`.

use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::INT8OID;
use sift_shred::host::F_BOOLIN;
use sift_shred::host::F_FLOAT8IN;
use sift_shred::host::F_INT4IN;
use sift_shred::host::SHRED_BOOL;
use sift_shred::host::SHRED_FLOAT8;
use sift_shred::host::SHRED_INT4;
use sift_shred::host::TYPALIGN_DOUBLE;
use sift_shred::host::TYPALIGN_INT;
use sift_shred::host::TYPALIGN_SHORT;
use sift_shred::host::array_elem_is_int;
use sift_shred::host::array_elem_meta;
use sift_shred::host::recheck_input_fn_oid;
use sift_shred::host::recheck_save_sqlstate;

#[test]
fn shred_host_ops_meta_and_sqlstate() {
    let m2 = array_elem_meta(INT2OID, true);
    assert_eq!(
        (m2.typlen, m2.typbyval, m2.typalign),
        (2, true, TYPALIGN_SHORT)
    );

    let m8 = array_elem_meta(INT8OID, false);
    assert_eq!(
        (m8.typlen, m8.typbyval, m8.typalign),
        (8, false, TYPALIGN_DOUBLE)
    );

    let mt = array_elem_meta(25, true);
    assert_eq!(
        (mt.typlen, mt.typbyval, mt.typalign),
        (-1, false, TYPALIGN_INT)
    );

    assert!(array_elem_is_int(INT4OID));
    assert!(!array_elem_is_int(25));

    assert_eq!(recheck_input_fn_oid(SHRED_BOOL), F_BOOLIN);
    assert_eq!(recheck_input_fn_oid(SHRED_INT4), F_INT4IN);
    assert_eq!(recheck_input_fn_oid(SHRED_FLOAT8), F_FLOAT8IN);
    assert_eq!(recheck_input_fn_oid(99), 0);

    assert_ne!(recheck_save_sqlstate(2), recheck_save_sqlstate(1));
}
