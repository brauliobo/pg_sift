use sift_f2_derived::parallel::{
    BuildSpec, DEFER_BUDGET, DEFER_CURSOR, PartDisp, PartPlanFlags, ResumeSplit, ScanAction,
    ScanPart, SiftDerivedRefreshScan, SourceShape, build_bytes, build_shape, dirty_layout,
    dirty_record_cap, parallel_resume_allowed, part_disp, plan_resume_split,
    single_part_preagg_by_range_ok,
};
use sift_f2_wire::epoch_wire::SiftDerivedResumeCursor;

const GRANULAR: BuildSpec = BuildSpec {
    preagg: true,
    granular: true,
    lookup: false,
    dict_leaves: false,
};

fn source(ngranules: u32) -> SourceShape {
    SourceShape {
        ngranules,
        splittable: true,
    }
}

#[test]
fn dirty_layout_offsets_are_ordered_and_aligned() {
    let l = dirty_layout(2, 3, 4, 1);
    assert_eq!(l.records_off, 640);
    assert!(l.ranges_off > l.records_off && l.priors_off == l.ranges_off + 64);
    assert!(l.bytes > l.priors_off && l.bytes.is_multiple_of(8));
    assert_eq!(dirty_record_cap([(0, 3), (5, 5)].into_iter()), Some(4));
    assert_eq!(dirty_record_cap([(0, u32::MAX)].into_iter()), None);
}

#[test]
fn one_large_part_splits_by_range_and_many_parts_by_part() {
    let one = build_shape(GRANULAR, [source(8)].into_iter(), 8).unwrap();
    assert_eq!(
        (one.nworkers, one.nranges, one.record_cap, one.batched),
        (4, 5, 8, true)
    );
    let many = build_shape(GRANULAR, [source(2), source(0), source(3)].into_iter(), 8).unwrap();
    assert_eq!((many.nworkers, many.nranges, many.record_cap), (2, 0, 6));
    assert_eq!(build_shape(GRANULAR, [source(1)].into_iter(), 8), None);
    assert_eq!(build_shape(GRANULAR, [source(8)].into_iter(), 0), None);
    let (range, total) = build_bytes(one, 1, 1 << 20, 0);
    assert_eq!(range, 1 << 18);
    assert!(total > range);
    assert_eq!(build_bytes(many, 3, 1 << 20, 0).0, 0);
}

#[test]
fn disposition_prefers_reuse_then_deferral_then_work() {
    let dirty = PartPlanFlags::default();
    let old = PartPlanFlags {
        has_old: true,
        covered: true,
        ..dirty
    };
    let cases = [
        (
            PartPlanFlags {
                reuse: true,
                ..dirty
            },
            true,
            (PartDisp::CleanCarry, 0),
        ),
        (
            PartPlanFlags {
                after_target: true,
                ..old
            },
            false,
            (PartDisp::DeferredCarry, DEFER_CURSOR),
        ),
        (dirty, true, (PartDisp::DeferredPending, DEFER_BUDGET)),
        (
            PartPlanFlags {
                has_lineage: true,
                ..dirty
            },
            false,
            (PartDisp::Lineage, 0),
        ),
        (dirty, false, (PartDisp::Rebuild, 0)),
    ];
    for (flags, budget, want) in cases {
        assert_eq!(part_disp(flags, budget), want, "{flags:?}");
    }
}

#[test]
fn scan_defers_past_the_byte_cap_and_resumes_after_the_last_dirty_part() {
    let mut scan = SiftDerivedRefreshScan {
        cap: 10,
        par_min: 1,
        by_granule: true,
        ..SiftDerivedRefreshScan::default()
    };
    let mut reasons = 0;
    let part = |part_gen| ScanPart {
        part_gen,
        admit_bytes: 10,
        ..ScanPart::default()
    };
    assert_eq!(
        scan.step(part(4), &mut reasons),
        (PartDisp::Rebuild, ScanAction::SplitDirty)
    );
    assert_eq!(
        scan.step(part(5), &mut reasons),
        (PartDisp::DeferredPending, ScanAction::Keep)
    );
    assert_eq!(
        (reasons, scan.total_dirty, scan.ndirty_parts),
        (DEFER_BUDGET, 2, 1)
    );
    assert!(scan.splits_ranges(1, 4));
    assert!(!scan.splits_ranges(1, 1) && !scan.splits_ranges(0, 4));
    let (more, next) = scan.outcome(SiftDerivedResumeCursor::default(), false, 9);
    assert_eq!(
        (more, next),
        (true, Some(SiftDerivedResumeCursor::with_target(4, 0, 9)))
    );
}

#[test]
fn a_preagg_part_with_prior_output_aborts_the_parallel_scan() {
    let mut scan = SiftDerivedRefreshScan {
        preagg: true,
        ..SiftDerivedRefreshScan::default()
    };
    let old = ScanPart {
        flags: PartPlanFlags {
            has_old: true,
            ..PartPlanFlags::default()
        },
        ..ScanPart::default()
    };
    assert_eq!(scan.step(old, &mut 0).1, ScanAction::Abort);
    assert!(!scan.splits_ranges(3, 4));
}

#[test]
fn mid_part_resume_stays_parallel_for_by_granule_and_falls_back_otherwise() {
    assert!(parallel_resume_allowed(true, 64));
    assert!(parallel_resume_allowed(false, 0));
    assert!(!parallel_resume_allowed(false, 64));

    let split = plan_resume_split(true, 64, 256);
    assert_eq!(
        split,
        Some(ResumeSplit {
            carried_prefix: (0, 64),
            dirty_range: (64, 256),
        })
    );
    assert_eq!(
        plan_resume_split(true, 0, 256),
        Some(ResumeSplit {
            carried_prefix: (0, 0),
            dirty_range: (0, 256),
        })
    );
    assert_eq!(
        plan_resume_split(true, 256, 256),
        Some(ResumeSplit {
            carried_prefix: (0, 0),
            dirty_range: (0, 256),
        })
    );
    assert_eq!(plan_resume_split(false, 64, 256), None);

    let mut scan = SiftDerivedRefreshScan {
        by_granule: true,
        deferred_before: true,
        ..SiftDerivedRefreshScan::default()
    };
    let (more, next) = scan.outcome(SiftDerivedResumeCursor::default(), false, 7);
    assert_eq!((more, next), (true, None));
    scan.deferred_before = false;
    assert_eq!(
        scan.outcome(SiftDerivedResumeCursor::default(), false, 7),
        (false, None)
    );
}

#[test]
fn single_part_preagg_by_range_eligibility_matches_parallel_build_rules() {
    assert!(single_part_preagg_by_range_ok(
        false, true, 1, 1, false, false, false, false, 64
    ));
    assert!(single_part_preagg_by_range_ok(
        false, true, 1, 1, false, false, false, false, 2
    ));

    let ineligible = [
        (
            "by_granule",
            true,
            true,
            1,
            1,
            false,
            false,
            false,
            false,
            64,
        ),
        (
            "not_part_preagg",
            false,
            false,
            1,
            1,
            false,
            false,
            false,
            false,
            64,
        ),
        (
            "multi_dirty_parts",
            false,
            true,
            2,
            1,
            false,
            false,
            false,
            false,
            64,
        ),
        (
            "multi_dirty_ranges",
            false,
            true,
            1,
            2,
            false,
            false,
            false,
            false,
            64,
        ),
        (
            "has_lookup",
            false,
            true,
            1,
            1,
            true,
            false,
            false,
            false,
            64,
        ),
        (
            "has_dict_leaves",
            false,
            true,
            1,
            1,
            false,
            true,
            false,
            false,
            64,
        ),
        ("patched", false, true, 1, 1, false, false, true, false, 64),
        ("has_dv", false, true, 1, 1, false, false, false, true, 64),
        (
            "single_granule",
            false,
            true,
            1,
            1,
            false,
            false,
            false,
            false,
            1,
        ),
        (
            "zero_granules",
            false,
            true,
            1,
            1,
            false,
            false,
            false,
            false,
            0,
        ),
    ];
    for (name, bg, pp, ndp, ndr, lk, dl, patched, dv, ng) in ineligible {
        assert!(
            !single_part_preagg_by_range_ok(bg, pp, ndp, ndr, lk, dl, patched, dv, ng),
            "case {name} must not be by_range-eligible"
        );
    }
}
