use sift_agg_vexpr::type_rules::{
    SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, Ti, VEXPR_ADD, exec_arith_i128, fail_live, unify,
};
use sift_vec::sel_iter::{SelActiveIter, copy_active_mask};

#[test]
fn vexpr_type_rules_unify_and_arith() {
    let a = Ti {
        ty: SVEC_I32,
        scale: 0,
        bound: 100.0,
        inf: false,
    };
    let b = Ti {
        ty: SVEC_I64,
        scale: 0,
        bound: 500.0,
        inf: false,
    };
    let u = unify(&a, &b, true);
    assert!(u.is_some());
    if let Some(t) = u {
        assert_eq!(t.ty, SVEC_I64);
    }
    let c = Ti {
        ty: SVEC_NUM64,
        scale: 2,
        bound: 1e6,
        inf: false,
    };
    let d = Ti {
        ty: SVEC_F64,
        scale: 0,
        bound: 0.0,
        inf: false,
    };
    assert_eq!(unify(&c, &d, true).map(|t| t.ty), Some(SVEC_F64));
    let mut out = [0i128; 3];
    exec_arith_i128(VEXPR_ADD, &mut out, &[10, 20, 30], Some(&[1, 2, 3]), 0);
    assert_eq!(out, [11, 22, 33]);
    assert_eq!(fail_live(3, 0), 0b111);
}

#[test]
fn sel_iter_variants() {
    let mask = [0b10101u64];
    let mut dst = [0u64; 2];
    assert_eq!(copy_active_mask(&mask, 5, &mut dst), 1);
    assert_eq!(dst[0], 0b10101);
    let rows: Vec<usize> = SelActiveIter::from_parts(false, false, 5, 3, &[], &mask).collect();
    assert_eq!(rows, vec![0, 2, 4]);
}
