use sift_f2_cube::abi_types_core::ScopeGenerationRunV3C as Run;
use sift_f2_scope_store::lineage_remap::{Relocation, TrackedRun, relocate};

fn original() -> TrackedRun {
    Run { local_base: 100, part_gen: 1, physical_first: 10, granule_count: 8 }.into()
}

#[test]
fn every_subrange_keeps_local_positions_and_can_be_restored() {
    for start in 8..20 {
        for count in 1..12 {
            let mut runs = vec![original()];
            relocate(&mut runs, &mut [Relocation { source: (1, start), target: (2, 30), count }]);
            relocate(&mut runs, &mut [Relocation { source: (2, 31), target: (3, 60), count: 2 }]);
            let mut pos = 10;
            for mut tracked in runs {
                let r = tracked.run;
                assert_eq!(r.local_base, 100 + u64::from(pos - 10));
                for i in 0..r.granule_count {
                    let x = pos + i;
                    let expected = if !(start..start + count).contains(&x) {
                        (1, x)
                    } else if (1..3).contains(&(x - start)) {
                        (3, 60 + x - start - 1)
                    } else {
                        (2, 30 + x - start)
                    };
                    assert_eq!((r.part_gen, r.physical_first + i), expected);
                }
                tracked.restore();
                assert_eq!((tracked.run.part_gen, tracked.run.physical_first), (1, pos));
                pos += r.granule_count;
            }
            assert_eq!(pos, 18);
        }
    }
}

#[test]
fn overlapping_or_invalid_maps_leave_the_whole_event_unapplied() {
    let a = Relocation { source: (1, 10), target: (2, 20), count: 3 };
    for (source, target) in [((1, 12), (2, 30)), ((1, 14), (2, 22)), ((1, 14), (2, u32::MAX)), ((1, 14), (0, 30))] {
        let mut runs = vec![original()];
        relocate(&mut runs, &mut [a, Relocation { source, target, count: 2 }]);
        assert_eq!(runs, [original()]);
    }
}
