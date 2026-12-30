//! Pure-Rust lookup-dependency slot validation and sorted/packed set intersection (`#![forbid(unsafe_code)]`).

use crate::lookup::{
    SIFT_KJ_SPEC_ENC_TAG, SIFT_LDEP_CODEC_BLOOM_ONLY, SIFT_LDEP_CODEC_FIXED64,
    SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_BYPASS_ONLY,
    SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_CANDIDATE_ONLY,
    SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_HAS_REFS, SIFT_LDEP_SLOT_MAP_COMPLETE,
    SIFT_LOOKUP_DEPS_VERSION_V2, ldep_unpack_bits,
};

#[derive(Copy, Clone, Debug, Default)]
pub struct LookupDepsSlotMeta {
    pub flags: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub fk_min: i64,
    pub fk_max: i64,
}

#[inline]
pub const fn deps_spec_valid(spec: u64) -> bool {
    (spec >> 48) == SIFT_KJ_SPEC_ENC_TAG
        && ((spec >> 32) & 0xFFFF) != 0
        && ((spec >> 16) & 0xFFFF) != 0
}

#[inline]
pub const fn deps_codec_valid(codec: u16, version: u16, is_fk: bool) -> bool {
    codec == SIFT_LDEP_CODEC_NONE
        || codec == SIFT_LDEP_CODEC_FIXED64
        || codec == SIFT_LDEP_CODEC_BLOOM_ONLY
        || (is_fk && version == SIFT_LOOKUP_DEPS_VERSION_V2 && codec == SIFT_LDEP_CODEC_PACKED_OFF)
}

#[inline]
pub const fn deps_range_ok(off: u32, bytes: u64, dir_end: u64, len: u64) -> bool {
    bytes == 0 || (off as u64 >= dir_end && off as u64 <= len && bytes <= len - off as u64)
}

#[inline]
pub const fn ldep_packed_bytes(n: u32, bw: u8) -> u64 {
    1 + ((n as u64) * (bw as u64)).div_ceil(8)
}

#[inline]
pub fn ldep_load_i64_elem(base: &[u8], fk_min: i64, bw: u8, packed: bool, idx: u32) -> i64 {
    if !packed {
        let off = (idx as usize) * 8;
        return i64::from_le_bytes([
            base[off],
            base[off + 1],
            base[off + 2],
            base[off + 3],
            base[off + 4],
            base[off + 5],
            base[off + 6],
            base[off + 7],
        ]);
    }
    if bw == 0 {
        return fk_min;
    }
    let delta = ldep_unpack_bits(&base[1..], (idx as usize) * usize::from(bw), bw);
    (fk_min as u64).wrapping_add(delta) as i64
}

pub fn sets_intersect_packed(
    a: &[u8],
    fk_min: i64,
    bw: u8,
    packed: bool,
    na: u32,
    b: &[i64],
) -> bool {
    if na == 0 || b.is_empty() {
        return false;
    }
    let nb = b.len() as u32;
    if nb <= na / 8 {
        for &target in b {
            let (mut l, mut r) = (0u32, na);
            while l < r {
                let m = l + (r - l) / 2;
                if ldep_load_i64_elem(a, fk_min, bw, packed, m) < target {
                    l = m + 1;
                } else {
                    r = m;
                }
            }
            if l < na && ldep_load_i64_elem(a, fk_min, bw, packed, l) == target {
                return true;
            }
        }
        return false;
    }
    let (mut i, mut j) = (0u32, 0usize);
    while i < na && j < b.len() {
        let av = ldep_load_i64_elem(a, fk_min, bw, packed, i);
        let bv = b[j];
        if av == bv {
            return true;
        }
        if av < bv {
            i += 1;
        } else {
            j += 1;
        }
    }
    false
}

pub fn range_overlaps_sorted(keys: &[i64], lo: i64, hi: i64) -> bool {
    if keys.is_empty() || lo > hi || keys[keys.len() - 1] < lo || keys[0] > hi {
        return false;
    }
    let pos = keys.partition_point(|&v| v < lo);
    pos < keys.len() && keys[pos] <= hi
}

pub fn sorted_i64_bytes_contains(a: &[u8], n: u32, target: i64) -> bool {
    let (mut l, mut r) = (0u32, n);
    while l < r {
        let m = l + (r - l) / 2;
        let v = ldep_load_i64_elem(a, 0, 0, false, m);
        if v < target {
            l = m + 1;
        } else {
            r = m;
        }
    }
    l < n && ldep_load_i64_elem(a, 0, 0, false, l) == target
}

pub fn deps_slot_validate_meta(
    sec: &[u8],
    s: &LookupDepsSlotMeta,
    version: u16,
    hdr_flags: u16,
    dir_end: u64,
    len: u64,
) -> Option<&'static core::ffi::CStr> {
    let valid_slot_flags = SIFT_LDEP_SLOT_BYPASS
        | SIFT_LDEP_SLOT_FK_COMPLETE
        | SIFT_LDEP_SLOT_MAP_COMPLETE
        | SIFT_LDEP_SLOT_HAS_REFS
        | SIFT_LDEP_SLOT_CANDIDATE_ONLY;
    if (s.flags & !valid_slot_flags) != 0
        || !deps_codec_valid(s.fk_codec, version, true)
        || !deps_codec_valid(s.map_codec, version, false)
    {
        return Some(c"a lookup dependencies slot has invalid flags or codec");
    }
    if (hdr_flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 && (s.flags & SIFT_LDEP_SLOT_BYPASS) == 0 {
        return Some(c"a bypass-only lookup dependencies section has a non-bypass slot");
    }
    if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
        if s.flags != SIFT_LDEP_SLOT_BYPASS
            || s.fk_codec != SIFT_LDEP_CODEC_NONE
            || s.map_codec != SIFT_LDEP_CODEC_NONE
            || s.nfks != 0
            || s.nmaps != 0
            || s.fk_off != 0
            || s.map_off != 0
            || s.refs_off != 0
            || s.refs_len != 0
            || s.fk_bloom != 0
            || s.map_bloom != 0
        {
            return Some(c"a bypass lookup dependencies slot carries non-bypass fields");
        }
        return None;
    }
    if (hdr_flags & SIFT_LDEP_HDR_HAS_REFS) == 0
        && ((s.flags & SIFT_LDEP_SLOT_HAS_REFS) != 0 || s.refs_len != 0 || s.refs_off != 0)
    {
        return Some(c"a lookup dependencies slot has unexpected ref data");
    }
    if ((s.flags & SIFT_LDEP_SLOT_HAS_REFS) != 0) != (s.refs_len != 0) {
        return Some(c"a lookup dependencies slot ref flag disagrees with ref length");
    }
    if s.refs_len == 0 && s.refs_off != 0 {
        return Some(c"a lookup dependencies slot has a non-zero offset for empty refs");
    }
    if s.fk_codec == SIFT_LDEP_CODEC_NONE && (s.nfks != 0 || s.fk_off != 0) {
        return Some(c"a lookup dependencies slot has entity metadata without a codec");
    }
    if s.map_codec == SIFT_LDEP_CODEC_NONE && (s.nmaps != 0 || s.map_off != 0) {
        return Some(c"a lookup dependencies slot has map metadata without a codec");
    }
    if s.fk_codec == SIFT_LDEP_CODEC_BLOOM_ONLY && s.fk_off != 0 {
        return Some(c"a bloom-only entity slot has a non-zero list offset");
    }
    if s.map_codec == SIFT_LDEP_CODEC_BLOOM_ONLY && s.map_off != 0 {
        return Some(c"a bloom-only map slot has a non-zero list offset");
    }
    if s.fk_codec == SIFT_LDEP_CODEC_FIXED64
        && (s.nfks == 0 || !deps_range_ok(s.fk_off, u64::from(s.nfks) * 8, dir_end, len))
    {
        return Some(c"a lookup dependencies entity list lies outside the section");
    }
    if s.fk_codec == SIFT_LDEP_CODEC_PACKED_OFF {
        if s.nfks == 0 || u64::from(s.fk_off) < dir_end || u64::from(s.fk_off) >= len {
            return Some(c"a lookup dependencies packed entity list lies outside the section");
        }
        let bw = sec[s.fk_off as usize];
        if bw > 63
            || (bw == 0 && s.fk_min != s.fk_max)
            || !deps_range_ok(s.fk_off, ldep_packed_bytes(s.nfks, bw), dir_end, len)
        {
            return Some(c"a lookup dependencies packed entity list is invalid");
        }
    }
    if s.map_codec == SIFT_LDEP_CODEC_FIXED64
        && (s.nmaps == 0 || !deps_range_ok(s.map_off, u64::from(s.nmaps) * 8, dir_end, len))
    {
        return Some(c"a lookup dependencies map list lies outside the section");
    }
    if s.nfks > 0 && s.fk_min > s.fk_max {
        return Some(c"a lookup dependencies slot has inverted entity bounds");
    }
    if !deps_range_ok(s.refs_off, u64::from(s.refs_len), dir_end, len) {
        return Some(c"a lookup dependencies ref span lies outside the section");
    }
    None
}
