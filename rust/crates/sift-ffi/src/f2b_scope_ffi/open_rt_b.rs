//! Pure-Rust scope open & named_parts host callbacks
//! (replaces 100% of `src/col/f2/scope/open.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::{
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
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_storage::cube::SiftMeasMaskC;
use crate::f2_storage::cube_fit::sift_scope_key_cube_mask;
use crate::f2a_cube_ffi::abi::{
    SiftScopeBaseBinsC, SiftScopeCubeAccC, SiftScopeEditC, SiftScopeL2RootC, SiftScopeMetaC,
    SiftScopeNeedMaskC, SiftScopePairMapC, SiftScopePartMapEntryC, SiftScopeReadMaskC,
};
use crate::f2a_cube_ffi::cube::sift_scube_free;
use crate::f2a_cube_ffi::mask::sift_rmask_want_span;
use crate::f2a_cube_ffi::object::{
    sift_scope_dset_filter_meas, sift_scope_null_filter_leaf, sift_scope_serves_null_filter,
};
use crate::f2a_cube_ffi::overlay::sift_scope_edit_free;
use crate::f2a_cube_ffi::pairmap::sift_rs_f2a_spm_free;
use crate::f2a_cube_ffi::route_api::object::{sift_scope_l2_find, sift_scope_meta_close};
use crate::f2a_cube_ffi::route_api::sift_scope_overlay_classify;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::absorb_rt::sift_pg_f2_store_open;
use super::super::cfg_maps_ffi::{sift_f2s_maps_match, sift_f2s_maps_of};
use super::super::cfg_structs::{
    CF2Store, CScopeCfgFull, CScopeMapMeasures, base_measures_of, sift_pg_store_is_table,
};
use super::super::cur_rt::{sift_f2s_pair_edits, sift_f2s_schema_matches};
use super::super::dims_rt::sift_f2s_dims_of;
use super::super::ent_cb_rt::{sift_f2s_entity, sift_f2s_source};
use super::super::ent_rt::{sift_f2s_parts_add, sift_f2s_parts_new};
use super::super::list_meas_rt::sift_f2s_lists_of;
use super::super::named_parts_ffi::{
    CBridgeDeletes, CBridgeRecord, CPlanPartition, CScopeReadMask, sift_f2s_named_parts,
};
use super::super::over_core::CSiftMeasMask;
use super::super::over_rt::sift_f2s_overlay_open;
use super::super::pack_open::CSiftManifestScopeRef;
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::super::scan_storage_ffi::CSiftScopeStorage;
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_cow_api::sift_f2_scope_open_ref;
use super::super::scope_open_ffi::{
    COpenDsets, COpenMaskInputs, COpenNeed, COpenRequest, COpenResult, sift_rs_f2b_scope_open,
};
use super::super::scope_open_rt::{
    sift_f2s_cfg_rings_of, sift_f2s_storage_cfg, sift_f2s_stored_measures,
};
use super::super::scope_ops_api::{
    sift_f2s_mem_open, sift_f2s_mem_translate_stored, sift_f2s_mem_translate_transient,
    sift_f2s_parts_meta,
};
use super::super::scope_storage_api::{sift_f2s_object_pairs, sift_scope_storage_ref};
use super::super::scope_structs::{CScopeHandle, CScopeParts};
use super::super::slot_meta_rt::sift_f2s_stored_visibility;
use super::super::twohop_rt::{sift_f2s_load_pairs, sift_f2s_probe_pairs};
use super::super::w5a_structs::{
    CPlanSnapshot, CScopeRowSetFull, OFF_PARTS_LIST_MEAS, OFF_PARTS_NEED_COMPLETE_MAPS,
    parts_field, sift_pg_w5a_store_time_cols,
};
use super::super::w6_externs::{
    scope_part_at as sift_scope_part_at, scope_root_at as sift_scope_root_at,
};

#[allow(unused_imports)]
use super::*;

pub(crate) unsafe fn sift_f2b_open_object_pairs(
    o_ptr: *mut c_void,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe { (*o.p).pm = sift_f2s_object_pairs(o.p.cast()) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_probe_pairs(
    o_ptr: *mut c_void,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let mut pm =
        unsafe { sift_f2s_probe_pairs(o.heap, o.owner, o.cfg, o.snap, o.km, o.keys, o.nkeys) };
    if pm.is_null() {
        pm = unsafe { sift_f2s_load_pairs(o.heap, o.owner, o.cfg, o.snap, o.km, false) };
    }
    unsafe { (*o.p).pm = pm.cast() };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_key_unmoved(
    o_ptr: *mut c_void,
    key: u32,
    unmoved: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let e = unsafe { sift_f2s_entity(o.p) };
    let kv = unsafe { *o.keys.add(key as usize) };
    let mut r_buf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let r = unsafe { sift_scope_l2_find(&(*o.sc).meta, kv, &mut r_buf) };
    let mut ed: SiftScopeEditC = unsafe { core::mem::zeroed() };
    unsafe {
        sift_scope_overlay_classify(
            &(*o.sc).meta,
            r,
            kv,
            (&raw const e).cast(),
            (*o.sc).changed,
            ptr::null(),
            (*o.sc).nchanged,
            &mut ed,
        );
        *unmoved = ed.exact && ed.nadded == 0 && ed.nremoved == 0;
        sift_scope_edit_free(&mut ed);
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_drop_edits(o_ptr: *mut c_void) {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        (*o.sc).nchanged = 0;
        (*o.p).nchanged = 0;
    }
}

pub(crate) unsafe fn sift_f2b_open_dirty_keys(
    o_ptr: *mut c_void,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe {
        (*o.p).nkey_edits = sift_scope_dirty_fast(
            &(*o.sc).meta,
            (*o.p).pm.cast(),
            (*o.sc).changed,
            (*o.sc).nchanged,
            &mut (*o.p).key_edits,
        );
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_overlay(
    o_ptr: *mut c_void,
    decodes: *mut bool,
    _e: *mut SiftErrBuf,
) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    unsafe { *decodes = sift_f2s_overlay_open(o.p, o.plan, &(*o.sc).meta) };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_open_finish(o_ptr: *mut c_void, _e: *mut SiftErrBuf) -> SiftStatus {
    let o = unsafe { &mut *o_ptr.cast::<F2bScopeOpen>() };
    let p = unsafe { &mut *o.p };
    let m = unsafe { &(*o.sc).meta };
    if !p.added.is_null() {
        let a = unsafe { &*p.added.cast::<CScopeRowSetFull>() };
        unsafe { sift_pg_w5b_xs_add_added(u64::from(a.n), u64::from(a.nbufs + a.ncslabs)) };
    }
    if !o.live {
        unsafe { sift_f2s_stored_visibility(o.p, o.plan) };
    }
    p.meta_dual_excl = (m.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
    p.meta_excl_covered = (p.meta_dual_excl || (m.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0)
        && p.excl_leaf >= 0
        && p.excl_leaf == unsafe { sift_scope_null_filter_leaf(m) };
    p.need_summary_excl = p.excl_leaf >= 0 && !p.meta_excl_covered;
    p.any_dirty = p.need_summary_excl;
    for i in 0..p.n.max(0) as usize {
        let slot = unsafe { &mut *p.s.add(i) };
        slot.dirty = !slot.pruned
            && slot.part_gen != 0
            && (slot.d.dv_blk != INVALID_BLOCK_NUMBER || slot.unseen);
        p.any_dirty |= slot.dirty;
    }
    let sc = unsafe { &mut *o.sc };
    let cfg = unsafe { &*o.cfg };
    let cols = unsafe { (*(*o.store).schema).cols };
    sc.rel = o.rel;
    sc.cx = o.cx;
    sc.ord = o.ord;
    sc.snap = o.snap;
    sc.max_part_gen = sc.meta.hdr.max_part_gen;
    unsafe {
        let ent = sift_f2s_entity(o.p);
        let src = sift_f2s_source(o.p);
        ptr::copy_nonoverlapping(
            (&raw const ent).cast::<u8>(),
            (&raw mut sc.entity).cast::<u8>(),
            168,
        );
        ptr::copy_nonoverlapping(
            (&raw const src).cast::<u8>(),
            (&raw mut sc.source_arg).cast::<u8>(),
            64,
        );
    }
    sc.heap = o.heap;
    sc.member_leaf = cfg.member_leaf;
    sc.patched_leaves = p.patched_leaves;
    sc.dset_filter_meas = cfg.dset_filter_meas;
    sc.nrings = cfg.nrings;
    if cfg.nrings > 0 {
        sc.ring_col[0] = i32::from(unsafe { (*cols.add(cfg.time_leaf as usize)).attno });
    }
    for q in 1..(cfg.nrings.max(0) as usize).min(4) {
        sc.ring_col[q] = i32::from(unsafe { (*cols.add(cfg.ring_leaf[q - 1] as usize)).attno });
    }
    SiftStatus::Ok
}

pub(super) unsafe fn scope_abandon(
    o: &mut F2bScopeOpen,
    reason: *const c_char,
) -> *mut CScopeHandle {
    unsafe {
        sift_pg_w4_xs_fallback(reason);
        sift_f2s_close_reader(o.sc);
        let _ = sift_pg_mcxt_switch(o.old);
        let mut eb = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(o.cx.cast(), &mut eb);
        if o.heap != o.rel {
            sift_pg_w4_table_close_nolock(o.heap);
        }
    }
    ptr::null_mut()
}

/// Replaces `sift_f2s_scope_open` (`src/col/f2/scope/open.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_scope_open(
    storage_ptr: *const CSiftScopeStorage,
    ord: i32,
    snap: *mut c_void,
    excl_col: i32,
    live: bool,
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
    let mut store_raw = ptr::null_mut();
    unsafe {
        pg_rs_call(storage.base, |eb| {
            sift_pg_f2_store_open(storage.base, &mut store_raw, eb)
        })
    };
    let mut req = COpenRequest {
        measures,
        dim_mask,
        nkeys,
        live,
        distinct,
        complete_maps,
        dim_bins,
        retried: false,
    };
    loop {
        let mut o = F2bScopeOpen {
            storage: storage_ptr,
            ord,
            snap,
            excl_col,
            keys,
            nkeys,
            km,
            maps,
            span,
            complete_maps,
            live,
            rel: storage.base,
            owner: storage.summaries,
            heap: ptr::null_mut(),
            store: store_raw.cast(),
            cx: ptr::null_mut(),
            old: ptr::null_mut(),
            plan: ptr::null(),
            sref: ptr::null(),
            sc: ptr::null_mut(),
            cfg: ptr::null_mut(),
            p: ptr::null_mut(),
            words: ptr::null(),
            nwords: 0,
        };
        unsafe {
            let parent = sift_host_current_mcxt();
            pg_rs_call(o.rel, |eb| {
                let s1 = sift_pg_mcxt_create(
                    parent.cast(),
                    c"sift scope reader".as_ptr(),
                    false,
                    &mut o.cx,
                    eb,
                );
                if s1 != SiftStatus::Ok {
                    return s1;
                }
                let mut pl: *const c_void = ptr::null();
                let s2 = sift_pg_w5b_plan_hydrated_get(o.rel, o.cx, &mut pl, eb);
                if s2 != SiftStatus::Ok {
                    return s2;
                }
                o.plan = pl.cast();
                o.old = sift_pg_mcxt_switch(o.cx);
                o.sc = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    size_of::<CScopeHandle>(),
                    0,
                    true,
                    eb,
                )
                .cast();
                o.cfg = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    size_of::<CScopeCfgFull>(),
                    0,
                    false,
                    eb,
                )
                .cast();
                if o.sc.is_null() || o.cfg.is_null() {
                    return SiftStatus::ErrOom;
                }
                o.sref = sift_scope_storage_ref(o.storage.cast(), o.plan.cast(), o.ord);
                if sift_pg_store_is_table(o.store.cast()) {
                    o.heap = o.rel;
                    SiftStatus::Ok
                } else {
                    sift_pg_w4_table_open_fact(o.rel, &mut o.heap, eb)
                }
            });
        }
        let mut res = COpenResult {
            why: ptr::null(),
            missing: 0,
            state: 0,
        };
        unsafe {
            pg_rs_call(o.rel, |eb| {
                sift_rs_f2b_scope_open((&raw mut o).cast(), &req, &mut res, eb)
            })
        };
        if res.state == 0 {
            let _ = unsafe { sift_pg_mcxt_switch(o.old) };
            return o.sc;
        }
        if res.state == 1 {
            return unsafe { scope_abandon(&mut o, res.why) };
        }
        if res.state != 2 {
            unsafe {
                pg_rs_call(o.rel, |eb| {
                    sift_pg_w5b_open_stale_err(o.rel, o.ord, res.state, res.missing, eb)
                })
            };
        }
        let _ = unsafe { scope_abandon(&mut o, ptr::null()) };
        req.retried = true;
    }
}

/* ---- 2. Direct Rust callbacks for named_parts_ffi.rs ---- */

pub(crate) unsafe fn sift_f2b_np_plan_counts(
    plan_ptr: *const c_void,
    m_ptr: *const c_void,
    npartitions: *mut u32,
    ngens: *mut u32,
    nnamed: *mut u32,
) {
    let plan = unsafe { &*plan_ptr.cast::<CPlanSnapshot>() };
    let n: u32 = (0..plan.npartitions.max(0) as usize)
        .map(|k| unsafe { (*plan.partlists.add(k)).nparts as u32 })
        .sum();
    unsafe {
        *npartitions = plan.npartitions as u32;
        *ngens = n;
        *nnamed = (*m_ptr.cast::<SiftScopeMetaC>()).hdr.nparts;
    }
}

pub(crate) unsafe fn sift_f2b_np_fill_inputs(
    p_ptr: *const c_void,
    plan_ptr: *const c_void,
    m_ptr: *const c_void,
    partitions: *mut CPlanPartition,
    gens: *mut u64,
    named: *mut u64,
    time_dirty: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let plan = unsafe { &*plan_ptr.cast::<CPlanSnapshot>() };
    let m = unsafe { &*m_ptr.cast::<SiftScopeMetaC>() };
    let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
    unsafe { sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut _tc) };
    let time_slot = if tc0 == sc.time_leaf + 1 {
        0
    } else if tc1 == sc.time_leaf + 1 {
        1
    } else {
        -1
    };
    let mut dirty = sc.time_leaf < 0 || plan.tails.is_null();
    let mut n = 0usize;
    for k in 0..plan.npartitions.max(0) as usize {
        let has_cd = !plan.tails.is_null() && unsafe { (*plan.tails.add(k)).has_col_delta };
        if !dirty && has_cd {
            let cd_flags = unsafe { *(plan.tails.add(k).cast::<u8>().add(76).cast::<u16>()) };
            let bit = if time_slot == 0 {
                SIFT_CDLA_DIRTY_TIME0
            } else {
                SIFT_CDLA_DIRTY_TIME1
            };
            if time_slot < 0 || (cd_flags & bit) != 0 {
                dirty = true;
            }
        }
        let pl = unsafe { &*plan.partlists.add(k) };
        unsafe {
            *partitions.add(k) = CPlanPartition {
                part_id: (*plan.partitions.add(k)).part_id,
                nparts: pl.nparts as u32,
                has_col_delta: has_cd,
            };
            for j in 0..pl.nparts.max(0) as usize {
                *gens.add(n) = (*pl.parts.add(j)).part_gen;
                n += 1;
            }
        }
    }
    for i in 0..m.hdr.nparts {
        let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
        let ep = unsafe { sift_scope_part_at(m, i, &mut pe) };
        unsafe { *named.add(i as usize) = (*ep).part_gen };
    }
    unsafe { *time_dirty = dirty };
    SiftStatus::Ok
}

pub(crate) unsafe fn sift_f2b_np_pin(p: *mut c_void, err: *mut SiftErrBuf) -> SiftStatus {
    unsafe { sift_pg_w5b_bridge_pin(p.cast(), err) }
}

pub(crate) unsafe fn sift_f2b_np_lookup(
    p: *mut c_void,
    part_gen: u64,
    out_desc: *mut SiftPartDesc,
    old_descs: *mut SiftPartDesc,
    rec: *mut CBridgeRecord,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let r = unsafe { &mut *rec };
    unsafe {
        sift_pg_w5b_bridge_lookup(
            p.cast(),
            part_gen,
            out_desc,
            &mut r.part_id,
            old_descs,
            &mut r.nold,
            r.new_gens.as_mut_ptr(),
            r.new_sigs.as_mut_ptr(),
            &mut r.nnew,
            &mut r.found,
            err,
        )
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_np_deletes(
    p: *mut c_void,
    plan: *const c_void,
    retired_desc: *const SiftPartDesc,
    at: u32,
    index: u32,
    part_id: u64,
    sig: u64,
    dead: *mut CBridgeDeletes,
    ok: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let d = if !retired_desc.is_null() {
        retired_desc
    } else {
        unsafe {
            (*(*plan.cast::<CPlanSnapshot>()).partlists.add(at as usize))
                .parts
                .add(index as usize)
                .cast()
        }
    };
    unsafe { sift_pg_w5b_bridge_deletes(p.cast(), d, part_id, sig, dead, ok, err) }
}

pub(crate) unsafe fn sift_f2b_np_mark_replacements(
    p: *mut c_void,
    gens: *const u64,
    n: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w5b_bridge_mark_repl(p.cast(), gens, n, err) }
}

pub(crate) unsafe fn sift_f2b_np_mark_unnamed(
    p: *mut c_void,
    old_desc: *const SiftPartDesc,
    part_id: u64,
    dead_idx: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w5b_bridge_mark_unnamed(p.cast(), old_desc, part_id, dead_idx, err) }
}

pub(crate) unsafe fn sift_f2b_np_index_dead(
    tids: *const u64,
    n: i32,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { sift_pg_w5b_pdel_idx_build(tids, n, out, err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_np_skippable(
    p_ptr: *const c_void,
    meta_ptr: *const c_void,
    entry: u32,
    time_dirty: bool,
    mask_ready: *mut bool,
    can_prune: *mut bool,
    mask: *mut CScopeReadMask,
    ok: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &*p_ptr.cast::<CScopeParts>() };
    let meta = meta_ptr.cast::<SiftScopeMetaC>();
    let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
    let e = unsafe { sift_scope_part_at(meta, entry, &mut pe) };
    if !unsafe { *mask_ready } {
        unsafe {
            *mask_ready = true;
            *can_prune = !p.added_span.all && !time_dirty;
            if *can_prune {
                sift_scope_rmask_build(
                    meta,
                    p.fkeys,
                    p.nfkeys,
                    ptr::null(),
                    0,
                    ptr::null(),
                    &p.added_span,
                    mask.cast(),
                );
            }
        }
    }
    unsafe {
        *ok =
            *can_prune && !sift_rmask_want_span(mask.cast(), (*e).base_granule_idx, (*e).ngranules)
    };
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_np_add(
    p_ptr: *mut c_void,
    plan_ptr: *const c_void,
    meta_ptr: *const c_void,
    entry: u32,
    rdesc: *const SiftPartDesc,
    at: u32,
    index: u32,
    part_id: u64,
    dead_idx: *const c_void,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let meta = meta_ptr.cast::<SiftScopeMetaC>();
    let mut pe: SiftScopePartMapEntryC = unsafe { core::mem::zeroed() };
    let e = unsafe { sift_scope_part_at(meta, entry, &mut pe) };
    let pd = if !rdesc.is_null() {
        rdesc.cast()
    } else {
        unsafe {
            (*(*plan_ptr.cast::<CPlanSnapshot>())
                .partlists
                .add(at as usize))
            .parts
            .add(index as usize)
        }
    };
    unsafe {
        let sl = sift_f2s_parts_add(
            p_ptr.cast(),
            pd,
            part_id,
            (*e).base_granule_idx,
            (*e).ngranules,
        );
        (*sl).bridge_dead = dead_idx;
        (*sl).phys_first = sift_v3_part_phys_first_at(meta, entry);
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_f2b_np_finish(
    p_ptr: *mut c_void,
    missing: u64,
    skipped: bool,
    bridged: bool,
    pinned: bool,
    mask_want: *mut u64,
    dead: *mut CBridgeDeletes,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = unsafe { &mut *p_ptr.cast::<CScopeParts>() };
    if p.n > 1 {
        let sl = unsafe { slice::from_raw_parts_mut(p.s, p.n as usize) };
        sl.sort_by_key(|s| s.base);
    }
    unsafe {
        if !mask_want.is_null() {
            sift_host_free(mask_want.cast());
        }
        if missing != 0 && pinned {
            let rs = sift_pg_w5b_bridge_unpin(p_ptr.cast(), err);
            if rs != SiftStatus::Ok {
                return rs;
            }
        }
        *parts_field::<bool>(p_ptr.cast(), OFF_PARTS_SKIPPED_MISSING) = skipped;
        p.bridged = bridged;
        p.bridge_rows = (*dead).n;
        if !(*dead).tids.is_null() {
            sift_host_free((*dead).tids.cast());
        }
    }
    SiftStatus::Ok
}
