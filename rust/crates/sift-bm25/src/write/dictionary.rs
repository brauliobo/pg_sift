use sift_host::SiftError;
use sift_page::ByteSink;

use super::workspace::{Spool, Workspace, read_all};
use crate::dict::block::DecodedTermMeta;
use crate::dict::driver::{DictWriteHost, DictWriterState};
use crate::dict::fst::{FstBuilder, FstHeader, SIFT_FST_MAGIC, SIFT_FST_VERSION};
use crate::seg_abi_consts::{SIFT_SEGFMT_F21, SIFT_SEGFMT_PACKED, SIFT_SEGFMT_POSBLK};
use crate::segment::header::SegmentHeader;
use sift_abi::ffi::CSiftSectionRef;

const LARGEST: u64 = u32::MAX as u64;
const LARGEST_64: u64 = 256 << 30;
const BLOCK_MAX: u32 = u16::MAX as u32;
const TREE_CHUNK: usize = 4096;

/// The terms of a segment and where their postings are.
#[derive(Debug)]
pub(super) struct Dictionary<S> {
    state: DictWriterState,
    parts: Parts<S>,
}

#[derive(Debug)]
struct Parts<S> {
    blocks: S,
    index: S,
    tree: Option<Tree<S>>,
}

#[derive(Debug)]
struct Tree<S> {
    builder: FstBuilder,
    bytes: S,
}

impl<S: ByteSink> Tree<S> {
    fn flush(&mut self) -> Result<(), SiftError> {
        self.bytes.write(&self.builder.take_chunk())
    }
}

impl<S: ByteSink> DictWriteHost for Parts<S> {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.blocks.write(bytes)
    }

    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError> {
        self.index.write(bytes)
    }

    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError> {
        let Some(tree) = &mut self.tree else {
            return Ok(());
        };
        tree.builder.add(term, block_id)?;
        if tree.builder.buffered_len() >= TREE_CHUNK { tree.flush() } else { Ok(()) }
    }
}

impl<S: Spool> Dictionary<S> {
    /// The postings start at `start`.
    pub(super) fn new<W: Workspace<Spool = S>>(
        format: u8,
        start: u64,
        memory: usize,
        work: &W,
    ) -> Result<Self, SiftError> {
        let large = format >= SIFT_SEGFMT_F21;
        let tree = if large { Some(Tree { builder: FstBuilder::new(), bytes: work.spool(memory / 8)? }) } else { None };
        Ok(Self {
            state: DictWriterState::new(format >= SIFT_SEGFMT_PACKED, format >= SIFT_SEGFMT_POSBLK, large, start),
            parts: Parts { blocks: work.spool(memory / 4 * 3)?, index: work.spool(memory / 8)?, tree },
        })
    }

    pub(super) const fn terms(&self) -> u64 {
        self.state.nterms
    }

    pub(super) fn add(&mut self, term: &[u8], meta: &DecodedTermMeta, positions: &[u8]) -> Result<(), SiftError> {
        let largest = if self.state.fmt64 { LARGEST_64 } else { LARGEST };
        self.state.add(&mut self.parts, term, meta, positions, largest, BLOCK_MAX)
    }

    /// Returns how many terms have postings outside the dictionary.
    pub(super) fn finish<B: ByteSink>(mut self, sink: &mut B, header: &mut SegmentHeader) -> Result<u32, SiftError> {
        self.state.flush_block(&mut self.parts, BLOCK_MAX)?;
        header.nterms = self.state.nterms;
        header.dict = section(sink, &self.parts.blocks)?;
        header.dict_index = section(sink, &self.parts.index)?;
        header.dict_root_off = sink.tell();
        header.dict_root_len = self.state.root_count();
        self.state.root.iter().try_for_each(|prefix| sink.write(&prefix.to_le_bytes()))?;
        if let Some(mut tree) = self.parts.tree {
            let kept = tree.builder.estimated_bytes() <= self.state.dict_len;
            if kept {
                tree.builder.seal_with_hash::<fn(&[u8]) -> u64>(None);
                tree.flush()?;
            }
            let fst_bytes = if kept { tree.bytes.tell() } else { 0 };
            sink.write(&FstHeader { magic: SIFT_FST_MAGIC, version: SIFT_FST_VERSION, fst_bytes }.to_le_bytes())?;
            if kept {
                sink.append(&mut read_all(&tree.bytes)?)?;
            }
        }
        Ok(self.state.nslots)
    }
}

fn section<B: ByteSink, S: Spool>(sink: &mut B, from: &S) -> Result<CSiftSectionRef, SiftError> {
    let section = CSiftSectionRef { off: sink.tell(), len: from.tell() };
    sink.append(&mut read_all(from)?)?;
    Ok(section)
}
