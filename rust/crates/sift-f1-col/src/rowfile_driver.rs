//! Safe blocked/compressed row-file state machine (`SiftRowFile`) drained from
//! `src/col/f1/rowfile.c` into `#![forbid(unsafe_code)]` Rust.

use std::collections::VecDeque;

use sift_host::SiftError;

/// A byte buffer in the memory the host accounts for: the rows a row file holds count
/// against the budget of the build that owns it.
pub trait RowBuf: Sized {
    /// An empty buffer in the same account.
    fn empty(&self) -> Self;
    fn resize(&mut self, len: usize) -> Result<(), SiftError>;
    fn as_slice(&self) -> &[u8];
    fn as_mut_slice(&mut self) -> &mut [u8];

    fn len(&self) -> usize {
        self.as_slice().len()
    }

    fn is_empty(&self) -> bool {
        self.as_slice().is_empty()
    }

    fn push_slice(&mut self, data: &[u8]) -> Result<(), SiftError> {
        let at = self.len();
        self.resize(at + data.len())?;
        self.as_mut_slice()[at..].copy_from_slice(data);
        Ok(())
    }
}

impl RowBuf for Vec<u8> {
    fn empty(&self) -> Self {
        Self::new()
    }

    fn resize(&mut self, len: usize) -> Result<(), SiftError> {
        Vec::resize(self, len, 0);
        Ok(())
    }

    fn as_slice(&self) -> &[u8] {
        self
    }

    fn as_mut_slice(&mut self) -> &mut [u8] {
        self
    }
}

/// Host I/O and compression callbacks for `RowFileDriver` (`src/col/f1/rowfile.c`).
pub trait RowFileHost {
    type Buf: RowBuf;
    fn alg(&self) -> i32;
    fn compress(&mut self, alg: i32, src: &[u8], dst: &mut Self::Buf) -> Result<usize, SiftError>;
    fn decompress(&mut self, alg: i32, src: &[u8], dst: &mut [u8]) -> Result<bool, SiftError>;
    fn file_write(&mut self, data: &[u8]) -> Result<(), SiftError>;
    fn file_rewind(&mut self) -> Result<(), SiftError>;
    fn file_read_hdr(&mut self, hdr: &mut [u8; 8]) -> Result<bool, SiftError>;
    fn file_read_exact(&mut self, dst: &mut [u8]) -> Result<(), SiftError>;
}

const ALG_NONE: i32 = 0;

#[inline]
fn put_varint<B: RowBuf>(out: &mut B, v: u64) -> Result<(), SiftError> {
    let mut enc = [0u8; sift_abi::varint::VARINT_MAX_BYTES];
    let n = sift_abi::varint::write_varint(&mut enc, v);
    out.push_slice(&enc[..n])
}

#[inline]
fn get_varint(buf: &[u8], pos: &mut usize) -> u64 {
    let mut acc = 0u64;
    for shift in (0u32..64).step_by(7) {
        let Some(&byte) = buf.get(*pos) else {
            break;
        };
        *pos += 1;
        acc |= u64::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            break;
        }
    }
    acc
}

#[derive(Debug)]
struct MemBlock<B> {
    raw: usize,
    data: B,
}

/// Safe `SiftRowFile` engine owning block buffering, optional in-memory block queue,
/// varint version prefixes, and block compression/decompression framing.
#[derive(Debug)]
pub struct RowFileDriver<B> {
    pub block: usize,
    pub mem: bool,
    pub has_file: bool,
    pub versions: bool,
    pub bytes: u64,
    pub reading: bool,
    pub blk: B,
    pub at: usize,
    blocks: VecDeque<MemBlock<B>>,
}

impl<B: RowBuf> RowFileDriver<B> {
    pub fn new(block: usize, mem: bool, has_file: bool, versions: bool, blk: B) -> Self {
        Self {
            block,
            mem,
            has_file,
            versions,
            bytes: 0,
            reading: false,
            blk,
            at: 0,
            blocks: VecDeque::new(),
        }
    }

    pub(crate) fn flush_block<H: RowFileHost<Buf = B>>(
        &mut self,
        host: &mut H,
    ) -> Result<(), SiftError> {
        if self.blk.is_empty() {
            return Ok(());
        }
        let raw = self.blk.len() as u32;
        let alg = host.alg();
        let mut packed = self.blk.empty();
        let mut stored = raw;
        if alg != ALG_NONE {
            let clen = host.compress(alg, self.blk.as_slice(), &mut packed)?;
            if clen > 0 && clen < self.blk.len() {
                stored = clen as u32;
            }
        }
        let payload = if stored < raw {
            &packed.as_slice()[..stored as usize]
        } else {
            self.blk.as_slice()
        };
        let mut hdr = [0u8; 8];
        hdr[0..4].copy_from_slice(&raw.to_ne_bytes());
        hdr[4..8].copy_from_slice(&stored.to_ne_bytes());
        if self.has_file {
            host.file_write(&hdr)?;
            host.file_write(payload)?;
        } else if self.mem {
            let mut data = self.blk.empty();
            data.push_slice(payload)?;
            self.blocks.push_back(MemBlock {
                raw: raw as usize,
                data,
            });
        }
        self.bytes += 8 + u64::from(stored);
        self.blk.resize(0)
    }

    pub fn put_row<H: RowFileHost<Buf = B>>(
        &mut self,
        host: &mut H,
        packed_row: &[u8],
        xmin: u32,
        cmin: u32,
    ) -> Result<(), SiftError> {
        if self.versions {
            put_varint(&mut self.blk, u64::from(xmin))?;
            put_varint(&mut self.blk, u64::from(cmin))?;
        }
        self.blk.push_slice(packed_row)?;
        if self.blk.len() >= self.block {
            self.flush_block(host)?;
        }
        Ok(())
    }

    pub fn seal<H: RowFileHost<Buf = B>>(&mut self, host: &mut H) -> Result<(), SiftError> {
        self.flush_block(host)?;
        self.blk = self.blk.empty();
        self.at = 0;
        Ok(())
    }

    fn inflate<H: RowFileHost<Buf = B>>(
        &mut self,
        host: &mut H,
        packed: &[u8],
        raw: usize,
        what: &str,
    ) -> Result<(), SiftError> {
        self.blk.resize(raw)?;
        if host.decompress(host.alg(), packed, self.blk.as_mut_slice())? {
            return Ok(());
        }
        Err(SiftError::Invariant {
            msg: format!("sift_col build: a block of {what} does not decompress"),
        })
    }

    fn load_next_block<H: RowFileHost<Buf = B>>(
        &mut self,
        host: &mut H,
    ) -> Result<bool, SiftError> {
        if self.mem {
            let Some(m) = self.blocks.pop_front() else {
                return Ok(false);
            };
            if m.data.len() == m.raw {
                self.blk = m.data;
            } else {
                self.inflate(host, m.data.as_slice(), m.raw, "an open unit")?;
            }
            self.at = 0;
            return Ok(true);
        }
        let mut hdr = [0u8; 8];
        if !host.file_read_hdr(&mut hdr)? {
            return Ok(false);
        }
        let raw = u32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let stored = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
        if stored == raw {
            self.blk.resize(raw)?;
            host.file_read_exact(self.blk.as_mut_slice())?;
        } else {
            let mut packed = self.blk.empty();
            packed.resize(stored)?;
            host.file_read_exact(packed.as_mut_slice())?;
            self.inflate(host, packed.as_slice(), raw, "a key range")?;
        }
        self.at = 0;
        Ok(true)
    }

    /// Prepares the next row for unpacking: returns `Some((xmin, cmin, row_start))`
    /// where `&self.blk[row_start..]` begins the packed row. Call `advance(consumed)`
    /// after unpacking.
    pub fn next_row_prep<H: RowFileHost<Buf = B>>(
        &mut self,
        host: &mut H,
    ) -> Result<Option<(u32, u32, usize)>, SiftError> {
        if !self.reading {
            if self.bytes == 0 {
                return Ok(None);
            }
            if !self.mem {
                host.file_rewind()?;
            }
            self.blk.resize(0)?;
            self.at = 0;
            self.reading = true;
        }
        if self.at >= self.blk.len() && !self.load_next_block(host)? {
            return Ok(None);
        }
        let (xmin, cmin) = if self.versions {
            let x = get_varint(self.blk.as_slice(), &mut self.at) as u32;
            let c = get_varint(self.blk.as_slice(), &mut self.at) as u32;
            (x, c)
        } else {
            (0, 0)
        };
        Ok(Some((xmin, cmin, self.at)))
    }

    pub fn advance(&mut self, consumed: usize) {
        self.at += consumed;
    }
}
