//! The records a transaction holds until it commits (`Held` of
//! `src/col/f2/journal_hold.h`): what it takes of them, and whether a page
//! already says one.

use core::cmp::Ordering;

use super::{ADD, CHG, DOM_UNKEYED, INS, KJ_INSERT, Slot, Summary, precedes};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct Held {
    pub index: u32,
    pub slot: u32,
    pub kind: u32,
    pub xid: u32,
    pub subid: u32,
    pub key: i64,
    pub after_key: i64,
    pub spec: u64,
    pub edit_flags: u16,
    pub operation: u8,
    pub domain: u8,
    pub tid: u64,
    pub attrs: u64,
}

const fn base(kind: u32) -> u32 {
    kind & 0xFF
}

/// Orders records of one transaction by what they say; `by_tid` puts the ended
/// version of an address ahead of what was inserted at it.
fn order(x: &Held, y: &Held, by_tid: bool) -> Ordering {
    let head = x.index.cmp(&y.index).then(x.xid.cmp(&y.xid));
    let head = if by_tid {
        head.then(x.tid.cmp(&y.tid))
            .then((base(x.kind) != CHG).cmp(&(base(y.kind) != CHG)))
            .then(base(x.kind).cmp(&base(y.kind)))
    } else {
        head
    };
    head.then(x.domain.cmp(&y.domain))
        .then(x.operation.cmp(&y.operation))
        .then(x.spec.cmp(&y.spec))
        .then(x.kind.cmp(&y.kind))
        .then(x.key.cmp(&y.key))
        .then(x.after_key.cmp(&y.after_key))
        .then(x.edit_flags.cmp(&y.edit_flags))
}

fn reinserted(v: &Held, ended: &Held) -> bool {
    (base(v.kind) == ADD || base(v.kind) == INS || v.operation == KJ_INSERT)
        && base(ended.kind) == CHG
        && v.tid != 0
        && (v.tid, v.index, v.xid) == (ended.tid, ended.index, ended.xid)
}

/// Whether two records say the same; unkeyed ones count rows and add up.
fn same(a: &Held, b: &Held) -> bool {
    (
        a.index,
        a.xid,
        a.kind,
        a.domain,
        a.operation,
        a.spec,
        a.edit_flags,
    ) == (
        b.index,
        b.xid,
        b.kind,
        b.domain,
        b.operation,
        b.spec,
        b.edit_flags,
    ) && (a.domain == DOM_UNKEYED || (a.key, a.after_key) == (b.key, b.after_key))
}

fn fold(v: &mut [Held], mut absorb: impl FnMut(&mut Held, &Held) -> bool) -> usize {
    let mut kept = 0;
    for i in 0..v.len() {
        let next = v[i];
        if kept == 0 || !absorb(&mut v[kept - 1], &next) {
            v[kept] = next;
            kept += 1;
        }
    }
    kept
}

/// Drops the insert that replaces a version the transaction ended and merges
/// repeated records in place; returns how many remain at the front.
pub fn resolve_changes(v: &mut [Held]) -> usize {
    sift_host::sort::sort_by(&mut v[..], &mut |a, b| order(a, b, true));
    let kept = fold(v, |prev, next| reinserted(next, prev));
    sift_host::sort::sort_by(&mut v[..kept], &mut |a, b| order(a, b, false));
    fold(&mut v[..kept], |prev, next| {
        if !same(next, prev) {
            return false;
        }
        prev.attrs |= next.attrs;
        if next.domain == DOM_UNKEYED {
            prev.key = prev.key.wrapping_add(next.key);
            prev.after_key = prev.after_key.wrapping_add(next.after_key);
        }
        true
    })
}

/// Whether one of the first `prior` records of the page already says `rec`.
pub(crate) fn already_changed<B: AsRef<[u8]>>(
    page: &Slot<B>,
    prior: usize,
    stats: &Summary,
    rec: &Held,
) -> bool {
    if prior == 0
        || rec.domain == DOM_UNKEYED
        || precedes(rec.xid, stats.min_xid)
        || precedes(stats.max_xid, rec.xid)
    {
        return false;
    }
    if page.is_v2() {
        return (0..prior).rev().map(|i| page.edit(i)).any(|e| {
            (
                e.xid,
                e.flags,
                e.operation,
                e.domain,
                e.spec,
                e.before_key,
                e.after_key,
            ) == (
                rec.xid,
                rec.edit_flags,
                rec.operation,
                rec.domain,
                rec.spec,
                rec.key,
                rec.after_key,
            )
        });
    }
    let b = page.0.as_ref();
    (0..prior).rev().map(|i| page.at(i)).any(|at| {
        (
            crate::le::i64_at(b, at),
            crate::le::u32_at(b, at + 8),
            crate::le::u32_at(b, at + 12),
        ) == (rec.key, rec.xid, rec.kind)
    })
}

const _: () = assert!(core::mem::size_of::<Held>() == 72);
