//! Pure-Rust scope public entrypoint & layout discovery runtime
//! (replaces 100% of `src/col/f2/scope/scope.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::{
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

use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNeedMaskC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::route_api::object::{sift_scope_meta_close, sift_scope_meta_ensure_topk};
use crate::f2_storage::cube_fit::sift_scope_key_cube_mask;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::absorb_rt::sift_pg_f2_store_open;
use super::build_cur_bridge::sift_rs_f2b_base_bins_match;
use super::caches::CSiftScopeSpan;
use super::cfg_api::{sift_f2s_cfg, sift_f2s_cfg_options};
use super::cfg_maps::{
    sift_f2s_bind_maps, sift_f2s_kept, sift_f2s_key_order_leaf, sift_f2s_map_reads,
    sift_f2s_maps_of, sift_f2s_maps_possible, sift_f2s_measure_leaf, sift_f2s_nscopes,
    sift_f2s_plain_leaf, sift_f2s_ring_kind, sift_f2s_supported,
};
use super::cfg_structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, CScopeOptions, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use super::cow_api::sift_f2_scope_open_ref;
use super::cur_twohop::sift_rs_f2b_layout_apply_base_bins;
use super::io_api::sift_scope_plan_synopsis_fill_layout;
use super::lineage_api::sift_f2s_dims_layout;
use super::list_meas_exec::CSiftScopeListMeasures;
use super::ops_api::sift_f2s_list_cube_layout;
use super::over_core::{CSiftMeasMask, SIFT_SCOPE_MEAS_CAP};
use super::pg_leaf::sift_host_pg_mcxt_delete;
use super::scan_storage::CSiftScopeStorage;
use super::storage_api::{sift_f2s_key_map, sift_scope_storage_ref};
use super::store_structs::sift_pg_rel_locator_copy;
use super::structs::{CScopeHandle, CScopeParts};
use super::syn_rt::CScopeLayoutDim;
use super::w6_externs::scope_root_at as sift_scope_root_at;

#[allow(unused_imports)]
#[path = "scope_open_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_SMETA_EM_DAY_MASKS;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_SMETA_ENTITY_MONTH;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_NO_MONTH;
pub(super) use crate::f2::scope::common::SIFT_SDIM_ARR_FLAGS;
pub(super) use crate::f2::scope::common::SIFT_SMETA_DSETS;
pub(super) use crate::f2::scope::common::SIFT_SMETA_MULTI_TOPK;
pub(super) use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;

/// Exact C ABI mirror of `SiftF2ScopeLayout` (13216 bytes).
#[repr(C)]
pub(crate) struct CScopeLayoutFull {
    pub summary_gen: u64,
    pub ring_cols: *mut c_void,
    pub topk: i32,
    pub member_col: i32,
    pub time_col: i32,
    pub has_entity_month: bool,
    pub has_em_day_masks: bool,
    pub has_dsets: bool,
    pub _pad0: u8,
    pub nmeas: i32,
    pub meas_col: [i32; SIFT_SCOPE_MEAS_CAP],
    pub meas_path: [i32; SIFT_SCOPE_MEAS_CAP],
    pub meas_key: [[u8; 64]; SIFT_SCOPE_MEAS_CAP],
    pub _pad1: u32,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub complete_map_meas: CSiftMeasMask,
    pub bin_cut: [[f64; 2]; SIFT_SCOPE_MEAS_CAP],
    pub meas_scale: [i8; SIFT_SCOPE_MEAS_CAP],
    pub ndims: i32,
    pub dims: [CScopeLayoutDim; 8],
    pub nrollups: i32,
    pub rollups: [u8; 16],
    pub nlist_cubes: u16,
    pub list_cubes: [u8; 76],
    pub _pad2: [u8; 2],
}

const _: () = {
    assert!(size_of::<CScopeLayoutFull>() == 13216);
    assert!(offset_of!(CScopeLayoutFull, meas_col) == 36);
    assert!(offset_of!(CScopeLayoutFull, meas_path) == 548);
    assert!(offset_of!(CScopeLayoutFull, meas_key) == 1060);
    assert!(offset_of!(CScopeLayoutFull, float_meas) == 9256);
    assert!(offset_of!(CScopeLayoutFull, bin_cut) == 9304);
    assert!(offset_of!(CScopeLayoutFull, meas_scale) == 11352);
    assert!(offset_of!(CScopeLayoutFull, ndims) == 11480);
    assert!(offset_of!(CScopeLayoutFull, nrollups) == 13116);
    assert!(offset_of!(CScopeLayoutFull, nlist_cubes) == 13136);
};

use super::pack_open::sift_f2_scope_ref as sift_pg_w4_scope_ref;
use super::pg_leaf::sift_pg_bms_add_member as sift_pg_w4_bms_add_member;
use super::store_structs::{
    sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin,
    sift_pg_horizon_vac_end as sift_pg_w4_horizon_end,
    sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get,
};

#[inline]
pub(super) unsafe fn sift_pg_w4_store_attr_leaves(store: *const CF2Store, col: i32) -> i32 {
    unsafe { crate::r3_f2as_ffi::store_schema_ops::sift_f2_store_attr_leaves(store.cast(), col) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_plan_scope_map_get(
    plan: *const c_void,
    ord: i32,
    meta_gen: u64,
    hash_out: *mut u32,
    maps_out: *mut CScopeMapMeasures,
    lay_out: *mut CScopeLayoutFull,
    has_bb_out: *mut bool,
    bb_out: *mut SiftScopeBaseBinsC,
) -> bool {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2d_storage_ffi::f2_cache_ffi::views::sift_plan_scope_map_get(
            plan.cast(),
            ord,
            meta_gen,
            hash_out,
            maps_out.cast(),
            lay_out.cast(),
            has_bb_out,
            bb_out.cast(),
        )
    }
}

#[inline]
pub(super) unsafe fn open_store(rel: *mut c_void) -> *mut CF2Store {
    let mut st: *mut c_void = ptr::null_mut();
    unsafe { pg_rs_call(rel, |eb| sift_pg_f2_store_open(rel, &mut st, eb)) };
    st.cast()
}

#[inline]
pub(crate) unsafe fn schema_matches_store(
    store: *const CF2Store,
    meta: *const SiftScopeMetaC,
) -> bool {
    unsafe {
        !sift_pg_store_is_table(store.cast())
            || (*meta).hdr.schema_hash == u64::from((*(*store).schema).hash)
    }
}

pub(super) unsafe fn layout_dim_reads_leaf(
    store: &CF2Store,
    l: &CScopeLayoutFull,
    leaf: i32,
) -> bool {
    let cols = unsafe { (*store.schema).cols };
    for d in 0..(l.ndims.max(0) as usize) {
        let ld = &l.dims[d];
        let dl = if ld.path > 0 {
            ld.path - 1
        } else {
            unsafe { *store.att_first.add(ld.col as usize) }
        };
        if dl == leaf
            || (ld.kind == SIFT_SDIM_ARR_FLAGS
                && dl >= 0
                && dl < store.ncols
                && i32::from(unsafe { (*cols.add(dl as usize)).parent }) == leaf)
        {
            return true;
        }
    }
    false
}

/// Replaces `sift_f2s_reads_leaf` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe fn sift_f2s_reads_leaf(
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    layout: *const CScopeLayoutFull,
    leaf: i32,
) -> bool {
    let store = unsafe { &*store_ptr };
    let sc = unsafe { &*sc_ptr };
    let d_ptr = unsafe { (*store.schema).cols.add(leaf as usize) };
    let d = unsafe { &*d_ptr };
    if leaf == sc.member_leaf
        || leaf == sc.time_leaf
        || unsafe { sift_f2s_key_order_leaf(store_ptr.cast(), leaf) }
        || (u32::from(d.flags) & (u32::from(SIFT_COLD_DERIVED) | u32::from(SIFT_COLD_SCOPE))) != 0
    {
        return true;
    }
    if unsafe {
        sift_f2s_map_reads(store_ptr.cast(), sc_ptr.cast(), leaf)
            || super::list_meas_rt::sift_f2s_list_reads(store_ptr, sc_ptr, leaf)
    } {
        return true;
    }
    if !layout.is_null() {
        if unsafe { layout_dim_reads_leaf(store, &*layout, leaf) } {
            return true;
        }
    } else if unsafe { super::dims_rt::sift_f2s_dim_reads(store_ptr, sc_ptr, leaf) } {
        return true;
    }
    unsafe {
        sift_f2s_kept(store_ptr.cast(), sc.spec.cast(), leaf)
            && (sift_f2s_measure_leaf(d_ptr.cast())
                || sift_f2s_ring_kind(d_ptr.cast()) != 0
                || (sift_f2s_plain_leaf(d_ptr.cast()) && d.col_type == SIFT_COLT_BOOL))
    }
}

/// Replaces `sift_f2_scope_reads_any` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe fn sift_f2_scope_reads_any(rel: *mut c_void, leaves: *const i16, n: i32) -> bool {
    let store = unsafe { open_store(rel) };
    let nsc = unsafe { sift_f2s_nscopes(store.cast()) };
    let mut plan: *const c_void = ptr::null();
    if nsc > 0 {
        unsafe { pg_rs_call(rel, |eb| sift_pg_w4_plan_cache_get(rel, &mut plan, eb)) };
    }
    for ord in 0..nsc {
        if !unsafe { sift_f2s_supported(rel, store.cast(), ord) } {
            return true;
        }
        let mut sc: CScopeCfgFull = unsafe { core::mem::zeroed() };
        let mut l: CScopeLayoutFull = unsafe { core::mem::zeroed() };
        unsafe { sift_f2s_cfg(rel, store.cast(), ord, (&raw mut sc).cast()) };
        let layout = if !unsafe { sift_pg_w4_scope_ref(plan, ord) }.is_null()
            && unsafe { sift_f2_scope_layout(rel, ord, &mut l) }
        {
            &raw const l
        } else {
            ptr::null()
        };
        for i in 0..n.max(0) as usize {
            if unsafe { sift_f2s_reads_leaf(store, &sc, layout, i32::from(*leaves.add(i))) } {
                return true;
            }
        }
    }
    false
}

/// Replaces `sift_f2s_pair_types` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pair_types(member: u32, key: u32) -> bool {
    unsafe { sift_pg_w4_pair_types(member, key) }
}

/// Replaces `sift_f2_scope_keymap` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe fn sift_f2_scope_keymap(rel: *mut c_void, ord: i32) -> *mut c_void {
    let mut heap: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| sift_pg_w4_table_open_fact(rel, &mut heap, eb));
        let spec = sift_pg_scope_spec_at(rel, ord);
        let km = sift_f2s_key_map(heap, rel, spec.cast(), false);
        if heap != rel {
            sift_pg_w4_table_close_nolock(heap);
        }
        km
    }
}

/// Replaces `sift_f2s_ready` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe extern "C" fn sift_f2s_ready(
    rel: *mut c_void,
    store: *const CF2Store,
    ord: i32,
) -> bool {
    let ok = unsafe { sift_f2s_supported(rel, store.cast(), ord) };
    if !ok || !unsafe { sift_pg_store_is_table(store.cast()) } {
        return ok;
    }
    let mut res = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w4_scope_ready_check(rel, ord, &mut res, eb)
        })
    };
    res
}

/// Replaces `sift_f2s_cfg_rings_of` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe extern "C" fn sift_f2s_cfg_rings_of(
    cfg_ptr: *mut CScopeCfgFull,
    store_ptr: *const CF2Store,
    m_ptr: *const SiftScopeMetaC,
) {
    let cfg = unsafe { &mut *cfg_ptr };
    let store = unsafe { &*store_ptr };
    let m = unsafe { &*m_ptr };
    let mut extra = [0i16; 3];
    cfg.topk = m.hdr.topk as i32;
    cfg.nrings = if cfg.time_leaf >= 0 {
        (m.ntopk_rings as i32).max(1)
    } else {
        0
    };
    if (m.hdr.flags & SIFT_SMETA_MULTI_TOPK) != 0 {
        let raw = m.hdr.reserved[0].to_ne_bytes();
        for q in 0..3 {
            extra[q] = i16::from_ne_bytes([raw[2 + q * 2], raw[3 + q * 2]]);
        }
    }
    let cols = unsafe { (*store.schema).cols };
    for q in 1..(cfg.nrings.max(0) as usize).min(4) {
        let leaf = i32::from(extra[q - 1]);
        cfg.ring_leaf[q - 1] = leaf;
        cfg.ring_unit[q - 1] = if unsafe { (*cols.add(leaf as usize)).col_type } == SIFT_COLT_DATE {
            USECS_PER_DAY
        } else {
            1
        };
    }
}

/// Replaces `sift_f2s_base_bins_match` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe extern "C" fn sift_f2s_base_bins_match(
    base_ptr: *const CScopeCfgFull,
    meta_ptr: *const SiftScopeMetaC,
) -> bool {
    let base = unsafe { &*base_ptr };
    let meta = unsafe { &*meta_ptr };
    let mbb = unsafe { &*(&raw const meta.base_bins).cast::<SiftScopeBaseBinsC>() };
    unsafe {
        sift_rs_f2b_base_bins_match(
            meta.has_base_bins,
            CSiftMeasMask { w: mbb.bin_meas.w },
            mbb.bin_cut.as_ptr(),
            CSiftMeasMask {
                w: base.shape.bin_meas.w,
            },
            base.bin_cut.as_ptr(),
            u32::from(base.shape.nmeas),
        )
    }
}

/// Replaces `sift_f2_nscopes` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_nscopes(rel: *mut c_void) -> i32 {
    unsafe { sift_f2s_nscopes(open_store(rel).cast()) }
}

/// Replaces `sift_f2_scoped` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_scoped(rel: *mut c_void) -> bool {
    unsafe { sift_f2_nscopes(rel) > 0 }
}

#[inline]
pub(super) fn list_meas_end(lm: &CSiftScopeListMeasures) -> u16 {
    let mut end = 0u16;
    for i in 0..usize::from(lm.n).min(lm.entry.len()) {
        let m = &lm.entry[i];
        end = end.max(m.avg_slot + 1).max(m.cnt_slot + 1);
        for e in 0..usize::from(m.nenums).min(m.enums.len()) {
            end = end.max(m.enums[e].slot + 1);
        }
    }
    end
}

/// Replaces `sift_f2s_stored_measures` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe fn sift_f2s_stored_measures(
    sc_ptr: *const CScopeCfgFull,
    meta_ptr: *const SiftScopeMetaC,
) -> u16 {
    let sc = unsafe { &*sc_ptr };
    let meta = unsafe { &*meta_ptr };
    let lm = unsafe { &*(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>() };
    if lm.n != 0 {
        return list_meas_end(lm);
    }
    let mm = unsafe { &*(&raw const meta.map_meas).cast::<CScopeMapMeasures>() };
    if mm.n != 0 {
        return mm.entry[0].slot + mm.n;
    }
    if sc.path_meas.any() {
        let zero_need: SiftScopeNeedMaskC = unsafe { core::mem::zeroed() };
        for k in 0..meta.hdr.nkeys {
            let mut root: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
            let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
            let rptr = unsafe { sift_scope_root_at(meta_ptr, k, &mut root) };
            if !unsafe {
                sift_scope_key_cube_mask(
                    meta_ptr.cast(),
                    rptr.cast(),
                    SIFT_SCOPE_NO_MONTH,
                    zero_need,
                    &mut cube,
                )
            } {
                continue;
            }
            let nmeas = cube.shape.nmeas;
            unsafe { sift_scube_free(&mut cube) };
            return nmeas;
        }
    }
    sc.shape.nmeas
}

/// Replaces `sift_f2s_storage_cfg` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_storage_cfg(
    storage_ptr: *const CSiftScopeStorage,
    store: *const CF2Store,
    ord: i32,
    cfg_ptr: *mut CScopeCfgFull,
) {
    let storage = unsafe { &*storage_ptr };
    if storage.summaries == storage.base {
        unsafe { sift_f2s_cfg(storage.base, store.cast(), ord, cfg_ptr.cast()) };
    } else {
        let mut opts: CScopeOptions = unsafe { core::mem::zeroed() };
        unsafe {
            pg_rs_call(storage.summaries, |eb| {
                sift_pg_w4_scope_am_options(storage.summaries, &mut opts, eb)
            });
            sift_f2s_cfg_options(
                storage.base,
                store.cast(),
                ord,
                (&raw const opts).cast(),
                cfg_ptr.cast(),
                false,
            );
            sift_pg_rel_locator_copy(storage.summaries, &mut (*cfg_ptr).summary);
            (*cfg_ptr).owner = storage.summaries;
        }
    }
}

#[cfg_attr(not(feature = "testing"), allow(dead_code))]
/// Replaces `sift_f2_scope_open` (`src/col/f2/scope/scope.c`).
pub(crate) unsafe fn sift_f2_scope_open(
    rel: *mut c_void,
    ord: i32,
    snap: *mut c_void,
    excl_col: i32,
) -> *mut CScopeHandle {
    let st = CSiftScopeStorage {
        base: rel,
        summaries: rel,
        summary_gen: 0,
        rest: [0; 2],
    };
    let span = CSiftScopeSpan {
        lo: 0,
        hi: 0,
        all: true,
        hi_open: false,
        pad: [0; 6],
    };
    let mut out: *mut CScopeHandle = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w4_scope_open_raw(
                &st,
                ord,
                snap,
                excl_col,
                false,
                ptr::null(),
                0,
                ptr::null_mut(),
                CSiftMeasMask::default(),
                u32::MAX,
                ptr::null(),
                span,
                false,
                false,
                true,
                &mut out,
                eb,
            )
        });
    }
    out
}

/// Replaces `sift_f2_scope_open_storage` (`src/col/f2/scope/scope.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2_scope_open_storage(
    storage_ptr: *const CSiftScopeStorage,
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
    let storage = unsafe { &*storage_ptr };
    let (rel, summary) = (storage.base, storage.summaries);
    let store = unsafe { open_store(rel) };
    let mut readiness = 0i32;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w4_readiness(rel, snap, &mut readiness, eb)
        })
    };
    if readiness != 0 || (summary == rel && !unsafe { sift_f2s_supported(rel, store.cast(), ord) })
    {
        let reason = match readiness {
            0 => c"scope layout is unsupported",
            1 => c"scope index is stale",
            2 => c"serializable transactions require a join",
            3 => c"scope change tracking is not sealed",
            4 => c"scope reads require an MVCC snapshot",
            _ => c"scope index has staged changes",
        };
        unsafe { sift_pg_w4_xs_fallback(reason.as_ptr()) };
        return ptr::null_mut();
    }
    let mut sc: *mut CScopeHandle = ptr::null_mut();
    if summary != rel {
        unsafe {
            pg_rs_call(rel, |eb| {
                let s1 = sift_pg_w4_horizon_begin(rel, eb);
                if s1 != SiftStatus::Ok {
                    return s1;
                }
                let s2 = sift_pg_w4_horizon_begin(summary, eb);
                if s2 != SiftStatus::Ok {
                    sift_pg_w4_horizon_end(rel);
                    return s2;
                }
                let s3 = sift_pg_w4_scope_open_raw(
                    storage_ptr,
                    ord,
                    snap,
                    excl_col,
                    true,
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
                    &mut sc,
                    eb,
                );
                if s3 != SiftStatus::Ok {
                    sift_pg_w4_horizon_end(summary);
                    sift_pg_w4_horizon_end(rel);
                    return s3;
                }
                SiftStatus::Ok
            });
            if sc.is_null() {
                sift_pg_w4_horizon_end(summary);
                sift_pg_w4_horizon_end(rel);
            } else {
                (*sc).summary = summary;
            }
        }
        return sc;
    }
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w4_scope_open_raw(
                storage_ptr,
                ord,
                snap,
                excl_col,
                true,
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
                &mut sc,
                eb,
            )
        });
    }
    sc
}
