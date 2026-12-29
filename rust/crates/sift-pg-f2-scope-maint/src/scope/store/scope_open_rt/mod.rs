#![allow(private_interfaces)]
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::CSiftScopeSpan;
use super::scan_storage::CSiftScopeStorage;
use super::storage_api::sift_f2s_key_map;
use super::structs::CScopeHandle;
use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNeedMaskC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::host::sift_scope_key_cube_mask;
use crate::scope::store::build_cur::sift_rs_f2b_base_bins_match;
use crate::scope::store::cfg::api::{sift_f2s_cfg, sift_f2s_cfg_options};
use crate::scope::store::cfg::maps::{
    sift_f2s_kept, sift_f2s_key_order_leaf, sift_f2s_map_reads, sift_f2s_measure_leaf,
    sift_f2s_nscopes, sift_f2s_plain_leaf, sift_f2s_ring_kind, sift_f2s_supported,
};
use crate::scope::store::cfg::structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, CScopeOptions, sift_pg_scope_spec_at,
    sift_pg_store_is_table,
};
use crate::scope::store::list::meas_exec::CSiftScopeListMeasures;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::pg::{
    sift_pg_w4_pair_types, sift_pg_w4_readiness, sift_pg_w4_scope_am_options,
    sift_pg_w4_scope_open_raw, sift_pg_w4_scope_ready_check, sift_pg_w4_table_close_nolock,
    sift_pg_w4_table_open_fact, sift_pg_w4_xs_fallback,
};
use crate::scope::store::rt::scope_root_at as sift_scope_root_at;
use crate::scope::store::types::sift_pg_rel_locator_copy;
use core::mem::{offset_of, size_of};
use core::ptr;
use sift_abi::col::{SIFT_COLD_DERIVED, SIFT_COLD_SCOPE, SIFT_COLT_BOOL, SIFT_COLT_DATE};
use sift_abi::pg::USECS_PER_DAY;
use sift_abi::{HostRel, SiftStatus};
use sift_pg_base::pg::frame::pg_rs_call;
pub mod scope_handle;
pub use self::scope_handle::*;
pub(super) use crate::f2::consts::{SIFT_SMETA_EM_DAY_MASKS, SIFT_SMETA_ENTITY_MONTH};
pub(super) use crate::f2::scope::common::{
    SIFT_SCOPE_NO_MONTH, SIFT_SDIM_ARR_FLAGS, SIFT_SMETA_DSETS, SIFT_SMETA_MULTI_TOPK,
    SIFT_SMETA_OPEN_LAZY_TOPK,
};
pub(crate) use sift_pg_f2_storage::host::CScopeLayoutFull;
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
use crate::scope::store::types::sift_pg_horizon_vac_begin as sift_pg_w4_horizon_begin;
use crate::scope::store::types::sift_pg_horizon_vac_end as sift_pg_w4_horizon_end;
use crate::scope::store::types::sift_pg_plan_cache_get as sift_pg_w4_plan_cache_get;
#[inline]
pub(super) unsafe fn sift_pg_w4_store_attr_leaves(store: *const CF2Store, col: i32) -> i32 {
    unsafe { crate::host::sift_f2_store_attr_leaves(store.cast(), col) }
}
#[inline]
unsafe fn sift_plan_scope_map_get(
    plan: *const sift_abi::handles::SiftPlanSnapshot,
    ord: i32,
    meta_gen: u64,
    hash_out: *mut u32,
    maps_out: *mut CScopeMapMeasures,
    lay_out: *mut CScopeLayoutFull,
    has_bb_out: *mut bool,
    bb_out: *mut SiftScopeBaseBinsC,
) -> bool {
    unsafe {
        crate::host::sift_plan_scope_map_get(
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
pub(super) unsafe fn open_store(rel: *mut HostRel) -> *mut CF2Store {
    let mut st = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::status_of(eb, sift_pg_f2_store_open(rel, &mut st))
        })
    };
    st.cast()
}
#[inline]
pub(crate) unsafe fn schema_matches_store(store: *const CF2Store, meta: &SiftScopeMetaC) -> bool {
    unsafe {
        !sift_pg_store_is_table(store.cast())
            || meta.hdr.schema_hash == u64::from((*(*store).schema).hash)
    }
}
pub(super) fn layout_dim_reads_leaf(store: &CF2Store, l: &CScopeLayoutFull, leaf: i32) -> bool {
    unsafe {
        let cols = (*store.schema).cols;
        for d in 0..(l.ndims.max(0) as usize) {
            let ld = &l.dims[d];
            let dl = if ld.path > 0 {
                ld.path - 1
            } else {
                *store.att_first.add(ld.col as usize)
            };
            if dl == leaf
                || (ld.kind == SIFT_SDIM_ARR_FLAGS
                    && dl >= 0
                    && dl < store.ncols
                    && i32::from((*cols.add(dl as usize)).parent) == leaf)
            {
                return true;
            }
        }
        false
    }
}
pub(crate) unsafe fn sift_f2s_reads_leaf(
    store_ptr: *const CF2Store,
    sc_ptr: *const CScopeCfgFull,
    layout: *const CScopeLayoutFull,
    leaf: i32,
) -> bool {
    let (store, sc) = unsafe { (&*store_ptr, &*sc_ptr) };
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
            || crate::scope::store::list::meas_rt::sift_f2s_list_reads(store_ptr, sc_ptr, leaf)
    } {
        return true;
    }
    if !layout.is_null() {
        if unsafe { layout_dim_reads_leaf(store, &*layout, leaf) } {
            return true;
        }
    } else if unsafe { crate::scope::store::dims::rt::sift_f2s_dim_reads(store_ptr, sc_ptr, leaf) }
    {
        return true;
    }
    unsafe {
        sift_f2s_kept(store_ptr.cast(), sc.spec.cast(), leaf)
            && (sift_f2s_measure_leaf(d_ptr.cast())
                || sift_f2s_ring_kind(d_ptr.cast()) != 0
                || (sift_f2s_plain_leaf(d_ptr.cast()) && d.r#type == SIFT_COLT_BOOL))
    }
}
pub unsafe fn sift_f2_scope_reads_any(rel: *mut HostRel, leaves: *const i16, n: i32) -> bool {
    unsafe {
        let store = open_store(rel);
        let nsc = sift_f2s_nscopes(store.cast());
        let mut plan = ptr::null();
        if nsc > 0 {
            pg_rs_call(rel, |eb| {
                crate::status_of(eb, sift_pg_w4_plan_cache_get(rel, &mut plan))
            });
        }
        for ord in 0..nsc {
            if !sift_f2s_supported(rel.cast(), store.cast(), ord) {
                return true;
            }
            let mut sc = CScopeCfgFull::default();
            let mut l: CScopeLayoutFull = core::mem::zeroed();
            sift_f2s_cfg(rel, store.cast(), ord, (&raw mut sc).cast());
            let layout = if !sift_pg_w4_scope_ref(plan, ord).is_null()
                && sift_f2_scope_layout(rel, ord, &mut l)
            {
                &raw const l
            } else {
                ptr::null()
            };
            for i in 0..n.max(0) as usize {
                if sift_f2s_reads_leaf(store, &sc, layout, i32::from(*leaves.add(i))) {
                    return true;
                }
            }
        }
        false
    }
}
pub fn sift_f2s_pair_types(member: u32, key: u32) -> bool {
    sift_pg_w4_pair_types(member, key)
}
pub unsafe fn sift_f2_scope_keymap(
    rel: *mut HostRel,
    ord: i32,
) -> *mut sift_pg_base::abi::engine::CSiftKeyMap {
    let mut heap = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::status_of(eb, sift_pg_w4_table_open_fact(rel, &mut heap))
        });
        let spec = sift_pg_scope_spec_at(rel, ord);
        let km = sift_f2s_key_map(heap, rel, spec.cast(), false);
        if heap != rel {
            sift_pg_w4_table_close_nolock(heap);
        }
        km
    }
}
pub(crate) unsafe fn sift_f2s_ready(rel: *mut HostRel, store: *const CF2Store, ord: i32) -> bool {
    unsafe {
        let ok = sift_f2s_supported(rel.cast(), store.cast(), ord);
        if !ok || !sift_pg_store_is_table(store.cast()) {
            return ok;
        }
        let mut res = false;
        pg_rs_call(rel, |eb| {
            crate::status_of(eb, sift_pg_w4_scope_ready_check(rel, ord, &mut res))
        });
        res
    }
}
pub(crate) unsafe fn sift_f2s_cfg_rings_of(
    cfg_ptr: *mut CScopeCfgFull,
    store_ptr: *const CF2Store,
    m_ptr: *const SiftScopeMetaC,
) {
    unsafe {
        let (cfg, store, m) = (&mut *cfg_ptr, &*store_ptr, &*m_ptr);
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
        let cols = (*store.schema).cols;
        for q in 1..(cfg.nrings.max(0) as usize).min(4) {
            let leaf = i32::from(extra[q - 1]);
            cfg.ring_leaf[q - 1] = leaf;
            cfg.ring_unit[q - 1] = if { (*cols.add(leaf as usize)).r#type } == SIFT_COLT_DATE {
                USECS_PER_DAY
            } else {
                1
            };
        }
    }
}
pub(crate) unsafe fn sift_f2s_base_bins_match(
    base_ptr: *const CScopeCfgFull,
    meta_ptr: *const SiftScopeMetaC,
) -> bool {
    unsafe {
        let (base, meta) = (&*base_ptr, &*meta_ptr);
        let mbb = &*(&raw const meta.base_bins).cast::<SiftScopeBaseBinsC>();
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
pub unsafe extern "C" fn sift_f2_nscopes(rel: *mut HostRel) -> i32 {
    unsafe { sift_f2s_nscopes(open_store(rel).cast()) }
}
pub unsafe extern "C" fn sift_f2_scoped(rel: *mut HostRel) -> bool {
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
pub(crate) unsafe fn sift_f2s_stored_measures(
    sc_ptr: *const CScopeCfgFull,
    meta_ptr: *const SiftScopeMetaC,
) -> u16 {
    unsafe {
        let (sc, meta) = (&*sc_ptr, &*meta_ptr);
        let lm = &*(&raw const meta.list_meas).cast::<CSiftScopeListMeasures>();
        if lm.n != 0 {
            return list_meas_end(lm);
        }
        let mm = &*(&raw const meta.map_meas).cast::<CScopeMapMeasures>();
        if mm.n != 0 {
            return mm.entry[0].slot + mm.n;
        }
        if sc.path_meas.any() {
            let zero_need = SiftScopeNeedMaskC::default();
            for k in 0..meta.hdr.nkeys {
                let mut root = SiftScopeL2RootC::default();
                let mut cube = SiftScopeCubeAccC::default();
                let rptr = sift_scope_root_at(meta_ptr, k, &mut root);
                if !(sift_scope_key_cube_mask(
                    meta_ptr.cast(),
                    rptr.cast(),
                    SIFT_SCOPE_NO_MONTH,
                    zero_need,
                    &mut cube,
                )) {
                    continue;
                }
                let nmeas = cube.shape.nmeas;
                sift_scube_free(&mut cube);
                return nmeas;
            }
        }
        sc.shape.nmeas
    }
}
pub unsafe extern "C" fn sift_f2s_storage_cfg(
    storage_ptr: *const CSiftScopeStorage,
    store: *const CF2Store,
    ord: i32,
    cfg_ptr: *mut CScopeCfgFull,
) {
    let storage = unsafe { &*storage_ptr };
    if storage.summaries == storage.base.cast() {
        unsafe { sift_f2s_cfg(storage.base.cast(), store.cast(), ord, cfg_ptr.cast()) };
    } else {
        let mut opts: CScopeOptions = unsafe { core::mem::zeroed() };
        unsafe {
            pg_rs_call(storage.summaries.cast(), |eb| {
                crate::status_of(
                    eb,
                    sift_pg_w4_scope_am_options(storage.summaries.cast(), &mut opts),
                )
            });
            sift_f2s_cfg_options(
                storage.base.cast(),
                store.cast(),
                ord,
                (&raw const opts).cast(),
                cfg_ptr.cast(),
                false,
            );
            sift_pg_rel_locator_copy(storage.summaries.cast(), &mut (*cfg_ptr).summary);
            (*cfg_ptr).owner = storage.summaries.cast();
        }
    }
}
#[cfg_attr(not(feature = "testing"), allow(dead_code))]
pub(crate) unsafe fn sift_f2_scope_open(
    rel: *mut HostRel,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    excl_col: i32,
) -> *mut CScopeHandle {
    let st = CSiftScopeStorage::new(rel.cast(), rel.cast());
    let span = CSiftScopeSpan {
        lo: 0,
        hi: 0,
        all: true,
        hi_open: false,
        pad: [0; 6],
    };
    let mut out = ptr::null_mut();
    unsafe {
        pg_rs_call(rel, |eb| {
            crate::status_of(
                eb,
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
                ),
            )
        });
    }
    out
}
pub unsafe extern "C" fn sift_f2_scope_open_storage(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    measures: CSiftMeasMask,
    dim_mask: u32,
    maps: *const sift_abi::PgList,
    span: CSiftScopeSpan,
    distinct: bool,
    complete_maps: bool,
    dim_bins: bool,
) -> *mut CScopeHandle {
    unsafe {
        let storage = &*storage_ptr;
        let (rel, summary) = (storage.base, storage.summaries);
        let store = open_store(rel.cast());
        let mut readiness = 0i32;
        pg_rs_call(rel.cast(), |eb| {
            crate::status_of(eb, sift_pg_w4_readiness(rel.cast(), snap, &mut readiness))
        });
        if readiness != 0
            || (summary == rel.cast() && !sift_f2s_supported(rel.cast(), store.cast(), ord))
        {
            let reason = match readiness {
                0 => c"scope layout is unsupported",
                1 => c"scope index is stale",
                2 => c"serializable transactions require a join",
                3 => c"scope change tracking is not sealed",
                4 => c"scope reads require an MVCC snapshot",
                _ => c"scope index has staged changes",
            };
            sift_pg_w4_xs_fallback(reason.as_ptr());
            return ptr::null_mut();
        }
        let mut sc = ptr::null_mut();
        if summary != rel.cast() {
            pg_rs_call(rel.cast(), |eb| {
                crate::try_status!(crate::status_of(eb, sift_pg_w4_horizon_begin(rel.cast())));
                let s2 = crate::status_of(eb, sift_pg_w4_horizon_begin(summary.cast()));
                if s2 != SiftStatus::Ok {
                    sift_pg_w4_horizon_end(rel.cast());
                    return s2;
                }
                let s3 = crate::status_of(
                    eb,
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
                        maps.cast(),
                        span,
                        distinct,
                        complete_maps,
                        dim_bins,
                        &mut sc,
                    ),
                );
                if s3 != SiftStatus::Ok {
                    sift_pg_w4_horizon_end(summary.cast());
                    sift_pg_w4_horizon_end(rel.cast());
                    return s3;
                }
                SiftStatus::Ok
            });
            if sc.is_null() {
                sift_pg_w4_horizon_end(summary.cast());
                sift_pg_w4_horizon_end(rel.cast());
            } else {
                (*sc).summary = summary.cast();
            }
            return sc;
        }
        pg_rs_call(rel.cast(), |eb| {
            crate::status_of(
                eb,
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
                    maps.cast(),
                    span,
                    distinct,
                    complete_maps,
                    dim_bins,
                    &mut sc,
                ),
            )
        });
        sc
    }
}
