//! String, dictionary, FSST, view, JSONB, and fixed-16 chunk encoders
//! mirroring `src/col/granule/enc_str.c`.

use std::collections::HashMap;

use sift_codec::{
    CcAlg, CcKind, CcPolicy, FsstTable, encode_chunk, encode_fsst_chunk, encode_strs,
};
use sift_host::{Host, SiftError};

use crate::enc::put_cc_ints;
use crate::framed::frames_put;
use crate::{
    CENC_DICT_CODE, CENC_FIXED16, CENC_INTERVAL16, CENC_NUM128, CENC_STR_BLOCK, CENC_STR_FSST,
    CENC_STR_INLINE, CENC_STR_VIEW, CENC_UUID16, ChunkOpts, ChunkRef, ColHint, ColIn, ColKind,
    CompressTier, DICT_GRANULE_MAX, DICT_PART_MAX, ENC_FRAMED, ENC_PART_DICT, FRAME_ROWS,
    FRAMED_LARGE_MAX_PCT, FRAMED_LARGE_MIN_BYTES, PartDict, cc_policy_tier, pad8, put_u32_le,
};

const FSST_MIN_BYTES: u64 = 4096;
const FSST_AVG_MAX: u64 = 64;
const FSST_MAX_PERMILLE: u32 = 800;
const DICT_ENTRY_MAX: usize = 1024;
const DICT_HOT_MAX: usize = 256;
const DICT_TRIAL_DIV: u64 = 8;
const UUID_PROBE_ROWS: usize = 64;
const UUID_PREFIX_MAX: usize = 8;

/// Part-level string dictionary encoder (`SiftDictEnc`).
#[derive(Clone, Debug)]
pub struct DictEnc {
    /// Distinct strings in strict ascending byte order.
    pub strings: Vec<Vec<u8>>,
    /// Per-row dictionary code (0 for NULL rows) across the built rows.
    pub row_codes: Vec<u32>,
}

/// Maximum distinct strings allowed for a part dictionary (`sift_part_dict_max`).
#[inline]
pub const fn part_dict_max(nn: u64) -> usize {
    if nn < 64 {
        0
    } else {
        let cap = (nn * 35 / 100) as usize;
        if cap < DICT_PART_MAX {
            cap
        } else {
            DICT_PART_MAX
        }
    }
}

impl DictEnc {
    /// Builds a sorted part-level dictionary if distinct count fits `part_dict_max`
    /// (`sift_dict_enc_build`).
    pub fn build(col: &ColIn<'_>, n: usize) -> Option<Self> {
        if col.kind != ColKind::Str || col.hint != ColHint::Auto {
            return None;
        }
        let mut nn = 0u64;
        for r in 0..n {
            if !col.is_null_at(r) {
                if col.strs[r].len() > DICT_ENTRY_MAX {
                    return None;
                }
                nn += 1;
            }
        }
        let maxnd = part_dict_max(nn);
        if maxnd == 0 {
            return None;
        }
        let (first_order, raw_codes) = collect_dict_codes(col, n, maxnd)?;
        let mut order: Vec<usize> = (0..first_order.len()).collect();
        order.sort_unstable_by(|&a, &b| col.strs[first_order[a]].cmp(col.strs[first_order[b]]));
        let mut rank = vec![0u32; order.len()];
        let mut strings = Vec::with_capacity(order.len());
        for (new_code, &old_idx) in order.iter().enumerate() {
            rank[old_idx] = new_code as u32;
            strings.push(col.strs[first_order[old_idx]].to_vec());
        }
        let mut row_codes = vec![0u32; n];
        let mut k = 0usize;
        for (r, slot) in row_codes.iter_mut().enumerate().take(n) {
            if !col.is_null_at(r) {
                *slot = rank[raw_codes[k] as usize];
                k += 1;
            }
        }
        Some(Self { strings, row_codes })
    }

    /// Adopts an existing `PartDict` if every non-null string in `col[0..n]` is present
    /// (`sift_dict_enc_adopt`).
    pub fn adopt(col: &ColIn<'_>, n: usize, ad: &PartDict) -> Option<Self> {
        if col.kind != ColKind::Str || col.hint != ColHint::Auto || ad.is_empty() {
            return None;
        }
        let nd = ad.len() as usize;
        let mut row_codes = vec![0u32; n];
        for (r, slot) in row_codes.iter_mut().enumerate().take(n) {
            if col.is_null_at(r) {
                continue;
            }
            let target = col.strs[r];
            let mut lo = 0usize;
            let mut hi = nd;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                let s = ad.get_str(mid as u32)?;
                match s.cmp(target) {
                    std::cmp::Ordering::Less => lo = mid + 1,
                    std::cmp::Ordering::Greater => hi = mid,
                    std::cmp::Ordering::Equal => {
                        lo = mid;
                        break;
                    }
                }
            }
            if lo >= nd || ad.get_str(lo as u32) != Some(target) {
                return None;
            }
            *slot = lo as u32;
        }
        let mut strings = Vec::with_capacity(nd);
        for i in 0..nd {
            strings.push(ad.get_str(i as u32)?.to_vec());
        }
        Some(Self { strings, row_codes })
    }

    /// Looks up a string in this sorted dictionary (`sift_dict_find`).
    pub fn find(&self, s: &[u8]) -> Option<u32> {
        self.strings
            .binary_search_by(|entry| entry.as_slice().cmp(s))
            .ok()
            .map(|idx| idx as u32)
    }

    /// Converts this encoder dictionary into a decoded `PartDict`.
    pub fn to_part_dict(&self, col: u16) -> PartDict {
        let mut off = Vec::with_capacity(self.strings.len() + 1);
        let mut bytes = Vec::new();
        off.push(0u32);
        for s in &self.strings {
            bytes.extend_from_slice(s);
            off.push(bytes.len() as u32);
        }
        PartDict {
            col,
            kind: crate::DictKind::Str,
            off,
            bytes,
            fsst: None,
        }
    }
}

fn collect_dict_codes(col: &ColIn<'_>, n: usize, maxnd: usize) -> Option<(Vec<usize>, Vec<u32>)> {
    let mut map: HashMap<&[u8], u32> = HashMap::with_capacity(maxnd.min(n));
    let mut first = Vec::new();
    let mut codes = Vec::new();
    for r in 0..n {
        if col.is_null_at(r) {
            continue;
        }
        let s = col.strs[r];
        if let Some(&id) = map.get(s) {
            codes.push(id);
        } else {
            if first.len() >= maxnd {
                return None;
            }
            let id = first.len() as u32;
            first.push(r);
            map.insert(s, id);
            codes.push(id);
        }
    }
    Some((first, codes))
}

fn put_cc_blob(out: &mut Vec<u8>, blob: &[u8]) {
    put_u32_le(out, blob.len() as u32);
    put_u32_le(out, 0);
    out.extend_from_slice(blob);
    pad8(out);
}

fn put_dict<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    first: &[usize],
    raw_codes: &[u32],
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let nd = first.len();
    let mut order: Vec<usize> = (0..nd).collect();
    order.sort_unstable_by(|&a, &b| col.strs[first[a]].cmp(col.strs[first[b]]));
    let mut rank = vec![0i64; nd];
    let mut off = Vec::with_capacity(nd + 1);
    let mut bytes = Vec::new();
    off.push(0u32);
    for (new_code, &old_idx) in order.iter().enumerate() {
        rank[old_idx] = new_code as i64;
        bytes.extend_from_slice(col.strs[first[old_idx]]);
        off.push(bytes.len() as u32);
    }
    let pol = cc_policy_tier(opt.tier, opt.alg);
    let mut str_blob = Vec::new();
    encode_strs(&mut str_blob, &off, &bytes, &pol, None, host)?;
    put_u32_le(out, nd as u32);
    put_u32_le(out, 0);
    put_cc_blob(out, &str_blob);
    let codes: Vec<i64> = raw_codes.iter().map(|&c| rank[c as usize]).collect();
    let _ = put_cc_ints(out, &codes, opt, host)?;
    Ok(())
}

/// Encodes non-null strings as inline offsets + concatenated bytes (`put_inline`).
pub fn put_str_inline(out: &mut Vec<u8>, col: &ColIn<'_>, n: usize, cref: &mut ChunkRef) {
    let mut off = 0u32;
    put_u32_le(out, 0);
    for r in 0..n {
        if !col.is_null_at(r) {
            off = off.wrapping_add(col.strs[r].len() as u32);
            put_u32_le(out, off);
        }
    }
    for r in 0..n {
        if !col.is_null_at(r) {
            out.extend_from_slice(col.strs[r]);
        }
    }
    pad8(out);
    cref.enc |= CENC_STR_INLINE;
}

fn put_block_frame<H: Host>(
    frame: &mut Vec<u8>,
    off: &[u32],
    bytes: &[u8],
    first: usize,
    cnt: usize,
    pol: CcPolicy,
    host: &H,
) -> Result<(), SiftError> {
    let base = off[first];
    let end = off[first + cnt] as usize;
    let mut rel_off = Vec::with_capacity(cnt + 1);
    for i in 0..=cnt {
        rel_off.push(off[first + i] - base);
    }
    let mut blob = Vec::new();
    encode_strs(
        &mut blob,
        &rel_off,
        &bytes[base as usize..end],
        &pol,
        None,
        host,
    )?;
    put_cc_blob(frame, &blob);
    Ok(())
}

fn put_str_block<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<u16, SiftError> {
    let mut off = Vec::with_capacity(nn + 1);
    let mut bytes = Vec::new();
    off.push(0u32);
    for r in 0..n {
        if !col.is_null_at(r) {
            bytes.extend_from_slice(col.strs[r]);
            off.push(bytes.len() as u32);
        }
    }
    let total = bytes.len();
    let pol = cc_policy_tier(opt.tier, opt.alg);
    if opt.framed {
        frames_put(out, nn, |frame, first, cnt| {
            put_block_frame(frame, &off, &bytes, first, cnt, pol, host)
        })?;
        return Ok(ENC_FRAMED);
    }
    let mut blob = Vec::new();
    encode_strs(&mut blob, &off, &bytes, &pol, None, host)?;
    if opt.framed_large && nn >= FRAME_ROWS * 2 && total >= FRAMED_LARGE_MIN_BYTES {
        let mut framed = Vec::new();
        frames_put(&mut framed, nn, |frame, first, cnt| {
            put_block_frame(frame, &off, &bytes, first, cnt, pol, host)
        })?;
        if (framed.len() as u64) * 100 <= ((blob.len() + 8) as u64) * FRAMED_LARGE_MAX_PCT {
            out.extend_from_slice(&framed);
            return Ok(ENC_FRAMED);
        }
    }
    put_cc_blob(out, &blob);
    Ok(0)
}

fn put_fsst_inline<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<bool, SiftError> {
    let mut strs: Vec<&[u8]> = Vec::with_capacity(nn);
    let mut raw = 0u64;
    for r in 0..n {
        if !col.is_null_at(r) {
            let s = col.strs[r];
            raw += s.len() as u64;
            strs.push(s);
        }
    }
    if raw < FSST_MIN_BYTES || raw >= FSST_AVG_MAX * (nn as u64) {
        return Ok(false);
    }
    let (table, permille) = FsstTable::train(&strs);
    if permille > FSST_MAX_PERMILLE {
        return Ok(false);
    }
    let pol = cc_policy_tier(opt.tier, opt.alg);
    // Write inline table + payload via `sift_codec::encode_fsst_chunk` with `external_table: None`,
    // matching C `put_fsst`. Since `encode_fsst_chunk` trains identically when `external_table` is
    // None, we can emit `table.write_table` + `encode_fsst_chunk(..., Some(&table), ...)` so we
    // don't train twice.
    table.write_table(out);
    encode_fsst_chunk(out, &strs, Some(&table), &pol, host)?;
    Ok(true)
}

fn put_part_fsst<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    table: &FsstTable,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<bool, SiftError> {
    let mut strs: Vec<&[u8]> = Vec::with_capacity(nn);
    let mut raw = 0u64;
    for r in 0..n {
        if !col.is_null_at(r) {
            let s = col.strs[r];
            raw += s.len() as u64;
            strs.push(s);
        }
    }
    let mut coded_total = 0u64;
    let mut scratch = Vec::new();
    for &s in &strs {
        scratch.clear();
        coded_total += table.encode(s, &mut scratch) as u64;
    }
    if coded_total * 100 > raw * 92 {
        return Ok(false);
    }
    let pol = cc_policy_tier(opt.tier, opt.alg);
    encode_fsst_chunk(out, &strs, Some(table), &pol, host)?;
    Ok(true)
}

/// Exact FSST vs `STR_BLOCK` margin (`fsst_beats_block`):
/// on `ColdL2`, FSST gets a 5% margin over framed `STR_BLOCK` (`fsst * 100 <= block * 105`),
/// otherwise `fsst <= block`; on `WarmL1`, `block * 4 > fsst * 3`.
#[inline]
pub fn fsst_beats_block(
    fsst_len: usize,
    block_len: usize,
    tier: CompressTier,
    block_framed: bool,
) -> bool {
    if tier == CompressTier::ColdL2 {
        if block_framed {
            (fsst_len as u64) * 100 <= (block_len as u64) * 105
        } else {
            fsst_len <= block_len
        }
    } else {
        (block_len as u64) * 4 > (fsst_len as u64) * 3
    }
}

fn put_cold_strs<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<u16, SiftError> {
    let mut block = Vec::new();
    let mods = put_str_block(&mut block, col, n, nn, opt, host)?;
    let allow_fsst = !matches!(opt.alg, Some(CcAlg::None));
    if allow_fsst {
        let mut fsst = Vec::new();
        if put_fsst_inline(&mut fsst, col, n, nn, opt, host)?
            && fsst_beats_block(fsst.len(), block.len(), opt.tier, (mods & ENC_FRAMED) != 0)
        {
            out.extend_from_slice(&fsst);
            return Ok(CENC_STR_FSST);
        }
    }
    out.extend_from_slice(&block);
    Ok(CENC_STR_BLOCK | mods)
}

fn put_str_view(out: &mut Vec<u8>, col: &ColIn<'_>, n: usize, nn: usize) {
    let mut views = vec![0u8; nn * 16];
    let mut heap = Vec::new();
    let mut k = 0usize;
    for r in 0..n {
        if col.is_null_at(r) {
            continue;
        }
        let s = col.strs[r];
        let v = &mut views[k * 16..(k + 1) * 16];
        v[0..4].copy_from_slice(&(s.len() as u32).to_le_bytes());
        let pfx = s.len().min(4);
        v[4..4 + pfx].copy_from_slice(&s[..pfx]);
        if s.len() <= 12 {
            if s.len() > 4 {
                v[8..8 + (s.len() - 4)].copy_from_slice(&s[4..]);
            }
        } else {
            let off = heap.len() as u64;
            v[8..16].copy_from_slice(&off.to_le_bytes());
            heap.extend_from_slice(s);
        }
        k += 1;
    }
    out.extend_from_slice(&views);
    out.extend_from_slice(&heap);
    pad8(out);
}

fn fixed16_enc(hint: ColHint) -> u16 {
    match hint {
        ColHint::Uuid => CENC_UUID16,
        ColHint::Num128 => CENC_NUM128,
        _ => CENC_INTERVAL16,
    }
}

fn put_fixed16_halves<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let mut lane = vec![0i64; nn];
    let pol = cc_policy_tier(opt.tier, opt.alg);
    for half in 0..2usize {
        let mut k = 0usize;
        for r in 0..n {
            if !col.is_null_at(r) {
                let b = &col.strs[r][half * 8..half * 8 + 8];
                lane[k] = i64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
                k += 1;
            }
        }
        let mut blob = Vec::new();
        encode_chunk(&mut blob, CcKind::Int, &lane, None, &pol, host)?;
        put_cc_blob(out, &blob);
    }
    Ok(())
}

fn uuid_clustered(col: &ColIn<'_>, n: usize) -> bool {
    let mut seen = [0u32; UUID_PREFIX_MAX];
    let mut ns = 0usize;
    let mut probed = 0usize;
    let step = (n / UUID_PROBE_ROWS).max(1);
    let mut i = 0usize;
    while i < n && probed < UUID_PROBE_ROWS {
        if !col.is_null_at(i) {
            probed += 1;
            let b = col.strs[i];
            let top = u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
            if !seen[..ns].contains(&top) {
                if ns == UUID_PREFIX_MAX {
                    return false;
                }
                seen[ns] = top;
                ns += 1;
            }
        }
        i += step;
    }
    probed > 0
}

/// Encodes a string/JSONB/fixed-16 column body (`sift_chunk_put_str`).
pub fn put_str_chunk<H: Host>(
    out: &mut Vec<u8>,
    col: &ColIn<'_>,
    n: usize,
    nn: usize,
    cref: &mut ChunkRef,
    opt: &ChunkOpts<'_>,
    host: &H,
) -> Result<(), SiftError> {
    let cold = opt.tier.is_cold();
    let mut fixed = matches!(
        col.hint,
        ColHint::Uuid | ColHint::Num128 | ColHint::Interval
    );
    if fixed {
        for r in 0..n {
            if !col.is_null_at(r) && col.strs[r].len() != 16 {
                fixed = false;
                break;
            }
        }
    }
    if !fixed && col.hint == ColHint::View {
        put_str_view(out, col, n, nn);
        cref.enc |= CENC_STR_VIEW;
        return Ok(());
    }
    if let Some(pdict) = opt.dict
        && !fixed
    {
        let mut codes = Vec::with_capacity(nn);
        for r in 0..n {
            if !col.is_null_at(r) {
                let code = if let Some(dc) = col.dcode {
                    dc[r]
                } else {
                    pdict
                        .find(col.strs[r])
                        .ok_or_else(|| SiftError::Invariant {
                            msg: "string value missing from part dictionary".to_owned(),
                        })?
                };
                codes.push(i64::from(code));
            }
        }
        let _ = put_cc_ints(out, &codes, opt, host)?;
        cref.enc |= CENC_DICT_CODE | ENC_PART_DICT;
        return Ok(());
    }
    if nn >= 8 {
        let maxnd = if cold {
            if fixed {
                (nn / 4).min(DICT_GRANULE_MAX)
            } else {
                (nn * 35 / 100).min(DICT_GRANULE_MAX)
            }
        } else if fixed {
            0
        } else {
            (nn / 2).min(DICT_HOT_MAX)
        };
        if maxnd > 0
            && let Some((first, raw_codes)) = collect_dict_codes(col, n, maxnd)
        {
            let nd = first.len();
            if cold && (nd as u64) * DICT_TRIAL_DIV > (nn as u64) {
                let mut dict_buf = Vec::new();
                let mut block_buf = Vec::new();
                put_dict(&mut dict_buf, col, &first, &raw_codes, opt, host)?;
                let mods = put_str_block(&mut block_buf, col, n, nn, opt, host)?;
                if (block_buf.len() as u64) * 100 < (dict_buf.len() as u64) * 95 {
                    out.extend_from_slice(&block_buf);
                    cref.enc |= CENC_STR_BLOCK | mods;
                } else {
                    out.extend_from_slice(&dict_buf);
                    cref.enc |= CENC_DICT_CODE;
                }
            } else {
                put_dict(out, col, &first, &raw_codes, opt, host)?;
                cref.enc |= CENC_DICT_CODE;
            }
            return Ok(());
        }
    }
    if let Some(pfsst) = opt.fsst
        && !fixed
        && nn > 0
    {
        if opt.tier == CompressTier::ColdL2 || opt.framed || opt.framed_large {
            let mut part_buf = Vec::new();
            if put_part_fsst(&mut part_buf, col, n, nn, pfsst, opt, host)? {
                let mut block_buf = Vec::new();
                let mods = put_str_block(&mut block_buf, col, n, nn, opt, host)?;
                if fsst_beats_block(
                    part_buf.len(),
                    block_buf.len(),
                    opt.tier,
                    (mods & ENC_FRAMED) != 0,
                ) {
                    out.extend_from_slice(&part_buf);
                    cref.enc |= CENC_STR_FSST | ENC_PART_DICT;
                } else {
                    out.extend_from_slice(&block_buf);
                    cref.enc |= CENC_STR_BLOCK | mods;
                }
                return Ok(());
            }
        } else if put_part_fsst(out, col, n, nn, pfsst, opt, host)? {
            cref.enc |= CENC_STR_FSST | ENC_PART_DICT;
            return Ok(());
        }
    }
    if fixed {
        if cold && (col.hint != ColHint::Uuid || uuid_clustered(col, n)) {
            put_fixed16_halves(out, col, n, nn, opt, host)?;
            cref.enc |= CENC_FIXED16;
        } else {
            for r in 0..n {
                if !col.is_null_at(r) {
                    out.extend_from_slice(col.strs[r]);
                }
            }
            cref.enc |= fixed16_enc(col.hint);
        }
    } else if cold {
        cref.enc |= put_cold_strs(out, col, n, nn, opt, host)?;
    } else {
        put_str_inline(out, col, n, cref);
    }
    Ok(())
}
