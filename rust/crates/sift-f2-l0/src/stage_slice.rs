use crate::wire::{SIFT_BOUND_BYTES, fmix64};

pub const STAGE_SLICE_MAGIC: u32 = 1_398_032_178;
pub const SIFT_STAGE_CHUNK_ROWS: usize = 8192;
pub const SIFT_STAGE_CHUNK_TARGET_RAW: u64 = 262_144;
pub const STAGE_ENC_CONST: u8 = 0;
pub const STAGE_ENC_U8: u8 = 1;
pub const STAGE_ENC_U16: u8 = 2;
pub const STAGE_ENC_U32: u8 = 3;
pub const STAGE_ENC_RAW: u8 = 4;
pub const STAGE_COL_EMPTY: u8 = 1;
pub const STAGE_COL_ALL_NULL: u8 = 2;
pub const STAGE_COL_ALL_VALID: u8 = 4;
pub const STAGE_COL_HAS_TAG: u8 = 8;
pub const STAGE_COL_HAS_XPAY: u8 = 16;
pub const STAGE_COL_EMPTY_GROUP: u8 = 32;
pub const STAGE_CHUNK_ALL_FROZEN: u8 = 1;

#[inline]
pub fn row_at(perm: Option<&[i32]>, pos: usize) -> usize {
    match perm {
        Some(p) => p[pos] as usize,
        None => pos,
    }
}

#[inline]
pub(crate) fn put_uint(out: &mut Vec<u8>, v: u32, w: usize) {
    match w {
        1 => out.push(v as u8),
        2 => out.extend_from_slice(&(v as u16).to_ne_bytes()),
        _ => out.extend_from_slice(&v.to_ne_bytes()),
    }
}

pub(crate) fn put_u32_tag(
    out: &mut Vec<u8>,
    same: bool,
    first: u32,
    max_v: u32,
    n: usize,
) -> usize {
    if same {
        out.push(STAGE_ENC_CONST);
        out.extend_from_slice(&first.to_ne_bytes());
        return 0;
    }
    let w = if max_v <= u8::MAX as u32 {
        1
    } else if max_v <= u16::MAX as u32 {
        2
    } else {
        4
    };
    let tag = match w {
        1 => STAGE_ENC_U8,
        2 => STAGE_ENC_U16,
        _ => STAGE_ENC_RAW,
    };
    out.push(tag);
    out.reserve(n * w);
    w
}

pub(crate) fn put_i64_tag(out: &mut Vec<u8>, min_v: i64, span: u64, n: usize) -> usize {
    let (w, tag) = if span == 0 {
        (0usize, STAGE_ENC_CONST)
    } else if span <= u8::MAX as u64 {
        (1, STAGE_ENC_U8)
    } else if span <= u16::MAX as u64 {
        (2, STAGE_ENC_U16)
    } else if span <= u32::MAX as u64 {
        (4, STAGE_ENC_U32)
    } else {
        (8, STAGE_ENC_RAW)
    };
    out.push(tag);
    if w < 8 {
        out.extend_from_slice(&min_v.to_ne_bytes());
    }
    out.reserve(n * w);
    w
}

/// Encodes a slice `[lo, hi)` of `u32` values (optionally permuted and nullable)
/// using constant / u8 / u16 / raw width selection.
pub fn write_compact_u32s(
    vals: &[u32],
    isnull: Option<&[bool]>,
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    out: &mut Vec<u8>,
) {
    let mut first = 0u32;
    let mut max_v = 0u32;
    let mut have = false;
    let mut same = true;
    for k in lo..hi {
        let idx = row_at(perm, k);
        if isnull.is_some_and(|nu| nu[idx]) {
            continue;
        }
        let v = vals[idx];
        if !have {
            first = v;
            have = true;
        } else if v != first {
            same = false;
        }
        if v > max_v {
            max_v = v;
        }
    }
    let w = put_u32_tag(out, same, first, max_v, hi.saturating_sub(lo));
    if w > 0 {
        for k in lo..hi {
            let idx = row_at(perm, k);
            put_uint(out, vals[idx], w);
        }
    }
}

/// Encodes a slice `[lo, hi)` of `i64` values (optionally permuted and nullable)
/// using frame-of-reference width selection.
pub fn write_compact_ints(
    vals: &[i64],
    isnull: Option<&[bool]>,
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    out: &mut Vec<u8>,
) {
    let mut min_v = i64::MAX;
    let mut max_v = i64::MIN;
    for k in lo..hi {
        let idx = row_at(perm, k);
        if isnull.is_some_and(|nu| nu[idx]) {
            continue;
        }
        let v = vals[idx];
        if v < min_v {
            min_v = v;
        }
        if v > max_v {
            max_v = v;
        }
    }
    if min_v > max_v {
        min_v = 0;
        max_v = 0;
    }
    let span = (max_v as u64).wrapping_sub(min_v as u64);
    let w = put_i64_tag(out, min_v, span, hi.saturating_sub(lo));
    if w == 8 {
        for k in lo..hi {
            let idx = row_at(perm, k);
            out.extend_from_slice(&vals[idx].to_ne_bytes());
        }
    } else if w > 0 {
        for k in lo..hi {
            let idx = row_at(perm, k);
            let d = if isnull.is_some_and(|nu| nu[idx]) {
                0
            } else {
                (vals[idx] as u64).wrapping_sub(min_v as u64) as u32
            };
            put_uint(out, d, w);
        }
    }
}

/// Writes permuted fixed-width elements from `base` into `out`.
pub fn write_permuted_bytes(
    base: &[u8],
    elem_sz: usize,
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    out: &mut Vec<u8>,
) {
    let nvals = hi.saturating_sub(lo);
    match perm {
        None => {
            let start = lo * elem_sz;
            let end = start + nvals * elem_sz;
            out.extend_from_slice(&base[start..end]);
        }
        Some(p) => {
            out.reserve(nvals * elem_sz);
            for &row_i32 in &p[lo..hi] {
                let start = (row_i32 as usize) * elem_sz;
                out.extend_from_slice(&base[start..start + elem_sz]);
            }
        }
    }
}

/// Writes child element byte slices for permuted rows `[lo, hi)` using `estart`.
pub fn write_child_raw_bytes(
    estart: &[u32],
    perm: &[i32],
    lo: usize,
    hi: usize,
    base: &[u8],
    elem_sz: usize,
    out: &mut Vec<u8>,
) {
    for &row_i32 in &perm[lo..hi] {
        let r = row_i32 as usize;
        let e0 = estart[r] as usize;
        let e1 = estart[r + 1] as usize;
        if e1 > e0 {
            out.extend_from_slice(&base[e0 * elem_sz..e1 * elem_sz]);
        }
    }
}

/// Scans `[lo, hi)` column metadata (nulls, tags, exception lengths) and returns
/// `(flags, all_null, all_valid, has_tag, has_xpay)`.
pub fn scan_top_col_flags(
    isnull: &[bool],
    tag: &[u8],
    xplen: Option<&[u32]>,
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    empty_group: bool,
) -> (u8, bool, bool, bool, bool) {
    let mut flags = if empty_group {
        STAGE_COL_EMPTY_GROUP
    } else {
        0
    };
    let mut all_null = true;
    let mut all_valid = true;
    let mut has_tag = false;
    let mut has_xpay = false;
    for k in lo..hi {
        let idx = row_at(perm, k);
        let nu = isnull[idx];
        all_null &= nu;
        all_valid &= !nu;
        has_tag |= tag[idx] != 0;
        if let Some(xl) = xplen
            && xl[idx] > 0
        {
            has_xpay = true;
        }
    }
    if all_null {
        flags |= STAGE_COL_ALL_NULL;
    } else if all_valid {
        flags |= STAGE_COL_ALL_VALID;
    }
    if has_tag {
        flags |= STAGE_COL_HAS_TAG;
    }
    if has_xpay {
        flags |= STAGE_COL_HAS_XPAY;
    }
    (flags, all_null, all_valid, has_tag, has_xpay)
}

#[derive(Debug)]
pub struct WriteTopColMetaArgs<'a0, 'a1, 'a2, 'a3> {
    pub isnull: &'a0 [bool],
    pub tag: &'a1 [u8],
    pub perm: Option<&'a2 [i32]>,
    pub lo: usize,
    pub hi: usize,
    pub all_null: bool,
    pub all_valid: bool,
    pub has_tag: bool,
    pub out: &'a3 mut Vec<u8>,
}
/// Writes null flags and tag bytes for a top-level column slice `[lo, hi)`.
pub fn write_top_col_meta(
    WriteTopColMetaArgs {
        isnull,
        tag,
        perm,
        lo,
        hi,
        all_null,
        all_valid,
        has_tag,
        out,
    }: WriteTopColMetaArgs<'_, '_, '_, '_>,
) {
    let nvals = hi.saturating_sub(lo);
    if !all_null && !all_valid {
        out.reserve(nvals);
        match perm {
            None => {
                for &nu in &isnull[lo..hi] {
                    out.push(u8::from(nu));
                }
            }
            Some(p) => {
                for &row_i32 in &p[lo..hi] {
                    out.push(u8::from(isnull[row_i32 as usize]));
                }
            }
        }
    }
    if has_tag {
        match perm {
            None => out.extend_from_slice(&tag[lo..hi]),
            Some(p) => {
                out.reserve(nvals);
                for &row_i32 in &p[lo..hi] {
                    out.push(tag[row_i32 as usize]);
                }
            }
        }
    }
}

/// Summary statistics gathered over a permuted child column slice.
#[derive(Copy, Clone, Debug, Default)]
pub struct ChildColStats {
    pub nvals: usize,
    pub flags: u8,
    pub all_null: bool,
    pub all_valid: bool,
    pub has_tag: bool,
    pub has_xpay: bool,
    pub min_i: i64,
    pub max_i: i64,
    pub first_l: u32,
    pub max_l: u32,
    pub same_l: bool,
}

#[derive(Debug)]
pub struct ScanChildColStatsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6> {
    pub estart: &'a0 [u32],
    pub perm: &'a1 [i32],
    pub lo: usize,
    pub hi: usize,
    pub isnull: &'a2 [bool],
    pub tag: &'a3 [u8],
    pub xplen: Option<&'a4 [u32]>,
    pub ints: Option<&'a5 [i64]>,
    pub slens: Option<&'a6 [u32]>,
}
/// Computes metadata and value bounds for a permuted child column slice.
pub fn scan_child_col_stats(
    ScanChildColStatsArgs {
        estart,
        perm,
        lo,
        hi,
        isnull,
        tag,
        xplen,
        ints,
        slens,
    }: ScanChildColStatsArgs<'_, '_, '_, '_, '_, '_, '_>,
) -> ChildColStats {
    let mut st = ChildColStats {
        nvals: 0,
        flags: 0,
        all_null: true,
        all_valid: true,
        has_tag: false,
        has_xpay: false,
        min_i: i64::MAX,
        max_i: i64::MIN,
        first_l: 0,
        max_l: 0,
        same_l: true,
    };
    let mut have_l = false;
    for &row_i32 in &perm[lo..hi] {
        let r = row_i32 as usize;
        let e0 = estart[r] as usize;
        let e1 = estart[r + 1] as usize;
        st.nvals += e1 - e0;
        for j in e0..e1 {
            let nu = isnull[j];
            st.all_null &= nu;
            st.all_valid &= !nu;
            st.has_tag |= tag[j] != 0;
            if let Some(xl) = xplen
                && xl[j] > 0
            {
                st.has_xpay = true;
            }
            if !nu {
                if let Some(iv) = ints {
                    let v = iv[j];
                    st.min_i = st.min_i.min(v);
                    st.max_i = st.max_i.max(v);
                } else if let Some(lv) = slens {
                    let l = lv[j];
                    if !have_l {
                        st.first_l = l;
                        have_l = true;
                    } else if l != st.first_l {
                        st.same_l = false;
                    }
                    st.max_l = st.max_l.max(l);
                }
            }
        }
    }
    if st.nvals == 0 {
        st.flags = STAGE_COL_EMPTY;
        return st;
    }
    if st.all_null {
        st.flags |= STAGE_COL_ALL_NULL;
    } else if st.all_valid {
        st.flags |= STAGE_COL_ALL_VALID;
    }
    if st.has_tag {
        st.flags |= STAGE_COL_HAS_TAG;
    }
    if st.has_xpay {
        st.flags |= STAGE_COL_HAS_XPAY;
    }
    if st.min_i > st.max_i {
        st.min_i = 0;
        st.max_i = 0;
    }
    st
}

#[inline]
fn for_each_child_span(
    estart: &[u32],
    perm: &[i32],
    lo: usize,
    hi: usize,
    mut f: impl FnMut(usize, usize),
) {
    for &row_i32 in &perm[lo..hi] {
        let r = row_i32 as usize;
        f(estart[r] as usize, estart[r + 1] as usize);
    }
}

fn write_child_packed_uints(
    estart: &[u32],
    perm: &[i32],
    lo: usize,
    hi: usize,
    isnull: &[bool],
    all_valid: bool,
    w: usize,
    val_at: impl Fn(usize) -> u32,
    out: &mut Vec<u8>,
) {
    for_each_child_span(estart, perm, lo, hi, |e0, e1| {
        for (j, &nu) in isnull.iter().enumerate().take(e1).skip(e0) {
            let v = if !all_valid && nu { 0 } else { val_at(j) };
            put_uint(out, v, w);
        }
    });
}

#[derive(Debug)]
pub struct WriteChildIntsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub estart: &'a0 [u32],
    pub perm: &'a1 [i32],
    pub lo: usize,
    pub hi: usize,
    pub isnull: &'a2 [bool],
    pub ints: &'a3 [i64],
    pub st: &'a4 ChildColStats,
    pub out: &'a5 mut Vec<u8>,
}
/// Encodes permuted child column integer payloads given precomputed `stats`.
pub fn write_child_ints(
    WriteChildIntsArgs {
        estart,
        perm,
        lo,
        hi,
        isnull,
        ints,
        st,
        out,
    }: WriteChildIntsArgs<'_, '_, '_, '_, '_, '_>,
) {
    let span = (st.max_i as u64).wrapping_sub(st.min_i as u64);
    let w = put_i64_tag(out, st.min_i, span, st.nvals);
    if w == 8 {
        for_each_child_span(estart, perm, lo, hi, |e0, e1| {
            for &v in &ints[e0..e1] {
                out.extend_from_slice(&v.to_ne_bytes());
            }
        });
    } else if w > 0 {
        let min_u = st.min_i as u64;
        write_child_packed_uints(
            estart,
            perm,
            lo,
            hi,
            isnull,
            st.all_valid,
            w,
            |j| (ints[j] as u64).wrapping_sub(min_u) as u32,
            out,
        );
    }
}

#[derive(Debug)]
pub struct WriteChildStrLensArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub estart: &'a0 [u32],
    pub perm: &'a1 [i32],
    pub lo: usize,
    pub hi: usize,
    pub isnull: &'a2 [bool],
    pub slens: &'a3 [u32],
    pub st: &'a4 ChildColStats,
    pub out: &'a5 mut Vec<u8>,
}
/// Encodes permuted child column string lengths given precomputed `stats`.
pub fn write_child_str_lens(
    WriteChildStrLensArgs {
        estart,
        perm,
        lo,
        hi,
        isnull,
        slens,
        st,
        out,
    }: WriteChildStrLensArgs<'_, '_, '_, '_, '_, '_>,
) {
    let w = put_u32_tag(out, st.same_l, st.first_l, st.max_l, st.nvals);
    if w == 4 {
        for_each_child_span(estart, perm, lo, hi, |e0, e1| {
            for &l in &slens[e0..e1] {
                out.extend_from_slice(&l.to_ne_bytes());
            }
        });
    } else if w > 0 {
        write_child_packed_uints(
            estart,
            perm,
            lo,
            hi,
            isnull,
            st.all_valid,
            w,
            |j| slens[j],
            out,
        );
    }
}

/// Returns `true` if every row in `[lo, hi)` (optionally permuted) has
/// `xmin == frozen_xid && cmin == 0`.
pub fn all_rows_frozen(
    xmin: &[u32],
    cmin: &[u32],
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    frozen_xid: u32,
) -> bool {
    for k in lo..hi {
        let r = row_at(perm, k);
        if xmin[r] != frozen_xid || cmin[r] != 0 {
            return false;
        }
    }
    true
}

/// Writes `xmin` and `cmin` arrays for rows `[lo, hi)` when not all frozen.
pub fn write_xmin_cmin(
    xmin: &[u32],
    cmin: &[u32],
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    out: &mut Vec<u8>,
) {
    let nrows = hi.saturating_sub(lo);
    out.reserve(nrows * 8);
    match perm {
        None => {
            for &x in &xmin[lo..hi] {
                out.extend_from_slice(&x.to_ne_bytes());
            }
            for &c in &cmin[lo..hi] {
                out.extend_from_slice(&c.to_ne_bytes());
            }
        }
        Some(p) => {
            for &row_i32 in &p[lo..hi] {
                out.extend_from_slice(&xmin[row_i32 as usize].to_ne_bytes());
            }
            for &row_i32 in &p[lo..hi] {
                out.extend_from_slice(&cmin[row_i32 as usize].to_ne_bytes());
            }
        }
    }
}

/// Returns `true` if the element group has zero total elements across `[lo, hi)`.
pub fn is_group_empty(estart: &[u32], perm: Option<&[i32]>, lo: usize, hi: usize) -> bool {
    match perm {
        None => estart[hi] == estart[lo],
        Some(p) => {
            for &row_i32 in &p[lo..hi] {
                let r = row_i32 as usize;
                if estart[r + 1] > estart[r] {
                    return false;
                }
            }
            true
        }
    }
}

/// Encodes per-row element counts of a non-empty array group into `out`.
pub fn write_group_counts(
    estart: &[u32],
    perm: Option<&[i32]>,
    lo: usize,
    hi: usize,
    out: &mut Vec<u8>,
) {
    let nrows = hi.saturating_sub(lo);
    let mut first_c = 0u32;
    let mut max_c = 0u32;
    let mut same_c = true;
    for k in lo..hi {
        let r = row_at(perm, k);
        let cnt = estart[r + 1] - estart[r];
        if k == lo {
            first_c = cnt;
        } else if cnt != first_c {
            same_c = false;
        }
        max_c = max_c.max(cnt);
    }
    let w = put_u32_tag(out, same_c, first_c, max_c, nrows);
    if w > 0 {
        for k in lo..hi {
            let r = row_at(perm, k);
            let cnt = estart[r + 1] - estart[r];
            put_uint(out, cnt, w);
        }
    }
}

/// Encodes stage delete records relative to `rel_base` into `out`.
pub fn write_stage_dels(dels: &[(u32, u32, u32)], rel_base: u32, out: &mut Vec<u8>) {
    out.extend_from_slice(&(dels.len() as u32).to_ne_bytes());
    out.reserve(dels.len() * 12);
    for &(row_idx, xmax, cmax) in dels {
        out.extend_from_slice(&(row_idx - rel_base).to_ne_bytes());
        out.extend_from_slice(&xmax.to_ne_bytes());
        out.extend_from_slice(&cmax.to_ne_bytes());
    }
}

/// Computes power-of-two slot table size for `nended` delete records.
#[inline]
pub fn stage_del_hash_size(nended: usize) -> usize {
    (nended.max(1) as u64 * 2).next_power_of_two() as usize
}

/// Populates open-addressing hash slots (`1`-based indices) from a TID iterator.
pub fn stage_del_hash_fill(slots: &mut [u32], nended: usize, tid_at: impl Fn(usize) -> u64) {
    if slots.is_empty() {
        return;
    }
    let mask = slots.len() - 1;
    for i in 0..nended {
        let tid = tid_at(i);
        let mut h = (fmix64(tid) as usize) & mask;
        while slots[h] != 0 {
            h = (h + 1) & mask;
        }
        slots[h] = (i + 1) as u32;
    }
}

/// Probes open-addressing stage-delete hash table and returns the `0`-based index
/// of the matching record if found.
pub fn stage_del_hash_probe(
    slots: &[u32],
    mask: usize,
    tid: u64,
    tid_at: impl Fn(usize) -> u64,
) -> Option<usize> {
    if slots.is_empty() {
        return None;
    }
    let mut h = (fmix64(tid) as usize) & mask;
    while slots[h] != 0 {
        let idx = (slots[h] as usize) - 1;
        if tid_at(idx) == tid {
            return Some(idx);
        }
        h = (h + 1) & mask;
    }
    None
}

/// Binary searches permuted row keys in `[lo, hi)` for the first position whose
/// key is `>= bound` (`sift_stage_find_split_perm`).
pub fn stage_find_split_perm(
    keys: &[[u8; SIFT_BOUND_BYTES]],
    perm: &[i32],
    mut lo: usize,
    mut hi: usize,
    bound: &[u8; SIFT_BOUND_BYTES],
) -> usize {
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let r = perm[mid] as usize;
        if keys[r].as_slice() < bound.as_slice() {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo
}
