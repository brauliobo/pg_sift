#![forbid(unsafe_code)]

//! Safe document-sort occurrence coalescing, bytea key encoding/decoding,
//! position-gap run encoding, and single-doc run framing drained from
//! `src/bm25/build/document.c`.

use crate::{SIFT_FIELD_BASE, SIFT_MAX_TERM_BYTES, SIFT_PREFIX_SEP};
use sift_abi::varint::write_varint;

/// C-ABI mirror of `Occurrence` in `src/bm25/build/document.c`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct DocOccurrence {
    pub term: [u8; SIFT_MAX_TERM_BYTES],
    pub len: i32,
    pub pos: u32,
    pub count: u32,
    pub step: u32,
    pub positioned: bool,
}

impl Default for DocOccurrence {
    fn default() -> Self {
        Self {
            term: [0u8; SIFT_MAX_TERM_BYTES],
            len: 0,
            pos: 0,
            count: 0,
            step: 0,
            positioned: false,
        }
    }
}

/// Encodes `e` into sort-order-preserving escaped payload bytes (`put_event` in `document.c`).
/// Returns number of payload bytes written into `out` (`out` must be >= `2 * 255 + 14` bytes).
pub fn encode_event(e: &DocOccurrence, out: &mut [u8]) -> usize {
    let len = e.len.max(0) as usize;
    let mut p = 0usize;
    for &raw_c in &e.term[..len] {
        let mut c = raw_c;
        if c < 2 {
            out[p] = 1;
            p += 1;
            c += 1;
        }
        out[p] = c;
        p += 1;
    }
    out[p] = 0;
    p += 1;
    out[p..p + 4].copy_from_slice(&e.pos.to_be_bytes());
    p += 4;
    out[p..p + 4].copy_from_slice(&e.count.to_be_bytes());
    p += 4;
    out[p..p + 4].copy_from_slice(&e.step.to_be_bytes());
    p += 4;
    out[p] = u8::from(e.positioned);
    p + 1
}

/// Decodes an escaped sort payload into `out` (`get_event` in `document.c`).
/// Returns `false` if the unescaped term exceeds `SIFT_MAX_TERM_BYTES`.
#[must_use]
pub fn decode_event(src: &[u8], out: &mut DocOccurrence) -> bool {
    let mut p = 0usize;
    let mut len = 0usize;
    while p < src.len() && src[p] != 0 {
        let c = src[p];
        p += 1;
        if len >= SIFT_MAX_TERM_BYTES {
            return false;
        }
        out.term[len] = if c == 1 {
            let next = src[p];
            p += 1;
            next.wrapping_sub(1)
        } else {
            c
        };
        len += 1;
    }
    p += 1; // skip NUL terminator
    out.len = len as i32;
    let mut raw = [0u8; 4];
    raw.copy_from_slice(&src[p..p + 4]);
    out.pos = u32::from_be_bytes(raw);
    p += 4;
    raw.copy_from_slice(&src[p..p + 4]);
    out.count = u32::from_be_bytes(raw);
    p += 4;
    raw.copy_from_slice(&src[p..p + 4]);
    out.step = u32::from_be_bytes(raw);
    p += 4;
    out.positioned = src[p] != 0;
    true
}

/// Tries to coalesce `(term, pos, positioned)` into `slot` (`put_occurrence` in `document.c`).
/// Returns `true` if coalesced in place, or `false` if `slot` must first be flushed (when `slot.len > 0`)
/// and then replaced (which this function performs after copying the evicted event to `evicted_out`).
pub fn coalesce_occurrence(
    slot: &mut DocOccurrence,
    term: &[u8],
    pos: u32,
    positioned: bool,
    evicted_out: &mut DocOccurrence,
) -> bool {
    let len = term.len();
    if slot.len as usize == len && &slot.term[..len] == term {
        let step = pos.wrapping_sub(
            slot.pos
                .wrapping_add((slot.count - 1).wrapping_mul(slot.step)),
        );
        if !positioned || slot.count == 1 || step == slot.step {
            slot.step = step;
            slot.count += 1;
            return false;
        }
    }
    let had_evicted = slot.len > 0;
    if had_evicted {
        *evicted_out = *slot;
    }
    slot.len = len as i32;
    slot.pos = pos;
    slot.count = 1;
    slot.step = 0;
    slot.positioned = positioned;
    slot.term[..len].copy_from_slice(term);
    had_evicted
}

/// Fills `buf` with repeated varint encodings of `step - 1`, returning `(varint_len, fill_count)`
/// for streaming repeated position gaps (`get_term` in `document.c`).
pub fn fill_step_varints(step: u32, count_minus_1: u32, buf: &mut [u8]) -> (usize, usize) {
    let mut gap = [0u8; 10];
    let len = write_varint(&mut gap, u64::from(step.wrapping_sub(1)));
    let room = buf.len() / len;
    let fill = room.min(count_minus_1 as usize);
    for i in 0..fill {
        buf[i * len..(i + 1) * len].copy_from_slice(&gap[..len]);
    }
    (len, fill)
}

/// Accumulates one term's field document length into `fdl[..fields]` (`document_fields` in `document.c`).
pub fn accum_doc_field_dl(
    term: &[u8],
    count: u32,
    fields: usize,
    max_tf: u32,
    max_dl: u32,
    fdl: &mut [u16],
) {
    if fields == 0 || term.len() <= 1 || term[1] == SIFT_PREFIX_SEP {
        return;
    }
    let c = term[0];
    if c >= SIFT_FIELD_BASE && usize::from(c - SIFT_FIELD_BASE) < fields {
        let f = usize::from(c - SIFT_FIELD_BASE);
        let add = count.min(max_tf);
        fdl[f] = (u32::from(fdl[f]) + add).min(max_dl) as u16;
    }
}

#[derive(Debug)]
pub struct EncodeDocTermPrefixArgs<'a0, 'a1> {
    pub term: &'a0 [u8],
    pub count: u32,
    pub first_pos: u32,
    pub positioned: bool,
    pub key: u64,
    pub dl: u32,
    pub max_tf: u32,
    pub out: &'a1 mut [u8],
}
/// Encodes the run-stream prefix for one single-doc term (`document_put` in `document.c`),
/// writing `[term_len][term][1][positioned][key<<1|(tf>1)][tf?][dl][pos_hdr?]` into `out`.
/// Returns `(total_bytes, pos_hdr_bytes)`.
pub fn encode_doc_term_prefix(
    EncodeDocTermPrefixArgs {
        term,
        count,
        first_pos,
        positioned,
        key,
        dl,
        max_tf,
        out,
    }: EncodeDocTermPrefixArgs<'_, '_>,
) -> (usize, usize) {
    let tf = count.min(max_tf) as u8;
    let mut p = 0usize;
    p += write_varint(&mut out[p..], term.len() as u64);
    out[p..p + term.len()].copy_from_slice(term);
    p += term.len();
    p += write_varint(&mut out[p..], 1);
    p += write_varint(&mut out[p..], u64::from(positioned));
    p += write_varint(&mut out[p..], (key << 1) | u64::from(tf > 1));
    if tf > 1 {
        out[p] = tf;
        p += 1;
    }
    p += write_varint(&mut out[p..], u64::from(dl));
    let pos_start = p;
    if positioned {
        p += write_varint(
            &mut out[p..],
            (u64::from(first_pos) << 1) | u64::from(count > 1),
        );
        if count > 1 {
            p += write_varint(&mut out[p..], u64::from(count - 2));
        }
    }
    (p, p - pos_start)
}
