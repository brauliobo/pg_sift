//! Core `GRN2` granule wire headers, column descriptors, and input views.

use sift_codec::{CcAlg, FsstTable};
use sift_host::SiftError;

use crate::enc_str::DictEnc;
use crate::{
    CHUNK_COMPRESSED, CHUNK_ELEMS, CHUNK_FRAME_HDR_SIZE, CHUNK_GROUP_SHIFT, CHUNK_REF_SIZE,
    COLTAG_NONE, COLTAG_UNKNOWN, ENC_FRAMED, ENC_MASK, EXC_ENTRY_SIZE, EXC_HDR_SIZE,
    EXC_KINDS_PACKED, EXC_MASK_WORDS, EXC_MASKED, GRANULE_DESC_SIZE, GRANULE_HDR_PREFIX,
    KEY_PRESENT_HDR_SIZE, corrupt, read_u16_le, read_u32_le, read_u64_le, rup8,
};

/// Compression effort tier (`SiftCompressTier`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub enum CompressTier {
    HotSlab = 0,
    HotL0 = 1,
    #[default]
    WarmL1 = 2,
    ColdL2 = 3,
}

impl CompressTier {
    #[inline]
    pub const fn is_cold(self) -> bool {
        (self as u8) >= (Self::WarmL1 as u8)
    }
}

/// Column physical cell kind (`SiftCellKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColKind {
    Int = 0,
    F8 = 1,
    Str = 2,
}

/// Column encoding hint (`SiftChunkHint`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Hash)]
pub enum ColHint {
    #[default]
    Auto = 0,
    Num64 = 1,
    Num128 = 2,
    Uuid = 3,
    Interval = 4,
    Bool = 5,
    View = 6,
    List = 7,
    KeyPresent = 8,
    DocPresent = 9,
    F4 = 10,
    /// JSONB payload stored as a string/bytea column with optional tags/exceptions.
    Jsonb = 11,
}

/// Dictionary kind in `SEC_DICTS` (`SiftDictKind`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum DictKind {
    Str = 0,
    Fsst = 1,
    Zstd = 2,
}

impl DictKind {
    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Str),
            1 => Some(Self::Fsst),
            2 => Some(Self::Zstd),
            _ => None,
        }
    }
}

/// Key-presence mask mode (`SiftKeyPresentMode`).
#[repr(u16)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum KeyPresentMode {
    Array16 = 1,
    NegArray16 = 2,
    Bitmap = 3,
}

impl KeyPresentMode {
    #[inline]
    pub const fn from_u16(v: u16) -> Option<Self> {
        match v {
            1 => Some(Self::Array16),
            2 => Some(Self::NegArray16),
            3 => Some(Self::Bitmap),
            _ => None,
        }
    }
}

/// Exact 64-byte granule directory entry (`SiftGranuleDesc`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleDesc {
    pub data_off: u64,
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
    pub crc32c: u32,
    pub single_cmin: u32,
    pub min_xid: u64,
    pub max_xid: u64,
    pub tid_min: u64,
    pub tid_max: u64,
    pub row_base: u64,
}

impl GranuleDesc {
    pub fn to_bytes(self) -> [u8; GRANULE_DESC_SIZE] {
        let mut buf = [0u8; GRANULE_DESC_SIZE];
        buf[0..8].copy_from_slice(&self.data_off.to_le_bytes());
        buf[8..12].copy_from_slice(&self.data_len.to_le_bytes());
        buf[12..14].copy_from_slice(&self.nrows.to_le_bytes());
        buf[14..16].copy_from_slice(&self.flags.to_le_bytes());
        buf[16..20].copy_from_slice(&self.crc32c.to_le_bytes());
        buf[20..24].copy_from_slice(&self.single_cmin.to_le_bytes());
        buf[24..32].copy_from_slice(&self.min_xid.to_le_bytes());
        buf[32..40].copy_from_slice(&self.max_xid.to_le_bytes());
        buf[40..48].copy_from_slice(&self.tid_min.to_le_bytes());
        buf[48..56].copy_from_slice(&self.tid_max.to_le_bytes());
        buf[56..64].copy_from_slice(&self.row_base.to_le_bytes());
        buf
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < GRANULE_DESC_SIZE {
            return Err(corrupt("truncated SiftGranuleDesc"));
        }
        Ok(Self {
            data_off: read_u64_le(buf, 0)?,
            data_len: read_u32_le(buf, 8)?,
            nrows: read_u16_le(buf, 12)?,
            flags: read_u16_le(buf, 14)?,
            crc32c: read_u32_le(buf, 16)?,
            single_cmin: read_u32_le(buf, 20)?,
            min_xid: read_u64_le(buf, 24)?,
            max_xid: read_u64_le(buf, 32)?,
            tid_min: read_u64_le(buf, 40)?,
            tid_max: read_u64_le(buf, 48)?,
            row_base: read_u64_le(buf, 56)?,
        })
    }
}

/// Exact 16-byte chunk reference inside `SiftGranuleHeader` (`SiftChunkRef`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkRef {
    pub off: u32,
    pub len: u32,
    pub enc: u16,
    pub flags: u16,
    pub nnonnull: u32,
}

impl ChunkRef {
    #[inline]
    pub const fn base_enc(self) -> u16 {
        self.enc & ENC_MASK
    }

    #[inline]
    pub const fn is_framed(self) -> bool {
        (self.enc & ENC_FRAMED) != 0
    }

    #[inline]
    pub const fn is_compressed(self) -> bool {
        (self.flags & CHUNK_COMPRESSED) != 0
    }

    #[inline]
    pub const fn is_elems(self) -> bool {
        (self.flags & CHUNK_ELEMS) != 0
    }

    #[inline]
    pub const fn elem_group_col(self) -> usize {
        (self.flags >> CHUNK_GROUP_SHIFT) as usize
    }

    pub fn to_bytes(self) -> [u8; CHUNK_REF_SIZE] {
        let mut b = [0u8; CHUNK_REF_SIZE];
        b[0..4].copy_from_slice(&self.off.to_le_bytes());
        b[4..8].copy_from_slice(&self.len.to_le_bytes());
        b[8..10].copy_from_slice(&self.enc.to_le_bytes());
        b[10..12].copy_from_slice(&self.flags.to_le_bytes());
        b[12..16].copy_from_slice(&self.nnonnull.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < CHUNK_REF_SIZE {
            return Err(corrupt("truncated SiftChunkRef"));
        }
        Ok(Self {
            off: read_u32_le(buf, 0)?,
            len: read_u32_le(buf, 4)?,
            enc: read_u16_le(buf, 8)?,
            flags: read_u16_le(buf, 10)?,
            nnonnull: read_u32_le(buf, 12)?,
        })
    }
}

/// Fixed 16-byte granule header prefix (`SiftGranuleHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleHeader {
    pub magic: u32,
    pub nrows: u16,
    pub nchunks: u16,
    pub flags: u32,
    pub pad: u32,
}

impl GranuleHeader {
    #[inline]
    pub const fn table_len(nchunks: u16) -> usize {
        GRANULE_HDR_PREFIX + (nchunks as usize) * CHUNK_REF_SIZE
    }

    pub fn to_bytes(self) -> [u8; GRANULE_HDR_PREFIX] {
        let mut b = [0u8; GRANULE_HDR_PREFIX];
        b[0..4].copy_from_slice(&self.magic.to_le_bytes());
        b[4..6].copy_from_slice(&self.nrows.to_le_bytes());
        b[6..8].copy_from_slice(&self.nchunks.to_le_bytes());
        b[8..12].copy_from_slice(&self.flags.to_le_bytes());
        b[12..16].copy_from_slice(&self.pad.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < GRANULE_HDR_PREFIX {
            return Err(corrupt("granule record shorter than header"));
        }
        Ok(Self {
            magic: read_u32_le(buf, 0)?,
            nrows: read_u16_le(buf, 4)?,
            nchunks: read_u16_le(buf, 6)?,
            flags: read_u32_le(buf, 8)?,
            pad: read_u32_le(buf, 12)?,
        })
    }
}

/// 8-byte framed chunk header (`SiftChunkFrameHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ChunkFrameHdr {
    pub nframes: u32,
    pub frame_rows: u32,
}

impl ChunkFrameHdr {
    pub fn to_bytes(self) -> [u8; CHUNK_FRAME_HDR_SIZE] {
        let mut b = [0u8; CHUNK_FRAME_HDR_SIZE];
        b[0..4].copy_from_slice(&self.nframes.to_le_bytes());
        b[4..8].copy_from_slice(&self.frame_rows.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < CHUNK_FRAME_HDR_SIZE {
            return Err(corrupt("framed chunk shorter than its header"));
        }
        Ok(Self {
            nframes: read_u32_le(buf, 0)?,
            frame_rows: read_u32_le(buf, 4)?,
        })
    }
}

/// 8-byte exception block header (`SiftExcHeader`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ExcHeader {
    pub n_entries: u16,
    pub flags: u16,
    pub payload_bytes: u32,
}

impl ExcHeader {
    #[inline]
    pub const fn mask_bytes(self) -> usize {
        if (self.flags & EXC_MASKED) != 0 {
            EXC_MASK_WORDS * 8
        } else {
            0
        }
    }

    #[inline]
    pub const fn block_len(self) -> usize {
        if (self.flags & EXC_KINDS_PACKED) != 0 {
            EXC_HDR_SIZE + rup8(self.payload_bytes as usize)
        } else {
            EXC_HDR_SIZE
                + self.mask_bytes()
                + (self.n_entries as usize + 1) * EXC_ENTRY_SIZE
                + rup8(self.payload_bytes as usize)
        }
    }

    pub fn to_bytes(self) -> [u8; EXC_HDR_SIZE] {
        let mut b = [0u8; EXC_HDR_SIZE];
        b[0..2].copy_from_slice(&self.n_entries.to_le_bytes());
        b[2..4].copy_from_slice(&self.flags.to_le_bytes());
        b[4..8].copy_from_slice(&self.payload_bytes.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < EXC_HDR_SIZE {
            return Err(corrupt("chunk ends before its exceptions header"));
        }
        Ok(Self {
            n_entries: read_u16_le(buf, 0)?,
            flags: read_u16_le(buf, 2)?,
            payload_bytes: read_u32_le(buf, 4)?,
        })
    }
}

/// 8-byte exception entry (`SiftVariantExcEntry`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ExcEntry {
    pub row_idx: u16,
    pub kind: u8,
    pub tag: u8,
    pub payload_off: u32,
}

impl ExcEntry {
    pub fn to_bytes(self) -> [u8; EXC_ENTRY_SIZE] {
        let mut b = [0u8; EXC_ENTRY_SIZE];
        b[0..2].copy_from_slice(&self.row_idx.to_le_bytes());
        b[2] = self.kind;
        b[3] = self.tag;
        b[4..8].copy_from_slice(&self.payload_off.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < EXC_ENTRY_SIZE {
            return Err(corrupt("truncated exception entry"));
        }
        Ok(Self {
            row_idx: read_u16_le(buf, 0)?,
            kind: buf[2],
            tag: buf[3],
            payload_off: read_u32_le(buf, 4)?,
        })
    }
}

/// 8-byte key-present header (`SiftKeyPresentHdr`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyPresentHdr {
    pub mode: u16,
    pub count: u16,
    pub npresent: u32,
}

impl KeyPresentHdr {
    pub fn to_bytes(self) -> [u8; KEY_PRESENT_HDR_SIZE] {
        let mut b = [0u8; KEY_PRESENT_HDR_SIZE];
        b[0..2].copy_from_slice(&self.mode.to_le_bytes());
        b[2..4].copy_from_slice(&self.count.to_le_bytes());
        b[4..8].copy_from_slice(&self.npresent.to_le_bytes());
        b
    }

    pub fn from_bytes(buf: &[u8]) -> Result<Self, SiftError> {
        if buf.len() < KEY_PRESENT_HDR_SIZE {
            return Err(corrupt("truncated key-present header"));
        }
        Ok(Self {
            mode: read_u16_le(buf, 0)?,
            count: read_u16_le(buf, 2)?,
            npresent: read_u32_le(buf, 4)?,
        })
    }
}

/// Decoded part-level dictionary (`SiftPartDict`).
#[derive(Clone, Debug)]
pub struct PartDict {
    pub col: u16,
    pub kind: DictKind,
    pub off: Vec<u32>,
    pub bytes: Vec<u8>,
    pub fsst: Option<FsstTable>,
}

impl PartDict {
    #[inline]
    pub fn len(&self) -> u32 {
        match self.kind {
            DictKind::Str => self.off.len().saturating_sub(1) as u32,
            DictKind::Fsst => self.fsst.as_ref().map_or(0, |t| t.nsym() as u32),
            DictKind::Zstd => self.bytes.len() as u32,
        }
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    pub fn get_str(&self, code: u32) -> Option<&[u8]> {
        let i = code as usize;
        if i + 1 >= self.off.len() {
            return None;
        }
        let s = self.off[i] as usize;
        let e = self.off[i + 1] as usize;
        self.bytes.get(s..e)
    }
}

/// Collection of part-level dictionaries (`SiftPartDicts`).
#[derive(Clone, Debug, Default)]
pub struct PartDicts {
    pub dicts: Vec<PartDict>,
}

impl PartDicts {
    pub fn find(&self, col: usize, kind: DictKind) -> Option<&PartDict> {
        self.dicts
            .iter()
            .find(|d| usize::from(d.col) == col && d.kind == kind)
    }
}

/// Column input slice for granule encoding (`SiftColIn`).
#[derive(Clone, Debug)]
pub struct ColIn<'a> {
    pub kind: ColKind,
    pub ints: &'a [i64],
    pub floats: &'a [f64],
    pub strs: &'a [&'a [u8]],
    pub isnull: Option<&'a [bool]>,
    pub tags: Option<&'a [u8]>,
    pub xpay: Option<&'a [&'a [u8]]>,
    pub hint: ColHint,
    pub key_leaf: bool,
    pub scale: u8,
    pub group1: u16,
    pub eoff: Option<&'a [u32]>,
    pub dcode: Option<&'a [u32]>,
}

impl<'a> ColIn<'a> {
    pub fn int(vals: &'a [i64], isnull: Option<&'a [bool]>) -> Self {
        Self {
            kind: ColKind::Int,
            ints: vals,
            floats: &[],
            strs: &[],
            isnull,
            tags: None,
            xpay: None,
            hint: ColHint::Auto,
            key_leaf: false,
            scale: 0,
            group1: 0,
            eoff: None,
            dcode: None,
        }
    }

    pub fn numeric(vals: &'a [i64], scale: u8, isnull: Option<&'a [bool]>) -> Self {
        Self {
            hint: ColHint::Num64,
            scale,
            ..Self::int(vals, isnull)
        }
    }

    pub fn bool_col(vals: &'a [i64], isnull: Option<&'a [bool]>) -> Self {
        Self {
            hint: ColHint::Bool,
            ..Self::int(vals, isnull)
        }
    }

    pub fn float(vals: &'a [f64], isnull: Option<&'a [bool]>) -> Self {
        Self {
            kind: ColKind::F8,
            ints: &[],
            floats: vals,
            strs: &[],
            isnull,
            tags: None,
            xpay: None,
            hint: ColHint::Auto,
            key_leaf: false,
            scale: 0,
            group1: 0,
            eoff: None,
            dcode: None,
        }
    }

    pub fn str(vals: &'a [&'a [u8]], isnull: Option<&'a [bool]>) -> Self {
        Self {
            kind: ColKind::Str,
            ints: &[],
            floats: &[],
            strs: vals,
            isnull,
            tags: None,
            xpay: None,
            hint: ColHint::Auto,
            key_leaf: false,
            scale: 0,
            group1: 0,
            eoff: None,
            dcode: None,
        }
    }

    pub fn jsonb(vals: &'a [&'a [u8]], isnull: Option<&'a [bool]>) -> Self {
        Self {
            hint: ColHint::Jsonb,
            ..Self::str(vals, isnull)
        }
    }

    pub fn list_lens(lens: &'a [i64], eoff: &'a [u32], isnull: Option<&'a [bool]>) -> Self {
        Self {
            hint: ColHint::List,
            eoff: Some(eoff),
            ..Self::int(lens, isnull)
        }
    }

    pub fn with_group(mut self, list_col_idx: usize) -> Self {
        self.group1 = (list_col_idx + 1) as u16;
        self
    }

    pub fn with_tags(mut self, tags: &'a [u8], xpay: Option<&'a [&'a [u8]]>) -> Self {
        self.tags = Some(tags);
        self.xpay = xpay;
        self
    }

    pub fn with_hint(mut self, hint: ColHint) -> Self {
        self.hint = hint;
        self
    }

    pub fn with_key_leaf(mut self, key_leaf: bool) -> Self {
        self.key_leaf = key_leaf;
        self
    }

    pub fn slice(&self, from: usize, to: usize) -> Self {
        fn sub<T>(s: &[T], from: usize, to: usize) -> &[T] {
            if s.is_empty() { &[] } else { &s[from..to] }
        }
        Self {
            kind: self.kind,
            ints: sub(self.ints, from, to),
            floats: sub(self.floats, from, to),
            strs: sub(self.strs, from, to),
            isnull: self.isnull.map(|s| &s[from..to]),
            tags: self.tags.map(|s| &s[from..to]),
            xpay: self.xpay.map(|s| &s[from..to]),
            hint: self.hint,
            key_leaf: self.key_leaf,
            scale: self.scale,
            group1: self.group1,
            eoff: self.eoff.map(|s| &s[from..=to]),
            dcode: self.dcode.map(|s| &s[from..to]),
        }
    }

    #[inline]
    pub fn is_null_at(&self, row: usize) -> bool {
        self.isnull.is_some_and(|n| n[row])
    }

    #[inline]
    pub fn tag_at(&self, row: usize) -> u8 {
        self.tags.map_or(0, |t| t[row])
    }

    #[inline]
    pub fn xpay_at(&self, row: usize) -> &'a [u8] {
        self.xpay.map_or(&[], |x| x[row])
    }
}

/// Granule encoder input (`SiftGranuleIn`).
#[derive(Clone, Debug)]
pub struct GranuleIn<'a> {
    pub nrows: usize,
    pub tids: &'a [u64],
    pub cols: &'a [ColIn<'a>],
    pub min_xid: u64,
    pub max_xid: u64,
    pub row_base: u64,
    pub all_frozen: bool,
    pub compress_alg: Option<CcAlg>,
    pub tier: CompressTier,
    pub dicts: Option<&'a [Option<&'a DictEnc>]>,
    pub part_fsst: Option<&'a [Option<&'a FsstTable>]>,
    pub framed: bool,
    pub framed_large: bool,
}

impl<'a> GranuleIn<'a> {
    pub fn new(tids: &'a [u64], cols: &'a [ColIn<'a>]) -> Self {
        Self {
            nrows: tids.len(),
            tids,
            cols,
            min_xid: 2,
            max_xid: 2,
            row_base: 0,
            all_frozen: true,
            compress_alg: None,
            tier: CompressTier::WarmL1,
            dicts: None,
            part_fsst: None,
            framed: false,
            framed_large: false,
        }
    }
}

/// Chunk-level encoder options (`SiftChunkOpts`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ChunkOpts<'a> {
    pub tier: CompressTier,
    pub alg: Option<CcAlg>,
    pub dict: Option<&'a DictEnc>,
    pub fsst: Option<&'a FsstTable>,
    pub framed: bool,
    pub framed_large: bool,
}

/// Whether a JSONB key is present on a row (`sift_key_row_present`).
#[inline]
pub const fn key_row_present(isnull: bool, tag: u8) -> bool {
    !isnull || (tag != COLTAG_UNKNOWN && tag != COLTAG_NONE)
}
