//! Safe BM25 document tuplesort packing/unpacking, smallest-tier merge selection,
//! JSON string escaping, unique-term encoding, and INCLUDE attribute dedup
//! (`src/bm25/{step.c,doctext.c,build/jsonb.c,doc.c,attr.c}`).

use crate::merge_policy::merge_tier;

pub(crate) const PACK_TERM: usize = 6;
pub(crate) const PACK_TERM_POS: usize = 8;
pub(crate) const PACK_FLAG_POS: u32 = 0x8000_0000;
pub(crate) const PACK_PAYLOAD_HEAD: usize = 8 + 4 + 2 + 4;

#[derive(Debug)]
pub struct PackSortedDocPayloadArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub key: u64,
    pub seq: u32,
    pub dl: u16,
    pub hashes: &'a0 [u32],
    pub tfs: &'a1 [u8],
    pub lens: &'a2 [u8],
    pub terms_bytes: &'a3 [u8],
    pub poslens: Option<&'a4 [u16]>,
    pub pos_bytes: &'a5 [u8],
    pub dst: &'a6 mut Vec<u8>,
}
/// Packs one document payload (excluding PostgreSQL `VARHDRSZ`) for tuplesort key ordering
/// (`src/bm25/step.c:pack_doc`).
pub fn pack_sorted_doc_payload(
    PackSortedDocPayloadArgs {
        key,
        seq,
        dl,
        hashes,
        tfs,
        lens,
        terms_bytes,
        poslens,
        pos_bytes,
        dst,
    }: PackSortedDocPayloadArgs<'_, '_, '_, '_, '_, '_, '_>,
) {
    let nterms = hashes.len();
    let with_pos = poslens.is_some();
    let stride = if with_pos { PACK_TERM_POS } else { PACK_TERM };
    let tbytes: usize = lens.iter().map(|&l| usize::from(l)).sum();
    let pbytes: usize = poslens
        .map(|pl| pl.iter().map(|&p| usize::from(p)).sum())
        .unwrap_or(0);
    let total = PACK_PAYLOAD_HEAD + nterms * stride + tbytes + pbytes;
    dst.clear();
    dst.reserve(total);
    dst.extend_from_slice(&key.to_be_bytes());
    dst.extend_from_slice(&seq.to_be_bytes());
    dst.extend_from_slice(&dl.to_ne_bytes());
    let raw_nterms = (nterms as u32) | if with_pos { PACK_FLAG_POS } else { 0 };
    dst.extend_from_slice(&raw_nterms.to_ne_bytes());
    for i in 0..nterms {
        dst.push(lens[i]);
        dst.push(tfs[i]);
        dst.extend_from_slice(&hashes[i].to_ne_bytes());
        if let Some(pl) = poslens {
            dst.extend_from_slice(&pl[i].to_ne_bytes());
        }
    }
    dst.extend_from_slice(&terms_bytes[..tbytes]);
    if with_pos && pbytes > 0 {
        dst.extend_from_slice(&pos_bytes[..pbytes]);
    }
}

/// Decoded header of a packed tuplesort document (`src/bm25/doctext.c:sift_doc_next`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct UnpackedDocHead {
    pub key: u64,
    pub dl: u16,
    pub nterms: u32,
    pub has_pos: bool,
    pub text_off: usize,
    pub pos_off: usize,
}

/// Decodes header + offsets of a packed tuplesort document payload.
#[must_use]
pub fn unpack_sorted_doc_head(payload: &[u8]) -> Option<UnpackedDocHead> {
    if payload.len() < PACK_PAYLOAD_HEAD {
        return None;
    }
    let key = u64::from_be_bytes([
        payload[0], payload[1], payload[2], payload[3], payload[4], payload[5], payload[6],
        payload[7],
    ]);
    let dl = u16::from_ne_bytes([payload[12], payload[13]]);
    let raw_nterms = u32::from_ne_bytes([payload[14], payload[15], payload[16], payload[17]]);
    let has_pos = (raw_nterms & PACK_FLAG_POS) != 0;
    let nterms = raw_nterms & !PACK_FLAG_POS;
    let stride = if has_pos { PACK_TERM_POS } else { PACK_TERM };
    let text_off = PACK_PAYLOAD_HEAD + (nterms as usize) * stride;
    if text_off > payload.len() {
        return None;
    }
    let mut tbytes = 0usize;
    if has_pos {
        for i in 0..(nterms as usize) {
            tbytes += usize::from(payload[PACK_PAYLOAD_HEAD + i * stride]);
        }
    }
    Some(UnpackedDocHead {
        key,
        dl,
        nterms,
        has_pos,
        text_off,
        pos_off: text_off + tbytes,
    })
}

/// Lightweight metadata of one segment for smallest-tier merge selection (`step.c:pick_smallest`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SmallestSeg {
    pub orig_idx: usize,
    pub bytes: u64,
    pub ndocs: u64,
    pub dirty: bool,
}

#[inline]
fn seg_rel_tier(s: SmallestSeg, floor_bytes: u64, floor_docs: u64, fanin: i32) -> i32 {
    let tb = merge_tier(s.bytes, floor_bytes, fanin);
    if s.dirty {
        return tb;
    }
    tb.max(merge_tier(s.ndocs, floor_docs, fanin))
}

/// Selects the lowest-tier batch of immutable segments (`src/bm25/step.c:pick_smallest`),
/// returning their original indices into the snapshot array.
#[must_use]
pub fn pick_smallest_tier_segs(
    mut imm: Vec<SmallestSeg>,
    want: usize,
    fanin: i32,
    vacuum_segments: i32,
    hard: u64,
) -> Vec<usize> {
    if imm.len() < 2 {
        return Vec::new();
    }
    let mut floor_docs = u64::MAX;
    for s in &imm {
        if s.ndocs > 0 && s.ndocs < floor_docs {
            floor_docs = s.ndocs;
        }
    }
    if floor_docs == u64::MAX {
        floor_docs = 1;
    }
    sift_host::sort::sort_by_key(&mut imm[..], |s| s.bytes);
    let floor_bytes = imm[0].bytes.max(1);
    let fan_u = fanin.max(1) as usize;
    let cap_k = want.min(fan_u);
    let n = imm.len();
    for i in 0..(n - 1) {
        let tier = seg_rel_tier(imm[i], floor_bytes, floor_docs, fanin);
        let mut sum = 0u64;
        let mut picked = Vec::with_capacity(cap_k);
        let mut j = i;
        let mut any_dirty = false;
        while j < n
            && picked.len() < cap_k
            && seg_rel_tier(imm[j], floor_bytes, floor_docs, fanin) == tier
            && imm[j].bytes <= hard - sum
        {
            any_dirty |= imm[j].dirty;
            picked.push(imm[j].orig_idx);
            sum += imm[j].bytes;
            j += 1;
        }
        let has_higher = j < n && seg_rel_tier(imm[j], floor_bytes, floor_docs, fanin) != tier;
        let min_k = if has_higher && vacuum_segments > 1 && !any_dirty {
            cap_k
        } else {
            2
        };
        if picked.len() >= min_k {
            return picked;
        }
    }
    Vec::new()
}

/// Computes the hard byte cap for a BM25 merge (`src/bm25/step.c:merge_hard_cap`).
#[must_use]
pub const fn merge_hard_cap(
    f21: bool,
    mcap: u64,
    default_cap: u64,
    f21_cap: u64,
    blob_max: u64,
    dict_max: u64,
    temp_file_limit_kb: i64,
) -> u64 {
    let eff_mcap = if f21 && mcap == default_cap {
        f21_cap
    } else {
        mcap
    };
    let lim_bd = if blob_max < dict_max {
        blob_max
    } else {
        dict_max
    };
    let mut cap = if eff_mcap < lim_bd { eff_mcap } else { lim_bd };
    if temp_file_limit_kb >= 0 {
        let half_tmp = (temp_file_limit_kb as u64) * 512;
        let min_tmp = 4u64 << 20;
        let tmp_cap = if half_tmp > min_tmp {
            half_tmp
        } else {
            min_tmp
        };
        if tmp_cap < cap {
            cap = tmp_cap;
        }
    }
    cap
}

/// Computes how many segments one VACUUM merge round takes (`src/bm25/step.c:vacuum_round`).
#[inline]
#[must_use]
pub const fn vacuum_round(want: i32, fanin: i32) -> i32 {
    if want <= fanin {
        want
    } else {
        let rem = want + 1 - fanin;
        let lo = if rem > 2 { rem } else { 2 };
        if fanin < lo { fanin } else { lo }
    }
}

/// Caps candidate merge segments by hard and soft byte budgets (`src/bm25/step.c:pick_merge`).
#[must_use]
pub fn pick_merge_byte_cap(bytes: &[u64], max_fanin: usize, hard: u64, soft: u64) -> usize {
    let limit = bytes.len().min(max_fanin);
    let mut total = 0u64;
    let mut m = 0usize;
    while m < limit && bytes[m] <= hard - total {
        total += bytes[m];
        if m >= 2 && total > soft {
            break;
        }
        m += 1;
    }
    m
}

/// Escapes a JSON string body matching PostgreSQL `escape_json` (`src/bm25/build/jsonb.c:json_escape`).
/// `dst` must have capacity `>= src.len() * 6`. Returns bytes written.
pub(crate) fn json_escape_into(src: &[u8], dst: &mut [u8]) -> usize {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = 0usize;
    for &c in src {
        let named = match c {
            0x08 => Some(b'b'),
            0x0c => Some(b'f'),
            b'\n' => Some(b'n'),
            b'\r' => Some(b'r'),
            b'\t' => Some(b't'),
            b'"' => Some(b'"'),
            b'\\' => Some(b'\\'),
            _ => None,
        };
        if let Some(esc) = named {
            dst[out] = b'\\';
            dst[out + 1] = esc;
            out += 2;
        } else if c < b' ' {
            dst[out] = b'\\';
            dst[out + 1] = b'u';
            dst[out + 2] = b'0';
            dst[out + 3] = b'0';
            dst[out + 4] = HEX[usize::from(c >> 4)];
            dst[out + 5] = HEX[usize::from(c & 0x0f)];
            out += 6;
        } else {
            dst[out] = c;
            out += 1;
        }
    }
    out
}

/// Sorts and deduplicates `vals` in place, returning the unique count (`src/bm25/attr.c`).
pub fn attr_sort_dedup(vals: &mut [i64]) -> usize {
    if vals.is_empty() {
        return 0;
    }
    vals.sort_unstable();
    let mut u = 1usize;
    for i in 1..vals.len() {
        if vals[i] != vals[u - 1] {
            vals[u] = vals[i];
            u += 1;
        }
    }
    u
}
