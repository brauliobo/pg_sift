use sift_f1_store::seg_net_records::NetAggC;

fn with_sum(sum_f: f64) -> NetAggC {
    NetAggC {
        nvals: 9,
        sum_f,
        ..NetAggC::default()
    }
}

#[test]
fn nan_sums_are_the_same_whatever_their_payload() {
    let payload = f64::from_bits(f64::NAN.to_bits() | 7);
    for other in [f64::NAN, -f64::NAN, payload] {
        assert!(with_sum(f64::NAN).same_sums(&with_sum(other)));
    }
}

#[test]
fn different_sums_are_reported() {
    for (a, b) in [(f64::NAN, 1.0), (1.0, 2.0), (0.0, -0.0), (f64::INFINITY, f64::NEG_INFINITY)] {
        assert!(!with_sum(a).same_sums(&with_sum(b)));
        assert!(with_sum(b).same_sums(&with_sum(b)));
    }
}

#[test]
fn every_field_counts() {
    let base = with_sum(f64::NAN);
    let changed = [
        NetAggC { nvals: 1, ..base },
        NetAggC { nnull: 1, ..base },
        NetAggC { min: 1, ..base },
        NetAggC { max: 1, ..base },
        NetAggC { sum: [1, 0], ..base },
        NetAggC { sum: [0, 1], ..base },
        NetAggC { sumsq: [1, 0], ..base },
        NetAggC { sumsq: [0, 1], ..base },
        NetAggC { zflags: 1, ..base },
        NetAggC { flags: 1, ..base },
        NetAggC { has_sums: 1, ..base },
    ];
    assert!(changed.iter().all(|c| !base.same_sums(c)));
}
