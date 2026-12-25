//! Thin Rust leaf wrappers backed by `sift_f2s_pg_op_b` and direct `sift-ffi`
//! calls inside `host_try_copy` (`SIFT_HOST_TRY`).

#![allow(unused_imports)]
use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::ffi::{CSiftExtent, CSiftGranuleDesc, CSiftManifestScopeRef, CSiftSecDirEntry};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_manifest::wire::SiftColMetaPageData;

use crate::f2d_storage_ffi::abi_structs::{CSiftPartDesc, CSiftPartTailView, CSiftPartitionEntry};

use super::super::cfg_structs::{
    CF2Store, CGranuleView, CPartDict, CPreaggPartPrefix, CRowBuf, CScopeMapMeasures, CScopeSpec,
};
use super::super::map_cells::{CSiftGranuleDict, CSiftStrCell};
use super::super::scope_open_rt::CScopeLayoutFull;
use super::super::scope_structs::{CScopeDv, CScopeDvGran, CScopeParts};
use super::super::store_structs::{CManifestRead, CSiftPartMove, CSourcePage};
use super::super::w5a_structs::{CChainStamp, CPlanSnapshot, CTimeStride};
use super::super::w6_structs::{CDerivedLedger, CDerivedLinkHeader, CDerivedRecord, CExtVec};
use super::{F2ScopeArgs, host_try_copy, pg_b, sift_col_meta_read};

#[allow(unused_imports)]
use super::leaves_b::*;

pub(crate) unsafe fn sift_pg_derived_ledger_write_below<L>(
    ix: *mut c_void,
    nx: *mut L,
    prev: *const L,
    guard: *mut c_void,
    cut: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::sift_derived_ledger_write_below(
                    ix,
                    nx.cast(),
                    prev.cast(),
                    guard,
                    cut,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6a_derived_identity(
    base_rel: *mut c_void,
    store: *mut c_void,
    summary: *mut c_void,
    out: *mut CDerivedLinkHeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = base_rel;
    a.p[1] = store;
    a.p[2] = summary;
    a.p[3] = out.cast();
    unsafe { pg_b(31, &mut a, err) }
}

pub(crate) unsafe fn sift_pg_w6a_derived_scope_root(
    index: *mut c_void,
    meta: *const SiftColMetaPageData,
    hdr: *mut CDerivedLinkHeader,
    root: *mut CDerivedRecord,
    found_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *found_out =
                    crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::sift_derived_scope_root(
                        index,
                        meta.cast(),
                        hdr.cast(),
                        root.cast(),
                    );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6a_derived_note_unusable(
    summary: *mut c_void,
    base_rel: *mut c_void,
    store: *mut c_void,
    hdr: *const CDerivedLinkHeader,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let mut base: super::super::w6_structs::CDerivedBase = core::mem::zeroed();
                base.rel = base_rel;
                base.store = store;
                crate::f2c_preagg_derived_ffi::derived_maint_api::inspect::sift_derived_note_unusable(
                    summary,
                    (&raw const base).cast(),
                    hdr.cast(),
                    c"sift_scope".as_ptr(),
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_w6a_derived_ledger_read(
    summary: *mut c_void,
    cm: *const SiftColMetaPageData,
    ledger: *mut CDerivedLedger,
    read_all: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2c_preagg_derived_ffi::derived_ledger_api::epochs::sift_derived_ledger_read(
                    summary,
                    cm.cast(),
                    ledger.cast(),
                    read_all,
                );
            },
            err,
        )
    }
}

pub(crate) unsafe fn sift_pg_source_next(
    rel: *mut c_void,
    e: *const CSiftPartitionEntry,
    c: *mut c_void,
    pg: *mut CSourcePage,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_out = false;
        host_try_copy(
            || {
                *has_out = crate::f2_fsm_manifest_ffi::mf_rt_aux::sift_source_next(
                    rel,
                    e.cast(),
                    c.cast(),
                    pg.cast(),
                );
            },
            err,
        )
    }
}

/* ---- Catalog / Open / Snapshot / Plan / Maint / Granule / Keystore / Par Leaves ---- */

pub(crate) unsafe fn sift_pg_w4_table_open_fact(
    rel: *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    let st = unsafe { pg_b(0, &mut a, err) };
    unsafe { *heap_out = a.p[1] };
    st
}
pub(crate) unsafe fn sift_pg_w6b_table_open_fact_nowait(
    rel: *mut c_void,
    heap_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = rel;
    let st = unsafe { pg_b(0, &mut a, err) };
    unsafe { *heap_out = a.p[1] };
    st
}
pub(crate) unsafe fn sift_pg_w6a_lock_heap_nowait(
    index: *mut c_void,
    heap_oid_out: *mut u32,
    heap_out: *mut *mut c_void,
    locked_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = index;
    let st = unsafe { pg_b(0, &mut a, err) };
    unsafe {
        *heap_oid_out = a.u[1] as u32;
        *heap_out = a.p[1];
        *locked_out = a.u[2] != 0;
    }
    st
}
pub(crate) unsafe fn sift_pg_w6b_index_open_share(
    oid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.u[1] = u64::from(oid);
    let st = unsafe { pg_b(0, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w4_try_index_open(
    oid: u32,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    a.u[1] = u64::from(oid);
    let st = unsafe { pg_b(0, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w6a_scope_resolve_start(
    heap: *mut c_void,
    index: *mut c_void,
    concurrent: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 5;
    a.p[0] = heap;
    a.p[1] = index;
    a.u[1] = u64::from(concurrent);
    unsafe { pg_b(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6a_journals_validate(err: *mut SiftErrBuf) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 6;
    unsafe { pg_b(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6b_scope_keystores(
    heap: *mut c_void,
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 7;
    a.p[0] = heap;
    a.p[1] = rel;
    unsafe { pg_b(2, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_w6a_scope_take(
    rel: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    stamps: *mut c_void,
    why_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 8;
    a.p[0] = rel;
    a.p[1] = snap;
    a.p[2] = stamps;
    a.i[0] = i64::from(ord);
    let st = unsafe { pg_b(2, &mut a, err) };
    unsafe { *why_out = a.i[1] as i32 };
    st
}
pub(crate) unsafe fn sift_pg_w5b_scope_changed<K>(
    rel: *mut c_void,
    ord: i32,
    stamp: *const u8,
    snap: *mut c_void,
    cap: u32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    changed: *mut K,
    why_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    match unsafe {
        super::pg_b_call(
            2,
            10,
            &[
                rel,
                stamp.cast_mut().cast(),
                snap,
                keys.cast_mut().cast(),
                km,
                changed.cast(),
            ],
            &[u64::from(cap), u64::from(nkeys)],
            &[i64::from(ord)],
            err,
        )
    } {
        Ok(a) => {
            unsafe { *why_out = a.i[1] as i32 };
            SiftStatus::Ok
        }
        Err(st) => st,
    }
}
unsafe fn scope_rel_or_hop_index(
    sub: u64,
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CScopeSpec,
    hop: i32,
    rel_out: *mut *mut c_void,
    a_out: *mut i16,
    b_out: *mut i16,
    btree_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = sub;
    a.p[0] = heap;
    a.p[1] = index;
    a.p[2] = spec.cast_mut().cast();
    a.i[0] = i64::from(hop);
    let st = unsafe { pg_b(2, &mut a, err) };
    unsafe {
        *rel_out = a.p[3];
        *a_out = a.i[1] as i16;
        *b_out = a.i[2] as i16;
        *btree_out = a.u[1] as u32;
    }
    st
}
pub(crate) unsafe fn sift_pg_w5b_rel_index(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CScopeSpec,
    rel_out: *mut *mut c_void,
    m_out: *mut i16,
    k_out: *mut i16,
    btree_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        scope_rel_or_hop_index(
            13, heap, index, spec, 0, rel_out, m_out, k_out, btree_out, err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_hop_index(
    heap: *mut c_void,
    index: *mut c_void,
    spec: *const CScopeSpec,
    hop: i32,
    rel_out: *mut *mut c_void,
    a_out: *mut i16,
    b_out: *mut i16,
    btree_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        scope_rel_or_hop_index(
            14, heap, index, spec, hop, rel_out, a_out, b_out, btree_out, err,
        )
    }
}
pub(crate) unsafe fn sift_pg_list_append_int(
    list: *mut *mut c_void,
    val: i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = list.cast();
    a.i[0] = i64::from(val);
    unsafe { pg_b(3, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_list_append_ptr(
    list: *mut *mut c_void,
    ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    a.p[0] = list.cast();
    a.p[1] = ptr;
    unsafe { pg_b(3, &mut a, err) }
}
pub(crate) unsafe fn sift_pg_split_ident(
    val: *const c_char,
    out: *mut *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    a.p[0] = val.cast_mut().cast();
    unsafe {
        *out = ptr::null_mut();
        *ok_out = false;
        let st = pg_b(3, &mut a, err);
        *out = a.p[1];
        *ok_out = a.u[1] != 0;
        st
    }
}
pub(crate) unsafe fn sift_pg_register_latest_snap(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    unsafe {
        *out = ptr::null_mut();
        let st = pg_b(4, &mut a, err);
        *out = a.p[0];
        st
    }
}
pub(crate) unsafe fn sift_pg_w5a_latest_snap(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 1;
    let st = unsafe { pg_b(4, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w6b_latest_snapshot(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    let st = unsafe { pg_b(4, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w6b_tx_snapshot(
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 3;
    let st = unsafe { pg_b(4, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}
pub(crate) unsafe fn sift_pg_w5b_maint_snap(
    reg: bool,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 4;
    a.u[1] = u64::from(reg);
    let st = unsafe { pg_b(4, &mut a, err) };
    unsafe { *out = a.p[0] };
    st
}

/* ---- Plan / Store / Readiness / Maint / Granule / DV / L0 / KeyStore / Par ---- */

pub(crate) unsafe fn sift_pg_plan_cache_get<T>(
    rel: *mut c_void,
    out: *mut *const T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null();
        let cx = super::pg_q_p(1, 18, ptr::null_mut());
        let _ = cx;
        let mut cur = F2ScopeArgs::default();
        cur.u[0] = 18;
        super::pg_q(1, &mut cur);
        let mcxt = cur.p[0];
        host_try_copy(
            || {
                *out = crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(rel, mcxt.cast())
                    .cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_plan_cache_get_plan(
    rel: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null();
        host_try_copy(
            || {
                *out = crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get_plan(rel).cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_plan_get(
    rel: *mut c_void,
    cx: *mut c_void,
    hydrated: bool,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                *out = if hydrated {
                    crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_hydrated_get(rel, cx.cast())
                        .cast()
                } else {
                    crate::f2d_storage_ffi::f2_cache_ffi::sift_plan_cache_get(rel, cx.cast()).cast()
                };
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_plan_ensure_inputs<T>(
    base: *mut c_void,
    plan_io: *mut *const T,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mcxt = unsafe { super::pg_cur_mcxt() };
    unsafe {
        host_try_copy(
            || {
                crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_inputs(
                    base,
                    plan_io.cast(),
                    mcxt.cast(),
                    0,
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6a_plan_ensure_hydrated(
    rel: *mut c_void,
    plan_io: *mut *const CPlanSnapshot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mcxt = unsafe { super::pg_cur_mcxt() };
    unsafe {
        host_try_copy(
            || {
                crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_ensure_hydrated(
                    rel,
                    plan_io.cast(),
                    mcxt.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6a_plan_has_l0(
    base: *mut c_void,
    plan_io: *mut *const CPlanSnapshot,
    has_l0_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut cur = F2ScopeArgs::default();
    cur.u[0] = 18;
    let mcxt = unsafe {
        super::pg_q(1, &mut cur);
        cur.p[0]
    };
    unsafe {
        host_try_copy(
            || {
                *has_l0_out = crate::f2_fsm_manifest_ffi::mf_rt_tail::sift_plan_has_l0(
                    base,
                    plan_io.cast(),
                    mcxt.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w4_plan_map_put(
    plan: *const c_void,
    ord: i32,
    meta_gen: u64,
    hash: u32,
    maps: *const CScopeMapMeasures,
    lay: *const CScopeLayoutFull,
    has_bb: bool,
    bb: *const crate::f2a_cube_ffi::abi::SiftScopeBaseBinsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                crate::f2d_storage_ffi::f2_cache_ffi::views::sift_plan_scope_map_put(
                    plan.cast(),
                    ord,
                    meta_gen,
                    hash,
                    maps.cast(),
                    lay.cast(),
                    has_bb,
                    bb.cast(),
                );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_f2_store_open(
    rel: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *out = ptr::null_mut();
        host_try_copy(
            || {
                *out = crate::f2_storage::store::sift_f2_store_open(rel).cast();
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_leaf_store_kind(
    rel: *mut c_void,
    leaf: i32,
    kind_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut st_ptr: *mut c_void = ptr::null_mut();
    let st = unsafe { sift_pg_f2_store_open(rel, &mut st_ptr, err) };
    if st == SiftStatus::Ok {
        unsafe {
            let cols = (*(*(st_ptr.cast::<CF2Store>())).schema).cols;
            *kind_out = i32::from((*cols.add(leaf as usize)).store);
        }
    }
    st
}
pub(crate) unsafe fn sift_pg_base_readiness_eval(
    base: *mut c_void,
    snap: *mut c_void,
    st_out: *mut i32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = base;
    a.p[1] = snap;
    let st = unsafe { pg_b(5, &mut a, err) };
    unsafe { *st_out = a.i[0] as i32 };
    st
}
pub(crate) unsafe fn sift_pg_maint_request_scope(
    rel: *mut c_void,
    urgent: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *ok_out = false;
        host_try_copy(
            || {
                *ok_out =
                    crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request_tier(
                        rel,
                        4, // SIFT_MK_SCOPE_REFRESH
                        if urgent { 1 } else { 2 },
                        0,
                        ptr::null(),
                    );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w6b_maint_request_refresh(
    rel: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_copy(
            || {
                let _ =
                    crate::f2d_storage_ffi::compact_core_ffi::vac_req_plan_api::sift_f2_maint_request(
                        rel,
                        4,
                        0,
                        ptr::null(),
                    );
            },
            err,
        )
    }
}
pub(crate) unsafe fn sift_pg_w5b_refresh_for_edits(
    rel: *mut c_void,
    p1_tier: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if unsafe { super::leaves_a::sift_pg_w5b_rel_is_scope_am(rel) } {
        let mut wants = p1_tier;
        if !wants {
            let st = unsafe {
                host_try_copy(
                    || {
                        wants = crate::f2c_preagg_derived_ffi::derived_maint_api::maint_step::sift_derived_wants_restart(rel);
                    },
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return st;
            }
        }
        if wants {
            let mut a = F2ScopeArgs::default();
            a.u[0] = 1;
            a.p[0] = rel;
            return unsafe { pg_b(5, &mut a, err) };
        }
        return SiftStatus::Ok;
    }
    if p1_tier {
        let mut ok = false;
        unsafe { sift_pg_maint_request_scope(rel, true, &mut ok, err) }
    } else {
        unsafe { sift_pg_w6b_maint_request_refresh(rel, err) }
    }
}
pub(crate) unsafe fn sift_pg_w6b_tbl_flush_and_fold(
    heap: *mut c_void,
    fold: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = heap;
    a.u[1] = u64::from(fold);
    unsafe { pg_b(5, &mut a, err) }
}

/* ---- Part-Read / Granule / Preagg / DV / ColDelta / L0 / KeyStore / Par ---- */

pub(crate) unsafe fn sift_pg_w5a_part_granule_dir(
    rel: *mut c_void,
    part: *mut c_void,
    out: *mut *const CSiftGranuleDesc,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.p[0] = rel;
    a.p[1] = part;
    let st = unsafe { pg_b(16, &mut a, err) };
    unsafe { *out = a.p[2].cast() };
    st
}
pub(crate) unsafe fn sift_pg_w5a_part_read_granule_into(
    rel: *mut c_void,
    part: *mut c_void,
    g: u32,
    want: *const bool,
    gd: *const CSiftGranuleDesc,
    rec: *mut c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2ScopeArgs::default();
    a.u[0] = 2;
    a.p[0] = rel;
    a.p[1] = part;
    a.p[2] = want.cast_mut().cast();
    a.p[3] = gd.cast_mut().cast();
    a.p[4] = rec.cast();
    a.u[1] = u64::from(g);
    unsafe { pg_b(16, &mut a, err) }
}
