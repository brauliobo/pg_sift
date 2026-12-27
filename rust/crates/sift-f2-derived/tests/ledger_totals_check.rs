use sift_f2_derived::check::{
    Linked, Recorded, Totals, granules_agree, ledger_totals, totals_agree,
};
use sift_f2_derived::record::SIFT_DERIVED_CONTRIB_GEN_BASE;
use sift_f2_wire::caps::SIFT_DERIVED_RETAINED;

fn link(src_gen: u64, derived_gen: u64, flags: u32) -> Linked {
    Linked {
        src_gen,
        derived_gen,
        flags,
        nrows: 10,
        nbytes: 100,
    }
}

#[test]
fn rows_skip_synthetic_and_retained_links_and_payloads_count_once() {
    let links = [
        (link(1, 7, 0), true),
        (link(2, 7, 0), false),
        (link(SIFT_DERIVED_CONTRIB_GEN_BASE, 8, 0), true),
        (link(3, 9, SIFT_DERIVED_RETAINED), true),
        (link(4, 0, 0), true),
    ];
    let t = ledger_totals(links.into_iter());
    assert_eq!((t.rows, t.bytes, t.slack), (20, 300, 3 * (8192 - 100)));
}

#[test]
fn totals_must_match_header_meta_and_slack() {
    let found = Totals {
        rows: 20,
        bytes: 300,
        slack: 5,
    };
    let ok = Recorded {
        linked_rows: 20,
        meta_rows: 20,
        header_bytes: 300,
        meta_bytes: 300,
        slack: Some(5),
        scope_base_rows: false,
    };
    assert!(totals_agree(found, ok));
    assert!(totals_agree(found, Recorded { slack: None, ..ok }));
    let scoped = Recorded {
        linked_rows: 9,
        meta_rows: 9,
        scope_base_rows: true,
        ..ok
    };
    assert!(totals_agree(found, scoped));
    for bad in [
        Recorded {
            linked_rows: 19,
            ..ok
        },
        Recorded {
            meta_rows: 19,
            ..ok
        },
        Recorded {
            header_bytes: 1,
            ..ok
        },
        Recorded {
            meta_bytes: 1,
            ..ok
        },
        Recorded {
            slack: Some(6),
            ..ok
        },
    ] {
        assert!(!totals_agree(found, bad), "{bad:?}");
    }
}

#[test]
fn a_shorter_packed_cube_is_only_valid_at_its_resume_point() {
    let cases = [
        ((4, 4, 9, None), true),
        ((4, 2, 0, Some(2)), true),
        ((4, 2, 0, Some(3)), false),
        ((4, 2, 9, Some(2)), false),
        ((4, 5, 0, Some(5)), false),
    ];
    for ((base, packed, synced, resume), want) in cases {
        assert_eq!(
            granules_agree(base, packed, synced, resume),
            want,
            "{base} {packed}"
        );
    }
}
