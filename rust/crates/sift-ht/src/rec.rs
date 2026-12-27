//! Spill `BufFile` abstraction and 8-byte aligned group record wire codec.
//!
//! Mirrors `src/agg/planning.h` and `src/agg/ht/rec.c`.

use sift_host::SiftError;

/// Seekable temporary spill file (`BufFile` abstraction).
pub trait SpillFile: core::fmt::Debug {
    fn write_all(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError>;
    fn read_maybe_eof(&mut self, dst: &mut [u8]) -> Result<usize, SiftError>;
    fn seek(&mut self, offset: u64) -> Result<(), SiftError>;
    fn tell(&self) -> u64;
    fn len(&self) -> u64;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Factory for temporary spill `BufFile`s (PG `BufFile` in production or `MemSpillStore` in tests).
pub trait SpillStore: core::fmt::Debug {
    type File: SpillFile;
    fn create_temp(&mut self) -> Result<Self::File, SiftError>;
}

/// Pure-Rust in-memory `BufFile` for deterministic testing under `MemHost`.
#[derive(Clone, Debug, Default)]
pub struct MemBufFile {
    data: Vec<u8>,
    pos: usize,
}

impl SpillFile for MemBufFile {
    fn write_all(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let end = self.pos.saturating_add(data.len());
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[self.pos..end].copy_from_slice(data);
        self.pos = end;
        Ok(())
    }

    fn read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError> {
        let end = self.pos.saturating_add(dst.len());
        if end > self.data.len() {
            return Err(SiftError::CorruptData {
                msg: "unexpected EOF reading spill BufFile".to_owned(),
                detail: format!(
                    "requested {} bytes at offset {}, file len {}",
                    dst.len(),
                    self.pos,
                    self.data.len()
                ),
            });
        }
        dst.copy_from_slice(&self.data[self.pos..end]);
        self.pos = end;
        Ok(())
    }

    fn read_maybe_eof(&mut self, dst: &mut [u8]) -> Result<usize, SiftError> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let avail = self.data.len() - self.pos;
        if avail < dst.len() {
            return Err(SiftError::CorruptData {
                msg: "truncated header in spill BufFile".to_owned(),
                detail: format!("only {avail} bytes remaining, expected {}", dst.len()),
            });
        }
        dst.copy_from_slice(&self.data[self.pos..self.pos + dst.len()]);
        self.pos += dst.len();
        Ok(dst.len())
    }

    fn seek(&mut self, offset: u64) -> Result<(), SiftError> {
        let off = usize::try_from(offset).map_err(|_| SiftError::Range {
            msg: "spill file offset exceeds usize".to_owned(),
        })?;
        if off > self.data.len() {
            return Err(SiftError::Range {
                msg: format!("spill seek past EOF: {off} > {}", self.data.len()),
            });
        }
        self.pos = off;
        Ok(())
    }

    fn tell(&self) -> u64 {
        self.pos as u64
    }

    fn len(&self) -> u64 {
        self.data.len() as u64
    }
}

/// Pure-Rust in-memory `SpillStore` tracking file creation metrics.
#[derive(Clone, Debug, Default)]
pub struct MemSpillStore {
    files_created: u64,
}

impl MemSpillStore {
    pub const fn new() -> Self {
        Self { files_created: 0 }
    }
}

impl SpillStore for MemSpillStore {
    type File = MemBufFile;

    fn create_temp(&mut self) -> Result<Self::File, SiftError> {
        self.files_created = self.files_created.saturating_add(1);
        Ok(MemBufFile::default())
    }
}

/// Record layout metadata describing how `SaltedHt` slots serialize to and from spill records.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct RecShape {
    pub wide_key: bool,
    pub inline_ext: bool,
    pub ext_stride: usize,
}

impl RecShape {}
