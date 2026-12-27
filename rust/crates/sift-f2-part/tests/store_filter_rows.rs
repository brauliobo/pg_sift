#![allow(clippy::unwrap_used, clippy::expect_used)]

use sift_f2_part::store::filter::AttShape;
use sift_f2_part::store::filter::DynGranule;
use sift_f2_part::store::filter::DynQual;
use sift_f2_part::store::filter::DynTest;
use sift_f2_part::store::filter::DynZoneTypes;
use sift_f2_part::store::filter::GranuleFacts;
use sift_f2_part::store::filter::PruneShape;
use sift_f2_part::store::filter::SiftPruneLeaf;
use sift_f2_part::store::filter::SkipAnswer;
use sift_f2_part::store::filter::StorePrune;
use sift_f2_part::store::filter::ZoneAnswer;
use sift_f2_part::store::filter::prune_dyn_granule;
use sift_f2_part::store::filter::prune_granule;
use sift_f2_part::store::rows::PendingDeletes;
use sift_f2_part::store::rows::PointRows;
use sift_f2_part::store::rows::RowAnswer;
use sift_f2_part::store::rows::RowEval;
use sift_f2_part::store::rows::RowPred;
use sift_f2_part::store::rows::RowShape;
use sift_f2_part::store::rows::drop_pending_deletes;
use sift_f2_part::store::rows::eval_undecided;
use sift_f2_part::store::rows::point_candidates;
use sift_host::SiftError;

type Res<T> = Result<T, SiftError>;

struct Facts {
    patches: Option<u64>,
    zone: ZoneAnswer,
    admits: bool,
    skip: SkipAnswer,
    probed: usize,
}

impl GranuleFacts for Facts {
    fn patch_bloom(&mut self) -> Res<Option<u64>> {
        Ok(self.patches)
    }
    fn has_exception(&mut self, _: usize) -> Res<bool> {
        Ok(false)
    }
    fn zone_verdict(&mut self, _: usize, _: bool) -> Res<ZoneAnswer> {
        Ok(self.zone)
    }
    fn zone_admits(&mut self, _: usize) -> Res<bool> {
        Ok(self.admits)
    }
    fn skip_probe(&mut self, _: usize) -> Res<SkipAnswer> {
        self.probed += 1;
        Ok(self.skip)
    }
    fn dyn_prune(&mut self) -> Res<StorePrune> {
        Ok(StorePrune::Skip)
    }
}

#[test]
fn granule_verdicts() {
    use {SkipAnswer as S, StorePrune as P, ZoneAnswer as Z};
    // patches, zone, admits, skip, ndyn => verdict, decided, excepted, probes
    let cases = [
        (
            None,
            Z::NoRow,
            true,
            S::MayMatch,
            0,
            P::Zone,
            false,
            false,
            0,
        ),
        (
            None,
            Z::EveryRow,
            true,
            S::Prune,
            0,
            P::Keep,
            true,
            false,
            0,
        ),
        (
            None,
            Z::SomeRows,
            false,
            S::Prune,
            0,
            P::Zone,
            false,
            false,
            0,
        ),
        (
            None,
            Z::SomeRows,
            true,
            S::Prune,
            0,
            P::Skip,
            false,
            false,
            1,
        ),
        (
            None,
            Z::NoZones,
            true,
            S::PruneBloom,
            0,
            P::Bloom,
            false,
            false,
            1,
        ),
        (
            None,
            Z::SomeRows,
            true,
            S::AllMatch,
            0,
            P::Keep,
            true,
            false,
            1,
        ),
        (
            Some(1),
            Z::NoRow,
            false,
            S::Prune,
            0,
            P::Keep,
            false,
            true,
            0,
        ),
        (
            Some(2),
            Z::SomeRows,
            false,
            S::MayMatch,
            0,
            P::Keep,
            false,
            false,
            1,
        ),
        (
            None,
            Z::SomeRows,
            true,
            S::MayMatch,
            1,
            P::Skip,
            false,
            false,
            1,
        ),
    ];
    let leaves = [SiftPruneLeaf {
        att_bit: 1,
        phys_col: 0,
        has_query: true,
    }];
    for (patches, zone, admits, skip, ndyn, want, decided, excepted, probes) in cases {
        let mut facts = Facts {
            patches,
            zone,
            admits,
            skip,
            probed: 0,
        };
        let shape = PruneShape {
            leaves: &leaves,
            nzones: 1,
            ndyn,
            all_patched: false,
            point_excluded: false,
        };
        let (mut d, mut e) = ([true], [true]);
        assert_eq!(
            prune_granule(&mut facts, &shape, &mut d, &mut e).unwrap(),
            want
        );
        assert_eq!((d[0], e[0], facts.probed), (decided, excepted, probes));
    }
}

struct Dyn {
    atts: Vec<AttShape>,
    subcol: Option<i32>,
    types: u16,
    range: bool,
    point: bool,
}

impl DynGranule for Dyn {
    fn natts(&mut self) -> Res<i16> {
        Ok(self.atts.len() as i16)
    }
    fn att_shape(&mut self, attno: i16) -> Res<AttShape> {
        Ok(self.atts[attno as usize - 1])
    }
    fn delta_hits(&mut self, _: i16) -> Res<bool> {
        Ok(false)
    }
    fn subcol(&mut self, _: usize) -> Res<Option<i32>> {
        Ok(self.subcol)
    }
    fn zone(&mut self, _: i32) -> Res<Option<DynZoneTypes>> {
        Ok(Some(DynZoneTypes {
            type_mask: self.types,
            has_float: false,
        }))
    }
    fn str_may_match(&mut self, _: usize, _: i32) -> Res<bool> {
        Ok(self.point)
    }
    fn range_may_match(&mut self, _: usize, _: i32) -> Res<bool> {
        Ok(self.range)
    }
    fn int_may_match(&mut self, _: usize, _: i32) -> Res<bool> {
        Ok(self.point)
    }
}

#[test]
fn dynamic_zone_verdicts() {
    use {AttShape as A, StorePrune as P};
    const INT: u16 = 1 << 3;
    const STR: u16 = 1 << 5;
    let one = vec![A::Other, A::Jsonb];
    // atts, part attno, subcol, types, range, point, test => verdict
    let cases = [
        (
            &one,
            2,
            Some(0),
            INT,
            false,
            true,
            DynTest::I64Eq(1),
            P::Zone,
        ),
        (
            &one,
            2,
            Some(0),
            INT,
            true,
            false,
            DynTest::I64Eq(1),
            P::Skip,
        ),
        (
            &one,
            2,
            Some(0),
            INT,
            true,
            false,
            DynTest::I64Range(1, 2),
            P::Keep,
        ),
        (&one, 2, Some(0), STR, true, false, DynTest::StrEq, P::Skip),
        (
            &one,
            2,
            Some(0),
            STR | INT,
            false,
            false,
            DynTest::StrEq,
            P::Keep,
        ),
        (&one, 2, None, INT, true, true, DynTest::StrEq, P::Zone),
        (&one, 1, None, INT, true, true, DynTest::StrEq, P::Keep),
        (&one, 0, None, INT, true, true, DynTest::StrEq, P::Zone),
    ];
    for (atts, part, subcol, types, range, point, test, want) in cases {
        let mut host = Dyn {
            atts: atts.clone(),
            subcol,
            types,
            range,
            point,
        };
        let q = DynQual {
            attno: 2,
            test,
            guarded_num: false,
            unambig_str: false,
        };
        assert_eq!(
            prune_dyn_granule(&mut host, &[q], part, true, false).unwrap(),
            want
        );
    }
    let mut dropped = Dyn {
        atts: vec![A::Dropped, A::Jsonb],
        subcol: None,
        types: INT,
        range: true,
        point: true,
    };
    let q = DynQual {
        attno: 2,
        test: DynTest::StrEq,
        guarded_num: false,
        unambig_str: false,
    };
    assert_eq!(
        prune_dyn_granule(&mut dropped, &[q], 0, true, false).unwrap(),
        P::Keep
    );
}

/// Predicate `k` rejects `no[k]` and cannot decide `maybe[k]`.
struct Rows {
    cand: u64,
    no: [u64; 2],
    maybe: [u64; 2],
    seen: Vec<(usize, u64)>,
}

impl RowEval for Rows {
    fn candidates(&mut self, _: usize) -> Res<u64> {
        Ok(self.cand)
    }
    fn load_undecided(&mut self) -> Res<()> {
        Ok(())
    }
    fn refine(&mut self, k: usize) -> Res<bool> {
        self.cand &= !self.no[k];
        Ok(self.maybe[k] == 0)
    }
    fn eval(&mut self, k: usize, _: usize, rows: u64) -> Res<RowAnswer> {
        self.seen.push((k, rows));
        Ok(RowAnswer {
            no: self.no[k] & rows,
            maybe: self.maybe[k] & rows,
        })
    }
}

fn run(may_refine: bool, emit_maybe: bool, relaxed: bool) -> (bool, u64, u64, Vec<(usize, u64)>) {
    let mut host = Rows {
        cand: 0b1111,
        no: [0b0001, 0b0010],
        maybe: [0b0100, 0],
        seen: Vec::new(),
    };
    let preds = [
        RowPred {
            decided: false,
            relaxed,
        },
        RowPred::default(),
    ];
    let shape = RowShape {
        nrows: 4,
        may_refine,
        emit_maybe,
    };
    let (mut live, mut maybe) = ([u64::MAX], [0]);
    let ok = eval_undecided(&mut host, shape, &preds, &mut live, &mut maybe).unwrap();
    (ok, live[0], maybe[0], host.seen)
}

#[test]
fn undecided_rows_narrow_predicate_by_predicate() {
    let (ok, live, maybe, seen) = run(true, true, false);
    assert!(ok);
    assert_eq!((live, maybe), (0b1000, 0b0100));
    assert_eq!(seen, [(0, 0b1100), (1, 0b1100)]);
    assert_eq!(run(false, true, true).1, 0b1100);
    assert!(!run(false, false, false).0);
}

struct Sparse(Option<usize>);

impl PointRows for Sparse {
    fn point_rows(&mut self) -> Res<Option<usize>> {
        Ok(self.0)
    }
    fn verify(&mut self) -> Res<usize> {
        Ok(2)
    }
    fn row(&mut self, i: usize) -> Res<u16> {
        Ok([3, 65][i])
    }
}

#[test]
fn point_index_candidates() {
    for (rows, any, want) in [
        (Some(0), false, [0, 0]),
        (Some(2), true, [1 << 3, 1 << 1]),
        (None, true, [u64::MAX, 0b11_1111]),
    ] {
        let mut mask = [7u64; 2];
        assert_eq!(
            point_candidates(&mut Sparse(rows), 70, &mut mask).unwrap(),
            any
        );
        assert_eq!(mask, want);
    }
}

struct Deletes(bool);

impl PendingDeletes for Deletes {
    fn may_hit(&mut self) -> Res<bool> {
        Ok(self.0)
    }
    fn load_tids(&mut self) -> Res<()> {
        Ok(())
    }
    fn deleted(&mut self, _: usize, rows: u64) -> Res<u64> {
        Ok(rows & 0b101)
    }
}

#[test]
fn pending_deletes_leave_both_masks() {
    for (hit, want) in [(false, (0b011, 0b100)), (true, (0b010, 0))] {
        let (mut live, mut maybe) = ([0b011], [0b100]);
        drop_pending_deletes(&mut Deletes(hit), 3, &mut live, &mut maybe).unwrap();
        assert_eq!((live[0], maybe[0]), want);
    }
}
