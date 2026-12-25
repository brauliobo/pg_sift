#![forbid(unsafe_code)]

//! Format 1 unit records (`COLU`/`COLK`) and `DLTA` / `WBUFKEY` write buffers.

use sift_abi::align::align4;
use sift_abi::align::align8;
use sift_host::{BlockNo, SiftError};

use crate::enc::{SIFT_COL_UNIT_MAX_ROWS, get_bits_le, put_bits_le};
use crate::wire::{
    MAX_HEAP_TUPLES_PER_PAGE, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SiftKey, SiftLanePageHead,
    WireCursor, corrupt_data, sift_key_block, sift_key_make, sift_key_offset,
};

// ============================================================================
// Unit Records (`COLU` superblock-cut & `COLK` key-cut + `COLK_TABFIRST`)
// ============================================================================

pub const COLU_MAGIC: u32 = 0x554C_4F43;
pub const COLK_MAGIC: u32 = 0x4B4C_4F43;
pub const COLK_TABFIRST: u32 = 1u32 << 24;

/// Decoded Format 1 unit record (`COLU` or `COLK`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct F1UnitRecord {
    pub keyed: bool,
    pub tabfirst: bool,
    pub keys: Vec<SiftKey>,
    /// One optional encoded chunk per schema column (`None` = all-NULL absent column).
    pub chunks: Vec<Option<Vec<u8>>>,
}

#[inline]
fn bit_width_u32(v: u32) -> u32 {
    if v == 0 { 0 } else { 32 - v.leading_zeros() }
}

/// Encodes a superblock-cut (`COLU`) unit record. `keys` must be strictly ascending inside `sb`.
pub fn encode_colu_unit(
    sb: u32,
    keys: &[SiftKey],
    chunks: &[Option<Vec<u8>>],
) -> Result<Vec<u8>, SiftError> {
    if keys.len() > SIFT_COL_UNIT_MAX_ROWS {
        return Err(SiftError::limit(
            "COLU unit exceeds SIFT_COL_UNIT_MAX_ROWS",
            "Split into multiple units.",
        ));
    }
    let mut pagemask = [0u64; SIFT_PAGEMASK_WORDS];
    let mut rowstart: Vec<u32> = vec![0];
    let mut maxoff: Vec<u16> = Vec::new();
    let mut sparse: Vec<u8> = Vec::new();

    let mut i = 0usize;
    while i < keys.len() {
        let blk = sift_key_block(keys[i]);
        if blk >> 8 != sb {
            return Err(SiftError::InvalidParam {
                msg: format!("COLU key block {blk} does not belong to superblock {sb}"),
            });
        }
        let pg = (blk & 0xFF) as usize;
        pagemask[pg / 64] |= 1u64 << (pg % 64);
        let start_i = i;
        let mut max_o = 0u16;
        while i < keys.len() && sift_key_block(keys[i]) == blk {
            let off =
                check_page_key_offset(keys, i, start_i, "COLU keys must be strictly ascending")?;
            max_o = max_o.max(off);
            i += 1;
        }
        let cnt = (i - start_i) as u16;
        rowstart.push(i as u32);
        maxoff.push(max_o);
        if max_o != cnt {
            let nb = (max_o as usize).div_ceil(8);
            let s0 = sparse.len();
            sparse.resize(s0 + nb, 0);
            for &k in &keys[start_i..i] {
                let o = (sift_key_offset(k) - 1) as usize;
                sparse[s0 + o / 8] |= 1u8 << (o % 8);
            }
        }
    }

    let npages = maxoff.len() as u32;
    let mut out = Vec::new();
    out.extend_from_slice(&COLU_MAGIC.to_le_bytes());
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    out.extend_from_slice(&npages.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for w in &pagemask {
        out.extend_from_slice(&w.to_le_bytes());
    }
    for &rs in &rowstart {
        out.extend_from_slice(&rs.to_le_bytes());
    }
    for &mo in &maxoff {
        out.extend_from_slice(&mo.to_le_bytes());
    }
    out.extend_from_slice(&sparse);
    out.resize(align4(out.len()), 0);

    let tab_pos = out.len();
    out.resize(tab_pos + chunks.len() * 8, 0);
    append_unit_chunks(&mut out, tab_pos, chunks);
    Ok(out)
}

fn check_page_key_offset(
    keys: &[SiftKey],
    i: usize,
    start: usize,
    order_msg: &str,
) -> Result<u16, SiftError> {
    let off = sift_key_offset(keys[i]);
    if off == 0 || off > MAX_HEAP_TUPLES_PER_PAGE {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid heap offset {off}"),
        });
    }
    if i > start && keys[i] <= keys[i - 1] {
        return Err(SiftError::InvalidParam {
            msg: order_msg.to_owned(),
        });
    }
    Ok(off)
}

fn append_unit_chunks(out: &mut Vec<u8>, tab_pos: usize, chunks: &[Option<Vec<u8>>]) {
    let mut offs = vec![0u32; chunks.len()];
    let mut lens = vec![0u32; chunks.len()];
    for (c, ch) in chunks.iter().enumerate() {
        if let Some(data) = ch {
            out.resize(align8(out.len()), 0);
            offs[c] = out.len() as u32;
            lens[c] = data.len() as u32;
            out.extend_from_slice(data);
        }
    }
    out.resize(align8(out.len()), 0);
    for c in 0..chunks.len() {
        out[tab_pos + c * 4..tab_pos + c * 4 + 4].copy_from_slice(&offs[c].to_le_bytes());
        let lp = tab_pos + chunks.len() * 4 + c * 4;
        out[lp..lp + 4].copy_from_slice(&lens[c].to_le_bytes());
    }
}

/// Encodes a key-cut (`COLK`) unit record, optionally placing the chunk table first
/// (`tabfirst = true`, column format minor 34).
pub fn encode_colk_unit(
    keys: &[SiftKey],
    chunks: &[Option<Vec<u8>>],
    tabfirst: bool,
) -> Result<Vec<u8>, SiftError> {
    if keys.len() > SIFT_COL_UNIT_MAX_ROWS {
        return Err(SiftError::limit(
            "COLK unit exceeds SIFT_COL_UNIT_MAX_ROWS",
            "Split into multiple units.",
        ));
    }
    let mut blocks: Vec<u32> = Vec::new();
    let mut counts: Vec<u32> = Vec::new();
    let mut offs0: Vec<u32> = Vec::with_capacity(keys.len());
    let mut i = 0usize;
    while i < keys.len() {
        let blk = sift_key_block(keys[i]);
        if let Some(&prev_blk) = blocks.last()
            && blk <= prev_blk
        {
            return Err(SiftError::InvalidParam {
                msg: "COLK keys must be sorted by ascending block/offset".to_owned(),
            });
        }
        blocks.push(blk);
        let start = i;
        while i < keys.len() && sift_key_block(keys[i]) == blk {
            let off = check_page_key_offset(
                keys,
                i,
                start,
                "COLK page offsets must be strictly ascending",
            )?;
            offs0.push(u32::from(off - 1));
            i += 1;
        }
        counts.push((i - start - 1) as u32);
    }
    let np = blocks.len();
    let mut deltas = Vec::with_capacity(np.saturating_sub(1));
    for w in blocks.windows(2) {
        deltas.push(w[1] - w[0] - 1);
    }
    let bwd = deltas.iter().copied().map(bit_width_u32).max().unwrap_or(0);
    let bwc = counts.iter().copied().map(bit_width_u32).max().unwrap_or(0);
    let bwo = offs0.iter().copied().map(bit_width_u32).max().unwrap_or(0);
    let widths = bwd | (bwc << 8) | (bwo << 16) | if tabfirst { COLK_TABFIRST } else { 0 };
    let blk0 = blocks.first().copied().unwrap_or(0);
    let blk1 = blocks.last().copied().unwrap_or(0);

    let mut dir_body = Vec::new();
    let pack_arr = |dst: &mut Vec<u8>, vals: &[u32], bw: u32| {
        let nbytes = (vals.len() * bw as usize).div_ceil(8);
        let s0 = dst.len();
        dst.resize(s0 + nbytes, 0);
        for (idx, &v) in vals.iter().enumerate() {
            put_bits_le(&mut dst[s0..], idx * bw as usize, u64::from(v), bw as usize);
        }
    };
    pack_arr(&mut dir_body, &deltas, bwd);
    pack_arr(&mut dir_body, &counts, bwc);
    pack_arr(&mut dir_body, &offs0, bwo);

    let mut out = Vec::new();
    out.extend_from_slice(&COLK_MAGIC.to_le_bytes());
    out.extend_from_slice(&(keys.len() as u32).to_le_bytes());
    out.extend_from_slice(&(np as u32).to_le_bytes());
    out.extend_from_slice(&widths.to_le_bytes());
    out.extend_from_slice(&blk0.to_le_bytes());
    out.extend_from_slice(&blk1.to_le_bytes());

    let tab_pos = if tabfirst {
        let p = out.len();
        out.resize(p + chunks.len() * 8, 0);
        out.extend_from_slice(&dir_body);
        p
    } else {
        out.extend_from_slice(&dir_body);
        out.resize(align4(out.len()), 0);
        let p = out.len();
        out.resize(p + chunks.len() * 8, 0);
        p
    };

    append_unit_chunks(&mut out, tab_pos, chunks);
    Ok(out)
}

/// Parses either a `COLU` or `COLK` unit record and validates every offset/length.
pub fn decode_f1_unit(bytes: &[u8], ncols: usize, sb: u32) -> Result<F1UnitRecord, SiftError> {
    if bytes.len() < 24 {
        return Err(corrupt_data("F1 unit record truncated"));
    }
    let mut c = WireCursor::new(bytes);
    let magic = c.read_u32()?;
    match magic {
        COLU_MAGIC => {
            let nrows = c.read_u32()? as usize;
            let npages = c.read_u32()? as usize;
            let _pad = c.read_u32()?;
            if nrows > SIFT_COL_UNIT_MAX_ROWS || npages > SIFT_SB_PAGES {
                return Err(corrupt_data("COLU header counts out of range"));
            }
            let mut pagemask = [0u64; SIFT_PAGEMASK_WORDS];
            for w in &mut pagemask {
                *w = c.read_u64()?;
            }
            let mut page_nums = Vec::with_capacity(npages);
            for (w_idx, &w) in pagemask.iter().enumerate() {
                let mut m = w;
                while m != 0 {
                    let b = m.trailing_zeros() as usize;
                    page_nums.push((w_idx * 64 + b) as u32);
                    m &= m - 1;
                }
            }
            if page_nums.len() != npages {
                return Err(corrupt_data("COLU pagemask popcount != npages"));
            }
            let mut rowstart = Vec::with_capacity(npages + 1);
            for _ in 0..=npages {
                rowstart.push(c.read_u32()? as usize);
            }
            if rowstart[0] != 0 || rowstart[npages] != nrows {
                return Err(corrupt_data("COLU rowstart bounds mismatch"));
            }
            let mut maxoff = Vec::with_capacity(npages);
            for _ in 0..npages {
                maxoff.push(c.read_u16()?);
            }
            let mut keys = Vec::with_capacity(nrows);
            for p in 0..npages {
                if rowstart[p + 1] <= rowstart[p] {
                    return Err(corrupt_data("COLU empty page in rowstart"));
                }
                let cnt = rowstart[p + 1] - rowstart[p];
                let mo = maxoff[p];
                if usize::from(mo) < cnt || mo > MAX_HEAP_TUPLES_PER_PAGE {
                    return Err(corrupt_data("COLU maxoff out of bounds"));
                }
                let blk = (sb << 8) + page_nums[p];
                if usize::from(mo) == cnt {
                    for o in 1..=mo {
                        keys.push(sift_key_make(blk, o));
                    }
                } else {
                    let nb = usize::from(mo).div_ceil(8);
                    let bm = c.read_bytes(nb)?;
                    let mut found = 0usize;
                    for o in 1..=mo {
                        let bit = (o - 1) as usize;
                        if ((bm[bit / 8] >> (bit % 8)) & 1) != 0 {
                            keys.push(sift_key_make(blk, o));
                            found += 1;
                        }
                    }
                    if found != cnt {
                        return Err(corrupt_data("COLU sparse bitmap popcount mismatch"));
                    }
                }
            }
            c.align(4)?;
            let chunks = read_chunk_table(&mut c, bytes, ncols)?;
            Ok(F1UnitRecord {
                keyed: false,
                tabfirst: false,
                keys,
                chunks,
            })
        }
        COLK_MAGIC => {
            let nrows = c.read_u32()? as usize;
            let np = c.read_u32()? as usize;
            let widths = c.read_u32()?;
            let blk0 = c.read_u32()?;
            let blk1 = c.read_u32()?;
            let bwd = (widths & 0xFF) as usize;
            let bwc = ((widths >> 8) & 0xFF) as usize;
            let bwo = ((widths >> 16) & 0xFF) as usize;
            let tabfirst = (widths & COLK_TABFIRST) != 0;
            if nrows > SIFT_COL_UNIT_MAX_ROWS || np > nrows || bwd > 32 || bwc > 32 || bwo > 16 {
                return Err(corrupt_data("COLK header out of bounds"));
            }
            let chunks = if tabfirst {
                Some(read_chunk_table(&mut c, bytes, ncols)?)
            } else {
                None
            };
            let dbytes = (np.saturating_sub(1) * bwd).div_ceil(8);
            let cbytes = (np * bwc).div_ceil(8);
            let obytes = (nrows * bwo).div_ceil(8);
            let dbuf = c.read_bytes(dbytes)?;
            let cbuf = c.read_bytes(cbytes)?;
            let obuf = c.read_bytes(obytes)?;

            let mut keys = Vec::with_capacity(nrows);
            let mut blk = u64::from(blk0);
            let mut row = 0usize;
            for q in 0..np {
                let cnt = get_bits_le(cbuf, q * bwc, bwc) as usize + 1;
                if row + cnt > nrows {
                    return Err(corrupt_data("COLK page row counts overflow nrows"));
                }
                let mut prev_o = 0u32;
                for k in 0..cnt {
                    let o0 = get_bits_le(obuf, (row + k) * bwo, bwo) as u32;
                    if o0 >= u32::from(MAX_HEAP_TUPLES_PER_PAGE) || (k > 0 && o0 <= prev_o) {
                        return Err(corrupt_data("COLK page offsets invalid or unsorted"));
                    }
                    keys.push(sift_key_make(blk as u32, (o0 + 1) as u16));
                    prev_o = o0;
                }
                row += cnt;
                if q + 1 < np {
                    let d = get_bits_le(dbuf, q * bwd, bwd);
                    blk = blk
                        .checked_add(d + 1)
                        .ok_or_else(|| corrupt_data("COLK block overflow"))?;
                }
            }
            if row != nrows || (np > 0 && blk as u32 != blk1) {
                return Err(corrupt_data("COLK end block/row mismatch"));
            }
            let chunks = match chunks {
                Some(ch) => ch,
                None => {
                    c.align(4)?;
                    read_chunk_table(&mut c, bytes, ncols)?
                }
            };
            Ok(F1UnitRecord {
                keyed: true,
                tabfirst,
                keys,
                chunks,
            })
        }
        _ => Err(corrupt_data(format!("unknown F1 unit magic 0x{magic:08x}"))),
    }
}

fn read_chunk_table(
    c: &mut WireCursor<'_>,
    full: &[u8],
    ncols: usize,
) -> Result<Vec<Option<Vec<u8>>>, SiftError> {
    let mut offs = Vec::with_capacity(ncols);
    let mut lens = Vec::with_capacity(ncols);
    for _ in 0..ncols {
        offs.push(c.read_u32()? as usize);
    }
    for _ in 0..ncols {
        lens.push(c.read_u32()? as usize);
    }
    let mut chunks = Vec::with_capacity(ncols);
    for i in 0..ncols {
        if lens[i] == 0 {
            chunks.push(None);
        } else {
            let end = offs[i]
                .checked_add(lens[i])
                .ok_or_else(|| corrupt_data("unit chunk offset overflow"))?;
            let slice = full
                .get(offs[i]..end)
                .ok_or_else(|| corrupt_data("unit chunk lies outside record"))?;
            chunks.push(Some(slice.to_vec()));
        }
    }
    Ok(chunks)
}

// ============================================================================
// F1 Table `DLTA` Write Buffer (`src/table/f1/table.h`) & `WBUFKEY` (minor 55)
// ============================================================================

/// `DLTA` magic for Format 1 `sift_table` write buffers (`0x444C5441`).
pub const SIFT_TBL_WBUF_MAGIC: u32 = 0x444C_5441;
pub const SIFT_TBL_MAX_WBUF_PAGES: usize = 1024;
pub const SIFT_TBL_ROW_MAX_INLINE: usize = 4096;

pub const SIFT_TBL_PAGE_SEALED: u16 = 0x0001;
pub const SIFT_TBL_PAGE_OVFDATA: u16 = 0x0100;
pub const SIFT_TBL_PAGE_TAIL: u16 = 0x0200;

pub const SIFT_TBL_REC_DEAD: u16 = 0x0001;
pub const SIFT_TBL_REC_SPEC: u16 = 0x0002;
pub const SIFT_TBL_REC_OVF: u16 = 0x0004;

/// Format 1 `sift_table` `DLTA` write-buffer header (`SiftTblWbufHdr`).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DltaWbufHeader {
    pub flags: u32,
    pub vbase: u64,
    pub vcap: u32,
    pub pages: Vec<BlockNo>,
}

impl DltaWbufHeader {
    pub fn encode(&self) -> Result<Vec<u8>, SiftError> {
        if self.pages.len() > SIFT_TBL_MAX_WBUF_PAGES {
            return Err(SiftError::limit(
                "DLTA write buffer exceeds 1024 pages",
                "Close and promote the write buffer.",
            ));
        }
        let mut out = Vec::with_capacity(24 + SIFT_TBL_MAX_WBUF_PAGES * 4);
        out.extend_from_slice(&SIFT_TBL_WBUF_MAGIC.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&self.vbase.to_le_bytes());
        out.extend_from_slice(&self.vcap.to_le_bytes());
        out.extend_from_slice(&(self.pages.len() as u32).to_le_bytes());
        for &p in &self.pages {
            out.extend_from_slice(&p.as_u32().to_le_bytes());
        }
        for _ in self.pages.len()..SIFT_TBL_MAX_WBUF_PAGES {
            out.extend_from_slice(&BlockNo::INVALID.as_u32().to_le_bytes());
        }
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        let mut c =
            WireCursor::open_with_magic(bytes, 24, SIFT_TBL_WBUF_MAGIC, "DLTA wbuf", false)?;
        let flags = c.read_u32()?;
        let vbase = c.read_u64()?;
        let vcap = c.read_u32()?;
        let npages = c.read_u32()? as usize;
        if npages > SIFT_TBL_MAX_WBUF_PAGES || c.remaining() < npages * 4 {
            return Err(corrupt_data(format!("DLTA wbuf npages={npages} invalid")));
        }
        let mut pages = Vec::with_capacity(npages);
        for _ in 0..npages {
            pages.push(BlockNo::new(c.read_u32()?));
        }
        Ok(Self {
            flags,
            vbase,
            vcap,
            pages,
        })
    }
}

/// Format 1 `DLTA` row record (`SiftTblRec`, 24-byte header + inline payload).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DltaRowRec {
    pub len: u32,
    pub xmin: u32,
    pub cmin: u32,
    pub flags: u16,
    pub aux: u32,
    pub token: u32,
    pub payload: Vec<u8>,
}

impl DltaRowRec {
    pub fn encode(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.len.to_le_bytes());
        out.extend_from_slice(&self.xmin.to_le_bytes());
        out.extend_from_slice(&self.cmin.to_le_bytes());
        out.extend_from_slice(&self.flags.to_le_bytes());
        out.extend_from_slice(&(self.payload.len() as u16).to_le_bytes());
        out.extend_from_slice(&self.aux.to_le_bytes());
        out.extend_from_slice(&self.token.to_le_bytes());
        out.extend_from_slice(&self.payload);
        let pad = align8(24 + self.payload.len()) - (24 + self.payload.len());
        out.resize(out.len() + pad, 0);
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < 24 {
            return Err(corrupt_data("DLTA row record truncated"));
        }
        let mut c = WireCursor::new(bytes);
        let len = c.read_u32()?;
        let xmin = c.read_u32()?;
        let cmin = c.read_u32()?;
        let flags = c.read_u16()?;
        let inline_len = usize::from(c.read_u16()?);
        let aux = c.read_u32()?;
        let token = c.read_u32()?;
        let payload = c.read_bytes(inline_len)?.to_vec();
        Ok(Self {
            len,
            xmin,
            cmin,
            flags,
            aux,
            token,
            payload,
        })
    }
}

/// Format 1 `sift_col` `WBUFKEY` (minor 55) page header with per-page key range.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ColWbufKeyPageHead {
    pub base: SiftLanePageHead,
    pub kmin: i64,
    pub kmax: i64,
}

impl ColWbufKeyPageHead {
    pub const WIRE_SIZE: usize = 24;

    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        let mut v = Vec::with_capacity(Self::WIRE_SIZE);
        self.base.encode(&mut v);
        v.extend_from_slice(&self.kmin.to_le_bytes());
        v.extend_from_slice(&self.kmax.to_le_bytes());
        let mut out = [0u8; Self::WIRE_SIZE];
        out.copy_from_slice(&v);
        out
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, SiftError> {
        if bytes.len() < Self::WIRE_SIZE {
            return Err(corrupt_data("WBUFKEY page head truncated"));
        }
        let base = SiftLanePageHead::decode(&bytes[..8])?;
        let mut c = WireCursor::new(&bytes[8..]);
        Ok(Self {
            base,
            kmin: c.read_i64()?,
            kmax: c.read_i64()?,
        })
    }
}
