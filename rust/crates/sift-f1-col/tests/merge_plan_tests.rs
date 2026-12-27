use sift_f1_col::merge_plan::{
    NO_SUPERBLOCK, TidInputs, ViewSegs, key_chain, mark_key_overlap, mark_overlays,
    merge_by_superblock, ranges_meet,
};
use sift_host::SiftError;

struct Inputs {
    rows: Vec<Vec<u32>>,
    window: Vec<(usize, u32)>,
    written: Vec<(u32, Vec<usize>)>,
}

impl TidInputs for Inputs {
    fn head(&mut self, input: usize) -> Result<u32, SiftError> {
        Ok(self.rows[input].first().copied().unwrap_or(NO_SUPERBLOCK))
    }

    fn take(&mut self, input: usize, sb: u32) -> Result<(), SiftError> {
        while self.rows[input].first() == Some(&sb) {
            self.window.push((input, self.rows[input].remove(0)));
        }
        Ok(())
    }

    fn emit(&mut self, sb: u32) -> Result<(), SiftError> {
        let from = self.window.drain(..).map(|(input, at)| {
            assert_eq!(at, sb);
            input
        });
        self.written.push((sb, from.collect()));
        Ok(())
    }
}

#[test]
fn merges_the_inputs_superblock_by_superblock() {
    let rows = vec![vec![1, 1, 4], vec![], vec![0, 4, 9]];
    let mut inputs = Inputs {
        rows,
        window: Vec::new(),
        written: Vec::new(),
    };
    merge_by_superblock(&mut inputs, 3).unwrap();
    assert_eq!(
        inputs.written,
        [(0, vec![2]), (1, vec![0, 0]), (4, vec![0, 2]), (9, vec![2])]
    );
}

#[test]
fn a_merge_of_nothing_writes_nothing() {
    let mut inputs = Inputs {
        rows: Vec::new(),
        window: Vec::new(),
        written: Vec::new(),
    };
    merge_by_superblock(&mut inputs, 0).unwrap();
    assert!(inputs.written.is_empty());
}

#[test]
fn the_segment_with_fewer_rows_per_unit_of_a_shared_superblock_is_an_overlay() {
    let spans = vec![vec![(0, 9)], vec![(5, 5)], vec![(20, 30)], vec![(0, 30)]];
    let segs = ViewSegs {
        docs: &[1000, 10, 500, 5],
        generation: &[1, 2, 3, 4],
        units: &[10, 1, 11, 31],
        spans: &spans,
        by_tid: &[false, false, false, true],
    };
    let mut over = [false; 4];
    mark_overlays(&segs, &mut over);
    assert_eq!(over, [false, true, false, true]);
}

#[test]
fn equal_density_makes_the_older_segment_the_overlay() {
    let spans = vec![vec![(0, 1)], vec![(1, 2)]];
    let segs = ViewSegs {
        docs: &[10, 10],
        generation: &[2, 1],
        units: &[1, 1],
        spans: &spans,
        by_tid: &[false; 2],
    };
    let mut over = [false; 2];
    mark_overlays(&segs, &mut over);
    assert_eq!(over, [false, true]);
}

#[test]
fn key_overlap_keeps_meeting_overlays_and_marks_partitions_that_meet() {
    let keys = [(0, 10), (5, 15), (20, 30), (8, 9)];
    let cases = [
        (false, [true, true, false, false], 2),
        (true, [false; 4], 0),
    ];
    for (after_build, expected, count) in cases {
        let mut over = [true; 4];
        let mut key_over = [false; 4];
        let n = mark_key_overlap(
            &keys,
            &[true, true, true, false],
            after_build,
            &mut over,
            &mut key_over,
        );
        assert_eq!(
            (over, key_over, n),
            ([true, true, false, true], expected, count)
        );
    }
}

#[test]
fn ranges_that_touch_at_an_end_do_not_meet() {
    assert!(!ranges_meet((0, 5), (5, 9)));
    assert!(ranges_meet((0, 6), (5, 9)));
}

#[test]
fn scope_segments_chain_when_no_two_meet() {
    type Case<'a> = (&'a [(i64, i64)], (bool, bool));
    let cases: [Case<'_>; 4] = [
        (&[(0, 5), (5, 9)], (true, false)),
        (&[(3, 3), (3, 3)], (true, true)),
        (&[(0, 5), (4, 9)], (false, false)),
        (&[], (true, false)),
    ];
    for (keys, expected) in cases {
        assert_eq!(key_chain(keys), expected, "{keys:?}");
    }
}
