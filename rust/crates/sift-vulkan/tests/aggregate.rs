//! Aggregates without keys, with dense keys and with a hash table, on the fast kernels and on the machine.
mod common;
use common::chunks::Encoding;
use common::oracle::{Expected, dense_place, expect, groups, split_group};
use common::program::*;
use common::*;
use sift_codec::f8_key;
use sift_gpu::job::Status;
use sift_gpu::vk_consts::*;
use sift_gpu::vk_types::*;
use sift_vulkan::is_fast;

const ROWS: [usize; 6] = [8192, 8192, 8192, 8192, 4099, 5001];
const COUNT: u8 = SIFT_VK_AK_COUNT;
const SUM: u8 = SIFT_VK_AK_SUM_I;
const SUM_F: u8 = SIFT_VK_AK_SUM_F;
const MIN: u8 = SIFT_VK_AK_MIN;
const MAX: u8 = SIFT_VK_AK_MAX;

#[test]
fn without_keys() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x22), &ROWS);
    let columns = [load(0, BIG, I64), load(1, V32, I64), load(2, DOUBLE, F64), load(3, K0, I64), load(4, K1, I64)];
    let all = Case::new(SIFT_VK_UNGROUPED, COLUMNS, &columns[..4]).count_rows().aggs(&[
        (COUNT, 3),
        (SUM, 0),
        (SUM, 1),
        (MIN, 1),
        (MAX, 0),
        (SUM_F, 2),
        (SIFT_VK_AK_MIN_F, 2),
        (SIFT_VK_AK_MAX_F, 2),
        (COUNT, 0),
        (MIN, 0),
    ]);
    data.check(&mut gpu, "every aggregate, a sum past int8", &all);

    let mut filtered = Case::new(SIFT_VK_UNGROUPED, COLUMNS, &columns);
    filtered.push(compare_constant(I64, 1, 1, 50, GT));
    filtered.push(unary(op::MASK_COL, 0, 2, FLAG as u32));
    filtered.push_in_set(3, 4, &[100, 105, 120, 139, 7]);
    filtered.push(mask(op::MASK_OR, 4, 2, 3));
    filtered.push(mask(op::MASK_AND, 5, 1, 4));
    filtered.push(compare_constant(I64, 6, 3, 5, LT));
    let filtered = filtered.filter(5).count_rows().agg(SUM, 0, 6).agg(SUM_F, 2, NONE).agg(MAX, 1, 6);
    data.check(&mut gpu, "WHERE with OR and IN, and FILTER", &filtered.agg(COUNT, 3, NONE));

    let mut listed = Case::new(SIFT_VK_UNGROUPED, COLUMNS, &[load(0, V32, I64), load(1, K1, I64)]);
    listed.push_in_set(1, 1, &[100, 120, 100_000_000_000, -5, 6_000_000_000]);
    listed.push(mask(op::MASK_NOT, 2, 1, 0));
    data.check(&mut gpu, "NOT IN of a list", &listed.filter(2).count_rows().agg(SUM, 0, NONE));

    let none = [load(0, V32, I64), load(1, DOUBLE, F64), compare_constant(I64, 1, 0, 100_000, GT)];
    let none = Case::new(SIFT_VK_UNGROUPED, COLUMNS, &none).filter(1);
    data.check(&mut gpu, "no row", &none.count_rows().aggs(&[(SUM, 0), (MIN, 0), (SUM_F, 1)]));
}

#[test]
fn dense_keys() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x33), &ROWS);
    let columns = [
        load(0, V32, I64),
        load(1, DOUBLE, F64),
        load(2, K0, I64),
        load(3, K1, I64),
        load(4, K300, I64),
        load(5, BIG, I64),
    ];
    let new = || Case::new(SIFT_VK_DENSE, COLUMNS, &columns).count_rows().agg(SUM, 0, NONE);
    let two = [(0, 11), (100, 41)];
    let one = new().keys(&[2]).dense(&two[..1]).aggs(&[(SUM_F, 1), (MAX, 5)]);
    data.check(&mut gpu, "one key and its NULL", &one);
    data.check(&mut gpu, "two keys in shared memory", &new().keys(&[2, 3]).dense(&two));
    data.check(&mut gpu, "two keys in a buffer", &new().keys(&[2, 3]).dense(&two).agg(SUM_F, 1, NONE));
    let many = new().keys(&[4, 3]).dense(&[(0, 301), (100, 41)]).agg(SUM_F, 1, NONE);
    data.check(&mut gpu, "12341 groups", &many);
    let filtered = [load(0, V32, I64), load(1, K0, I64), compare_constant(I64, 1, 0, 0, GE)];
    let filtered = Case::new(SIFT_VK_DENSE, COLUMNS, &filtered).filter(1).keys(&[1]).dense(&two[..1]);
    data.check(&mut gpu, "one key and WHERE", &filtered.aggs(&[(MIN, 0), (MAX, 0), (COUNT, 0)]));
}

/// Up to eight keys that name `groups` groups, then integers and doubles.
fn grouped(rng: &mut Rng, granules: usize, keys: usize, groups: usize) -> Data {
    let key = |group: usize, key: usize| match key {
        0 => Some(group as i64),
        _ => (group % (key + 3) != 0).then(|| ((group * 2_654_435_761 + key * 97) % (key * 1000 + 13)) as i64),
    };
    let granules = (0..granules).map(|granule| {
        let group = |row: usize| (granule * SIFT_VK_GRANULE_ROWS + row) % groups;
        let rows = 0..SIFT_VK_GRANULE_ROWS;
        let mut columns: Vec<Column> =
            (0..keys).map(|at| rows.clone().map(|row| key(group(row), at)).collect()).collect();
        columns.push(rows.clone().map(|_| (!rng.one_in(17)).then_some(rng.range(-50_000, 50_000))).collect());
        columns.push(rows.map(|_| Some(f8_key(rng.range(1, 99_999) as f64 / 100.0))).collect());
        columns
    });
    let granules = granules.collect();
    Data::new(granules, |_, column| Encoding::any(rng, if column > keys { DOUBLE } else { K0 }))
}
fn grouped_case(keys: usize, groups: usize) -> Case {
    let mut loads: Vec<Op> = (0..=keys).map(|at| load(at as u32, at, I64)).collect();
    loads.push(load(keys as u32 + 1, keys + 1, F64));
    let registers: Vec<u8> = (0..keys as u8).collect();
    let (integer, double) = (keys as u8, keys as u8 + 1);
    let case = Case::new(SIFT_VK_HASH, keys + 2, &loads).keys(&registers).groups(groups as u64).count_rows();
    case.aggs(&[(SUM, integer), (MIN, integer), (MAX, integer), (SUM_F, double), (COUNT, integer)])
}
#[test]
fn a_hash_table() {
    let mut gpu = open(64);
    let mut rng = Rng(0x4444);
    for (keys, granules, groups) in
        [(1, 3, 1), (1, 3, 64), (2, 4, 1000), (3, 10, 65_536), (4, 4, 1000), (8, 4, 1000), (8, 10, 65_536)]
    {
        let data = grouped(&mut rng, granules, keys, groups);
        data.check(&mut gpu, &format!("{keys} keys, {groups} groups"), &grouped_case(keys, groups));
    }
}
#[test]
fn a_million_groups() {
    let mut gpu = open(64);
    let data = grouped(&mut Rng(0x4446), 130, 1, 1_000_000);
    let mut case = grouped_case(1, 1_000_000);
    case.spec.host_budget = 1 << 30;
    if gpu.caps().software {
        // Its largest buffer has no room for the table.
        data.run(&mut gpu, &case, |out| assert_eq!(out.status, Status::Overflow, "{}", out.why));
    } else {
        data.check(&mut gpu, "a million groups", &case);
    }
}
#[test]
fn an_estimate_that_is_too_small() {
    let mut gpu = open(64);
    let mut rng = Rng(0x4445);
    let data = grouped(&mut rng, 40, 2, 100_000);
    let mut case = grouped_case(2, 100_000);
    case.spec.host_budget = 1 << 30;
    data.check(&mut gpu, "100000 groups", &case);
    data.run(&mut gpu, &grouped_case(2, 4), |out| assert_eq!(out.status, Status::Overflow, "{}", out.why));
}

/// Columns and comparisons at random, all of them in the shape of a fast kernel.
struct Random<'a> {
    rng: &'a mut Rng,
    ops: Vec<Op>,
    register_of: [Option<u32>; COLUMNS],
    registers: u32,
}
impl Random<'_> {
    fn register(&mut self, column: usize) -> u32 {
        if let Some(register) = self.register_of[column] {
            return register;
        }
        let register = self.next_register();
        self.ops.push(load(register, column, if column == DOUBLE { F64 } else { I64 }));
        self.register_of[column] = Some(register);
        register
    }
    fn next_register(&mut self) -> u32 {
        self.registers += 1;
        self.registers - 1
    }
    /// Up to four comparisons with a constant, which is in the operation or in a register, on either side.
    fn filter(&mut self) -> Option<u32> {
        const BOUNDS: [(i64, i64); COLUMNS] = [
            (-2, 11),
            (95, 145),
            (0, 0),
            (-1000, 1000),
            (0, 0),
            (0, 1),
            (-3_200_000_000_000_000, 3_200_000_000_000_000),
            (-36_525, 36_525),
            (-10_000_000, 10_000_000),
            (-3, 3),
            (2_147_482_990, 2_147_483_660),
            (-5, 305),
        ];
        let mut all = None;
        for slot in 1..=self.rng.below(5) as u32 {
            let column = self.rng.below(COLUMNS);
            let register = self.register(column);
            let value = match column {
                DOUBLE => (self.rng.range(0, 100_000) as f64 / 100.0).to_bits() as i64,
                BIG => [i64::MAX, 1 << 62][self.rng.below(2)],
                _ => self.rng.range(BOUNDS[column].0, BOUNDS[column].1),
            };
            let (ty, how) = (if column == DOUBLE { F64 } else { I64 }, self.rng.below(6) as u32);
            let form = self.rng.below(3);
            if form == 0 {
                self.ops.push(compare_constant(ty, slot, register, value, how));
            } else {
                let other = self.next_register();
                self.ops.push(constant(other, value));
                let (a, b) = if form == 1 { (register, other) } else { (other, register) };
                self.ops.push(compare(ty, slot, a, b, how));
            }
            all = Some(match all {
                None => slot,
                Some(all) => {
                    self.ops.push(mask(op::MASK_AND, 8 + slot, all, slot));
                    8 + slot
                }
            });
        }
        all
    }
    fn aggs(&mut self, count: usize) -> Vec<(u8, u8)> {
        let agg = |_| {
            let kind = self.rng.below(8) as u8;
            let is_float = [SUM_F, SIFT_VK_AK_MIN_F, SIFT_VK_AK_MAX_F].contains(&kind);
            let integer = (self.rng.below(COLUMNS - 1) + DOUBLE + 1) % COLUMNS;
            let column = if is_float { DOUBLE } else { integer };
            (kind, if kind == SIFT_VK_AK_COUNT_STAR { NONE } else { self.register(column) as u8 })
        };
        (0..count).map(agg).collect()
    }
}
fn random_case(rng: &mut Rng, mode: u32, round: usize) -> Case {
    let mut random = Random { rng, ops: Vec::new(), register_of: [None; COLUMNS], registers: 0 };
    let filter = random.filter();
    let some = 1 + random.rng.below(8);
    let one = random.rng.below(2);
    // The keys, and for dense ones their ranges and the most aggregates that the fast kernel has room for.
    let (columns, ranges, most): (Vec<usize>, &[(i64, u32)], usize) = match (mode, round % 6) {
        (SIFT_VK_UNGROUPED, _) => (Vec::new(), &[], 8),
        (SIFT_VK_HASH, _) => {
            let first = random.rng.below(4);
            let count = 1 + random.rng.below(3);
            ((0..count).map(|at| [K0, K1, K300, NEAR_INT4][(first + at) % 4]).collect(), &[], 8)
        }
        (_, 0) => (vec![K0], &[(0, 256)], 5),
        (_, 1) => (vec![K0, FLAG], &[(0, 11), (0, 3)], 4),
        // Some values of the key are outside of its range.
        (_, 2) => (vec![K1], &[(100, 20)], 8),
        (_, 3) => (vec![K0, K1], &[(0, 11), (100, 41)], 2),
        _ if one == 0 => (vec![K0], &[(0, 11)], 8),
        _ => (vec![K1], &[(100, 41)], 8),
    };
    let keys: Vec<u8> = columns.iter().map(|&column| random.register(column) as u8).collect();
    let aggs = random.aggs(some.min(most));
    let case = Case::new(mode, COLUMNS, &random.ops).keys(&keys).dense(ranges).groups(65_536).aggs(&aggs);
    filter.map_or(case.clone(), |slot| case.filter(slot))
}
/// The shared memory of a device on which every one of the random jobs has a fast kernel.
const SHARED_BYTES: u32 = 48 << 10;
fn random_jobs(mode: u32, rounds: std::ops::Range<usize>) {
    let mut gpu = open(64);
    let mut rng = Rng(0xA6A6 + u64::from(mode) * 64 + rounds.start as u64);
    let data = base(&mut rng, &ROWS);
    for round in rounds {
        let (name, case) = (format!("mode {mode}, round {round}"), random_case(&mut rng, mode, round));
        assert!(is_fast(&case.spec, &case.ops, SHARED_BYTES), "{name}: no fast kernel");
        let expected = is_fast(&case.spec, &case.ops, gpu.caps().shared_bytes);
        assert_eq!(data.check(&mut gpu, &name, &case), expected, "{name}: ran on a fast kernel");
    }
}
#[test]
fn random_jobs_without_keys() {
    random_jobs(SIFT_VK_UNGROUPED, 0..24);
}
#[test]
fn random_jobs_with_dense_keys() {
    random_jobs(SIFT_VK_DENSE, 0..15);
}
#[test]
fn more_random_jobs_with_dense_keys() {
    random_jobs(SIFT_VK_DENSE, 15..30);
}
#[test]
fn random_jobs_with_a_hash_table() {
    random_jobs(SIFT_VK_HASH, 0..16);
}

#[test]
fn distinct_values_are_counted_on_the_device() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x12), &ROWS);
    for column in [V32, BIG] {
        let mut case = Case::new(SIFT_VK_HASH, COLUMNS, &[load(0, column, I64)]).keys(&[0]).groups(65_536);
        let count = groups(&data, &case).keys().filter(|key| key[0].is_some()).count();
        case.spec.finish = SIFT_VK_FIN_COUNT;
        data.run(&mut gpu, &case, |out| assert_eq!((out.status, out.answer.distinct), (Status::Ok, count as u64)));
    }
    for keys in [&[(K0, (0, 11))][..], &[(K0, (0, 11)), (K1, (100, 41))]] {
        let columns = keys.iter().map(|key| key.0).chain([V32]).enumerate();
        let loads: Vec<Op> = columns.map(|(at, column)| load(at as u32, column, I64)).collect();
        let ranges: Vec<(i64, u32)> = keys.iter().map(|key| key.1).collect();
        let registers: Vec<u8> = (0..=keys.len() as u8).collect();
        let mut case = Case::new(SIFT_VK_HASH, COLUMNS, &loads).keys(&registers).dense(&ranges).groups(65_536);
        // The values of each group, and whether NULL is one of them from bit 40 on.
        let mut counts = vec![0i64; ranges.iter().map(|range| range.1 as usize).product()];
        for key in groups(&data, &case).keys() {
            let (key, value) = key.split_at(keys.len());
            counts[dense_place(&case, key)] += if value[0].is_some() { 1 } else { 1 << 40 };
        }
        case.spec.finish = SIFT_VK_FIN_DENSE_COUNT;
        data.run(&mut gpu, &case, |out| assert_eq!((out.status, &out.accs[..counts.len()]), (Status::Ok, &counts[..])));
    }
}

/// How a column of the best groups is sorted: a count or a key, the greatest first, NULL first.
#[derive(Clone, Copy)]
enum By {
    Count,
    Key { nulls_first: bool },
}
#[test]
fn the_best_groups_and_their_ties() {
    let mut gpu = open(64);
    let data = base(&mut Rng(0x13), &ROWS);
    let key = By::Key { nulls_first: false };
    for (column, limit, order, is_capped) in [
        (K300, 5, &[By::Count][..], false),
        (K300, 5, &[By::Count], true),
        (K300, 1, &[By::Key { nulls_first: true }], false),
        (K300, 7, &[By::Count, key], true),
        (K300, 300, &[By::Count], false),
        (K300, 1000, &[By::Count], true),
        (NUMERIC, 5, &[By::Count], false),
        (NUMERIC, 5, &[By::Count], true),
        (NUMERIC, 5, &[By::Count, key], false),
    ] {
        let loads = [load(0, column, I64), load(1, V32, I64)];
        let case = Case::new(SIFT_VK_HASH, COLUMNS, &loads).keys(&[0]).groups(65_536).count_rows();
        let mut case = case.agg(SUM, 1, NONE);
        let all = groups(&data, &case);
        let rank = |key: Option<i64>, rows: i64| -> Vec<(bool, i64)> {
            let part = |by: &By| match *by {
                By::Count => (false, -rows),
                By::Key { nulls_first } => (key.is_none() != nulls_first, key.unwrap_or(0)),
            };
            order.iter().map(part).collect()
        };
        let mut ranks: Vec<_> = all.iter().map(|(key, group)| rank(key[0], group.rows)).collect();
        ranks.sort_unstable();
        let last = ranks[limit.min(ranks.len()) - 1].clone();
        let expected = if is_capped { limit.min(ranks.len()) } else { ranks.partition_point(|rank| *rank <= last) };
        let mut comp = [0; 2];
        for (word, by) in comp.iter_mut().zip(order) {
            *word = match *by {
                By::Count => 1 | 1 << 9,
                By::Key { nulls_first } => u32::from(nulls_first) << 10,
            };
        }
        case.spec.finish = SIFT_VK_FIN_TOPK;
        case.spec.topk = SiftVkTopk { k: limit as u32, ncomp: order.len() as u32, comp, cover: is_capped.into() };
        data.run(&mut gpu, &case, |out| {
            assert_eq!(out.status, Status::Ok, "{}", out.why);
            let found = out.accs.chunks(out.answer.group_words as usize).map(|group| {
                let (key, rest) = split_group(&case, group);
                assert_eq!(all.get(&key).map(|group| group.rows), Some(rest[0]), "{key:?}");
                rank(key[0], rest[0])
            });
            let mut found: Vec<_> = found.collect();
            found.sort_unstable();
            assert_eq!(found, ranks[..expected], "the first {limit} by {} columns", order.len());
        });
    }
}

#[test]
fn rows_without_room_in_the_table_go_back_to_the_caller() {
    const ROWS: usize = 3800;
    let mut gpu = open(64);
    let rows = vec![vec![(0..ROWS as i64).map(Some).collect()]];
    let data = Data::new(rows, |_, _| Encoding::new("for", SIFT_VK_ENC_INT_FOR));
    let mut case = Case::new(SIFT_VK_HASH, 1, &[load(0, 0, I64)]).keys(&[0]).groups(8).count_rows();
    case.spec.partial = true;
    case.spec.topk = SiftVkTopk { k: 10, ncomp: 1, comp: [0; 2], cover: 1 };
    assert!(matches!(expect(&data, &case), Expected::Groups(all) if all.len() == ROWS));
    for (finish, only_machine) in [(SIFT_VK_FIN_GROUPS, false), (SIFT_VK_FIN_TOPK, true)] {
        (case.spec.finish, gpu.only_machine) = (finish, only_machine);
        data.run(&mut gpu, &case, |out| {
            assert_eq!((out.status, out.retry.len()), (Status::Partial, SIFT_VK_RETRY_WORDS), "{}", out.why);
            let mut is_found = [false; ROWS];
            for group in out.accs.chunks(out.answer.group_words as usize) {
                let (key, rest) = split_group(&case, group);
                let row = key[0].map(|key| key as usize).expect("a key");
                assert_eq!((rest[0], rest[1], is_found[row]), (1, 1, false), "row {row}");
                is_found[row] = true;
            }
            for (row, is_found) in is_found.into_iter().enumerate() {
                let is_left = out.retry[row / 64] >> (row % 64) & 1 == 1;
                assert_ne!(is_found, is_left, "row {row} must be in one place");
            }
        });
    }
}
