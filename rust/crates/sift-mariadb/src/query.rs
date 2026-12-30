//! Queries over the segments of an index and its live segment.
//!
//! A query holds the index shared from its first look to its last read. One that finds that a drain has published the rows it
//! read from the queue starts again. A top-k asks the table which of its keys still exist and ranks further for those that do not:
//! rows removed without a trigger (TRUNCATE, a cascade) do not shorten a LIMIT.
use std::cell::RefCell;
use std::sync::Arc;

use sift_host::SiftError;

use crate::bridge::{Mapped, Search};
use crate::documents::{DocId, Key, contains};
use crate::index::{Index, State};
use crate::live::{self, Live};
use crate::table::Table;

const TRIES: usize = 8;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Hit {
    pub key: Key,
    pub score: f32,
}

/// A query. `table` is `None` for an index that is fed by hand.
pub struct Query<'a> {
    pub index: &'a Index,
    pub text: &'a [u8],
    /// The keys that may be returned, ascending.
    pub filter: Option<&'a [Key]>,
    pub table: Option<&'a mut dyn Table>,
}

/// What a query looks at.
struct View<'a> {
    state: &'a State,
    live: Option<&'a Live>,
    /// Documents above this one are in the live segment.
    last_drained: DocId,
}

impl View<'_> {
    fn key(&self, doc: DocId) -> Result<Key, SiftError> {
        match self.live {
            Some(live) if doc > self.last_drained => live.key(doc),
            _ => self.state.documents.key(doc),
        }
    }

    fn segments(&self) -> Vec<Arc<Mapped>> {
        let live = self.live.into_iter().flat_map(Live::segments);
        self.state.segments.iter().chain(live).cloned().collect()
    }

    fn live_dead(&self) -> &[DocId] {
        self.live.map_or(&[], Live::dead)
    }

    /// The documents of the keys of a filter, ascending.
    fn documents_of(&self, keys: &[Key]) -> Vec<DocId> {
        let mut docs: Vec<_> = keys.iter().filter_map(|&key| self.state.documents.live_document(key)).collect();
        if let Some(live) = self.live {
            if keys.len() * 8 < live.len() {
                docs.extend(keys.iter().filter_map(|&key| live.live_document(key)));
            } else {
                let allowed =
                    live.documents().filter(|(key, doc)| contains(keys, *key) && !contains(live.dead(), *doc));
                docs.extend(allowed.map(|(_, doc)| doc));
            }
        }
        docs.sort_unstable();
        docs
    }
}

type Rows<'t> = Option<&'t mut dyn Table>;

/// The text of a document, for a phrase the index cannot decide.
fn text_of(view: &View<'_>, table: &mut Rows<'_>, doc: DocId) -> Result<Option<Vec<u8>>, SiftError> {
    if let Some(live) = view.live.filter(|_| doc > view.last_drained) {
        return live.text(doc).map(|text| Some(text.to_vec()));
    }
    let Some(table) = table else {
        return Err(SiftError::invalid(
            "sift: this phrase needs the text of the row, which a call without the table cannot read",
        ));
    };
    Ok(table.texts(&[view.state.documents.key(doc)?])?.pop().flatten())
}

impl Query<'_> {
    /// Runs `body` over a view that agrees with the queue. Both callbacks of a search use the table, one after the other.
    fn run<T>(
        self,
        body: impl Fn(&View<'_>, &mut Search<'_>, &RefCell<Rows<'_>>) -> Result<T, SiftError>,
    ) -> Result<T, SiftError> {
        let Self { index, text: query, filter, table } = self;
        let table = RefCell::new(table);
        for _ in 0..TRIES {
            let live = match &mut *table.borrow_mut() {
                Some(table) if index.fresh => live::current(index, &mut **table)?,
                _ => None,
            };
            let state = index.read()?;
            let (drained, epoch) = (state.manifest.drained, state.epoch);
            if live.as_ref().is_some_and(|live| !live.is_over(drained, epoch)) {
                continue;
            }
            let view = View { state: &state, live: live.as_deref(), last_drained: drained + state.manifest.doc_base };
            let only = filter.map(|keys| view.documents_of(keys));
            let mut search = Search {
                segments: &view.segments(),
                dead: [state.documents.dead(), view.live_dead()],
                only: only.as_deref(),
                query,
                text: &mut |doc| text_of(&view, &mut table.borrow_mut(), doc),
            };
            return body(&view, &mut search, &table);
        }
        Err(SiftError::invalid(format!("sift: index \"{}\" kept changing while the query ran", index.name)))
    }

    pub fn count(self) -> Result<i64, SiftError> {
        let engine = Arc::clone(&self.index.engine);
        self.run(|_, search, _| engine.count(search))
    }

    /// The keys of all matches, in the order of their documents.
    pub fn keys(self) -> Result<Vec<Key>, SiftError> {
        let engine = Arc::clone(&self.index.engine);
        self.run(|view, search, _| {
            let (mut keys, mut at) = (Vec::new(), 0);
            engine.matches(search, &mut |docs| {
                for &doc in docs {
                    keys.push(match view.live {
                        Some(live) if doc > view.last_drained => live.key(doc)?,
                        _ => view.state.documents.key_from(&mut at, doc)?,
                    });
                }
                Ok(())
            })?;
            Ok(keys)
        })
    }

    /// The best `k` matches whose rows exist, best first.
    pub fn best(self, k: usize) -> Result<Vec<Hit>, SiftError> {
        let (engine, recheck) = (Arc::clone(&self.index.engine), self.index.recheck);
        self.run(|view, search, table| {
            let mut hits = Vec::new();
            engine.best(search, k, &mut |docs, scores| {
                let keys = docs.iter().map(|&doc| view.key(doc)).collect::<Result<Vec<_>, _>>()?;
                let exist = match &mut *table.borrow_mut() {
                    Some(table) if recheck && !keys.is_empty() => table.exist(&keys)?,
                    _ => vec![true; keys.len()],
                };
                let before = hits.len();
                let found = keys.iter().zip(scores).zip(exist).filter(|(_, exists)| *exists);
                hits.extend(found.map(|((&key, &score), _)| Hit { key, score }));
                Ok(hits.len() - before)
            })?;
            Ok(hits)
        })
    }
}
