//! `MANIFEST`: what an index consists of. Replacing this file is the moment a drain, a merge or a rebuild takes effect.
//!
//! Little endian: a header of 80 bytes, 112 bytes for each segment, the definition as text.
use sift_abi::bytes::{ByteReader, u32_at, u64_at};
use sift_abi::engine::CSiftSegEntry as SegmentEntry;
use sift_host::SiftError;

use crate::definition::Definition;

pub const FORMAT: u32 = 2;
pub const MAX_SEGMENTS: usize = 120;
/// Slots of the block numbers below those of the live segment.
pub const SLOTS: u32 = 254;
pub const MAX_DOCS_PER_PAGE: u32 = 256;
pub const PAGE_LAYOUT: u32 = 8192 << 8;
const MAGIC: &[u8; 8] = b"SIFTMDB2";
const HEADER: usize = 80;
const SEGMENT: usize = 112;
const MAX_DEFINITION: usize = 1024 * 1024;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Segment {
    pub entry: SegmentEntry,
    pub slot: u32,
}

impl Segment {
    pub fn file(&self) -> String {
        segment_file(self.entry.generation)
    }
}

pub fn segment_file(generation: u64) -> String {
    format!("seg-{generation}.sift")
}

pub fn log_file(number: u32) -> String {
    format!("events-{number}.log")
}

#[derive(Clone, Debug)]
pub struct Manifest {
    pub docs_per_page: u32,
    pub version: u64,
    pub next_generation: u64,
    /// Bytes of the event log that count.
    pub log_len: u64,
    /// Rows of the queue up to this one are in the segments.
    pub drained: i64,
    /// The row `seq` is the document `seq + doc_base`.
    pub doc_base: i64,
    pub log: u32,
    pub segments: Vec<Segment>,
}

/// The formats of the pages this build writes: the major version and the format of a segment.
const PAGES: (u32, u32) = (1, 1);
const NEWEST_MINOR: u32 = 11;

pub fn pages_version() -> String {
    format!("{}.{NEWEST_MINOR}", PAGES.0)
}

impl Manifest {
    pub const fn new(docs_per_page: u32) -> Self {
        Self {
            docs_per_page,
            version: 0,
            next_generation: 1,
            log_len: 0,
            drained: 0,
            doc_base: 0,
            log: 0,
            segments: Vec::new(),
        }
    }

    pub fn encode(&self, definition: &Definition) -> Vec<u8> {
        let text = definition.text().as_bytes();
        let mut out = Vec::with_capacity(HEADER + self.segments.len() * SEGMENT + text.len());
        out.extend_from_slice(MAGIC);
        for word in [FORMAT, PAGES.0 << 16 | PAGES.1, PAGE_LAYOUT, self.docs_per_page] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        for wide in [self.version, self.next_generation, self.log_len, self.drained as u64, self.doc_base as u64] {
            out.extend_from_slice(&wide.to_le_bytes());
        }
        for word in [self.segments.len() as u32, self.log, text.len() as u32, 0] {
            out.extend_from_slice(&word.to_le_bytes());
        }
        self.segments.iter().for_each(|segment| out.extend_from_slice(&encode_segment(segment)));
        out.extend_from_slice(text);
        out
    }

    /// `name` is the index, `path` the file, both for the messages.
    pub fn decode(name: &str, path: &str, bytes: &[u8]) -> Result<(Self, Definition), SiftError> {
        let corrupted = || SiftError::corrupt_index(format!("sift: manifest {path} is corrupted"));
        let (header, rest) = bytes.split_at_checked(HEADER).ok_or_else(corrupted)?;
        check_versions(name, header).ok_or_else(corrupted)??;
        let [count, log, text_len] = [64, 68, 72].map(|at| u32_at(header, at));
        let docs_per_page = u32_at(header, 20);
        let (count, text_len) = (count as usize, text_len as usize);
        if count > MAX_SEGMENTS || text_len > MAX_DEFINITION || !(1..=MAX_DOCS_PER_PAGE).contains(&docs_per_page) {
            return Err(corrupted());
        }
        let (stored, text) = rest.split_at_checked(count * SEGMENT).ok_or_else(corrupted)?;
        let segments: Vec<_> =
            stored.chunks_exact(SEGMENT).map(decode_segment).collect::<Option<_>>().ok_or_else(corrupted)?;
        let mut slots: Vec<_> = segments.iter().map(|segment| segment.slot).collect();
        slots.sort_unstable();
        if slots.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(corrupted());
        }
        let text = text.get(..text_len).and_then(|text| core::str::from_utf8(text).ok()).ok_or_else(corrupted)?;
        let definition = Definition::parse(name, text.to_owned()).map_err(|why| {
            SiftError::invalid(format!(
                "sift: index \"{name}\" has a definition this build refuses ({why}): rebuild it with sift_rebuild"
            ))
        })?;
        let manifest = Self {
            docs_per_page,
            version: u64_at(header, 24),
            next_generation: u64_at(header, 32),
            log_len: u64_at(header, 40),
            drained: u64_at(header, 48).cast_signed(),
            doc_base: u64_at(header, 56).cast_signed(),
            log,
            segments,
        };
        Ok((manifest, definition))
    }
}

/// `None` when the file is no manifest at all.
fn check_versions(name: &str, header: &[u8]) -> Option<Result<(), SiftError>> {
    if !header.starts_with(&MAGIC[..7]) {
        return None;
    }
    let refused = |what: String| {
        Some(Err(SiftError::invalid(format!("sift: index \"{name}\" {what}: rebuild it with sift_rebuild"))))
    };
    if header[7] != MAGIC[7] || u32_at(header, 8) != FORMAT {
        return refused(format!(
            "was built by an incompatible version of sift for MariaDB (manifest format {}, this build reads {FORMAT})",
            char::from(header[7])
        ));
    }
    let (major, minor) = (u32_at(header, 12) >> 16, u32_at(header, 12) & 0xFFFF);
    if major != PAGES.0 || minor > NEWEST_MINOR {
        return refused(format!("has page format {major}.{minor}, this build reads up to {}", pages_version()));
    }
    let layout = u32_at(header, 16);
    if layout != PAGE_LAYOUT {
        return refused(format!("has page layout {layout}, this build uses {PAGE_LAYOUT}"));
    }
    Some(Ok(()))
}

fn encode_segment(segment: &Segment) -> Vec<u8> {
    let e = &segment.entry;
    let mut bytes = Vec::with_capacity(SEGMENT);
    bytes.extend_from_slice(&e.generation.to_le_bytes());
    bytes.extend_from_slice(&[e.kind, e.format]);
    bytes.extend_from_slice(&e.flags.to_le_bytes());
    for word in [e.header_blk, e.sb_lo, e.sb_hi, e.reserved, e.pad] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    for wide in [e.ndocs, e.sum_dl, e.bytes, u64::from(segment.slot)] {
        bytes.extend_from_slice(&wide.to_le_bytes());
    }
    bytes.extend_from_slice(segment.file().as_bytes());
    bytes.resize(SEGMENT, 0);
    bytes
}

/// `None` unless the slot is one of an index and the file is the one the generation names.
fn decode_segment(bytes: &[u8]) -> Option<Segment> {
    let mut from = ByteReader::new(bytes);
    let entry = SegmentEntry {
        generation: from.read()?,
        kind: from.read()?,
        format: from.read()?,
        flags: from.read()?,
        header_blk: from.read()?,
        sb_lo: from.read()?,
        sb_hi: from.read()?,
        reserved: from.read()?,
        pad: from.read()?,
        ndocs: from.read()?,
        sum_dl: from.read()?,
        bytes: from.read()?,
    };
    let slot = from.read()?;
    let _padding: u32 = from.read()?;
    let file = from.rest().split(|&b| b == 0).next()?;
    (slot < SLOTS && file == segment_file(entry.generation).as_bytes()).then_some(Segment { entry, slot })
}
