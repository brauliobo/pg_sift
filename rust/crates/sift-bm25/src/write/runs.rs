use core::cmp::Reverse;
use std::collections::BinaryHeap;

use sift_abi::engine::CSiftSegEntry;
use sift_abi::pg::BLCKSZ;
use sift_abi::varint::unzigzag;
use sift_host::SiftError;
use sift_host::pg_consts_shared::MAX_MERGE_FANIN;
use sift_page::{ByteSource, PageSink};

use super::input::Input;
use super::output::{BATCH, Output, RUN_BUFFER, RunOutput, SegmentOutput};
use super::segment::{RECORD_PIECE, SegmentSpec, SegmentWriter};
use super::workspace::{Spool, Workspace, read_all};
use crate::SIFT_MAX_FIELDS;
use crate::abi_consts::SIFT_ATTR_MAXCOLS;
use crate::runs::plan_shrink_runs;
use crate::segment::attributes::AttributeLayout;
use crate::segment::batch::{AttributeBatch, DocBatch};

/// What a run holds. Plain data, for a process that opens the bytes by name.
#[derive(Copy, Clone, Debug, Default)]
pub struct RunInfo {
    pub docs: u64,
    pub fields: usize,
    /// The stored columns whose values the documents bring along.
    pub attributes: AttributeLayout,
}

/// Documents and their terms, sorted, on their way into a segment.
#[derive(Debug)]
pub struct Run<S> {
    pub info: RunInfo,
    pub bytes: S,
}

/// Writes the documents of all runs as one segment. No document may be in two runs.
pub fn merge_runs<K: PageSink, W: Workspace>(
    runs: Vec<Run<W::Spool>>,
    sink: K,
    spec: SegmentSpec,
    work: &W,
) -> Result<(CSiftSegEntry, K), SiftError> {
    let fan_in = fan_in(&runs, work);
    let runs = shrink_runs(runs, fan_in, work)?;
    let mut writer = SegmentWriter::new(sink, spec, work)?;
    merge(&runs, &mut SegmentOutput::new(&mut writer, work.budget()), work)?;
    writer.finish()
}

/// Merges runs until at most `target` are left, the ones with the fewest documents first.
pub fn shrink_runs<W: Workspace>(
    runs: Vec<Run<W::Spool>>,
    target: usize,
    work: &W,
) -> Result<Vec<Run<W::Spool>>, SiftError> {
    if runs.len() <= target {
        return Ok(runs);
    }
    let docs: Vec<u64> = runs.iter().map(|run| run.info.docs).collect();
    let (steps, order) = plan_shrink_runs(&docs, target, fan_in(&runs, work));
    let mut runs: Vec<_> = runs.into_iter().map(Some).collect();
    for step in steps {
        let inputs: Vec<_> = step.inputs.iter().filter_map(|&input| runs[input].take()).collect();
        runs[step.dst] = Some(merge_to_run(&inputs, work)?);
    }
    Ok(order.into_iter().filter_map(|run| runs[run].take()).collect())
}

fn merge_to_run<W: Workspace>(runs: &[Run<W::Spool>], work: &W) -> Result<Run<W::Spool>, SiftError> {
    let docs = runs.iter().map(|run| run.info.docs).sum();
    let info = RunInfo { docs, ..runs.first().map(|run| run.info).unwrap_or_default() };
    let mut output = RunOutput::new(work.run()?, info, work.budget());
    merge(runs, &mut output, work)?;
    Ok(Run { info, bytes: output.finish()? })
}

/// How many runs can be read at once in half of the budget.
fn fan_in<W: Workspace>(runs: &[Run<W::Spool>], work: &W) -> usize {
    let reader = size_of::<RunReader<Input<&[u8]>>>()
        + BLCKSZ
        + runs.iter().map(|run| run.bytes.reader_memory()).max().unwrap_or(0);
    (work.budget() / 2 / reader).clamp(2, MAX_MERGE_FANIN)
}

fn merge<O: Output, W: Workspace>(runs: &[Run<W::Spool>], output: &mut O, work: &W) -> Result<(), SiftError> {
    let buffer = (work.budget() / 2 / runs.len().max(1)).clamp(BLCKSZ, RUN_BUFFER);
    let inputs = runs.iter().map(|run| Ok(Run { info: run.info, bytes: Input::new(read_all(&run.bytes)?, buffer) }));
    merge_inputs(inputs.collect::<Result<Vec<_>, SiftError>>()?, output, work)
}

/// Sequential bytes of a sorted build run, positioned at its first document.
pub trait RunInput {
    fn byte(&mut self) -> Result<u8, SiftError>;
    fn number(&mut self) -> Result<u64, SiftError>;
    fn nulls(&mut self) -> Result<u8, SiftError> {
        self.number().map(|bits| bits as u8)
    }
    fn term_positions(&mut self) -> Result<bool, SiftError> {
        self.number().map(|flag| flag != 0)
    }
    fn merged_term(_count: u32, _df: u64) -> Result<(), SiftError> {
        Ok(())
    }
    fn exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        for byte in dst {
            *byte = self.byte()?;
        }
        Ok(())
    }
}

impl<R: ByteSource> RunInput for Input<R> {
    fn byte(&mut self) -> Result<u8, SiftError> {
        self.byte()
    }
    fn number(&mut self) -> Result<u64, SiftError> {
        self.number()
    }
    fn nulls(&mut self) -> Result<u8, SiftError> {
        self.byte()
    }
    fn exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        self.exact(dst)
    }
}

/// The build has already selected and opened a group that fits its merge budget.
pub fn write_sorted_runs<R: RunInput, K: PageSink, W: Workspace>(
    runs: Vec<Run<R>>,
    sink: K,
    spec: SegmentSpec,
    work: &W,
) -> Result<(CSiftSegEntry, K), SiftError> {
    let mut writer = SegmentWriter::new(sink, spec, work)?;
    merge_inputs(runs, &mut SegmentOutput::new(&mut writer, work.budget()), work)?;
    writer.finish()
}

fn merge_inputs<O: Output, W: Workspace, R: RunInput>(
    runs: Vec<Run<R>>,
    output: &mut O,
    work: &W,
) -> Result<(), SiftError> {
    let RunInfo { fields, attributes, .. } = runs.first().map(|run| run.info).unwrap_or_default();
    if fields > SIFT_MAX_FIELDS || runs.iter().any(|run| run.info.fields != fields || run.info.attributes != attributes)
    {
        return Err(SiftError::invariant("sift: a run has other fields than the one it is merged with"));
    }
    let mut readers: Vec<_> = runs.into_iter().map(RunReader::new).collect();
    merge_docs(&mut readers, fields, attributes.columns(), output, work)?;
    merge_terms(&mut readers, output, work)
}

fn merge_docs<R: RunInput, O: Output, W: Workspace>(
    readers: &mut [RunReader<R>],
    fields: usize,
    columns: usize,
    output: &mut O,
    work: &W,
) -> Result<(), SiftError> {
    let mut heads = BinaryHeap::with_capacity(readers.len());
    for (i, reader) in readers.iter_mut().enumerate() {
        heads.extend(reader.next_doc()?.map(|key| Reverse((key, i))));
    }
    let mut keys = Vec::with_capacity(BATCH);
    let mut lengths = Vec::with_capacity(BATCH);
    let mut field_lengths = Vec::with_capacity(BATCH * fields);
    let mut values = Vec::with_capacity(BATCH * columns);
    let mut nulls = Vec::with_capacity(BATCH);
    while let Some(Reverse((key, i))) = heads.pop() {
        keys.push(key);
        lengths.push(readers[i].length);
        field_lengths.extend_from_slice(&readers[i].field_lengths[..fields]);
        values.extend_from_slice(&readers[i].values[..columns]);
        nulls.push(readers[i].nulls);
        heads.extend(readers[i].next_doc()?.map(|key| Reverse((key, i))));
        if keys.len() == BATCH || heads.is_empty() {
            output.docs(&DocBatch {
                keys: &keys,
                lengths: &lengths,
                field_lengths: &field_lengths,
                attributes: (columns > 0).then_some(AttributeBatch { values: &values, nulls: &nulls }),
            })?;
            keys.clear();
            lengths.clear();
            field_lengths.clear();
            values.clear();
            nulls.clear();
            work.check()?;
        }
    }
    Ok(())
}

fn merge_terms<R: RunInput, O: Output, W: Workspace>(
    readers: &mut [RunReader<R>],
    output: &mut O,
    work: &W,
) -> Result<(), SiftError> {
    let mut heads = BinaryHeap::with_capacity(readers.len());
    for (i, reader) in readers.iter_mut().enumerate() {
        heads.extend(reader.next_term(Vec::new())?.map(|term| Reverse((term, i))));
    }
    let mut holders = Vec::with_capacity(readers.len());
    let mut count = 0u32;
    while let Some(Reverse((term, i))) = heads.pop() {
        holders.push((term, i));
        while heads.peek().is_some_and(|Reverse((term, _))| *term == holders[0].0) {
            holders.extend(heads.pop().map(|Reverse(holder)| holder));
        }
        let df = holders.iter().map(|&(_, i)| readers[i].postings).sum();
        let positions = holders.iter().all(|&(_, i)| readers[i].positions);
        output.begin_term(&holders[0].0, df, positions)?;
        merge_postings(readers, holders.iter().map(|&(_, i)| i), positions, output, work)?;
        output.end_term()?;
        count = count.wrapping_add(1);
        R::merged_term(count, df)?;
        for (term, i) in holders.drain(..) {
            heads.extend(readers[i].next_term(term)?.map(|term| Reverse((term, i))));
        }
    }
    Ok(())
}

fn merge_postings<R: RunInput, O: Output, W: Workspace>(
    readers: &mut [RunReader<R>],
    holders: impl Iterator<Item = usize>,
    positions: bool,
    output: &mut O,
    work: &W,
) -> Result<(), SiftError> {
    let mut heads = BinaryHeap::new();
    for i in holders {
        heads.extend(readers[i].next_posting()?.map(|key| Reverse((key, i))));
    }
    let mut piece = [0; RECORD_PIECE];
    while let Some(Reverse((mut key, i))) = heads.pop() {
        let limit = heads.peek().map_or(u64::MAX, |&Reverse((key, _))| key);
        let reader = &mut readers[i];
        loop {
            put_posting(reader, key, positions, &mut piece, output)?;
            match reader.next_posting()? {
                None => break,
                Some(next) if next >= limit => {
                    heads.push(Reverse((next, i)));
                    break;
                }
                Some(next) => key = next,
            }
        }
        work.check()?;
    }
    Ok(())
}

fn put_posting<R: RunInput, O: Output>(
    reader: &mut RunReader<R>,
    key: u64,
    positions: bool,
    piece: &mut [u8; RECORD_PIECE],
    output: &mut O,
) -> Result<(), SiftError> {
    let (tf, length) = (reader.tf, reader.length);
    if !positions {
        return output.posting(key, tf, length, &[]);
    }
    let len = reader.read_record(piece)?;
    if reader.record == Record::End {
        return output.posting(key, tf, length, &piece[..len]);
    }
    let mut first = Some(&piece[..len]);
    output.long_posting(key, tf, length, &mut |dst| match first.take() {
        Some(first) => {
            dst[..first.len()].copy_from_slice(first);
            Ok(first.len())
        }
        None => reader.read_record(dst),
    })
}

/// What comes next in the stored positions of a posting.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
enum Record {
    First,
    Count,
    Gaps(u64),
    End,
}

/// Reads a run in order. `length` is the one of the current document, or of the current posting.
struct RunReader<R> {
    input: R,
    docs: u64,
    doc: u64,
    length: u16,
    field_lengths: [u16; SIFT_MAX_FIELDS],
    fields: usize,
    attributes: AttributeLayout,
    values: [i64; SIFT_ATTR_MAXCOLS],
    nulls: u8,
    positions: bool,
    postings: u64,
    key: u64,
    tf: u8,
    record: Record,
}

impl<R: RunInput> RunReader<R> {
    fn new(run: Run<R>) -> Self {
        Self {
            input: run.bytes,
            docs: run.info.docs,
            doc: 0,
            length: 0,
            field_lengths: [0; SIFT_MAX_FIELDS],
            fields: run.info.fields,
            attributes: run.info.attributes,
            values: [0; SIFT_ATTR_MAXCOLS],
            nulls: 0,
            positions: false,
            postings: 0,
            key: 0,
            tf: 0,
            record: Record::End,
        }
    }

    fn next_doc(&mut self) -> Result<Option<u64>, SiftError> {
        if self.docs == 0 {
            return Ok(None);
        }
        self.docs -= 1;
        self.doc += self.input.number()?;
        self.length = self.input.number()? as u16;
        for length in &mut self.field_lengths[..self.fields] {
            *length = self.input.number()? as u16;
        }
        if !self.attributes.is_empty() {
            self.nulls = self.input.nulls()?;
            self.values = [0; SIFT_ATTR_MAXCOLS];
            for column in self.attributes.with_value(self.nulls) {
                self.values[column] = unzigzag(self.input.number()?);
            }
        }
        Ok(Some(self.doc))
    }

    /// Reads the next term into `term`.
    fn next_term(&mut self, mut term: Vec<u8>) -> Result<Option<Vec<u8>>, SiftError> {
        let len = self.input.number()?;
        if len == 0 {
            return Ok(None);
        }
        if len > crate::SIFT_MAX_TERM_BYTES as u64 {
            return Err(SiftError::invariant("sift: corrupt build run term length"));
        }
        term.resize(len as usize, 0);
        self.input.exact(&mut term)?;
        self.postings = self.input.number()?;
        self.positions = self.input.term_positions()?;
        self.key = 0;
        Ok(Some(term))
    }

    fn next_posting(&mut self) -> Result<Option<u64>, SiftError> {
        while self.record != Record::End {
            self.read_record(&mut [0; 256])?;
        }
        if self.postings == 0 {
            return Ok(None);
        }
        self.postings -= 1;
        let head = self.input.number()?;
        self.key += head >> 1;
        self.tf = if head & 1 == 0 { 1 } else { self.input.byte()? };
        self.length = self.input.number()? as u16;
        self.record = if self.positions { Record::First } else { Record::End };
        Ok(Some(self.key))
    }

    /// Copies what fits of the positions of the posting. Returns 0 after their end.
    fn read_record(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        let mut len = 0;
        while self.record != Record::End && dst.len() - len >= 10 {
            let (mut value, mut shift) = (0, 0);
            loop {
                let byte = self.input.byte()?;
                dst[len] = byte;
                len += 1;
                value |= u64::from(byte & 0x7f) << shift;
                if byte & 0x80 == 0 {
                    break;
                }
                shift += 7;
                if shift >= 35 {
                    return Err(SiftError::invariant("sift: a position in a run does not end"));
                }
            }
            self.record = match self.record {
                Record::First if value & 1 != 0 => Record::Count,
                Record::Count => Record::Gaps(value + 1),
                Record::Gaps(left) if left > 1 => Record::Gaps(left - 1),
                _ => Record::End,
            };
        }
        Ok(len)
    }
}
