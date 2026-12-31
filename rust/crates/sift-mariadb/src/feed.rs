//! A drain makes one segment of rows of the queue. A load replaces all documents of an index by the rows of the table.
//!
//! Nothing is locked or visible until the end: then the segment has its file, the events go to the log, and the manifest takes
//! both over in one step. A row up to the number the index has drained is skipped, so a drain that is repeated applies nothing.
use std::sync::Arc;

use sift_host::SiftError;

use crate::bridge::Mapped;
use crate::build::Builder;
use crate::documents::{Change, Documents, Event, Key};
use crate::files;
use crate::index::{Feeding, Index, NewSegment};
use crate::manifest::{MAX_SEGMENTS, Segment, log_file};

const BUDGET: usize = 128 << 20;

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Kind {
    Drain {
        drained: i64,
        doc_base: i64,
    },
    /// The position in the queue that the rows of the table correspond to.
    Load {
        watermark: i64,
    },
}

#[derive(Debug)]
pub struct Feed {
    feeding: Feeding,
    kind: Kind,
    builder: Option<Builder>,
    events: Vec<Event>,
    last: i64,
}

impl Feed {
    pub fn drain(index: &Arc<Index>) -> Result<Self, SiftError> {
        let feeding = index.start_feeding()?;
        let state = index.read()?;
        let kind = Kind::Drain { drained: state.manifest.drained, doc_base: state.manifest.doc_base };
        Ok(Self { feeding, kind, builder: None, events: Vec::new(), last: state.manifest.drained })
    }

    pub fn load(index: &Arc<Index>, watermark: i64) -> Result<Self, SiftError> {
        let feeding = index.start_feeding()?;
        Ok(Self { feeding, kind: Kind::Load { watermark }, builder: None, events: Vec::new(), last: watermark })
    }

    pub const fn index(&self) -> &Arc<Index> {
        self.feeding.index()
    }

    /// A row of the table, for a load.
    pub fn row(&mut self, key: Key, text: Option<&[u8]>) -> Result<(), SiftError> {
        let Some(text) = text else {
            return Ok(());
        };
        let doc = self.events.len() as i64 + 1;
        self.add(Event { doc, key, change: Change::Insert }, text)
    }

    /// A row of the queue: `I` inserted or updated, `D` deleted, `B` a barrier: every row below it is committed.
    pub fn queued(&mut self, seq: i64, op: u8, key: Key, text: Option<&[u8]>) -> Result<(), SiftError> {
        let Kind::Drain { drained, doc_base } = self.kind else {
            return Err(SiftError::invariant("sift: a rebuild takes rows of the table"));
        };
        if seq <= drained {
            return Ok(());
        }
        if seq <= self.last {
            let last = self.last;
            return Err(SiftError::invalid(format!(
                "sift: queue rows must be fed in ascending seq ({seq} after {last})"
            )));
        }
        let doc = seq + doc_base;
        match (op, text) {
            (b'I', Some(text)) => self.add(Event { doc, key, change: Change::Insert }, text)?,
            // a row without text has no document: it only retires the one before
            (b'I' | b'D', _) => self.events.push(Event { doc, key, change: Change::Delete }),
            (b'B', _) => {}
            _ => {
                let op = char::from(op);
                return Err(SiftError::invalid(format!("sift: unknown queue operation '{op}'")));
            }
        }
        self.last = seq;
        Ok(())
    }

    fn add(&mut self, event: Event, text: &[u8]) -> Result<(), SiftError> {
        let builder = match &mut self.builder {
            Some(builder) => builder,
            none => none.insert(Builder::new(&self.feeding.index().recipe, BUDGET)?),
        };
        builder.add(event.doc, text)?;
        self.events.push(event);
        Ok(())
    }

    /// Publishes what was fed and returns how many rows changed something.
    pub fn finish(mut self) -> Result<i64, SiftError> {
        let index = Arc::clone(self.index());
        let rows = self.events.len() as i64;
        if self.events.is_empty() && matches!(self.kind, Kind::Drain { drained, .. } if self.last <= drained) {
            return Ok(0);
        }
        let written = match self.builder.take() {
            None => None,
            Some(builder) => {
                let mut new = index.new_segment()?;
                let entry = builder.write(new.generation, new.slot, &new.path())?;
                let segment = new.finish(entry)?;
                Some((new, segment))
            }
        };
        match self.kind {
            Kind::Drain { .. } => self.publish_drain(&index, written)?,
            Kind::Load { watermark } => self.publish_load(&index, written, watermark)?,
        }
        crate::registry::merge_soon(&index);
        Ok(rows)
    }

    fn publish_drain(&self, index: &Index, written: Option<(NewSegment<'_>, Arc<Mapped>)>) -> Result<(), SiftError> {
        let _publishing = index.publishing();
        let state = index.read()?;
        let mut manifest = state.manifest.clone();
        if let Some((_, segment)) = &written {
            if manifest.segments.len() >= MAX_SEGMENTS {
                return Err(SiftError::invalid(format!("sift: the index has {MAX_SEGMENTS} segments: merge it")));
            }
            manifest.segments.push(Segment { entry: *segment.entry(), slot: segment.slot() });
        }
        if !self.events.is_empty() {
            let log = index.path(&log_file(manifest.log));
            manifest.log_len = files::append_events(&log, manifest.log_len, &self.events)?;
        }
        manifest.drained = self.last;
        index.commit(&mut manifest)?;
        let mut prepared = state.documents.prepare(&self.events);
        drop(state);
        let mut state = index.write();
        state.manifest = manifest;
        state.documents.install(&self.events, &mut prepared);
        *index.live() = None;
        if let Some((new, segment)) = written {
            state.segments.push(segment);
            drop(state);
            new.published();
        }
        Ok(())
    }

    /// Replaces the segments, the log and the documents. A merge that runs would publish segments of the documents that go.
    fn publish_load(
        &self,
        index: &Index,
        written: Option<(NewSegment<'_>, Arc<Mapped>)>,
        watermark: i64,
    ) -> Result<(), SiftError> {
        let _merging = index.merging();
        let _publishing = index.publishing();
        let mut manifest = index.read()?.manifest.clone();
        let old = manifest.clone();
        manifest.doc_base = self.events.len() as i64;
        manifest.drained = watermark;
        manifest.log += 1;
        let segment = written.as_ref().map(|(_, segment)| Arc::clone(segment));
        manifest.segments =
            segment.iter().map(|segment| Segment { entry: *segment.entry(), slot: segment.slot() }).collect();
        manifest.log_len = index.write_log(manifest.log, self.events.iter().copied())?;
        let documents = Documents::replay(self.events.iter().copied().map(Ok))?;
        index.commit(&mut manifest)?;
        {
            let mut state = index.write();
            state.manifest = manifest;
            state.segments = segment.into_iter().collect();
            state.documents = documents;
            state.epoch += 1;
            *index.live() = None;
        }
        if let Some((new, _)) = written {
            new.published();
        }
        old.segments.iter().for_each(|segment| files::remove(&index.path(&segment.file())));
        files::remove(&index.path(&log_file(old.log)));
        Ok(())
    }
}
