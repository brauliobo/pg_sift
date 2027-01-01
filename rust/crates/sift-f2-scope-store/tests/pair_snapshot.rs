use sift_f2_scope_store::cur_bridge_alg::{PairSnapshot, delta_journal_answers};

#[test]
fn parked_pairs_require_the_same_command_and_visible_transactions() {
    let live = PairSnapshot {
        xmin: 8,
        xmax: 16,
        curcid: 3,
        suboverflowed: false,
        subxcnt: 2,
        xip: &[9, 10],
        subxip: &[12, 13],
    };
    let copy = live.subxip.to_vec();
    assert_eq!(live, PairSnapshot { subxip: &copy, ..live });
    for other in [
        PairSnapshot { xmin: 7, ..live },
        PairSnapshot { xmax: 17, ..live },
        PairSnapshot { curcid: 4, ..live },
        PairSnapshot { suboverflowed: true, ..live },
        PairSnapshot { xip: &[9, 11], ..live },
        PairSnapshot { subxip: &[12, 14], ..live },
        PairSnapshot { subxip: &[12], subxcnt: 1, ..live },
    ] {
        assert_ne!(live, other);
    }
    let empty = PairSnapshot { subxip: &[], subxcnt: 0, ..live };
    assert_ne!(empty, PairSnapshot { subxcnt: -1, ..empty });
}

#[test]
fn journal_reuse_observes_the_raw_count_before_filtering() {
    for cap in 0..10 {
        assert_eq!(delta_journal_answers(true, false, 4, 7, cap), cap >= 4);
        assert_eq!(delta_journal_answers(false, true, 8, 7, cap), cap <= 7);
    }
}
