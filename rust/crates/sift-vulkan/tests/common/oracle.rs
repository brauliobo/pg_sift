//! What a job must give: its program run row by row as PostgreSQL would, with none of the code of the kernels.
use super::{DAY, Data, Rows, program::*};
use sift_codec::{f8_from_key, f8_key};
use sift_gpu::job::{Outcome, ProgramError, Status};
use sift_gpu::vk_consts::*;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

type Value = Option<i64>;
/// The error of a row, `None` for one that the program of the rows leaves alone.
type Raised = Result<Value, u32>;

struct Row<'a> {
    case: &'a Case,
    rows: &'a Rows,
    row: usize,
    registers: [Value; 16],
    /// `None` is unknown. The first is always true.
    masks: [Option<bool>; 32],
}
fn float(bits: i64) -> f64 {
    f64::from_bits(bits as u64)
}
/// The order of doubles, NaN as the greatest and equal to itself.
fn order(ty: u32, a: i64, b: i64) -> Ordering {
    let (x, y) = (float(a), float(b));
    match ty {
        F64 => x.partial_cmp(&y).unwrap_or_else(|| x.is_nan().cmp(&y.is_nan())),
        _ => a.cmp(&b),
    }
}
fn holds(how: u32, order: Ordering) -> bool {
    match how {
        EQ => order.is_eq(),
        NE => order.is_ne(),
        LT => order.is_lt(),
        3 => order.is_le(),
        GT => order.is_gt(),
        _ => order.is_ge(),
    }
}
/// The key of the order of SQL, where both zeros are one.
pub fn sort_key(value: f64) -> i64 {
    f8_key(if value == 0.0 { 0.0 } else { value })
}
fn int4(value: Option<i64>, ty: u32) -> Raised {
    let fits = |v: &i64| ty != I32 || i32::try_from(*v).is_ok();
    value.filter(fits).map(Some).ok_or(if ty == I32 { INT4 } else { INT8 })
}
fn arithmetic(op: u32, ty: u32, x: i64, y: i64) -> Raised {
    if ty != F64 {
        return match op {
            op::ADD => int4(x.checked_add(y), ty),
            op::SUB => int4(x.checked_sub(y), ty),
            op::MUL => int4(x.checked_mul(y), ty),
            _ if y == 0 => Err(DIVISION_BY_ZERO),
            _ => int4(x.checked_div(y), ty),
        };
    }
    let (p, q) = (float(x), float(y));
    if op == op::DIV && q == 0.0 && !p.is_nan() {
        return Err(DIVISION_BY_ZERO);
    }
    let z = match op {
        op::ADD => p + q,
        op::SUB => p - q,
        op::MUL => p * q,
        _ => p / q,
    };
    let may_vanish = match op {
        op::MUL => p == 0.0 || q == 0.0,
        op::DIV => p == 0.0 || q.is_infinite(),
        _ => true,
    };
    if z.is_infinite() && !p.is_infinite() && !q.is_infinite() {
        Err(FLOAT_OVERFLOW)
    } else if z == 0.0 && !may_vanish {
        Err(FLOAT_UNDERFLOW)
    } else {
        Ok(Some(z.to_bits() as i64))
    }
}

/// The days from 2000-01-01 to a day of the Gregorian calendar, month 0 for January and year 0 for 1 BC.
fn day_of(year: i64, month: i64) -> i64 {
    const BEFORE: [i64; 12] = [0, 31, 59, 90, 120, 151, 181, 212, 243, 273, 304, 334];
    let is_leap = year.rem_euclid(4) == 0 && year.rem_euclid(100) != 0 || year.rem_euclid(400) == 0;
    let past = year - 1;
    let leap_days = past.div_euclid(4) - past.div_euclid(100) + past.div_euclid(400);
    365 * past + leap_days - 730_119 + BEFORE[month as usize] + i64::from(is_leap && month > 1)
}
/// The year, the month and the day of it, both from 0.
fn date_of(days: i64) -> (i64, i64, i64) {
    let mut year = 1998 + (days as f64 / 365.2425).floor() as i64;
    while day_of(year + 1, 0) <= days {
        year += 1;
    }
    let month = (0..12).rev().find(|&month| day_of(year, month) <= days).unwrap_or(0);
    (year, month, days - day_of(year, month))
}
fn is_infinite(ty: u32, value: i64) -> bool {
    if ty == I32 { [i32::MIN.into(), i32::MAX.into()].contains(&value) } else { [i64::MIN, i64::MAX].contains(&value) }
}
fn truncate(ty: u32, value: i64, unit: i32) -> Raised {
    if is_infinite(ty, value) {
        return Ok(Some(if value > 0 { i64::MAX } else { i64::MIN }));
    }
    if ty == I32 && !(-2_451_545..106_751_983).contains(&value) {
        return Err(DATE_RANGE);
    }
    let time = if ty == I32 { value * DAY } else { value };
    let days = time.div_euclid(DAY);
    let (year, month, day) = date_of(days);
    let time = match unit {
        0 => time - time.rem_euclid(1_000_000),
        1 => time - time.rem_euclid(60_000_000),
        2 => time - time.rem_euclid(3_600_000_000),
        3 => days * DAY,
        // 2000-01-01 is a Saturday.
        4 => (days - (days + 5).rem_euclid(7)) * DAY,
        5 => (days - day) * DAY,
        6 => day_of(year, month / 3 * 3) * DAY,
        _ => day_of(year, 0) * DAY,
    };
    if time < -211_813_488_000_000_000 { Err(TIMESTAMP_RANGE) } else { Ok(Some(time)) }
}
fn extract(ty: u32, value: i64, field: i32) -> Value {
    if is_infinite(ty, value) {
        return [0, 9].contains(&field).then_some(if value > 0 { i64::MAX } else { i64::MIN });
    }
    let time = if ty == I32 { value * DAY } else { value };
    let days = time.div_euclid(DAY);
    let (year, month, day) = date_of(days);
    let weekday = (days + 6).rem_euclid(7);
    Some(match field {
        0 => year - i64::from(year <= 0),
        1 => month / 3 + 1,
        2 => month + 1,
        3 => day + 1,
        4 => weekday,
        5 => (weekday + 6) % 7 + 1,
        6 => days - day_of(year, 0) + 1,
        7 => time.rem_euclid(DAY) / 3_600_000_000,
        8 => time.rem_euclid(DAY) / 60_000_000 % 60,
        // A date in seconds; a timestamp in microseconds.
        _ if ty == I32 => (days + 10_957) * 86_400,
        _ => time + 946_684_800_000_000,
    })
}

impl<'a> Row<'a> {
    /// Runs the whole program; the operation that fails and its error.
    fn run(case: &'a Case, rows: &'a Rows, row: usize) -> Result<Self, (u32, u32)> {
        let mut this = Self { case, rows, row, registers: [None; 16], masks: [Some(false); 32] };
        this.masks[0] = Some(true);
        for at in 0..case.op_count() {
            this.step(at).map_err(|code| (at as u32, code))?;
        }
        Ok(this)
    }
    fn is_on(&self, mask: u32) -> bool {
        self.masks[mask as usize] == Some(true)
    }
    fn step(&mut self, at: usize) -> Result<(), u32> {
        let [head, fields, last, aux, low, high, pool, items] = self.case.op(at);
        let [op, ty, to_ty, flags] = head.to_le_bytes().map(u32::from);
        let [dst, a, b, c] = fields.to_le_bytes().map(u32::from);
        let (act, scale, aux) = (last & 255, u32::from((last >> 8) as u16), aux as i32);
        let imm = i64::from(high as i32) << 32 | i64::from(low);
        let register = |at: u32| self.registers[at as usize & 15];
        let known = |at: u32| self.masks[at as usize & 31];
        let second = if flags & 1 == 1 { Some(imm) } else { register(b) };
        let raised = |found: Raised| match found {
            Err(_) if !self.is_on(act) => Ok(None),
            found => found,
        };
        let set = |value: bool| Some(Some(value));
        let mut value = None;
        let mut mask = None;
        match op {
            op::LOAD_COL => {
                let stored = self.rows.columns[a as usize][self.row];
                value = Some(if ty == F64 { stored.map(|key| f8_from_key(key).to_bits() as i64) } else { stored });
            }
            op::LOAD_CONST => value = Some(Some(imm)),
            op::LOAD_NULL => value = Some(None),
            op::COPY => value = Some(register(a)),
            op::BLEND => value = self.is_on(c).then(|| register(a)),
            op::CAST => {
                value = Some(match register(a) {
                    Some(x) if to_ty == F64 && ty == NUM => Some((x as f64 / 10f64.powi(aux)).to_bits() as i64),
                    Some(x) if to_ty == F64 && ty != F64 => Some((x as f64).to_bits() as i64),
                    Some(x) if to_ty == NUM && ty != NUM => raised(int4(x.checked_mul(10i64.pow(scale)), I64))?,
                    same => same,
                });
            }
            op::RESCALE => {
                let scaled = register(a).map(|x| raised(int4(x.checked_mul(10i64.pow(aux as u32)), I64)));
                value = Some(scaled.transpose()?.flatten());
            }
            op::ADD | op::SUB | op::MUL | op::DIV => {
                let both = register(a).zip(second);
                value = Some(both.map(|(x, y)| raised(arithmetic(op, ty, x, y))).transpose()?.flatten());
            }
            op::NEG | op::ABS => {
                let change = |x: i64| match ty {
                    F64 if op == op::NEG => Ok(Some((-float(x)).to_bits() as i64)),
                    F64 => Ok(Some(float(x).abs().to_bits() as i64)),
                    _ if op == op::ABS && x >= 0 => Ok(Some(x)),
                    _ => int4(x.checked_neg(), ty),
                };
                value = Some(register(a).map(|x| raised(change(x))).transpose()?.flatten());
            }
            op::DATE_TRUNC => {
                value = Some(register(a).map(|x| raised(truncate(ty, x, aux))).transpose()?.flatten());
            }
            op::EXTRACT => value = Some(register(a).and_then(|x| extract(ty, x, aux))),
            op::CMP => {
                let both = register(a).zip(second);
                mask = Some(both.map(|(x, y)| holds(aux as u32, order(ty, x, y))));
            }
            op::IN_SET => {
                let pool = &self.case.pool[pool as usize..];
                let has = |x: i64| match flags & 1 {
                    1 => usize::try_from(x.wrapping_sub(imm))
                        .is_ok_and(|bit| bit < items as usize * 32 && pool[bit / 32] >> (bit % 32) & 1 == 1),
                    _ => pool.as_chunks::<2>().0[..items as usize].contains(&[x as u32, (x >> 32) as u32]),
                };
                mask = Some(register(a).map(has));
            }
            op::IS_NULL => mask = set(register(a).is_none() != (aux != 0)),
            op::MASK_AND => {
                mask = Some(match (known(a), known(b)) {
                    (Some(false), _) | (_, Some(false)) => Some(false),
                    (x, y) => x.zip(y).map(|_| true),
                });
            }
            op::MASK_OR => {
                mask = Some(match (known(a), known(b)) {
                    (Some(true), _) | (_, Some(true)) => Some(true),
                    (x, y) => x.zip(y).map(|_| false),
                });
            }
            op::MASK_NOT => mask = Some(known(a).map(|x| !x)),
            op::MASK_COL => mask = Some(self.rows.columns[a as usize][self.row].map(|x| x != 0)),
            op::MASK_CONST => mask = Some((flags & 2 != 0).then_some(flags & 1 != 0)),
            op::MASK_UNKNOWN => mask = Some(None),
            op::MASK_ISNULL => mask = set(known(a).is_none() != (aux != 0)),
            op::MASK_BLEND => mask = self.is_on(c).then(|| known(a)),
            op::ACT_COPY => mask = set(self.is_on(a)),
            op::ACT_AND => mask = set(self.is_on(a) && self.is_on(b)),
            op::ACT_ANDN => mask = set(self.is_on(a) && !self.is_on(b)),
            op::ACT_NOTFALSE => mask = set(self.is_on(a) && known(b) != Some(false)),
            op::ACT_NOTVALID => mask = set(self.is_on(a) && register(b).is_none()),
            op::ACT_UNKNOWN => mask = set(self.is_on(a) && known(b).is_none()),
            _ => panic!("the oracle does not know operation {op}"),
        }
        if let Some(value) = value {
            self.registers[dst as usize] = value;
        }
        if let Some(mask) = mask {
            self.masks[dst as usize] = mask;
        }
        Ok(())
    }
    fn is_kept(&self) -> bool {
        self.case.spec.where_slot == NONE.into() || self.is_on(self.case.spec.where_slot)
    }
    fn sort_key(&self) -> Value {
        let value = self.registers[self.case.spec.sort_reg as usize];
        if self.case.spec.sort_float { value.map(|bits| sort_key(float(bits))) } else { value }
    }
}

/// An aggregate of a group.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Acc {
    pub count: i64,
    pub sum: i128,
    pub float_sum: f64,
    pub best: Option<i64>,
}
#[derive(Clone, Debug, Default)]
pub struct Group {
    pub rows: i64,
    pub accs: Vec<Acc>,
}
pub type Groups = HashMap<Vec<Value>, Group>;
#[derive(Debug)]
pub enum Expected {
    Groups(Groups),
    Error(ProgramError),
}
impl Group {
    fn add(&mut self, row: &Row<'_>) {
        self.rows += 1;
        let spec = &row.case.spec;
        self.accs.resize(spec.naggs as usize, Acc::default());
        for (agg, acc) in spec.agg.iter().zip(&mut self.accs) {
            if agg.freg != NONE && !row.is_on(agg.freg.into()) {
                continue;
            }
            if agg.kind == SIFT_VK_AK_COUNT_STAR {
                acc.count += 1;
                continue;
            }
            let Some(value) = row.registers[usize::from(agg.vreg)] else {
                continue;
            };
            acc.count += 1;
            match agg.kind {
                SIFT_VK_AK_SUM_I => acc.sum += i128::from(value),
                SIFT_VK_AK_SUM_F => acc.float_sum += float(value),
                SIFT_VK_AK_MIN => acc.best = Some(acc.best.map_or(value, |best| best.min(value))),
                SIFT_VK_AK_MAX => acc.best = Some(acc.best.map_or(value, |best| best.max(value))),
                SIFT_VK_AK_MIN_F | SIFT_VK_AK_MAX_F => {
                    let key = f8_key(float(value));
                    let is_least = agg.kind == SIFT_VK_AK_MIN_F;
                    acc.best = Some(acc.best.map_or(key, |best| if is_least { best.min(key) } else { best.max(key) }));
                }
                _ => {}
            }
        }
    }
}
fn is_outside(case: &Case, key: &[Value]) -> bool {
    let spec = &case.spec;
    spec.mode == SIFT_VK_DENSE
        && key.iter().enumerate().any(|(at, value)| {
            value.is_some_and(|v| v.wrapping_sub(spec.dense_kmin[at]) as u64 >= u64::from(spec.dense_span[at] - 1))
        })
}
/// The groups of the job, or the first row that fails.
pub fn expect(data: &Data, case: &Case) -> Expected {
    let keys = &case.spec.key_reg[..case.spec.nkeys as usize];
    let mut groups = Groups::new();
    if keys.is_empty() {
        groups.insert(Vec::new(), Group { rows: 0, accs: vec![Acc::default(); case.spec.naggs as usize] });
    }
    for (granule, rows) in data.granules.iter().enumerate() {
        for at in (0..rows.count).filter(|&row| !rows.is_dead(row)) {
            let fail = |(action, code)| {
                Expected::Error(ProgramError { granule: granule as u32, row: at as u32, action, code })
            };
            let row = match Row::run(case, rows, at) {
                Err(error) => return fail(error),
                Ok(row) if !row.is_kept() => continue,
                Ok(row) => row,
            };
            let key: Vec<Value> = keys.iter().map(|&register| row.registers[usize::from(register)]).collect();
            if is_outside(case, &key) {
                return fail((0, KEY_RANGE));
            }
            groups.entry(key).or_default().add(&row);
        }
    }
    Expected::Groups(groups)
}
/// The groups of a job that fails on no row.
pub fn groups(data: &Data, case: &Case) -> Groups {
    match expect(data, case) {
        Expected::Groups(groups) => groups,
        Expected::Error(error) => panic!("the job fails: {error:?}"),
    }
}

fn is_near(a: f64, b: f64) -> bool {
    a.is_nan() && b.is_nan() || a == b || (a - b).abs() <= 1e-9 * a.abs().max(b.abs()).max(1.0)
}
/// Whether the words of a group say what the oracle does.
fn is_same(case: &Case, words: &[i64], group: &Group) -> bool {
    let same = |((words, agg), acc): ((&[i64; 3], &SiftVkAgg), &Acc)| match agg.kind {
        SIFT_VK_AK_COUNT_STAR | SIFT_VK_AK_COUNT => words[0] == acc.count,
        SIFT_VK_AK_SUM_I => {
            (i128::from(words[1]) << 32) + i128::from(words[0] as u64) == acc.sum && words[2] == acc.count
        }
        SIFT_VK_AK_SUM_F => is_near(float(words[0]), acc.float_sum) && words[2] == acc.count,
        _ => words[2] == acc.count && acc.best.is_none_or(|best| best == words[0]),
    };
    words[0] == group.rows && words[1..].as_chunks::<3>().0.iter().zip(&case.spec.agg).zip(&group.accs).all(same)
}
/// The place of a group in the answer of a dense job, each key a digit.
pub fn dense_place(case: &Case, key: &[Value]) -> usize {
    key.iter().enumerate().fold(0, |place, (at, value)| {
        let span = case.spec.dense_span[at] as usize;
        place * span + value.map_or(span - 1, |value| (value - case.spec.dense_kmin[at]) as usize)
    })
}
/// The key of a group of a hash job, and what follows it.
pub fn split_group<'a>(case: &Case, words: &'a [i64]) -> (Vec<Value>, &'a [i64]) {
    let (keys, rest) = words.split_at(case.spec.nkeys as usize);
    (keys.iter().enumerate().map(|(at, &key)| (rest[0] >> at & 1 == 0).then_some(key)).collect(), &rest[1..])
}
pub fn compare(name: &str, case: &Case, expected: &Expected, out: &Outcome<'_>) {
    let groups = match expected {
        Expected::Error(error) => {
            assert_eq!((out.status, out.answer.error), (Status::ProgramError, *error), "{name}: {}", out.why);
            return;
        }
        Expected::Groups(groups) => groups,
    };
    assert_eq!(out.status, Status::Ok, "{name}: {} {:?}", out.why, out.answer.error);
    let mut found = 0;
    let mut check = |key: &[Value], words: &[i64]| {
        let group = groups.get(key).unwrap_or_else(|| panic!("{name}: the group {key:?} has no row"));
        assert!(is_same(case, words, group), "{name}: group {key:?} is {words:?}, not {group:?}");
        found += 1;
    };
    let words = 1 + 3 * case.spec.naggs as usize;
    match case.spec.mode {
        SIFT_VK_UNGROUPED => check(&[], out.accs),
        SIFT_VK_DENSE => {
            let spans = &case.spec.dense_span[..case.spec.nkeys as usize];
            assert_eq!(out.answer.groups, spans.iter().product::<u32>(), "{name}: groups");
            groups.keys().for_each(|key| check(key, &out.accs[dense_place(case, key) * words..][..words]));
            assert_eq!(out.accs.chunks(words).filter(|group| group[0] != 0).count(), groups.len(), "{name}: groups");
        }
        _ => {
            for group in out.accs.chunks(out.answer.group_words as usize) {
                let (key, rest) = split_group(case, group);
                check(&key, rest);
            }
            assert_eq!(out.answer.groups as usize, groups.len(), "{name}: groups");
        }
    }
    assert_eq!(found, groups.len(), "{name}: groups");
}

/// Whether the sort key of a candidate is NULL, and its granule and row.
pub fn place(tag: i64) -> (bool, usize, usize) {
    (tag >> 62 & 1 == 1, (tag >> 32 & 0x3FFF_FFFF) as usize, tag as u32 as usize)
}
/// The candidates of a top N are its first rows, in order; which of the rows that tie is open.
pub fn compare_top(name: &str, data: &Data, case: &Case, out: &Outcome<'_>) {
    let spec = &case.spec;
    assert_eq!(out.status, Status::Ok, "{name}: {} {:?}", out.why, out.answer.error);
    let mut rows = HashMap::new();
    for (granule, stored) in data.granules.iter().enumerate() {
        for at in (0..stored.count).filter(|&row| !stored.is_dead(row)) {
            let row = Row::run(case, stored, at).unwrap_or_else(|error| panic!("{name}: row {at} fails: {error:?}"));
            let key = row.sort_key();
            if row.is_kept() && (key.is_some() || spec.topn_nulls) {
                rows.insert((granule, at), key);
            }
        }
    }
    let mut keys: Vec<Value> = rows.values().copied().collect();
    keys.sort_unstable_by(|a, b| {
        let order = if spec.topn_desc { b.cmp(a) } else { a.cmp(b) };
        if a.is_none() || b.is_none() { b.is_none().cmp(&a.is_none()) } else { order }
    });
    keys.truncate(spec.topn_k as usize);
    let mut seen = HashSet::new();
    let found: Vec<Value> = out
        .candidates
        .iter()
        .map(|&[key, tag]| {
            let (is_null, granule, row) = place(tag);
            let key = (!is_null).then_some(key);
            assert_eq!(rows.get(&(granule, row)), Some(&key), "{name}: row {row} of granule {granule}");
            assert!(seen.insert(tag), "{name}: row {row} of granule {granule} is there twice");
            key
        })
        .collect();
    assert_eq!(found, keys, "{name}: the sort keys");
}
