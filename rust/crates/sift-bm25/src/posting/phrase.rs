//! Safe position record parsing/decoding, keyspool varint delta coding,
//! galloping search, and 2-term / N-term phrase matching
//! (`src/bm25/pos.c`, `src/bm25/posting/keys.c`, `src/bm25/phrase.c`).

use crate::bitmap::tid_off;
use crate::rank::pos_gallop;
use crate::varint::get_varint_n;
use sift_abi::varint::put_varint;

#[inline]
fn get_v32(data: &[u8], pos: &mut usize) -> Option<u32> {
    let mut v = 0u32;
    let mut bits = 0u32;
    while *pos < data.len() && bits < 35 {
        let b = data[*pos];
        *pos += 1;
        v |= u32::from(b & 0x7f).wrapping_shl(bits);
        if (b & 0x80) == 0 {
            return Some(v);
        }
        bits += 7;
    }
    None
}

/// Scans one LEB128 position record from `data`, returning `(consumed, count, last_pos)`.
#[must_use]
pub fn pos_next_record(data: &[u8]) -> Option<(usize, u32, u32)> {
    let mut at = 0usize;
    let v0 = get_v32(data, &mut at)?;
    let mut pos = v0 >> 1;
    let mut cnt = 1u32;
    if (v0 & 1) != 0 {
        let v1 = get_v32(data, &mut at)?;
        let rem = (data.len() - at) as u64;
        if u64::from(v1) + 1 > rem {
            return None;
        }
        cnt = v1 + 2;
    }
    for _ in 1..cnt {
        let gap = get_v32(data, &mut at)?;
        pos = pos.wrapping_add(gap.wrapping_add(1));
    }
    Some((at, cnt, pos))
}

/// Validates and computes a position block's `(off, len, count)` (`pos.c:pos_block`).
#[must_use]
pub fn pos_block_span(
    ckpt0: u64,
    ckpt1: u64,
    has_next: bool,
    recs: u64,
    df: u32,
    blk: u32,
) -> Option<(u64, u32, u32)> {
    let off = ckpt0;
    let end = if has_next { ckpt1 } else { recs };
    if end <= off || end > recs || end - off > u64::from(u32::MAX / 2) {
        return None;
    }
    let len = (end - off) as u32;
    let k = 32u32.min(df.saturating_sub(blk.saturating_mul(32)));
    Some((off, len, k))
}

/// Skips `skip` LEB128 position records in `buf`, then scans the target record,
/// returning `(rec_off, rec_len, n_positions)` or `None` if `buf` is truncated.
#[must_use]
pub fn pos_find_record(buf: &[u8], skip: u32) -> Option<(usize, usize, u32)> {
    let mut at = 0usize;
    for _ in 0..skip {
        let (consumed, _, _) = pos_next_record(&buf[at..])?;
        at += consumed;
    }
    let (consumed, n, _) = pos_next_record(&buf[at..])?;
    Some((at, consumed, n))
}

/// Decodes `out.len()` positions from a validated LEB128 record in `data`.
pub fn pos_decode_into(data: &[u8], out: &mut [u32]) {
    if out.is_empty() {
        return;
    }
    let mut at = 0usize;
    let v0 = get_v32(data, &mut at).unwrap_or(0);
    let mut pos = v0 >> 1;
    if (v0 & 1) != 0 {
        let _ = get_v32(data, &mut at);
    }
    out[0] = pos;
    for slot in &mut out[1..] {
        let gap = get_v32(data, &mut at).unwrap_or(0);
        pos = pos.wrapping_add(gap.wrapping_add(1));
        *slot = pos;
    }
}

/// Encodes ascending `keys` as delta varints into `out`, updating `last` and `maxoff`.
/// Returns number of bytes written to `out`.
pub fn keyspool_encode_into(
    keys: &[u64],
    last: &mut u64,
    maxoff: &mut u32,
    out: &mut [u8],
) -> usize {
    let mut tmp = Vec::with_capacity(keys.len().saturating_mul(2));
    for &k in keys {
        put_varint(&mut tmp, k - *last);
        *last = k;
        let off = tid_off(k);
        if off > *maxoff {
            *maxoff = off;
        }
    }
    out[..tmp.len()].copy_from_slice(&tmp);
    tmp.len()
}

/// Decodes one delta varint from `buf[*at..]`, advancing `*at` and `*last`.
#[must_use]
pub fn keyspool_decode_one(buf: &[u8], at: &mut usize, last: &mut u64) -> Option<u64> {
    let (delta, used) = get_varint_n(buf.get(*at..)?)?;
    *at += used;
    *last = last.wrapping_add(delta);
    Some(*last)
}

/// Matches a 2-term phrase given sorted position slices and their relative offsets.
#[must_use]
pub fn phrase_match2<'a>(mut pa: &'a [u32], mut oa: u32, mut pb: &'a [u32], mut ob: u32) -> bool {
    if pa.len() > pb.len() {
        core::mem::swap(&mut pa, &mut pb);
        core::mem::swap(&mut oa, &mut ob);
    }
    let mut j = 0usize;
    for &pos_a in pa {
        if pos_a < oa {
            continue;
        }
        let want = pos_a - oa + ob;
        j = pos_gallop(pb, j, want);
        if j == pb.len() {
            return false;
        }
        if pb[j] == want {
            return true;
        }
    }
    false
}

/// Matches an N-term phrase given sorted position slices and offsets, using `starts` as scratch
/// (caller provides `starts.len() >= vecs[0].len()`).
#[must_use]
pub fn phrase_match_n(vecs: &[&[u32]], offs: &[u32], starts: &mut [u32]) -> bool {
    if vecs.is_empty() {
        return true;
    }
    let mut n = 0usize;
    let o0 = offs[0];
    for &p in vecs[0] {
        if p >= o0 {
            starts[n] = p - o0;
            n += 1;
        }
    }
    if n == 0 {
        return false;
    }
    for (&vs, &os) in vecs[1..].iter().zip(&offs[1..]) {
        let mut j = 0usize;
        let mut m = 0usize;
        for x in 0..n {
            let st = starts[x];
            let want = st + os;
            j = pos_gallop(vs, j, want);
            if j == vs.len() {
                break;
            }
            if vs[j] == want {
                starts[m] = st;
                m += 1;
            }
        }
        n = m;
        if n == 0 {
            return false;
        }
    }
    true
}
