use sift_f2_cube::extrema_sub::{
    dset_normalize_slice, dset_slice_contains_all, ext_sub2_raw, time_add_one, time_sub,
};
use sift_f2_cube::router::{
    SiftScopeRoutePart, intersect_pass, router_filter_spans, router_part_granules, router_sparse,
};
use sift_f2_cube::shape::ext_pack_make;

#[test]
fn router_filter_and_intersect() {
    let pa = [SiftScopeRoutePart {
        part_gen: 10,
        base: 0,
        phys_first: 0,
        ngranules: 16,
        wanted: true,
    }];
    let pb = [SiftScopeRoutePart {
        part_gen: 10,
        base: 0,
        phys_first: 0,
        ngranules: 16,
        wanted: true,
    }];
    let wa = [0b1010_0101u64];
    let wb = [0b1100_0101u64];
    let (nruns, ngrans) = intersect_pass((16, &wa), &pa, (16, &wb), &pb, None);
    assert_eq!((nruns, ngrans), (1, 16));
    let mut dst_w = [0u64; 1];
    let mut dst_p = [SiftScopeRoutePart::default(); 1];
    let mut kept = 0u64;
    let _ = intersect_pass(
        (16, &wa),
        &pa,
        (16, &wb),
        &pb,
        Some((&mut dst_w, &mut dst_p, &mut kept)),
    );
    assert_eq!(kept, 3);
    assert_eq!(dst_w[0], 0b1000_0101u64);
    assert!(router_sparse(&dst_w, &dst_p, 10, 16));
    let mut out = [0u32; 8];
    let got = router_part_granules(&dst_w, &dst_p, 10, 16, &mut out, 8);
    assert_eq!(got, 3);
    assert_eq!(&out[..3], &[0, 2, 7]);
    let mut spans = [[0, 2], [3, 7], [7, 8]];
    let nsp = router_filter_spans(16, &dst_w, &dst_p, 10, &mut spans);
    assert_eq!(nsp, 2);
}

#[test]
fn extrema_sub_runner_up_and_dset_normalize() {
    let (mut dmin, mut dmax) = (10i64, 50i64);
    let (mut dmin_c, mut dmax_c) = (1u32, 2u32);
    let (mut dmin2_p, mut dmax2_p) = (ext_pack_make(5, 3), ext_pack_make(4, 1));
    let lost = ext_sub2_raw(
        false,
        true,
        5,
        &mut dmin,
        &mut dmax,
        &mut dmin_c,
        &mut dmax_c,
        &mut dmin2_p,
        &mut dmax2_p,
        10,
        12,
        1,
        1,
        0,
        0,
    );
    assert!(!lost);
    assert_eq!(dmin, 15);
    assert_eq!(dmin_c, 3);
    assert_eq!(dmax, 50);
    assert_eq!(dmax_c, 2);

    let (mut has_t, mut tmin, mut tmax, mut tnn, mut tc1, mut tc2) = (false, 0, 0, 0, 0, 0);
    time_add_one(
        &mut has_t, &mut tmin, &mut tmax, &mut tnn, &mut tc1, &mut tc2, 100,
    );
    time_add_one(
        &mut has_t, &mut tmin, &mut tmax, &mut tnn, &mut tc1, &mut tc2, 200,
    );
    let tlost = time_sub(
        &mut has_t, &mut tmin, &mut tmax, &mut tnn, &mut tc1, &mut tc2, true, 100, 100, 1, 1, 1, 1,
    );
    assert!(tlost);

    let mut ids = [1, 5, 9, 5, 2, 9, 3];
    let u = dset_normalize_slice(&mut ids, 3, 16);
    assert_eq!(u, Some(5));
    assert_eq!(&ids[..5], &[1, 2, 3, 5, 9]);
    assert!(dset_slice_contains_all(&ids[..5], &[1, 5, 9]));
    assert!(!dset_slice_contains_all(&ids[..5], &[1, 4]));
}
