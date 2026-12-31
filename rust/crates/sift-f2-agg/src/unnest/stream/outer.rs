//! The groups of the outer query, collected from the finished groups of many facts before they are merged there.

use super::{MAX_KEYS, StreamRow, Words, bits, set_bit};
use crate::unnest::parallel_streams::{outer_distinct_hash, outer_key_hash_words, same_key};
use crate::unnest::two_stream_exec::{spine_ht_insert, spine_ht_probe};
use sift_abi::acc::Acc;
use sift_abi::float::NanRule;
use sift_simd::agg::{CmpOp, f8_cmp};
use std::sync::Arc;

/// The most aggregates of the outer query.
pub const MAX_OUTER_AGGS: usize = 32;
const GROUPS: usize = 2048;
const VALUES: usize = 4096;
const MAX_SEALED: u64 = 4;

/// Where a value of the outer query comes from, for one arm. A constant without a value is null.
#[derive(Clone, Copy, Debug)]
pub enum Source {
    Constant(Option<i64>),
    Key(u8),
    Agg(u8),
    /// A column of the matching row of the spine.
    Spine(u8),
}

#[derive(Clone, Copy, Debug)]
pub enum Condition {
    Null,
    NotNull,
    Compare(CmpOp, f64),
}

/// The argument of an outer aggregate: the source, when its tests hold.
#[derive(Clone, Debug)]
pub struct Argument {
    pub source: Source,
    pub tests: Vec<(Source, Condition)>,
    /// One test is enough.
    pub any: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OuterAgg {
    /// Counts the groups that arrive.
    Rows,
    Values,
    /// Counts distinct values that are the ids of the facts, so that each fact counts once.
    Facts,
    Distinct,
    Floats,
    Integers,
}

/// One arm as the outer query sees it.
#[derive(Clone, Debug)]
pub struct OuterArm {
    pub keys: Vec<Source>,
    /// The columns that are joined with the spine.
    pub join: Vec<Source>,
    /// By outer aggregate; one that counts rows has no argument.
    pub arguments: Vec<Option<Argument>>,
}

/// The rows of the table that the groups are joined with, by key.
#[derive(Clone, Debug)]
pub struct Spine {
    keys: usize,
    /// The keys for which null matches null.
    null_safe: u32,
    slots: Vec<u32>,
    words: Vec<i64>,
    valid: Vec<u32>,
    /// For each row the columns that the outer query groups by.
    columns: Vec<Vec<Option<i64>>>,
}

impl Spine {
    pub fn new(keys: usize, null_safe: u32, rows: usize) -> Self {
        let slots = vec![0; if rows == 0 { 0 } else { (rows * 2).next_power_of_two().max(16) }];
        let (words, valid, columns) =
            (Vec::with_capacity(rows * keys), Vec::with_capacity(rows), Vec::with_capacity(rows));
        Self { keys, null_safe, slots, words, valid, columns }
    }

    /// Adds the next row. No more rows may be added than the spine was made for.
    pub fn push(&mut self, key: &[Option<i64>], columns: Vec<Option<i64>>) {
        let row = self.valid.len();
        let valid = key.iter().enumerate().fold(0, |valid, (at, word)| valid | u32::from(word.is_some()) << at);
        self.words.extend(key.iter().map(|word| word.unwrap_or_default()));
        self.valid.push(valid);
        self.columns.push(columns);
        if self.matches_nulls(valid) {
            let mask = self.slots.len() as u32 - 1;
            spine_ht_insert(&mut self.slots, mask, &self.words[row * self.keys..], valid, row as u32);
        }
    }

    const fn matches_nulls(&self, valid: u32) -> bool {
        let all = if self.keys == MAX_KEYS { u32::MAX } else { (1 << self.keys) - 1 };
        (valid | self.null_safe) & all == all
    }

    fn find(&self, key: &Words, valid: u32) -> Option<usize> {
        if self.slots.is_empty() || !self.matches_nulls(valid) {
            return None;
        }
        let mask = self.slots.len() as u32 - 1;
        usize::try_from(spine_ht_probe(&self.slots, mask, &self.words, &self.valid, self.keys, key, valid)).ok()
    }
}

/// How the groups of the arms become groups of the outer query.
#[derive(Clone, Debug)]
pub struct OuterShape {
    pub nkeys: usize,
    pub aggs: Vec<OuterAgg>,
    pub arms: Vec<OuterArm>,
    pub spine: Option<Spine>,
}

impl OuterShape {
    pub fn counts_facts(&self) -> bool {
        self.aggs.contains(&OuterAgg::Facts)
    }

    fn distinct(&self) -> usize {
        self.aggs.iter().filter(|&&agg| agg == OuterAgg::Distinct).count()
    }

    const fn part_bytes(&self, distinct: bool) -> usize {
        GROUPS * (size_of::<OuterGroup>() + self.aggs.len() * size_of::<Acc>())
            + if distinct { VALUES * size_of::<OuterValue>() } else { 0 }
    }

    /// The memory of a batch, without what it seals.
    pub fn bytes(&self) -> usize {
        let distinct = self.distinct() > 0;
        size_of::<OuterBatch>()
            + self.part_bytes(distinct)
            + 2 * size_of::<u16>() * (GROUPS + if distinct { VALUES } else { 0 })
            + self.spine.as_ref().map_or(0, |spine| spine.valid.len().div_ceil(64) * size_of::<u64>())
    }
}

/// A finished group with the words of its keys and the row of the spine that it matches.
struct Input<'a, K, W> {
    group: &'a StreamRow<K>,
    word: W,
    spine: Option<&'a [Option<i64>]>,
}

impl<K, W: Fn(usize) -> i64> Input<'_, K, W> {
    #[inline]
    fn get(&self, source: Source) -> Option<i64> {
        match source {
            Source::Constant(word) => word,
            Source::Key(key) => (self.group.key_valid >> key & 1 != 0).then(|| (self.word)(usize::from(key))),
            Source::Agg(agg) => {
                (self.group.values_valid >> agg & 1 != 0).then(|| self.group.values[usize::from(agg)] as i64)
            }
            Source::Spine(column) => self.spine?[usize::from(column)],
        }
    }

    fn holds(&self, &(source, condition): &(Source, Condition)) -> bool {
        let word = self.get(source);
        match condition {
            Condition::Null => word.is_none(),
            Condition::NotNull => word.is_some(),
            Condition::Compare(op, with) => word.is_some_and(|w| op.holds(f8_cmp(f64::from_bits(w as u64), with))),
        }
    }

    #[inline]
    fn argument(&self, argument: &Argument) -> Option<i64> {
        let word = self.get(argument.source)?;
        let mut tests = argument.tests.iter();
        let kept = if argument.any { tests.any(|test| self.holds(test)) } else { tests.all(|test| self.holds(test)) };
        kept.then_some(word)
    }

    /// The words of the sources, and which of them are not null.
    #[inline]
    fn words(&self, sources: &[Source]) -> (Words, u32) {
        let (mut words, mut valid) = ([0; _], 0);
        for (at, &source) in sources.iter().enumerate() {
            if let Some(word) = self.get(source) {
                words[at] = word;
                valid |= 1 << at;
            }
        }
        (words, valid)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct OuterGroup {
    pub key: Words,
    pub key_valid: u32,
    hash: u64,
    /// By aggregate the last fact it counted, or the place of the last distinct value.
    last: [u16; MAX_OUTER_AGGS],
}

#[derive(Clone, Copy, Debug)]
pub struct OuterValue {
    pub word: i64,
    pub group: u16,
    pub agg: u8,
}

/// Groups that are merged into the outer query together.
#[derive(Debug, Default)]
pub struct OuterPart {
    pub groups: Vec<OuterGroup>,
    /// For each group one sum by aggregate.
    pub sums: Vec<Acc>,
    pub values: Vec<OuterValue>,
    /// The groups of the arms that were added.
    pub cells: u32,
}

impl OuterPart {
    fn new(aggs: usize, distinct: bool) -> Self {
        Self {
            groups: Vec::with_capacity(GROUPS),
            sums: Vec::with_capacity(GROUPS * aggs),
            values: Vec::with_capacity(if distinct { VALUES } else { 0 }),
            cells: 0,
        }
    }

    fn clear(&mut self) {
        self.groups.clear();
        self.sums.clear();
        self.values.clear();
        self.cells = 0;
    }
}

/// Splits a hash into a tag above the index of an entry and the first slot to look at.
const fn tag_and_slot(hash: u64, entries: usize) -> (u16, usize) {
    let tag = (hash >> 16) as u16 & !(entries as u16 - 1);
    (if tag == 0 { entries as u16 } else { tag }, hash as usize & (2 * entries - 1))
}

#[derive(Debug)]
struct OuterTable {
    current: OuterPart,
    parts: Vec<OuterPart>,
    sealed: usize,
    group_slots: Vec<u16>,
    value_slots: Vec<u16>,
    spine_matched: Vec<u64>,
}

impl OuterTable {
    fn clear_current(&mut self) {
        self.group_slots.fill(0);
        self.value_slots.fill(0);
        self.current.clear();
    }

    /// Puts the current groups aside, unless there is no room for more.
    fn seal(&mut self) -> Option<()> {
        if !self.current.groups.is_empty() {
            core::mem::swap(&mut self.current, self.parts.get_mut(self.sealed)?);
            self.sealed += 1;
            self.clear_current();
        }
        Some(())
    }

    #[inline]
    fn group(&mut self, shape: &OuterShape, key: &Words, valid: u32) -> Option<usize> {
        let hash = outer_key_hash_words(shape.nkeys, key, valid);
        let (tag, mut slot) = tag_and_slot(hash, GROUPS);
        while self.group_slots[slot] != 0 {
            let entry = self.group_slots[slot];
            if entry & !(GROUPS as u16 - 1) == tag {
                let at = usize::from(entry & (GROUPS as u16 - 1));
                let group = &self.current.groups[at];
                if group.hash == hash && group.key_valid == valid && same_key(valid, |k| group.key[k] == key[k]) {
                    return Some(at);
                }
            }
            slot = (slot + 1) & (2 * GROUPS - 1);
        }
        if self.current.groups.len() == GROUPS {
            if shape.counts_facts() {
                return None;
            }
            self.seal()?;
            slot = tag_and_slot(hash, GROUPS).1;
        }
        let at = self.current.groups.len();
        self.current.groups.push(OuterGroup { key: *key, key_valid: valid, hash, last: [0; _] });
        self.current.sums.resize((at + 1) * shape.aggs.len(), Acc::default());
        self.group_slots[slot] = tag | at as u16;
        Some(at)
    }

    #[inline]
    fn add_distinct(&mut self, group: usize, agg: usize, word: i64) -> Option<()> {
        let OuterPart { groups, values, .. } = &mut self.current;
        let last = &mut groups[group].last[agg];
        if *last != 0 && values[usize::from(*last - 1)].word == word {
            return Some(());
        }
        let (tag, mut slot) = tag_and_slot(u64::from(outer_distinct_hash(group, agg, word as u64)), VALUES);
        while self.value_slots[slot] != 0 {
            let entry = self.value_slots[slot];
            if entry & !(VALUES as u16 - 1) == tag {
                let at = entry & (VALUES as u16 - 1);
                let value = &values[usize::from(at)];
                if usize::from(value.group) == group && usize::from(value.agg) == agg && value.word == word {
                    *last = at + 1;
                    return Some(());
                }
            }
            slot = (slot + 1) & (2 * VALUES - 1);
        }
        if values.len() == VALUES {
            return None;
        }
        self.value_slots[slot] = tag | values.len() as u16;
        values.push(OuterValue { word, group: group as u16, agg: agg as u8 });
        *last = values.len() as u16;
        Some(())
    }

    #[inline]
    fn add<K>(
        &mut self,
        shape: &OuterShape,
        group: &StreamRow<K>,
        word: impl Fn(usize) -> i64,
        fact: u16,
    ) -> Option<()> {
        let arm = &shape.arms[usize::from(group.arm)];
        let mut input = Input { group, word, spine: None };
        if let Some(spine) = &shape.spine {
            let (key, valid) = input.words(&arm.join);
            let Some(row) = spine.find(&key, valid) else {
                return Some(());
            };
            set_bit(&mut self.spine_matched, row);
            input.spine = Some(&spine.columns[row]);
        }
        let (key, valid) = input.words(&arm.keys);
        let mut at = self.group(shape, &key, valid)?;
        if self.current.values.len() + shape.distinct() > VALUES && !shape.counts_facts() {
            self.seal()?;
            at = self.group(shape, &key, valid)?;
        }
        self.current.cells += 1;
        let first = at * shape.aggs.len();
        for (agg, (kind, argument)) in shape.aggs.iter().zip(&arm.arguments).enumerate() {
            let sum = &mut self.current.sums[first + agg];
            let Some(argument) = argument else {
                sum.n += 1;
                continue;
            };
            let Some(word) = input.argument(argument) else {
                continue;
            };
            match kind {
                OuterAgg::Facts => {
                    let last = &mut self.current.groups[at].last[agg];
                    sum.v0 += u64::from(*last != fact);
                    *last = fact;
                    continue;
                }
                OuterAgg::Distinct => {
                    self.add_distinct(at, agg, word)?;
                    continue;
                }
                OuterAgg::Floats => sum.add_f64(f64::from_bits(word as u64), NanRule::default()),
                OuterAgg::Integers => sum.add_int(i128::from(word)),
                OuterAgg::Rows | OuterAgg::Values => {}
            }
            sum.n += 1;
        }
        Some(())
    }
}

/// Groups of the outer query from the facts of one batch.
#[derive(Debug)]
pub struct OuterBatch {
    shape: Arc<OuterShape>,
    table: OuterTable,
    full: bool,
}

impl OuterBatch {
    /// A batch that seals as many parts as fit in the memory.
    pub(crate) fn new(shape: Arc<OuterShape>, sealed_bytes: u64) -> Self {
        let (aggs, distinct) = (shape.aggs.len(), shape.distinct() > 0);
        let sealed = (sealed_bytes / shape.part_bytes(distinct) as u64).min(MAX_SEALED);
        let spine = shape.spine.as_ref().map_or(0, |spine| spine.valid.len().div_ceil(64));
        let table = OuterTable {
            current: OuterPart::new(aggs, distinct),
            parts: (0..sealed).map(|_| OuterPart::new(aggs, distinct)).collect(),
            sealed: 0,
            group_slots: vec![0; 2 * GROUPS],
            value_slots: vec![0; if distinct { 2 * VALUES } else { 0 }],
            spine_matched: vec![0; spine],
        };
        Self { shape, table, full: false }
    }

    pub(crate) fn reset(&mut self) {
        self.table.clear_current();
        self.table.sealed = 0;
        self.table.spine_matched.fill(0);
        self.full = false;
    }

    /// Some groups were left out, so that nothing of the batch may be used.
    pub(crate) const fn full(&self) -> bool {
        self.full
    }

    /// Whether the groups of one more fact fit without sealing.
    pub(crate) fn fits(&self, cells: usize) -> bool {
        let part = &self.table.current;
        part.groups.is_empty()
            || part.groups.len() + cells <= GROUPS && part.values.len() + cells * self.shape.distinct() <= VALUES
    }

    /// Keeps the groups of a fact in one part when facts are counted.
    pub(crate) fn begin_fact(&mut self, cells: usize) {
        if !self.full && self.shape.counts_facts() && self.table.current.groups.len() + cells > GROUPS {
            self.full = self.table.seal().is_none();
        }
    }

    #[inline]
    pub(crate) fn add<K>(&mut self, group: &StreamRow<K>, word: impl Fn(usize) -> i64, fact: u16) {
        self.full = self.full || self.table.add(&self.shape, group, word, fact).is_none();
    }

    pub fn parts(&self) -> impl Iterator<Item = &OuterPart> {
        let table = &self.table;
        table.parts[..table.sealed].iter().chain([&table.current]).filter(|part| !part.groups.is_empty())
    }

    /// The rows of the spine that matched a group.
    pub fn spine_rows(&self) -> impl Iterator<Item = usize> {
        let words = self.table.spine_matched.iter().enumerate();
        words.flat_map(|(at, &word)| bits(word).map(move |bit| at * 64 + bit))
    }
}
