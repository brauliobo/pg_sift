use sift_cost::star::dim_cost::STAR_SSC_INT;
use sift_cost::star::dim_cost::STAR_SSC_STR;
use sift_cost::star::dim_cost::star_arena_grown_calc;
use sift_cost::star::dim_cost::star_dense_bytes_calc;
use sift_cost::star::dim_cost::star_dense_cap_slots;
use sift_cost::star::dim_cost::star_dense_next_slot;
use sift_cost::star::dim_cost::star_hash_bytes_calc;
use sift_cost::star::dim_cost::star_min_hash_bytes_calc;
use sift_cost::star::dim_cost::star_payload_width;
use sift_cost::star::dim_cost::star_table_est_calc;
use sift_cost::star::dim_cost::{StarDenseEstCalcArgs, star_dense_est_calc};
use sift_cost::star::dim_cost::{StarDensePlanReserveArgs, star_dense_plan_reserve};
use sift_cost::tdigest_codec::{
    SiftTDigestCentroid, TD_WIRE_HDR_BYTES, TDigestMeta, decode_wire_centroids, decode_wire_header,
    encode_wire, eval_disc, eval_quantile,
};

#[test]
fn tdigest_quantiles_and_wire_codec_roundtrip() {
    let mut meta = TDigestMeta {
        compression: 100.0,
        total_weight: 10.0,
        min_val: 1.0,
        max_val: 10.0,
        neg_inf_count: 0,
        pos_inf_count: 0,
        nan_count: 0,
    };
    let cents = [
        SiftTDigestCentroid {
            mean: 2.0,
            weight: 4.0,
        },
        SiftTDigestCentroid {
            mean: 8.0,
            weight: 6.0,
        },
    ];

    assert_eq!(eval_quantile(&meta, &cents, 0.0), 1.0);
    assert_eq!(eval_quantile(&meta, &cents, 1.0), 10.0);
    let q50 = eval_quantile(&meta, &cents, 0.5);
    assert!(q50 > 2.0 && q50 < 8.0, "unexpected median {q50}");
    assert_eq!(eval_disc(&meta, &cents, 0.4), 2.0);
    assert_eq!(eval_disc(&meta, &cents, 0.5), 8.0);

    // Special values handling.
    assert!(meta.record_special(f64::NEG_INFINITY));
    assert!(meta.record_special(f64::INFINITY));
    assert!(meta.record_special(f64::NAN));
    assert!(!meta.record_special(42.0));
    assert_eq!(meta.total_count_u64(), 13);
    assert_eq!(eval_quantile(&meta, &cents, 0.0), f64::NEG_INFINITY);
    assert!(eval_quantile(&meta, &cents, 1.0).is_nan());

    // Wire encode/decode round-trip.
    let need = TD_WIRE_HDR_BYTES + cents.len() * 16;
    let mut small = vec![0u8; need - 1];
    assert_eq!(encode_wire(&meta, &cents, &mut small), 0);

    let mut buf = vec![0u8; need];
    assert_eq!(encode_wire(&meta, &cents, &mut buf), need);
    let (dec_meta, ncents) = decode_wire_header(&buf).expect("valid header");
    assert_eq!(ncents, 2);
    assert_eq!(dec_meta, meta);
    let mut dec_cents = vec![SiftTDigestCentroid::default(); ncents as usize];
    decode_wire_centroids(&buf, &mut dec_cents);
    assert_eq!(dec_cents, cents);

    // Corrupt magic rejected.
    buf[0] ^= 0xFF;
    assert!(decode_wire_header(&buf).is_none());
}

#[test]
fn star_dim_cost_dense_and_hash_planning() {
    assert_eq!(star_payload_width(0), 1);
    assert_eq!(star_payload_width(127), 1);
    assert_eq!(star_payload_width(128), 2);
    assert_eq!(star_payload_width(40_000), 4);
    assert_eq!(star_payload_width(1i64 << 40), 8);

    let dhas = [0u64, 1u64 << 5, 1u64 << 63];
    assert_eq!(star_dense_next_slot(&dhas, 192, 0), 69);
    assert_eq!(star_dense_next_slot(&dhas, 192, 70), 191);
    assert_eq!(star_dense_next_slot(&dhas, 192, 192), 192);

    assert_eq!(star_arena_grown_calc(0, 0, 100), 1024);
    assert_eq!(star_arena_grown_calc(100, 1024, 500), 1024);
    assert_eq!(star_arena_grown_calc(900, 1024, 500), 2048);

    let kcls = [STAR_SSC_INT];
    let pcls = [STAR_SSC_INT, STAR_SSC_STR];
    let pwidth = [1u8, 8u8];
    let db = star_dense_bytes_calc(2, &pcls, &pwidth, 64, 1024);
    assert!(db > 1024);
    assert!(star_min_hash_bytes_calc(1, 2, &kcls, &pcls, false) >= 1024);
    assert!(
        star_hash_bytes_calc(1, 2, &kcls, &pcls, false, 200, 2048)
            > star_hash_bytes_calc(1, 2, &kcls, &pcls, false, 50, 0)
    );
    assert!(star_table_est_calc(1, 2, &kcls, &pcls, false, 100.0, 16.0) > 0.0);
    assert!(
        star_dense_est_calc(StarDenseEstCalcArgs {
            dense_shape: true,
            npay: 2,
            pcls: &pcls,
            pwidth: &pwidth,
            budget: 1 << 20,
            dense_max_limit: 1 << 20,
            nrows: 100.0,
            span: 200.0,
            str_bytes: 8.0
        }) > 0.0
    );
    assert_eq!(
        star_dense_est_calc(StarDenseEstCalcArgs {
            dense_shape: false,
            npay: 2,
            pcls: &pcls,
            pwidth: &pwidth,
            budget: 1 << 20,
            dense_max_limit: 1 << 20,
            nrows: 100.0,
            span: 200.0,
            str_bytes: 8.0
        }),
        -1.0
    );

    let cap_lim = star_dense_cap_slots(2, &pcls, &pwidth, 1 << 20, 0);
    let plan = star_dense_plan_reserve(StarDensePlanReserveArgs {
        nkeys: 1,
        npay: 2,
        kcls: &kcls,
        pcls: &pcls,
        old_pwidth: &pwidth,
        new_pwidth: &[4u8, 8u8],
        is_period: false,
        dense_span: 0,
        est_rows: 100,
        budget: 1 << 20,
        dcap: 0,
        dbase: 0,
        nrows: 0,
        hull_min: i64::MAX,
        hull_max: i64::MIN,
        arena_cap: 0,
        grown_arena_cap: 0,
        strs: 0,
        k: 42,
        cap_lim,
    })
    .expect("initial dense reserve succeeds");
    assert!(plan.pay_grows);
    assert!(plan.need_widen);
    assert_eq!(plan.new_base, 42);
    assert!(plan.new_cap >= 64);
}
