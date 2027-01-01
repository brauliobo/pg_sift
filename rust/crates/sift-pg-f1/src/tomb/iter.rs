//! Walks over a tombstone log. The runs that a walk reads stay open until it is dropped, also when the
//! log replaces them.

use crate::common::invariant_err;
use crate::dml::tomb_dv::{CSiftDvRec, sift_dv_decode};
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::runs::{MergedTombs, TombCursor};
use crate::tomb::runtime::tomb_flatten_inner;
use crate::tomb::tomb::{CSiftTomb, as_tomb_slice};
use sift_f1_col::fold_marks::EntrySlices;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};
use sift_maint::tomb_alg::find_tomb_run;
use std::collections::VecDeque;

fn cut_short() -> SiftError {
    invariant_err("sift: a deletion record of the tombstone log is cut short")
}

/// The number of entries of the deletion record that starts with `head`.
fn record_len(head: &[CSiftTomb]) -> Result<usize, SiftError> {
    sift_f1_store::tomb::dv_header_slots(head)
        .ok_or_else(|| invariant_err("sift: a deletion record of the tombstone log is damaged"))
}

/// Every entry of the log, ordered by key and then by age.
#[derive(Debug)]
pub(crate) struct TombWalk<'a> {
    held: core::slice::Iter<'a, CSiftTomb>,
    runs: Option<MergedTombs>,
    record: Vec<CSiftTomb>,
}

impl<'a> TombWalk<'a> {
    pub(crate) fn new(log: Option<&'a mut CSiftTombLog>) -> Result<Self, SiftError> {
        let t = log.ok_or_else(|| invariant_err("null tomb log"))?;
        tomb_flatten_inner(t)?;
        let runs = t.runs.get().map(|runs| runs.entries.merged()).transpose()?;
        Ok(Self { held: t.ents.entries().iter(), runs, record: Vec::new() })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        let spilled = self.runs.as_ref().and_then(MergedTombs::peek_key);
        if self.held.as_slice().first().is_some_and(|entry| spilled.is_none_or(|key| entry.key < key)) {
            return Ok(self.held.next().copied());
        }
        self.runs.as_mut().map_or(Ok(None), MergedTombs::pop)
    }

    /// The next entry, or all entries of a deletion record at once. Empty at the end.
    pub(crate) fn next_record(&mut self) -> Result<&mut [CSiftTomb], SiftError> {
        let head = self.next_entry()?;
        self.record.clear();
        self.record.extend(head);
        let mut want = if self.record.first().is_some_and(|head| head.kind == SIFT_TOMB_DVEC) { 2 } else { 0 };
        while self.record.len() < want {
            let body = self.next_entry()?.filter(|entry| entry.kind == SIFT_TOMB_DVEC_BODY).ok_or_else(cut_short)?;
            self.record.push(body);
            if self.record.len() == 2 {
                want = record_len(&self.record)?;
            }
        }
        Ok(&mut self.record)
    }
}

/// Every entry of the log in no order, a slice at a time.
#[derive(Debug)]
pub(crate) struct TombEach<'a> {
    arrays: core::array::IntoIter<&'a [CSiftTomb], 2>,
    runs: VecDeque<TombCursor>,
    block: Vec<CSiftTomb>,
}
impl<'a> TombEach<'a> {
    pub(crate) fn new(log: Option<&'a CSiftTombLog>) -> Result<Self, SiftError> {
        let t = log.ok_or_else(|| invariant_err("null tomb log"))?;
        Ok(Self { arrays: t.arrays().into_iter(), runs: spilled(t, 0), block: Vec::new() })
    }
}
impl EntrySlices for TombEach<'_> {
    fn next_slice(&mut self) -> Result<&[CSiftTomb], SiftError> {
        if let Some(entries) = self.arrays.find(|entries| !entries.is_empty()) {
            return Ok(entries);
        }
        self.block.clear();
        while self.block.is_empty()
            && let Some(run) = self.runs.front_mut()
        {
            run.read_block(&mut self.block)?;
            if self.block.is_empty() {
                self.runs.pop_front();
            }
        }
        Ok(&self.block)
    }
}

/// The entries of one key, run by run and then those in memory. It holds one block of one run.
#[derive(Debug)]
pub(crate) struct TombKeyWalk<'a> {
    key: u64,
    runs: VecDeque<TombCursor>,
    held: [core::slice::Iter<'a, CSiftTomb>; 2],
}

fn spilled(log: &CSiftTombLog, from: u64) -> VecDeque<TombCursor> {
    log.runs.get().map(|runs| runs.entries.cursors(from).into()).unwrap_or_default()
}

impl<'a> TombKeyWalk<'a> {
    pub(crate) fn new(log: Option<&'a CSiftTombLog>, key: u64) -> Result<Self, SiftError> {
        let t = log.ok_or_else(|| invariant_err("null tomb log"))?;
        let held = t.arrays().map(|entries| {
            let (at, count) = find_tomb_run(as_tomb_slice(entries), key);
            entries[at..at + count].iter()
        });
        Ok(Self { key, runs: spilled(t, key), held })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        while let Some(run) = self.runs.front_mut() {
            if let Some(entry) = run.next_until(self.key)? {
                return Ok(Some(entry));
            }
            self.runs.pop_front();
        }
        Ok(self.held.iter_mut().find_map(Iterator::next).copied())
    }
    pub(crate) fn next_deletion(&mut self, record: &mut CSiftDvRec) -> Result<bool, SiftError> {
        let mut slots = Vec::with_capacity(2);
        let mut want = 2;
        while slots.len() < want {
            let Some(entry) = self.next_entry()? else {
                return if slots.is_empty() { Ok(false) } else { Err(cut_short()) };
            };
            if slots.is_empty() && entry.kind != SIFT_TOMB_DVEC {
                continue;
            }
            slots.push(entry);
            if slots.len() == 2 {
                want = record_len(&slots)?;
            }
        }
        // SAFETY: `slots` holds one whole record and the caller passes the place for it.
        unsafe { sift_dv_decode(slots.as_ptr(), want as u32, record) };
        Ok(true)
    }
}
