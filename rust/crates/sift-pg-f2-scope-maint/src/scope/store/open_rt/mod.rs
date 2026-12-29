use super::caches::CSiftScopeSpan;
use super::cur_rt::{SiftF2sPairEditsArgs, sift_f2s_pair_edits, sift_f2s_schema_matches};
use super::ent_rt::sift_f2s_parts_new;
use super::named_parts::sift_f2s_named_parts;
use super::open::{COpenDsets, COpenMaskInputs, COpenNeed};
use super::ops_api::{
    sift_f2s_mem_open, sift_f2s_mem_translate_stored, sift_f2s_mem_translate_transient,
    sift_f2s_parts_meta,
};
use super::pack_open::CSiftManifestScopeRef;
use super::scan_storage::CSiftScopeStorage;
use super::scope_open_rt::{sift_f2s_cfg_rings_of, sift_f2s_storage_cfg, sift_f2s_stored_measures};
use super::slot_abi::{
    CPlanSnapshot, OFF_PARTS_LIST_MEAS, OFF_PARTS_NEED_COMPLETE_MAPS, parts_field,
};
use super::structs::{CScopeHandle, CScopeParts};
use crate::f2::cube::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeL2RootC, SiftScopeMetaC, SiftScopeNeedMaskC,
    SiftScopePairMapC, SiftScopeReadMaskC,
};
use crate::f2::cube::cube::sift_scube_free;
use crate::f2::cube::object::{sift_scope_dset_filter_meas, sift_scope_serves_null_filter};
use crate::f2::cube::pairmap::sift_rs_f2a_spm_free;
use crate::f2::cube::route_api::object::sift_scope_meta_close;
use crate::host::sift_scope_key_cube_mask;
use crate::scope::store::cfg::maps::{sift_f2s_maps_match, sift_f2s_maps_of};
use crate::scope::store::cfg::structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, base_measures_of,
};
use crate::scope::store::cow::api::sift_f2_scope_open_ref;
use crate::scope::store::dims::rt::sift_f2s_dims_of;
use crate::scope::store::list::meas_rt::sift_f2s_lists_of;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::pg::sift_pg_w5b_col_meta_manifest_ver;
use crate::scope::store::pg::{sift_pg_w5b_plan_get, sift_pg_w5b_refresh_for_edits};
use crate::scope::store::rt::scope_root_at as sift_scope_root_at;
use crate::shared::{SiftMeasMaskC, SiftPartDesc};
use core::ffi::c_void;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
mod part_open_callbacks;
pub(crate) use self::part_open_callbacks::*;
pub(super) use crate::abi::consts::{SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1};
pub(super) use crate::f2::consts::{SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_NULL_FILTERED};
pub(super) use crate::f2::scope::common::{
    SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS, SIFT_SMETA_DSETS,
    SIFT_SMETA_OPEN_LAZY_TOPK,
};
pub(super) const OFF_PARTS_SKIPPED_MISSING: usize = 7537;
#[repr(C)]
pub(crate) struct F2bScopeOpen {
    storage: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut sift_abi::HostSnap,
    excl_col: i32,
    keys: *const i64,
    nkeys: u32,
    km: *mut sift_pg_base::abi::engine::CSiftKeyMap,
    maps: *const c_void,
    span: CSiftScopeSpan,
    complete_maps: bool,
    live: bool,
    rel: *mut HostRel,
    owner: *mut c_void,
    heap: *mut HostRel,
    store: *mut CF2Store,
    cx: *mut HostMemCtx,
    old: *mut HostMemCtx,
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
    rel: *mut HostRel,
    cx: *mut HostMemCtx,
    out: &mut *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { sift_pg_w5b_plan_get(rel, cx, true, out) }
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_pin(
    p: *mut CScopeParts,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let cx = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        unsafe {
            crate::guard::run_ffi(err, || {
                super::bridge_skip::sift_rs_f2b_bridge_pin(p.cast(), cx, (*p).rel)
            })
        }
    })
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_mark_repl(
    p: *mut CScopeParts,
    gens: *const u64,
    n: u32,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let cx = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        unsafe {
            crate::guard::run_ffi(err, || {
                super::bridge_skip::sift_rs_f2b_bridge_mark_replacements(p.cast(), cx, gens, n)
            })
        }
    })
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_mark_unnamed(
    p: *mut CScopeParts,
    d: *const SiftPartDesc,
    part_id: u64,
    dead: *const c_void,
) -> Result<(), sift_host::SiftError> {
    sift_pg_base::guard::call_host(|err| {
        let cx = unsafe { crate::scope::store::delta::rt::sift_pg_mcxt_of(p) };
        unsafe {
            crate::guard::run_ffi(err, || {
                super::bridge_skip::sift_rs_f2b_bridge_mark_unnamed(
                    p.cast(),
                    cx,
                    d.cast(),
                    (*d).part_gen,
                    part_id,
                    dead,
                )
            })
        }
    })
}
#[inline]
pub(super) unsafe fn sift_pg_w5b_bridge_unpin(
    p: *mut CScopeParts,
) -> Result<(), sift_host::SiftError> {
    unsafe { super::bridge_skip::sift_f2s_bridge_unpin(p.cast()) };
    Ok(())
}
use crate::f2::cube::api_io::sift_v3_part_phys_first_at;
#[inline]
unsafe fn sift_scope_dirty_fast(
    m: *const SiftScopeMetaC,
    edits: *const SiftScopePairMapC,
    changed: *const i64,
    nchanged: u32,
    out: *mut *mut c_void,
) -> u32 {
    unsafe {
        crate::f2::cube::api_io::sift_scope_dirty_fast(
            m,
            edits.cast_mut(),
            changed,
            nchanged,
            out.cast(),
        )
    }
}
#[inline]
unsafe fn sift_scope_rmask_build(
    m: *const SiftScopeMetaC,
    keys: *const i64,
    nkeys: u32,
    changed: *const i64,
    nchanged: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    span: *const CSiftScopeSpan,
    mask: *mut SiftScopeReadMaskC,
) {
    unsafe {
        crate::f2::cube::api_build::sift_scope_rmask_build(
            m,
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
pub(crate) unsafe fn sift_f2s_close_reader(sc: &mut CScopeHandle) {
    unsafe {
        let p = sc.entity.arg;
        if !p.is_null() {
            let pm = (*p).pm.cast::<SiftScopePairMapC>();
            if !pm.is_null() && !((*pm).probe).is_null() {
                let mut eb = SiftErrBuf::default();
                let _ = crate::status_of(&mut eb, sift_rs_f2a_spm_free(pm));
            }
        }
        sift_scope_meta_close(&mut sc.meta);
    }
}
/* ---- 1. Direct Rust callbacks for scope_open_ffi.rs ---- */
pub(crate) fn sift_f2b_open_has_reference(o: &F2bScopeOpen) -> bool {
    !o.sref.is_null()
}
pub(crate) unsafe fn sift_f2b_open_summary(
    o_ptr: *mut F2bScopeOpen,
    matches: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        sift_f2_scope_open_ref(
            o.owner.cast(),
            o.sref,
            (&raw mut (*o.sc).meta).cast(),
            SIFT_SMETA_OPEN_LAZY_TOPK,
        );
        *matches = sift_f2s_schema_matches(o.store, &(*o.sc).meta);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_configure(
    o_ptr: *mut F2bScopeOpen,
    out: *mut COpenDsets,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        let m = &(*o.sc).meta;
        sift_f2s_storage_cfg(o.storage, o.store, o.ord, o.cfg);
        let present = (m.hdr.flags & SIFT_SMETA_DSETS) != 0;
        let declared = u32::from((*o.cfg).shape.ndsets);
        let filtered = m.hdr.dset_filter_meas_p1 != 0;
        if !present {
            (*o.cfg).shape.ndsets = 0;
        }
        *out = COpenDsets {
            declared,
            present,
            filtered,
        };
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_measures(
    o_ptr: *mut F2bScopeOpen,
    nmeas: *mut i32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        *nmeas = -1;
        let m = &(*o.sc).meta;
        if sift_f2s_maps_of(
            o.cfg.cast(),
            o.store.cast(),
            (m as *const SiftScopeMetaC).cast(),
        ) && sift_f2s_lists_of(o.cfg, o.store, m)
        {
            let nm = sift_f2s_stored_measures(o.cfg, m);
            (*o.cfg).shape.nmeas = nm;
            *nmeas = i32::from(nm);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_dset_meas(
    o_ptr: *mut F2bScopeOpen,
    meas: *mut i32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &*o_ptr;
        *meas = sift_scope_dset_filter_meas(&(*o.sc).meta);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_set_dsets(o_ptr: &mut F2bScopeOpen, filter: i32, ndsets: u32) {
    unsafe {
        let o = &mut *o_ptr;
        (*o.cfg).dset_filter_meas = filter;
        (*o.cfg).shape.ndsets = ndsets as u8;
    }
}
pub(crate) unsafe fn sift_f2b_open_mask_inputs(
    o_ptr: &F2bScopeOpen,
    out_ptr: &mut COpenMaskInputs,
) {
    unsafe {
        let o = o_ptr;
        let cfg = &*o.cfg;
        let m = &(*o.sc).meta;
        let mbb = &*(&raw const m.base_bins).cast::<SiftScopeBaseBinsC>();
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
            base_measures: base_measures_of(cfg).max(0) as u32,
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
        *out_ptr = out;
    }
}
pub(crate) unsafe fn sift_f2b_open_maps_match(
    o_ptr: *mut F2bScopeOpen,
    matched: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &*o_ptr;
        *matched = sift_f2s_maps_match(o.cfg.cast(), o.maps);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_apply_masks(
    o_ptr: *mut F2bScopeOpen,
    float_meas: CSiftMeasMask,
    bin_meas: CSiftMeasMask,
    base_bins: CSiftMeasMask,
) {
    unsafe {
        let o = &mut *o_ptr;
        let cfg = &mut *o.cfg;
        let meta = &mut (*o.sc).meta;
        let base = base_measures_of(cfg).max(0) as usize;
        cfg.shape.float_meas.w = float_meas.w;
        cfg.shape.bin_meas.w = bin_meas.w;
        for m in 0..base {
            cfg.bin_cut[m] = [0.0, 0.0];
        }
        if meta.has_base_bins {
            let mbb = &*(&raw const meta.base_bins).cast::<SiftScopeBaseBinsC>();
            let mm = &mut *(&raw mut meta.map_meas).cast::<CScopeMapMeasures>();
            for m in 0..base {
                if base_bins.test(m as u32) {
                    cfg.bin_cut[m] = mbb.bin_cut[m];
                    mm.slot_cut[m] = mbb.bin_cut[m];
                }
            }
        }
    }
}
pub(crate) unsafe fn sift_f2b_open_summary_keys(o_ptr: &F2bScopeOpen) -> u32 {
    unsafe { (*o_ptr.sc).meta.hdr.nkeys }
}
pub(crate) unsafe fn sift_f2b_open_key_bins(
    o_ptr: *mut F2bScopeOpen,
    key: u32,
    has_cube: &mut bool,
    bins_base: &mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *has_cube = false;
        *bins_base = false;
        let o = &*o_ptr;
        let m = &(*o.sc).meta;
        let (mut root, mut cube) = (SiftScopeL2RootC::default(), SiftScopeCubeAccC::default());
        let mut need = SiftScopeNeedMaskC::default();
        need.dim_bins = true;
        let rptr = sift_scope_root_at(m, key, &mut root);
        if sift_scope_key_cube_mask(
            (m as *const SiftScopeMetaC).cast(),
            rptr.cast(),
            SIFT_SCOPE_NO_MONTH,
            need,
            &mut cube,
        ) {
            let nb = base_measures_of(&*o.cfg).max(0) as u32;
            let low = crate::f2::scope::store::common::meas_mask_low_bits(nb);
            *has_cube = true;
            *bins_base = CSiftMeasMask {
                w: cube.shape.bin_meas.w,
            }
            .and(low)
            .any();
            sift_scube_free(&mut cube);
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_incomplete_maps(
    o_ptr: *const F2bScopeOpen,
    incomplete: &mut CSiftMeasMask,
) -> bool {
    unsafe {
        let maps = (*(*o_ptr).cfg).map_meas;
        *incomplete = CSiftMeasMask::default();
        if maps.is_null() {
            return false;
        }
        let mm = &*maps;
        for i in 0..usize::from(mm.n).min(128) {
            if mm.entry[i].complete == 0 {
                incomplete.set(u32::from(mm.entry[i].slot));
            }
        }
        true
    }
}
pub(crate) unsafe fn sift_f2b_open_parts(
    o: &mut F2bScopeOpen,
    nd: &COpenNeed,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let cfg = unsafe { &mut *o.cfg };
    let meta = unsafe { &mut (*o.sc).meta };
    unsafe {
        sift_f2s_cfg_rings_of(cfg, o.store, meta);
        sift_f2s_dims_of(cfg, o.store, meta);
        if !nd.dim_bins {
            cfg.shape.dim_bins = false;
        }
        cfg.mem =
            sift_f2s_mem_open(o.heap, o.owner.cast(), o.store.cast(), o.cfg.cast(), false).cast();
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
        (*o.sc).entity.arg = p_ptr;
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
            ..FromZeros::new_zeroed()
        };
        p.added_span = o.span;
        p.excl_leaf = if o.excl_col > 0 {
            *(*o.store).att_first.add(o.excl_col as usize)
        } else {
            -1
        };
        p.km = o.km;
        sift_f2s_parts_meta(p_ptr, (meta as *const SiftScopeMetaC).cast());
        p.fkeys = o.keys;
        p.nfkeys = o.nkeys;
    }
    SiftStatus::Ok
}
pub(crate) unsafe fn sift_f2b_open_named(
    o_ptr: *mut F2bScopeOpen,
    missing: &mut u64,
    skipped: &mut bool,
    bridged: &mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        *missing =
            sift_f2s_named_parts(o.p.cast(), o.plan.cast(), (&raw const (*o.sc).meta).cast());
        *skipped = *parts_field::<bool>(o.p, OFF_PARTS_SKIPPED_MISSING);
        *bridged = (*o.p).bridged;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_manifest_moved(
    o_ptr: *mut F2bScopeOpen,
    moved: *mut bool,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let (o, mut ver) = (&*o_ptr, 0u64);
        let rs = crate::status_of(&mut *e, sift_pg_w5b_col_meta_manifest_ver(o.rel, &mut ver));
        if rs == SiftStatus::Ok {
            *moved = ver != (*o.plan).manifest_version;
        }
        rs
    }
}
pub(crate) unsafe fn sift_f2b_open_request_refresh(
    o_ptr: *mut F2bScopeOpen,
    e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &*o_ptr;
        crate::status_of(
            &mut *e,
            sift_pg_w5b_refresh_for_edits(
                if o.owner != o.rel.cast() {
                    o.owner.cast()
                } else {
                    o.rel
                },
                true,
            ),
        )
    }
}
pub(crate) unsafe fn sift_f2b_open_null_filter(
    o_ptr: *mut F2bScopeOpen,
    served: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &*o_ptr;
        *served = sift_scope_serves_null_filter(&(*o.sc).meta, (*o.p).excl_leaf);
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_pair_edits(
    o: &mut F2bScopeOpen,
    told: &mut bool,
    n: &mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *told = sift_f2s_pair_edits(SiftF2sPairEditsArgs {
            rel: o.owner.cast(),
            ord: o.ord,
            m: &(*o.sc).meta,
            snap: o.snap,
            keys: o.keys,
            nkeys: o.nkeys,
            km: o.km,
            out: &mut (*o.sc).changed,
            nout: &mut (*o.sc).nchanged,
        });
        *n = (*o.sc).nchanged;
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2b_open_stamp(o_ptr: &mut F2bScopeOpen) {
    unsafe {
        let o = &mut *o_ptr;
        let m = &(*o.sc).meta;
        let p = &mut *o.p;
        p.pair_gen = if o.live { (*o.sref).meta_gen } else { 0 };
        p.membership_epoch = if o.owner != o.rel.cast() && m.hdr.meta_epoch != 0 {
            m.hdr.meta_epoch
        } else {
            p.pair_gen
        };
    }
}
pub(crate) unsafe fn sift_f2b_open_take_edits(o_ptr: &mut F2bScopeOpen) -> bool {
    unsafe {
        let o = &mut *o_ptr;
        (*o.p).changed = (*o.sc).changed;
        (*o.p).nchanged = (*o.sc).nchanged;
        o.words = (*o.sc).changed;
        o.nwords = (*o.sc).nchanged;
        !(*o.cfg).mem.is_null()
    }
}
pub(crate) unsafe fn sift_f2b_open_translate_stored(
    o_ptr: *mut F2bScopeOpen,
    fits: &mut bool,
    all_stored: &mut bool,
    n: &mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        let ok = sift_f2s_mem_translate_stored(
            o.cfg.cast(),
            o.words,
            o.nwords,
            &mut (*o.sc).changed,
            &mut (*o.sc).nchanged,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
            all_stored,
        );
        finish_translate(o, ok, &mut *(fits), n)
    }
}
unsafe fn finish_translate(
    o: &mut F2bScopeOpen,
    ok: bool,
    fits: &mut bool,
    n: &mut u32,
) -> SiftStatus {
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
    o_ptr: *mut F2bScopeOpen,
    fits: &mut bool,
    n: &mut u32,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let o = &mut *o_ptr;
        let ok = sift_f2s_mem_translate_transient(
            o.cfg.cast(),
            o.words,
            o.nwords,
            &mut (*o.sc).changed,
            &mut (*o.sc).nchanged,
            SIFT_SCOPE_OVERLAY_MAX_PAIR_EDITS,
        );
        finish_translate(o, ok, &mut *(fits), n)
    }
}
