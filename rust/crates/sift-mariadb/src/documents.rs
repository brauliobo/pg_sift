//! The documents of an index: the live one of each key, those that no longer count, the key of each.
//!
//! A row of the queue becomes a document with the number `seq + docbase`. Documents are never renumbered: an update leaves
//! the old one behind as dead until a merge drops it.
use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use sift_host::SiftError;

/// A document number; 0 is none.
pub type DocId = i64;
/// The integer key of a row: its primary key, or its number in the key table.
pub type Key = i64;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum Change {
    Insert,
    Delete,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct Event {
    pub doc: DocId,
    pub key: Key,
    pub change: Change,
}

/// Multiplies by the golden ratio: keys are often consecutive.
#[derive(Copy, Clone, Debug, Default)]
pub struct KeyHasher(u64);

impl Hasher for KeyHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        bytes.iter().for_each(|&b| self.write_u64(u64::from(b)));
    }

    fn write_u64(&mut self, word: u64) {
        let mixed = (self.0 ^ word).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        self.0 = mixed ^ (mixed >> 32);
    }

    fn write_i64(&mut self, word: i64) {
        self.write_u64(word.cast_unsigned());
    }
}

pub type KeyMap<V> = HashMap<Key, V, BuildHasherDefault<KeyHasher>>;

#[derive(Clone, Debug, Default)]
pub struct Documents {
    live: KeyMap<DocId>,
    dead: Vec<DocId>,
    ids: Vec<DocId>,
    keys: Vec<Key>,
}

/// The tables a drain needs, made while queries go on. After `install` it holds the old ones, to be freed without a lock.
#[derive(Debug)]
pub struct Prepared {
    dead: Vec<DocId>,
    live: Option<KeyMap<DocId>>,
    documents: Option<(Vec<DocId>, Vec<Key>)>,
}

pub fn contains(sorted: &[DocId], doc: DocId) -> bool {
    sorted.binary_search(&doc).is_ok()
}

/// The first position from `from` on whose value is not below `doc`, for searches that only move up.
pub fn gallop(sorted: &[DocId], from: usize, doc: DocId) -> usize {
    let rest = sorted.get(from..).unwrap_or_default();
    let mut step = 1;
    while rest.get(step - 1).is_some_and(|&found| found < doc) {
        step *= 2;
    }
    let (low, high) = (step / 2, step.min(rest.len()));
    from + low + rest[low..high].partition_point(|&found| found < doc)
}

/// Two ascending lists as one, without repeats.
pub fn union(a: &[DocId], b: &[DocId]) -> Vec<DocId> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut a, mut b) = (a.iter().copied().peekable(), b.iter().copied().peekable());
    while let Some(next) = match (a.peek(), b.peek()) {
        (Some(x), Some(y)) if y < x => b.next(),
        (Some(_), _) => a.next(),
        _ => b.next(),
    } {
        if out.last() != Some(&next) {
            out.push(next);
        }
    }
    out
}

impl Documents {
    pub fn replay(events: impl Iterator<Item = Result<Event, SiftError>>) -> Result<Self, SiftError> {
        let mut documents = Self::default();
        for event in events {
            let event = event?;
            documents.dead.extend(documents.live_document(event.key));
            documents.apply(event);
        }
        documents.dead.sort_unstable();
        if documents.ids.is_sorted_by(|a, b| a < b) {
            Ok(documents)
        } else {
            Err(SiftError::corrupt_index("sift: the documents of the event log do not ascend"))
        }
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn ids(&self) -> &[DocId] {
        &self.ids
    }

    pub fn keys(&self) -> &[Key] {
        &self.keys
    }

    /// Superseded and deleted documents that are still in segments, ascending.
    pub fn dead(&self) -> &[DocId] {
        &self.dead
    }

    pub fn live_document(&self, key: Key) -> Option<DocId> {
        self.live.get(&key).copied()
    }

    /// The key of a document of the segments. `from` is where the search begins and is moved to what it found.
    pub fn key_from(&self, from: &mut usize, doc: DocId) -> Result<Key, SiftError> {
        *from = gallop(&self.ids, *from, doc);
        match self.ids.get(*from) {
            Some(&found) if found == doc => Ok(self.keys[*from]),
            _ => Err(SiftError::corrupt_index(format!("sift: document {doc} has no row key in the event log"))),
        }
    }

    pub fn key(&self, doc: DocId) -> Result<Key, SiftError> {
        self.key_from(&mut self.ids.partition_point(|&id| id < doc), doc)
    }

    /// Needs no memory when the tables have the room.
    fn apply(&mut self, event: Event) {
        match event.change {
            Change::Insert => {
                self.live.insert(event.key, event.doc);
                self.ids.push(event.doc);
                self.keys.push(event.key);
            }
            Change::Delete => {
                self.live.remove(&event.key);
            }
        }
    }

    pub fn prepare(&self, events: &[Event]) -> Prepared {
        let mut latest = KeyMap::with_capacity_and_hasher(events.len(), BuildHasherDefault::default());
        let mut retired = Vec::new();
        for event in events {
            let now = (event.change == Change::Insert).then_some(event.doc);
            retired.extend(latest.insert(event.key, now).unwrap_or_else(|| self.live_document(event.key)));
        }
        retired.sort_unstable();
        let live = (self.live.capacity() - self.live.len() < events.len()).then(|| {
            let mut grown =
                KeyMap::with_capacity_and_hasher((self.live.len() + events.len()) * 2, BuildHasherDefault::default());
            grown.extend(&self.live);
            grown
        });
        let need = self.ids.len() + events.len();
        let documents = (need > self.ids.capacity().min(self.keys.capacity())).then(|| {
            let grown = |old: &[i64]| {
                let mut new = Vec::with_capacity(need + need / 2);
                new.extend_from_slice(old);
                new
            };
            (grown(&self.ids), grown(&self.keys))
        });
        Prepared { dead: union(&self.dead, &retired), live, documents }
    }

    /// Applies the events `prepared` was made for, in time proportional to them.
    pub fn install(&mut self, events: &[Event], prepared: &mut Prepared) {
        core::mem::swap(&mut self.dead, &mut prepared.dead);
        if let Some(live) = &mut prepared.live {
            core::mem::swap(&mut self.live, live);
        }
        if let Some((ids, keys)) = &mut prepared.documents {
            core::mem::swap(&mut self.ids, ids);
            core::mem::swap(&mut self.keys, keys);
        }
        events.iter().for_each(|&event| self.apply(event));
    }

    /// Ids, keys and dead documents once `dropped` (ascending) are gone from the segments.
    pub fn without(&self, dropped: &[DocId]) -> Remaining {
        let kept = self.ids.iter().zip(&self.keys).filter(|(id, _)| !contains(dropped, **id));
        let (ids, keys) = kept.map(|(&id, &key)| (id, key)).unzip();
        Remaining { ids, keys, dead: self.dead.iter().copied().filter(|&id| !contains(dropped, id)).collect() }
    }

    pub fn keep(&mut self, remaining: &mut Remaining) {
        core::mem::swap(&mut self.ids, &mut remaining.ids);
        core::mem::swap(&mut self.keys, &mut remaining.keys);
        core::mem::swap(&mut self.dead, &mut remaining.dead);
    }
}

/// What a merge leaves of the documents.
#[derive(Debug)]
pub struct Remaining {
    pub ids: Vec<DocId>,
    pub keys: Vec<Key>,
    dead: Vec<DocId>,
}

impl Remaining {
    /// The events that give these documents again: an insert for each, then one delete for each key without a live one.
    pub fn events<'a>(&'a self, documents: &'a Documents) -> impl Iterator<Item = Event> + 'a {
        let mut gone: Vec<Key> =
            self.keys.iter().copied().filter(|&key| documents.live_document(key).is_none()).collect();
        gone.sort_unstable();
        gone.dedup();
        let inserts = self.ids.iter().zip(&self.keys).map(|(&doc, &key)| Event { doc, key, change: Change::Insert });
        inserts.chain(gone.into_iter().map(|key| Event { doc: 0, key, change: Change::Delete }))
    }
}
