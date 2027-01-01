use sift_abi::pg::BLCKSZ;
use sift_abi::varint::{put_varint, zigzag};
use sift_host::SiftError;
use sift_page::{ByteSink, PageSink};

use super::postings::ReadRecord;
use super::runs::RunInfo;
use super::segment::RECORD_PIECE;
use super::segment::SegmentWriter;
use super::workspace::Workspace;
use crate::runs::{encode_dump_docs, encode_dump_postings, encode_dump_term};
use crate::segment::batch::{DocBatch, Positions, PostingBatch};

/// Documents or postings that are passed on at once.
pub(super) const BATCH: usize = 1024;
/// The most a run is read or written at once.
pub(super) const RUN_BUFFER: usize = 64 * 1024;

/// What takes sorted documents and terms: a segment or a run.
pub(super) trait Output {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError>;
    fn begin_term(&mut self, term: &[u8], df: u64, positions: bool) -> Result<(), SiftError>;
    fn posting(&mut self, key: u64, tf: u8, length: u16, record: &[u8]) -> Result<(), SiftError>;
    fn long_posting(&mut self, key: u64, tf: u8, length: u16, read: ReadRecord<'_>) -> Result<(), SiftError>;
    fn end_term(&mut self) -> Result<(), SiftError>;
}

/// Collects postings, so that the segment gets many at once.
pub(super) struct SegmentOutput<'a, 'w, K: PageSink, W: Workspace> {
    writer: &'a mut SegmentWriter<'w, K, W>,
    keys: Vec<u64>,
    tf: Vec<u8>,
    lengths: Vec<u16>,
    records: Vec<u8>,
    record_lengths: Vec<u32>,
    positions: bool,
    record_limit: usize,
}

impl<'a, 'w, K: PageSink, W: Workspace> SegmentOutput<'a, 'w, K, W> {
    pub(super) fn new(writer: &'a mut SegmentWriter<'w, K, W>, budget: usize) -> Self {
        Self {
            writer,
            keys: Vec::with_capacity(BATCH),
            tf: Vec::with_capacity(BATCH),
            lengths: Vec::with_capacity(BATCH),
            records: Vec::new(),
            record_lengths: Vec::with_capacity(BATCH),
            positions: false,
            record_limit: (budget / 8).clamp(BLCKSZ, 32 * BLCKSZ),
        }
    }

    fn flush(&mut self) -> Result<(), SiftError> {
        let positions = Positions { records: &self.records, lengths: &self.record_lengths };
        self.writer.add_postings(&PostingBatch {
            keys: &self.keys,
            tf: &self.tf,
            lengths: &self.lengths,
            positions: self.positions.then_some(positions),
        })?;
        self.keys.clear();
        self.tf.clear();
        self.lengths.clear();
        self.records.clear();
        self.record_lengths.clear();
        Ok(())
    }
}

impl<K: PageSink, W: Workspace> Output for SegmentOutput<'_, '_, K, W> {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        self.writer.add_docs(docs)
    }

    fn begin_term(&mut self, term: &[u8], df: u64, positions: bool) -> Result<(), SiftError> {
        self.positions = positions;
        self.writer.begin_term(term, df)
    }

    fn posting(&mut self, key: u64, tf: u8, length: u16, record: &[u8]) -> Result<(), SiftError> {
        if self.keys.len() == BATCH || self.records.len() + record.len() > self.record_limit {
            self.flush()?;
        }
        self.keys.push(key);
        self.tf.push(tf);
        self.lengths.push(length);
        self.records.extend_from_slice(record);
        self.record_lengths.push(record.len() as u32);
        Ok(())
    }

    fn long_posting(&mut self, key: u64, tf: u8, length: u16, read: ReadRecord<'_>) -> Result<(), SiftError> {
        self.flush()?;
        self.writer.add_long_posting(key, tf, length, read)
    }

    fn end_term(&mut self) -> Result<(), SiftError> {
        self.flush()?;
        self.writer.end_term()
    }
}

/// Writes a run: each number as a difference to the one before, and an empty term at the end.
pub(super) struct RunOutput<S> {
    bytes: S,
    info: RunInfo,
    buf: Vec<u8>,
    limit: usize,
    last: u64,
}

impl<S: ByteSink> RunOutput<S> {
    pub(super) fn new(bytes: S, info: RunInfo, budget: usize) -> Self {
        Self { bytes, info, buf: Vec::new(), limit: (budget / 16).clamp(BLCKSZ, RUN_BUFFER), last: 0 }
    }

    pub(super) fn finish(mut self) -> Result<S, SiftError> {
        self.buf.push(0);
        self.bytes.write(&self.buf)?;
        Ok(self.bytes)
    }

    fn flush_full(&mut self) -> Result<(), SiftError> {
        if self.buf.len() >= self.limit {
            self.bytes.write(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
}

impl<S: ByteSink> RunOutput<S> {
    pub(super) fn postings(&mut self, batch: &PostingBatch<'_>) -> Result<(), SiftError> {
        let (records, lengths) = batch.positions.map_or((None, &[][..]), |p| (Some(p.records), p.lengths));
        encode_dump_postings(&mut self.last, batch.keys, batch.tf, batch.lengths, records, lengths, &mut self.buf);
        self.flush_full()
    }
}

impl<S: ByteSink> Output for RunOutput<S> {
    fn docs(&mut self, docs: &DocBatch<'_>) -> Result<(), SiftError> {
        let RunInfo { fields, attributes: layout, .. } = self.info;
        for (i, (key, length)) in docs.keys.chunks(1).zip(docs.lengths.chunks(1)).enumerate() {
            let field_lengths = &docs.field_lengths[i * fields..][..fields];
            encode_dump_docs(&mut self.last, key, length, field_lengths, fields, &mut self.buf);
            if let Some(attributes) = docs.attributes {
                let values = &attributes.values[i * layout.columns()..];
                self.buf.push(attributes.nulls[i]);
                layout.with_value(attributes.nulls[i]).for_each(|c| put_varint(&mut self.buf, zigzag(values[c])));
            }
        }
        self.flush_full()
    }

    fn begin_term(&mut self, term: &[u8], df: u64, positions: bool) -> Result<(), SiftError> {
        self.last = 0;
        encode_dump_term(term, df, positions, &mut self.buf);
        Ok(())
    }

    fn posting(&mut self, key: u64, tf: u8, length: u16, record: &[u8]) -> Result<(), SiftError> {
        encode_dump_postings(&mut self.last, &[key], &[tf], &[length], None, &[], &mut self.buf);
        self.buf.extend_from_slice(record);
        self.flush_full()
    }

    fn long_posting(&mut self, key: u64, tf: u8, length: u16, read: ReadRecord<'_>) -> Result<(), SiftError> {
        self.posting(key, tf, length, &[])?;
        let mut piece = vec![0; RECORD_PIECE];
        loop {
            let len = read(&mut piece)?;
            if len == 0 {
                return Ok(());
            }
            self.buf.extend_from_slice(&piece[..len]);
            self.flush_full()?;
        }
    }

    fn end_term(&mut self) -> Result<(), SiftError> {
        self.flush_full()
    }
}
