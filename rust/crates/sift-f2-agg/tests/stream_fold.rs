//! The fold of several arms over one stream: alone, with a crew of threads, and against a plain model.

use sift_f2_agg::unnest::stream::crew::{Crew, Limits};
use sift_f2_agg::unnest::stream::fold::{Halt, StreamFold, StreamTarget};
use sift_f2_agg::unnest::stream::outer::{Argument, OuterAgg, OuterArm, OuterBatch, OuterShape, Source, Spine};
use sift_f2_agg::unnest::stream::slice::StreamSlice;
use sift_f2_agg::unnest::stream::{ArmKeys, Folding, MAX_AGGS, StreamRow, StreamShape, Words};
use sift_host::SiftError;
use sift_vec::{ColData, ColVec, VEC_LEN, VEC_WORDS, Validity};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::thread::JoinHandle;

const NKEYS: usize = 3;
const ROOMY: u64 = 64 << 20;

#[derive(Clone, Copy, Debug)]
struct Row {
    key: [Option<i64>; NKEYS],
    score: Option<f64>,
    counted: bool,
}

type GroupKey = (u8, Vec<Option<i64>>);
type OuterKey = (Option<i64>, Option<i64>);

/// The rows that an outer group counts, the sum of its counts, the sum of its averages, and its facts.
#[derive(Clone, Debug, Default, PartialEq)]
struct OuterSums {
    rows: i64,
    counts: i128,
    averages: f64,
    facts: u64,
    distinct: BTreeSet<i64>,
}

#[derive(Default)]
struct Collected {
    groups: BTreeMap<GroupKey, (i64, Option<f64>)>,
    outer: BTreeMap<OuterKey, OuterSums>,
    outer_facts: BTreeSet<(OuterKey, i64)>,
    merges: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Workers {
    Fold,
    Fail,
}

struct Target<'a> {
    collected: &'a mut Collected,
    workers: Workers,
    crew: Option<(Arc<Crew>, Vec<JoinHandle<()>>)>,
}

impl Drop for Target<'_> {
    fn drop(&mut self) {
        if let Some((crew, threads)) = self.crew.take() {
            crew.stop();
            threads.into_iter().for_each(|thread| thread.join().expect("a worker"));
        }
    }
}

/// The word that the outer query groups by: the second key, or a constant for the arm that has only the id.
fn outer_key(arm: u8, key: &[Option<i64>]) -> OuterKey {
    (if arm == 2 { Some(-7) } else { key[1] }, Some(i64::from(arm)))
}

impl StreamTarget for Target<'_> {
    fn row(&mut self, row: &StreamRow<Words>) -> Result<(), SiftError> {
        let key: Vec<_> = (0..NKEYS).map(|k| (row.key_valid >> k & 1 != 0).then(|| row.key[k])).collect();
        let average = (row.values_valid & 2 != 0).then(|| f64::from_bits(row.values[1] as u64));
        let count = row.values[0] as i64;
        let to = outer_key(row.arm, &key);
        let sums = self.collected.outer.entry(to).or_default();
        sums.rows += 1;
        sums.counts += i128::from(count);
        sums.averages += average.unwrap_or(0.0);
        sums.distinct.insert(count);
        if let Some(id) = key[0] {
            sums.facts += u64::from(self.collected.outer_facts.insert((to, id)));
        }
        assert!(self.collected.groups.insert((row.arm, key), (count, average)).is_none(), "a group came twice");
        Ok(())
    }

    fn merge(&mut self, batch: &OuterBatch) -> Result<(), SiftError> {
        self.collected.merges += 1;
        for part in batch.parts() {
            let naggs = part.sums.len() / part.groups.len();
            let key = |at: usize| {
                let group = &part.groups[at];
                let word = |k: usize| (group.key_valid >> k & 1 != 0).then(|| group.key[k]);
                (word(0), word(1))
            };
            for at in 0..part.groups.len() {
                let (from, to) = (&part.sums[at * naggs..], self.collected.outer.entry(key(at)).or_default());
                to.rows += from[0].n;
                to.counts += i128::from(from[1].v0 as i64);
                to.averages += if from[2].fsum_rows() > 0 { from[2].fsum_total() } else { 0.0 };
                to.facts += from[3].v0;
            }
            for value in &part.values {
                self.collected.outer.entry(key(usize::from(value.group))).or_default().distinct.insert(value.word);
            }
        }
        Ok(())
    }

    fn expect_merges(&mut self, _: &OuterShape) {}

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        Ok(())
    }

    fn start(&mut self, crew: &Arc<Crew>) -> Result<(), SiftError> {
        let workers = self.workers;
        let work = |worker| {
            let crew = Arc::clone(crew);
            std::thread::spawn(move || if workers == Workers::Fold { crew.work(worker) } else { crew.stop() })
        };
        self.crew = Some((Arc::clone(crew), (0..crew.threads()).map(work).collect()));
        Ok(())
    }
}

fn shape() -> Arc<StreamShape> {
    let arm = |keys, not_null| ArmKeys { keys, not_null };
    Arc::new(StreamShape {
        nkeys: NKEYS,
        id: 0,
        arms: vec![arm(0b111, 0b100), arm(0b011, 0b010), arm(0b001, 0)],
        roots: vec![0, 1, 2],
        children: Vec::new(),
        folding: Folding { count: 2, averages: 0b10, max_rows: 1 << 37 },
    })
}

fn rolled_up() -> Arc<StreamShape> {
    let mut shape = StreamShape::clone(&shape());
    shape.arms[0].not_null = 0;
    (shape.roots, shape.children) = (vec![0], vec![(1, 0), (2, 1)]);
    shape.arms[1].not_null = 0;
    Arc::new(shape)
}

fn outer(aggs: [OuterAgg; 2]) -> Arc<OuterShape> {
    let argument = |source| Some(Argument { source, tests: Vec::new(), any: false });
    let arm = |arm: i64| OuterArm {
        keys: vec![if arm == 2 { Source::Constant(Some(-7)) } else { Source::Key(1) }, Source::Constant(Some(arm))],
        join: Vec::new(),
        arguments: vec![
            None,
            argument(Source::Agg(0)),
            argument(Source::Agg(1)),
            argument(if aggs[0] == OuterAgg::Facts { Source::Key(0) } else { Source::Constant(None) }),
            argument(if aggs[1] == OuterAgg::Distinct { Source::Agg(0) } else { Source::Constant(None) }),
        ],
    };
    let aggs = vec![OuterAgg::Rows, OuterAgg::Integers, OuterAgg::Floats, aggs[0], aggs[1]];
    Arc::new(OuterShape { nkeys: 2, aggs, arms: (0..3).map(arm).collect(), spine: None })
}

struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(0x5851_f42d_4c95_7f2d).wrapping_add(0x1405_7b7e_f767_814f);
        (self.0 >> 33) % n
    }
}

/// Facts with up to `longest` rows, where a key has up to `spread` values.
fn facts(seed: u64, count: i64, longest: u64, spread: u64) -> Vec<Row> {
    let mut random = Random(seed);
    let mut rows = Vec::new();
    for id in 0..count {
        for _ in 0..=random.below(longest) {
            let word = |random: &mut Random| (random.below(9) != 0).then(|| random.below(spread) as i64 - 3);
            let key = [Some(id), word(&mut random), word(&mut random)];
            let score = (random.below(5) != 0).then(|| random.below(1000) as f64);
            rows.push(Row { key, score, counted: random.below(7) != 0 });
        }
    }
    rows
}

fn model(shape: &StreamShape, rows: &[Row]) -> BTreeMap<GroupKey, (i64, Option<f64>)> {
    let mut sums: BTreeMap<GroupKey, (i64, f64, i64)> = BTreeMap::new();
    for row in rows {
        for (arm, needs) in shape.arms.iter().enumerate() {
            if (0..NKEYS).any(|k| needs.not_null >> k & 1 != 0 && row.key[k].is_none()) {
                continue;
            }
            let key = (0..NKEYS).map(|k| row.key[k].filter(|_| needs.keys >> k & 1 != 0)).collect();
            let sum = sums.entry((arm as u8, key)).or_default();
            sum.0 += i64::from(row.counted);
            if let Some(score) = row.score {
                (sum.1, sum.2) = (sum.1 + score, sum.2 + 1);
            }
        }
    }
    sums.into_iter().map(|(key, (n, sum, of))| (key, (n, (of > 0).then(|| sum / of as f64)))).collect()
}

fn outer_model(groups: &BTreeMap<GroupKey, (i64, Option<f64>)>) -> BTreeMap<OuterKey, OuterSums> {
    let mut collected = Collected::default();
    let mut target = Target { collected: &mut collected, workers: Workers::Fold, crew: None };
    for ((arm, key), &(count, average)) in groups {
        let mut row = StreamRow { arm: *arm, key: [0; _], key_valid: 0, values: [0; MAX_AGGS], values_valid: 1 };
        for (k, word) in key.iter().enumerate() {
            if let Some(word) = *word {
                row.key[k] = word;
                row.key_valid |= 1 << k;
            }
        }
        row.values[0] = count as usize;
        if let Some(average) = average {
            row.values[1] = average.to_bits() as usize;
            row.values_valid |= 2;
        }
        target.row(&row).expect("the model takes every row");
    }
    drop(target);
    collected.outer
}

fn bitmap(set: impl Iterator<Item = bool>) -> [u64; VEC_WORDS] {
    let mut words = [0; VEC_WORDS];
    set.enumerate().filter(|&(_, set)| set).for_each(|(at, _)| words[at / 64] |= 1 << (at % 64));
    words
}

/// Pushes the rows in slices of changing length, with inactive rows between them.
fn push(fold: &mut StreamFold<Target<'_>>, shape: &StreamShape, rows: &[Row], step: usize) -> Result<(), Halt> {
    for chunk in rows.chunks(step) {
        let place = |at: usize| if step * 2 <= VEC_LEN { at * 2 + 1 } else { at };
        let len = place(chunk.len() - 1) + 1;
        let mut spread = vec![Row { key: [Some(-1); NKEYS], score: Some(9e9), counted: true }; len];
        chunk.iter().enumerate().for_each(|(at, row)| spread[place(at)] = *row);
        let active = bitmap((0..len).map(|at| place(at / 2) == at || step * 2 > VEC_LEN));
        let words: Vec<Vec<i64>> =
            (0..NKEYS).map(|k| spread.iter().map(|row| row.key[k].unwrap_or(99)).collect()).collect();
        let valid: Vec<_> = (0..NKEYS).map(|k| bitmap(spread.iter().map(|row| row.key[k].is_some()))).collect();
        let column = |k: usize| {
            let valid = Validity::Bitmap(&valid[k][..len.div_ceil(64)]);
            ColVec::new(ColData::I64(&words[k]), valid, len).expect("a column")
        };
        let scores: Vec<f64> = spread.iter().map(|row| row.score.unwrap_or(7e7)).collect();
        let mut takes = [[0; VEC_WORDS]; MAX_AGGS];
        takes[0] = bitmap(spread.iter().map(|row| row.counted));
        takes[1] = bitmap(spread.iter().map(|row| row.score.is_some()));
        for takes in &mut takes {
            takes.iter_mut().zip(&active).for_each(|(takes, active)| *takes &= active);
        }
        let keys = (0..NKEYS).map(column).collect();
        fold.push(&StreamSlice::new(shape, &active, keys, vec![&[], &scores], takes))?;
    }
    Ok(())
}

fn limits(hash_bytes: u64) -> Limits {
    Limits { threads: 4, batch_bytes: ROOMY, hash_bytes, leader_folds: true }
}

struct Run<'a> {
    shape: &'a Arc<StreamShape>,
    outer: Option<&'a Arc<OuterShape>>,
    hash_bytes: u64,
    crew: Option<Limits>,
    workers: Workers,
    step: usize,
}

impl Run<'_> {
    fn fold(&self, rows: &[Row]) -> Result<(Collected, u64), Halt> {
        let mut collected = Collected::default();
        let target = Target { collected: &mut collected, workers: self.workers, crew: None };
        let (shape, outer) = (Arc::clone(self.shape), self.outer.map(Arc::clone));
        let mut fold = StreamFold::new(shape, outer, self.hash_bytes, self.crew, target).expect("enough memory");
        push(&mut fold, self.shape, rows, self.step)?;
        let batches = fold.finish()?;
        Ok((collected, batches))
    }
}

fn plain<'a>(shape: &'a Arc<StreamShape>, step: usize) -> Run<'a> {
    Run { shape, outer: None, hash_bytes: ROOMY, crew: None, workers: Workers::Fold, step }
}

#[test]
fn the_leader_and_the_crew_find_the_groups_of_the_model() {
    for shape in [shape(), rolled_up()] {
        for (seed, count, longest, spread) in [(1, 4000, 6, 9), (2, 300, 90, 40), (3, 12, 9000, 6), (4, 40, 1900, 900)]
        {
            let rows = facts(seed, count, longest, spread);
            let expected = model(&shape, &rows);
            for step in [1, 700, 1024, VEC_LEN] {
                let rows = if step == 1 { &rows[..rows.len().min(3000)] } else { &rows[..] };
                let shorter = (step == 1).then(|| model(&shape, rows));
                let expected = shorter.as_ref().unwrap_or(&expected);
                let (alone, batches) = plain(&shape, step).fold(rows).expect("the leader folds");
                assert_eq!((&alone.groups, batches), (expected, 0), "seed {seed}, step {step}");
                let run = Run { crew: Some(limits(ROOMY)), ..plain(&shape, step) };
                let (crew, batches) = run.fold(rows).expect("the crew folds");
                assert_eq!(&crew.groups, expected, "crew, seed {seed}, step {step}");
                assert!(batches > 0, "the crew had work");
            }
        }
    }
}

#[test]
fn groups_of_the_outer_query_are_the_same_with_and_without_merging() {
    let shape = shape();
    let aggs = [
        [OuterAgg::Facts, OuterAgg::Values],
        [OuterAgg::Values, OuterAgg::Distinct],
        [OuterAgg::Facts, OuterAgg::Distinct],
    ];
    for (seed, count, longest, spread) in [(5, 6000, 6, 9), (6, 900, 60, 5000), (7, 6, 9000, 25)] {
        let rows = facts(seed, count, longest, spread);
        let expected = outer_model(&model(&shape, &rows));
        for aggs in aggs {
            let outer = outer(aggs);
            for crew in [None, Some(limits(ROOMY))] {
                let run = Run { outer: Some(&outer), crew, ..plain(&shape, 1500) };
                let (mut found, _) = run.fold(&rows).expect("the fold succeeds");
                assert!(found.merges > 0, "groups are merged");
                let mut expected = expected.clone();
                for (key, sums) in &mut found.outer {
                    let expected = expected.get_mut(key).expect("a group of the model");
                    if aggs[0] != OuterAgg::Facts {
                        (sums.facts, expected.facts) = (0, 0);
                    }
                    if aggs[1] != OuterAgg::Distinct {
                        sums.distinct.clear();
                        expected.distinct.clear();
                    }
                    let near = (sums.averages - expected.averages).abs() <= 1e-9 * expected.averages.abs();
                    assert!(near, "{} is not {}", sums.averages, expected.averages);
                    sums.averages = expected.averages;
                }
                assert_eq!(found.outer, expected, "seed {seed}, aggregates {aggs:?}, crew {}", crew.is_some());
            }
        }
    }
}

#[test]
fn a_join_keeps_only_groups_with_a_row_in_the_spine() {
    let shape = shape();
    let rows = facts(8, 3000, 8, 6);
    let mut joined = OuterShape::clone(&outer([OuterAgg::Values, OuterAgg::Values]));
    let mut spine = Spine::new(1, 0, 3);
    for (word, column) in [(Some(0), Some(100)), (Some(77), Some(101)), (None, Some(102))] {
        spine.push(&[word], vec![column]);
    }
    joined.spine = Some(spine);
    joined.arms.iter_mut().for_each(|arm| (arm.join, arm.keys[0]) = (vec![Source::Key(1)], Source::Spine(0)));
    let joined = Arc::new(joined);
    let groups = model(&shape, &rows);
    for crew in [None, Some(limits(ROOMY))] {
        let run = Run { outer: Some(&joined), crew, ..plain(&shape, 2000) };
        let (found, _) = run.fold(&rows).expect("the fold succeeds");
        let counts: Vec<_> = found.outer.iter().map(|(&key, sums)| (key, sums.rows)).collect();
        let of = |arm: u8| groups.keys().filter(|(of, key)| *of == arm && key[1] == Some(0)).count() as i64;
        assert_eq!(counts, [((Some(100), Some(0)), of(0)), ((Some(100), Some(1)), of(1))]);
    }
}

#[test]
fn a_fact_that_does_not_fit_is_rejected_and_one_that_only_threads_cannot_hold_is_not() {
    let shape = shape();
    let rows = facts(9, 3, 60_000, 4000);
    let small = Run { hash_bytes: 1 << 20, ..plain(&shape, VEC_LEN) };
    assert!(matches!(small.fold(&rows), Err(Halt::Rejected)));
    let many = facts(10, 40, 1900, 4000);
    let run = Run { crew: Some(limits(ROOMY)), ..plain(&shape, VEC_LEN) };
    assert_eq!(run.fold(&many).expect("the leader folds the large facts").0.groups, model(&shape, &many));
    let long = facts(13, 3, 9000, 4000);
    assert!(plain(&shape, VEC_LEN).fold(&long).is_ok());
    assert!(matches!(run.fold(&long), Err(Halt::Rejected)), "the threads share one table for a long fact");
}

#[test]
fn a_sum_that_may_be_inexact_is_rejected() {
    let mut inexact = StreamShape::clone(&shape());
    inexact.folding.max_rows = 5;
    let (inexact, rows) = (Arc::new(inexact), facts(11, 500, 60, 2));
    for crew in [None, Some(limits(ROOMY))] {
        assert!(matches!(Run { crew, ..plain(&inexact, VEC_LEN) }.fold(&rows), Err(Halt::Rejected)));
    }
}

#[test]
fn a_worker_that_stops_early_fails_the_fold() {
    let shape = shape();
    let crew = Some(Limits { leader_folds: false, ..limits(ROOMY) });
    let run = Run { crew, workers: Workers::Fail, ..plain(&shape, VEC_LEN) };
    let failed = run.fold(&facts(12, 5000, 6, 9));
    assert!(matches!(failed, Err(Halt::Failed(error)) if error.to_string().contains("stopped early")));
}
