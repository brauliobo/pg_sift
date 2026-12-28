use sift_f2_cube::shape::{ExtAddOne2RawArgs, ExtMerge2RawArgs, ext_add_one2_raw, ext_merge2_raw};

fn assert_add_one_matches_merge(is_float: bool, seq: &[i64]) {
    let (mut a_min, mut a_max, mut a_mc, mut a_xc, mut a_m2, mut a_x2) = (0, 0, 0, 0, 0, 0);
    let (mut b_min, mut b_max, mut b_mc, mut b_xc, mut b_m2, mut b_x2) = (0, 0, 0, 0, 0, 0);
    for (idx, &v) in seq.iter().enumerate() {
        let first = idx == 0;
        ext_add_one2_raw(ExtAddOne2RawArgs {
            is_float,
            first,
            v,
            dmin: &mut a_min,
            dmax: &mut a_max,
            dmin_c: &mut a_mc,
            dmax_c: &mut a_xc,
            dmin2_p: &mut a_m2,
            dmax2_p: &mut a_x2,
        });
        ext_merge2_raw(ExtMerge2RawArgs {
            is_float,
            dst_has: !first,
            src_has: true,
            dmin: &mut b_min,
            dmax: &mut b_max,
            dmin_c: &mut b_mc,
            dmax_c: &mut b_xc,
            dmin2_p: &mut b_m2,
            dmax2_p: &mut b_x2,
            smin: v,
            smax: v,
            smin_c: 1,
            smax_c: 1,
            smin2_p: 0,
            smax2_p: 0,
        });
        assert_eq!(
            (a_min, a_max, a_mc, a_xc, a_m2, a_x2),
            (b_min, b_max, b_mc, b_xc, b_m2, b_x2),
            "mismatch at idx={idx} v={v:#x} is_float={is_float}"
        );
    }
}

#[test]
fn ext_add_one2_raw_matches_merge2_raw() {
    let int_seqs: &[&[i64]] = &[
        &[10, 10, 10, 12, 12, 11, 11, 9, 9, 100, 100, 50],
        &[100, 99, 98, 97, 98, 99, 100],
        &[0, 1, 2, 3, 2, 1, 0, -1, -2],
        &[i64::MIN, i64::MAX, 0, i64::MIN + 1, i64::MAX - 1, i64::MIN],
        &[0, 0x0100_000A, 5, 5, 0],
    ];
    for seq in int_seqs {
        assert_add_one_matches_merge(false, seq);
    }
    let float_vals: &[&[f64]] = &[
        &[1.5, 1.5, 0.5, 3.0, 2.0, 0.5, 3.0, -0.0, 0.0],
        &[
            f64::NEG_INFINITY,
            -1.0,
            0.0,
            1.0,
            f64::INFINITY,
            f64::NAN,
            f64::NAN,
        ],
        &[f64::NAN, 1.0, -1.0, f64::NEG_INFINITY, f64::INFINITY, 0.0],
    ];
    for seq in float_vals {
        let bits: Vec<i64> = seq.iter().map(|&f| f.to_bits() as i64).collect();
        assert_add_one_matches_merge(true, &bits);
    }
}
