use super::storage;
use crate::scope::store::abi::{CDerivedLedger, CDerivedLinkHeader, CDerivedRecord};
use crate::scope::store::cfg::structs::{CF2Store, CScopeKeyDecl, CScopeMapMeasures};
use crate::scope::store::pg::host_try_copy;
use crate::scope::store::scope_open_rt::CScopeLayoutFull;
use crate::scope::store::slot_abi::CPlanSnapshot;
use crate::scope::store::types::CSourcePage;
use crate::shared::CSiftPartitionEntry;
use core::ffi::{c_char, c_void};
use core::ptr;
use sift_abi::ffi::CSiftGranuleDesc;
use sift_abi::{HostRel, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;
pub(crate) unsafe fn sift_pg_derived_ledger_write_below<L>(
    ix: *mut sift_abi::HostRel,
    nx: *mut L,
    prev: *const L,
    guard: *mut sift_abi::HostBuildGuard,
    cut: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_write_below(
                ix.cast(),
                nx.cast(),
                prev.cast(),
                guard,
                cut,
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_w6a_derived_identity(
    base_rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    summary: *mut sift_abi::HostRel,
    out: *mut CDerivedLinkHeader,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_derived_identity(base_rel, store, summary, out.cast(), err)
    })
}
pub(crate) unsafe fn sift_pg_w6a_derived_scope_root(
    index: *mut HostRel,
    meta: *const SiftColMetaPageData,
    hdr: *mut CDerivedLinkHeader,
    root: *mut CDerivedRecord,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *found_out = crate::f2::preagg::derived_ledger_api::epochs::sift_derived_scope_root(
                index,
                meta.cast(),
                hdr.cast(),
                root.cast(),
            )
        })
    })
}
pub(crate) unsafe fn sift_pg_w6a_derived_note_unusable(
    summary: *mut sift_abi::HostRel,
    base_rel: *mut sift_abi::HostRel,
    store: *mut sift_pg_table::types::CSiftF2Store,
    hdr: *const CDerivedLinkHeader,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let mut base: crate::scope::store::abi::CDerivedBase = core::mem::zeroed();
            base.rel = base_rel.cast();
            base.store = store.cast();
            crate::f2::preagg::derived_maint_api::inspect::sift_derived_note_unusable(
                summary.cast(),
                (&raw const base).cast(),
                hdr.cast(),
                c"sift_scope".as_ptr(),
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_w6a_derived_ledger_read(
    summary: *mut sift_abi::HostRel,
    cm: *const SiftColMetaPageData,
    ledger: *mut CDerivedLedger,
    read_all: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::f2::preagg::derived_ledger_api::epochs::sift_derived_ledger_read(
                summary.cast(),
                cm.cast(),
                ledger.cast(),
                read_all,
            );
        })
    })
}
pub(crate) unsafe fn sift_pg_source_next(
    rel: *mut HostRel,
    e: *const CSiftPartitionEntry,
    c: *mut c_void,
    pg: *mut CSourcePage,
    has_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *has_out = false;
        host_try_copy(err, || {
            *has_out = crate::host::sift_source_next(rel, e.cast(), c.cast(), pg.cast())
        })
    })
}
/* ---- Catalog / Open / Snapshot / Plan / Maint / Granule / Keystore / Par Leaves ---- */
pub(crate) unsafe fn sift_pg_w4_table_open_fact(
    rel: *mut HostRel,
    heap_out: &mut *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        let st = unsafe {
            storage::sift_f2s_pg_table_open_w4_table_open_fact(rel.cast(), &raw mut a_p1, err)
        };
        *heap_out = a_p1.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_table_open_fact_nowait(
    rel: *mut HostRel,
    heap_out: &mut *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        let st = unsafe {
            storage::sift_f2s_pg_f2s_table_open_fact_nowait(rel.cast(), &raw mut a_p1, err)
        };
        *heap_out = a_p1.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w6a_lock_heap_nowait(
    index: *mut HostRel,
    heap_oid_out: &mut u32,
    heap_out: &mut *mut HostRel,
    locked_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        let mut a_u2: u64 = 0;
        let st = unsafe {
            storage::sift_f2s_pg_f2s_lock_heap_nowait(
                index.cast(),
                &raw mut a_p1,
                &raw mut a_u1,
                &raw mut a_u2,
                err,
            )
        };
        *heap_oid_out = a_u1 as u32;
        *heap_out = a_p1.cast();
        *locked_out = a_u2 != 0;
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_index_open_share(
    oid: u32,
    out: &mut *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st = unsafe { storage::sift_f2s_pg_index_open(u64::from(oid), &raw mut a_p0, err) };
        *out = a_p0.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w4_try_index_open(
    oid: u32,
    out: &mut *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st = unsafe {
            storage::sift_f2s_pg_try_index_open_nowait(u64::from(oid), &raw mut a_p0, err)
        };
        *out = a_p0.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w6a_scope_resolve_start(
    heap: *mut HostRel,
    index: *mut HostRel,
    concurrent: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_resolve(heap.cast(), index.cast(), u64::from(concurrent), err)
    })
}
pub(crate) unsafe fn sift_pg_w6a_journals_validate() -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_journals_validate(err)
    })
}
pub(crate) unsafe fn sift_pg_w6b_scope_keystores(
    heap: *mut HostRel,
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_scope_keystores(heap.cast(), rel.cast(), err)
    })
}
pub(crate) unsafe fn sift_pg_w6a_scope_take(
    rel: *mut HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    stamps: *mut c_void,
    why_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_i1: i64 = 0;
        let st = unsafe {
            storage::sift_f2s_pg_scope_take(
                i64::from(ord),
                rel.cast(),
                snap,
                stamps.cast(),
                &raw mut a_i1,
                err,
            )
        };
        *why_out = a_i1 as i32;
        st
    })
}
pub(crate) unsafe fn sift_pg_w5b_scope_changed<K>(
    rel: *mut HostRel,
    ord: i32,
    stamp: *const u8,
    snap: *mut sift_abi::HostSnap,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    changed: *mut K,
    why_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        match unsafe {
            {
                let mut result_i1: i64 = 0;
                crate::check_status(storage::sift_f2s_pg_scope_changed(
                    i64::from(ord),
                    rel.cast(),
                    stamp.cast_mut().cast(),
                    snap,
                    keys.cast_mut().cast(),
                    km,
                    changed.cast(),
                    u64::from(cap),
                    u64::from(nkeys),
                    &raw mut result_i1,
                    err,
                ))
                .map(|()| result_i1)
            }
        } {
            Ok(a) => {
                *why_out = a as i32;
                SiftStatus::Ok
            }
            Err(st) => st,
        }
    })
}
unsafe fn scope_rel_or_hop_index(
    sub: u64,
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    hop: i32,
    rel_out: &mut *mut HostRel,
    a_out: &mut i16,
    b_out: &mut i16,
    btree_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_i1: i64 = 0;
        let mut a_i2: i64 = 0;
        let mut a_p3 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        let st = unsafe {
            match sub {
                13 => storage::sift_f2s_pg_scope_relation_index(
                    heap.cast(),
                    index.cast(),
                    spec.cast_mut().cast(),
                    &raw mut a_i1,
                    &raw mut a_i2,
                    &raw mut a_p3,
                    &raw mut a_u1,
                    err,
                ),
                14 => storage::sift_f2s_pg_scope_hop_index(
                    i64::from(hop),
                    heap.cast(),
                    index.cast(),
                    spec.cast_mut().cast(),
                    &raw mut a_i1,
                    &raw mut a_i2,
                    &raw mut a_p3,
                    &raw mut a_u1,
                    err,
                ),
                _ => unreachable!(),
            }
        };

        *rel_out = a_p3.cast();
        *a_out = a_i1 as i16;
        *b_out = a_i2 as i16;
        *btree_out = a_u1 as u32;

        st
    })
}
pub(crate) unsafe fn sift_pg_w5b_rel_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    rel_out: &mut *mut HostRel,
    m_out: &mut i16,
    k_out: &mut i16,
    btree_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        scope_rel_or_hop_index(
            13,
            heap,
            index,
            spec,
            0,
            rel_out,
            &mut *(m_out),
            k_out,
            btree_out,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_hop_index(
    heap: *mut HostRel,
    index: *mut HostRel,
    spec: *const CScopeKeyDecl,
    hop: i32,
    rel_out: &mut *mut HostRel,
    a_out: &mut i16,
    b_out: &mut i16,
    btree_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        scope_rel_or_hop_index(
            14,
            heap,
            index,
            spec,
            hop,
            rel_out,
            &mut *(a_out),
            b_out,
            btree_out,
        )
    }
}
pub(crate) unsafe fn sift_pg_list_append_int(
    list: *mut *mut sift_abi::PgList,
    val: i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_lappend_int(i64::from(val), list.cast(), err)
    })
}
pub(crate) unsafe fn sift_pg_list_append_ptr(
    list: *mut *mut sift_abi::PgList,
    ptr: *mut u8,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_lappend(list.cast(), ptr.cast(), err)
    })
}
pub(crate) unsafe fn sift_pg_split_ident(
    val: *const c_char,
    out: &mut *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p1 = core::ptr::null_mut();
        let mut a_u1: u64 = 0;
        unsafe {
            let st = storage::sift_f2s_pg_split_identifier_string(
                val.cast_mut().cast(),
                &raw mut a_p1,
                &raw mut a_u1,
                err,
            );
            *out = a_p1.cast();
            *ok_out = a_u1 != 0;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_register_latest_snap(
    out: &mut *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        unsafe {
            let st =
                storage::sift_f2s_pg_is_in_parallel_mode_register_latest_snap(&raw mut a_p0, err);
            *out = a_p0;
            st
        }
    })
}
pub(crate) unsafe fn sift_pg_w5a_latest_snap(
    out: &mut *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st = unsafe { storage::sift_f2s_pg_get_latest_snapshot(&raw mut a_p0, err) };
        *out = a_p0;
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_latest_snapshot(
    out: &mut *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st = unsafe {
            storage::sift_f2s_pg_register_snapshot_w6b_latest_snapshot(&raw mut a_p0, err)
        };
        *out = a_p0;
        st
    })
}
pub(crate) unsafe fn sift_pg_w6b_tx_snapshot(
    out: &mut *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st =
            unsafe { storage::sift_f2s_pg_register_snapshot_w6b_tx_snapshot(&raw mut a_p0, err) };
        *out = a_p0.cast();
        st
    })
}
pub(crate) unsafe fn sift_pg_w5b_maint_snap(
    reg: bool,
    out: &mut *mut sift_abi::HostSnap,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p0 = core::ptr::null_mut();
        let st =
            unsafe { storage::sift_f2s_pg_vacuum_maint_snap(u64::from(reg), &raw mut a_p0, err) };
        *out = a_p0;
        st
    })
}
/* ---- Plan / Store / Readiness / Maint / Granule / DV / L0 / KeyStore / Par ---- */
pub(crate) unsafe fn sift_pg_plan_cache_get<T>(
    rel: *mut HostRel,
    out: &mut *const T,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null();
        let cur_p0 = sift_pg_base::pg::mcxt::mcxt_current();
        let mcxt = cur_p0;
        host_try_copy(err, || {
            *out = crate::host::sift_plan_cache_get(rel, mcxt).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_plan_cache_get_plan(
    rel: *mut HostRel,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        *out = ptr::null();
        host_try_copy(err, || {
            *out = crate::host::sift_plan_cache_get_plan(rel).cast()
        })
    })
}
pub(crate) unsafe fn sift_pg_w5b_plan_get(
    rel: *mut HostRel,
    cx: *mut sift_abi::HostMemCtx,
    hydrated: bool,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            *out = if hydrated {
                crate::host::sift_plan_hydrated_get(rel, cx).cast()
            } else {
                crate::host::sift_plan_cache_get(rel, cx).cast()
            };
        })
    })
}
pub(crate) unsafe fn sift_pg_plan_ensure_inputs<T>(
    base: *mut sift_abi::HostRel,
    plan_io: *mut *const T,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mcxt = crate::scope::store::pg::pg_cur_mcxt();
        unsafe {
            host_try_copy(err, || {
                crate::host::sift_plan_ensure_inputs(base.cast(), plan_io.cast(), mcxt, 0);
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_w6a_plan_ensure_hydrated(
    rel: *mut HostRel,
    plan_io: *mut *const CPlanSnapshot,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mcxt = crate::scope::store::pg::pg_cur_mcxt();
        unsafe {
            host_try_copy(err, || {
                crate::host::sift_plan_ensure_hydrated(rel, plan_io.cast(), mcxt);
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_w6a_plan_has_l0(
    base: *mut sift_abi::HostRel,
    plan_io: *mut *const CPlanSnapshot,
    has_l0_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mcxt = unsafe { sift_pg_base::pg::mcxt::mcxt_current() };
        unsafe {
            host_try_copy(err, || {
                *has_l0_out = crate::host::sift_plan_has_l0(base.cast(), plan_io.cast(), mcxt)
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_w4_plan_map_put(
    plan: *const sift_abi::handles::Plan,
    ord: i32,
    meta_gen: u64,
    hash: u32,
    maps: *const CScopeMapMeasures,
    lay: *const CScopeLayoutFull,
    has_bb: bool,
    bb: *const crate::f2::cube::abi::SiftScopeBaseBinsC,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            crate::host::sift_plan_scope_map_put(crate::host::SiftPlanScopeMapPutArgs {
                snap: plan.cast(),
                ord,
                meta_gen,
                schema_hash: hash,
                maps: maps.cast(),
                dims: lay.cast(),
                has_base_bins: has_bb,
                base_bins: bb.cast(),
            });
        })
    })
}
pub(crate) unsafe fn sift_pg_f2_store_open(
    rel: *mut HostRel,
    out: &mut *mut sift_pg_table::types::CSiftF2Store,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        *out = ptr::null_mut();
        host_try_copy(err, || *out = crate::host::sift_f2_store_open(rel))
    })
}
pub(crate) unsafe fn sift_pg_leaf_store_kind(
    rel: *mut HostRel,
    leaf: i32,
    kind_out: *mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        let mut st_ptr = ptr::null_mut();
        let st = crate::status_of(err, sift_pg_f2_store_open(rel, &mut st_ptr));
        if st == SiftStatus::Ok {
            {
                let cols = (*(*(st_ptr.cast::<CF2Store>())).schema).cols;
                *kind_out = i32::from((*cols.add(leaf as usize)).store);
            }
        }
        st
    })
}
pub(crate) unsafe fn sift_pg_base_readiness_eval(
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    st_out: &mut i32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_i0: i64 = 0;
        let st = unsafe { storage::sift_f2s_pg_stage_has_pending(base, snap, &raw mut a_i0, err) };
        *st_out = a_i0 as i32;
        st
    })
}
pub(crate) unsafe fn sift_pg_maint_request_scope(
    rel: *mut HostRel,
    urgent: bool,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        unsafe {
            *ok_out = false;
            host_try_copy(err, || {
                *ok_out = crate::host::sift_f2_maint_request_tier(
                    rel,
                    4, // SIFT_MK_SCOPE_REFRESH
                    if urgent { 1 } else { 2 },
                    0,
                    ptr::null(),
                );
            })
        }
    })
}
pub(crate) unsafe fn sift_pg_w6b_maint_request_refresh(
    rel: *mut HostRel,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        host_try_copy(err, || {
            let _ = crate::host::sift_f2_maint_request(rel, 4, 0, ptr::null());
        })
    })
}
pub(crate) unsafe fn sift_pg_w5b_refresh_for_edits(
    rel: *mut HostRel,
    p1_tier: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        if crate::scope::store::pg::phase_stats::sift_pg_w5b_rel_is_scope_am(rel) {
            let mut wants = p1_tier;
            if !wants {
                crate::try_status!(host_try_copy(err, || {
                    wants = crate::f2::preagg::derived_maint_api::maint_step::sift_derived_wants_restart(rel);
                }));
            }
            if wants {
                return storage::sift_f2s_pg_derived_request_delayed(rel.cast(), err);
            }
            return SiftStatus::Ok;
        }
        if p1_tier {
            let mut ok = false;
            crate::status_of(err, sift_pg_maint_request_scope(rel, true, &mut ok))
        } else {
            crate::status_of(err, sift_pg_w6b_maint_request_refresh(rel))
        }
    })
}
pub(crate) unsafe fn sift_pg_w6b_tbl_flush_and_fold(
    heap: *mut HostRel,
    fold: bool,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_tbl_f2_fold_col_deltas(heap.cast(), u64::from(fold), err)
    })
}
/* ---- Part-Read / Granule / Preagg / DV / ColDelta / L0 / KeyStore / Par ---- */
pub(crate) unsafe fn sift_pg_w5a_part_granule_dir(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    out: *mut *const CSiftGranuleDesc,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let mut a_p2 = core::ptr::null_mut();
        let st =
            unsafe { storage::sift_f2s_pg_part_granule_dir(rel.cast(), part, &raw mut a_p2, err) };
        unsafe { *out = a_p2.cast() };
        st
    })
}
pub(crate) unsafe fn sift_pg_w5a_part_read_granule_into(
    rel: *mut HostRel,
    part: *mut sift_pg_col::host::types::CSiftPart,
    g: u32,
    want: *const bool,
    gd: &CSiftGranuleDesc,
    rec: *mut c_char,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| unsafe {
        storage::sift_f2s_pg_part_read_granule_into(rel, part, want, gd, rec, u64::from(g), err)
    })
}
