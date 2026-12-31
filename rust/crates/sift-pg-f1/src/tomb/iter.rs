//! Walks over a tombstone log. The runs that a walk reads stay open until it is dropped, also when the
//! log replaces them.

use crate::common::invariant_err;
use crate::dml::tomb_dv::{sift_dv_decode, sift_dv_slots_of};
use crate::tomb::abi::CSiftTombLog;
use crate::tomb::runs::{MergedTombs, TombCursor};
use crate::tomb::runtime::tomb_flatten_inner;
use crate::tomb::tomb::{CSiftTomb, as_tomb_slice};
use core::ffi::c_void;
use core::ops::Range;
use sift_f1_col::fold_marks::EntrySlices;
use sift_host::SiftError;
use sift_maint::tomb::{SIFT_TOMB_CAP, SIFT_TOMB_DVEC, SIFT_TOMB_DVEC_BODY};
use sift_maint::tomb_alg::find_tomb_run;
use std::collections::VecDeque;

fn cut_short() -> SiftError {
    invariant_err("sift: a deletion record of the tombstone log is cut short")
}

/// The number of entries of the deletion record that starts with `head`.
fn record_len(head: &[CSiftTomb]) -> Result<usize, SiftError> {
    let mut record = [CSiftTomb::default(); SIFT_TOMB_CAP];
    record[..2].copy_from_slice(head);
    // SAFETY: the pointer covers as many entries as the call says.
    match unsafe { sift_dv_slots_of(record.as_ptr(), SIFT_TOMB_CAP as u32) } as usize {
        want @ 2..=SIFT_TOMB_CAP => Ok(want),
        _ => Err(invariant_err("sift: a deletion record of the tombstone log is damaged")),
    }
}

/// Every entry of the log, ordered by key and then by age.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct TombWalk {
    log: *const CSiftTombLog,
    at: usize,
    runs: Option<MergedTombs>,
    record: Vec<CSiftTomb>,
}

impl TombWalk {
    /// # Safety
    /// The log must stay alive and unchanged while the walk is used.
    pub(crate) unsafe fn new(log: *mut CSiftTombLog) -> Result<Self, SiftError> {
        // SAFETY: the caller passes a live log.
        let t = unsafe { log.as_mut() }.ok_or_else(|| invariant_err("null tomb log"))?;
        tomb_flatten_inner(t)?;
        let runs = t.runs().map(|runs| runs.entries.merged()).transpose()?;
        Ok(Self { log, at: 0, runs, record: Vec::new() })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        // SAFETY: `new` requires a live log.
        let held = unsafe { &*self.log }.arrays()[0].get(self.at).copied();
        let spilled = self.runs.as_ref().and_then(MergedTombs::peek_key);
        if let Some(entry) = held
            && spilled.is_none_or(|key| entry.key < key)
        {
            self.at += 1;
            return Ok(Some(entry));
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
pub(crate) struct TombEach {
    log: *const CSiftTombLog,
    arrays: Range<usize>,
    runs: VecDeque<TombCursor>,
    block: Vec<CSiftTomb>,
}

impl TombEach {
    /// # Safety
    /// The log must stay alive and unchanged while the walk is used.
    pub(crate) unsafe fn new(log: *const CSiftTombLog) -> Result<Self, SiftError> {
        // SAFETY: the caller passes a live log.
        let t = unsafe { log.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        Ok(Self { log, arrays: 0..2, runs: spilled(t, 0), block: Vec::new() })
    }
}

impl EntrySlices for TombEach {
    fn next_slice(&mut self) -> Result<&[CSiftTomb], SiftError> {
        for array in self.arrays.by_ref() {
            // SAFETY: `new` requires a live log.
            let entries = unsafe { &*self.log }.arrays()[array];
            if !entries.is_empty() {
                return Ok(entries);
            }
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
pub(crate) struct TombKeyWalk {
    log: *const CSiftTombLog,
    key: u64,
    runs: VecDeque<TombCursor>,
    held: [Range<usize>; 2],
}

fn spilled(log: &CSiftTombLog, from: u64) -> VecDeque<TombCursor> {
    log.runs().map(|runs| runs.entries.cursors(from).into()).unwrap_or_default()
}

impl TombKeyWalk {
    /// # Safety
    /// The log must stay alive and unchanged while the walk is used.
    pub(crate) unsafe fn new(log: *const CSiftTombLog, key: u64) -> Result<Self, SiftError> {
        // SAFETY: the caller passes a live log.
        let t = unsafe { log.as_ref() }.ok_or_else(|| invariant_err("null tomb log"))?;
        let held = t.arrays().map(|entries| {
            let (at, count) = find_tomb_run(as_tomb_slice(entries), key);
            at..at + count
        });
        Ok(Self { log, key, runs: spilled(t, key), held })
    }

    pub(crate) fn next_entry(&mut self) -> Result<Option<CSiftTomb>, SiftError> {
        while let Some(run) = self.runs.front_mut() {
            if let Some(entry) = run.next_until(self.key)? {
                return Ok(Some(entry));
            }
            self.runs.pop_front();
        }
        // SAFETY: `new` requires a live log that did not change since the ranges were taken.
        let arrays = unsafe { &*self.log }.arrays();
        Ok(self.held.iter_mut().zip(arrays).find_map(|(held, entries)| held.next().map(|at| entries[at])))
    }

    /// Decodes the next deletion record of the key into `record`. False at the end.
    ///
    /// # Safety
    /// `record` must point to a `SiftDvRec`.
    pub(crate) unsafe fn next_deletion(&mut self, record: *mut c_void) -> Result<bool, SiftError> {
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
        unsafe { sift_dv_decode(slots.as_ptr(), want as u32, record.cast()) };
        Ok(true)
    }
}
