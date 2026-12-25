//! Schema leaf classification, skip_index parser, cell tagging, group overflow
//! detection, sparse column scatter, key-presence mask expansion, and granule
//! header census (`src/col/f2/{rel.c, view.c, maint.c}`).

use sift_granule::skip::skip_decl_take;

use crate::container::ByteRange;
use crate::le::{u16_at, u32_at};
use crate::tid_locate::GranuleDescC;

// Storage / cell / type / hint / tag constants matching `src/col/api/leaf.h` & `chunk_hint.h`.
const COLS_INT: u8 = 1;
const COLS_F4: u8 = 2;
const COLS_STR: u8 = 4;

const CELL_INT: i32 = 1;
const CELL_STR: i32 = 2;
const CELL_F8: i32 = 3;

const COLK_SCALAR: u8 = 1;
const COLK_GROUP: u8 = 2;

const COLT_BOOL: u8 = 1;
const COLT_NUMERIC: u8 = 7;
const COLT_DATE: u8 = 10;
const COLT_TIMESTAMP: u8 = 11;
const COLT_TIMESTAMPTZ: u8 = 12;
const COLT_UUID: u8 = 13;

const COLD_LOSSY: u16 = 0x0001;
const COLD_ASTEXT: u16 = 0x0002;
const COLD_DERIVED: u16 = 0x0020 | 0x0040;

const CHINT_AUTO: u8 = 0;
const CHINT_NUM64: u8 = 1;
const CHINT_UUID: u8 = 3;
const CHINT_BOOL: u8 = 5;
const CHINT_DOC_PRESENT: u8 = 9;
const CHINT_F4: u8 = 10;
const CHINT_ASTEXT: u8 = 0x80;

const COLTAG_UNKNOWN: u8 = 0;
const COLTAG_STRING: u8 = 1;
const COLTAG_OBJECT: u8 = 4;
const COLTAG_ARRAY: u8 = 5;
const COLTAG_JNULL: u8 = 7;
const COLTAG_UNSURE: u8 = 8;

use sift_abi::pg::USECS_PER_DAY;
const GRANULE_ROWS: i64 = 8192;
const GRANULE_MAGIC: u32 = 0x4752_4E32;

const MASK_ALL_ONE: i32 = 1;
const MASK_BITS: i32 = 2;

/// Maps `SiftColStore` to `SiftCellKind` (`sift_f2_def_kind`).
#[inline]
pub const fn def_kind(store: u8) -> i32 {
    if store == COLS_INT {
        CELL_INT
    } else if store == COLS_F4 || store == 3 {
        CELL_F8
    } else {
        CELL_STR
    }
}

/// Computes `SiftColHint` for a column leaf (`sift_f2_def_hint`).
#[inline]
pub const fn def_hint(
    store: u8,
    col_type: u8,
    lanes: u8,
    flags: u16,
    has_kinds: bool,
    is_present: bool,
) -> u8 {
    if store == COLS_INT && col_type == COLT_NUMERIC && lanes < 2 {
        CHINT_NUM64
    } else if store == COLS_INT && col_type == COLT_BOOL {
        if has_kinds && is_present {
            CHINT_DOC_PRESENT
        } else {
            CHINT_BOOL
        }
    } else if store == COLS_F4 {
        CHINT_F4
    } else if store == COLS_STR && col_type == COLT_UUID {
        CHINT_UUID
    } else if store == COLS_STR && (flags & COLD_ASTEXT) != 0 {
        CHINT_AUTO | CHINT_ASTEXT
    } else {
        CHINT_AUTO
    }
}

#[inline]
const fn is_bare_char(c: u8) -> bool {
    c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80
}

/// Extracts `(offset_in_path, len)` of a top-level JSONB key (`sift_f2_def_top_key`).
pub fn def_top_key(
    parent: i16,
    lane: u8,
    flags: u16,
    name: Option<&[u8]>,
    path: &[u8],
) -> Option<(usize, usize)> {
    if parent >= 0 || lane > 0 || path.is_empty() || (flags & COLD_DERIVED) != 0 {
        return None;
    }
    let name = name?;
    let nl = name.len();
    if path.len() <= nl || &path[..nl] != name || path[nl] != b'.' {
        return None;
    }
    let key = &path[nl + 1..];
    let mut k = 0usize;
    while k < key.len() && is_bare_char(key[k]) {
        k += 1;
    }
    if k > 0 && (k == key.len() || &key[k..] == b"[]") {
        Some((nl + 1, k))
    } else {
        None
    }
}

/// Checks whether a leaf is a map `#key` child (`sift_f2_def_map_key`).
#[inline]
pub fn def_map_key(parent: i16, path: &[u8]) -> bool {
    parent >= 0 && path.len() > 4 && path.ends_with(b"#key")
}

/// Checks whether a leaf is a manifest time-bound candidate (`is_time_leaf`).
#[inline]
pub const fn is_time_leaf(
    path_empty: bool,
    store: u8,
    lanes: u8,
    lane: u8,
    kind: u8,
    parent: i16,
    flags: u16,
    col_type: u8,
) -> bool {
    path_empty
        && store == COLS_INT
        && lanes < 2
        && lane == 0
        && kind == COLK_SCALAR
        && parent < 0
        && (flags & COLD_LOSSY) == 0
        && matches!(col_type, COLT_DATE | COLT_TIMESTAMP | COLT_TIMESTAMPTZ)
}

/// Descriptor passed to [`select_time_leaves`].
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct TimeLeafMetaC {
    pub parent: i16,
    pub flags: u16,
    pub store: u8,
    pub lanes: u8,
    pub lane: u8,
    pub kind: u8,
    pub col_type: u8,
    pub path_empty: bool,
    pub pad: [u8; 2],
}

/// Selects up to 2 manifest time columns: `key_cols` first, then table order (`time_leaves`).
pub fn select_time_leaves(key_cols: &[u16], cols: &[TimeLeafMetaC]) -> ([u16; 2], [i64; 2]) {
    let mut time_cols = [0u16; 2];
    let mut time_unit = [0i64; 2];
    let mut n = 0usize;

    let mut try_col = |c: usize| {
        if n >= 2 || c >= cols.len() {
            return;
        }
        let col1 = (c + 1) as u16;
        if time_cols[..n].contains(&col1) {
            return;
        }
        let m = &cols[c];
        if !is_time_leaf(
            m.path_empty,
            m.store,
            m.lanes,
            m.lane,
            m.kind,
            m.parent,
            m.flags,
            m.col_type,
        ) {
            return;
        }
        time_cols[n] = col1;
        time_unit[n] = if m.col_type == COLT_DATE {
            USECS_PER_DAY
        } else {
            1
        };
        n += 1;
    };
    for &kc in key_cols {
        try_col(usize::from(kc));
    }
    for c in 0..cols.len() {
        try_col(c);
    }
    (time_cols, time_unit)
}

/// Parses a single identifier (unquoted or double-quoted) up to `stops` (`:,`).
fn take_skip_ident(input: &str) -> Result<(String, &str), String> {
    let s = input.trim_start_matches(|c: char| c.is_ascii_whitespace());
    if let Some(after) = s.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = after.char_indices().peekable();
        while let Some((idx, ch)) = chars.next() {
            if ch == '"' {
                if let Some(&(_, '"')) = chars.peek() {
                    chars.next();
                    out.push('"');
                    continue;
                }
                let rest = after[idx + 1..].trim_start_matches(|c: char| c.is_ascii_whitespace());
                if let Some(first) = rest.chars().next()
                    && first != ':'
                    && first != ','
                {
                    return Err(format!(
                        "invalid list of column names: \"{rest}\" follows a quoted name"
                    ));
                }
                return Ok((out, rest));
            }
            out.push(ch);
        }
        return Err(format!(
            "invalid list of column names: the quote that opens at \"{s}\" is not closed"
        ));
    }
    let end = s.find([':', ',']).unwrap_or(s.len());
    let name = s[..end].trim_end_matches(|c: char| c.is_ascii_whitespace());
    Ok((name.to_owned(), &s[end..]))
}

/// Parses `skip_index` option string into per-leaf `SIFT_SKIP_DECL_*` flags
/// (`sift_f2_skip_decl` in `src/col/f2/rel.c`). Returns `Ok(None)` when no flag matches.
pub fn parse_skip_decl(
    opt: &str,
    col_names: &[Option<&str>],
    eligible: &[bool],
) -> Result<Option<Vec<u8>>, String> {
    if opt.is_empty() {
        return Ok(None);
    }
    let n = col_names.len().min(eligible.len());
    let mut decl = vec![0u8; n];
    let mut any = false;
    let mut p = opt;
    loop {
        p = p.trim_start_matches(|c: char| c.is_ascii_whitespace() || c == ',');
        if p.is_empty() {
            break;
        }
        let (name, rest) = take_skip_ident(p)?;
        let (flag, next) = skip_decl_take(rest);
        p = next;
        if flag != 0 && !name.is_empty() {
            for i in 0..n {
                if eligible[i] && col_names[i] == Some(name.as_str()) {
                    decl[i] |= flag;
                    any = true;
                    break;
                }
            }
        }
    }
    Ok(any.then_some(decl))
}

/// Computes `cell_tag` (`src/col/f2/rel.c`).
#[inline]
pub const fn cell_tag(isnull: bool, overflow: bool, tag: u8) -> u8 {
    if !isnull {
        tag
    } else if overflow {
        if tag == COLTAG_UNKNOWN {
            COLTAG_UNSURE
        } else {
            tag
        }
    } else if tag == COLTAG_JNULL {
        COLTAG_JNULL
    } else {
        0
    }
}

/// Finds shredded groups with `count > GRANULE_ROWS`, returning `(group_idx, new_tag)`
/// pairs (`sift_f2_overflow_large_groups` in `src/col/f2/rel.c`).
pub fn find_overflow_groups(
    kinds: &[u8],
    parents: &[i16],
    is_map_key: &[bool],
    isnull: &[bool],
    counts: &[i64],
) -> Vec<(usize, u8)> {
    let ncols = kinds
        .len()
        .min(parents.len())
        .min(is_map_key.len())
        .min(isnull.len())
        .min(counts.len());
    let mut out = Vec::new();
    for g in 0..ncols {
        if isnull[g] || kinds[g] != COLK_GROUP || counts[g] <= GRANULE_ROWS {
            continue;
        }
        let mut tag = COLTAG_ARRAY;
        for c in (g + 1)..ncols {
            if parents[c] == g as i16 && is_map_key[c] {
                tag = COLTAG_OBJECT;
                break;
            }
        }
        out.push((g, tag));
    }
    out
}

/// Expands a key-present vector mask (`SiftMaskState`) into `dst[0..cnt]` (`view.c`).
pub fn expand_keyp_mask(state: i32, mask: &[u64], cnt: usize, dst: &mut [bool]) {
    let n = cnt.min(dst.len());
    if state == MASK_ALL_ONE {
        for slot in &mut dst[..n] {
            *slot = true;
        }
    } else if state == MASK_BITS {
        for (i, slot) in dst[..n].iter_mut().enumerate() {
            let w = mask.get(i >> 6).copied().unwrap_or(0);
            *slot = ((w >> (i & 63)) & 1) != 0;
        }
    } else {
        for slot in &mut dst[..n] {
            *slot = false;
        }
    }
}

/// Scatters `vals[j]` into `dst[rows[j]]` (`sparse_view` / `sift_f2_decode_elem_view`).
pub fn scatter_copy<T: Copy>(rows: &[u16], vals: &[T], dst: &mut [T]) {
    for (&r, &v) in rows.iter().zip(vals.iter()) {
        let idx = usize::from(r);
        if idx < dst.len() {
            dst[idx] = v;
        }
    }
}

/// Collects row indices in `0..n` whose value is an exception payload (`view.c`).
pub fn collect_exc_rows(isnull: &[bool], tags: &[u8]) -> Vec<u32> {
    let n = isnull.len().min(tags.len());
    let mut out = Vec::new();
    for r in 0..n {
        if isnull[r] && (COLTAG_STRING..=COLTAG_ARRAY).contains(&tags[r]) {
            out.push(r as u32);
        }
    }
    out
}

/// Maps `SiftChunkRef.enc` to the 5-bucket codec class (`f2_codec_class`).
#[inline]
pub const fn chunk_codec_class(enc: u16) -> usize {
    match enc & 0x00FF {
        4 | 9 => 0,
        2 | 3 => 1,
        10 | 15 => 2,
        6 | 18 => 3,
        _ => 4,
    }
}

/// Mirror of `LeafCensus` (`src/col/f2/maint.c`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct LeafCensusC {
    pub nconst: i64,
    pub nfor: i64,
    pub npack: i64,
    pub ncodec: i64,
    pub ninline: i64,
    pub bytes: i64,
    pub dict_bytes: i64,
}

/// Plans `SiftByteRange` entries directly from `SiftGranuleDesc`s (`sift_f2_part_chunk_refs`).
pub fn plan_granule_hdr_ranges_gdir(
    gdir: &[GranuleDescC],
    has_sec: bool,
    sec_off: u64,
    sec_len: u64,
    hdrlen: u32,
) -> Result<Vec<ByteRange>, u32> {
    let mut out = Vec::with_capacity(gdir.len());
    for (g, gd) in gdir.iter().enumerate() {
        if !has_sec
            || gd.data_off.saturating_add(u64::from(hdrlen)) > sec_len
            || hdrlen > gd.data_len
        {
            return Err(g as u32);
        }
        out.push(ByteRange {
            off: sec_off.saturating_add(gd.data_off),
            len: hdrlen,
            dst_off: (g as u32).saturating_mul(hdrlen),
        });
    }
    Ok(out)
}

/// Plans `SiftByteRange` entries to read granule headers (`sift_f2_part_chunk_refs`).
/// Returns `Err(bad_granule_id)` if any granule lies outside `SEC_GRANULES`.
pub fn plan_granule_hdr_ranges(
    data_offs: &[u64],
    data_lens: &[u32],
    has_sec: bool,
    sec_off: u64,
    sec_len: u64,
    hdrlen: u32,
) -> Result<Vec<ByteRange>, u32> {
    let ng = data_offs.len().min(data_lens.len());
    let mut out = Vec::with_capacity(ng);
    for g in 0..ng {
        let off = data_offs[g];
        let dlen = data_lens[g];
        if !has_sec || off.saturating_add(u64::from(hdrlen)) > sec_len || hdrlen > dlen {
            return Err(g as u32);
        }
        out.push(ByteRange {
            off: sec_off.saturating_add(off),
            len: hdrlen,
            dst_off: (g as u32).saturating_mul(hdrlen),
        });
    }
    Ok(out)
}

/// Validates packed granule headers and accumulates `LeafCensusC` counts per column
/// (`f2_leaves` / `sift_f2_part_chunk_refs` in `maint.c`).
/// Returns `Err(bad_granule_id)` on corrupt magic or chunk count.
pub fn census_granule_hdrs(
    buf: &[u8],
    ng: usize,
    nchunks: u16,
    hdrlen: usize,
    census: &mut [LeafCensusC],
) -> Result<(), u32> {
    let ncols_in_part = usize::from(nchunks.saturating_sub(1));
    let limit = ncols_in_part.min(census.len());
    for g in 0..ng {
        let base = g * hdrlen;
        if base + hdrlen > buf.len() {
            return Err(g as u32);
        }
        let magic = u32_at(buf, base);
        let nc = u16_at(buf, base + 6);
        if magic != GRANULE_MAGIC || nc != nchunks {
            return Err(g as u32);
        }
        for (c, lc) in census[..limit].iter_mut().enumerate() {
            // Chunk 0 is _tid; column c is chunk c + 1 (16 bytes per SiftChunkRef at base + 16).
            let ref_off = base + 16 + (c + 1) * 16;
            let len = u32_at(buf, ref_off + 4);
            let enc = u16_at(buf, ref_off + 8);
            lc.bytes += i64::from(len);
            match chunk_codec_class(enc) {
                0 => lc.nconst += 1,
                1 => lc.nfor += 1,
                2 => lc.npack += 1,
                3 => lc.ninline += 1,
                _ => lc.ncodec += 1,
            }
        }
    }
    Ok(())
}
