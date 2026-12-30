//! The tail planner, the scan price and the size categories.

use sift_f2_wire::scan_cost::{ScanCostIn, prune_share, scan_cost, scattered_in_hit};
use sift_f2_wire::size_census::{Category, chunk_category, page_category, section_category};
use sift_f2_wire::tail_plan::{Extent, Part, Span, pick, pick_cut, worth_shrinking};

fn span(lo: u32, hi: u32, blocks: u64) -> Span {
    Span {
        kind: 0,
        lo,
        hi,
        blocks,
    }
}

#[test]
fn a_run_of_holders_is_picked_when_the_gap_pays_and_the_free_extents_hold_it() {
    let spans = [span(10, 100, 5), span(900, 990, 10), span(991, 1000, 9)];
    let (p, found) = pick(&spans, 1000, 50, 16);
    assert!(found);
    assert_eq!((p.top, p.run), (2, 2));
    assert_eq!((p.below_part, p.below_cut), (900, 900));
    assert!(!pick(&spans, 1000, 8, 16).1);
    assert!(!pick(&spans, 1200, 50, 16).1);
    assert_eq!(pick(&[], 10, 50, 1).0.top, -1);
}

#[test]
fn the_cut_copies_only_what_the_free_space_takes() {
    let low = [Extent {
        start: 0,
        nblocks: 100,
    }];
    let high = [Extent {
        start: 900,
        nblocks: 100,
    }];
    let part = |stream| Part {
        stream,
        meta_hi: 0,
        dv_hi: 0,
        dv_blocks: 0,
    };
    let spans = [span(0, 100, 100), span(900, 1000, 100)];
    let parts = [part(&low[..]), part(&high[..])];
    assert_eq!(
        pick_cut(&spans, &parts, 1000, true, 50, 16, 0),
        Some((950, true))
    );
    assert_eq!(
        pick_cut(&spans[..1], &parts[..1], 1000, true, 50, 16, 0),
        None
    );
    let pinned = [part(&low[..]), part(&[])];
    assert_eq!(
        pick_cut(&spans, &pinned, 1000, false, 50, 16, 0),
        Some((1000, false))
    );

    // On a 3.3M-block file, a 64 MiB (8,192-block) per-window move budget must
    // still produce an incremental cut (>= min_gap) even though 8,192 << 5% of hw.
    let big_hw = 3_323_030u32;
    let tail_ext = [Extent {
        start: big_hw - 100_000,
        nblocks: 100_000,
    }];
    let big_spans = [span(big_hw - 100_000, big_hw, 100_000)];
    let big_parts = [part(&tail_ext[..])];
    assert!(worth_shrinking(big_hw, 1_455_844));
    assert!(!worth_shrinking(1000, 40));
    assert_eq!(
        pick_cut(&big_spans, &big_parts, big_hw, true, 8_192, 4, big_hw - 1_455_844),
        Some((big_hw - 8_192, true))
    );
}

#[test]
fn scattered_hits_and_the_pruned_share_stay_in_range() {
    assert_eq!(scattered_in_hit(0.0), 0.0);
    assert!(scattered_in_hit(0.001) > 0.999);
    assert_eq!(prune_share(1.0, 1000.0, 1e-9, 10.0), 0.1);
    assert_eq!(prune_share(500.0, 1000.0, 1.0, 10.0), 0.5);
}

#[test]
fn random_pages_are_charged_only_past_the_buffer_pool() {
    let base = ScanCostIn {
        seq_page_cost: 1.0,
        random_page_cost: 4.0,
        shared_buffers: 10.0,
        block_size: 8192.0,
        total_rows: 8192.0,
        total_bytes: 8192.0 * 100.0,
        total_granules: 1.0,
        parts_surv: 1.0,
        f_prune: 1.0,
        filt_share: 1.0,
        io_reuse: 1.0,
        ..ScanCostIn::default()
    };
    assert_eq!(scan_cost(&base).total, 10.0 + 90.0 * 4.0);
    let fits = ScanCostIn {
        shared_buffers: 1000.0,
        ..base
    };
    assert_eq!(scan_cost(&fits).total, 100.0);
}

#[test]
fn every_chunk_section_and_page_has_its_category() {
    assert_eq!(chunk_category(0x0113), Category::GranuleTid);
    assert_eq!(chunk_category(2), Category::GranuleInt);
    assert_eq!(section_category(0x0002), Category::TidIndex);
    assert_eq!(section_category(0x040C), Category::ScopeDayblocks);
    assert_eq!(section_category(0x040F), Category::ScopeEntityMonth);
    assert_eq!(section_category(0x7FFF), Category::ScopeMeta);
    assert_eq!(page_category(46), Category::Directories);
    assert_eq!(page_category(33), Category::ManifestMeta);
}
