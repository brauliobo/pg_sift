//! Sorted string dictionary merging (`dict.c`) and Format 2.4 correlation-row
//! signed delete/update delta capture (`corr_row.{h,c}` + `TRMC` wire codec).

use core::ops::Index;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::collections::binary_heap::PeekMut;

// ---------------------------------------------------------------------------
// Dictionary Merge (`dict.c`)
// ---------------------------------------------------------------------------

/// Strings of a dictionary in ascending order, one after the other in one buffer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StringDict {
    off: Vec<u32>,
    bytes: Vec<u8>,
}

impl Default for StringDict {
    fn default() -> Self {
        Self { off: vec![0], bytes: Vec::new() }
    }
}

impl StringDict {
    /// `off` has the start of each string and the end of the last one; `None` when it does not lie in `bytes`.
    pub fn new(off: Vec<u32>, bytes: Vec<u8>) -> Option<Self> {
        let valid = off.is_sorted() && off.last().is_some_and(|&end| end as usize <= bytes.len());
        valid.then_some(Self { off, bytes })
    }

    pub fn len(&self) -> usize {
        self.off.len() - 1
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn get(&self, i: usize) -> Option<&[u8]> {
        (i < self.len()).then(|| &self[i])
    }

    /// Bytes of all strings together.
    pub fn nbytes(&self) -> usize {
        self.bytes.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &[u8]> {
        self.off.windows(2).map(|pair| &self.bytes[pair[0] as usize..pair[1] as usize])
    }

    fn push(&mut self, s: &[u8]) {
        self.bytes.extend_from_slice(s);
        self.off.push(self.bytes.len() as u32);
    }
}

impl Index<usize> for StringDict {
    type Output = [u8];

    fn index(&self, i: usize) -> &[u8] {
        &self.bytes[self.off[i] as usize..self.off[i + 1] as usize]
    }
}

/// New code of each code of one source part in one column.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeMap {
    pub codes: Vec<u32>,
    /// Every code stays as it is.
    pub identity: bool,
}

/// Code maps of every source part of a compaction, by part and column.
#[derive(Clone, Debug, Default)]
pub struct SourceCodeMaps {
    ncols: usize,
    maps: Vec<Option<CodeMap>>,
}

impl SourceCodeMaps {
    pub fn new(nsources: usize, ncols: usize) -> Self {
        Self { ncols, maps: vec![None; nsources * ncols] }
    }

    pub fn set(&mut self, source: usize, col: usize, map: CodeMap) {
        self.maps[source * self.ncols + col] = Some(map);
    }

    pub fn get(&self, source: usize, col: usize) -> Option<&CodeMap> {
        self.source(source).get(col)?.as_ref()
    }

    /// The maps of one part, by column.
    pub fn source(&self, source: usize) -> &[Option<CodeMap>] {
        &self.maps[source * self.ncols..][..self.ncols]
    }
}

/// Merges sorted dictionaries into one, and gives the code map of each. `poll` runs once for each string of the result.
pub fn merge_dicts<E>(
    inputs: &[StringDict],
    mut poll: impl FnMut() -> Result<(), E>,
) -> Result<(StringDict, Vec<CodeMap>), E> {
    let mut out = StringDict::default();
    let mut maps: Vec<CodeMap> =
        inputs.iter().map(|d| CodeMap { codes: Vec::with_capacity(d.len()), identity: true }).collect();
    let mut heap: BinaryHeap<Reverse<(&[u8], usize)>> =
        inputs.iter().enumerate().filter_map(|(k, d)| Some(Reverse((d.get(0)?, k)))).collect();
    while let Some(&Reverse((string, _))) = heap.peek() {
        poll()?;
        let code = out.len();
        out.push(string);
        while let Some(mut top) = heap.peek_mut().filter(|top| top.0.0 == string) {
            let source = top.0.1;
            let CodeMap { codes, identity } = &mut maps[source];
            *identity &= codes.len() == code;
            codes.push(code as u32);
            match inputs[source].get(codes.len()) {
                Some(next) => top.0.0 = next,
                None => drop(PeekMut::pop(top)),
            }
        }
    }
    Ok((out, maps))
}

// ---------------------------------------------------------------------------
// Correlation-Row Delta Capture (`corr_row.{h,c}` + `TRMC` wire codec)
// ---------------------------------------------------------------------------

/// 16-byte typed scalar cell inside a correlation row (`SiftCorrVal`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct CorrVal {
    pub leaf: u16,
    pub kind: u8,
    pub isnull: u8,
    pub str_len: u32,
    pub val: i64,
}

const _: () = assert!(core::mem::size_of::<CorrVal>() == 16);
