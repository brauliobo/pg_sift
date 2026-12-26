//! Pure-Rust scope open & named_parts host callbacks
//! (replaces 100% of `src/col/f2/scope/open.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::{
    sift_pg_w4_table_close_nolock, sift_pg_w4_table_open_fact, sift_pg_w4_xs_fallback,
    sift_pg_w5b_bridge_deletes, sift_pg_w5b_bridge_lookup, sift_pg_w5b_col_meta_manifest_ver,
    sift_pg_w5b_open_stale_err, sift_pg_w5b_pdel_idx_build, sift_pg_w5b_plan_get,
    sift_pg_w5b_refresh_for_edits, sift_pg_w5b_xs_add_added,
};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free};
use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopeReadMaskC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::mask::sift_rmask_want_span;
use crate::f2::cube::object::{
    sift_scope_dset_filter_meas, sift_scope_null_filter_leaf, sift_scope_serves_null_filter,
};
use crate::f2::cube::overlay::sift_scope_edit_free;
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::{sift_scope_l2_find, sift_scope_meta_close};
use crate::f2::cube::route_api::sift_scope_overlay_classify;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::f2_storage::cube_fit::sift_scope_key_cube_mask;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::INVALID_BLOCK_NUMBER;
use super::absorb_rt::sift_pg_f2_store_open;
use super::caches::CSiftScopeSpan;
use super::cfg_maps::{sift_f2s_maps_match, sift_f2s_maps_of};
use super::cfg_structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, base_measures_of, sift_pg_store_is_table,
};
use super::cow_api::sift_f2_scope_open_ref;
use super::cur_rt::{sift_f2s_pair_edits, sift_f2s_schema_matches};
use super::dims_rt::sift_f2s_dims_of;
use super::ent_cb_rt::{sift_f2s_entity, sift_f2s_source};
use super::ent_rt::{sift_f2s_parts_add, sift_f2s_parts_new};
use super::list_meas_rt::sift_f2s_lists_of;
use super::named_parts::{
    CBridgeDeletes, CBridgeRecord, CPlanPartition, CScopeReadMask, sift_f2s_named_parts,
};
use super::open::{
    COpenDsets, COpenMaskInputs, COpenNeed, COpenRequest, COpenResult, sift_rs_f2b_scope_open,
};
use super::ops_api::{
    sift_f2s_mem_open, sift_f2s_mem_translate_stored, sift_f2s_mem_translate_transient,
    sift_f2s_parts_meta,
};
use super::over_core::CSiftMeasMask;
use super::over_rt::sift_f2s_overlay_open;
use super::pack_open::CSiftManifestScopeRef;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::scan_storage::CSiftScopeStorage;
use super::scope_open_rt::{sift_f2s_cfg_rings_of, sift_f2s_storage_cfg, sift_f2s_stored_measures};
use super::slot_meta_rt::sift_f2s_stored_visibility;
use super::storage_api::{sift_f2s_object_pairs, sift_scope_storage_ref};
use super::structs::{CScopeHandle, CScopeParts};
use super::twohop_rt::{sift_f2s_load_pairs, sift_f2s_probe_pairs};
use super::w5a_structs::{
    CPlanSnapshot, CScopeRowSetFull, OFF_PARTS_LIST_MEAS, OFF_PARTS_NEED_COMPLETE_MAPS,
    parts_field, sift_pg_w5a_store_time_cols,
};
use super::w6_externs::{scope_part_at as sift_scope_part_at, scope_root_at as sift_scope_root_at};

#[allow(unused_imports)]
#[path = "open_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CDLA_DIRTY_TIME0;
#[allow(unused_imports)]
pub(super) use crate::abi::consts::SIFT_CDLA_DIRTY_TIME1;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_SMETA_DUAL_EXCL;
#[allow(unused_imports)]
pub(super) use crate::f2::consts::SIFT_SMETA_NULL_FILTERED;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_NO_MONTH;
pub(super) use crate::f2::scope::common::SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS;
pub(super) use crate::f2::scope::common::SIFT_SMETA_DSETS;
pub(super) use crate::f2::scope::common::SIFT_SMETA_OPEN_LAZY_TOPK;

pub(super) const OFF_PARTS_SKIPPED_MISSING: usize = 7537;

#[repr(C)]
pub(super) struct F2bScopeOpen {
    storage: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    km: *mut c_void,
    maps: *const c_void,
    span: CSiftScopeSpan,
    complete_maps: bool,
    live: bool,
    rel: *mut c_void,
    owner: *mut c_void,
    heap: *mut c_void,
    store: *mut CF2Store,
    cx: *mut c_void,
    old: *mut c_void,
    plan: *const CPlanSnapshot,
    sref: *const CSiftManifestScopeRef,
    sc: *mut CScopeHandle,
    cfg: *mut CScopeCfgFull,
    p: *mut CScopeParts,
    words: *const i64,
    nwords: u32,
}

#[inline]
pub(super) unsafe fn sift_pg_w5b_plan_hydrated_get(
    rel: *mut c_void,
    cx: *mut c_void,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w5b_plan_get(rel, cx, true, out, err) }
}

#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_pin(
    p: *mut CScopeParts,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = unsafe { super::delta_rt::sift_pg_mcxt_of(p.cast()) };
    unsafe { super::bridge_skip::sift_rs_f2b_bridge_pin(p.cast(), cx, (*p).rel, err) }
}

#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_mark_repl(
    p: *mut CScopeParts,
    gens: *const u64,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = unsafe { super::delta_rt::sift_pg_mcxt_of(p.cast()) };
    unsafe { super::bridge_skip::sift_rs_f2b_bridge_mark_replacements(p.cast(), cx, gens, n, err) }
}

#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_mark_unnamed(
    p: *mut CScopeParts,
    d: *const SiftPartDesc,
    part_id: u64,
    dead: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let cx = unsafe { super::delta_rt::sift_pg_mcxt_of(p.cast()) };
    unsafe {
        super::bridge_skip::sift_rs_f2b_bridge_mark_unnamed(
            p.cast(),
            cx,
            d.cast(),
            (*d).part_gen,
            part_id,
            dead,
            err,
        )
    }
}

#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_unpin(
    p: *mut CScopeParts,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { super::bridge_skip::sift_f2s_bridge_unpin(p.cast()) };
    SiftStatus::Ok
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_v3_part_phys_first_at(m: *const SiftScopeMetaC, idx: u32) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe { crate::f2::cube::api_io::sift_v3_part_phys_first_at(m.cast(), idx) }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_dirty_fast(
    m: *const SiftScopeMetaC,
    edits: *const SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    out: *mut *mut c_void,
) -> u32 {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_io::sift_scope_dirty_fast(
            m,
            edits.cast_mut().cast(),
            changed,
            nchanged,
            out.cast(),
        )
    }
}

#[allow(dead_code)]
#[inline]
unsafe fn sift_scope_rmask_build(
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const c_void,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) {
    // SAFETY: calls `sift-ffi` Rust implementation directly.
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_build(
            m.cast(),
            keys,
            nkeys,
            changed,
            nchanged,
            src,
            span.cast(),
            mask,
        )
    }
}

/// Replaces `sift_f2s_close_reader` (`src/col/f2/scope/open.c`).
pub(crate) unsafe fn sift_f2s_close_reader(sc_ptr: *mut CScopeHandle) {
    let sc = unsafe { &mut *sc_ptr };
    let p = sc.entity.arg.cast::<CScopeParts>();
    if !p.is_null() {
        let pm = unsafe { (*p).pm.cast::<SiftScopePairMapC>() };
        if !pm.is_null() && !unsafe { (*pm).probe }.is_null() {
            let mut eb = SiftErrBuf::zeroed();
            let _ = unsafe { sift_rs_f2a_spm_free(pm, &mut eb) };
        }
    }
    unsafe { sift_scope_meta_close(&mut sc.meta) };
}

/* ---- 1. Direct Rust callbacks for scope_open_ffi.rs ---- */

pub(crate) unsafe fn sift_f2b_open_has_reference(o: *const c_void) -> bool {
    !unsafe { (*o.cast::<F2bScopeOpen>()).sref }.is_null()
}

pub(crate) unsafe fn sift_f2b_open_summary(
    o_ptr: *mut c_void,
    matches: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        sift_f2_scope_open_ref(
            o.owner,
            o.sref,
            (&raw mut (*o.sc).meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        *matches = sift_f2s_schema_matches(o.store, &(*o.sc).meta);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_configure(
    o_ptr: *mut c_void,
    out: *mut COpenDsets,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let m = unsafe { &(*o.sc).meta };
    unsafe { sift_f2s_storage_cfg(o.storage, o.store, o.ord, o.cfg) };
    let present = (m.hdr.flags & SIFT_SMETA_DSETS) != 0;
    let declared = u32::from(unsafe { (*o.cfg).shape.ndsets });
    let filtered = m.hdr.dset_filter_meas_p1 != 0;
    if !present {
        unsafe { (*o.cfg).shape.ndsets = 0 };
    }
    unsafe {
        *out = COpenDsets {
            declared,
            present,
            filtered,
        }
    };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_measures(
    o_ptr: *mut c_void,
    nmeas: *mut i32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe { *nmeas = -1 };
    let m = unsafe { &(*o.sc).meta };
    if unsafe {
        sift_f2s_maps_of(
            o.cfg.cast(),
            o.store.cast(),
            (m as *const SiftScopeMetaC).cast(),
        ) && sift_f2s_lists_of(o.cfg, o.store, m)
    } {
        let nm = unsafe { sift_f2s_stored_measures(o.cfg, m) };
        unsafe {
            (*o.cfg).shape.nmeas = nm;
            *nmeas = i32::from(nm);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_dset_meas(
    o_ptr: *mut c_void,
    meas: *mut i32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    unsafe { *meas = sift_scope_dset_filter_meas(&(*o.sc).meta) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_set_dsets(o_ptr: *mut c_void, filter: i32, ndsets: u32) {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        (*o.cfg).dset_filter_meas = filter;
        (*o.cfg).shape.ndsets = ndsets as u8;
    }
}

pub(crate) unsafe fn sift_f2b_open_mask_inputs(
    o_ptr: *const c_void,
    out_ptr: *mut COpenMaskInputs,
) {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    let cfg = unsafe { &*o.cfg };
    let m = unsafe { &(*o.sc).meta };
    let mbb = unsafe { &*(&raw const m.base_bins).cast::<SiftScopeBaseBinsC>() };
    let mut out = COpenMaskInputs {
        path_meas: cfg.path_meas,
        list_slots: cfg.list_slot_mask,
        float_meas: CSiftMeasMask {
            w: cfg.shape.float_meas.w,
        },
        bin_meas: CSiftMeasMask {
            w: cfg.shape.bin_meas.w,
        },
        base_bins: CSiftMeasMask { w: mbb.bin_meas.w },
        base_measures: unsafe { base_measures_of(cfg) }.max(0) as u32,
        has_base_bins: u8::from(m.has_base_bins),
        nrollups: m.nrollups_meta,
        rollup_nd: [0; 4],
        rollup_dims: [[0; 8]; 4],
    };
    for r in 0..usize::from(m.nrollups_meta).min(4) {
        out.rollup_nd[r] = m.rollup_def[r].nd;
        let n = m.rollup_def[r].dim.len();
        out.rollup_dims[r][..n].copy_from_slice(&m.rollup_def[r].dim);
    }
    unsafe { *out_ptr = out };
}

pub(crate) unsafe fn sift_f2b_open_maps_match(
    o_ptr: *mut c_void,
    matched: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    unsafe { *matched = sift_f2s_maps_match(o.cfg.cast(), o.maps) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_apply_masks(
    o_ptr: *mut c_void,
    float_meas: CSiftMeasMask,
    bin_meas: CSiftMeasMask,
    base_bins: CSiftMeasMask,
) {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let cfg = unsafe { &mut *o.cfg };
    let meta = unsafe { &mut (*o.sc).meta };
    let base = unsafe { base_measures_of(cfg) }.max(0) as usize;
    cfg.shape.float_meas.w = float_meas.w;
    cfg.shape.bin_meas.w = bin_meas.w;
    for m in 0..base {
        cfg.bin_cut[m] = [0.0, 0.0];
    }
    if meta.has_base_bins {
        let mbb = unsafe { &*(&raw const meta.base_bins).cast::<SiftScopeBaseBinsC>() };
        let mm = unsafe { &mut *(&raw mut meta.map_meas).cast::<CScopeMapMeasures>() };
        for m in 0..base {
            if base_bins.test(m as u32) {
                cfg.bin_cut[m] = mbb.bin_cut[m];
                mm.slot_cut[m] = mbb.bin_cut[m];
            }
        }
    }
}

pub(crate) unsafe fn sift_f2b_open_summary_keys(o_ptr: *const c_void) -> u32 {
    unsafe { (*(*o_ptr.cast::<F2bScopeOpen>()).sc).meta.hdr.nkeys }
}

pub(crate) unsafe fn sift_f2b_open_key_bins(
    o_ptr: *mut c_void,
    key: u32,
    has_cube: *mut bool,
    bins_base: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_cube = false;
        *bins_base = false;
    }
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    let m = unsafe { &(*o.sc).meta };
    let mut root: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let mut cube: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
    let mut need: SiftScopeNeedMaskC = unsafe { core::mem::zeroed() };
    need.dim_bins = true;
    let rptr = unsafe { sift_scope_root_at(m, key, &mut root) };
    if unsafe {
        sift_scope_key_cube_mask(
            (m as *const SiftScopeMetaC).cast(),
            rptr.cast(),
            SIFT_SCOPE_NO_MONTH,
            need,
            &mut cube,
        )
    } {
        let nb = unsafe { base_measures_of(&*o.cfg) }.max(0) as u32;
        let low = crate::f2::scope::store::common::meas_mask_low_bits(nb);
        unsafe {
            *has_cube = true;
            *bins_base = CSiftMeasMask {
                w: cube.shape.bin_meas.w,
            }
            .and(low)
            .any();
            sift_scube_free(&mut cube);
        }
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_incomplete_maps(
    o_ptr: *const c_void,
    incomplete: *mut CSiftMeasMask,
) -> bool {
    let maps = unsafe { (*(*o_ptr.cast::<F2bScopeOpen>()).cfg).map_meas };
    unsafe { *incomplete = CSiftMeasMask::default() };
    if maps.is_null() {
        return false;
    }
    let mm = unsafe { &*maps };
    for i in 0..usize::from(mm.n).min(128) {
        if mm.entry[i].complete == 0 {
            unsafe { (*incomplete).set(u32::from(mm.entry[i].slot)) };
        }
    }
    true
}

pub(crate) unsafe fn sift_f2b_open_parts(
    o_ptr: *mut c_void,
    need: *const COpenNeed,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let cfg = unsafe { &mut *o.cfg };
    let meta = unsafe { &mut (*o.sc).meta };
    let nd = unsafe { &*need };
    unsafe {
        sift_f2s_cfg_rings_of(cfg, o.store, meta);
        sift_f2s_dims_of(cfg, o.store, meta);
        if !nd.dim_bins {
            cfg.shape.dim_bins = false;
        }
        cfg.mem = sift_f2s_mem_open(o.heap, o.owner, o.store.cast(), o.cfg.cast(), false).cast();
        let p_ptr = sift_f2s_parts_new(
            o.rel,
            o.store.cast(),
            o.heap,
            o.cfg,
            o.snap,
            ptr::null_mut(),
            meta.hdr.nparts as i32,
        );
        o.p = p_ptr;
        (*o.sc).entity.arg = p_ptr.cast();
        let p = &mut *p_ptr;
        p.path_meas = nd.path_meas;
        p.map_meas = nd.map_meas;
        *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS) = nd.list_meas;
        *parts_field::<bool>(p_ptr, OFF_PARTS_NEED_COMPLETE_MAPS) = o.complete_maps;
        p.need = SiftScopeNeedMaskC {
            meas_mask: SiftMeasMaskC { w: nd.meas.w },
            dim_mask: nd.dim_mask,
            map_mask: SiftMeasMaskC { w: nd.map.w },
            rollup_mask: nd.rollup_mask,
            dset_mask: nd.dset_mask,
            distinct: nd.distinct,
            dim_bins: nd.dim_bins,
            ..core::mem::zeroed()
        };
        p.added_span = o.span;
        p.excl_leaf = if o.excl_col > 0 {
            *(*o.store).att_first.add(o.excl_col as usize)
        } else {
            -1
        };
        p.km = o.km;
        sift_f2s_parts_meta(p_ptr.cast(), (meta as *const SiftScopeMetaC).cast());
        p.fkeys = o.keys;
        p.nfkeys = o.nkeys;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_named(
    o_ptr: *mut c_void,
    missing: *mut u64,
    skipped: *mut bool,
    bridged: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        *missing =
            sift_f2s_named_parts(o.p.cast(), o.plan.cast(), (&raw const (*o.sc).meta).cast());
        *skipped = *parts_field::<bool>(o.p, OFF_PARTS_SKIPPED_MISSING);
        *bridged = (*o.p).bridged;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_manifest_moved(
    o_ptr: *mut c_void,
    moved: *mut bool,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    let mut ver = 0u64;
    let rs = unsafe { sift_pg_w5b_col_meta_manifest_ver(o.rel, &mut ver, e) };
    if rs == SiftStatus::Ok {
        unsafe { *moved = ver != (*o.plan).manifest_version };
    }
    rs
}

pub(crate) unsafe fn sift_f2b_open_request_refresh(
    o_ptr: *mut c_void,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        sift_pg_w5b_refresh_for_edits(if o.owner != o.rel { o.owner } else { o.rel }, true, e)
    }
}

pub(crate) unsafe fn sift_f2b_open_null_filter(
    o_ptr: *mut c_void,
    served: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &*o_ptr.cast::<F2bScopeOpen>() };
    unsafe { *served = sift_scope_serves_null_filter(&(*o.sc).meta, (*o.p).excl_leaf) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_pair_edits(
    o_ptr: *mut c_void,
    told: *mut bool,
    n: *mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        *told = sift_f2s_pair_edits(
            o.owner,
            o.ord,
            &(*o.sc).meta,
            o.snap,
            o.keys,
            o.nkeys,
            o.km,
            &mut (*o.sc).changed,
            &mut (*o.sc).nchanged,
        );
        *n = (*o.sc).nchanged;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_stamp(o_ptr: *mut c_void) {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let m = unsafe { &(*o.sc).meta };
    let p = unsafe { &mut *o.p };
    p.pair_gen = if o.live {
        unsafe { (*o.sref).meta_gen }
    } else {
        0
    };
    p.membership_epoch = if o.owner != o.rel && m.hdr.meta_epoch != 0 {
        m.hdr.meta_epoch
    } else {
        p.pair_gen
    };
}

pub(crate) unsafe fn sift_f2b_open_take_edits(o_ptr: *mut c_void) -> bool {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        (*o.p).changed = (*o.sc).changed;
        (*o.p).nchanged = (*o.sc).nchanged;
        o.words = (*o.sc).changed;
        o.nwords = (*o.sc).nchanged;
        !(*o.cfg).mem.is_null()
    }
}

pub(crate) unsafe fn sift_f2b_open_translate_stored(
    o_ptr: *mut c_void,
    fits: *mut bool,
    all_stored: *mut bool,
    n: *mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let ok = unsafe {
        sift_f2s_mem_translate_stored(
            o.cfg.cast(),
            o.words,
            o.nwords,
            &mut (*o.sc).changed,
            &mut (*o.sc).nchanged,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
            all_stored,
        )
    };
    // SAFETY: records translation result on `o`, `fits`, and `n`.
    unsafe { finish_translate(o, ok, fits, n) }
}

unsafe fn finish_translate(
    o: &mut F2bScopeOpen,
    ok: bool,
    fits: *mut bool,
    n: *mut u32,
) -> SiftStatus {
    // SAFETY: `o.p`, `o.sc`, `fits`, and `n` are valid caller pointers.
    unsafe {
        if ok {
            (*o.p).changed = (*o.sc).changed;
            (*o.p).nchanged = (*o.sc).nchanged;
        }
        *fits = ok;
        *n = (*o.sc).nchanged;
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_translate_transient(
    o_ptr: *mut c_void,
    fits: *mut bool,
    n: *mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let ok = unsafe {
        sift_f2s_mem_translate_transient(
            o.cfg.cast(),
            o.words,
            o.nwords,
            &mut (*o.sc).changed,
            &mut (*o.sc).nchanged,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
        )
    };
    // SAFETY: records translation result on `o`, `fits`, and `n`.
    unsafe { finish_translate(o, ok, fits, n) }
}
