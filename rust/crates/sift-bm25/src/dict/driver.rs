//! Safe dictionary writer, reader, iterator, and term-matcher drivers
//! (`src/bm25/bridge/dict.c` cutover into `#![forbid(unsafe_code)]` Rust).

use crate::varint::align4;
use core::cmp::Ordering;
use sift_abi::varint::write_varint;

use sift_host::SiftError;

use crate::dict::block::{
    DecodedTermMeta, DictBlockCursor, decode_block_entry, decode_block_head,
    dict_prefix_successor_into, dict_root_range, dict_wildcard_prefix_into, lookup_in_block,
    validate_dict_geometry,
};
use crate::dict::{
    SIFT_DICT_BLOCK, SIFT_DICT_PACKED, SIFT_DICT_POS2, SIFT_DICT_ROOT_FANOUT, SIFT_TERM_ALL_TF1,
    SIFT_TERM_INLINE, SIFT_TERM_POS, dict_pack_key, prefix8,
};
use crate::{SIFT_FIELD_BASE, SIFT_MAX_TERM_BYTES};

const SIFT_TERM_HEAD: usize = SIFT_MAX_TERM_BYTES - 19;
const SIFT_TERM_TRANSIENT: u8 = 0x10 | 0x20 | 0x40 | 0x80;
const SIFT_FST_MAGIC: u32 = 0x4653_5431;
const SIFT_FST_VERSION: u32 = 1;

/// Query leaf kind values matching `SiftQKind` in `src/bm25/query/query.h`.
pub const SQ_TERM: i32 = 0;
pub const SQ_PREFIX: i32 = 1;
pub const SQ_WILDCARD: i32 = 2;
pub(crate) const SQ_REGEX: i32 = 3;
pub const SQ_FUZZY: i32 = 4;

#[inline]
fn corrupt_dict(detail: String) -> SiftError {
    SiftError::CorruptIndex {
        msg: "sift dictionary is corrupted".to_owned(),
        detail,
    }
}

/// Host I/O hooks for `DictWriterState`.
pub trait DictWriteHost {
    fn write_dict(&mut self, bytes: &[u8]) -> Result<(), SiftError>;
    fn write_idx(&mut self, bytes: &[u8]) -> Result<(), SiftError>;
    fn fst_add(&mut self, term: &[u8], block_id: u64) -> Result<(), SiftError>;
}

/// Safe front-coded dictionary writer state.
#[derive(Debug)]
pub struct DictWriterState {
    pub packed: bool,
    pub pos2: bool,
    pub fmt64: bool,
    pub dict_len: u64,
    pub blk: Vec<u8>,
    pub nblk: usize,
    pub blk_post: u64,
    pub post_end: u64,
    pub prev: Vec<u8>,
    pub has_prev: bool,
    pub nterms: u64,
    pub nslots: u32,
    pub nidx: u64,
    pub root: Vec<u64>,
}

impl DictWriterState {
    pub fn new(packed: bool, pos2: bool, fmt64: bool, post_end: u64) -> Self {
        Self {
            packed,
            pos2,
            fmt64,
            dict_len: 0,
            blk: Vec::with_capacity(4096),
            nblk: 0,
            blk_post: 0,
            post_end,
            prev: Vec::with_capacity(64),
            has_prev: false,
            nterms: 0,
            nslots: 0,
            nidx: 0,
            root: Vec::with_capacity(64),
        }
    }

    pub fn flush_block<H: DictWriteHost>(
        &mut self,
        host: &mut H,
        max_block_bytes: u32,
    ) -> Result<(), SiftError> {
        if self.nblk == 0 {
            return Ok(());
        }
        let mut hdr = [0u8; 16];
        let mut hlen = 3usize;
        let used = write_varint(&mut hdr[3..], self.blk_post);
        hlen += used;
        let total = (hlen as u64) + (self.blk.len() as u64);
        if total > u64::from(max_block_bytes) {
            return Err(SiftError::Limit {
                msg: format!(
                    "sift: a dictionary block takes {total} bytes, over the {max_block_bytes} that its header holds"
                ),
                detail: format!("The block holds {} terms.", self.nblk),
                hint: String::new(),
            });
        }
        hdr[0] = (total & 0xff) as u8;
        hdr[1] = ((total >> 8) & 0xff) as u8;
        let mut count_b = self.nblk as u8;
        if self.packed {
            count_b |= SIFT_DICT_PACKED;
        }
        if self.pos2 {
            count_b |= SIFT_DICT_POS2;
        }
        hdr[2] = count_b;
        host.write_dict(&hdr[..hlen])?;
        host.write_dict(&self.blk)?;
        self.dict_len += total;
        self.blk.clear();
        self.nblk = 0;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn add<H: DictWriteHost>(
        &mut self,
        host: &mut H,
        term: &[u8],
        meta: &DecodedTermMeta,
        inline_pos: &[u8],
        dict_max: u64,
        max_block_bytes: u32,
    ) -> Result<(), SiftError> {
        if term.is_empty() || term.len() > SIFT_MAX_TERM_BYTES {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: dictionary terms must be non-empty, at most {SIFT_MAX_TERM_BYTES} bytes and strictly ascending"
                ),
            });
        }
        let mut shared = 0usize;
        if self.has_prev {
            if self.prev.as_slice().cmp(term) != Ordering::Less {
                return Err(SiftError::Invariant {
                    msg: format!(
                        "sift: dictionary terms must be non-empty, at most {SIFT_MAX_TERM_BYTES} bytes and strictly ascending"
                    ),
                });
            }
            if self.nblk != 0 {
                let lim = self.prev.len().min(term.len());
                while shared < lim && self.prev[shared] == term[shared] {
                    shared += 1;
                }
            }
        }
        let inl = (meta.flags & SIFT_TERM_INLINE) != 0;
        let expected_off = align4(self.post_end);
        if !inl && meta.post_off != expected_off {
            return Err(SiftError::Invariant {
                msg: format!(
                    "sift: term blob at {}, expected {expected_off}",
                    meta.post_off
                ),
            });
        }
        if self.nblk == 0 {
            let pfx = prefix8(term);
            if self.dict_len > dict_max {
                return Err(SiftError::Limit {
                    msg: format!(
                        "sift: segment dictionary exceeds {}",
                        if self.fmt64 { "256 GB" } else { "4 GB" }
                    ),
                    detail: String::new(),
                    hint: "Partition the table so that each index holds fewer distinct terms."
                        .to_owned(),
                });
            }
            if self.nidx.is_multiple_of(SIFT_DICT_ROOT_FANOUT as u64) {
                self.root.push(pfx);
            }
            if self.fmt64 {
                let mut e64 = [0u8; 24];
                e64[0..8].copy_from_slice(&pfx.to_le_bytes());
                e64[8..16].copy_from_slice(&self.dict_len.to_le_bytes());
                e64[16..20].copy_from_slice(&self.nslots.to_le_bytes());
                host.write_idx(&e64)?;
            } else {
                let mut e32 = [0u8; 16];
                e32[0..8].copy_from_slice(&pfx.to_le_bytes());
                e32[8..12].copy_from_slice(&(self.dict_len as u32).to_le_bytes());
                e32[12..16].copy_from_slice(&self.nslots.to_le_bytes());
                host.write_idx(&e32)?;
            }
            self.nidx += 1;
            self.blk_post = align4(self.post_end);
        }
        encode_entry_into(&mut self.blk, term, shared, meta, inline_pos, self.packed);
        host.fst_add(term, self.nidx - 1)?;
        self.record_added(host, term, inl, meta, max_block_bytes)
    }

    fn record_added<H: DictWriteHost>(
        &mut self,
        host: &mut H,
        term: &[u8],
        inl: bool,
        meta: &DecodedTermMeta,
        max_block_bytes: u32,
    ) -> Result<(), SiftError> {
        if !inl {
            self.post_end = meta.post_off + meta.post_len;
            self.nslots += 1;
        }
        self.prev.clear();
        self.prev.extend_from_slice(term);
        self.has_prev = true;
        self.nterms += 1;
        self.nblk += 1;
        if self.nblk == SIFT_DICT_BLOCK {
            self.flush_block(host, max_block_bytes)?;
        }
        Ok(())
    }

    pub fn idx_bytes(&self) -> u64 {
        self.nidx * if self.fmt64 { 24 } else { 16 }
    }

    pub fn root_count(&self) -> u32 {
        self.nidx.div_ceil(SIFT_DICT_ROOT_FANOUT as u64) as u32
    }
}

fn push_varint(out: &mut Vec<u8>, v: u64) {
    let mut tmp = [0u8; 10];
    let n = write_varint(&mut tmp, v);
    out.extend_from_slice(&tmp[..n]);
}

fn encode_inline_keys(out: &mut Vec<u8>, k0: u64, k1: u64, df: u32, packed: bool) {
    let a = if packed { dict_pack_key(k0) } else { k0 };
    push_varint(out, a);
    if df > 1 {
        let b = if packed { dict_pack_key(k1) } else { k1 };
        push_varint(out, b - a);
    }
}

fn encode_entry_into(
    out: &mut Vec<u8>,
    term: &[u8],
    shared: usize,
    info: &DecodedTermMeta,
    inline_pos: &[u8],
    packed: bool,
) {
    let suffix = term.len() - shared;
    let inl = (info.flags & SIFT_TERM_INLINE) != 0;
    if packed {
        out.push((shared.min(15) as u8) | (((suffix - 1).min(15) as u8) << 4));
        if shared >= 15 {
            out.push(shared as u8);
        }
        if suffix > 15 {
            out.push((suffix - 1) as u8);
        }
        out.extend_from_slice(&term[shared..]);
        let df_nib = info.df.min(15) as u8;
        out.push((info.flags & !SIFT_TERM_TRANSIENT) | (df_nib << 4));
        if info.df >= 15 {
            push_varint(out, u64::from(info.df - 15));
        }
        out.push(info.max_bound);
    } else {
        out.push(shared as u8);
        out.push(suffix as u8);
        out.extend_from_slice(&term[shared..]);
        push_varint(out, u64::from(info.df));
        out.push(info.flags);
        out.push(info.max_bound);
    }
    if inl {
        encode_inline_keys(
            out,
            info.inline_keys[0],
            info.inline_keys[1],
            info.df,
            packed,
        );
        if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
            out.extend_from_slice(&info.inline_tf[..info.df as usize]);
        }
        if (info.flags & SIFT_TERM_POS) != 0 {
            push_varint(out, info.pos_len);
            out.extend_from_slice(&inline_pos[..info.pos_len as usize]);
        }
    } else {
        push_varint(out, info.post_len);
        push_varint(out, info.post_len - info.codec_len);
        if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
            push_varint(out, u64::from(info.nnib));
        }
        if (info.flags & SIFT_TERM_POS) != 0 {
            push_varint(out, info.pos_len);
        }
    }
}

/// Host I/O hooks for `DictReaderState` and `DictIterState`.
pub trait DictReadHost {
    fn read_stream(&mut self, off: u64, dst: &mut [u8]) -> Result<(), SiftError>;
    fn unlock_stream(&mut self);
    fn check_interrupts(&mut self) -> Result<(), SiftError>;
    fn on_probe(&mut self) {}
    fn on_scan_block(&mut self) {}
    fn on_fst_bytes(&mut self, _bytes: u64) {}
}

/// Safe opened dictionary reader state.
#[derive(Debug)]
pub struct DictReaderState {
    pub dict_off: u64,
    pub dict_len: u64,
    pub idx_off: u64,
    pub nblocks: u64,
    pub nterms: u64,
    pub root: Vec<u64>,
    pub slots: bool,
    pub fmt64: bool,
    pub fmt11: bool,
    pub fst_off: u64,
    pub fst_len: u64,
    pub blk_buf: Vec<u8>,
}

/// Result of decoding one entry from a dictionary block buffer.
#[derive(Copy, Clone, Debug)]
pub struct DictEntryOut {
    pub meta: DecodedTermMeta,
    pub ldf: u32,
    pub slot: i32,
    pub inline_pos_abs: Option<usize>,
}

impl DictReaderState {
    #[allow(clippy::too_many_arguments)]
    pub fn open<H: DictReadHost>(
        host: &mut H,
        dict_off: u64,
        dict_len: u64,
        idx_off: u64,
        idx_len: u64,
        root_off: u64,
        nroot: u32,
        nterms: u64,
        fmt64: bool,
        stream_end: u64,
    ) -> Result<Self, SiftError> {
        let nblocks = validate_dict_geometry(
            dict_off, dict_len, idx_off, idx_len, root_off, nroot, nterms, fmt64,
        )?;
        let root_bytes = (nroot as usize) * 8;
        let mut raw_root = vec![0u8; root_bytes];
        if root_bytes > 0 {
            host.read_stream(root_off, &mut raw_root)?;
        }
        let mut root = Vec::with_capacity(nroot as usize);
        for chunk in raw_root.chunks_exact(8) {
            root.push(u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8])));
        }
        let mut fst_off = 0u64;
        let mut fst_len = 0u64;
        if fmt64 {
            let after = root_off + (root_bytes as u64);
            if after + 16 <= stream_end {
                let mut fhdr = [0u8; 16];
                host.read_stream(after, &mut fhdr)?;
                let magic = u32::from_le_bytes([fhdr[0], fhdr[1], fhdr[2], fhdr[3]]);
                let ver = u32::from_le_bytes([fhdr[4], fhdr[5], fhdr[6], fhdr[7]]);
                let fbytes = u64::from_le_bytes([
                    fhdr[8], fhdr[9], fhdr[10], fhdr[11], fhdr[12], fhdr[13], fhdr[14], fhdr[15],
                ]);
                if magic == SIFT_FST_MAGIC
                    && ver == SIFT_FST_VERSION
                    && fbytes >= 8
                    && after + 16 + fbytes <= stream_end
                {
                    fst_off = after + 16;
                    fst_len = fbytes;
                    host.on_fst_bytes(fbytes);
                }
            }
        }
        host.unlock_stream();
        Ok(Self {
            dict_off,
            dict_len,
            idx_off,
            nblocks,
            nterms,
            root,
            slots: false,
            fmt64,
            fmt11: false,
            fst_off,
            fst_len,
            blk_buf: Vec::new(),
        })
    }

    pub(crate) fn read_idx<H: DictReadHost>(
        &self,
        host: &mut H,
        b: u64,
    ) -> Result<(u64, u64, u32), SiftError> {
        if self.fmt64 {
            let mut raw = [0u8; 24];
            host.read_stream(self.idx_off + b * 24, &mut raw)?;
            host.unlock_stream();
            let pfx = u64::from_le_bytes(raw[0..8].try_into().unwrap_or([0; 8]));
            let off = u64::from_le_bytes(raw[8..16].try_into().unwrap_or([0; 8]));
            let slot = u32::from_le_bytes(raw[16..20].try_into().unwrap_or([0; 4]));
            Ok((pfx, off, slot))
        } else {
            let mut raw = [0u8; 16];
            host.read_stream(self.idx_off + b * 16, &mut raw)?;
            host.unlock_stream();
            let pfx = u64::from_le_bytes(raw[0..8].try_into().unwrap_or([0; 8]));
            let off = u64::from(u32::from_le_bytes(raw[8..12].try_into().unwrap_or([0; 4])));
            let slot = u32::from_le_bytes(raw[12..16].try_into().unwrap_or([0; 4]));
            Ok((pfx, off, slot))
        }
    }

    pub(crate) fn load_block<H: DictReadHost>(
        &self,
        host: &mut H,
        off: u64,
        slot_base: u32,
        buf: &mut Vec<u8>,
    ) -> Result<(DictBlockCursor, usize, usize), SiftError> {
        if off + 3 > self.dict_len {
            return Err(corrupt_dict(format!(
                "Block at {off} lies past the dictionary end {}.",
                self.dict_len
            )));
        }
        let mut lenbuf = [0u8; 2];
        host.read_stream(self.dict_off + off, &mut lenbuf)?;
        let len = u32::from(lenbuf[0]) | (u32::from(lenbuf[1]) << 8);
        if len < 4 || off + u64::from(len) > self.dict_len {
            return Err(corrupt_dict(format!("Block at {off} has length {len}.")));
        }
        buf.resize(len as usize, 0);
        host.read_stream(self.dict_off + off, buf)?;
        host.unlock_stream();
        let head = decode_block_head(buf, off)?;
        let cur = DictBlockCursor {
            left: head.left,
            packed: head.packed,
            pos2: head.pos2,
            fmt64: self.fmt64,
            fmt11: self.fmt11,
            post: head.post,
            slot: slot_base,
            term_len: 0,
        };
        Ok((cur, head.consumed, len as usize))
    }

    pub(crate) fn find_block<H: DictReadHost>(
        &mut self,
        host: &mut H,
        term: &[u8],
    ) -> Result<Option<u64>, SiftError> {
        let p = prefix8(term);
        let (rlo, rhi_root) = dict_root_range(&self.root, p);
        if rhi_root == 0 {
            return Ok(None);
        }
        let mut lo = (rlo as u64) * (SIFT_DICT_ROOT_FANOUT as u64);
        let mut hi = ((rhi_root as u64) * (SIFT_DICT_ROOT_FANOUT as u64)).min(self.nblocks);
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            if self.read_idx(host, mid)?.0 < p {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        let mut blo = lo.saturating_sub(1);
        let mut rhi = lo;
        if lo < self.nblocks && self.read_idx(host, lo)?.0 == p {
            let mut step = 1u64;
            let mut from = lo;
            while from + step < self.nblocks && self.read_idx(host, from + step)?.0 == p {
                from += step;
                step <<= 1;
            }
            rhi = from + 1;
            let mut upper = (from + step).min(self.nblocks);
            while rhi < upper {
                let mid = rhi + (upper - rhi) / 2;
                if self.read_idx(host, mid)?.0 == p {
                    rhi = mid + 1;
                } else {
                    upper = mid;
                }
            }
        }
        let bhi = self.refine_block_upper(host, lo, rhi, term)?;
        if bhi > lo {
            blo = bhi - 1;
        }
        if blo == 0 && lo == 0 && bhi == 0 {
            return Ok(None);
        }
        Ok(Some(blo))
    }

    fn refine_block_upper<H: DictReadHost>(
        &self,
        host: &mut H,
        mut lo: u64,
        mut hi: u64,
        term: &[u8],
    ) -> Result<u64, SiftError> {
        let mut scratch = Vec::new();
        let mut first = [0u8; SIFT_MAX_TERM_BYTES];
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let (_, boff, _) = self.read_idx(host, mid)?;
            let (mut cur, pos, blen) = self.load_block(host, boff, 0, &mut scratch)?;
            host.on_probe();
            let _ = decode_block_entry(&scratch[pos..blen], &mut cur, &mut first, false)?;
            match first[..cur.term_len].cmp(term) {
                Ordering::Greater => hi = mid,
                Ordering::Less | Ordering::Equal => lo = mid + 1,
            }
        }
        Ok(lo)
    }

    pub fn lookup<H: DictReadHost>(
        &mut self,
        host: &mut H,
        term: &[u8],
    ) -> Result<Option<DictEntryOut>, SiftError> {
        if self.nblocks == 0 {
            return Ok(None);
        }
        let Some(b) = self.find_block(host, term)? else {
            return Ok(None);
        };
        let (_, boff, slot_base) = self.read_idx(host, b)?;
        let mut buf = core::mem::take(&mut self.blk_buf);
        let res = (|| {
            let (mut cur, pos, blen) = self.load_block(host, boff, slot_base, &mut buf)?;
            let mut term_buf = [0u8; SIFT_MAX_TERM_BYTES];
            let (found, _consumed, meta, inline_rel) =
                lookup_in_block(&buf[pos..blen], &mut cur, &mut term_buf, term, self.slots)?;
            if !found {
                return Ok(None);
            }
            let slot = if self.slots && (meta.flags & SIFT_TERM_INLINE) == 0 {
                (cur.slot as i32) - 1
            } else {
                -1
            };
            Ok(Some(DictEntryOut {
                meta,
                ldf: meta.df,
                slot,
                inline_pos_abs: inline_rel.map(|o| pos + o),
            }))
        })();
        self.blk_buf = buf;
        res
    }

    pub fn samples<H, F>(
        &mut self,
        host: &mut H,
        max_samples: usize,
        mut visit: F,
    ) -> Result<(), SiftError>
    where
        H: DictReadHost,
        F: FnMut(&[u8], u64, u64) -> Result<(), SiftError>,
    {
        let every = self.nblocks.div_ceil(max_samples.max(1) as u64).max(1);
        let mut buf = Vec::new();
        let mut term_buf = [0u8; SIFT_MAX_TERM_BYTES];
        let mut b = 0u64;
        while b < self.nblocks {
            let (_, boff, slot_base) = self.read_idx(host, b)?;
            let (mut cur, pos, blen) = self.load_block(host, boff, slot_base, &mut buf)?;
            let first = b * (SIFT_DICT_BLOCK as u64);
            if let Some((meta, _)) =
                decode_block_entry(&buf[pos..blen], &mut cur, &mut term_buf, false)?
            {
                let post_off = if (meta.flags & SIFT_TERM_INLINE) != 0 {
                    cur.post
                } else {
                    meta.post_off
                };
                let cnt = (first + every * (SIFT_DICT_BLOCK as u64)).min(self.nterms) - first;
                visit(&term_buf[..cur.term_len], post_off, cnt)?;
            }
            b += every;
        }
        Ok(())
    }

    pub fn visit_block_matching<H, M, F>(
        &self,
        host: &mut H,
        block_id: u64,
        buf: &mut Vec<u8>,
        mut matches: M,
        mut visit: F,
    ) -> Result<bool, SiftError>
    where
        H: DictReadHost,
        M: FnMut(&[u8]) -> Result<bool, SiftError>,
        F: FnMut(&[u8], &DictEntryOut, &[u8]) -> Result<bool, SiftError>,
    {
        if block_id >= self.nblocks {
            return Ok(true);
        }
        let (_, boff, slot_base) = self.read_idx(host, block_id)?;
        let (mut cur, mut pos, blen) = self.load_block(host, boff, slot_base, buf)?;
        host.on_scan_block();
        host.check_interrupts()?;
        let mut term_buf = [0u8; SIFT_MAX_TERM_BYTES];
        while let Some((meta, consumed)) =
            decode_block_entry(&buf[pos..blen], &mut cur, &mut term_buf, true)?
        {
            let entry_base = pos;
            pos += consumed;
            let term = &term_buf[..cur.term_len];
            if !matches(term)? {
                continue;
            }
            let slot = if (meta.flags & SIFT_TERM_INLINE) == 0 {
                (cur.slot as i32) - 1
            } else {
                -1
            };
            let out = DictEntryOut {
                meta,
                ldf: meta.df,
                slot,
                inline_pos_abs: meta.inline_pos_off.map(|o| entry_base + o),
            };
            if !visit(term, &out, buf)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

/// Safe streaming dictionary iterator state.
#[derive(Debug)]
pub struct DictIterState {
    pub lo: Vec<u8>,
    pub off: u64,
    pub slot: u32,
    pub open: bool,
    pub blk_buf: Vec<u8>,
    pub pos: usize,
    pub blen: usize,
    pub cursor: DictBlockCursor,
    pub term_buf: [u8; SIFT_MAX_TERM_BYTES],
    pub term_len: usize,
}

impl DictIterState {
    pub fn open<H: DictReadHost>(
        dict: &mut DictReaderState,
        host: &mut H,
        lo: Option<&[u8]>,
    ) -> Result<Self, SiftError> {
        let mut it = Self {
            lo: Vec::new(),
            off: 0,
            slot: 0,
            open: false,
            blk_buf: Vec::new(),
            pos: 0,
            blen: 0,
            cursor: DictBlockCursor {
                left: 0,
                packed: false,
                pos2: false,
                fmt64: dict.fmt64,
                fmt11: dict.fmt11,
                post: 0,
                slot: 0,
                term_len: 0,
            },
            term_buf: [0; SIFT_MAX_TERM_BYTES],
            term_len: 0,
        };
        if dict.nblocks > 0 {
            let blk = match lo {
                Some(b) => dict.find_block(host, b)?.unwrap_or(0),
                None => 0,
            };
            let (_, boff, slot_base) = dict.read_idx(host, blk)?;
            host.unlock_stream();
            if let Some(b) = lo {
                if b.len() > SIFT_MAX_TERM_BYTES + 1 {
                    return Err(SiftError::Invariant {
                        msg: format!(
                            "sift: dictionary iterator lower bound {} exceeds {} bytes",
                            b.len(),
                            SIFT_MAX_TERM_BYTES + 1
                        ),
                    });
                }
                it.lo.extend_from_slice(b);
            }
            it.off = boff;
            it.slot = slot_base;
        }
        Ok(it)
    }

    pub fn next_skipping<H, S>(
        &mut self,
        dict: &mut DictReaderState,
        host: &mut H,
        hi: Option<&[u8]>,
        mut skip_fn: Option<S>,
    ) -> Result<Option<DictEntryOut>, SiftError>
    where
        H: DictReadHost,
        S: FnMut(&[u8]) -> Result<Option<Vec<u8>>, SiftError>,
    {
        let mut sought = false;
        loop {
            while self.open {
                let entry_base = self.pos;
                let Some((meta, consumed)) = decode_block_entry(
                    &self.blk_buf[self.pos..self.blen],
                    &mut self.cursor,
                    &mut self.term_buf,
                    true,
                )?
                else {
                    break;
                };
                self.pos += consumed;
                self.term_len = self.cursor.term_len;
                let term = &self.term_buf[..self.term_len];
                if !self.lo.is_empty() && term.cmp(self.lo.as_slice()) == Ordering::Less {
                    continue;
                }
                if let Some(hi_b) = hi
                    && term.cmp(hi_b) != Ordering::Less
                {
                    return Ok(None);
                }
                if let Some(ref mut sf) = skip_fn
                    && let Some(next_lo) = sf(term)?
                {
                    if next_lo.is_empty() {
                        return Ok(None);
                    }
                    if next_lo.len() > SIFT_MAX_TERM_BYTES + 1 {
                        return Err(SiftError::Invariant {
                            msg: format!(
                                "sift: dictionary iterator skip bound {} exceeds {} bytes",
                                next_lo.len(),
                                SIFT_MAX_TERM_BYTES + 1
                            ),
                        });
                    }
                    self.lo = next_lo;
                    sought = true;
                    continue;
                }
                let slot = if (meta.flags & SIFT_TERM_INLINE) == 0 {
                    (self.cursor.slot as i32) - 1
                } else {
                    -1
                };
                return Ok(Some(DictEntryOut {
                    meta,
                    ldf: meta.df,
                    slot,
                    inline_pos_abs: meta.inline_pos_off.map(|o| entry_base + o),
                }));
            }
            if self.off >= dict.dict_len {
                return Ok(None);
            }
            if self.open {
                self.slot = self.cursor.slot;
            }
            if sought {
                let blk = dict.find_block(host, &self.lo)?.unwrap_or(0);
                let (_, boff, slot_base) = dict.read_idx(host, blk)?;
                if boff > self.off {
                    self.off = boff;
                    self.slot = slot_base;
                }
                sought = false;
            }
            let (cur, pos, blen) = dict.load_block(host, self.off, self.slot, &mut self.blk_buf)?;
            self.cursor = cur;
            self.pos = pos;
            self.blen = blen;
            self.off += blen as u64;
            self.open = true;
            host.on_scan_block();
            host.check_interrupts()?;
        }
    }
}

/// Safe term-matcher state (`SiftTermMatcher`).
#[derive(Clone, Debug)]
pub struct TermMatcherState {
    pub lo: Vec<u8>,
    pub hi: Option<Vec<u8>>,
    pub field: u8,
    pub skips: bool,
    pub skip_buf: [u8; SIFT_MAX_TERM_BYTES + 1],
}

impl TermMatcherState {
    /// Builds term-range bounds for a query leaf (`raw_prefix` supplies host-computed
    /// fuzzy first-character or regex prefix bytes when `kind` is `SQ_FUZZY`/`SQ_REGEX`).
    pub fn new(
        kind: i32,
        text: &[u8],
        field_num: u8,
        raw_prefix: &[u8],
    ) -> Result<Self, SiftError> {
        let mut lo: Vec<u8>;
        match kind {
            SQ_TERM => {
                let mut hi = Vec::with_capacity(text.len() + 1);
                hi.extend_from_slice(text);
                hi.push(0);
                return Ok(Self {
                    lo: text.to_vec(),
                    hi: Some(hi),
                    field: 0,
                    skips: false,
                    skip_buf: [0; SIFT_MAX_TERM_BYTES + 1],
                });
            }
            SQ_PREFIX => {
                let n = text.len().min(SIFT_TERM_HEAD - 4);
                lo = text[..n].to_vec();
            }
            SQ_WILDCARD => {
                let mut out = vec![0u8; text.len() + 1];
                let n = dict_wildcard_prefix_into(text, &mut out);
                out.truncate(n);
                lo = out;
            }
            SQ_FUZZY | SQ_REGEX => {
                lo = raw_prefix.to_vec();
            }
            _ => {
                return Err(SiftError::Invariant {
                    msg: format!("sift: query node kind {kind} has no term matcher"),
                });
            }
        }
        let skips = kind == SQ_FUZZY;
        if field_num != 0 {
            let fbyte = SIFT_FIELD_BASE.wrapping_add(field_num - 1);
            let mut lit = Vec::with_capacity(lo.len() + 2);
            lit.push(fbyte);
            lit.extend_from_slice(&lo);
            let mut hi_buf = vec![0u8; lit.len()];
            let hi = dict_prefix_successor_into(&lit, &mut hi_buf).map(|n| {
                hi_buf.truncate(n);
                hi_buf
            });
            if lo.is_empty() {
                lit.push(b' ');
            }
            return Ok(Self {
                lo: lit,
                hi,
                field: fbyte,
                skips,
                skip_buf: [0; SIFT_MAX_TERM_BYTES + 1],
            });
        }
        let hi = if !lo.is_empty() {
            let mut hi_buf = vec![0u8; lo.len()];
            dict_prefix_successor_into(&lo, &mut hi_buf).map(|n| {
                hi_buf.truncate(n);
                hi_buf
            })
        } else {
            None
        };
        if lo.is_empty() {
            lo.push(b' ');
        }
        Ok(Self {
            lo,
            hi,
            field: 0,
            skips,
            skip_buf: [0; SIFT_MAX_TERM_BYTES + 1],
        })
    }

    /// Strips optional field byte and rejects synthetic terms (`byte < b' '`).
    pub fn strip_for_match<'a>(&self, term: &'a [u8]) -> Option<&'a [u8]> {
        let s = if self.field != 0 {
            if term.len() < 2 || term[0] != self.field {
                return None;
            }
            &term[1..]
        } else {
            term
        };
        if s.is_empty() || s[0] < b' ' {
            None
        } else {
            Some(s)
        }
    }

    /// Computes the skip target after `dead_prefix` bytes of the unprefixed term.
    pub fn finish_skip(&mut self, term: &[u8], dead: usize) -> Option<&[u8]> {
        if dead == 0 {
            return None;
        }
        let skip = usize::from(self.field != 0);
        let n = dead + skip;
        if n > term.len() {
            return None;
        }
        dict_prefix_successor_into(&term[..n], &mut self.skip_buf).map(|len| &self.skip_buf[..len])
    }
}
