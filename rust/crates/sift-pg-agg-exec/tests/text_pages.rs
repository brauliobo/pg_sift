#![cfg(feature = "host-pg")]

use sift_host::SiftError;
use sift_pg_agg_exec::text::{CSiftPageMatch, sift_rs_text_recheck_page, sift_rs_text_union_pick};
use sift_pg_base::zero::FromZeros;

#[test]
fn recheck_skips_sure_rows_and_stops_on_error() {
    let mut page = CSiftPageMatch { blk: 9, recheck: true, ..FromZeros::new_zeroed() };
    page.offmask[0] = 1 | (1 << 63);
    page.sure[0] = 1;
    page.offmask[1] = 7;
    let mut seen = Vec::new();
    let result = sift_rs_text_recheck_page(&mut page, |blk, off| {
        seen.push((blk, off));
        match off {
            64 => Ok(false),
            65 => Ok(true),
            _ => Err(SiftError::invariant("recheck failed")),
        }
    });
    assert!(result.is_err());
    assert_eq!(seen, [(9, 64), (9, 65), (9, 66)]);
    assert_eq!(&page.offmask[..2], &[1, 7]);
}

#[test]
fn union_combines_only_active_arms_on_the_first_block() {
    for n in [4, 32, 33] {
        let mut pages = vec![CSiftPageMatch { blk: 8, ..FromZeros::new_zeroed() }; n];
        let mut active = vec![true; n];
        active[0] = false;
        pages[0].blk = 1;
        pages[1].blk = 2;
        pages[1].offmask[0] = 3;
        pages[n - 1].blk = 2;
        pages[n - 1].offmask[0] = 6;
        let mut out = CSiftPageMatch::new_zeroed();
        let mut matched = vec![-1; n];
        assert_eq!(sift_rs_text_union_pick(&active, &pages, &mut out, &mut matched), Some(2));
        assert_eq!(&matched[..2], &[1, n as i32 - 1]);
        assert_eq!((out.blk, out.offmask[0]), (2, 7));
        active.fill(false);
        assert_eq!(sift_rs_text_union_pick(&active, &pages, &mut out, &mut matched), None);
    }
}
