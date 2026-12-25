//! Immutable BM25 segments (`FMT1..FMT11`): wire headers, `DOCMAP` + `expand_dl`,
//! `FDL2` field lengths, `LIVE`/`LIVE2` + `BND2` bounds, segment writer, and reader.
//!
//! Mirrors `src/bm25/segment/{segment.h,int.h,segment.c}`, `src/bm25/writer.c`,
//! `src/bm25/liveness.c`, and `src/bm25/livebounds.c`.

pub mod live;
pub mod reader;
pub mod writer;

use sift_abi::bytes::u32_at;
use sift_abi::bytes::u64_at;
use sift_host::SiftError;

use crate::stream::SiftExtent;
use crate::{SIFT_MAX_FIELDS, SIFT_SB_PAGES};

pub const SIFT_SEGFMT_RANKBITS: u8 = 1;
pub const SIFT_SEGFMT_LIVEROWS: u8 = 2;
pub const SIFT_SEGFMT_PACKED: u8 = 3;
pub const SIFT_SEGFMT_POSBLK: u8 = 4;
pub const SIFT_SEGFMT_ATTR: u8 = 5;
pub const SIFT_SEGFMT_FIELDDL: u8 = 6;
pub const SIFT_SEGFMT_FIELDLIVE: u8 = 9;
pub const SIFT_SEGFMT_F21: u8 = 10;
pub const SIFT_SEGFMT_FMT11: u8 = 11;
pub const SIFT_BM25_SEGFMT_MAX: u8 = SIFT_SEGFMT_FMT11;

pub const SIFT_SEG_DIRTY: u16 = 0x0001;
pub const SIFT_SEG_POSITIONS: u16 = 0x0002;

pub const SIFT_DL_CODE_SHIFT: u32 = 30;
pub const SIFT_ATTR_ZONES: u32 = 1 << 31;
pub const SIFT_ATTR_HAS_FIELDDL: u32 = 1 << 30;
pub const SIFT_FIELDDL_MAGIC: u32 = 0x4644_4C32; // "FDL2"
pub const SIFT_MAX_BM25_FIELDS: usize = 16;

pub const SIFT_SEC_DOCMAP: usize = 0;
pub const SIFT_SEC_POSTINGS: usize = 1;
pub const SIFT_SEC_DICT: usize = 2;
pub const SIFT_SEC_DICTIDX: usize = 3;
pub const SIFT_NSECTIONS: usize = 4;

/// Number of bits per slot for a `dl_code` (`0 -> 16`, `1 -> 8`, `2 -> 4`).
#[inline]
pub const fn dl_code_bits(code: u8) -> usize {
    16 >> code
}

/// Number of bytes for a `dl` row of `n` slots encoded at `dl_code`.
#[inline]
pub const fn dl_row_bytes(code: u8, n: usize) -> usize {
    (n * dl_code_bits(code)).div_ceil(8)
}

/// Expands a 4-bit, 8-bit, or 16-bit encoded `dl` row into `u16` values (`expand_dl_scalar`).
pub fn expand_dl(src: &[u8], n: usize, code: u8) -> Vec<u16> {
    let mut dst = vec![0u16; n];
    match code {
        0 => {
            for (i, d) in dst.iter_mut().enumerate() {
                *d = u16::from_le_bytes([src[2 * i], src[2 * i + 1]]);
            }
        }
        1 => {
            for (i, d) in dst.iter_mut().enumerate() {
                *d = u16::from(src[i]);
            }
        }
        _ => {
            for (i, d) in dst.iter_mut().enumerate() {
                *d = u16::from((src[i / 2] >> ((i % 2) * 4)) & 15);
            }
        }
    }
    dst
}

/// Encodes `dl` slots into bytes using `code` (`0` = 16-bit, `1` = 8-bit, `2` = 4-bit).
pub fn encode_dl_row(dl: &[u16], code: u8) -> Vec<u8> {
    let len = dl_row_bytes(code, dl.len());
    let mut buf = vec![0u8; len];
    match code {
        0 => {
            for (i, &v) in dl.iter().enumerate() {
                buf[2 * i..2 * i + 2].copy_from_slice(&v.to_le_bytes());
            }
        }
        1 => {
            for (i, &v) in dl.iter().enumerate() {
                buf[i] = v as u8;
            }
        }
        _ => {
            for (i, &v) in dl.iter().enumerate() {
                buf[i / 2] |= ((v & 15) as u8) << ((i % 2) * 4);
            }
        }
    }
    buf
}

/// Segment directory entry (56 bytes, `SiftSegEntry` in `src/core/f1/page.h`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftSegEntry {
    pub seg_gen: u64,
    pub kind: u8,
    pub format: u8,
    pub flags: u16,
    pub header_blk: u32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub reserved: u32,
    pub pad: u32,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub bytes: u64,
}

impl SiftSegEntry {
    pub const WIRE_SIZE: usize = 56;

    pub fn to_le_bytes(self) -> [u8; 56] {
        let mut out = [0u8; 56];
        out[0..8].copy_from_slice(&self.seg_gen.to_le_bytes());
        out[8] = self.kind;
        out[9] = self.format;
        out[10..12].copy_from_slice(&self.flags.to_le_bytes());
        out[12..16].copy_from_slice(&self.header_blk.to_le_bytes());
        out[16..20].copy_from_slice(&self.sb_lo.to_le_bytes());
        out[20..24].copy_from_slice(&self.sb_hi.to_le_bytes());
        out[24..28].copy_from_slice(&self.reserved.to_le_bytes());
        out[28..32].copy_from_slice(&self.pad.to_le_bytes());
        out[32..40].copy_from_slice(&self.ndocs.to_le_bytes());
        out[40..48].copy_from_slice(&self.sum_dl.to_le_bytes());
        out[48..56].copy_from_slice(&self.bytes.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 56]) -> Self {
        Self {
            seg_gen: u64_at(&src, 0),
            kind: src[8],
            format: src[9],
            flags: u16::from_le_bytes([src[10], src[11]]),
            header_blk: u32_at(&src, 12),
            sb_lo: u32_at(&src, 16),
            sb_hi: u32_at(&src, 20),
            reserved: u32_at(&src, 24),
            pad: u32_at(&src, 28),
            ndocs: u64_at(&src, 32),
            sum_dl: u64_at(&src, 40),
            bytes: u64_at(&src, 48),
        }
    }
}

/// Section byte range (`SiftSectionRef`, 16 bytes).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SectionRef {
    pub off: u64,
    pub len: u64,
}

/// Segment header page payload (`SiftSegHeaderData` in `src/core/f1/page.h`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SegHeaderData {
    pub seg_gen: u64,
    pub ndocs: u64,
    pub sum_dl: u64,
    pub nterms: u64,
    pub avgdl_ref: f32,
    pub sb_lo: u32,
    pub sb_hi: u32,
    pub live_first: u32,
    pub live_npages: u32,
    pub dictroot_n: u32,
    pub dictroot_off: u64,
    pub sections: [SectionRef; SIFT_NSECTIONS],
    pub extents: Vec<SiftExtent>,
}

impl SegHeaderData {
    /// Fixed byte size before `extents[]` (matches C struct alignment on 64-bit LP64).
    /// Layout:
    /// - 0..32: seg_gen(8), ndocs(8), sum_dl(8), nterms(8)
    /// - 32..56: avgdl_ref(4), sb_lo(4), sb_hi(4), live_first(4), live_npages(4), dictroot_n(4)
    /// - 56..64: dictroot_off(8)
    /// - 64..128: sections[4] (4 * 16 = 64)
    /// - 128..132: nextents(4)
    /// - 132..: extents[nextents] (each 8 bytes, 4-byte aligned in C)
    pub const FIXED_WIRE_SIZE: usize = 132;

    pub fn serialize(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(Self::FIXED_WIRE_SIZE + self.extents.len() * 8);
        out.extend_from_slice(&self.seg_gen.to_le_bytes());
        out.extend_from_slice(&self.ndocs.to_le_bytes());
        out.extend_from_slice(&self.sum_dl.to_le_bytes());
        out.extend_from_slice(&self.nterms.to_le_bytes());
        out.extend_from_slice(&self.avgdl_ref.to_le_bytes());
        out.extend_from_slice(&self.sb_lo.to_le_bytes());
        out.extend_from_slice(&self.sb_hi.to_le_bytes());
        out.extend_from_slice(&self.live_first.to_le_bytes());
        out.extend_from_slice(&self.live_npages.to_le_bytes());
        out.extend_from_slice(&self.dictroot_n.to_le_bytes());
        out.extend_from_slice(&self.dictroot_off.to_le_bytes());
        for s in &self.sections {
            out.extend_from_slice(&s.off.to_le_bytes());
            out.extend_from_slice(&s.len.to_le_bytes());
        }
        out.extend_from_slice(&(self.extents.len() as u32).to_le_bytes());
        for ext in &self.extents {
            out.extend_from_slice(&ext.to_le_bytes());
        }
        out
    }

    pub fn deserialize(src: &[u8]) -> Result<Self, SiftError> {
        if src.len() < Self::FIXED_WIRE_SIZE {
            return Err(SiftError::CorruptIndex {
                msg: format!("segment header truncated ({} bytes)", src.len()),
                detail: String::new(),
            });
        }
        let u32_at = |o: usize| u32_at(src, o);
        let u64_at = |o: usize| u64_at(src, o);
        let nextents = u32_at(128) as usize;
        if src.len() < Self::FIXED_WIRE_SIZE + nextents * 8 {
            return Err(SiftError::CorruptIndex {
                msg: "segment header extents truncated".to_owned(),
                detail: String::new(),
            });
        }
        let mut sections = [SectionRef::default(); SIFT_NSECTIONS];
        for (i, sec) in sections.iter_mut().enumerate() {
            sec.off = u64_at(64 + i * 16);
            sec.len = u64_at(64 + i * 16 + 8);
        }
        let mut extents = Vec::with_capacity(nextents);
        for i in 0..nextents {
            let o = Self::FIXED_WIRE_SIZE + i * 8;
            let mut earr = [0u8; 8];
            earr.copy_from_slice(&src[o..o + 8]);
            extents.push(SiftExtent::from_le_bytes(earr));
        }
        Ok(Self {
            seg_gen: u64_at(0),
            ndocs: u64_at(8),
            sum_dl: u64_at(16),
            nterms: u64_at(24),
            avgdl_ref: f32::from_le_bytes([src[32], src[33], src[34], src[35]]),
            sb_lo: u32_at(36),
            sb_hi: u32_at(40),
            live_first: u32_at(44),
            live_npages: u32_at(48),
            dictroot_n: u32_at(52),
            dictroot_off: u64_at(56),
            sections,
            extents,
        })
    }
}

/// Superblock directory entry in `DOCMAP` (16 bytes, `SiftDocSBRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DocSbRef {
    pub sb: u32,
    pub ndocs: u32,
    pub off: u64,
}

impl DocSbRef {
    pub const WIRE_SIZE: usize = 16;

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..4].copy_from_slice(&self.sb.to_le_bytes());
        out[4..8].copy_from_slice(&self.ndocs.to_le_bytes());
        out[8..16].copy_from_slice(&self.off.to_le_bytes());
        out
    }

    pub fn from_le_bytes(src: [u8; 16]) -> Self {
        Self {
            sb: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            ndocs: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
            off: u64::from_le_bytes([
                src[8], src[9], src[10], src[11], src[12], src[13], src[14], src[15],
            ]),
        }
    }
}

/// Per-(SB, field) reference in `DOCMAP` (16 bytes, `SiftFieldDlRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct FieldDlRef {
    pub off: u64,
    pub len: u32,
    pub dlcode: u8,
}

impl FieldDlRef {
    pub const WIRE_SIZE: usize = 16;

    pub fn to_le_bytes(self) -> [u8; 16] {
        let mut out = [0u8; 16];
        out[0..8].copy_from_slice(&self.off.to_le_bytes());
        out[8..12].copy_from_slice(&self.len.to_le_bytes());
        out[12] = self.dlcode;
        out
    }

    pub fn from_le_bytes(src: [u8; 16]) -> Self {
        Self {
            off: u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]),
            len: u32::from_le_bytes([src[8], src[9], src[10], src[11]]),
            dlcode: src[12],
        }
    }
}

/// Field document-length trailer in `DOCMAP` (272 bytes, `SiftFieldDlTrailer`, `"FDL2"`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct FieldDlTrailer {
    pub magic: u32,
    pub nfields: u32,
    pub fdir_off: u64,
    pub sum_dl: [u64; SIFT_MAX_BM25_FIELDS],
    pub ndocs_nz: [u64; SIFT_MAX_BM25_FIELDS],
}

impl Default for FieldDlTrailer {
    fn default() -> Self {
        Self {
            magic: SIFT_FIELDDL_MAGIC,
            nfields: 0,
            fdir_off: 0,
            sum_dl: [0u64; SIFT_MAX_BM25_FIELDS],
            ndocs_nz: [0u64; SIFT_MAX_BM25_FIELDS],
        }
    }
}

impl FieldDlTrailer {
    pub const WIRE_SIZE: usize = 272;

    pub fn to_le_bytes(self) -> [u8; 272] {
        let mut out = [0u8; 272];
        out[0..4].copy_from_slice(&self.magic.to_le_bytes());
        out[4..8].copy_from_slice(&self.nfields.to_le_bytes());
        out[8..16].copy_from_slice(&self.fdir_off.to_le_bytes());
        for i in 0..SIFT_MAX_BM25_FIELDS {
            let o1 = 16 + i * 8;
            out[o1..o1 + 8].copy_from_slice(&self.sum_dl[i].to_le_bytes());
            let o2 = 16 + SIFT_MAX_BM25_FIELDS * 8 + i * 8;
            out[o2..o2 + 8].copy_from_slice(&self.ndocs_nz[i].to_le_bytes());
        }
        out
    }

    pub fn from_le_bytes(src: [u8; 272]) -> Self {
        let u64_at = |o: usize| {
            u64::from_le_bytes([
                src[o],
                src[o + 1],
                src[o + 2],
                src[o + 3],
                src[o + 4],
                src[o + 5],
                src[o + 6],
                src[o + 7],
            ])
        };
        let mut sum_dl = [0u64; SIFT_MAX_BM25_FIELDS];
        let mut ndocs_nz = [0u64; SIFT_MAX_BM25_FIELDS];
        for i in 0..SIFT_MAX_BM25_FIELDS {
            sum_dl[i] = u64_at(16 + i * 8);
            ndocs_nz[i] = u64_at(16 + SIFT_MAX_BM25_FIELDS * 8 + i * 8);
        }
        Self {
            magic: u32::from_le_bytes([src[0], src[1], src[2], src[3]]),
            nfields: u32::from_le_bytes([src[4], src[5], src[6], src[7]]),
            fdir_off: u64_at(8),
            sum_dl,
            ndocs_nz,
        }
    }
}

/// Validates a segment format version, rejecting formats above `SIFT_BM25_SEGFMT_MAX` (11).
pub fn check_segment_format(format: u8) -> Result<u8, SiftError> {
    if format > SIFT_BM25_SEGFMT_MAX {
        return Err(SiftError::unsupported(
            format!(
                "segment format {format} is newer than supported maximum {SIFT_BM25_SEGFMT_MAX}"
            ),
            "Upgrade sift to read newer segment formats.",
        ));
    }
    Ok(format.max(SIFT_SEGFMT_RANKBITS))
}

/// Metadata for a loaded superblock from `DOCMAP` (`SiftDocChunk`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DocChunk {
    pub sb: u32,
    pub ndocs: u32,
    pub pagemask: [u64; 4],
    pub rank_base: u64,
    pub dirty: bool,
    pub page_offsets: Vec<[u64; 8]>,
    pub page_dls: Vec<Vec<u16>>,
    pub page_map: [Option<usize>; SIFT_SB_PAGES],
}

impl DocChunk {
    /// Returns the document length for `(page_in_sb, off_1based)` if present.
    pub fn doc_dl(&self, page_in_sb: usize, off_1based: usize) -> Option<u16> {
        let pi = self.page_map[page_in_sb]?;
        let slot = off_1based.checked_sub(1)?;
        self.page_dls[pi].get(slot).copied()
    }
}

/// Re-exports for convenience.
pub use reader::SegmentReader;
pub use writer::SegmentWriter;

/// Helper verifying field count fits `SIFT_MAX_FIELDS`.
pub(crate) fn validate_nfields(nfields: usize) -> Result<(), SiftError> {
    if nfields > SIFT_MAX_FIELDS {
        return Err(SiftError::InvalidParam {
            msg: format!("nfields {nfields} exceeds max {SIFT_MAX_FIELDS}"),
        });
    }
    Ok(())
}
