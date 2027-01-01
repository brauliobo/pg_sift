use crate::f2::consts::SIFT_KJ_MULTI_SPEC;
use crate::f2::preagg::common::host_alloc_array;
use crate::host::host_free_ptr;
use crate::preagg::{
    F2C_PV_LDEP_BLOOM, F2C_PV_LDEP_GRAN_FINISH, F2C_PV_LDEP_INTERSECT, F2C_PV_LDEP_MAP_HASH, F2C_PV_LDEP_RANGE_OVERLAP,
    F2C_PV_LDEP_SORT_UNIQUE, F2C_PV_LDEP_V2_CONTAINS, F2C_PV_LDEP_VEC_PUSH, f2c_phase_visit,
};
use core::ffi::{c_char, c_int, c_void};
use core::mem::{offset_of, size_of};
use sift_abi::sorted::sort_dedup;
use sift_f2_derived::lookup::section::{DepsSection, GranuleDeps};
use sift_f2_derived::lookup::{SIFT_LDEP_SLOT_BYPASS, SIFT_LDEP_SLOT_FK_COMPLETE, SIFT_LDEP_SLOT_MAP_COMPLETE};
use sift_f2_derived::lookup_deps_ops::{
    range_overlaps_sorted as pure_range_overlaps_sorted, sets_intersect_packed, sorted_i64_bytes_contains,
};
use sift_f2_part::lookup::deps_writer::GranDepsSummary;
use sift_f2_part::lookup::list_deps::ListGranule;
use sift_f2_wire::lookup_deps::DepRefs;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::hash::{hash_bytes, hash_bytes_seeded};
use sift_pg_f2_storage::host::open_deps_section;
const SIFT_KJ_SPEC_MASK: u32 = 0x00FF_FFFF;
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
pub use sift_pg_f2_storage::host::{SiftDerivedListHdr, SiftDerivedListPart};
const _: () = assert!(size_of::<SiftDerivedListHdr>() == 168);
const _: () = assert!(offset_of!(SiftDerivedListHdr, flags) == 6);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_attr_attnum) == 124);
const _: () = assert!(offset_of!(SiftDerivedListHdr, lk_key_attnum) == 126);
pub use crate::host::maxalign64 as align8;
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
fn conn_keys_slice<'a>(k: &SiftConnKeys) -> &'a [i64] {
    unsafe { crate::guard::opt_slice(k.keys, k.n as usize) }
}
pub fn sift_lookup_spec_sig(lk_attr: i16, key0: i16, key1: i16) -> u32 {
    let mut buf = [0u8; 6];
    buf[0..2].copy_from_slice(&lk_attr.to_le_bytes());
    buf[2..4].copy_from_slice(&key0.to_le_bytes());
    buf[4..6].copy_from_slice(&key1.to_le_bytes());
    let mut sig = hash_bytes(&buf) & SIFT_KJ_SPEC_MASK;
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
        let mut h = hash_bytes_seeded(&sig_b, 0x9e37_79b9_7f4a_7c15);
        let parts = [(p0, len0), (p1, len1), (p2, len2)];
        for (p, len) in parts {
            let tag = if p.is_null() { u32::MAX } else { len };
            let tb = tag.to_le_bytes();
            h = hash_bytes_seeded(&tb, h);
            if !p.is_null() && len > 0 {
                h = hash_bytes_seeded(opt_slice(p.cast::<u8>(), len as usize), h);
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
/// What one granule reads of the lookup, from the dependencies section or, in a part without one, from the list.
#[derive(Debug)]
pub(crate) enum GranuleReads<'a> {
    Section(GranuleDeps<'a>),
    List(ListGranule<'a>),
}
impl<'a> GranuleReads<'a> {
    /// None when the granule is damaged.
    pub(crate) fn of(list: &'a SiftDerivedListPart, g: u32) -> Option<Self> {
        match list.granule_section() {
            Some(section) => Self::of_section(section, g, list.list_deps().is_dependent(g) == Some(true)),
            None => list.list_deps().granule(g).map(Self::List),
        }
    }
    /// A section that calls a granule independent contradicts a list that has it as `listed`.
    fn of_section(section: &DepsSection<'a>, g: u32, listed: bool) -> Option<Self> {
        let granule = section.granule(g).ok()?;
        (!listed || granule.slot().flags & SIFT_LDEP_SLOT_BYPASS == 0).then_some(Self::Section(granule))
    }
    pub(crate) fn refs(&self, n_out: u16) -> DepRefs<'a> {
        match self {
            Self::Section(granule) => granule.refs(n_out),
            Self::List(granule) => granule.refs(n_out),
        }
    }
    /// Whether the granule lists the map key `hash`.
    pub(crate) fn lists_map(&self, hash: i64) -> bool {
        f2c_phase_visit(F2C_PV_LDEP_V2_CONTAINS);
        match self {
            Self::Section(granule) => granule.lists_map(hash),
            Self::List(granule) => {
                granule.summary.is_some_and(|keys| sorted_i64_bytes_contains(keys.map_bytes, keys.head.n_maps, hash))
            }
        }
    }
    fn has_entity(&self, ids: &[i64]) -> bool {
        f2c_phase_visit(F2C_PV_LDEP_INTERSECT);
        match self {
            Self::Section(granule) => granule.has_entity(ids),
            Self::List(granule) => granule
                .summary
                .is_none_or(|keys| sets_intersect_packed(keys.fk_bytes, 0, 0, false, keys.head.n_fks, ids)),
        }
    }
    fn has_map(&self, hashes: &[i64]) -> bool {
        f2c_phase_visit(F2C_PV_LDEP_INTERSECT);
        match self {
            Self::Section(granule) => granule.has_map(hashes),
            Self::List(granule) => granule
                .summary
                .is_none_or(|keys| sets_intersect_packed(keys.map_bytes, 0, 0, false, keys.head.n_maps, hashes)),
        }
    }
    /// The keys of the granule in short, and whether they are all of its entities and all of its map keys.
    fn summary(&self) -> Option<(GranDepsSummary, bool, bool)> {
        match self {
            Self::Section(granule) => {
                let slot = granule.slot();
                let keys = GranDepsSummary {
                    fk_min: slot.fk_min,
                    fk_max: slot.fk_max,
                    fk_bloom: slot.fk_bloom,
                    map_bloom: slot.map_bloom,
                    n_fks: slot.nfks,
                    n_maps: slot.nmaps,
                };
                let has = |flag| slot.flags & flag != 0;
                Some((keys, has(SIFT_LDEP_SLOT_FK_COMPLETE), has(SIFT_LDEP_SLOT_MAP_COMPLETE)))
            }
            Self::List(granule) => granule.summary.map(|keys| (keys.head, true, true)),
        }
    }
    /// Whether the granule reads none of the `changed` keys. False when that is not known.
    pub(crate) fn is_untouched(&self, changed: Option<&SiftLookupDirtyView>) -> bool {
        if matches!(self, Self::Section(granule) if granule.slot().flags & SIFT_LDEP_SLOT_BYPASS != 0) {
            return true;
        }
        let (Some(changed), Some((keys, all_fks, all_maps))) = (changed, self.summary()) else { return false };
        let ids_known = changed.entity_unchanged || changed.entity_exact && !changed.entity_unkeyed_add && all_fks;
        let maps_known = changed.lookup_unchanged || changed.lookup_exact && all_maps;
        if !ids_known || !maps_known {
            return false;
        }
        let (ids, hashes) = (conn_keys_slice(&changed.entity_ids), conn_keys_slice(&changed.map_hashes));
        let reads_id = || {
            keys.n_fks > 0
                && range_overlaps_sorted(ids, keys.fk_min, keys.fk_max)
                && bloom_may_match(keys.fk_bloom, ids, changed.entity_bloom_union)
                && self.has_entity(ids)
        };
        let reads_map = || {
            keys.n_maps > 0 && bloom_may_match(keys.map_bloom, hashes, changed.map_bloom_union) && self.has_map(hashes)
        };
        (changed.entity_unchanged || !reads_id()) && (changed.lookup_unchanged || !reads_map())
    }
}
/// For the C unit tests: 1 when granule `g` of a section reads none of the `changed` keys, 0 when it may read one,
/// -1 when the section is damaged.
///
/// # Safety
/// `sec` is null or has `len` bytes, `changed` is null or valid.
pub unsafe extern "C" fn sift_lookup_deps_pruned(
    sec: *const c_void,
    len: u64,
    ngranules: u32,
    spec: u64,
    g: u32,
    listed: bool,
    changed: *const SiftLookupDirtyView,
) -> c_int {
    let bytes = unsafe { opt_slice(sec.cast(), len as usize) };
    let section = open_deps_section(bytes, ngranules, spec);
    let granule = section.ok().and_then(|section| GranuleReads::of_section(&section, g, listed));
    granule.map_or(-1, |granule| granule.is_untouched(unsafe { changed.as_ref() }).into())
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
pub unsafe extern "C" fn sift_gran_deps_finish(buf: *mut SiftGranDepsBuf, hdr: *mut SiftDerivedGranDeps) -> u64 {
    unsafe {
        f2c_phase_visit(F2C_PV_LDEP_GRAN_FINISH);
        let (b, h) = (&mut *buf, &mut *hdr);
        *h = SiftDerivedGranDeps::default();
        if b.n_fks > 1 && !b.fks.is_null() {
            f2c_phase_visit(F2C_PV_LDEP_SORT_UNIQUE);
        }
        b.n_fks = sort_dedup(sift_pg_base::guard::opt_slice_mut(b.fks, b.n_fks as usize)) as u32;
        b.n_maps = sort_dedup(sift_pg_base::guard::opt_slice_mut(b.maps, b.n_maps as usize)) as u32;
        h.n_fks = b.n_fks;
        h.n_maps = b.n_maps;
        if b.n_fks > 0 && !b.fks.is_null() {
            let s = opt_slice(b.fks, b.n_fks as usize);
            h.fk_min = s[0];
            h.fk_max = s[s.len() - 1];
            for &v in s {
                h.fk_bloom |= sift_lookup_bloom_mask(v as u64);
            }
        }
        if b.n_maps > 0 && !b.maps.is_null() {
            let s = opt_slice(b.maps, b.n_maps as usize);
            for &v in s {
                h.map_bloom |= sift_lookup_bloom_mask(v as u64);
            }
        }
        (size_of::<SiftDerivedGranDeps>() as u64) + u64::from(b.n_fks) * 8 + u64::from(b.n_maps) * 8
    }
}
