//! Safe Rust algorithms for hybrid zero-decode compaction:
//! subrange splitting, key-disjointness, byte-range streaming fill, granule zone/tstride/xid
//! classification, 1:1 interleave lineage matching, granule remap layout, derived-list dict
//! merging & section assembly, and point-directory wire assembly.
//!
//! Backs `src/col/f2/compact/{hybrid,hybrid_write,hybrid_dict,hybrid_encode,hybrid_lookup,hybrid_point,hybrid_splice}.c`.

pub(crate) use crate::compact_exec::SIFT_H_COMMITTED_OLD;
pub use crate::hybrid::SIFT_KEY_BYTES_MAX;
use sift_f2_wire::page::crc32c;

use crate::tiered::{
    SIFT_HYBRID_PART_MAX_BYTES, SIFT_HYBRID_PART_TARGET_BYTES, SIFT_MAX_PART_LEVEL,
};

pub(crate) const SIFT_KK_BOOL: u8 = 1;
pub(crate) const SIFT_KK_INT2: u8 = 2;
pub(crate) const SIFT_KK_INT4: u8 = 3;
pub(crate) const SIFT_KK_INT8: u8 = 4;
pub(crate) const SIFT_KK_FLOAT4: u8 = 5;
pub(crate) const SIFT_KK_FLOAT8: u8 = 6;
pub(crate) const SIFT_KK_UUID: u8 = 7;

pub(crate) const SIFT_GDESC_ALL_FROZEN: u32 = 1 << 0;
pub(crate) const SIFT_GDESC_SINGLE_XACT: u32 = 1 << 4;
pub use sift_abi::format::SIFT_PART_FLAG_UNKEYED;

pub(crate) const SIFT_H_COMMITTED_NEW: i32 = 2;

pub(crate) const SIFT_TSTRIDE_ROWS: usize = 256;
pub use sift_abi::format::{
    SIFT_ZONE_FLOAT, SIFT_ZONE_HAS_NAN, SIFT_ZONE_KEY_ALL_ABSENT, SIFT_ZONE_KEY_ALL_PRESENT,
    SIFT_ZONE_NONE,
};
pub(crate) const SIFT_ENC_KEY_ALL_PRESENT: u16 = 0x0800;
pub(crate) const SIFT_ENC_KEY_ALL_ABSENT: u16 = 0x1000;

pub(crate) const DERIVED_DICT_BYTES: u64 = 32u64 << 20;
pub(crate) const SIFT_POINT_MAGIC: u32 = 0x4454_4E50;
pub(crate) const SIFT_POINT_VERSION: u16 = 2;
pub(crate) const SIFT_GRANULE_MAGIC: u32 = 0x4752_4E32;

pub use sift_abi::align::align8_u64;

#[inline]
pub(crate) fn lead_key_prefix_len(nkey_cols: u8, lead_kind: u8, key_bytes: u8) -> usize {
    if nkey_cols <= 1 {
        return key_bytes as usize;
    }
    match lead_kind {
        SIFT_KK_BOOL => 2,
        SIFT_KK_INT2 | SIFT_KK_INT4 | SIFT_KK_INT8 | SIFT_KK_FLOAT4 | SIFT_KK_FLOAT8 => 9,
        SIFT_KK_UUID => 17,
        _ => key_bytes as usize,
    }
}

/// Multi-way key-disjoint range splitter (`choose_subrange_splits` in `hybrid_write.c`).
pub fn choose_subrange_splits(
    nkey_cols: u8,
    lead_kind: u8,
    key_bytes: u8,
    data_lens: &[u32],
    key_los: &[[u8; SIFT_KEY_BYTES_MAX]],
    key_his: &[[u8; SIFT_KEY_BYTES_MAX]],
    max_cuts: usize,
) -> Vec<u32> {
    let ng = data_lens.len().min(key_los.len()).min(key_his.len());
    let kb = (key_bytes as usize).min(SIFT_KEY_BYTES_MAX);
    let lkb = lead_key_prefix_len(nkey_cols, lead_kind, key_bytes).min(SIFT_KEY_BYTES_MAX);
    let total: u64 = data_lens
        .iter()
        .take(ng)
        .map(|&l| align8_u64(u64::from(l)))
        .sum();
    if total <= SIFT_HYBRID_PART_TARGET_BYTES || ng < 2 || max_cuts == 0 {
        return Vec::new();
    }
    let mut nparts = total.div_ceil(SIFT_HYBRID_PART_TARGET_BYTES).max(2) as usize;
    if nparts - 1 > max_cuts {
        nparts = max_cuts + 1;
    }
    let target_part = (total / (nparts as u64)).min(SIFT_HYBRID_PART_MAX_BYTES);
    let mut cuts = Vec::with_capacity(nparts - 1);
    let mut prev_g = 0usize;
    let mut prev_bytes = 0u64;

    for m in 1..nparts {
        if prev_g + 1 >= ng {
            break;
        }
        let want = (m as u64) * target_part;
        let find_best = |prefix_len: usize| -> Option<usize> {
            let mut acc = prev_bytes;
            let mut best_dist = u64::MAX;
            let mut best_g: Option<usize> = None;
            for g in (prev_g + 1)..ng {
                acc += align8_u64(u64::from(data_lens[g - 1]));
                if key_his[g - 1][..prefix_len] < key_los[g][..prefix_len] {
                    let dist = acc.abs_diff(want);
                    if dist < best_dist {
                        best_dist = dist;
                        best_g = Some(g);
                    }
                }
            }
            best_g
        };
        let Some(best_g) = find_best(lkb).or_else(|| find_best(kb)) else {
            break;
        };
        if best_g >= ng || best_g <= prev_g {
            break;
        }
        for &dl in &data_lens[prev_g..best_g] {
            prev_bytes += align8_u64(u64::from(dl));
        }
        cuts.push(best_g as u32);
        prev_g = best_g;
    }
    cuts
}

/// Returns true when all parts are keyed and their `[key_lo, key_hi]` bounds are strictly disjoint.
pub fn hybrid_parts_disjoint(
    flags: &[u16],
    key_los: &[[u8; SIFT_KEY_BYTES_MAX]],
    key_his: &[[u8; SIFT_KEY_BYTES_MAX]],
) -> bool {
    let n = flags.len().min(key_los.len()).min(key_his.len());
    if n <= 1 {
        return true;
    }
    if flags[..n]
        .iter()
        .any(|&f| (u32::from(f) & SIFT_PART_FLAG_UNKEYED) != 0)
    {
        return false;
    }
    let mut ord: Vec<usize> = (0..n).collect();
    sift_host::sort::sort_by(&mut ord[..], &mut |&a, &b| key_los[a].cmp(&key_los[b]));
    for w in ord.windows(2) {
        if key_his[w[0]] >= key_los[w[1]] {
            return false;
        }
    }
    true
}

/// Returns whether a granule can pass through zero-decode based on its XID state.
#[inline]
pub const fn hybrid_granule_xid_passable(
    gd_flags: u32,
    dom_level: u8,
    has_hc: bool,
    min_xid_valid: bool,
    xid_status: i32,
) -> bool {
    if (gd_flags & SIFT_GDESC_ALL_FROZEN) != 0 {
        return true;
    }
    if dom_level < SIFT_MAX_PART_LEVEL {
        return false;
    }
    if (gd_flags & SIFT_GDESC_SINGLE_XACT) == 0 || !has_hc || !min_xid_valid {
        return false;
    }
    xid_status == SIFT_H_COMMITTED_OLD || xid_status == SIFT_H_COMMITTED_NEW
}

/// Returns whether a pass-through `SINGLE_XACT` granule can be frozen in place.
#[inline]
pub const fn hybrid_pass_should_freeze(gd_flags: u32, has_hc: bool, xid_status: i32) -> bool {
    (gd_flags & SIFT_GDESC_ALL_FROZEN) == 0
        && (gd_flags & SIFT_GDESC_SINGLE_XACT) != 0
        && has_hc
        && xid_status == SIFT_H_COMMITTED_OLD
}

/// One copy/zero chunk planned for `hyb_fill_cb`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct HybFillChunk {
    pub gran_idx: u32,
    pub out_off: usize,
    pub in_rec_off: usize,
    pub copy_len: usize,
    pub zero_len: usize,
}

/// Plans all copy/zero chunks for one `hyb_fill_cb` call, advancing `*cur_at`.
pub fn plan_hyb_fill_chunks(
    dir_offs: &[u64],
    dir_lens: &[u32],
    cur_at: &mut u32,
    mut off: u64,
    mut n: u64,
) -> (bool, Vec<HybFillChunk>) {
    let ng = dir_offs.len().min(dir_lens.len());
    if ng == 0 || n == 0 {
        return (false, Vec::new());
    }
    let mut at = (*cur_at as usize).min(ng - 1);
    let mut reset = false;
    if off < dir_offs[at] {
        at = 0;
        reset = true;
    }
    let mut out_off = 0usize;
    let mut steps = Vec::new();
    while n > 0 {
        while at + 1 < ng && dir_offs[at] + align8_u64(u64::from(dir_lens[at])) <= off {
            at += 1;
        }
        let d_off = dir_offs[at];
        let d_len = u64::from(dir_lens[at]);
        let end = d_off + align8_u64(d_len);
        let take = n.min(end.saturating_sub(off));
        if take == 0 {
            break;
        }
        if off < d_off + d_len {
            let in_rec = off - d_off;
            let real = take.min(d_len - in_rec);
            steps.push(HybFillChunk {
                gran_idx: at as u32,
                out_off,
                in_rec_off: in_rec as usize,
                copy_len: real as usize,
                zero_len: (take - real) as usize,
            });
        } else {
            steps.push(HybFillChunk {
                gran_idx: at as u32,
                out_off,
                in_rec_off: 0,
                copy_len: 0,
                zero_len: take as usize,
            });
        }
        out_off += take as usize;
        off += take;
        n -= take;
    }
    *cur_at = at as u32;
    (reset, steps)
}

/// Input summary of one `SiftHybClassItem` for 1:1 rewritten-granule lineage matching.
#[derive(Copy, Clone, Debug)]
pub struct HybLineageItem {
    pub p: u16,
    pub g: u32,
    pub rewrite: bool,
    pub epoch_ok: bool,
    pub rows_in_epoch: bool,
    pub live_rows: u32,
    pub epoch_id: i64,
    pub lo: [u8; SIFT_KEY_BYTES_MAX],
    pub hi: [u8; SIFT_KEY_BYTES_MAX],
}

/// Computes 1:1 `(out_gran_idx, src_part, src_g)` lineage matches for rewritten granules.
pub fn match_interleave_rew_lineage(
    items: &[HybLineageItem],
    epoch_id: i64,
    key_bytes: u8,
    out_is_pass: &[bool],
    out_nrows: &[u32],
    aborted_dropped: u64,
    cross_granule: bool,
) -> Vec<(u32, u16, u32)> {
    if aborted_dropped != 0 || cross_granule {
        return Vec::new();
    }
    if !items
        .iter()
        .all(|it| !(it.rewrite && it.live_rows > 0 && !it.rows_in_epoch))
    {
        return Vec::new();
    }
    let kb = (key_bytes as usize).min(SIFT_KEY_BYTES_MAX);
    let ng = out_is_pass.len().min(out_nrows.len());
    let mut nrew_in = 0usize;
    let mut prev_hi: Option<&[u8]> = None;
    for it in items {
        if it.rewrite && it.live_rows > 0 && !it.epoch_ok {
            return Vec::new();
        }
        if it.rewrite && it.epoch_id == epoch_id && it.live_rows > 0 {
            if let Some(ph) = prev_hi
                && ph >= &it.lo[..kb]
            {
                return Vec::new();
            }
            prev_hi = Some(&it.hi[..kb]);
            nrew_in += 1;
        }
    }
    let nrew_out = out_is_pass[..ng].iter().filter(|&&p| !p).count();
    if nrew_in == 0 || nrew_in != nrew_out {
        return Vec::new();
    }
    let mut matches = Vec::with_capacity(nrew_in);
    let mut gi = 0usize;
    for it in items {
        if it.rewrite && it.epoch_id == epoch_id && it.live_rows > 0 {
            while gi < ng && out_is_pass[gi] {
                gi += 1;
            }
            if gi >= ng || out_nrows[gi] != it.live_rows {
                return Vec::new();
            }
            matches.push((gi as u32, it.p, it.g));
            gi += 1;
        }
    }
    matches
}

/// Computes zone-map summary for an integer column slice (`hybrid_encode.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ZoneIntOut {
    pub flags: u32,
    pub nnull: u32,
    pub min: i64,
    pub max: i64,
}

pub fn compute_zone_int(vals: &[i64], isnull: Option<&[u8]>, enc: u16) -> ZoneIntOut {
    let mut flags = SIFT_ZONE_NONE;
    let mut nnull = 0u32;
    let mut min = 0i64;
    let mut max = 0i64;
    for (r, &v) in vals.iter().enumerate() {
        if isnull.is_some_and(|m| m[r] != 0) {
            nnull += 1;
        } else if (flags & SIFT_ZONE_NONE) != 0 {
            min = v;
            max = v;
            flags &= !SIFT_ZONE_NONE;
        } else {
            min = min.min(v);
            max = max.max(v);
        }
    }
    if (enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
        flags |= SIFT_ZONE_KEY_ALL_ABSENT;
    }
    if (enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
        flags |= SIFT_ZONE_KEY_ALL_PRESENT;
    }
    ZoneIntOut {
        flags,
        nnull,
        min,
        max,
    }
}

/// Computes zone-map summary for a float64 column slice (`hybrid_encode.c`).
#[derive(Copy, Clone, Debug, Default)]
pub struct ZoneF8Out {
    pub flags: u32,
    pub nnull: u32,
    pub fmin: f64,
    pub fmax: f64,
}

pub fn compute_zone_f8(vals: &[f64], isnull: Option<&[u8]>, enc: u16) -> ZoneF8Out {
    let mut flags = SIFT_ZONE_NONE;
    let mut nnull = 0u32;
    let mut fmin = 0.0f64;
    let mut fmax = 0.0f64;
    for (r, &raw) in vals.iter().enumerate() {
        if isnull.is_some_and(|m| m[r] != 0) {
            nnull += 1;
        } else {
            let v = if raw == 0.0 { 0.0 } else { raw };
            flags |= SIFT_ZONE_FLOAT;
            if v.is_nan() {
                flags |= SIFT_ZONE_HAS_NAN;
            } else if (flags & SIFT_ZONE_NONE) != 0 {
                fmin = v;
                fmax = v;
                flags &= !SIFT_ZONE_NONE;
            } else {
                fmin = fmin.min(v);
                fmax = fmax.max(v);
            }
        }
    }
    if (enc & SIFT_ENC_KEY_ALL_ABSENT) != 0 {
        flags |= SIFT_ZONE_KEY_ALL_ABSENT;
    }
    if (enc & SIFT_ENC_KEY_ALL_PRESENT) != 0 {
        flags |= SIFT_ZONE_KEY_ALL_PRESENT;
    }
    ZoneF8Out {
        flags,
        nnull,
        fmin,
        fmax,
    }
}

/// Computes per-256-row time strides `(time_min, time_max)` (`hybrid_encode.c`).
pub fn compute_time_strides(vals: &[i64], isnull: Option<&[u8]>) -> Vec<(i64, i64)> {
    let cnt = vals.len();
    let n = cnt.div_ceil(SIFT_TSTRIDE_ROWS);
    let mut out = Vec::with_capacity(n);
    let mut t0 = 0usize;
    while t0 < cnt {
        let end = (t0 + SIFT_TSTRIDE_ROWS).min(cnt);
        let mut tmin = i64::MAX;
        let mut tmax = i64::MIN;
        for (r, &v) in vals[t0..end].iter().enumerate() {
            if isnull.is_none_or(|m| m[t0 + r] == 0) {
                tmin = tmin.min(v);
                tmax = tmax.max(v);
            }
        }
        out.push((tmin, tmax));
        t0 = end;
    }
    out
}

/// XID classification for one re-encoded granule slice (`hybrid_encode.c`).
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct GranuleXidSummary {
    pub all_frozen: bool,
    pub single_xact: bool,
    pub lo_xid: u32,
    pub hi_xid: u32,
    pub single_cmin: u32,
}

use sift_abi::xid::{xid_follows, xid_is_normal, xid_precedes};

/// Classifies `xmin`/`cmin` arrays of a re-encoded granule into frozen / single-xact / multi-xact.
pub fn classify_granule_xids(xmin: &[u32], cmin: &[u32]) -> GranuleXidSummary {
    let cnt = xmin.len().min(cmin.len());
    let mut all_frozen = true;
    let mut lo = 0u32;
    let mut hi = 0u32;
    for &x in &xmin[..cnt] {
        if xid_is_normal(x) {
            all_frozen = false;
            lo = if lo != 0 && xid_precedes(lo, x) {
                lo
            } else {
                x
            };
            hi = if hi != 0 && xid_follows(hi, x) { hi } else { x };
        }
    }
    if all_frozen || cnt == 0 {
        return GranuleXidSummary {
            all_frozen: true,
            single_xact: false,
            lo_xid: 0,
            hi_xid: 0,
            single_cmin: 0,
        };
    }
    let first_x = xmin[0];
    let first_c = cmin[0];
    let same_x =
        (0..cnt).all(|r| xid_is_normal(xmin[r]) && xmin[r] == first_x && cmin[r] == first_c);
    GranuleXidSummary {
        all_frozen: false,
        single_xact: same_x,
        lo_xid: lo,
        hi_xid: hi,
        single_cmin: if same_x { first_c } else { 0 },
    }
}

/// Chunk descriptor mirror matching `SiftChunkRef` (16 bytes) for `remap_layout`.
pub use sift_granule::types::ChunkRef as RemapChunkRef;

/// Result of laying out a remapped granule header and optional record bytes (`remap_layout`).
#[derive(Clone, Debug)]
pub struct RemapLayoutOut {
    pub data_len: u32,
    pub crc32c: u32,
    pub tid_end: u32,
    pub record: Option<Vec<u8>>,
}

/// Lays out a remapped granule header (`SiftGranuleHeader` + `SiftChunkRef[]`), computes its
/// CRC32C and `tid_end`, and optionally serializes the complete aligned record (`hybrid_dict.c`).
pub fn build_remap_granule_layout(
    nrows: u32,
    refs: &[RemapChunkRef],
    bodies: &[(&[u8], &[u8])],
    want_record: bool,
) -> Option<RemapLayoutOut> {
    let nchunks = refs.len();
    if bodies.len() != nchunks || nrows > u32::from(u16::MAX) || nchunks > usize::from(u16::MAX) {
        return None;
    }
    let hdrlen = 16usize + nchunks * 16;
    let mut hdr = Vec::with_capacity(hdrlen);
    hdr.extend_from_slice(&SIFT_GRANULE_MAGIC.to_le_bytes());
    hdr.extend_from_slice(&(nrows as u16).to_le_bytes());
    hdr.extend_from_slice(&(nchunks as u16).to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());
    hdr.extend_from_slice(&0u32.to_le_bytes());

    let mut pos = hdrlen as u64;
    let mut tid_end = 0u32;
    for (k, r) in refs.iter().enumerate() {
        let len = (bodies[k].0.len() + bodies[k].1.len()) as u64;
        if pos > u64::from(u32::MAX) || pos + len > u64::from(u32::MAX) {
            return None;
        }
        let off_u32 = pos as u32;
        let len_u32 = len as u32;
        if k == 0 {
            tid_end = off_u32.saturating_add(len_u32);
        }
        hdr.extend_from_slice(&off_u32.to_le_bytes());
        hdr.extend_from_slice(&len_u32.to_le_bytes());
        hdr.extend_from_slice(&r.enc.to_le_bytes());
        hdr.extend_from_slice(&r.flags.to_le_bytes());
        hdr.extend_from_slice(&r.nnonnull.to_le_bytes());
        pos = align8_u64(pos + len);
    }
    if pos > u64::from(u32::MAX) {
        return None;
    }
    let crc = crc32c(&hdr);
    let record = if want_record {
        let mut rec = Vec::with_capacity(pos as usize);
        rec.extend_from_slice(&hdr);
        for &(head, codes) in bodies {
            rec.extend_from_slice(head);
            rec.extend_from_slice(codes);
            let pad = (8 - (rec.len() & 7)) & 7;
            rec.resize(rec.len() + pad, 0);
        }
        Some(rec)
    } else {
        None
    };
    Some(RemapLayoutOut {
        data_len: pos as u32,
        crc32c: crc,
        tid_end,
        record,
    })
}

/// Merges derived-list string dictionaries into one deduplicated sorted wire blob plus
/// per-source code remap tables (`merge_dict` in `hybrid_lookup.c`).
pub fn merge_derived_dicts(
    sources: &[Vec<&[u8]>],
    budget_bytes: u64,
) -> Option<(Vec<u8>, Vec<Vec<u32>>)> {
    let total: usize = sources.iter().map(Vec::len).sum();
    if (total as u64) > budget_bytes / 24 {
        return None;
    }
    let mut refs: Vec<(&[u8], usize, usize)> = Vec::with_capacity(total);
    for (p, dict) in sources.iter().enumerate() {
        for (i, &s) in dict.iter().enumerate() {
            refs.push((s, p, i));
        }
    }
    sift_host::sort::sort_unstable_by(&mut refs[..], &mut |a, b| a.0.cmp(b.0));

    let mut maps: Vec<Vec<u32>> = sources.iter().map(|d| vec![0u32; d.len()]).collect();
    let mut unique: Vec<&[u8]> = Vec::new();
    let mut offs: Vec<u32> = vec![0];
    let mut off = 0u32;
    for &(s, p, i) in &refs {
        if unique.last().copied() != Some(s) {
            let next_count = (unique.len() + 1) as u64;
            let next_off = u64::from(off) + (s.len() as u64);
            if next_off + (next_count + 1) * 4 > DERIVED_DICT_BYTES {
                return None;
            }
            off = next_off as u32;
            offs.push(off);
            unique.push(s);
        }
        maps[p][i] = (unique.len() - 1) as u32;
    }
    let count = unique.len() as u32;
    let mut wire = Vec::with_capacity(4 + offs.len() * 4 + off as usize);
    wire.extend_from_slice(&count.to_le_bytes());
    for o in offs {
        wire.extend_from_slice(&o.to_le_bytes());
    }
    for s in unique {
        wire.extend_from_slice(s);
    }
    Some((wire, maps))
}

/// Serializes one `SiftDictEnc` into derived-dict wire format (`serialize_dict_enc`).
pub fn serialize_derived_dict(entries: &[&[u8]]) -> Option<Vec<u8>> {
    let count = entries.len() as u32;
    let mut offs = Vec::with_capacity(entries.len() + 1);
    offs.push(0u32);
    let mut off = 0u64;
    for &s in entries {
        off += s.len() as u64;
        if off + (u64::from(count) + 1) * 4 > DERIVED_DICT_BYTES {
            return None;
        }
        offs.push(off as u32);
    }
    let mut out = Vec::with_capacity(4 + offs.len() * 4 + off as usize);
    out.extend_from_slice(&count.to_le_bytes());
    for o in offs {
        out.extend_from_slice(&o.to_le_bytes());
    }
    for &s in entries {
        out.extend_from_slice(s);
    }
    Some(out)
}

/// Assembles `SEC_POINT` wire bytes (`SiftPointHdr` (8B) + adjusted `SiftPointCol[nkeep]` (32B) + body).
///
/// Each 32-byte `SiftPointCol` has `off_buckets` at bytes `20..24` and `off_entries` at bytes `24..28`.
pub fn assemble_point_dir_wire(cols: &[[u8; 32]], body: &[u8]) -> Vec<u8> {
    let nkeep = cols.len();
    let hdr_bytes = (8 + nkeep * 32) as u32;
    let mut out = Vec::with_capacity(hdr_bytes as usize + body.len());
    out.extend_from_slice(&SIFT_POINT_MAGIC.to_le_bytes());
    out.extend_from_slice(&SIFT_POINT_VERSION.to_le_bytes());
    out.extend_from_slice(&(nkeep as u16).to_le_bytes());
    for col in cols {
        let mut c = *col;
        let ob = u32::from_le_bytes([c[20], c[21], c[22], c[23]]).wrapping_add(hdr_bytes);
        let oe = u32::from_le_bytes([c[24], c[25], c[26], c[27]]).wrapping_add(hdr_bytes);
        c[20..24].copy_from_slice(&ob.to_le_bytes());
        c[24..28].copy_from_slice(&oe.to_le_bytes());
        out.extend_from_slice(&c);
    }
    out.extend_from_slice(body);
    out
}

/// Packs `(ptr, len)` string dictionary entries into contiguous `(offsets, bytes)` arrays
/// (`build_point_rew_dicts` in `hybrid_point.c`).
pub fn pack_str_dict_flat(entries: &[&[u8]]) -> (Vec<u32>, Vec<u8>) {
    let total: usize = entries.iter().map(|s| s.len()).sum();
    let mut offs = Vec::with_capacity(entries.len() + 1);
    let mut bytes = Vec::with_capacity(total.max(1));
    let mut cur = 0u32;
    for &s in entries {
        offs.push(cur);
        bytes.extend_from_slice(s);
        cur = cur.wrapping_add(s.len() as u32);
    }
    offs.push(cur);
    (offs, bytes)
}

/// Checks whether any preagg cube or its sketches read string dictionary codes for column `col`
/// (`cubes_read_codes` in `hybrid_dict.c`).
pub fn cubes_read_str_codes(
    flags: &[u8],
    enum_leaves: &[u16],
    dims: &[&[(u16, u8)]],
    dists: &[&[u16]],
    sketches: &[&[(u16, u16)]],
    col: u16,
) -> bool {
    const PCUBE_ELEM_ENUM: u8 = 1 << 4;
    const PDIM_NULLFLAG: u8 = 3;
    const PSK_HLL_BYTES: u16 = 3;
    for k in 0..flags.len() {
        if (flags[k] & PCUBE_ELEM_ENUM) != 0 && enum_leaves[k] == col {
            return true;
        }
        if dims[k]
            .iter()
            .any(|&(leaf, kind)| leaf == col && kind != PDIM_NULLFLAG)
        {
            return true;
        }
        if dists[k].contains(&col) {
            return true;
        }
        if sketches[k]
            .iter()
            .any(|&(leaf, kind)| kind == PSK_HLL_BYTES && leaf == col)
        {
            return true;
        }
    }
    false
}

/// Checks whether a `SiftHybridIn` part's granules are ordered as exact pass-through concat
/// (`source == hx->ngens` tracking in `emit_subpart`), and computes cumulative `data_off`,
/// `row_base`, `pmin`, `pmax`, and `unfrozen` across all output granules.
#[derive(Copy, Clone, Debug, Default)]
pub struct EmitGranSummary {
    pub is_pass: bool,
    pub src_part: u16,
    pub src_g: u32,
    pub data_len: u32,
    pub nrows: u32,
    pub flags: u32,
    pub min_xid: u64,
    pub max_xid: u64,
}

#[derive(Clone, Debug, Default)]
pub struct EmitDirLayout {
    pub data_offs: Vec<u64>,
    pub row_bases: Vec<u64>,
    pub gtotal: u64,
    pub nrows: u64,
    pub pmin: u64,
    pub pmax: u64,
    pub unfrozen: bool,
    pub all_concat: bool,
}

pub fn compute_emit_dir_layout(grans: &[EmitGranSummary], in_ngranules: &[u32]) -> EmitDirLayout {
    let ng = grans.len();
    let mut data_offs = Vec::with_capacity(ng);
    let mut row_bases = Vec::with_capacity(ng);
    let mut gtotal = 0u64;
    let mut nrows = 0u64;
    let mut pmin = 0u64;
    let mut pmax = 0u64;
    let mut unfrozen = false;
    let mut source: i32 = 0;
    let mut source_g = 0u32;

    for g in grans {
        if !g.is_pass || i32::from(g.src_part) != source || g.src_g != source_g {
            source = -1;
        } else {
            source_g += 1;
            if source_g == in_ngranules[source as usize] {
                source += 1;
                source_g = 0;
            }
        }
        data_offs.push(gtotal);
        row_bases.push(nrows);
        gtotal = gtotal.saturating_add(align8_u64(u64::from(g.data_len)));
        nrows = nrows.saturating_add(u64::from(g.nrows));
        if g.min_xid != 0 && (pmin == 0 || g.min_xid < pmin) {
            pmin = g.min_xid;
        }
        if g.max_xid != 0 && (pmax == 0 || g.max_xid > pmax) {
            pmax = g.max_xid;
        }
        if (g.flags & SIFT_GDESC_ALL_FROZEN) == 0 {
            unfrozen = true;
        }
    }
    EmitDirLayout {
        data_offs,
        row_bases,
        gtotal,
        nrows,
        pmin,
        pmax,
        unfrozen,
        all_concat: source == in_ngranules.len() as i32,
    }
}

/// Disposition for a remapped pass granule during hybrid compaction.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HybridRemapStore {
    /// Keep the remapped record buffer in memory (`og.rec`).
    CacheInMem,
    /// Spill the remapped record sequentially to a temporary `BufFile` and free `tmp_rec`.
    SpillToFile,
}

/// Decide whether to cache a remapped pass granule in memory or spill it to a
/// temporary file (75% memory-budget threshold: `mem_used < (budget * 3) / 4`).
#[inline]
pub const fn hybrid_remap_store_policy(
    has_mem_tracker: bool,
    mem_used: usize,
    budget: usize,
) -> HybridRemapStore {
    if has_mem_tracker && mem_used < (budget.saturating_mul(3)) / 4 {
        HybridRemapStore::CacheInMem
    } else {
        HybridRemapStore::SpillToFile
    }
}

/// PG `BufFile` physical segment size is 1 GiB (`MAX_PHYSICAL_FILESIZE = 1 << 30`).
pub const HYBRID_BUFFILE_SEG_SHIFT: u32 = 30;
pub const HYBRID_BUFFILE_SEG_MASK: u64 = (1u64 << HYBRID_BUFFILE_SEG_SHIFT) - 1;

/// Sequential spill offset tracker for remapped pass granules.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct HybridSpillCursor {
    pub next_off: u64,
    pub granules_spilled: u32,
}

impl HybridSpillCursor {
    #[inline]
    pub const fn new() -> Self {
        Self {
            next_off: 0,
            granules_spilled: 0,
        }
    }

    /// Reserve `data_len` sequential bytes and return the starting offset.
    #[inline]
    pub fn alloc(&mut self, data_len: u32) -> u64 {
        let off = self.next_off;
        self.next_off = self.next_off.saturating_add(u64::from(data_len));
        self.granules_spilled = self.granules_spilled.saturating_add(1);
        off
    }

    /// Split a sequential byte offset into PostgreSQL `BufFileSeek` `(fileno, offset)`.
    #[inline]
    pub const fn seek_pos(off: u64) -> (i32, i64) {
        (
            (off >> HYBRID_BUFFILE_SEG_SHIFT) as i32,
            (off & HYBRID_BUFFILE_SEG_MASK) as i64,
        )
    }
}
