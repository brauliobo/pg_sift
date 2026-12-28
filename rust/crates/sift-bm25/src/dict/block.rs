//! Safe slice-based dictionary block decoder, geometry validator, root-range
//! search, prefix successor, and wildcard-prefix extraction (`src/bm25/dict/dict.c`).

use crate::varint::align4;
use core::cmp::Ordering;

use sift_host::SiftError;

use crate::SIFT_MAX_TERM_BYTES;
use crate::dict::{
    SIFT_DICT_BLOCK, SIFT_DICT_PACKED, SIFT_DICT_POS2, SIFT_DICT_ROOT_FANOUT, SIFT_INLINE_MAX,
    SIFT_TERM_ALL_TF1, SIFT_TERM_BMW128, SIFT_TERM_FMT11, SIFT_TERM_INLINE, SIFT_TERM_POS,
    SIFT_TERM_POS2, SIFT_TERM_POS64, dict_unpack_key,
};
use crate::varint::get_varint_n;

#[inline]
fn corrupt_dict(detail: String) -> SiftError {
    SiftError::corrupt_index("sift dictionary is corrupted").with_detail(detail)
}

#[inline]
fn get_v64(data: &[u8]) -> Result<(u64, usize), SiftError> {
    get_varint_n(data)
        .ok_or_else(|| corrupt_dict("Truncated varint in a dictionary block.".to_owned()))
}

#[inline]
fn get_v32(data: &[u8]) -> Result<(u32, usize), SiftError> {
    let (v, n) = get_v64(data)?;
    u32::try_from(v)
        .map(|u| (u, n))
        .map_err(|_| corrupt_dict(format!("Dictionary value {v} is past 32 bits.")))
}

#[derive(Debug)]
pub struct ValidateDictGeometryArgs {
    pub dict_off: u64,
    pub dict_len: u64,
    pub idx_off: u64,
    pub idx_len: u64,
    pub root_off: u64,
    pub nroot: u32,
    pub nterms: u64,
    pub fmt64: bool,
}
/// Validates dictionary section geometry on open, returning `nblocks`.
pub fn validate_dict_geometry(
    ValidateDictGeometryArgs {
        dict_off,
        dict_len,
        idx_off,
        idx_len,
        root_off,
        nroot,
        nterms,
        fmt64,
    }: ValidateDictGeometryArgs,
) -> Result<u64, SiftError> {
    let ent_sz: u64 = if fmt64 { 24 } else { 16 };
    let nblocks = idx_len / ent_sz;
    let expect_nroot = nblocks.div_ceil(SIFT_DICT_ROOT_FANOUT as u64);
    let expect_nblocks = nterms.div_ceil(SIFT_DICT_BLOCK as u64);
    if !idx_len.is_multiple_of(ent_sz)
        || idx_off != dict_off + dict_len
        || root_off != idx_off + idx_len
        || u64::from(nroot) != expect_nroot
        || nblocks != expect_nblocks
    {
        return Err(corrupt_dict(format!(
            "Sections DICT {dict_off}+{dict_len}, DICTIDX {idx_off}+{idx_len}, root {root_off} ({nroot}) for {nterms} terms."
        )));
    }
    Ok(nblocks)
}

/// Decoded header of a front-coded dictionary block.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub(crate) struct DictBlockHead {
    pub left: i32,
    pub packed: bool,
    pub pos2: bool,
    pub post: u64,
    pub consumed: usize,
}

/// Parses a dictionary block header from `buf`.
pub(crate) fn decode_block_head(buf: &[u8], off: u64) -> Result<DictBlockHead, SiftError> {
    if buf.len() < 4 {
        return Err(corrupt_dict(format!(
            "Block at {off} has length {}.",
            buf.len()
        )));
    }
    let b2 = buf[2];
    let (post, used) = get_v64(&buf[3..])?;
    let left = i32::from(b2 & !(SIFT_DICT_PACKED | SIFT_DICT_POS2));
    if left < 1 || (left as usize) > SIFT_DICT_BLOCK {
        return Err(corrupt_dict(format!("Block at {off} holds {left} terms.")));
    }
    Ok(DictBlockHead {
        left,
        packed: (b2 & SIFT_DICT_PACKED) != 0,
        pos2: (b2 & SIFT_DICT_POS2) != 0,
        post,
        consumed: 3 + used,
    })
}

/// Decoded dictionary term entry (referencing inline position slice by `(offset, len)` inside block).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct DecodedTermMeta {
    pub df: u32,
    pub post_off: u64,
    pub post_len: u64,
    pub codec_len: u64,
    pub nnib: u32,
    pub pos_len: u64,
    pub inline_pos_off: Option<usize>,
    pub inline_keys: [u64; SIFT_INLINE_MAX],
    pub inline_tf: [u8; SIFT_INLINE_MAX],
    pub flags: u8,
    pub max_bound: u8,
}

/// Cursor state for stepping through a single front-coded dictionary block.
#[derive(Copy, Clone, Debug)]
pub struct DictBlockCursor {
    pub left: i32,
    pub packed: bool,
    pub pos2: bool,
    pub fmt64: bool,
    pub fmt11: bool,
    pub post: u64,
    pub slot: u32,
    pub term_len: usize,
}

/// Decodes one entry from `rem` (remaining bytes of block), updating `cur` and `term_buf`.
/// Returns `Ok(None)` when exhausted, or `Ok(Some((meta, consumed_bytes)))`.
pub(crate) fn decode_block_entry(
    rem: &[u8],
    cur: &mut DictBlockCursor,
    term_buf: &mut [u8; SIFT_MAX_TERM_BYTES],
    slots: bool,
) -> Result<Option<(DecodedTermMeta, usize)>, SiftError> {
    if cur.left == 0 {
        if !rem.is_empty() {
            return Err(corrupt_dict(format!(
                "Dictionary block has {} trailing bytes.",
                rem.len()
            )));
        }
        return Ok(None);
    }
    cur.left -= 1;
    if rem.len() < 2 {
        return Err(corrupt_dict("Truncated dictionary entry.".to_owned()));
    }
    let mut pos = 0usize;
    let (shared, suffix) = if cur.packed {
        let b0 = rem[pos];
        pos += 1;
        let mut sh = usize::from(b0 & 15);
        let mut sf = usize::from(b0 >> 4) + 1;
        if sh == 15 && pos < rem.len() {
            sh = usize::from(rem[pos]);
            pos += 1;
        }
        if sf == 16 && pos < rem.len() {
            sf = usize::from(rem[pos]) + 1;
            pos += 1;
        }
        (sh, sf)
    } else {
        let sh = usize::from(rem[0]);
        let sf = usize::from(rem[1]);
        pos = 2;
        (sh, sf)
    };
    if shared > cur.term_len
        || shared + suffix > SIFT_MAX_TERM_BYTES
        || suffix == 0
        || rem.len() - pos < suffix + 2
    {
        return Err(corrupt_dict(format!(
            "Dictionary entry with prefix {shared} and suffix {suffix} after a term of {} bytes.",
            cur.term_len
        )));
    }
    term_buf[shared..shared + suffix].copy_from_slice(&rem[pos..pos + suffix]);
    pos += suffix;
    cur.term_len = shared + suffix;

    let mut info = DecodedTermMeta::default();
    if cur.packed {
        let b = rem[pos];
        pos += 1;
        info.flags = b & 15;
        info.df = u32::from(b >> 4);
        if info.df == 15 {
            let (v, u) = get_v64(&rem[pos..])?;
            pos += u;
            if v > u64::from(u32::MAX - 15) {
                return Err(corrupt_dict(format!("Dictionary df {v} is past 32 bits.")));
            }
            info.df += v as u32;
        }
        if info.df == 0 || pos >= rem.len() {
            return Err(corrupt_dict("Truncated dictionary entry.".to_owned()));
        }
        info.max_bound = rem[pos];
        pos += 1;
    } else {
        let (df, u) = get_v32(&rem[pos..])?;
        pos += u;
        info.df = df;
        if info.df == 0 || rem.len() - pos < 2 {
            return Err(corrupt_dict("Truncated dictionary entry.".to_owned()));
        }
        info.flags = rem[pos];
        info.max_bound = rem[pos + 1];
        pos += 2;
    }

    if (info.flags & SIFT_TERM_INLINE) != 0 {
        if info.df < 1 || (info.df as usize) > SIFT_INLINE_MAX {
            return Err(corrupt_dict(format!(
                "Inline term with df {} and flags {}.",
                info.df, info.flags
            )));
        }
        let (first, u1) = get_v64(&rem[pos..])?;
        pos += u1;
        info.inline_keys[0] = if cur.packed {
            dict_unpack_key(first)
        } else {
            first
        };
        if info.df > 1 {
            let (v, u2) = get_v64(&rem[pos..])?;
            pos += u2;
            info.inline_keys[1] = if cur.packed {
                dict_unpack_key(first + v)
            } else {
                info.inline_keys[0] + v
            };
        }
        if (info.flags & SIFT_TERM_ALL_TF1) != 0 {
            for slot in info.inline_tf.iter_mut().take(info.df as usize) {
                *slot = 1;
            }
        } else {
            let df_u = info.df as usize;
            if rem.len() - pos < df_u {
                return Err(corrupt_dict("Truncated inline postings.".to_owned()));
            }
            info.inline_tf[..df_u].copy_from_slice(&rem[pos..pos + df_u]);
            pos += df_u;
        }
        if (info.flags & SIFT_TERM_POS) != 0 {
            let (v, u3) = get_v64(&rem[pos..])?;
            pos += u3;
            if v == 0 || (rem.len() - pos) < (v as usize) {
                return Err(corrupt_dict("Truncated inline positions.".to_owned()));
            }
            info.pos_len = v;
            info.inline_pos_off = Some(pos);
            pos += v as usize;
        }
        return Ok(Some((info, pos)));
    }

    let (post_len, u1) = get_v64(&rem[pos..])?;
    pos += u1;
    info.post_len = post_len;
    if !cur.fmt64 && info.post_len > u64::from(u32::MAX) {
        return Err(corrupt_dict(format!(
            "Dictionary posting length {} is past 32 bits.",
            info.post_len
        )));
    }
    let (side, u2) = get_v64(&rem[pos..])?;
    pos += u2;
    if side > info.post_len {
        return Err(corrupt_dict(format!(
            "Sidecar of {side} bytes in a term blob of {}.",
            info.post_len
        )));
    }
    info.codec_len = info.post_len - side;
    if (info.flags & SIFT_TERM_ALL_TF1) == 0 {
        let (nnib, u3) = get_v32(&rem[pos..])?;
        pos += u3;
        info.nnib = nnib;
    }
    if (info.flags & SIFT_TERM_POS) != 0 {
        let (v, u4) = get_v64(&rem[pos..])?;
        pos += u4;
        if v == 0 || v > info.post_len - info.codec_len {
            return Err(corrupt_dict(format!(
                "Position stream of {v} bytes in a term blob of {}.",
                info.post_len
            )));
        }
        info.pos_len = v;
        if cur.pos2 {
            info.flags |= SIFT_TERM_POS2;
        }
        if cur.fmt64 {
            info.flags |= SIFT_TERM_POS64;
        }
    }
    if cur.fmt64 && info.df >= 128 {
        info.flags |= SIFT_TERM_BMW128;
    }
    if cur.fmt11 {
        info.flags |= SIFT_TERM_FMT11;
    }
    info.post_off = align4(cur.post);
    cur.post = info.post_off + info.post_len;
    if slots {
        cur.slot += 1;
    }
    Ok(Some((info, pos)))
}

/// Searches remaining block bytes for exact match `needle`, returning `(found, total_consumed, last_meta, inline_pos_abs_off)`.
pub(crate) fn lookup_in_block(
    rem: &[u8],
    cur: &mut DictBlockCursor,
    term_buf: &mut [u8; SIFT_MAX_TERM_BYTES],
    needle: &[u8],
    slots: bool,
) -> Result<(bool, usize, DecodedTermMeta, Option<usize>), SiftError> {
    let mut consumed = 0usize;
    let mut last_meta = DecodedTermMeta::default();
    let mut inline_abs = None;
    loop {
        let Some((meta, step)) = decode_block_entry(&rem[consumed..], cur, term_buf, slots)? else {
            return Ok((false, consumed, last_meta, inline_abs));
        };
        inline_abs = meta.inline_pos_off.map(|o| consumed + o);
        consumed += step;
        last_meta = meta;
        match term_buf[..cur.term_len].cmp(needle) {
            Ordering::Less => {}
            Ordering::Equal => return Ok((true, consumed, last_meta, inline_abs)),
            Ordering::Greater => return Ok((false, consumed, last_meta, inline_abs)),
        }
    }
}

/// Finds the root-array candidate range `(rlo, rhi)` for 8-byte prefix `p`.
#[must_use]
pub fn dict_root_range(root: &[u64], p: u64) -> (usize, usize) {
    let nr = root.len();
    let mut lo = 0usize;
    let mut hi = nr;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if root[mid] < p {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let rlo = lo.saturating_sub(1);
    let mut rhi = lo;
    if lo < nr && root[lo] == p {
        let mut step = 1usize;
        let mut from = lo;
        while from + step < nr && root[from + step] == p {
            from += step;
            step *= 2;
        }
        rhi = from + 1;
        let mut bhi = (from + step).min(nr);
        while rhi < bhi {
            let mid = rhi + (bhi - rhi) / 2;
            if root[mid] == p {
                rhi = mid + 1;
            } else {
                bhi = mid;
            }
        }
    }
    (rlo, rhi)
}

/// Writes the smallest byte string above all strings with prefix `s` into `out`.
/// Returns `Some(len)` or `None` if all `0xFF`.
#[must_use]
pub fn dict_prefix_successor_into(s: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut n = s.len();
    out[..n].copy_from_slice(s);
    while n > 0 {
        let v = out[n - 1];
        if v < 0xff {
            out[n - 1] = v + 1;
            return Some(n);
        }
        n -= 1;
    }
    None
}

/// Extracts the unescaped literal prefix of a folded wildcard pattern into `out`.
#[must_use]
pub fn dict_wildcard_prefix_into(pat: &[u8], out: &mut [u8]) -> usize {
    let mut n = 0usize;
    let mut i = 0usize;
    while i < pat.len() {
        if pat[i] == b'*' || pat[i] == b'?' {
            break;
        }
        if pat[i] == b'\\' && i + 1 < pat.len() {
            i += 1;
        }
        out[n] = pat[i];
        n += 1;
        i += 1;
    }
    n
}
