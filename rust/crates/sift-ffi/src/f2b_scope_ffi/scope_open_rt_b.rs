//! Pure-Rust scope public entrypoint & layout discovery runtime
//! (replaces 100% of `src/col/f2/scope/scope.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
    sift_pg_w4_close_reader, sift_pg_w4_index_close_nolock, sift_pg_w4_pair_types,
    sift_pg_w4_plan_map_put, sift_pg_w4_readiness, sift_pg_w4_rel_close_nolock,
    sift_pg_w4_scope_am_options, sift_pg_w4_scope_open_raw, sift_pg_w4_scope_ready_check,
    sift_pg_w4_table_close_nolock, sift_pg_w4_table_open_fact, sift_pg_w4_try_index_open,
    sift_pg_w4_xs_fallback,
};
use core::ffi::{c_char, c_void};
use core::mem::{offset_of, size_of};
use core::ptr;

use sift_abi::col::{
    SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLS_INT, SIFT_COLT_BOOL, SIFT_COLT_DATE,
};
use sift_abi::pg::{INVALID_OID, USECS_PER_DAY};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2_storage::cube_fit::sift_scope_key_cube_mask;
use crate::f2a_cube_ffi::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNeedMaskC,
};
use crate::f2a_cube_ffi::cube::sift_scube_free;
use crate::f2a_cube_ffi::route_api::object::{sift_scope_meta_close, sift_scope_meta_ensure_topk};
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::build_cur_bridge_ffi::sift_rs_f2b_base_bins_match;
use super::super::cfg_maps_ffi::{
    sift_f2s_bind_maps, sift_f2s_kept, sift_f2s_key_order_leaf, sift_f2s_map_reads,
    sift_f2s_maps_of, sift_f2s_maps_possible, sift_f2s_measure_leaf, sift_f2s_nscopes,
    sift_f2s_plain_leaf, sift_f2s_ring_kind, sift_f2s_supported,
};
use super::super::cfg_structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, CScopeOptions, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use super::super::cur_twohop_ffi::sift_rs_f2b_layout_apply_base_bins;
use super::super::list_meas_exec_ffi::CSiftScopeListMeasures;
use super::super::over_core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use super::super::pg_leaf::sift_host_pg_mcxt_delete;
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_cfg_api::{sift_f2s_cfg, sift_f2s_cfg_options};
use super::super::scope_cow_api::sift_f2_scope_open_ref;
use super::super::scope_io_api::sift_scope_plan_synopsis_fill_layout;
use super::super::scope_lineage_api::sift_f2s_dims_layout;
use super::super::scope_ops_api::sift_f2s_list_cube_layout;
use super::super::scope_storage_api::{sift_f2s_key_map, sift_scope_storage_ref};
use super::super::scope_structs::{CScopeHandle, CScopeParts};
use super::super::store_structs::sift_pg_rel_locator_copy;
use super::super::syn_rt::CScopeLayoutDim;
use super::super::w6_externs::scope_root_at as sift_scope_root_at;

#[allow(unused_imports)]
use super::*;

/// Replaces `sift_f2_scope_need` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_need(sc: *const CScopeHandle) -> SiftScopeNeedMaskC {
    unsafe { (*(*sc).entity.arg.cast::<CScopeParts>()).need }
}

/// Replaces `sift_f2_scope_close` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_close(sc: *mut CScopeHandle) {
    let (heap, rel) = unsafe { ((*sc).heap, (*sc).rel) };
    let own_heap = heap != rel;
    unsafe {
        pg_rs_call(rel, |eb| sift_pg_w4_close_reader(sc, eb));
        let summary = (*sc).summary;
        if !summary.is_null() {
            sift_pg_w4_horizon_end(summary);
            sift_pg_w4_horizon_end(rel);
            sift_pg_w4_rel_close_nolock(summary);
        }
        let cx = (*sc).cx;
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_host_pg_mcxt_delete(cx.cast(), eb)
        });
        if own_heap {
            sift_pg_w4_table_close_nolock(heap);
        }
    }
}

/// Replaces `sift_f2_scope_rings` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_rings(sc: *mut CScopeHandle) -> bool {
    unsafe { sift_scope_meta_ensure_topk(&raw mut (*sc).meta) }
}

/// Replaces `sift_f2_scope_ring_of` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_ring_of(sc: *const CScopeHandle, col: i32) -> i32 {
    let s = unsafe { &*sc };
    for q in 0..(s.nrings.max(0) as usize).min(4) {
        if s.ring_col[q] == col {
            return q as i32;
        }
    }
    -1
}

/// Replaces `sift_f2_scope_ring_eligible` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_ring_eligible(rel: *mut c_void, col: i32) -> bool {
    let store = unsafe { &*open_store(rel) };
    let leaf = unsafe { *store.att_first.add(col as usize) };
    leaf >= 0
        && unsafe { sift_pg_w4_store_attr_leaves(store, col) } == 1
        && unsafe { sift_f2s_ring_kind((*store.schema).cols.add(leaf as usize).cast()) } != 0
}

/// Replaces `sift_f2_scope_excl_ok` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_excl_ok(rel: *mut c_void, ord: i32, col: i32) -> bool {
    let store = unsafe { &*open_store(rel) };
    let leaf = unsafe { *store.att_first.add(col as usize) };
    if leaf < 0 || unsafe { sift_pg_w4_store_attr_leaves(store, col) } != 1 {
        return false;
    }
    let col_def = unsafe { (*store.schema).cols.add(leaf as usize) };
    let spec = unsafe { sift_pg_scope_spec_at(rel, ord) };
    unsafe {
        sift_f2s_plain_leaf(col_def.cast())
            && (*col_def).store == SIFT_COLS_INT
            && sift_f2s_kept((store as *const CF2Store).cast(), spec.cast(), leaf)
    }
}

/// Replaces `sift_f2_scope_layout_storage` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_layout_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    out_ptr: *mut CScopeLayoutFull,
) -> bool {
    let storage = unsafe { &*storage_ptr };
    let (rel, owner) = (storage.base, storage.summaries);
    let store_ptr = unsafe { open_store(rel) };
    let store = unsafe { &*store_ptr };
    if owner == rel && !unsafe { sift_f2s_supported(rel, store_ptr.cast(), ord) } {
        return false;
    }
    let mut sc: CScopeCfgFull = unsafe { core::mem::zeroed() };
    unsafe { sift_f2s_storage_cfg(storage_ptr, store_ptr, ord, &mut sc) };
    let base_nmeas = sc.shape.nmeas;
    let mut cached_maps: CScopeMapMeasures = unsafe { core::mem::zeroed() };
    let mut dims_layout: CScopeLayoutFull = unsafe { core::mem::zeroed() };
    let mut base_bins: SiftScopeBaseBinsC = unsafe { core::mem::zeroed() };
    let (mut has_base_bins, mut summary_gen, mut topk, mut rings) =
        (false, 0u64, 0i32, ptr::null_mut::<c_void>());
    let mut have_meta = if owner != rel {
        unsafe {
            sift_scope_plan_synopsis_fill_layout(
                rel,
                owner,
                store_ptr.cast(),
                sc.time_leaf,
                (&raw mut dims_layout).cast(),
                &mut has_base_bins,
                (&raw mut base_bins).cast(),
                &mut summary_gen,
                &mut topk,
                &mut rings,
            )
        }
    } else {
        false
    };
    if !have_meta {
        let (mut plan, mut owner_plan) = (ptr::null::<c_void>(), ptr::null::<c_void>());
        unsafe {
            pg_rs_call(rel, |eb| sift_pg_w4_plan_cache_get(rel, &mut plan, eb));
            if owner == rel {
                owner_plan = plan;
            } else {
                pg_rs_call(owner, |eb| {
                    sift_pg_w4_plan_cache_get(owner, &mut owner_plan, eb)
                });
            }
        }
        let sref = unsafe { sift_scope_storage_ref(storage_ptr.cast(), plan, ord) };
        if !sref.is_null() {
            let mut schema_hash = 0u32;
            let meta_gen = unsafe { (*sref).meta_gen };
            if unsafe {
                sift_plan_scope_map_get(
                    owner_plan,
                    ord,
                    meta_gen,
                    &mut schema_hash,
                    &mut cached_maps,
                    &mut dims_layout,
                    &mut has_base_bins,
                    &mut base_bins,
                )
            } {
                have_meta = true;
                if !unsafe { sift_pg_store_is_table(store_ptr.cast()) }
                    || schema_hash == unsafe { (*store.schema).hash }
                {
                    if unsafe { sift_f2s_maps_possible(store_ptr.cast(), (&raw const sc).cast()) } {
                        let _ = unsafe {
                            sift_f2s_bind_maps(
                                (&raw mut sc).cast(),
                                store_ptr.cast(),
                                (&raw const cached_maps).cast(),
                            )
                        };
                    }
                    if owner != rel {
                        summary_gen = meta_gen;
                        topk = sc.topk;
                        rings = dims_layout.ring_cols;
                    }
                } else {
                    dims_layout.has_entity_month = false;
                    dims_layout.has_em_day_masks = false;
                    dims_layout.has_dsets = false;
                    dims_layout.ndims = 0;
                    dims_layout.nrollups = 0;
                    dims_layout.nlist_cubes = 0;
                    has_base_bins = false;
                    base_bins = unsafe { core::mem::zeroed() };
                }
            } else {
                unsafe {
                    pg_rs_call(owner, |eb| {
                        let st = sift_pg_w4_horizon_begin(owner, eb);
                        if st != SiftStatus::Ok {
                            return st;
                        }
                        let st = (|| -> SiftStatus {
                            let s1 = sift_pg_w4_plan_cache_get(rel, &mut plan, eb);
                            if s1 != SiftStatus::Ok {
                                return s1;
                            }
                            owner_plan = plan;
                            if owner != rel {
                                let s2 = sift_pg_w4_plan_cache_get(owner, &mut owner_plan, eb);
                                if s2 != SiftStatus::Ok {
                                    return s2;
                                }
                            }
                            let sref2 = sift_scope_storage_ref(storage_ptr.cast(), plan, ord);
                            if sref2.is_null() {
                                return SiftStatus::Ok;
                            }
                            have_meta = true;
                            let mut meta: SiftScopeMetaC = core::mem::zeroed();
                            sift_f2_scope_open_ref(
                                owner,
                                sref2,
                                (&raw mut meta).cast(),
                                SIFT_SMETA_OPEN_LAZY_TOPK,
                            );
                            if schema_matches_store(store_ptr, &meta) {
                                if sift_f2s_maps_possible(store_ptr.cast(), (&raw const sc).cast())
                                {
                                    ptr::copy_nonoverlapping(
                                        (&raw const meta.map_meas).cast::<u8>(),
                                        (&raw mut cached_maps).cast::<u8>(),
                                        size_of::<CScopeMapMeasures>(),
                                    );
                                    let _ = sift_f2s_bind_maps(
                                        (&raw mut sc).cast(),
                                        store_ptr.cast(),
                                        (&raw const cached_maps).cast(),
                                    );
                                }
                                sift_f2s_dims_layout(
                                    store_ptr.cast(),
                                    (&raw const meta).cast(),
                                    (&raw mut dims_layout).cast(),
                                );
                                dims_layout.has_entity_month =
                                    (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0
                                        && meta.entity_month.len > 0;
                                dims_layout.has_em_day_masks = dims_layout.has_entity_month
                                    && (meta.hdr.flags & SIFT_SMETA_EM_DAY_MASKS) != 0;
                                dims_layout.has_dsets = (meta.hdr.flags & SIFT_SMETA_DSETS) != 0;
                                sift_f2s_list_cube_layout(
                                    (&raw const meta).cast(),
                                    (&raw mut dims_layout).cast(),
                                );
                                has_base_bins = meta.has_base_bins;
                                ptr::copy_nonoverlapping(
                                    meta.base_bins.as_ptr().cast::<u8>(),
                                    (&raw mut base_bins).cast::<u8>(),
                                    size_of::<SiftScopeBaseBinsC>(),
                                );
                                if owner != rel {
                                    sift_f2s_cfg_rings_of(&mut sc, store_ptr, &meta);
                                    summary_gen = (*sref2).meta_gen;
                                    topk = sc.topk;
                                    let cols = (*store.schema).cols;
                                    let mut add_ring = |leaf: i32| -> SiftStatus {
                                        sift_pg_w4_bms_add_member(
                                            rings,
                                            i32::from((*cols.add(leaf as usize)).attno),
                                            &mut rings,
                                            eb,
                                        )
                                    };
                                    if sc.nrings > 0 {
                                        let sr = add_ring(sc.time_leaf);
                                        if sr != SiftStatus::Ok {
                                            sift_scope_meta_close(&mut meta);
                                            return sr;
                                        }
                                    }
                                    for q in 1..(sc.nrings.max(0) as usize) {
                                        let sr = add_ring(sc.ring_leaf[q - 1]);
                                        if sr != SiftStatus::Ok {
                                            sift_scope_meta_close(&mut meta);
                                            return sr;
                                        }
                                    }
                                    dims_layout.ring_cols = rings;
                                }
                            }
                            let sp = sift_pg_w4_plan_map_put(
                                owner_plan,
                                ord,
                                (*sref2).meta_gen,
                                meta.hdr.schema_hash as u32,
                                (&raw const meta.map_meas).cast(),
                                &dims_layout,
                                has_base_bins,
                                &base_bins,
                                eb,
                            );
                            sift_scope_meta_close(&mut meta);
                            sp
                        })();
                        sift_pg_w4_horizon_end(owner);
                        st
                    });
                }
            }
        }
    }
    if owner != rel && !have_meta {
        return false;
    }
    if have_meta {
        unsafe {
            sift_rs_f2b_layout_apply_base_bins(
                u32::from(base_nmeas),
                has_base_bins,
                base_bins.bin_meas,
                base_bins.bin_cut.as_ptr(),
                &mut sc.shape.bin_meas,
                sc.bin_cut.as_mut_ptr(),
            );
        }
    }
    let cols = unsafe { (*store.schema).cols };
    unsafe { ptr::write_bytes(out_ptr, 0, 1) };
    let out = unsafe { &mut *out_ptr };
    out.summary_gen = summary_gen;
    out.ring_cols = rings;
    out.topk = topk;
    out.member_col = i32::from(unsafe { (*cols.add(sc.member_leaf as usize)).attno });
    out.time_col = if sc.time_leaf >= 0 {
        i32::from(unsafe { (*cols.add(sc.time_leaf as usize)).attno })
    } else {
        0
    };
    out.has_entity_month = dims_layout.has_entity_month;
    out.has_em_day_masks = dims_layout.has_em_day_masks;
    out.has_dsets = dims_layout.has_dsets;
    out.nmeas = i32::from(sc.shape.nmeas);
    out.float_meas = CSiftMeasMask {
        w: sc.shape.float_meas.w,
    };
    out.ndims = dims_layout.ndims;
    out.nrollups = dims_layout.nrollups;
    out.nlist_cubes = dims_layout.nlist_cubes;
    out.dims = dims_layout.dims;
    out.rollups = dims_layout.rollups;
    out.list_cubes = dims_layout.list_cubes;
    let bin_mask = CSiftMeasMask {
        w: sc.shape.bin_meas.w,
    };
    for m in 0..usize::from(sc.shape.nmeas).min(SIFT_SCOPE_MEAS_CAP) {
        let lf = sc.meas_leaf[m];
        let cd = unsafe { &*cols.add(lf as usize) };
        out.meas_col[m] = i32::from(cd.attno);
        out.meas_path[m] = if sc.path_meas.test(m as u32) {
            lf + 1
        } else {
            0
        };
        out.meas_scale[m] = cd.scale;
        if bin_mask.test(m as u32) {
            out.bin_meas.set(m as u32);
            out.bin_cut[m] = sc.bin_cut[m];
        }
    }
    if !sc.map_meas.is_null() {
        let mm = unsafe { &*sc.map_meas };
        for i in 0..usize::from(mm.n).min(SIFT_SCOPE_MEAS_CAP) {
            let m = &mm.entry[i];
            let sl = usize::from(m.slot);
            if m.key[0] == 0 {
                out.meas_col[sl] = 0;
                continue;
            }
            out.meas_path[sl] = i32::from(m.val_leaf) + 1;
            out.meas_key[sl] = m.key;
            if m.has_bins != 0 {
                out.bin_meas.set(u32::from(m.slot));
                out.bin_cut[sl] = m.bin_cut;
            }
            if m.complete != 0 {
                out.complete_map_meas.set(u32::from(m.slot));
            }
        }
    }
    true
}

/// Replaces `sift_f2_scope_layout` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_layout(
    rel: *mut c_void,
    ord: i32,
    out: *mut CScopeLayoutFull,
) -> bool {
    let st = CSiftScopeStorage {
        base: rel,
        summaries: rel,
        summary_gen: 0,
        rest: [0; 2],
    };
    unsafe { sift_f2_scope_layout_storage(&st, ord, out) }
}

/// Replaces `sift_f2_scope_plan_keymap` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scope_plan_keymap(
    rel: *mut c_void,
    summary_oid: u32,
    ord: i32,
) -> *mut c_void {
    let mut summary = rel;
    if summary_oid != INVALID_OID {
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w4_try_index_open(summary_oid, &mut summary, eb)
            })
        };
    }
    if summary.is_null() {
        return ptr::null_mut();
    }
    let km = unsafe { sift_f2_scope_keymap(summary, ord) };
    if summary != rel {
        unsafe { sift_pg_w4_index_close_nolock(summary) };
    }
    km
}

/// Replaces `sift_f2_scope_open_plan` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scope_open_plan(
    rel: *mut c_void,
    summary_oid: u32,
    summary_gen: u64,
    ord: i32,
    snap: *mut c_void,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    measures: CSiftMeasMask,
    dim_mask: u32,
    maps: *const c_void,
    span: CSiftScopeSpan,
    distinct: bool,
    complete_maps: bool,
    dim_bins: bool,
) -> *mut CScopeHandle {
    let mut summary = rel;
    if summary_oid != INVALID_OID {
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w4_try_index_open(summary_oid, &mut summary, eb)
            })
        };
    }
    if summary.is_null() {
        unsafe { sift_pg_w4_xs_fallback(c"summary index is missing".as_ptr()) };
        return ptr::null_mut();
    }
    let st = CSiftScopeStorage {
        base: rel,
        summaries: summary,
        summary_gen,
        rest: [0; 2],
    };
    let sc = unsafe {
        sift_f2_scope_open_storage(
            &st,
            ord,
            snap,
            excl_col,
            keys,
            nkeys,
            km,
            measures,
            dim_mask,
            maps,
            span,
            distinct,
            complete_maps,
            dim_bins,
        )
    };
    if summary != rel && sc.is_null() {
        unsafe { sift_pg_w4_index_close_nolock(summary) };
    }
    sc
}
