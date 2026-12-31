#![forbid(unsafe_code)]

//! Which marks of the tombstone log VACUUM's fold clears, and the bounded key buffer (spilling to a temporary file)
//! that hands them to the segments in sorted batches.

use sift_abi::ffi::CSiftTomb;
use sift_abi::xid::{xid_follows, xid_is_normal, xid_precedes};
use sift_f1_store::tomb::{SiftDvDesc, SiftTomb, SiftTombKind};
use sift_host::SiftError;
use std::collections::VecDeque;

/// `FrozenTransactionId`.
pub use sift_abi::pg::FROZEN_XID;
/// Marks fetched per host call.
pub(crate) const MARK_BATCH: usize = 256;

/// One mark of the log. `rows` is the row count of a deletion record head (`Dvec`), else 0.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LogMark {
    pub key: u64,
    pub xid: u32,
    pub rows: u32,
    pub kind: u16,
}

/// The marks of a log, a batch at a time.
pub trait MarkSource {
    /// Fills `out` and returns how many marks it holds; 0 at the end of the log.
    fn marks(&mut self, out: &mut [LogMark]) -> Result<usize, SiftError>;
}

/// The entries of a log, a slice at a time. A deletion record can start in one slice and end in the next.
pub trait EntrySlices {
    /// The next entries, empty at the end of the log.
    fn next_slice(&mut self) -> Result<&[CSiftTomb], SiftError>;
}

/// The marks of a log in the order of its entries.
#[derive(Debug)]
pub struct LogMarks<S> {
    entries: S,
    unread: VecDeque<LogMark>,
}

impl<S: EntrySlices> LogMarks<S> {
    pub const fn new(entries: S) -> Self {
        Self { entries, unread: VecDeque::new() }
    }
}

impl<S: EntrySlices> MarkSource for LogMarks<S> {
    fn marks(&mut self, batch: &mut [LogMark]) -> Result<usize, SiftError> {
        let is_head = |mark: &LogMark| mark.kind == SiftTombKind::Dvec as u16;
        while self.unread.back().is_none_or(is_head) {
            let entries = self.entries.next_slice()?;
            if entries.is_empty() {
                break;
            }
            for &entry in entries {
                if let Some(head) = self.unread.back_mut().filter(|mark| is_head(mark)) {
                    head.rows = SiftDvDesc::from_bytes(&SiftTomb::from(entry).body_payload()).count;
                }
                self.unread.push_back(LogMark { key: entry.key, xid: entry.xid, rows: 0, kind: entry.kind });
            }
        }
        let n = self.unread.len().min(batch.len());
        batch.iter_mut().zip(self.unread.drain(..n)).for_each(|(slot, mark)| *slot = mark);
        Ok(n)
    }
}

fn for_each_mark<S, F>(source: &mut S, mut visit: F) -> Result<(), SiftError>
where
    S: MarkSource + ?Sized,
    F: FnMut(&mut S, &LogMark) -> Result<(), SiftError>,
{
    let mut batch = [LogMark::default(); MARK_BATCH];
    loop {
        let n = source.marks(&mut batch)?;
        if n == 0 {
            return Ok(());
        }
        for mark in &batch[..n] {
            visit(source, mark)?;
        }
    }
}

fn is_row_mark(kind: u16) -> bool {
    kind == SiftTombKind::Delete as u16 || kind == SiftTombKind::Update as u16
}

fn before_horizon(xid: u32, horizon: u32) -> bool {
    xid_is_normal(xid) && xid_precedes(xid, horizon)
}

fn keep_newer(newest: &mut u32, xid: u32) {
    if xid_is_normal(xid) && (*newest == 0 || xid_follows(xid, *newest)) {
        *newest = xid;
    }
}

const MARK_WAL_BYTE: f64 = 600.0;
const FOLD_ROW_PRICE: f64 = 16.0;
const FOLD_WALK_PRICE: f64 = 35.0;
const FOLD_MARK_PRICE: f64 = 1100.0;
const FOLD_DV_PRICE: f64 = 120.0;
const FOLD_WAL_PRICE: f64 = 64.0 * 1024.0 * MARK_WAL_BYTE;
const FOLD_SHARE: f64 = 0.5;

/// Instructions a fold of `foldable` marks and `record_rows` deleted rows over an index of `rows` rows costs.
pub fn fold_price(foldable: u64, record_rows: u64, rows: u64) -> f64 {
    let marks = if foldable == 0 && record_rows == 0 { 1 } else { foldable };
    let walk = if marks > 0 { FOLD_WALK_PRICE * (rows as f64) } else { 0.0 };
    FOLD_ROW_PRICE * (rows as f64)
        + walk
        + FOLD_MARK_PRICE * (marks as f64)
        + FOLD_DV_PRICE * (record_rows as f64)
        + FOLD_WAL_PRICE
}

/// Has what the reads paid for the marks come to half of a fold?
pub fn fold_pays(paid: u64, foldable: u64, record_rows: u64, rows: u64) -> bool {
    paid as f64 >= FOLD_SHARE * fold_price(foldable, record_rows, rows)
}

/// Deletions no snapshot can still miss: `(marks, rows of deletion records)`.
pub fn count_foldable<S: MarkSource>(source: &mut S, horizon: u32) -> Result<(u64, u64), SiftError> {
    let (mut marks, mut record_rows) = (0u64, 0u64);
    for_each_mark(source, |_, m| {
        let record = m.kind == SiftTombKind::Dvec as u16;
        if (record || is_row_mark(m.kind)) && (m.xid == FROZEN_XID || before_horizon(m.xid, horizon)) {
            if record {
                record_rows += u64::from(m.rows);
            } else {
                marks += 1;
            }
        }
        Ok(())
    })?;
    Ok((marks, record_rows))
}

/// The newest committed transaction before `horizon` that wrote a deletion record; 0 when none did.
pub fn newest_record_xid<S: MarkSource>(
    source: &mut S,
    horizon: u32,
    mut committed: impl FnMut(u32) -> Result<bool, SiftError>,
) -> Result<u32, SiftError> {
    let mut newest = 0;
    for_each_mark(source, |_, m| {
        if m.kind == SiftTombKind::Dvec as u16 && before_horizon(m.xid, horizon) && committed(m.xid)? {
            keep_newer(&mut newest, m.xid);
        }
        Ok(())
    })?;
    Ok(newest)
}

/// What the fold needs of its host besides the log: visibility and the key buffer.
pub trait FoldHost: MarkSource {
    /// Is the heap line pointer of a frozen mark's key dead (or past the end of the heap)?
    fn item_dead(&mut self, key: u64) -> Result<bool, SiftError>;
    fn committed(&mut self, xid: u32) -> Result<bool, SiftError>;
    /// The key buffer, at its current size.
    fn keys(&mut self) -> &mut [u64];
    fn grow_keys(&mut self, space: u32) -> Result<(), SiftError>;
    /// Appends the first `n` keys of the buffer to the temporary file.
    fn spill(&mut self, n: u32) -> Result<(), SiftError>;
    fn rewind_spill(&mut self) -> Result<(), SiftError>;
    /// Reads the next `n` keys of the temporary file into the buffer.
    fn unspill(&mut self, n: u32) -> Result<(), SiftError>;
}

/// The keys collected by [`FoldKeys::collect`], handed out in batches of at most `cap`.
#[derive(Copy, Clone, Debug)]
pub struct FoldKeys {
    n: u32,
    cap: u32,
    /// Keys still in the temporary file.
    left: u64,
    spilled: bool,
    taken: bool,
    /// The newest normal transaction among the folded marks; 0 when none.
    pub newest: u32,
}

/// Removes adjacent repeats and returns the length that is left.
pub fn dedup_sorted(keys: &mut [u64]) -> usize {
    let mut k = 0;
    for i in 0..keys.len() {
        if k == 0 || keys[k - 1] != keys[i] {
            keys[k] = keys[i];
            k += 1;
        }
    }
    k
}

impl FoldKeys {
    pub fn collect<H: FoldHost>(host: &mut H, horizon: u32, cap: u32) -> Result<Self, SiftError> {
        let mut set = Self { n: 0, cap, left: 0, spilled: false, taken: false, newest: 0 };
        for_each_mark(host, |h, m| {
            let folds = is_row_mark(m.kind)
                && if m.xid == FROZEN_XID {
                    h.item_dead(m.key)?
                } else {
                    before_horizon(m.xid, horizon) && h.committed(m.xid)?
                };
            if folds {
                set.push(h, m.key)?;
                keep_newer(&mut set.newest, m.xid);
            }
            Ok(())
        })?;
        if set.spilled {
            set.flush(host)?;
            host.rewind_spill()?;
        }
        Ok(set)
    }

    fn push<H: FoldHost>(&mut self, host: &mut H, key: u64) -> Result<(), SiftError> {
        let space = host.keys().len() as u32;
        if self.n == space && space < self.cap {
            host.grow_keys(space.saturating_mul(2).min(self.cap))?;
        }
        if self.n as usize == host.keys().len() {
            self.spilled = true;
            self.flush(host)?;
        }
        host.keys()[self.n as usize] = key;
        self.n += 1;
        Ok(())
    }

    fn flush<H: FoldHost>(&mut self, host: &mut H) -> Result<(), SiftError> {
        host.spill(self.n)?;
        self.left += u64::from(self.n);
        self.n = 0;
        Ok(())
    }

    /// Loads the next batch into the host's buffer and returns its distinct keys' count; `None` when all were taken.
    pub fn next_batch<H: FoldHost>(&mut self, host: &mut H) -> Result<Option<u32>, SiftError> {
        if !self.spilled {
            if self.taken {
                return Ok(None);
            }
            self.taken = true;
        } else {
            self.n = u64::from(self.cap).min(self.left) as u32;
            self.left -= u64::from(self.n);
            host.unspill(self.n)?;
        }
        self.n = dedup_sorted(&mut host.keys()[..self.n as usize]) as u32;
        Ok((self.n > 0).then_some(self.n))
    }
}
