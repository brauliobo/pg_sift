//! What a transaction changed in the bases of derived indexes, and the small catalog
//! lookups remembered while it asks them to refresh.

use std::collections::BTreeMap;
use std::ops::Bound;

#[derive(Copy, Clone, Debug)]
struct Rows {
    sub: u32,
    changes: i32,
    n: u64,
}

#[derive(Debug, Default)]
struct Request {
    changes: i32,
    journal: bool,
    rows: Vec<Rows>,
}

/// One base to be asked for a refresh at pre-commit.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftDerivedDemand {
    pub base: u32,
    pub changes: i32,
    pub dirty: u64,
    pub journal: bool,
}

/// Zero-row physical changes stay; row changes follow their subtransaction.
#[derive(Debug, Default)]
pub struct Demands {
    bases: BTreeMap<u32, Request>,
}

impl Demands {
    pub const fn new() -> Self {
        Self {
            bases: BTreeMap::new(),
        }
    }

    /// Returns true when the base was not known yet.
    pub fn note(&mut self, base: u32, change: i32, sub: u32, rows: u64, journal: bool) -> bool {
        let found = self.bases.contains_key(&base);
        let req = self.bases.entry(base).or_default();
        if journal {
            req.journal = true;
        } else if rows == 0 {
            req.changes |= change;
        }
        if rows > 0 {
            match req.rows.last_mut().filter(|r| r.sub == sub) {
                Some(last) => {
                    last.changes |= change;
                    last.n += rows;
                }
                None => req.rows.push(Rows {
                    sub,
                    changes: if journal { 0 } else { change },
                    n: rows,
                }),
            }
        }
        !found
    }

    /// An abort takes the rows of `sub` and its children back.
    pub fn abort_sub(&mut self, sub: u32) {
        for req in self.bases.values_mut() {
            req.rows.retain(|r| r.sub < sub);
        }
    }

    pub fn commit_sub(&mut self, sub: u32, parent: u32) {
        let rows = self.bases.values_mut().flat_map(|req| &mut req.rows);
        for r in rows.filter(|r| r.sub == sub) {
            r.sub = parent;
        }
    }

    /// The demand of the first base after `after`, in OID order.
    #[must_use]
    pub fn next_after(&self, after: u32) -> Option<SiftDerivedDemand> {
        let range = (Bound::Excluded(after), Bound::Unbounded);
        let (&base, req) = self.bases.range(range).next()?;
        let (changes, dirty) = req
            .rows
            .iter()
            .fold((req.changes, 0), |(c, n), r| (c | r.changes, n + r.n));
        Some(SiftDerivedDemand {
            base,
            changes,
            dirty,
            journal: req.journal,
        })
    }
}

/// A round-robin memo of `N` entries keyed by `K`.
#[derive(Debug)]
pub struct Ring<K, V, const N: usize> {
    slots: [Option<(K, V)>; N],
    next: usize,
}

impl<K: Copy + Eq, V: Copy, const N: usize> Default for Ring<K, V, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<K: Copy + Eq, V: Copy, const N: usize> Ring<K, V, N> {
    pub const fn new() -> Self {
        Self {
            slots: [const { None }; N],
            next: 0,
        }
    }

    pub fn find(&self, matches: impl Fn(&K) -> bool) -> Option<V> {
        let mut live = self.slots.iter().flatten();
        live.find(|(k, _)| matches(k)).map(|(_, v)| *v)
    }

    /// Replaces the entry `same` picks, else the oldest one.
    pub fn put(&mut self, key: K, value: V, same: impl Fn(&K) -> bool) {
        let held = |s: &Option<(K, V)>| s.as_ref().is_some_and(|(k, _)| same(k));
        let at = self.slots.iter().position(held).unwrap_or_else(|| {
            let at = self.next;
            self.next = (at + 1) % N;
            at
        });
        self.slots[at] = Some((key, value));
    }
}
