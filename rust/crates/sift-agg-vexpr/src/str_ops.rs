//! Pure-Rust ASCII/UTF-8 string operations and derived string expressions.
//!
//! Mirrors `src/agg/expr/str.c` (`SVD_STRLEN`, `SVD_URL_HOST`, `SVD_CASE_STR`)
//! and string fast paths in `src/agg/vexpr/ext_exec.c` (`lower`, `upper`,
//! `substr`, `concat`, `||`).

use std::sync::Arc;

use sift_host::SiftError;
use sift_shred::has_high_byte;
use sift_vec::{
    BatchSel, BitMask2048, ByteArena, ColVec, OffsetStrView, OwnedColData, OwnedColVec,
    STRVIEW_INLINE_MAX,
};

use crate::fail::VexprErrKind;

/// Counts UTF-8 characters (bytes that are not continuation bytes `10xxxxxx`),
/// matching `sift_vx_utf8_len` in `src/agg/expr/str.c`.
#[inline]
pub fn utf8_char_len(bytes: &[u8]) -> usize {
    let mut chunks = bytes.chunks_exact(8);
    let mut cont = 0usize;
    for c in &mut chunks {
        let w = u64::from_le_bytes([c[0], c[1], c[2], c[3], c[4], c[5], c[6], c[7]]);
        if (w & 0x8080_8080_8080_8080) != 0 {
            cont += (w & !(w << 1) & 0x8080_8080_8080_8080).count_ones() as usize;
        }
    }
    cont += chunks
        .remainder()
        .iter()
        .filter(|&&b| (b & 0xC0) == 0x80)
        .count();
    bytes.len() - cont
}

/// Folds ASCII `'A'..='Z'` to `'a'..='z'` into `out`.
#[inline]
pub(crate) fn fold_ascii_lower(src: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(src.len());
    for &b in src {
        out.push(if b.is_ascii_uppercase() { b + 32 } else { b });
    }
}

/// Folds ASCII `'a'..='z'` to `'A'..='Z'` into `out` (`sift_vx_fold_ascii_upper`).
#[inline]
pub(crate) fn fold_ascii_upper(src: &[u8], out: &mut Vec<u8>) {
    out.clear();
    out.reserve(src.len());
    for &b in src {
        out.push(if b.is_ascii_lowercase() { b - 32 } else { b });
    }
}

/// Lowercases a UTF-8 or ASCII byte slice with an ASCII zero-overhead fast path.
pub(crate) fn str_lower(bytes: &[u8], out: &mut Vec<u8>) {
    if !has_high_byte(bytes) {
        fold_ascii_lower(bytes, out);
        return;
    }
    out.clear();
    if let Ok(s) = core::str::from_utf8(bytes) {
        out.extend_from_slice(s.to_lowercase().as_bytes());
    } else {
        fold_ascii_lower(bytes, out);
    }
}

/// Uppercases a UTF-8 or ASCII byte slice with an ASCII zero-overhead fast path.
pub(crate) fn str_upper(bytes: &[u8], out: &mut Vec<u8>) {
    if !has_high_byte(bytes) {
        fold_ascii_upper(bytes, out);
        return;
    }
    out.clear();
    if let Ok(s) = core::str::from_utf8(bytes) {
        out.extend_from_slice(s.to_uppercase().as_bytes());
    } else {
        fold_ascii_upper(bytes, out);
    }
}

/// PostgreSQL 1-based `substr(text, start [, count])` semantics over UTF-8 bytes.
///
/// - Negative `count` raises [`VexprErrKind::NegativeSubstrLen`] (`SQLSTATE 22011`).
/// - `start <= 0` starts at character 0 and reduces `count` by `1 - start`.
/// - Character-indexed on UTF-8, byte-indexed fast path on pure ASCII.
pub(crate) fn pg_substr(
    bytes: &[u8],
    start: i32,
    count: Option<i32>,
) -> Result<&[u8], VexprErrKind> {
    if let Some(c) = count
        && c < 0
    {
        return Err(VexprErrKind::NegativeSubstrLen);
    }

    let start64 = i64::from(start);
    let (char_start, char_len): (usize, Option<usize>) = if start64 < 1 {
        match count {
            Some(c) => {
                let adj = i64::from(c) + start64 - 1;
                if adj <= 0 {
                    return Ok(&[]);
                }
                (0, Some(adj as usize))
            }
            None => (0, None),
        }
    } else {
        ((start64 - 1) as usize, count.map(|c| c as usize))
    };

    if !has_high_byte(bytes) {
        if char_start >= bytes.len() {
            return Ok(&[]);
        }
        let end = match char_len {
            Some(cl) => bytes.len().min(char_start.saturating_add(cl)),
            None => bytes.len(),
        };
        return Ok(&bytes[char_start..end]);
    }

    let Ok(s) = core::str::from_utf8(bytes) else {
        if char_start >= bytes.len() {
            return Ok(&[]);
        }
        let end = match char_len {
            Some(cl) => bytes.len().min(char_start.saturating_add(cl)),
            None => bytes.len(),
        };
        return Ok(&bytes[char_start..end]);
    };

    let mut iter = s.char_indices();
    let Some((byte_start, _)) = iter.nth(char_start) else {
        return Ok(&[]);
    };
    let byte_end = match char_len {
        None => bytes.len(),
        Some(0) => byte_start,
        Some(cl) => match iter.nth(cl - 1) {
            Some((end_idx, _)) => end_idx,
            None => bytes.len(),
        },
    };
    Ok(&bytes[byte_start..byte_end])
}

/// Extracts URL host matching `regexp_replace(c, '^https?://(?:www\.)?([^/]+)/.*$', '\1')`
/// (`sift_vx_url_host` in `src/agg/expr/str.c`).
///
/// Returns `(result_slice, matched)`. When the input does not match, returns `(bytes, false)`.
pub fn url_host(bytes: &[u8]) -> (&[u8], bool) {
    let off = if bytes.starts_with(b"http://") {
        7
    } else if bytes.starts_with(b"https://") {
        8
    } else {
        return (bytes, false);
    };
    let rest = &bytes[off..];
    let Some(slash) = rest.iter().position(|&b| b == b'/') else {
        return (bytes, false);
    };
    if slash == 0 {
        return (bytes, false);
    }
    if slash > 4 && rest.starts_with(b"www.") {
        (&rest[4..slash], true)
    } else {
        (&rest[..slash], true)
    }
}

/// Evaluates `SVD_STRLEN`: `length(text)` over active rows of `bs`.
pub fn derive_strlen(src: &ColVec<'_>, bs: &BatchSel, utf8: bool) -> OwnedColVec {
    let n = usize::from(bs.n_raw);
    let mut vals = vec![0i64; n];
    let mut valid = BitMask2048::ZERO;
    let mut all_valid = bs.all_active && matches!(src.valid, sift_vec::Validity::AllValid);
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];

    for r in bs.iter() {
        let idx = usize::from(r);
        if let Some(s) = src.str_at(idx, &mut tmp) {
            vals[idx] = if utf8 {
                utf8_char_len(s) as i64
            } else {
                s.len() as i64
            };
            valid.set(idx);
        } else {
            all_valid = false;
        }
    }

    OwnedColVec {
        data: OwnedColData::I64(vals.into_boxed_slice()),
        valid: if all_valid {
            None
        } else {
            Some(Box::new(valid))
        },
        len: bs.n_raw,
    }
}

fn finish_str_col(
    views: Vec<OffsetStrView>,
    arena: ByteArena,
    valid: BitMask2048,
    all_valid: bool,
    len: u16,
) -> OwnedColVec {
    OwnedColVec {
        data: OwnedColData::Str {
            views: views.into_boxed_slice(),
            arena: Arc::new(arena),
        },
        valid: (!all_valid).then(|| Box::new(valid)),
        len,
    }
}

/// Evaluates `SVD_URL_HOST` over active rows of `bs`, returning an owned string column.
pub fn derive_url_host(src: &ColVec<'_>, bs: &BatchSel) -> Result<OwnedColVec, SiftError> {
    let n = usize::from(bs.n_raw);
    let mut arena = ByteArena::new();
    let mut views = vec![OffsetStrView::EMPTY; n];
    let mut valid = BitMask2048::ZERO;
    let mut all_valid = bs.all_active && matches!(src.valid, sift_vec::Validity::AllValid);
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];

    for r in bs.iter() {
        let idx = usize::from(r);
        if let Some(s) = src.str_at(idx, &mut tmp) {
            let (host, _) = url_host(s);
            views[idx] = OffsetStrView::intern(host, &mut arena)?;
            valid.set(idx);
        } else {
            all_valid = false;
        }
    }
    Ok(finish_str_col(views, arena, valid, all_valid, bs.n_raw))
}

/// Evaluates `SVD_CASE_STR`: `CASE WHEN cond[i] = cval[i] AND ... THEN src ELSE else_bytes END`.
pub fn derive_case_str(
    src: &ColVec<'_>,
    cond_cols: &[ColVec<'_>],
    cvals: &[i64],
    else_bytes: &[u8],
    bs: &BatchSel,
) -> Result<OwnedColVec, SiftError> {
    let n = usize::from(bs.n_raw);
    let mut arena = ByteArena::new();
    let else_ov = OffsetStrView::intern(else_bytes, &mut arena)?;
    let mut views = vec![OffsetStrView::EMPTY; n];
    let mut valid = BitMask2048::ZERO;
    let mut all_valid = bs.all_active;
    let mut tmp = [0u8; STRVIEW_INLINE_MAX];

    for r in bs.iter() {
        let idx = usize::from(r);
        let holds = cond_cols
            .iter()
            .zip(cvals.iter())
            .all(|(cc, &cv)| cc.int_at(idx) == Some(cv));
        if holds {
            if let Some(s) = src.str_at(idx, &mut tmp) {
                views[idx] = OffsetStrView::intern(s, &mut arena)?;
                valid.set(idx);
            } else {
                all_valid = false;
            }
        } else {
            views[idx] = else_ov;
            valid.set(idx);
        }
    }
    Ok(finish_str_col(views, arena, valid, all_valid, bs.n_raw))
}
