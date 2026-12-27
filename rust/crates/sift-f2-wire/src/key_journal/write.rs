//! Appending a transaction's records to the 16 slot pages and trimming them.

use super::held::{Held, already_changed};
use super::{Edit, FL_AFTER, FL_BEFORE, Pages, SLOTS, Slot, Summary, XidMemo, Xids};
use super::{advance, later, normal, precedes};
use crate::page::SIFT_PAGE_PAYLOAD;

/// The server's side of the journal writer.
pub trait Writer: Pages + Xids<Error = <Self as Pages>::Error> {
    /// The oldest xid a record may still be compared by.
    fn horizon(&mut self) -> Result<u32, <Self as Pages>::Error>;
    /// Ends one write into the locked page and releases it: logs `payload` as
    /// its new contents, or nothing when it is `None`. `compared` records were
    /// looked for on the page.
    fn wrote(
        &mut self,
        payload: Option<&[u8]>,
        compared: u32,
    ) -> Result<(), <Self as Pages>::Error>;
}

/// The header's say in what a slot page is written as, and the running counts.
#[derive(Debug)]
pub struct Append<'a> {
    pub lineage: u64,
    pub version: u16,
    /// The slots last seen full, one bit each.
    pub full_mask: &'a mut u16,
    /// The records written so far, kept current across a failing page.
    pub flushed: &'a mut i32,
    pub probes: u64,
}

enum Make {
    /// Append to the room there is.
    Room,
    /// First drop the aged and the aborted records.
    Compact(u32),
    /// Empty a full page, raising its trim past what it held.
    Evict,
}

/// Records of `page` that survive the horizon, with whether any aged out.
fn survivors<X: Xids>(
    page: &Slot<&[u8]>,
    horizon: u32,
    memo: &mut XidMemo,
    xids: &mut X,
) -> Result<(Vec<usize>, bool), X::Error> {
    let mut kept = Vec::with_capacity(page.nrec());
    let mut aged = false;
    for i in 0..page.nrec() {
        let xid = page.xid_at(i);
        if precedes(xid, horizon) {
            aged = true;
        } else if !memo.aborted(xids, xid)? {
            kept.push(i);
        }
    }
    Ok((kept, aged))
}

/// Appends what fits of `run` to the locked page and releases it; returns the
/// records taken and whether the page is full now.
fn write_into_slot<W: Writer>(
    host: &mut W,
    at: &Append<'_>,
    run: &[Held],
    make: Make,
    memo: &mut XidMemo,
) -> Result<(usize, bool), <W as Pages>::Error> {
    let mut image = [0u8; SIFT_PAGE_PAYLOAD];
    image.copy_from_slice(&host.page()[..SIFT_PAGE_PAYLOAD]);
    let mut page = Slot(&mut image[..]);
    let mut stats = Slot(host.page()).summary();
    if page.lineage() != at.lineage {
        page.reset(at.version, at.lineage);
    }
    let cap = page.cap();
    let compact = matches!(make, Make::Compact(_));
    if let Make::Compact(horizon) = make
        && page.nrec() >= cap
    {
        let (kept, aged) = survivors(&Slot(&*page.0), horizon, memo, host)?;
        for (to, &from) in kept.iter().enumerate() {
            page.copy(to, from);
        }
        if aged {
            page.set_trim(later(page.trim(), horizon));
        }
        page.set_nrec(kept.len());
    }
    if page.nrec() >= cap {
        if !matches!(make, Make::Evict) {
            host.wrote(None, 0)?;
            return Ok((0, true));
        }
        page.set_trim(later(page.trim(), advance(page.latest_xid())));
        page.set_nrec(0);
    }
    if page.nrec() == 0 {
        stats = Summary::default();
    } else if compact || stats.min_xid == 0 {
        stats.min_xid = 0;
        stats.max_xid = 0;
        for i in 0..page.nrec() {
            stats.add(page.xid_at(i), 0);
        }
    }
    let take = run.len().min(cap - page.nrec());
    let prior = page.nrec();
    let before = stats;
    for rec in &run[..take] {
        if !already_changed(&page, prior, &before, rec) {
            push(&mut page, cap, rec);
        }
        stats.add(rec.xid, rec.attrs);
    }
    let full = page.nrec() >= cap;
    let used = page.finish(stats, false);
    host.wrote(Some(&image[..used]), take as u32)?;
    Ok((take, full))
}

/// A legacy page says a changed key as one record for each of its two values.
fn push(page: &mut Slot<&mut [u8]>, cap: usize, rec: &Held) {
    if page.is_v2() {
        page.push_edit(&Edit {
            xid: rec.xid,
            flags: rec.edit_flags,
            operation: rec.operation,
            domain: rec.domain,
            spec: rec.spec,
            before_key: rec.key,
            after_key: rec.after_key,
        });
        return;
    }
    let (before, after) = (
        rec.edit_flags & FL_BEFORE != 0,
        rec.edit_flags & FL_AFTER != 0,
    );
    page.push_legacy(
        if before { rec.key } else { rec.after_key },
        rec.xid,
        rec.kind,
    );
    if before && after && rec.key != rec.after_key && page.nrec() < cap {
        page.push_legacy(rec.after_key, rec.xid, rec.kind);
    }
}

impl Append<'_> {
    fn hint(&mut self, slot: usize, full: bool) {
        if full {
            *self.full_mask |= 1 << slot;
        } else {
            *self.full_mask &= !(1 << slot);
        }
    }

    /// Writes into slot `s`, already locked; `cur` follows the slot with room.
    fn write<W: Writer>(
        &mut self,
        host: &mut W,
        s: usize,
        run: &[Held],
        make: Make,
        memo: &mut XidMemo,
        cur: &mut usize,
    ) -> Result<usize, <W as Pages>::Error> {
        let (take, full) = write_into_slot(host, self, run, make, memo)?;
        self.hint(s, full);
        if take > 0 {
            *cur = if full { (s + 1) % SLOTS } else { s };
        }
        Ok(take)
    }

    /// One round from `cur`: any slot with room, the known full ones last.
    /// Returns the records taken and the full slot with the oldest records.
    fn probe<W: Writer>(
        &mut self,
        host: &mut W,
        run: &[Held],
        cur: &mut usize,
    ) -> Result<(usize, Option<usize>), <W as Pages>::Error> {
        let start = *cur;
        let mut victim: Option<(usize, u32)> = None;
        let mut skipped = 0u16;
        for probe in 0..SLOTS * 2 {
            if probe == SLOTS && skipped == 0 {
                break;
            }
            let s = (start + probe) % SLOTS;
            let bit = 1u16 << s;
            if probe < SLOTS {
                if *self.full_mask & bit != 0 {
                    skipped |= bit;
                    continue;
                }
            } else if skipped & bit == 0 {
                continue;
            }
            host.lock(s, true)?;
            self.probes += 1;
            let page = Slot(host.page());
            if page.lineage() != self.lineage || page.nrec() < page.cap() {
                let mut memo = XidMemo::default();
                let take = self.write(host, s, run, Make::Room, &mut memo, cur)?;
                if take > 0 {
                    return Ok((take, None));
                }
                continue;
            }
            let last = page.newest_xid();
            self.hint(s, true);
            if victim.is_none_or(|(_, oldest)| precedes(last, oldest)) {
                victim = Some((s, last));
            }
            host.release();
        }
        Ok((0, victim.map(|(s, _)| s)))
    }

    /// Appends `run` from `start`, compacting full slots and at last evicting
    /// the oldest one.
    pub fn run<W: Writer>(
        &mut self,
        host: &mut W,
        start: usize,
        run: &[Held],
    ) -> Result<(), <W as Pages>::Error> {
        let mut cur = start % SLOTS;
        let mut done = 0;
        while done < run.len() {
            let rest = &run[done..];
            let (mut take, victim) = self.probe(host, rest, &mut cur)?;
            if take == 0 {
                let horizon = host.horizon()?;
                let mut memo = XidMemo::default();
                for probe in 0..SLOTS {
                    if take != 0 {
                        break;
                    }
                    let s = (cur + probe) % SLOTS;
                    host.lock(s, true)?;
                    take =
                        self.write(host, s, rest, Make::Compact(horizon), &mut memo, &mut cur)?;
                }
            }
            if take == 0 {
                let s = victim.unwrap_or(cur);
                host.lock(s, true)?;
                take = self.write(
                    host,
                    s,
                    rest,
                    Make::Evict,
                    &mut XidMemo::default(),
                    &mut cur,
                )?;
            }
            done += take;
            *self.flushed += take as i32;
        }
        Ok(())
    }
}

/// What trimming one slot found.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Trimmed {
    pub changed: bool,
    pub empty: bool,
}

/// The server's side of [`trim_slot`].
pub trait Trimmer: Pages + Xids<Error = <Self as Pages>::Error> {
    fn committed(&mut self, xid: u32) -> Result<bool, <Self as Pages>::Error>;
    /// Logs `payload` as the locked page's new contents and releases it.
    fn store(&mut self, payload: &[u8]) -> Result<(), <Self as Pages>::Error>;
}

/// Drops the aged and aborted records of `slot`.
pub fn trim_slot<T: Trimmer>(
    host: &mut T,
    slot: usize,
    lineage: u64,
    horizon: u32,
) -> Result<Trimmed, <T as Pages>::Error> {
    host.lock(slot, true)?;
    let mut image = [0u8; SIFT_PAGE_PAYLOAD];
    image.copy_from_slice(&host.page()[..SIFT_PAGE_PAYLOAD]);
    let mut page = Slot(&mut image[..]);
    let (nrec, stats) = (page.nrec(), Slot(host.page()).summary());
    let settled = page.version() & super::CLEAN != 0 && !precedes(stats.min_xid, horizon);
    if page.lineage() != lineage || nrec == 0 || settled {
        let empty = page.lineage() != lineage || nrec == 0;
        host.release();
        return Ok(Trimmed {
            changed: false,
            empty,
        });
    }
    let (kept, aged) = survivors(&Slot(&*page.0), horizon, &mut XidMemo::default(), host)?;
    let mut summary = Summary::default();
    let mut clean = true;
    for (to, &from) in kept.iter().enumerate() {
        let xid = page.xid_at(from);
        clean &= host.committed(xid)?;
        summary.add(xid, stats.attrs);
        page.copy(to, from);
    }
    let n = kept.len();
    if n > page.cap() || (n == nrec && !clean && normal(stats.min_xid)) {
        host.release();
        return Ok(Trimmed {
            changed: false,
            empty: nrec == 0,
        });
    }
    page.set_nrec(n);
    if aged {
        page.set_trim(later(page.trim(), horizon));
    }
    let used = page.finish(summary, clean);
    host.store(&image[..used])?;
    Ok(Trimmed {
        changed: n != nrec,
        empty: n == 0,
    })
}

/// The greatest trim of the slot pages when none of this lineage holds a record.
pub fn empty_trim<P: Pages>(
    pages: &mut P,
    lineage: u64,
    mut trim: u32,
) -> Result<Option<u32>, P::Error> {
    for s in 0..SLOTS {
        pages.lock(s, false)?;
        let page = Slot(pages.page());
        let held = page.lineage() == lineage && page.nrec() > 0;
        if page.lineage() == lineage {
            trim = later(trim, page.trim());
        }
        pages.release();
        if held {
            return Ok(None);
        }
    }
    Ok(Some(trim))
}
