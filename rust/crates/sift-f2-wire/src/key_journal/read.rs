//! The readers' verdicts over the slot pages of one lineage.

use super::{DOM_ENTITY, DOM_UNKEYED, Edit, FL_AFTER, FL_BEFORE, KJ_INSERT};
use super::{Pages, SLOTS, Slot, XidMemo, Xids, later, normal};
use sift_abi::xid::xid_precedes;

/// A trim past `xmin` leaves a reader from `xmin` without some of its records.
pub const fn trimmed(trim: u32, xmin: u32) -> bool {
    normal(trim) && xid_precedes(xmin, trim)
}

/// The server's side of a reader.
pub trait Reader: Pages + Xids<Error = <Self as Pages>::Error> {}

impl<T: Pages + Xids<Error = <T as Pages>::Error>> Reader for T {}

/// What the slot pages say together (`SiftJrnlSummaryCache`), for the shared cache.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Cache {
    pub max_xid: u32,
    pub max_trim: u32,
    pub attrs: u64,
}

/// [`Cache`] as the pages are scanned; inexact once one has no summary.
#[derive(Copy, Clone, Debug)]
pub struct Totals {
    pub cache: Cache,
    pub exact: bool,
}

impl Default for Totals {
    fn default() -> Self {
        Self { cache: Cache::default(), exact: true }
    }
}

impl Totals {
    fn add<B: AsRef<[u8]>>(&mut self, page: &Slot<B>) {
        self.cache.max_trim = later(self.cache.max_trim, page.trim());
        if page.nrec() == 0 {
            return;
        }
        let stats = page.summary();
        self.cache.attrs |= stats.attrs;
        if normal(stats.max_xid) {
            self.cache.max_xid = later(self.cache.max_xid, stats.max_xid);
        } else {
            self.exact = false;
        }
    }
}

/// Whether the page may hold a record of a transaction not before `xmin`.
fn reaches<B: AsRef<[u8]>>(page: &Slot<B>, xmin: u32) -> bool {
    let max = page.summary().max_xid;
    !normal(xmin) || !normal(max) || !xid_precedes(max, xmin)
}

/// The edits of one slot page, copied out so that the page is released first.
#[derive(Debug, Default, Eq, PartialEq)]
pub struct SlotEdits {
    pub edits: Vec<Edit>,
    pub trimmed: bool,
}

/// The records of `slot` a reader from `xmin` needs. With `counted`, a page
/// trimmed past `xmin` says so instead.
pub fn slot_edits<P: Pages>(
    pages: &mut P,
    slot: usize,
    lineage: u64,
    xmin: u32,
    counted: bool,
    totals: &mut Totals,
) -> Result<SlotEdits, P::Error> {
    pages.lock(slot, false)?;
    let page = Slot(pages.page());
    let mut out = SlotEdits::default();
    if page.lineage() == lineage {
        totals.cache.max_trim = later(totals.cache.max_trim, page.trim());
        if counted && normal(xmin) && trimmed(page.trim(), xmin) {
            out.trimmed = true;
        } else if page.nrec() > 0 {
            totals.add(&page);
            if reaches(&page, xmin) {
                out.edits = (0..page.nrec()).map(|i| page.edit(i)).collect();
            }
        }
    }
    pages.release();
    Ok(out)
}

/// Visits each record not before `xmin`, and with `counted` not aborted, until
/// `visit` returns false. `None`: trimmed past `xmin`.
pub fn walk<R: Reader>(
    host: &mut R,
    lineage: u64,
    xmin: u32,
    counted: bool,
    totals: &mut Totals,
    mut visit: impl FnMut(&Edit) -> bool,
) -> Result<Option<bool>, <R as Pages>::Error> {
    let mut memo = XidMemo::default();
    for s in 0..SLOTS {
        let slot = slot_edits(host, s, lineage, xmin, counted, totals)?;
        if slot.trimmed {
            return Ok(None);
        }
        for e in &slot.edits {
            let keep = !xid_precedes(e.xid, xmin) && !(counted && memo.aborted(host, e.xid)?);
            if keep && !visit(e) {
                return Ok(Some(false));
            }
        }
    }
    Ok(Some(true))
}

/// Whether a record from `from` on can add, move or drop a row of a key.
fn moves_rows(e: &Edit) -> bool {
    e.domain == DOM_UNKEYED
        || (e.domain == DOM_ENTITY && (e.operation == KJ_INSERT || e.flags & (FL_BEFORE | FL_AFTER) != 0))
}

/// Whether nothing committed or running since `from` touched a key.
pub fn unchanged<R: Reader>(
    host: &mut R,
    lineage: u64,
    from: u32,
    totals: &mut Totals,
) -> Result<bool, <R as Pages>::Error> {
    let done = walk(host, lineage, from, true, totals, |e| !moves_rows(e))?;
    Ok(done == Some(true))
}

/// Whether no page holds a change of `attrs` since `from`.
pub fn unaffected<P: Pages>(
    pages: &mut P,
    lineage: u64,
    from: u32,
    attrs: u64,
    totals: &mut Totals,
) -> Result<bool, P::Error> {
    for s in 0..SLOTS {
        pages.lock(s, false)?;
        let page = Slot(pages.page());
        let mut changed = false;
        if page.lineage() == lineage {
            totals.add(&page);
            let max = page.summary().max_xid;
            changed = trimmed(page.trim(), from)
                || (page.summary().attrs & attrs != 0 && (!normal(max) || !xid_precedes(max, from)));
        }
        pages.release();
        if changed {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Why [`changed_keys`] cannot list the keys.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum NoKeys {
    Trimmed,
    Overflow,
}

fn unique(keys: &mut Vec<i64>) {
    keys.sort_unstable();
    keys.dedup();
}

/// The distinct keys changed since `from`, ascending, at most `cap` of them.
/// An unkeyed insert overflows when `heap_rows` needs every row.
pub fn changed_keys<R: Reader>(
    host: &mut R,
    lineage: u64,
    from: u32,
    cap: u32,
    heap_rows: bool,
) -> Result<Result<Vec<i64>, NoKeys>, <R as Pages>::Error> {
    let mut keys = Vec::new();
    let mut unkeyed = false;
    let done = walk(host, lineage, from, true, &mut Totals::default(), |e| {
        if e.domain == DOM_UNKEYED {
            unkeyed |= heap_rows;
        } else if e.domain == DOM_ENTITY {
            let before = e.flags & FL_BEFORE != 0;
            if before {
                keys.push(e.before_key);
            }
            if e.flags & FL_AFTER != 0 && !(before && e.after_key == e.before_key) {
                keys.push(e.after_key);
            }
        }
        true
    })?;
    if done.is_none() {
        return Ok(Err(NoKeys::Trimmed));
    }
    unique(&mut keys);
    if keys.len() > cap as usize || unkeyed {
        return Ok(Err(NoKeys::Overflow));
    }
    Ok(Ok(keys))
}

/// The rows the records not before `xmin` say were inserted.
pub fn inserted_rows<R: Reader>(host: &mut R, lineage: u64, xmin: u32) -> Result<u64, <R as Pages>::Error> {
    let mut rows = 0u64;
    walk(host, lineage, xmin, true, &mut Totals::default(), |e| {
        if e.operation == KJ_INSERT && e.domain == DOM_UNKEYED {
            rows = rows.wrapping_add(e.after_key as u64);
        } else if e.operation == KJ_INSERT && e.domain == DOM_ENTITY {
            rows = rows.wrapping_add(1);
        }
        true
    })?;
    Ok(rows)
}

pub(super) fn visit_lineage_slots<P: Pages>(
    pages: &mut P,
    lineage: u64,
    mut f: impl FnMut(&Slot<&[u8]>) -> bool,
) -> Result<bool, P::Error> {
    for s in 0..SLOTS {
        pages.lock(s, false)?;
        let page = Slot(pages.page());
        let cont = if page.lineage() == lineage { f(&page) } else { true };
        pages.release();
        if !cont {
            return Ok(false);
        }
    }
    Ok(true)
}

/// `trim` raised to the trim of every slot page of this lineage.
pub fn max_trim<P: Pages>(pages: &mut P, lineage: u64, mut trim: u32) -> Result<u32, P::Error> {
    visit_lineage_slots(pages, lineage, |page| {
        trim = later(trim, page.trim());
        true
    })?;
    Ok(trim)
}

/// The records the pages of this lineage hold.
pub fn count_records<P: Pages>(pages: &mut P, lineage: u64) -> Result<u64, P::Error> {
    let mut records = 0;
    visit_lineage_slots(pages, lineage, |page| {
        records += page.nrec() as u64;
        true
    })?;
    Ok(records)
}

const _: () = assert!(core::mem::size_of::<Edit>() == 32);
