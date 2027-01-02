use super::{call_host_out, storage};
use crate::f2::preagg::derived_maint_api::maint_step::sift_derived_wants_restart;
use crate::scope::store::abi::{SiftDerivedLedger, SiftDerivedLinkHeader, SiftDerivedRecord};
use crate::scope::store::cfg::structs::CScopeMapMeasures;
use crate::scope::store::open::CScopeLayoutFull;
use crate::scope::store::pg::phase_stats::sift_pg_w5b_rel_is_scope_am;
use crate::scope::store::slot_abi::CPlanSnapshot;
use crate::scope::store::types::CSourcePage;
use crate::shared::CSiftPartitionEntry;
use core::ffi::{CStr, c_char, c_void};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, HostSnap, PgList};
use sift_f2_manifest::wire::SiftColMetaPageData;
use sift_host::SiftError;
use sift_pg_base::guard::call_host;
use sift_pg_base::pg::guard;

/// The kind of maintenance that refreshes the scopes of a relation.
const SIFT_MK_SCOPE_REFRESH: i32 = 4;
pub(crate) fn sift_pg_derived_ledger_write_below(
    ix: &sift_abi::HostRel,
    nx: &SiftDerivedLedger,
    prev: Option<&SiftDerivedLedger>,
    guard: &mut sift_abi::HostBuildGuard,
    cut: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_write_below(
                ix,
                nx,
                prev,
                &mut *ptr::from_mut(guard).cast(),
                cut,
            );
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w6a_derived_identity(base_rel: *mut sift_abi::HostRel, store: *mut sift_pg_table::types::CSiftF2Store, summary: *mut sift_abi::HostRel, out: *mut SiftDerivedLinkHeader) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_derived_identity(base_rel, store, summary, out.cast(), err) });
    pub(crate) sift_pg_w6a_derived_scope_root(index: *mut HostRel, meta: *const SiftColMetaPageData, hdr: *mut SiftDerivedLinkHeader, root: *mut SiftDerivedRecord, found_out: &mut bool) -> Result<(), sift_host::SiftError> => crate::scope::store::pg::pg_try_copy(|| { *found_out = crate::f2::preagg::derived_ledger_api::epochs::sift_derived_scope_root(sift_pg_base::pg::held(index), meta.cast(), hdr.cast(), root.cast(),) });
}
pub(crate) fn sift_pg_w6a_derived_note_unusable(
    summary: &sift_abi::HostRel,
    base_rel: &sift_abi::HostRel,
    store: Option<&mut sift_pg_table::types::CSiftF2Store>,
    hdr: &SiftDerivedLinkHeader,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            let mut base = crate::scope::store::abi::CDerivedBase {
                rel: core::ptr::null_mut(),
                store: core::ptr::null_mut(),
                leaf: core::ptr::null_mut(),
                required: core::ptr::null_mut(),
            };
            base.rel = base_rel.as_ptr().cast();
            base.store = store.map_or(ptr::null_mut(), |s| ptr::from_mut(s).cast());
            crate::f2::preagg::derived_maint_api::inspect::sift_derived_note_unusable(
                summary.as_ptr().cast(),
                (&raw const base).cast(),
                ptr::from_ref(hdr).cast(),
                c"sift_scope".as_ptr(),
            );
        })
    }
}
#[inline]
pub(crate) fn sift_pg_w6a_derived_ledger_read(
    summary: &sift_abi::HostRel,
    cm: &SiftColMetaPageData,
    ledger: &mut SiftDerivedLedger,
    read_all: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_read(
                summary.as_ptr().cast(),
                core::ptr::from_ref(cm).cast(),
                core::ptr::from_mut(ledger).cast(),
                read_all,
            );
        })
    }
}
#[inline]
pub(crate) fn sift_pg_source_next(
    rel: Option<&HostRel>,
    e: &CSiftPartitionEntry,
    c: &mut [u64],
    pg: &mut CSourcePage,
) -> Result<bool, sift_host::SiftError> {
    let mut has = false;
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            has = crate::host::sift_source_next(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                ptr::from_ref(e).cast(),
                c.as_mut_ptr().cast(),
                ptr::from_mut(pg).cast(),
            )
        })
    }?;
    Ok(has)
}
/* ---- Catalog / Open / Snapshot / Plan / Maint / Granule / Keystore / Par Leaves ---- */
pub(crate) fn sift_pg_w6a_lock_heap_nowait(
    index: &HostRel,
    heap_oid_out: &mut u32,
    heap_out: &mut *mut HostRel,
    locked_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    let (p1, u1, u2) = call_host_out((ptr::null_mut(), 0u64, 0u64), |out, err| unsafe {
        storage::sift_f2s_pg_f2s_lock_heap_nowait(
            index.as_ptr().cast(),
            &raw mut out.0,
            &raw mut out.1,
            &raw mut out.2,
            err,
        )
    })?;
    *heap_oid_out = u1 as u32;
    *heap_out = p1.cast();
    *locked_out = u2 != 0;
    Ok(())
}
#[inline]
pub(crate) fn sift_pg_w6b_index_open_share(oid: u32, out: &mut *mut HostRel) -> Result<(), sift_host::SiftError> {
    *out = call_host_out(ptr::null_mut(), |p, err| unsafe { storage::sift_f2s_pg_index_open(u64::from(oid), p, err) })?
        .cast();
    Ok(())
}
#[inline]
pub(crate) unsafe fn sift_pg_w6a_scope_take(
    rel: &HostRel,
    ord: i32,
    snap: Option<&sift_abi::HostSnap>,
    stamps: *mut c_void,
    why_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a_i1: i64 = 0;
            let st = storage::sift_f2s_pg_scope_take(
                i64::from(ord),
                rel.as_ptr().cast(),
                snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                stamps.cast(),
                &raw mut a_i1,
                err,
            );
            *why_out = a_i1 as i32;
            st
        })
    }
}
pub(crate) fn sift_pg_w5b_scope_changed(
    rel: &HostRel,
    ord: i32,
    stamp: &[u8],
    snap: &sift_abi::HostSnap,
    cap: u32,
    keys: Option<&[i64]>,
    km: Option<&mut sift_pg_base::abi::engine::CSiftKeyMap>,
    changed: &mut crate::shared::SiftConnKeysC,
    why_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    let mut result_i1: i64 = 0;
    let (keys_p, nkeys) = keys.map_or((ptr::null(), 0u64), |s| (s.as_ptr(), s.len() as u64));
    let km_p = km.map_or(ptr::null_mut(), ptr::from_mut);
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_changed(
            i64::from(ord),
            rel.as_ptr().cast(),
            stamp.as_ptr().cast(),
            snap.as_ptr(),
            keys_p.cast(),
            km_p,
            (&raw mut *changed).cast(),
            u64::from(cap),
            nkeys,
            &raw mut result_i1,
            err,
        )
    })?;
    *why_out = result_i1 as i32;
    Ok(())
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_list_append_int(list: *mut *mut sift_abi::PgList, val: i32) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_lappend_int(i64::from(val), list.cast(), err) });
    pub(crate) sift_pg_list_append_ptr(list: *mut *mut sift_abi::PgList, ptr: *mut u8) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_lappend(list.cast(), ptr.cast(), err) });
}
/* ---- Plan / Store / Readiness / Maint / Granule / DV / L0 / KeyStore / Par ---- */
pub(crate) fn sift_pg_plan_cache_get<T>(rel: Option<&HostRel>, out: &mut *const T) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null();
        let cur_p0 = sift_pg_base::pg::mcxt::mcxt_current();
        let mcxt = cur_p0;
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::host::sift_plan_cache_get(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()), mcxt).cast()
        })
    }
}
#[inline]
pub(crate) fn sift_pg_w5b_plan_get(
    rel: &HostRel,
    cx: &sift_abi::HostMemCtx,
    hydrated: bool,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            *out = if hydrated {
                crate::host::sift_plan_hydrated_get(rel.as_ptr(), cx.as_ptr()).cast()
            } else {
                crate::host::sift_plan_cache_get(rel.as_ptr(), cx.as_ptr()).cast()
            };
        })
    }
}
pub(crate) fn sift_pg_plan_ensure_inputs<T>(
    base: &sift_abi::HostRel,
    plan_io: &mut *const T,
) -> Result<(), sift_host::SiftError> {
    let mcxt = crate::scope::store::pg::pg_cur_mcxt();
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_plan_ensure_inputs(
                base,
                &mut *ptr::from_mut(plan_io).cast(),
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(mcxt),
                0,
            );
        })
    }
}
#[inline]
pub(crate) fn sift_pg_w6a_plan_ensure_hydrated(
    rel: Option<&HostRel>,
    plan_io: &mut *const CPlanSnapshot,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mcxt = crate::scope::store::pg::pg_cur_mcxt();

        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_plan_ensure_hydrated(
                rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()),
                ptr::from_mut(plan_io).cast(),
                mcxt,
            );
        })
    }
}
#[inline]
pub(crate) fn sift_pg_w6a_plan_has_l0(
    base: &sift_abi::HostRel,
    plan_io: &mut *const CPlanSnapshot,
    has_l0_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mcxt = sift_pg_base::pg::mcxt::mcxt_current();

        crate::scope::store::pg::pg_try_copy(|| {
            *has_l0_out = crate::host::sift_plan_has_l0(
                base,
                &mut *ptr::from_mut(plan_io).cast(),
                <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(mcxt),
            )
        })
    }
}
pub(crate) fn sift_pg_w4_plan_map_put(
    plan: &sift_pg_sys::pg::Plan,
    ord: i32,
    meta_gen: u64,
    hash: u32,
    maps: &CScopeMapMeasures,
    lay: &CScopeLayoutFull,
    has_bb: bool,
    bb: Option<&crate::f2::cube::abi::SiftScopeBaseBinsC>,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::scope::store::pg::pg_try_copy(|| {
            crate::host::sift_plan_scope_map_put(crate::host::SiftPlanScopeMapPutArgs {
                snap: ptr::from_ref(plan).cast(),
                ord,
                meta_gen,
                schema_hash: hash,
                maps: ptr::from_ref(maps).cast(),
                dims: ptr::from_ref(lay).cast(),
                has_base_bins: has_bb,
                base_bins: bb.map_or(ptr::null(), |b| ptr::from_ref(b).cast()),
            });
        })
    }
}
#[inline]
pub(crate) fn sift_pg_f2_store_open(
    rel: Option<&HostRel>,
    out: &mut *mut sift_pg_table::types::CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        *out = ptr::null_mut();
        crate::scope::store::pg::pg_try_copy(|| {
            *out = crate::host::sift_f2_store_open(rel.map_or(::core::ptr::null_mut(), |r| r.as_ptr()))
        })
    }
}
/* ---- Part-Read / Granule / Preagg / DV / ColDelta / L0 / KeyStore / Par ---- */
#[inline]
pub(crate) fn sift_pg_w5a_part_granule_dir(
    rel: &HostRel,
    part: &mut sift_pg_col::host::types::CSiftPart,
    out: &mut *const CSiftGranuleDesc,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_pg_base::guard::call_host(|err| {
            let mut a_p2 = core::ptr::null_mut();
            let st = storage::sift_f2s_pg_part_granule_dir(rel.as_ptr().cast(), part, &raw mut a_p2, err);
            *out = a_p2.cast();
            st
        })
    }
}
sift_pg_base::pg_plain_fns! {
    pub(crate) sift_pg_w5a_part_read_granule_into(rel: *mut HostRel, part: *mut sift_pg_col::host::types::CSiftPart, g: u32, want: *const bool, gd: &CSiftGranuleDesc, rec: *mut c_char) -> Result<(), sift_host::SiftError> => sift_pg_base::guard::call_host(|err| unsafe { storage::sift_f2s_pg_part_read_granule_into(rel, part, want, gd, rec, u64::from(g), err) });
}
/// Checks the declarations of a scope index and starts its journals, empty ones for a concurrent build.
pub(crate) fn start_scope_build(heap: &HostRel, index: &HostRel, concurrent: bool) -> Result<(), SiftError> {
    // SAFETY: both relations are open.
    call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_resolve(heap.as_ptr(), index.as_ptr(), u64::from(concurrent), err)
    })
}
pub(crate) fn validate_journals() -> Result<(), SiftError> {
    // SAFETY: the function takes nothing.
    call_host(|err| unsafe { storage::sift_f2s_pg_scope_journals_validate(err) })
}
/// Creates the key stores that the scopes of an index need on its table.
pub(crate) fn ensure_key_stores(heap: &HostRel, index: &HostRel) -> Result<(), SiftError> {
    // SAFETY: both relations are open.
    call_host(|err| unsafe { storage::sift_f2s_pg_scope_keystores(heap.as_ptr(), index.as_ptr(), err) })
}
/// Writes the rows that a table still holds in memory, or with `fold` its changed columns, into its parts.
pub(crate) fn settle_table(heap: &HostRel, fold: bool) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    call_host(|err| unsafe { storage::sift_f2s_pg_tbl_f2_fold_col_deltas(heap.as_ptr(), u64::from(fold), err) })
}
/// Whether a list with commas parses, and its names, null for none.
pub(crate) fn split_names(names: &CStr) -> Result<(bool, *mut PgList), SiftError> {
    let (mut list, mut parsed) = (ptr::null_mut(), 0);
    // SAFETY: the string is copied.
    call_host(|err| unsafe {
        storage::sift_f2s_pg_split_identifier_string(names.as_ptr(), &raw mut list, &raw mut parsed, err)
    })?;
    Ok((parsed != 0, list))
}
/// The `SIFT_SCOPE_*` state in which a snapshot finds the relation.
pub(crate) fn base_readiness(base: &HostRel, snap: &HostSnap) -> Result<i32, SiftError> {
    let mut state = 0;
    // SAFETY: the relation is open and the snapshot is live.
    call_host(|err| unsafe {
        storage::sift_f2s_pg_stage_has_pending(base.as_ptr(), snap.as_ptr(), &raw mut state, err)
    })?;
    Ok(state as i32)
}
/// Asks for a refresh of the scopes of a relation; whether the request was taken.
pub(crate) fn request_scope_refresh(rel: &HostRel, urgent: bool) -> Result<bool, SiftError> {
    let tier = if urgent { 1 } else { 2 };
    guard(|| crate::host::sift_f2_maint_request_tier(rel, SIFT_MK_SCOPE_REFRESH, tier, 0, None)).map_err(Into::into)
}
/// As [`request_scope_refresh`], in the tier that the kind of work has.
pub(crate) fn request_due_refresh(rel: &HostRel) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    guard(|| unsafe { crate::host::sift_f2_maint_request(rel.as_ptr(), SIFT_MK_SCOPE_REFRESH, 0, ptr::null()) })?;
    Ok(())
}
/// Asks for a refresh because too many pairs changed since the last one.
pub(crate) fn request_refresh_for_edits(rel: &HostRel, urgent: bool) -> Result<(), SiftError> {
    // SAFETY: the relation is open.
    unsafe {
        if !sift_pg_w5b_rel_is_scope_am(rel.as_ptr()) {
            return if urgent { request_scope_refresh(rel, true).map(drop) } else { request_due_refresh(rel) };
        }
        if urgent || guard(|| sift_derived_wants_restart(rel.as_ptr()))? {
            call_host(|err| storage::sift_f2s_pg_derived_request_delayed(rel.as_ptr(), err))?;
        }
    }
    Ok(())
}
