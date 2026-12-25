//! Live C-ABI FFI exports replacing pure logic in `src/col/f2/lookup/deps.c`,
//! backed by `sift-f2-derived::lookup`.

use core::ffi::{CStr, c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;
use core::slice;

use sift_f2_derived::lookup::{
    SIFT_KJ_SPEC_ENC_TAG, SIFT_LDEP_CODEC_BLOOM_ONLY, SIFT_LDEP_CODEC_FIXED64,
    SIFT_LDEP_CODEC_NONE, SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_BYPASS_ONLY,
    SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_CANDIDATE_ONLY, SIFT_LDEP_SLOT_FK_COMPLETE,
    SIFT_LDEP_SLOT_HAS_REFS, SIFT_LDEP_SLOT_MAP_COMPLETE, SIFT_LOOKUP_DEPS_MAGIC,
    SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2, ldep_unpack_bits, make_lookup_spec,
};

use crate::c_host::{sift_host_hash_bytes, sift_host_hash_bytes_ext};
use crate::f2_derived_compact_ffi::derived::sift_deps_pool_parse;
use crate::f2_derived_compact_ffi::{host_alloc_bytes, host_free_ptr};

use super::{
    F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT, F2C_PV_LDEP_MAP_HASH,
    F2C_PV_LDEP_RANGE_OVERLAP, F2C_PV_LDEP_SORT_UNIQUE, F2C_PV_LDEP_V2_CONTAINS,
    F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_VEC_PUSH, f2c_phase_visit,
};

const SIFT_KJ_SPEC_MASK: u32 = 0x00FF_FFFF;
const SIFT_KJ_MULTI_SPEC: u32 = 0x00FF_FFFF;
const SIFT_DERIVED_LIST_DEPS: u16 = 4;

/// C-ABI mirror of `SiftLookupDepsHdr` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub ngranules: u32,
    pub directory_off: u32,
    pub spec: u64,
    pub data_bytes: u64,
}

const _: () = assert!(size_of::<SiftLookupDepsHdr>() == 32);

/// C-ABI mirror of `SiftLookupDepsSlot` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftLookupDepsSlot {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub nfks: u32,
    pub nmaps: u32,
    pub fk_off: u32,
    pub map_off: u32,
    pub refs_off: u32,
    pub refs_len: u32,
    pub fk_codec: u16,
    pub map_codec: u16,
    pub flags: u32,
}

const _: () = assert!(size_of::<SiftLookupDepsSlot>() == 64);

/// C-ABI mirror of `SiftDerivedGranDeps` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedGranDeps {
    pub fk_min: i64,
    pub fk_max: i64,
    pub fk_bloom: u64,
    pub map_bloom: u64,
    pub n_fks: u32,
    pub n_maps: u32,
}

const _: () = assert!(size_of::<SiftDerivedGranDeps>() == 40);

/// C-ABI mirror of `SiftGranDepsBuf`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftGranDepsBuf {
    pub fks: *mut i64,
    pub n_fks: u32,
    pub cap_fks: u32,
    pub maps: *mut i64,
    pub n_maps: u32,
    pub cap_maps: u32,
}

/// C-ABI mirror of `SiftConnKeys` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftConnKeys {
    pub keys: *mut i64,
    pub kept: *mut bool,
    pub added: *mut bool,
    pub n: u32,
    pub cap: u32,
    pub nkept: u64,
}

const _: () = assert!(size_of::<SiftConnKeys>() == 40);
const _: () = assert!(offset_of!(SiftConnKeys, n) == 24);

/// C-ABI mirror of `SiftLookupDirtyView` (136 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftLookupDirtyView {
    pub key_raw: [u8; 32],
    pub entity_exact: bool,
    pub entity_unkeyed_add: bool,
    pub entity_unchanged: bool,
    pub lookup_exact: bool,
    pub lookup_unchanged: bool,
    pub entity_ids: SiftConnKeys,
    pub map_hashes: SiftConnKeys,
    pub entity_bloom_union: u64,
    pub map_bloom_union: u64,
}

const _: () = assert!(size_of::<SiftLookupDirtyView>() == 136);
const _: () = assert!(offset_of!(SiftLookupDirtyView, entity_ids) == 40);
const _: () = assert!(offset_of!(SiftLookupDirtyView, map_hashes) == 80);
const _: () = assert!(offset_of!(SiftLookupDirtyView, entity_bloom_union) == 120);

/// C-ABI mirror of `SiftDerivedListRefSpan` (8 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftDerivedListRefSpan {
    pub off: u32,
    pub len: u32,
}

/// C-ABI mirror of `SiftDerivedListHdr` (168 bytes, 8-byte aligned).
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedListHdr {
    pub magic: u32,
    pub version: u16,
    pub flags: u16,
    pub pad_mid: [u8; 116],
    pub lk_attr_attnum: i16,
    pub lk_key_attnum: [i16; 2],
    pub pad_tail: [u8; 38],
}

const _: () = assert!(size_of::<SiftDerivedListHdr>() == 168);
const _: () = assert!(offset_of!(SiftDerivedListHdr, flags) == 6);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_attr_attnum) == 124);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_key_attnum) == 126);

/// C-ABI mirror of `SiftDerivedListPart` (408 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftDerivedListPart {
    pub cx: *mut c_void,
    pub source: *mut c_void,
    pub part: *const c_void,
    pub hdr: SiftDerivedListHdr,
    pub dict: [super::preagg_ops::SiftPartDictC; 2],
    pub preagg: *mut c_void,
    pub raw_cube: *mut c_void,
    pub where_str: *mut c_char,
    pub dependent: *const u8,
    pub refs: *const SiftDerivedListRefSpan,
    pub ref_data: *const u8,
    pub deps_v2_hdr: *const SiftLookupDepsHdr,
    pub deps_v2_slots: *const SiftLookupDepsSlot,
    pub deps_v2_data: *const u8,
    pub deps_v2_len: u64,
    pub deps_pool_nstrings: u32,
    pub _pad_pool: u32,
    pub deps_pool_offs: *const u32,
    pub deps_pool_bytes: *const c_char,
    pub rdep_data: *const c_char,
    pub rdep_len: u64,
    pub rdep_dirty_bm: *mut u8,
    pub rdep_dirty_ready: bool,
    pub lookup_stale: bool,
    pub mvcc_cached: bool,
    pub has_raw_cube: bool,
    pub raw_cube_loaded: bool,
    pub deps_loaded: bool,
    pub _pad_tail: [u8; 2],
}

const _: () = assert!(size_of::<SiftDerivedListPart>() == 408);
const _: () = assert!(offset_of!(SiftDerivedListPart, hdr) == 24);
const _: () = assert!(offset_of!(SiftDerivedListPart, dependent) == 296);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_v2_hdr) == 320);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_v2_len) == 344);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_pool_nstrings) == 352);
const _: () = assert!(offset_of!(SiftDerivedListPart, rdep_data) == 376);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_loaded) == 405);

#[inline]
pub(crate) const fn align8(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
pub(crate) const fn deps_spec_valid(spec: u64) -> bool {
    (spec >> 48) == SIFT_KJ_SPEC_ENC_TAG
        && ((spec >> 32) & 0xFFFF) != 0
        && ((spec >> 16) & 0xFFFF) != 0
}

#[inline]
const fn deps_codec_valid(codec: u16, version: u16, is_fk: bool) -> bool {
    codec == SIFT_LDEP_CODEC_NONE
        || codec == SIFT_LDEP_CODEC_FIXED64
        || codec == SIFT_LDEP_CODEC_BLOOM_ONLY
        || (is_fk && version == SIFT_LOOKUP_DEPS_VERSION_V2 && codec == SIFT_LDEP_CODEC_PACKED_OFF)
}

#[inline]
fn deps_range_ok(off: u32, bytes: u64, dir_end: u64, len: u64) -> bool {
    bytes == 0
        || (u64::from(off) >= dir_end && u64::from(off) <= len && bytes <= len - u64::from(off))
}

#[inline]
pub(crate) fn ldep_packed_bytes(n: u32, bw: u8) -> u64 {
    1 + (u64::from(n) * u64::from(bw)).div_ceil(8)
}

#[inline]
pub(crate) fn ldep_load_i64_elem(base: &[u8], fk_min: i64, bw: u8, packed: bool, idx: u32) -> i64 {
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

fn sets_intersect_impl(a: &[u8], fk_min: i64, bw: u8, packed: bool, na: u32, b: &[i64]) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_INTERSECT);
    if na == 0 || b.is_empty() {
        return false;
    }
    let nb = b.len() as u32;
    if nb <= na / 8 {
        for &target in b {
            let mut l = 0u32;
            let mut r = na;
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
    let mut i = 0u32;
    let mut j = 0usize;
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

fn range_overlaps_sorted(keys: &[i64], lo: i64, hi: i64) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_RANGE_OVERLAP);
    if keys.is_empty() || lo > hi {
        return false;
    }
    if keys[keys.len() - 1] < lo || keys[0] > hi {
        return false;
    }
    let pos = keys.partition_point(|&v| v < lo);
    pos < keys.len() && keys[pos] <= hi
}

fn bloom_may_match(bloom: u64, keys: &[i64], union_mask: u64) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_BLOOM);
    if bloom == 0 || keys.is_empty() {
        return false;
    }
    if union_mask != 0 && (bloom & union_mask) == 0 {
        return false;
    }
    if keys.len() > 32 {
        return true;
    }
    for &k in keys {
        let mask = sift_lookup_bloom_mask(k as u64);
        if (bloom & mask) == mask {
            return true;
        }
    }
    false
}

fn sorted_i64_contains(a: &[u8], n: u32, target: i64) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_V2_CONTAINS);
    let mut l = 0u32;
    let mut r = n;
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

unsafe fn conn_keys_slice<'a>(k: &SiftConnKeys) -> &'a [i64] {
    {
        // SAFETY: `k.keys` holds `k.n` sorted `i64`s.
        unsafe { crate::guard::opt_slice(k.keys, k.n as usize) }
    }
}

pub(crate) fn deps_slot_validate(
    sec: &[u8],
    s: &SiftLookupDepsSlot,
    version: u16,
    hdr_flags: u16,
    dir_end: u64,
    len: u64,
) -> Option<&'static CStr> {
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

/// Computes the deterministic 24-bit signature of a mapping table's key columns.
#[unsafe(no_mangle)]
pub extern "C" fn sift_lookup_spec_sig(lk_attr: i16, key0: i16, key1: i16) -> u32 {
    let mut buf = [0u8; 6];
    buf[0..2].copy_from_slice(&lk_attr.to_le_bytes());
    buf[2..4].copy_from_slice(&key0.to_le_bytes());
    buf[4..6].copy_from_slice(&key1.to_le_bytes());
    // SAFETY: `sift_host_hash_bytes` is a pure non-throwing PG Jenkins hash.
    let mut sig = unsafe { sift_host_hash_bytes(buf.as_ptr(), buf.len()) } & SIFT_KJ_SPEC_MASK;
    if sig == 0 || sig == SIFT_KJ_MULTI_SPEC {
        sig = 1;
    }
    sig
}

/// Computes the deterministic 64-bit hash of a composite mapping probe key.
///
/// # Safety
/// Each non-null `p*` must hold `len*` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_map_key_hash(
    spec_sig: u32,
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
) -> u64 {
    f2c_phase_visit(F2C_PV_LDEP_MAP_HASH);
    let sig_b = spec_sig.to_le_bytes();
    // SAFETY: pure PG Jenkins hash.
    let mut h =
        unsafe { sift_host_hash_bytes_ext(sig_b.as_ptr(), sig_b.len(), 0x9e37_79b9_7f4a_7c15) };
    let parts = [(p0, len0), (p1, len1), (p2, len2)];
    for (p, len) in parts {
        let tag = if p.is_null() { u32::MAX } else { len };
        let tb = tag.to_le_bytes();
        // SAFETY: pure PG Jenkins hash.
        h = unsafe { sift_host_hash_bytes_ext(tb.as_ptr(), tb.len(), h) };
        if !p.is_null() && len > 0 {
            // SAFETY: caller guarantees `p` holds `len` readable bytes.
            h = unsafe { sift_host_hash_bytes_ext(p.cast::<u8>(), len as usize, h) };
        }
    }
    h
}

/// Computes the 64-bit 2-bit bloom filter mask for `val`.
pub(crate) fn sift_lookup_bloom_mask(val: u64) -> u64 {
    let mut h1 = val ^ (val >> 33);
    h1 = h1.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h1 ^= h1 >> 33;
    let mut h2 = h1.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h2 ^= h2 >> 33;
    (1u64 << (h1 & 63)) | (1u64 << (h2 & 63))
}

/// Returns true iff sorted `int64[na]` at `a` intersects sorted `SiftConnKeys` `b`.
///
/// # Safety
/// `a` must hold `na * 8` readable bytes when `na > 0`; `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_i64_sets_intersect(
    a: *const u8,
    na: u32,
    b: *const SiftConnKeys,
) -> bool {
    if na == 0 || a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: `a` holds `na * 8` readable bytes.
    let a_slice = unsafe { slice::from_raw_parts(a, (na as usize) * 8) };
    // SAFETY: `b` is valid.
    let b_slice = unsafe { conn_keys_slice(&*b) };
    sets_intersect_impl(a_slice, 0, 0, false, na, b_slice)
}

/// Checks whether granule `g` of `dlp` is provably unaffected by `dirty`.
///
/// # Safety
/// `dlp`, `refs_off`, and `corrupt` must be valid; `dirty` null or valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_deps_pruned(
    dlp: *const SiftDerivedListPart,
    g: u32,
    dirty: *const SiftLookupDirtyView,
    refs_off: *mut u64,
    corrupt: *mut bool,
) -> bool {
    // SAFETY: `refs_off` and `corrupt` are writable.
    unsafe {
        *refs_off = 0;
        *corrupt = false;
    }
    // SAFETY: `dlp` is valid per caller contract.
    let p = unsafe { &*dlp };
    if !p.deps_v2_hdr.is_null() {
        // SAFETY: `p.deps_v2_hdr` is valid.
        let dh = unsafe { &*p.deps_v2_hdr };
        if (dh.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 {
            return true;
        }
    }
    if !p.deps_v2_slots.is_null() {
        if p.deps_v2_hdr.is_null() || p.deps_v2_data.is_null() {
            // SAFETY: `corrupt` is writable.
            unsafe { *corrupt = true };
            return false;
        }
        // SAFETY: `p.deps_v2_hdr` is valid.
        let dh = unsafe { &*p.deps_v2_hdr };
        let expected_spec = make_lookup_spec(
            p.hdr.lk_attr_attnum,
            p.hdr.lk_key_attnum[0],
            p.hdr.lk_key_attnum[1],
        );
        let known_flags = SIFT_LDEP_HDR_BYPASS_ONLY
            | SIFT_LDEP_HDR_HAS_REFS
            | SIFT_LDEP_HDR_HAS_RDEP
            | SIFT_LDEP_HDR_REFS_POOLED;
        if dh.magic != SIFT_LOOKUP_DEPS_MAGIC
            || (dh.version != SIFT_LOOKUP_DEPS_VERSION && dh.version != SIFT_LOOKUP_DEPS_VERSION_V2)
            || (dh.flags & !known_flags) != 0
            || dh.directory_off != size_of::<SiftLookupDepsHdr>() as u32
            || g >= dh.ngranules
            || !deps_spec_valid(dh.spec)
            || dh.spec != expected_spec
        {
            // SAFETY: `corrupt` is writable.
            unsafe { *corrupt = true };
            return false;
        }
        let dir_end = u64::from(dh.directory_off)
            + u64::from(dh.ngranules) * (size_of::<SiftLookupDepsSlot>() as u64);
        if dir_end > p.deps_v2_len
            || if (dh.flags & SIFT_LDEP_HDR_HAS_RDEP) != 0 {
                dh.data_bytes > p.deps_v2_len - dir_end
            } else {
                dh.data_bytes != p.deps_v2_len - dir_end
            }
        {
            // SAFETY: `corrupt` is writable.
            unsafe { *corrupt = true };
            return false;
        }
        let mut payload_end = dir_end + dh.data_bytes;
        if (dh.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
            if dh.version < SIFT_LOOKUP_DEPS_VERSION_V2 || (dh.flags & SIFT_LDEP_HDR_HAS_REFS) == 0
            {
                // SAFETY: `corrupt` is writable.
                unsafe { *corrupt = true };
                return false;
            }
            f2c_phase_visit(F2C_PV_LDEP_V2_POOL_PARSE);
            // SAFETY: `p.deps_v2_data` covers `p.deps_v2_len` bytes.
            let perr = unsafe {
                sift_deps_pool_parse(
                    p.deps_v2_data.cast::<c_void>(),
                    dir_end,
                    dh.data_bytes,
                    false,
                    &mut payload_end,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            };
            if !perr.is_null() {
                // SAFETY: `corrupt` is writable.
                unsafe { *corrupt = true };
                return false;
            }
        }
        // SAFETY: `p.deps_v2_data` holds `p.deps_v2_len` readable bytes.
        let sec_slice = unsafe { slice::from_raw_parts(p.deps_v2_data, p.deps_v2_len as usize) };
        // SAFETY: `g < dh.ngranules` lies within `deps_v2_slots`.
        let s = unsafe { &*p.deps_v2_slots.add(g as usize) };
        if deps_slot_validate(sec_slice, s, dh.version, dh.flags, dir_end, payload_end).is_some() {
            // SAFETY: `corrupt` is writable.
            unsafe { *corrupt = true };
            return false;
        }
        if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
            if !p.dependent.is_null() {
                // SAFETY: `g / 8` lies within `p.dependent`.
                let bit = (unsafe { *p.dependent.add((g / 8) as usize) } >> (g % 8)) & 1;
                if bit != 0 {
                    // SAFETY: `corrupt` is writable.
                    unsafe { *corrupt = true };
                    return false;
                }
            }
            return true;
        }
        // SAFETY: `dirty` is null or valid.
        let Some(dv) = (unsafe { dirty.as_ref() }) else {
            return false;
        };
        let mut entity_hit = false;
        let mut map_hit = false;
        if !dv.entity_unchanged {
            if !dv.entity_exact
                || dv.entity_unkeyed_add
                || (s.flags & SIFT_LDEP_SLOT_FK_COMPLETE) == 0
            {
                return false;
            }
            // SAFETY: `dv.entity_ids` is valid.
            let eids = unsafe { conn_keys_slice(&dv.entity_ids) };
            if s.nfks > 0
                && range_overlaps_sorted(eids, s.fk_min, s.fk_max)
                && bloom_may_match(s.fk_bloom, eids, dv.entity_bloom_union)
            {
                if s.fk_codec == SIFT_LDEP_CODEC_FIXED64 {
                    let off = s.fk_off as usize;
                    entity_hit = sets_intersect_impl(
                        &sec_slice[off..off + (s.nfks as usize) * 8],
                        0,
                        0,
                        false,
                        s.nfks,
                        eids,
                    );
                } else if s.fk_codec == SIFT_LDEP_CODEC_PACKED_OFF {
                    let off = s.fk_off as usize;
                    let bw = sec_slice[off];
                    let bytes = ldep_packed_bytes(s.nfks, bw) as usize;
                    entity_hit = sets_intersect_impl(
                        &sec_slice[off..off + bytes],
                        s.fk_min,
                        bw,
                        true,
                        s.nfks,
                        eids,
                    );
                } else {
                    entity_hit = true;
                }
            }
        }
        if !dv.lookup_unchanged {
            if !dv.lookup_exact || (s.flags & SIFT_LDEP_SLOT_MAP_COMPLETE) == 0 {
                return false;
            }
            // SAFETY: `dv.map_hashes` is valid.
            let mhs = unsafe { conn_keys_slice(&dv.map_hashes) };
            if s.nmaps > 0 && bloom_may_match(s.map_bloom, mhs, dv.map_bloom_union) {
                if s.map_codec == SIFT_LDEP_CODEC_FIXED64 {
                    let off = s.map_off as usize;
                    map_hit = sets_intersect_impl(
                        &sec_slice[off..off + (s.nmaps as usize) * 8],
                        0,
                        0,
                        false,
                        s.nmaps,
                        mhs,
                    );
                } else {
                    map_hit = true;
                }
            }
        }
        return !entity_hit && !map_hit;
    }

    if (p.hdr.flags & SIFT_DERIVED_LIST_DEPS) == 0 || p.refs.is_null() || p.ref_data.is_null() {
        return false;
    }
    // SAFETY: `g` is a valid granule index in `p.refs`.
    let rspan = unsafe { *p.refs.add(g as usize) };
    if (rspan.len as usize) < size_of::<SiftDerivedGranDeps>() {
        // SAFETY: `corrupt` is writable.
        unsafe { *corrupt = true };
        return false;
    }
    // SAFETY: `rspan` lies within `p.ref_data`.
    let span_bytes =
        unsafe { slice::from_raw_parts(p.ref_data.add(rspan.off as usize), rspan.len as usize) };
    let mut deps = SiftDerivedGranDeps::default();
    // SAFETY: `span_bytes.len() >= 40`.
    unsafe {
        ptr::copy_nonoverlapping(
            span_bytes.as_ptr(),
            (&raw mut deps).cast::<u8>(),
            size_of::<SiftDerivedGranDeps>(),
        );
    }
    let fks_size = u64::from(deps.n_fks) * 8;
    let maps_size = u64::from(deps.n_maps) * 8;
    let need = (size_of::<SiftDerivedGranDeps>() as u64) + fks_size + maps_size;
    if need > u64::from(rspan.len) {
        // SAFETY: `corrupt` is writable.
        unsafe { *corrupt = true };
        return false;
    }
    // SAFETY: `refs_off` is writable.
    unsafe { *refs_off = need };
    // SAFETY: `dirty` is null or valid.
    let Some(dv) = (unsafe { dirty.as_ref() }) else {
        return false;
    };
    let fk_off = size_of::<SiftDerivedGranDeps>();
    let map_off = fk_off + (fks_size as usize);
    let mut entity_hit = false;
    let mut map_hit = false;
    if !dv.entity_unchanged {
        if !dv.entity_exact || dv.entity_unkeyed_add {
            return false;
        }
        // SAFETY: `dv.entity_ids` is valid.
        let eids = unsafe { conn_keys_slice(&dv.entity_ids) };
        if deps.n_fks > 0
            && range_overlaps_sorted(eids, deps.fk_min, deps.fk_max)
            && bloom_may_match(deps.fk_bloom, eids, dv.entity_bloom_union)
        {
            entity_hit =
                sets_intersect_impl(&span_bytes[fk_off..map_off], 0, 0, false, deps.n_fks, eids);
        }
    }
    if !dv.lookup_unchanged {
        if !dv.lookup_exact {
            return false;
        }
        // SAFETY: `dv.map_hashes` is valid.
        let mhs = unsafe { conn_keys_slice(&dv.map_hashes) };
        if deps.n_maps > 0 && bloom_may_match(deps.map_bloom, mhs, dv.map_bloom_union) {
            map_hit = sets_intersect_impl(
                &span_bytes[map_off..need as usize],
                0,
                0,
                false,
                deps.n_maps,
                mhs,
            );
        }
    }
    !entity_hit && !map_hit
}

unsafe fn deps_vec_push(arr: &mut *mut i64, n: &mut u32, cap: &mut u32, val: i64) {
    f2c_phase_visit(F2C_PV_LDEP_VEC_PUSH);
    if *n == *cap {
        let next = if *cap == 0 { 16 } else { *cap * 2 };
        // SAFETY: active PG memory context.
        let dst =
            unsafe { host_alloc_bytes((next as usize) * size_of::<i64>(), false) }.cast::<i64>();
        if !(*arr).is_null() && *n > 0 {
            // SAFETY: copying `*n` elements and freeing old buffer.
            unsafe {
                ptr::copy_nonoverlapping(*arr, dst, *n as usize);
                host_free_ptr((*arr).cast::<c_void>());
            }
        }
        *arr = dst;
        *cap = next;
    }
    // SAFETY: `*n < *cap`.
    unsafe { *(*arr).add(*n as usize) = val };
    *n += 1;
}

/// Appends an entity FK to a `SiftGranDepsBuf`.
///
/// # Safety
/// `buf` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gran_deps_add_fk(buf: *mut SiftGranDepsBuf, fk: i64) {
    // SAFETY: `buf` is valid and writable.
    let b = unsafe { &mut *buf };
    // SAFETY: active PG memory context.
    unsafe { deps_vec_push(&mut b.fks, &mut b.n_fks, &mut b.cap_fks, fk) };
}

/// Appends a map hash to a `SiftGranDepsBuf`.
///
/// # Safety
/// `buf` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gran_deps_add_map(buf: *mut SiftGranDepsBuf, map_hash: i64) {
    // SAFETY: `buf` is valid and writable.
    let b = unsafe { &mut *buf };
    // SAFETY: active PG memory context.
    unsafe { deps_vec_push(&mut b.maps, &mut b.n_maps, &mut b.cap_maps, map_hash) };
}

unsafe fn sort_dedup_i64_raw(ptr_i64: *mut i64, n: &mut u32) {
    if *n > 1 && !ptr_i64.is_null() {
        // SAFETY: caller guarantees `ptr_i64` holds `*n` mutable i64s.
        let s = unsafe { slice::from_raw_parts_mut(ptr_i64, *n as usize) };
        s.sort_unstable();
        let mut w = 0usize;
        for i in 0..s.len() {
            if i == 0 || s[i] != s[i - 1] {
                s[w] = s[i];
                w += 1;
            }
        }
        *n = w as u32;
    }
}

/// Sorts, deduplicates, and summarizes `buf` into `hdr`, returning encoded header + arrays bytes.
///
/// # Safety
/// `buf` and `hdr` must be valid and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gran_deps_finish(
    buf: *mut SiftGranDepsBuf,
    hdr: *mut SiftDerivedGranDeps,
) -> u64 {
    f2c_phase_visit(F2C_PV_LDEP_GRAN_FINISH);
    // SAFETY: `buf` and `hdr` are valid and writable.
    let b = unsafe { &mut *buf };
    // SAFETY: `hdr` is writable.
    let h = unsafe { &mut *hdr };
    *h = SiftDerivedGranDeps::default();

    if b.n_fks > 1 && !b.fks.is_null() {
        f2c_phase_visit(F2C_PV_LDEP_SORT_UNIQUE);
    }
    // SAFETY: `b.fks` holds `b.n_fks` mutable i64s.
    unsafe { sort_dedup_i64_raw(b.fks, &mut b.n_fks) };
    // SAFETY: `b.maps` holds `b.n_maps` mutable i64s.
    unsafe { sort_dedup_i64_raw(b.maps, &mut b.n_maps) };
    h.n_fks = b.n_fks;
    h.n_maps = b.n_maps;
    if b.n_fks > 0 && !b.fks.is_null() {
        // SAFETY: `b.fks` holds `b.n_fks` sorted i64s.
        let s = unsafe { slice::from_raw_parts(b.fks, b.n_fks as usize) };
        h.fk_min = s[0];
        h.fk_max = s[s.len() - 1];
        for &v in s {
            h.fk_bloom |= sift_lookup_bloom_mask(v as u64);
        }
    }
    if b.n_maps > 0 && !b.maps.is_null() {
        // SAFETY: `b.maps` holds `b.n_maps` sorted i64s.
        let s = unsafe { slice::from_raw_parts(b.maps, b.n_maps as usize) };
        for &v in s {
            h.map_bloom |= sift_lookup_bloom_mask(v as u64);
        }
    }
    (size_of::<SiftDerivedGranDeps>() as u64) + u64::from(b.n_fks) * 8 + u64::from(b.n_maps) * 8
}

/// Checks whether granule `g` of `dlp` records `map_hash`.
///
/// # Safety
/// `dlp` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_lookup_deps_has_map(
    dlp: *const SiftDerivedListPart,
    g: u32,
    map_hash: i64,
) -> bool {
    // SAFETY: `dlp` is valid per caller contract.
    let p = unsafe { &*dlp };
    if !p.deps_v2_slots.is_null() {
        // SAFETY: `g` is a valid granule index.
        let s = unsafe { &*p.deps_v2_slots.add(g as usize) };
        if s.nmaps == 0 || s.map_codec != SIFT_LDEP_CODEC_FIXED64 || p.deps_v2_data.is_null() {
            return false;
        }
        // SAFETY: `s.map_off + s.nmaps * 8` lies within `p.deps_v2_data`.
        let m = unsafe {
            slice::from_raw_parts(
                p.deps_v2_data.add(s.map_off as usize),
                (s.nmaps as usize) * 8,
            )
        };
        return sorted_i64_contains(m, s.nmaps, map_hash);
    }
    if (p.hdr.flags & SIFT_DERIVED_LIST_DEPS) != 0 && !p.refs.is_null() && !p.ref_data.is_null() {
        // SAFETY: `g` is a valid granule index.
        let rs = unsafe { *p.refs.add(g as usize) };
        if (rs.len as usize) < size_of::<SiftDerivedGranDeps>() {
            return false;
        }
        // SAFETY: `rs` lies within `p.ref_data`.
        let sb = unsafe { slice::from_raw_parts(p.ref_data.add(rs.off as usize), rs.len as usize) };
        // SAFETY: `sb.len() >= 40`.
        let deps: SiftDerivedGranDeps = unsafe { super::read_pod(sb.as_ptr()) };
        if deps.n_maps == 0 {
            return false;
        }
        let fks_size = (deps.n_fks as usize) * 8;
        let maps_size = (deps.n_maps as usize) * 8;
        let start = size_of::<SiftDerivedGranDeps>() + fks_size;
        if start + maps_size > sb.len() {
            return false;
        }
        return sorted_i64_contains(&sb[start..start + maps_size], deps.n_maps, map_hash);
    }
    false
}
