//! Pure safe-Rust auxiliary-section validator (`src/col/f2/check_aux.c`).
//!
//! Validates byte-level section formats for `sift.check()` without reading past input bounds.
//! `SEC_PREAGG` validation lives in sibling module `check_aux_preagg`.

use core::ffi::CStr;

pub use crate::f2_root::check_aux_preagg::check_preagg;

pub const SEC_DICTS: u16 = 0x0004;
pub const SEC_VERS: u16 = 0x0100;
pub const SEC_TID_INDEX: u16 = 0x0101;
pub const SEC_TID_OFFSETS: u16 = 0x0105;
pub(crate) const SEC_GRANULE_TSTRIDE: u16 = 0x0110;
pub const SEC_VARIANT_EXC: u16 = 0x0111;
pub const SEC_ZONES: u16 = 0x0200;
pub const SEC_PREAGG: u16 = 0x0201;
pub const SEC_POINT: u16 = 0x0209;
pub(crate) const SEC_KEY_MARKS: u16 = 0x020D;
pub(crate) const SEC_COL_STATS: u16 = 0x020E;
pub const SEC_RANGE_ZONES: u16 = 0x020F;
pub(crate) const SEC_DERIVED_LIST: u16 = 0x0210;
pub(crate) const SEC_AGG_TOTALS: u16 = 0x0216;
pub(crate) const SEC_LOOKUP_DEPS: u16 = 0x021B;
pub(crate) const SEC_LOOKUP_RAW_CUBE: u16 = 0x021C;
pub(crate) const SEC_MERGEABLE_STATS: u16 = 0x021D;
pub(crate) const SEC_PREAGG_CELL_COUNTS: u16 = 0x0221;
pub(crate) const SEC_LOOKUP_ROUTE: u16 = 0x0222;
pub(crate) const SEC_TIME_DAYMASK: u16 = 0x0223;
pub(crate) const SEC_SCHEMA_DEFAULTS: u16 = 0x0305;

const CHECKED_TAGS: &[u16] = &[
    SEC_DICTS,
    SEC_VERS,
    SEC_TID_INDEX,
    SEC_TID_OFFSETS,
    SEC_ZONES,
    SEC_PREAGG,
    SEC_PREAGG_CELL_COUNTS,
    SEC_DERIVED_LIST,
    SEC_LOOKUP_DEPS,
    SEC_LOOKUP_RAW_CUBE,
    SEC_LOOKUP_ROUTE,
    SEC_GRANULE_TSTRIDE,
    SEC_RANGE_ZONES,
    SEC_VARIANT_EXC,
    SEC_KEY_MARKS,
    SEC_TIME_DAYMASK,
    SEC_COL_STATS,
    SEC_MERGEABLE_STATS,
    SEC_POINT,
    SEC_AGG_TOTALS,
    SEC_SCHEMA_DEFAULTS,
];

const SIZE_ZONE: u64 = 24;
const SIZE_TID_INDEX: u64 = 24;
const SIZE_ROW_VER: u64 = 8;
const SIZE_RANGE_ZONE: u64 = 48;
const SIZE_VARIANT_EXC: u64 = 16;
const SIZE_GRAN_HDR_PREFIX: u64 = 16;
const SIZE_CHUNK_REF: u64 = 16;
const SIZE_DICTS_ENTRY: u64 = 24;
const SIZE_POINT_HDR: u64 = 8;
const SIZE_POINT_COL: u64 = 32;
const SIZE_COL_PROMO: u64 = 8;
const SIZE_COL_IDENTITY: u64 = 8;

const GDESC_ALL_FROZEN: u16 = 1 << 0;
const GDESC_SINGLE_XACT: u16 = 1 << 4;

const DICT_KIND_STR: u16 = 0;
const DICT_KIND_ZSTD: u16 = 2;
const ZSTD_DICT_MIN_BYTES: u64 = 1024;
const ZSTD_DICT_MAX_BYTES: u64 = 16384;

const POINT_MAGIC: u32 = 0x4454_4E50;
const POINT_VERSION: u16 = 2;
const POINT_MAX_COLS: u16 = 8;
const POINT_MAX_COMP: u8 = 4;
const POINT_ROW_BITS: u32 = 13;

const DERIVED_LEAF_BASE: u16 = 0xFF00;
const KEY_ORDER_MAX: usize = 8;
const SCHEMA_EXT_PROMO: u16 = 0x0100;
const SCHEMA_EXT_ATTNUM: u16 = 0x0400;

/// Minimal granule descriptor fields required by `check_aux`.
#[derive(Debug, Clone, Copy, Default)]
pub struct AuxGranDesc {
    pub data_len: u32,
    pub nrows: u16,
    pub flags: u16,
}

/// Safe view of `SiftAuxPart`.
#[derive(Debug, Clone, Copy)]
pub struct AuxPartView<'a> {
    pub ngranules: u32,
    pub ncols: u16,
    pub dir: &'a [AuxGranDesc],
    pub has_km_spec: bool,
    pub dict_n: Option<&'a [u32]>,
    pub nderived: u16,
    pub derived_n: [u32; 2],
    pub compact_vers: bool,
}

/// Decoded `SEC_SCHEMA` metadata.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AuxSchemaOut {
    pub ncols: i32,
    pub nsort: i32,
    pub sort_cols: [u16; KEY_ORDER_MAX],
    pub sort_flags: [u8; KEY_ORDER_MAX],
    pub ids_off: Option<usize>,
}

/// External validator hooks for sections whose implementation lives in other C/Rust modules.
pub trait AuxExternalHooks {
    fn check_vers_v2(&mut self, sec: &[u8], rows: u64) -> Option<&'static CStr>;
    fn check_dist_packed(&mut self, ref_bytes: &[u8; 8], set: &[u8]) -> bool;
    fn check_sketch_spec(&mut self, spec_bytes: &[u8; 8], ncols: u16) -> bool;
    fn check_sketch_blob(&mut self, is_hll: bool, blob: &[u8]) -> bool;
    fn unpack_byte_dir_gran(
        &mut self,
        is_soa: bool,
        cd_raw: &[u8],
        raw: &[u8],
        out: &mut Vec<u8>,
    ) -> Option<u32>;
}

#[inline]
pub(super) fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

pub(super) use sift_abi::align::align8_u64 as align8;

#[inline]
pub(super) fn read_u16(b: &[u8], off: usize) -> u16 {
    u16::from_ne_bytes([b[off], b[off + 1]])
}

#[inline]
pub(super) fn read_u32(b: &[u8], off: usize) -> u32 {
    u32::from_ne_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

#[inline]
pub(super) fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_ne_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline]
pub(super) fn read_i64(b: &[u8], off: usize) -> i64 {
    i64::from_ne_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}

#[inline]
pub(super) fn read_f64(b: &[u8], off: usize) -> f64 {
    f64::from_bits(read_u64(b, off))
}

#[inline]
pub(super) fn dict_strings(p: &AuxPartView<'_>, col: u16) -> u32 {
    if col >= DERIVED_LEAF_BASE && col < DERIVED_LEAF_BASE.saturating_add(p.nderived) {
        let idx = (col - DERIVED_LEAF_BASE) as usize;
        return p.derived_n.get(idx).copied().unwrap_or(0);
    }
    match p.dict_n {
        Some(dn) if col < p.ncols && (col as usize) < dn.len() => dn[col as usize],
        _ => 0,
    }
}

pub(super) fn words_ascend(sec: &[u8], off: u64, nwords: u64, last: u32) -> bool {
    let mut prev = 0u32;
    let base = off as usize;
    for i in 0..(nwords as usize) {
        let w = read_u32(sec, base + i * 4);
        if w < prev || (i == 0 && w != 0) {
            return false;
        }
        prev = w;
    }
    prev == last
}

#[inline]
pub fn aux_checked(tag: u16) -> bool {
    CHECKED_TAGS.contains(&tag)
}

pub(crate) fn vers_rows(p: &AuxPartView<'_>) -> u64 {
    let mut rows = 0u64;
    for g in 0..(p.ngranules as usize).min(p.dir.len()) {
        if (p.dir[g].flags & (GDESC_ALL_FROZEN | GDESC_SINGLE_XACT)) == 0 {
            rows += u64::from(p.dir[g].nrows);
        }
    }
    rows
}

pub fn aux_check_absent(p: &AuxPartView<'_>, tag: u16) -> Option<&'static CStr> {
    if tag == SEC_VERS && vers_rows(p) > 0 {
        Some(c"the part has no row versions and some of its granules keep them")
    } else {
        None
    }
}

pub fn check_zones(p: &AuxPartView<'_>, len: u64) -> Option<&'static CStr> {
    if len == u64::from(p.ncols) * u64::from(p.ngranules) * SIZE_ZONE {
        None
    } else {
        Some(c"the zones are not one for each column and granule")
    }
}

pub fn check_tid_index(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    if (sec.len() as u64) != u64::from(p.ngranules) * SIZE_TID_INDEX {
        return Some(c"the row address index is not one entry for each granule");
    }
    for g in 0..(p.ngranules as usize).min(p.dir.len()) {
        let base = g * (SIZE_TID_INDEX as usize);
        let tid_min = read_u64(sec, base);
        let tid_max = read_u64(sec, base + 8);
        if p.dir[g].nrows > 0 && tid_min > tid_max {
            return Some(c"a granule's least row address is above its greatest");
        }
    }
    None
}

pub fn check_tid_offsets(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    if (sec.len() as u64) != u64::from(p.ngranules) * 4 {
        return Some(c"the row address offsets are not one for each granule");
    }
    let min_end = SIZE_GRAN_HDR_PREFIX + (u64::from(p.ncols) + 1) * SIZE_CHUNK_REF;
    for g in 0..(p.ngranules as usize).min(p.dir.len()) {
        let end = u64::from(read_u32(sec, g * 4));
        if end > u64::from(p.dir[g].data_len) || end < min_end {
            return Some(
                c"the row addresses of a granule end past its bytes, or inside its header",
            );
        }
    }
    None
}

pub fn check_vers(
    p: &AuxPartView<'_>,
    sec: &[u8],
    hooks: &mut impl AuxExternalHooks,
) -> Option<&'static CStr> {
    let vr = vers_rows(p);
    if p.compact_vers {
        return hooks.check_vers_v2(sec, vr);
    }
    if (sec.len() as u64) == vr * SIZE_ROW_VER {
        None
    } else {
        Some(c"the row versions are not one for each row of the granules that keep them")
    }
}

pub(crate) fn check_granule_entries(
    p: &AuxPartView<'_>,
    sec: &[u8],
    size: usize,
) -> Option<&'static CStr> {
    if size == 0 || !sec.len().is_multiple_of(size) {
        return Some(c"the entries are not whole");
    }
    let mut prev = 0u32;
    let mut at = 0usize;
    while at < sec.len() {
        let g = read_u32(sec, at);
        let col = read_u16(sec, at + 4);
        if g >= p.ngranules || col >= p.ncols || g < prev {
            return Some(
                c"an entry names a granule or a column the part does not have, or the granules do not ascend",
            );
        }
        prev = g;
        at += size;
    }
    None
}

pub fn check_range_zones(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    check_granule_entries(p, sec, SIZE_RANGE_ZONE as usize)
}

pub fn check_variant_exc(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    check_granule_entries(p, sec, SIZE_VARIANT_EXC as usize)
}

pub fn check_dicts(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    let len = sec.len() as u64;
    if len < 8 {
        return Some(c"the dictionaries are shorter than their header");
    }
    let count = read_u32(sec, 0);
    let table = 8 + u64::from(count) * SIZE_DICTS_ENTRY;
    if count > u32::from(p.ncols) || table > len {
        return Some(
            c"the directory of the dictionaries has more entries than the part has columns, or is past their end",
        );
    }
    for i in 0..(count as usize) {
        let base = 8 + i * (SIZE_DICTS_ENTRY as usize);
        let col = read_u16(sec, base);
        let nchunks = read_u16(sec, base + 2);
        let n = read_u32(sec, base + 4);
        let off = read_u64(sec, base + 8);
        let elen = read_u64(sec, base + 16);
        let kind = nchunks >> 12;
        if col >= p.ncols || kind > DICT_KIND_ZSTD || off < table || !range_within(off, elen, len) {
            return Some(
                c"a dictionary names a column or a kind the part does not have, or lies outside its bytes",
            );
        }
        if kind == DICT_KIND_STR && n == 0 {
            return Some(c"a dictionary of strings holds none");
        }
        if kind == DICT_KIND_ZSTD
            && (elen != u64::from(n)
                || !(ZSTD_DICT_MIN_BYTES..=ZSTD_DICT_MAX_BYTES).contains(&elen))
        {
            return Some(c"a zstd dictionary has a length this build does not read");
        }
    }
    None
}

pub fn check_point(p: &AuxPartView<'_>, sec: &[u8]) -> Option<&'static CStr> {
    let len = sec.len() as u64;
    if len < SIZE_POINT_HDR {
        return Some(c"the point directory is shorter than its header");
    }
    let magic = read_u32(sec, 0);
    let version = read_u16(sec, 4);
    let ncols = read_u16(sec, 6);
    if magic != POINT_MAGIC
        || version != POINT_VERSION
        || ncols == 0
        || ncols > POINT_MAX_COLS
        || !range_within(SIZE_POINT_HDR, u64::from(ncols) * SIZE_POINT_COL, len)
    {
        return Some(c"the point directory has a header this build does not read");
    }
    for k in 0..(ncols as usize) {
        let base = (SIZE_POINT_HDR as usize) + k * (SIZE_POINT_COL as usize);
        let nleaves = sec[base + 9];
        let log2_buckets = read_u32(sec, base + 12);
        let nentries = read_u32(sec, base + 16);
        let off_buckets = u64::from(read_u32(sec, base + 20));
        let off_entries = u64::from(read_u32(sec, base + 24));
        let nb = 1u64 << log2_buckets.min(32);
        if nleaves == 0
            || nleaves > POINT_MAX_COMP
            || !(1..=31).contains(&log2_buckets)
            || !range_within(off_buckets, (nb + 1) * 4, len)
            || !range_within(off_entries, u64::from(nentries) * 4, len)
        {
            return Some(c"a key of the point directory lies past its end");
        }
        if !words_ascend(sec, off_buckets, nb + 1, nentries) {
            return Some(
                c"the buckets of a key of the point directory do not ascend from 0 to its entries",
            );
        }
        let ent_base = off_entries as usize;
        let row_mask = (1u32 << POINT_ROW_BITS) - 1;
        for i in 0..(nentries as usize) {
            let r = read_u32(sec, ent_base + i * 4);
            let g = r >> POINT_ROW_BITS;
            let row = r & row_mask;
            if g >= p.ngranules
                || (g as usize) >= p.dir.len()
                || row >= u32::from(p.dir[g as usize].nrows)
            {
                return Some(c"an entry of the point directory names a row the part does not have");
            }
        }
    }
    None
}

pub fn check_schema(ncols: u16, sec: &[u8]) -> Result<AuxSchemaOut, &'static CStr> {
    let len = sec.len() as u64;
    if len < 4 {
        return Err(c"the schema is shorter than its header");
    }
    let h0 = read_u16(sec, 0);
    let h1 = read_u16(sec, 2);
    if h0 != ncols {
        return Err(c"the schema names another number of columns than the part has");
    }
    let nsort = usize::from(h1 & 0x00FF);
    let mut off = (4 + u64::from(h0) + 1) & !1;
    if nsort > KEY_ORDER_MAX || off + (nsort as u64) * 3 > len {
        return Err(c"the schema does not hold the sort columns it names");
    }
    let mut out = AuxSchemaOut {
        ncols: i32::from(h0),
        nsort: nsort as i32,
        ..AuxSchemaOut::default()
    };
    let o = off as usize;
    for k in 0..nsort {
        let sc = read_u16(sec, o + k * 2);
        if sc >= h0 {
            return Err(c"the schema sorts by a column the part does not have");
        }
        out.sort_cols[k] = sc;
        out.sort_flags[k] = sec[o + nsort * 2 + k];
    }
    off += (nsort as u64) * 3;
    if (h1 & SCHEMA_EXT_PROMO) != 0 {
        off = align8(off);
        if off + 2 > len {
            return Err(c"the schema does not hold its promotions");
        }
        let npromo = read_u16(sec, off as usize);
        off = align8(off + 2) + u64::from(npromo) * SIZE_COL_PROMO;
        if off > len {
            return Err(c"the schema does not hold its promotions");
        }
    }
    if (h1 & SCHEMA_EXT_ATTNUM) != 0 {
        off = align8(off);
        if off + u64::from(h0) * SIZE_COL_IDENTITY > len {
            return Err(c"the schema does not hold the identities of its columns");
        }
        out.ids_off = Some(off as usize);
    }
    Ok(out)
}
