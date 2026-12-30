use crate::c::{sift_host_hash_bytes, sift_host_hash_bytes_ext};
use crate::f2::preagg::common::host_alloc_array;
use crate::host::{host_free_ptr, sift_deps_pool_parse};
use crate::preagg::{
    F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT, F2C_PV_LDEP_MAP_HASH,
    F2C_PV_LDEP_RANGE_OVERLAP, F2C_PV_LDEP_SORT_UNIQUE, F2C_PV_LDEP_V2_CONTAINS,
    F2C_PV_LDEP_V2_POOL_PARSE, F2C_PV_LDEP_VEC_PUSH, f2c_phase_visit,
};
use core::ffi::{CStr, c_char};
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_f2_derived::lookup::{
    SIFT_LDEP_CODEC_FIXED64, SIFT_LDEP_CODEC_PACKED_OFF, SIFT_LDEP_HDR_BYPASS_ONLY,
    SIFT_LDEP_HDR_HAS_RDEP, SIFT_LDEP_HDR_HAS_REFS, SIFT_LDEP_HDR_REFS_POOLED,
    SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_MAP_COMPLETE,
    SIFT_LOOKUP_DEPS_MAGIC, SIFT_LOOKUP_DEPS_VERSION, SIFT_LOOKUP_DEPS_VERSION_V2,
    make_lookup_spec,
};
const SIFT_KJ_SPEC_MASK: u32 = 0x00FF_FFFF;
use crate::f2::consts::{SIFT_DERIVED_LIST_DEPS, SIFT_KJ_MULTI_SPEC};
pub use sift_pg_f2_storage::host::SiftLookupDepsHdr;
const _: () = assert!(size_of::<SiftLookupDepsHdr>() == 32);
pub use sift_pg_f2_storage::host::SiftLookupDepsSlot;
const _: () = assert!(size_of::<SiftLookupDepsSlot>() == 64);
pub use sift_pg_f2_storage::host::SiftDerivedGranDeps;
const _: () = assert!(size_of::<SiftDerivedGranDeps>() == 40);
pub use sift_pg_f2_storage::host::{SiftConnKeys, SiftGranDepsBuf};
const _: () = assert!(size_of::<SiftConnKeys>() == 40);
const _: () = assert!(offset_of!(SiftConnKeys, n) == 24);
pub use sift_pg_f2_storage::host::SiftLookupDirtyView;
const _: () = assert!(size_of::<SiftLookupDirtyView>() == 136);
const _: () = assert!(offset_of!(SiftLookupDirtyView, entity_ids) == 40);
const _: () = assert!(offset_of!(SiftLookupDirtyView, map_hashes) == 80);
const _: () = assert!(offset_of!(SiftLookupDirtyView, entity_bloom_union) == 120);
pub use sift_pg_f2_storage::host::{SiftDerivedListHdr, SiftDerivedListRefSpan};
const _: () = assert!(size_of::<SiftDerivedListHdr>() == 168);
const _: () = assert!(offset_of!(SiftDerivedListHdr, flags) == 6);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_attr_attnum) == 124);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_key_attnum) == 126);
pub use sift_pg_f2_storage::host::SiftDerivedListPart;
const _: () = assert!(size_of::<SiftDerivedListPart>() == 408);
const _: () = assert!(offset_of!(SiftDerivedListPart, hdr) == 24);
const _: () = assert!(offset_of!(SiftDerivedListPart, dependent) == 296);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_v2_hdr) == 320);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_v2_len) == 344);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_pool_nstrings) == 352);
const _: () = assert!(offset_of!(SiftDerivedListPart, rdep_data) == 376);
const _: () = assert!(offset_of!(SiftDerivedListPart, deps_loaded) == 405);
pub use crate::host::maxalign64 as align8;
pub(crate) use sift_f2_derived::lookup_deps_ops::{
    LookupDepsSlotMeta, deps_slot_validate_meta, deps_spec_valid, ldep_packed_bytes,
    range_overlaps_sorted as pure_range_overlaps_sorted, sets_intersect_packed,
    sorted_i64_bytes_contains,
};
fn sets_intersect_impl(a: &[u8], fk_min: i64, bw: u8, packed: bool, na: u32, b: &[i64]) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_INTERSECT);
    sets_intersect_packed(a, fk_min, bw, packed, na, b)
}
fn range_overlaps_sorted(keys: &[i64], lo: i64, hi: i64) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_RANGE_OVERLAP);
    pure_range_overlaps_sorted(keys, lo, hi)
}
fn bloom_may_match(bloom: u64, keys: &[i64], union_mask: u64) -> bool {
    f2c_phase_visit(F2C_PV_LDEP_BLOOM);
    if bloom == 0 || keys.is_empty() || (union_mask != 0 && (bloom & union_mask) == 0) {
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
    sorted_i64_bytes_contains(a, n, target)
}
fn conn_keys_slice<'a>(k: &SiftConnKeys) -> &'a [i64] {
    unsafe { crate::guard::opt_slice(k.keys, k.n as usize) }
}
pub(crate) fn deps_slot_validate(
    sec: &[u8],
    s: &SiftLookupDepsSlot,
    version: u16,
    hdr_flags: u16,
    dir_end: u64,
    len: u64,
) -> Option<&'static CStr> {
    let meta = LookupDepsSlotMeta {
        flags: s.flags,
        fk_codec: s.fk_codec,
        map_codec: s.map_codec,
        nfks: s.nfks,
        nmaps: s.nmaps,
        fk_off: s.fk_off,
        map_off: s.map_off,
        refs_off: s.refs_off,
        refs_len: s.refs_len,
        fk_bloom: s.fk_bloom,
        map_bloom: s.map_bloom,
        fk_min: s.fk_min,
        fk_max: s.fk_max,
    };
    deps_slot_validate_meta(sec, &meta, version, hdr_flags, dir_end, len)
}
pub fn sift_lookup_spec_sig(lk_attr: i16, key0: i16, key1: i16) -> u32 {
    let mut buf = [0u8; 6];
    buf[0..2].copy_from_slice(&lk_attr.to_le_bytes());
    buf[2..4].copy_from_slice(&key0.to_le_bytes());
    buf[4..6].copy_from_slice(&key1.to_le_bytes());
    let mut sig = unsafe { sift_host_hash_bytes(buf.as_ptr(), buf.len()) } & SIFT_KJ_SPEC_MASK;
    if sig == 0 || sig == SIFT_KJ_MULTI_SPEC {
        sig = 1;
    }
    sig
}
pub unsafe fn sift_map_key_hash(
    spec_sig: u32,
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
) -> u64 {
    unsafe {
        f2c_phase_visit(F2C_PV_LDEP_MAP_HASH);
        let sig_b = spec_sig.to_le_bytes();
        let mut h = sift_host_hash_bytes_ext(sig_b.as_ptr(), sig_b.len(), 0x9e37_79b9_7f4a_7c15);
        let parts = [(p0, len0), (p1, len1), (p2, len2)];
        for (p, len) in parts {
            let tag = if p.is_null() { u32::MAX } else { len };
            let tb = tag.to_le_bytes();
            h = sift_host_hash_bytes_ext(tb.as_ptr(), tb.len(), h);
            if !p.is_null() && len > 0 {
                h = sift_host_hash_bytes_ext(p.cast::<u8>(), len as usize, h);
            }
        }
        h
    }
}
pub(crate) fn sift_lookup_bloom_mask(val: u64) -> u64 {
    let mut h1 = val ^ (val >> 33);
    h1 = h1.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h1 ^= h1 >> 33;
    let mut h2 = h1.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h2 ^= h2 >> 33;
    (1u64 << (h1 & 63)) | (1u64 << (h2 & 63))
}
pub unsafe extern "C" fn sift_lookup_deps_pruned(
    dlp: *const SiftDerivedListPart,
    g: u32,
    dirty: *const SiftLookupDirtyView,
    refs_off: *mut u64,
    corrupt: *mut bool,
) -> bool {
    unsafe {
        *refs_off = 0;
        *corrupt = false;
        let p = &*dlp;
        if !p.deps_v2_hdr.is_null() {
            let dh = &*p.deps_v2_hdr;
            if (dh.flags & SIFT_LDEP_HDR_BYPASS_ONLY) != 0 {
                return true;
            }
        }
        if !p.deps_v2_slots.is_null() {
            if p.deps_v2_hdr.is_null() || p.deps_v2_data.is_null() {
                *corrupt = true;
                return false;
            }
            let dh = &*p.deps_v2_hdr;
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
                || (dh.version != SIFT_LOOKUP_DEPS_VERSION
                    && dh.version != SIFT_LOOKUP_DEPS_VERSION_V2)
                || (dh.flags & !known_flags) != 0
                || dh.directory_off != size_of::<SiftLookupDepsHdr>() as u32
                || g >= dh.ngranules
                || !deps_spec_valid(dh.spec)
                || dh.spec != expected_spec
            {
                *corrupt = true;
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
                *corrupt = true;
                return false;
            }
            let mut payload_end = dir_end + dh.data_bytes;
            if (dh.flags & SIFT_LDEP_HDR_REFS_POOLED) != 0 {
                if dh.version < SIFT_LOOKUP_DEPS_VERSION_V2
                    || (dh.flags & SIFT_LDEP_HDR_HAS_REFS) == 0
                {
                    *corrupt = true;
                    return false;
                }
                f2c_phase_visit(F2C_PV_LDEP_V2_POOL_PARSE);
                let perr = sift_deps_pool_parse(
                    p.deps_v2_data.cast(),
                    dir_end,
                    dh.data_bytes,
                    false,
                    &mut payload_end,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                );
                if !perr.is_null() {
                    *corrupt = true;
                    return false;
                }
            }
            let (sec_slice, s) = (
                sift_pg_base::guard::opt_slice(p.deps_v2_data, p.deps_v2_len as usize),
                &*p.deps_v2_slots.add(g as usize),
            );
            if deps_slot_validate(sec_slice, s, dh.version, dh.flags, dir_end, payload_end)
                .is_some()
            {
                *corrupt = true;
                return false;
            }
            if (s.flags & SIFT_LDEP_SLOT_BYPASS) != 0 {
                if !p.dependent.is_null() {
                    let bit = ((*p.dependent.add((g / 8) as usize)) >> (g % 8)) & 1;
                    if bit != 0 {
                        *corrupt = true;
                        return false;
                    }
                }
                return true;
            }
            let Some(dv) = dirty.as_ref() else {
                return false;
            };
            let (mut entity_hit, mut map_hit) = (false, false);
            if !dv.entity_unchanged {
                if !dv.entity_exact
                    || dv.entity_unkeyed_add
                    || (s.flags & SIFT_LDEP_SLOT_FK_COMPLETE) == 0
                {
                    return false;
                }
                let eids = conn_keys_slice(&dv.entity_ids);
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
                let mhs = conn_keys_slice(&dv.map_hashes);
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
        let rspan = *p.refs.add(g as usize);
        if (rspan.len as usize) < size_of::<SiftDerivedGranDeps>() {
            *corrupt = true;
            return false;
        }
        let span_bytes =
            sift_pg_base::guard::opt_slice(p.ref_data.add(rspan.off as usize), rspan.len as usize);
        let mut deps = SiftDerivedGranDeps::default();
        sift_pg_base::guard::copy_opt(
            span_bytes.as_ptr(),
            (&raw mut deps).cast::<u8>(),
            size_of::<SiftDerivedGranDeps>(),
        );
        let (fks_size, maps_size) = (u64::from(deps.n_fks) * 8, u64::from(deps.n_maps) * 8);
        let need = (size_of::<SiftDerivedGranDeps>() as u64) + fks_size + maps_size;
        if need > u64::from(rspan.len) {
            *corrupt = true;
            return false;
        }
        *refs_off = need;
        let Some(dv) = dirty.as_ref() else {
            return false;
        };
        let fk_off = size_of::<SiftDerivedGranDeps>();
        let map_off = fk_off + (fks_size as usize);
        let (mut entity_hit, mut map_hit) = (false, false);
        if !dv.entity_unchanged {
            if !dv.entity_exact || dv.entity_unkeyed_add {
                return false;
            }
            let eids = conn_keys_slice(&dv.entity_ids);
            if deps.n_fks > 0
                && range_overlaps_sorted(eids, deps.fk_min, deps.fk_max)
                && bloom_may_match(deps.fk_bloom, eids, dv.entity_bloom_union)
            {
                entity_hit = sets_intersect_impl(
                    &span_bytes[fk_off..map_off],
                    0,
                    0,
                    false,
                    deps.n_fks,
                    eids,
                );
            }
        }
        if !dv.lookup_unchanged {
            if !dv.lookup_exact {
                return false;
            }
            let mhs = conn_keys_slice(&dv.map_hashes);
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
}
unsafe fn deps_vec_push(arr: &mut *mut i64, n: &mut u32, cap: &mut u32, val: i64) {
    unsafe {
        f2c_phase_visit(F2C_PV_LDEP_VEC_PUSH);
        if *n == *cap {
            let next = if *cap == 0 { 16 } else { *cap * 2 };
            let dst = host_alloc_array::<i64>(next as usize, false);
            if !(*arr).is_null() && *n > 0 {
                sift_pg_base::guard::copy_opt(*arr, dst, (*n).max(0) as usize);
                host_free_ptr(*arr);
            }
            *arr = dst;
            *cap = next;
        }
        *(*arr).add(*n as usize) = val;
        *n += 1;
    }
}
pub unsafe extern "C" fn sift_gran_deps_add_fk(buf: *mut SiftGranDepsBuf, fk: i64) {
    unsafe {
        let b = &mut *buf;
        deps_vec_push(&mut b.fks, &mut b.n_fks, &mut b.cap_fks, fk);
    }
}
pub unsafe extern "C" fn sift_gran_deps_add_map(buf: *mut SiftGranDepsBuf, map_hash: i64) {
    unsafe {
        let b = &mut *buf;
        deps_vec_push(&mut b.maps, &mut b.n_maps, &mut b.cap_maps, map_hash);
    }
}
unsafe fn sort_dedup_i64_raw(ptr_i64: *mut i64, n: &mut u32) {
    if *n > 1 && !ptr_i64.is_null() {
        let s = unsafe { sift_pg_base::guard::opt_slice_mut(ptr_i64, *n as usize) };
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
pub unsafe extern "C" fn sift_gran_deps_finish(
    buf: *mut SiftGranDepsBuf,
    hdr: *mut SiftDerivedGranDeps,
) -> u64 {
    unsafe {
        f2c_phase_visit(F2C_PV_LDEP_GRAN_FINISH);
        let (b, h) = (&mut *buf, &mut *hdr);
        *h = SiftDerivedGranDeps::default();
        if b.n_fks > 1 && !b.fks.is_null() {
            f2c_phase_visit(F2C_PV_LDEP_SORT_UNIQUE);
        }
        sort_dedup_i64_raw(b.fks, &mut b.n_fks);
        sort_dedup_i64_raw(b.maps, &mut b.n_maps);
        h.n_fks = b.n_fks;
        h.n_maps = b.n_maps;
        if b.n_fks > 0 && !b.fks.is_null() {
            let s = sift_pg_base::guard::opt_slice(b.fks, b.n_fks as usize);
            h.fk_min = s[0];
            h.fk_max = s[s.len() - 1];
            for &v in s {
                h.fk_bloom |= sift_lookup_bloom_mask(v as u64);
            }
        }
        if b.n_maps > 0 && !b.maps.is_null() {
            let s = sift_pg_base::guard::opt_slice(b.maps, b.n_maps as usize);
            for &v in s {
                h.map_bloom |= sift_lookup_bloom_mask(v as u64);
            }
        }
        (size_of::<SiftDerivedGranDeps>() as u64) + u64::from(b.n_fks) * 8 + u64::from(b.n_maps) * 8
    }
}
pub(crate) unsafe fn sift_lookup_deps_has_map(
    p: &SiftDerivedListPart,
    g: u32,
    map_hash: i64,
) -> bool {
    unsafe {
        if !p.deps_v2_slots.is_null() {
            let s = &*p.deps_v2_slots.add(g as usize);
            if s.nmaps == 0 || s.map_codec != SIFT_LDEP_CODEC_FIXED64 || p.deps_v2_data.is_null() {
                return false;
            }
            let m = sift_pg_base::guard::opt_slice(
                p.deps_v2_data.add(s.map_off as usize),
                (s.nmaps as usize) * 8,
            );
            return sorted_i64_contains(m, s.nmaps, map_hash);
        }
        if (p.hdr.flags & SIFT_DERIVED_LIST_DEPS) != 0 && !p.refs.is_null() && !p.ref_data.is_null()
        {
            let rs = *p.refs.add(g as usize);
            if (rs.len as usize) < size_of::<SiftDerivedGranDeps>() {
                return false;
            }
            let sb =
                sift_pg_base::guard::opt_slice(p.ref_data.add(rs.off as usize), rs.len as usize);
            let deps: SiftDerivedGranDeps = crate::preagg::read_pod(sb.as_ptr());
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
}
