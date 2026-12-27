//! Direct Rust orchestration replacing ~600 LOC of non-PG lookup helpers
//! previously in `src/host_pg/f2_lookup_pg.c`.

use crate::f2::preagg::pdl_pg::lookup_core::{
    sift_derived_cache_open, sift_host_lookup_mvcc_lock, sift_host_lookup_phase_visit,
    sift_host_lookup_unavailable_status,
};
use crate::f2::preagg::pdl_pg::lookup_ddl::{sift_list_lookup_option, sift_list_lookup_source};
use sift_pg_base::pg::frame::pg_result;

use crate::f2::preagg::api::am_bridge::sift_f2c_current_mem_ctx;
use crate::f2::preagg::derived_host_ops::shims::sift_preagg_verdict;
#[inline]
unsafe fn sift_list_lookup_resolve(
    source: *const CListLookupSource,
    r: *mut CListLookupResolved,
    ddl: bool,
    journals: *const u32,
) -> c_int {
    unsafe {
        crate::f2::preagg::pdl_pg::lookup_ddl::sift_list_lookup_resolve(
            source,
            r.cast(),
            ddl,
            journals,
        )
    }
}
#[inline]
unsafe fn sift_list_lookup_resolved_close(r: *mut CListLookupResolved, lock: c_int) {
    unsafe {
        crate::f2::preagg::pdl_pg::lookup_ddl::sift_list_lookup_resolved_close(r.cast(), lock)
    }
}
#[inline]
unsafe fn sift_derived_cache_prepare_view(
    r: *const CListLookupResolved,
    cx: *mut sift_abi::HostMemCtx,
) -> CDerivedListBuildView {
    unsafe { crate::f2::preagg::pdl_pg::lookup_core::sift_derived_cache_prepare_view(r.cast(), cx) }
}
#[inline]
unsafe fn sift_host_lookup_fill_dirty_view(
    entry: *mut CLookupDirtyView,
    r: *const CListLookupResolved,
    snap: *mut c_void,
    h: *const CDerivedListHdr,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_fill_dirty_view(
            entry,
            r.cast(),
            snap,
            h.cast(),
        )
    }
}
#[inline]
unsafe fn sift_host_lookup_locators_match(
    r: *const CListLookupResolved,
    h: *const CDerivedListHdr,
) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_locators_match(r.cast(), h.cast())
    }
}
#[inline]
unsafe fn sift_host_lookup_validation_room(cache: *const CDerivedListCache, bytes: usize) -> bool {
    unsafe {
        crate::f2::preagg::pdl_pg::lookup_core::sift_host_lookup_validation_room(
            cache.cast_mut().cast(),
            bytes,
        )
    }
}
use crate::host::sift_col_meta_upgrade_minor;

use crate::f2::preagg::derived_host_ops::shims::sift_part_open_desc;
#[inline]
unsafe fn sift_part_read_section_bytes(
    rel: *mut sift_abi::HostRel,
    part: *const sift_pg_col::host::types::CSiftPart,
    sec: *const crate::shared::CSecDirEntry,
    off: u64,
    len: u64,
    out: *mut c_void,
) {
    unsafe { crate::host::sift_part_read_section_bytes(rel, part, sec, off, len, out) }
}
use crate::f2::preagg::decl::sift_preagg_decl_disabled;
use crate::f2::preagg::lookup_cache_rs::sift_derived_cache_close;
use crate::f2::preagg::part_helpers::pg_memctx_switch as MemoryContextSwitchTo;
use crate::host::sift_conn_has;
use crate::host::sift_mem_budget_bytes;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, offset_of, size_of};
use core::ptr;

use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::format::{SIFT_F2_FMT_2_3, SIFT_F2_FMT_2_4};

use crate::c_host::sift_host_free;
use crate::host::host_alloc_bytes;
use crate::host::sift_part_section;
use crate::host::sift_rs_deps_base_zones_pruned;
use crate::host::sift_rs_dirty_view_insert;
use crate::host::sift_rs_dirty_view_probe;
use crate::shared::CColIn;
use crate::shared::CDerivedListBuildView;
use crate::shared::CDerivedListHdr;
use crate::shared::CLookupCacheMeta;
use crate::shared::SiftPartDesc;

use super::api::abi::{CColSchema, CDerivedBase, CListLookupSource, CPart, CPreaggIndexSpec};
use super::derived_abi::SiftConnStamp;
use super::lookup_deps::{SiftDerivedListPart, SiftLookupDirtyView};
use super::ops::SiftPartDictC;
use super::plan::SiftColIn;

use crate::abi::consts::{SIFT_BUDGET_MAINT_MEM, SIFT_BUDGET_WORK_MEM};
use crate::f2::preagg::common::{
    SIFT_DERIVED_LIST_BYPASS_ONLY, SIFT_LOOKUP_BUSY, SIFT_LOOKUP_OK, SIFT_LOOKUP_SNAPSHOT,
    SIFT_MEM_MAX_BLOCK,
};
const SIFT_F23_LOOKUP_DEPS_V2: u64 = 1u64 << 32;
const SIFT_F24_LDEP_V2: u64 = 1u64 << 40;
use crate::f2::consts::SIFT_F24_REVERSE_DEP_POSTINGS;
use crate::f2::preagg::common::{ACCESS_SHARE_LOCK, NO_LOCK};

pub use sift_pg_f2_storage::host::CListLookupResolved;

const _: () = assert!(size_of::<CListLookupResolved>() == 104);
const _: () = assert!(offset_of!(CListLookupResolved, key) == 42);
const _: () = assert!(offset_of!(CListLookupResolved, fk) == 52);
const _: () = assert!(offset_of!(CListLookupResolved, group) == 56);
const _: () = assert!(offset_of!(CListLookupResolved, raw) == 60);
const _: () = assert!(offset_of!(CListLookupResolved, bypass) == 68);
const _: () = assert!(offset_of!(CListLookupResolved, where_str) == 96);

pub use crate::shared::CConnKeys;

const _: () = assert!(size_of::<CConnKeys>() == 40);
const _: () = assert!(offset_of!(CConnKeys, n) == 24);

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CLookupDirtyView {
    pub key: [SiftConnStamp; 2],
    pub entity_exact: bool,
    pub entity_unkeyed_add: bool,
    pub _pad0: [u8; 2],
    pub lookup_unchanged: bool,
    pub _pad1: [u8; 3],
    pub entity_ids: CConnKeys,
    pub map_hashes: CConnKeys,
    pub _tail: [u8; 16],
}

const _: () = assert!(size_of::<CLookupDirtyView>() == 136);
const _: () = assert!(offset_of!(CLookupDirtyView, entity_exact) == 32);
const _: () = assert!(offset_of!(CLookupDirtyView, lookup_unchanged) == 36);
const _: () = assert!(offset_of!(CLookupDirtyView, entity_ids) == 40);
const _: () = assert!(offset_of!(CLookupDirtyView, map_hashes) == 80);

pub use sift_pg_f2_storage::host::CDerivedListCache;

const _: () = assert!(size_of::<CDerivedListCache>() == 1184);
const _: () = assert!(offset_of!(CDerivedListCache, cx) == 8);
const _: () = assert!(offset_of!(CDerivedListCache, rs_cache) == 40);
const _: () = assert!(offset_of!(CDerivedListCache, scratch_cx) == 72);
const _: () = assert!(offset_of!(CDerivedListCache, r) == 80);
const _: () = assert!(offset_of!(CDerivedListCache, h) == 184);
const _: () = assert!(offset_of!(CDerivedListCache, dirty_cx) == 352);
const _: () = assert!(offset_of!(CDerivedListCache, ncols) == 360);
const _: () = assert!(offset_of!(CDerivedListCache, snap) == 368);
const _: () = assert!(offset_of!(CDerivedListCache, fact_pk) == 384);
const _: () = assert!(offset_of!(CDerivedListCache, entity_idx) == 400);
const _: () = assert!(offset_of!(CDerivedListCache, published) == 1177);
const _: () = assert!(offset_of!(CDerivedListCache, next_part_id) == 1180);

#[repr(C)]
#[derive(Debug)]
pub struct CLookupPlannerFull {
    pub view: CDerivedListBuildView,
    pub verdict: *mut c_void,
    pub ready: bool,
    pub owns_locks: bool,
    pub _pad: [u8; 6],
}

const _: () = assert!(size_of::<CLookupPlannerFull>() == 296);

unsafe extern "C" {
    static sift_format_version: c_int;
}

#[inline]
unsafe fn sift_col_options_preagg(index: *mut sift_abi::HostRel) -> *const c_void {
    unsafe { crate::host::sift_col_options_preagg(index).cast() }
}

use crate::pg::externs::MemoryContextStrdup;

use crate::f2::preagg::common::{
    MemoryContextDelete, MemoryContextReset, UnlockRelationOid, UnregisterSnapshot,
};

use crate::host::compact_sift_mem_allocset_create as sift_mem_allocset_create;

#[inline]
pub(crate) unsafe fn sift_meta_is_f2(rel: *mut sift_abi::HostRel) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::host::sift_meta_is_f2(rel) }
}

use crate::f2::preagg::derived_host_ops::sift_col_meta_read;

#[inline]
unsafe fn schema_ncols_override(src: *const CColSchema, ncols: c_int) -> CColSchema {
    // SAFETY: `SiftColSchema.ncols` is `c_int` at offset 0.
    unsafe {
        let mut copy = *src;
        *(&raw mut copy).cast::<c_int>() = ncols;
        copy
    }
}

/// Returns pointer to output dictionary `out_idx` of `dlp` (`sift_derived_list_dict`).
pub unsafe fn sift_derived_list_dict(dlp: *const c_void, out_idx: c_int) -> *const SiftPartDictC {
    // SAFETY: caller guarantees `out_idx < dlp.hdr.n_out`.
    unsafe { &(*dlp.cast::<SiftDerivedListPart>()).dict[out_idx as usize] }
}

/// Extracts cache metadata for Rust lookup build/read orchestrators (`sift_host_lookup_cache_meta`).
pub unsafe extern "C" fn sift_host_lookup_cache_meta(
    cache: *mut sift_abi::HostLookupCache,
    out: *mut CLookupCacheMeta,
) {
    // SAFETY: `cache` points to `CDerivedListCache` and `out` points to `CLookupCacheMeta`.
    unsafe {
        let c = cache.cast::<CDerivedListCache>();
        *out = CLookupCacheMeta {
            h: (*c).h,
            fk: (*c).r.fk,
            group: (*c).r.group,
            bypass: (*c).r.bypass,
            raw: (*c).r.raw,
            has_key1: (*c).r.key[1] != 0,
            _pad0: [0; 3],
            where_str: (*c).r.where_str,
            fact_pk: (*c).fact_pk,
            next_part_id: &raw mut (*c).next_part_id,
            published: &raw mut (*c).published,
        };
    }
}

/// Resets `cache->scratch_cx` (`sift_host_lookup_cache_reset_scratch`).
pub unsafe extern "C" fn sift_host_lookup_cache_reset_scratch(
    cache: *mut sift_abi::HostLookupCache,
) {
    if !cache.is_null() {
        // SAFETY: `cache` is non-null.
        unsafe {
            let c = cache.cast::<CDerivedListCache>();
            if !(*c).scratch_cx.is_null() {
                MemoryContextReset((*c).scratch_cx);
            }
        }
    }
}

/// Checks whether entity index is open on `cache` (`sift_host_lookup_cache_has_entity_idx`).
pub unsafe fn sift_host_lookup_cache_has_entity_idx(cache: *const CDerivedListCache) -> bool {
    // SAFETY: `cache` may be null.
    !cache.is_null() && unsafe { !(*cache).entity_idx.is_null() }
}

/// Checks if `keys` contains `v` (`sift_host_lookup_conn_has`).
pub unsafe fn sift_host_lookup_conn_has(
    keys: *const super::lookup_deps::SiftConnKeys,
    v: i64,
) -> bool {
    // SAFETY: direct call.
    unsafe { sift_conn_has(keys.cast(), v) }
}

/// Returns dirty view for `spec`'s lookup source (`sift_host_lookup_spec_dirty_view`).
pub unsafe extern "C" fn sift_host_lookup_spec_dirty_view(
    spec: *const c_void,
    view: *const CDerivedListBuildView,
    h: *const CDerivedListHdr,
    fk_out: *mut c_int,
    cx: *mut sift_abi::HostMemCtx,
) -> *const SiftLookupDirtyView {
    // SAFETY: delegates to `sift_derived_list_dirty_view_for_view`.
    unsafe {
        let sp = spec.cast::<CPreaggIndexSpec>();
        sift_derived_list_dirty_view_for_view(&(*sp).lookup, (*sp).plan.ncols, view, h, fk_out, cx)
            .cast()
    }
}

/// Returns lookup cache for `spec` (`sift_host_lookup_spec_cache`).
pub unsafe extern "C" fn sift_host_lookup_spec_cache(
    spec: *const c_void,
    view: *mut CDerivedListBuildView,
) -> *mut sift_abi::HostLookupCache {
    // SAFETY: delegates to `sift_derived_list_view_cache`.
    unsafe {
        let sp = spec.cast::<CPreaggIndexSpec>();
        sift_derived_list_view_cache((&raw const (*sp).lookup).cast(), (*sp).plan.ncols, view)
    }
}

/// Checks if a base part is pruned by dirty entity zones (`sift_deps_base_part_pruned`).
pub(crate) unsafe fn sift_deps_base_part_pruned(
    base_rel: *mut c_void,
    base_part: *const CPart,
    fk_phys_leaf: c_int,
    dirty: *const CLookupDirtyView,
) -> bool {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        sift_host_lookup_phase_visit(0);
        if dirty.is_null()
            || !(*dirty).lookup_unchanged
            || !(*dirty).entity_exact
            || (*dirty).entity_unkeyed_add
        {
            return false;
        }
        if (*dirty).entity_ids.n == 0 {
            return true;
        }
        if base_rel.is_null()
            || base_part.is_null()
            || fk_phys_leaf < 0
            || fk_phys_leaf >= c_int::from((*base_part).hdr.ncols)
        {
            return false;
        }
        let zs = sift_part_section(
            base_part.cast(),
            sift_f2_wire::tags::SiftSectionTag::SecZones as u16,
        );
        let ng = (*base_part).hdr.ngranules;
        // sizeof(SiftZone) == 24
        if zs.is_null()
            || ng == 0
            || (*zs).len != u64::from((*base_part).hdr.ncols) * u64::from(ng) * 24
        {
            return false;
        }
        let zones = host_alloc_bytes((ng as usize) * 24, false);
        sift_part_read_section_bytes(
            base_rel.cast(),
            base_part.cast(),
            zs,
            (fk_phys_leaf as u64) * u64::from(ng) * 24,
            u64::from(ng) * 24,
            zones.cast(),
        );
        let mut pruned = false;
        pg_result(base_rel.cast(), || {
            sift_rs_deps_base_zones_pruned(
                zones.cast(),
                ng,
                (*dirty).entity_ids.keys,
                (*dirty).entity_ids.n,
                &mut pruned,
            )
        });
        sift_host_free(zones);
        pruned
    }
}

/// Checks if a base part (opened by desc) is pruned (`sift_host_lookup_base_part_pruned`).
pub unsafe extern "C" fn sift_host_lookup_base_part_pruned(
    base: *const c_void,
    part: *const SiftPartDesc,
    part_id: u32,
    fk: c_int,
    dirty: *const SiftLookupDirtyView,
) -> bool {
    // SAFETY: opens base part and checks zone pruning.
    unsafe {
        let cb = base.cast::<CDerivedBase>();
        let bpart = sift_part_open_desc((*cb).rel, part, part_id).cast::<CPart>();
        let remap = match (*(*(*cb).store).host).build_col_remap {
            Some(f) => f(
                (*cb).store,
                (*cb).rel.cast(),
                bpart,
                sift_f2c_current_mem_ctx().cast(),
            ),
            None => ptr::null_mut(),
        };
        let fk_phys = if !remap.is_null() {
            c_int::from(*(*remap).phys.add(fk as usize))
        } else {
            fk
        };
        sift_deps_base_part_pruned((*cb).rel.cast(), bpart, fk_phys, dirty.cast())
    }
}

/// Finds first scalar DATE column in `schema` (`sift_host_lookup_schema_date_col`).
pub unsafe extern "C" fn sift_host_lookup_schema_date_col(
    schema: *const c_void,
    ncols: c_int,
    cols: *const SiftColIn,
) -> c_int {
    // SAFETY: `schema.cols` and `cols` cover `ncols`.
    unsafe {
        let sc = schema.cast::<CColSchema>();
        let ci = cols.cast::<CColIn>();
        for c in 0..(ncols as usize) {
            if (*(*sc).cols.add(c)).r#type == SIFT_COLT_DATE && (*ci.add(c)).group1 == 0 {
                return c as c_int;
            }
        }
        -1
    }
}

/// Upgrades index compat flags when lookup deps are written (`sift_lookup_deps_note_written`).
pub unsafe fn sift_lookup_deps_note_written(index: *mut sift_abi::HostRel, has_rdep: bool) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if index.is_null() || !sift_meta_is_f2(index) {
            return;
        }
        let v2 = sift_format_version >= c_int::from(SIFT_F2_FMT_2_4);
        let want = SIFT_F23_LOOKUP_DEPS_V2
            | if v2 { SIFT_F24_LDEP_V2 } else { 0 }
            | if has_rdep {
                SIFT_F24_REVERSE_DEP_POSTINGS
            } else {
                0
            };
        let minor = if v2 || has_rdep {
            SIFT_F2_FMT_2_4
        } else {
            SIFT_F2_FMT_2_3
        };
        let m = sift_col_meta_read(index);
        if m.format_minor < minor || (m.compat_flags & want) != want {
            sift_col_meta_upgrade_minor(index, minor, want);
        }
    }
}

/// Builds a dirty view for `view` without opening a full cache (`sift_derived_list_dirty_view_for_view`).
pub(crate) unsafe fn sift_derived_list_dirty_view_for_view(
    source: &CListLookupSource,
    ncols: c_int,
    view: *const CDerivedListBuildView,
    h: *const CDerivedListHdr,
    fk_out: *mut c_int,
    cx: *mut sift_abi::HostMemCtx,
) -> *const CLookupDirtyView {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if view.is_null() || (*view).snapshot.is_null() {
            return ptr::null();
        }
        let stored = schema_ncols_override((*source).schema, ncols);
        let mut binding = *source;
        binding.schema = &stored;
        let mut r = MaybeUninit::<CListLookupResolved>::zeroed().assume_init();
        let old = MemoryContextSwitchTo(cx);
        let journals = (*view).stamps_raw.as_ptr().cast::<u32>();
        if sift_list_lookup_resolve(&binding, &mut r, false, journals) != SIFT_LOOKUP_OK {
            MemoryContextSwitchTo(old);
            return ptr::null();
        }
        if !fk_out.is_null() {
            *fk_out = r.fk;
        }
        let entry =
            host_alloc_bytes(size_of::<CLookupDirtyView>(), true).cast::<CLookupDirtyView>();
        let ok = sift_host_lookup_fill_dirty_view(entry, &r, (*view).snapshot.cast(), h);
        sift_list_lookup_resolved_close(&mut r, ACCESS_SHARE_LOCK);
        MemoryContextSwitchTo(old);
        if ok { entry } else { ptr::null() }
    }
}

/// Probes or builds a cached dirty view (`sift_derived_list_dirty_view`).
pub unsafe extern "C" fn sift_derived_list_dirty_view(
    cache: *mut sift_abi::HostLookupCache,
    h: *const CDerivedListHdr,
) -> *const SiftLookupDirtyView {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let c = cache.cast::<CDerivedListCache>();
        let hdr = h;
        sift_host_lookup_phase_visit(1);
        let r = &(*c).r;
        if !sift_host_lookup_locators_match(r, hdr) {
            return ptr::null();
        }
        let dkey = [
            SiftConnStamp {
                lineage: (*hdr).entity_stamp_lineage,
                xmin: (*hdr).entity_stamp_xmin,
                reserved: 0,
            },
            SiftConnStamp {
                lineage: (*hdr).lookup_stamp_lineage,
                xmin: (*hdr).lookup_stamp_xmin,
                reserved: 0,
            },
        ];
        let kind = if !(*c).validation.is_null() {
            SIFT_BUDGET_WORK_MEM
        } else {
            SIFT_BUDGET_MAINT_MEM
        };
        let budget = (sift_mem_budget_bytes(kind, 1, 1) / 8)
            .max(128 * 1024)
            .min(8 * 1024 * 1024);
        let mut found_p = ptr::null_mut();
        let mut need_reset = false;
        pg_result(ptr::null_mut(), || {
            sift_rs_dirty_view_probe(
                (*c).rs_cache,
                dkey.as_ptr().cast(),
                budget,
                &mut found_p,
                &mut need_reset,
            )
        });
        if !found_p.is_null() {
            return found_p.cast();
        }
        if !sift_host_lookup_validation_room(c, SIFT_MEM_MAX_BLOCK as usize) {
            return ptr::null();
        }
        if (*c).dirty_cx.is_null() {
            (*c).dirty_cx =
                sift_mem_allocset_create((*c).cx.cast(), c"sift lookup dirty views".as_ptr())
                    .cast();
        } else if need_reset {
            MemoryContextReset((*c).dirty_cx);
        }
        let old = MemoryContextSwitchTo((*c).dirty_cx);
        let entry =
            host_alloc_bytes(size_of::<CLookupDirtyView>(), true).cast::<CLookupDirtyView>();
        (*entry).key = dkey;
        let _ = sift_host_lookup_fill_dirty_view(entry, r, (*c).snap.cast(), hdr);
        MemoryContextSwitchTo(old);
        let ebytes = size_of::<CLookupDirtyView>()
            + (((*entry).entity_ids.n + (*entry).map_hashes.n) as usize) * size_of::<i64>();
        pg_result(ptr::null_mut(), || {
            sift_rs_dirty_view_insert((*c).rs_cache, dkey.as_ptr().cast(), entry.cast(), ebytes)
        });
        entry.cast()
    }
}

/// Checks MVCC lock + journal freshness (`sift_derived_list_mvcc_ok`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_mvcc_ok(
    dlp: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    // SAFETY: `dlp` is valid.
    unsafe {
        let flags = (*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>()).flags;
        sift_host_lookup_mvcc_lock(dlp, snap, (flags & SIFT_DERIVED_LIST_BYPASS_ONLY) == 0)
    }
}

/// Checks MVCC lock for bypass-only/deps-bearing parts (`sift_derived_list_mvcc_bypass`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_mvcc_bypass(
    dlp: *const SiftDerivedListPart,
    snap: *mut sift_abi::HostSnap,
) -> bool {
    // SAFETY: `dlp` is valid.
    unsafe {
        let flags = (*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>()).flags;
        let has_v2 = if (*dlp).deps_loaded {
            !(*dlp).deps_v2_slots.is_null()
        } else {
            (flags & SIFT_DERIVED_LIST_BYPASS_ONLY) == 0
                && !sift_part_section(
                    (*dlp).part,
                    sift_f2_wire::tags::SiftSectionTag::SecLookupDeps as u16,
                )
                .is_null()
        };
        (!(*dlp).dependent.is_null() || has_v2) && sift_host_lookup_mvcc_lock(dlp, snap, false)
    }
}

/// Releases AccessShare locks taken by `mvcc_lock` (`sift_derived_list_unlock`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_unlock(dlp: *const SiftDerivedListPart) {
    // SAFETY: `dlp` is valid.
    unsafe {
        if (*dlp).mvcc_cached {
            return;
        }
        let h = &*(&raw const (*dlp).hdr).cast::<CDerivedListHdr>();
        UnlockRelationOid(h.lookup_jrnl_oid, ACCESS_SHARE_LOCK);
        UnlockRelationOid(h.lookup_relid, ACCESS_SHARE_LOCK);
        UnlockRelationOid(h.entity_jrnl_oid, ACCESS_SHARE_LOCK);
        UnlockRelationOid(h.entity_relid, ACCESS_SHARE_LOCK);
    }
}

/// Releases resources owned by a `SiftDerivedListBuildView` (`sift_derived_list_view_end`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_derived_list_view_end(view: *mut CDerivedListBuildView) {
    if view.is_null() {
        return;
    }
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let v = view;
        if !(*v).cache.is_null() {
            let c = (*v).cache.cast::<CDerivedListCache>();
            let lock = if (*c).published {
                NO_LOCK
            } else {
                ACCESS_SHARE_LOCK
            };
            sift_derived_cache_close(c.cast(), lock);
            (*v).cache = ptr::null_mut();
        }
        if (*v).owns_snapshot {
            UnregisterSnapshot((*v).snapshot);
            if !(*v).probe.is_null() {
                sift_host_free((*v).probe.cast_mut());
            }
        }
        (*v).probe = ptr::null();
        (*v).probe_bytes = 0;
        if !(*v).where_str.is_null() {
            sift_host_free((*v).where_str);
        }
        (*v).where_str = ptr::null_mut();
        (*v).snapshot = ptr::null_mut();
        (*v).owns_snapshot = false;
        (*v).cache_failed = false;
    }
}

unsafe fn prepare_view(
    index: *mut sift_abi::HostRel,
    binding: *const CListLookupSource,
) -> CDerivedListBuildView {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let mut view = MaybeUninit::<CDerivedListBuildView>::zeroed().assume_init();
        let enabled = if !binding.is_null() {
            !(*binding).decl.is_null()
        } else {
            !sift_list_lookup_option(index).is_null()
                && !sift_preagg_decl_disabled(sift_col_options_preagg(index).cast())
        };
        if !enabled {
            return view;
        }
        let parent = sift_f2c_current_mem_ctx().cast::<c_void>();
        let cx = sift_mem_allocset_create(parent.cast(), c"sift derived list snapshot".as_ptr());
        let old = MemoryContextSwitchTo(cx.cast());
        let source = if !binding.is_null() {
            *binding
        } else {
            sift_list_lookup_source(index)
        };
        let mut r = MaybeUninit::<CListLookupResolved>::zeroed().assume_init();
        view.status = sift_list_lookup_resolve(&source, &mut r, false, ptr::null());
        if view.status == SIFT_LOOKUP_OK {
            view = sift_derived_cache_prepare_view(&r, parent.cast());
            if !view.snapshot.is_null() && !r.where_str.is_null() {
                view.where_str = MemoryContextStrdup(parent.cast(), r.where_str);
            }
        }
        sift_list_lookup_resolved_close(
            &mut r,
            if !view.probe.is_null() {
                NO_LOCK
            } else {
                ACCESS_SHARE_LOCK
            },
        );
        MemoryContextSwitchTo(old);
        MemoryContextDelete(cx.cast());
        if !view.snapshot.is_null() {
            view.cx = parent;
        }
        view
    }
}

/// Prepares a list-lookup build view for `index` (`sift_derived_list_prepare`).
pub unsafe extern "C" fn sift_derived_list_prepare(
    index: *mut sift_abi::HostRel,
) -> CDerivedListBuildView {
    // SAFETY: delegates to `prepare_view`.
    unsafe { prepare_view(index, ptr::null()) }
}

/// Prepares a list-lookup build view for `source` (`sift_derived_list_prepare_on`).
pub(crate) unsafe fn sift_derived_list_prepare_on(
    source: *const c_void,
    defer_busy: bool,
) -> CDerivedListBuildView {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let src = source.cast::<CListLookupSource>();
        let mut view = prepare_view((*src).index, src);
        if view.status != SIFT_LOOKUP_OK {
            sift_derived_list_view_end(&mut view);
            if !defer_busy
                || (view.status != SIFT_LOOKUP_BUSY && view.status != SIFT_LOOKUP_SNAPSHOT)
            {
                sift_host_lookup_unavailable_status(src, view.status);
            }
        }
        view
    }
}

/// Lazily opens and caches `SiftDerivedListCache` on `view` (`sift_derived_list_view_cache`).
pub(crate) unsafe fn sift_derived_list_view_cache(
    source: *const c_void,
    ncols: c_int,
    view: *mut CDerivedListBuildView,
) -> *mut sift_abi::HostLookupCache {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        if view.is_null() || (*view).snapshot.is_null() || (*view).cache_failed {
            return ptr::null_mut();
        }
        if !(*view).cache.is_null() {
            let cur = (*view).cache.cast::<CDerivedListCache>();
            if (*cur).ncols == ncols {
                return cur.cast();
            }
        }
        let cx = if !(*view).cx.is_null() {
            (*view).cx
        } else {
            sift_f2c_current_mem_ctx().cast()
        };
        let cache = sift_derived_cache_open(
            source.cast(),
            ncols,
            view,
            ptr::null_mut(),
            cx.cast(),
            ptr::null_mut(),
        );
        if cache.is_null() {
            (*view).cache_failed = true;
            return ptr::null_mut();
        }
        if (*view).cache.is_null() {
            (*view).cache = cache.cast();
        }
        cache.cast()
    }
}

/// Opens a cache for `sift_derived_list_begin_on_view` (`sift_host_lookup_begin_open`).
pub unsafe extern "C" fn sift_host_lookup_begin_open(
    source: *const c_void,
    ncols: c_int,
    view: *mut CDerivedListBuildView,
    cx: *mut sift_abi::HostMemCtx,
    owns_cache_out: *mut bool,
    schema_out: *mut *const c_void,
) -> *mut sift_abi::HostLookupCache {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let src = source.cast::<CListLookupSource>();
        let v = view;
        *owns_cache_out = false;
        *schema_out = (*src).schema.cast();
        if !v.is_null() {
            if (*v).snapshot.is_null() || (*v).cache_failed {
                return ptr::null_mut();
            }
            return sift_derived_list_view_cache(source, ncols, v);
        }
        if (*src).decl.is_null() {
            return ptr::null_mut();
        }
        let cache = sift_derived_cache_open(
            src,
            ncols,
            ptr::null(),
            ptr::null_mut(),
            cx,
            ptr::null_mut(),
        );
        if !cache.is_null() {
            *owns_cache_out = true;
        }
        cache.cast()
    }
}

/// Opens a read-only `SiftLookupPlanner` (`sift_lookup_planner_open`).
pub(crate) unsafe fn sift_lookup_planner_open(
    index: *mut sift_abi::HostRel,
    source: *const c_void,
    read_only: bool,
    planner: *mut CLookupPlannerFull,
) {
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let p = planner;
        let src = source.cast::<CListLookupSource>();
        ptr::write_bytes(p, 0, 1);
        if src.is_null() || (*src).decl.is_null() {
            return;
        }
        (*p).view = sift_derived_list_prepare_on(source, true);
        if (*p).view.status != SIFT_LOOKUP_OK || (*p).view.snapshot.is_null() {
            sift_derived_list_view_end(&mut (*p).view);
            return;
        }
        (*p).view.cx = sift_f2c_current_mem_ctx().cast();
        (*p).verdict = sift_preagg_verdict(index);
        (*p).ready = true;
        (*p).owns_locks = read_only && !(*p).view.probe.is_null();
    }
}

/// Closes a `SiftLookupPlanner` and releases held relation locks (`sift_lookup_planner_close`).
pub(crate) unsafe fn sift_lookup_planner_close(planner: *mut sift_abi::HostPlannerInfo) {
    if planner.is_null() {
        return;
    }
    // SAFETY: zero live `Drop` locals across PG calls.
    unsafe {
        let p = planner.cast::<CLookupPlannerFull>();
        let mut entity_rel = 0u32;
        let mut entity_jrnl = 0u32;
        let mut lookup_rel = 0u32;
        let mut lookup_jrnl = 0u32;
        let mut entity_idx = 0u32;
        let mut unlock = false;
        if (*p).owns_locks {
            entity_rel = (*p).view.header.entity_relid;
            entity_jrnl = (*p).view.header.entity_jrnl_oid;
            lookup_rel = (*p).view.header.lookup_relid;
            lookup_jrnl = (*p).view.header.lookup_jrnl_oid;
            // SiftDerivedListStamps.entity is Oid at offset 8
            entity_idx = (*p).view.stamps_raw.as_ptr().add(8).cast::<u32>().read();
            unlock = true;
        }
        sift_derived_list_view_end(&mut (*p).view);
        if unlock {
            if entity_idx != 0 {
                UnlockRelationOid(entity_idx, ACCESS_SHARE_LOCK);
            }
            if lookup_jrnl != 0 {
                UnlockRelationOid(lookup_jrnl, ACCESS_SHARE_LOCK);
            }
            if lookup_rel != 0 {
                UnlockRelationOid(lookup_rel, ACCESS_SHARE_LOCK);
            }
            if entity_jrnl != 0 {
                UnlockRelationOid(entity_jrnl, ACCESS_SHARE_LOCK);
            }
            if entity_rel != 0 {
                UnlockRelationOid(entity_rel, ACCESS_SHARE_LOCK);
            }
        }
        ptr::write_bytes(p, 0, 1);
    }
}
