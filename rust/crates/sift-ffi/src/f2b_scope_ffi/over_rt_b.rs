//! Pure-Rust snapshot overlay rowset, unnamed-part/slab ingestion, and
//! partition pruning runtime (replaces 100% of `src/col/f2/scope/over.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::super::pg_host::sift_pg_w4_xs_fallback;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_PART_EXT_REMOTE, SIFT_ZONE_NONE};
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::{sift_host_alloc, sift_host_free, sift_host_realloc};
use crate::f2a_cube_ffi::abi::{SiftScopeCubeAccC, SiftScopeMetaC, SiftScopeReadMaskC};
use crate::f2a_cube_ffi::cube::sift_scube_free;
use crate::f2a_cube_ffi::mask::sift_rmask_want_span;
use crate::f2d_storage_ffi::abi_structs::CSiftPartDesc;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::cfg_structs::{CRowBuf, CScopeCfgFull, base_measures_of, sift_pg_store_is_table};
use super::super::delta_api::{
    sift_f2s_added_keyset, sift_f2s_keys_mask, sift_f2s_px_may_hit, sift_f2s_rowset_index,
    sift_f2s_rowset_run_sink, sift_f2s_rowset_sink, sift_f2s_sink_one, sift_f2s_slot_pending,
};
use super::super::delta_rt::sift_pg_mcxt_of;
use super::super::dims_decode_rt::sift_f2s_dim_slab;
use super::super::ent_rt::{sift_f2s_decode_cols, sift_f2s_owns, sift_f2s_owns_any};
use super::super::list_decode_rt::{
    sift_f2s_leaf_path_exact, sift_f2s_list_part_exact, sift_f2s_list_slab,
};
use super::super::map_rows_ffi::sift_f2s_map_slab;
use super::super::mem_repl_rt::sift_f2s_replacements;
use super::super::over_core::{CSiftMeasMask, sift_f2s_pend_need_mask, span_empty};
use super::super::over_delta_rt::{
    sift_f2s_added_part_cached, sift_f2s_added_slab_cached, sift_f2s_cache_added_part,
    sift_f2s_slab_meas_null,
};
use super::super::over_exec_ffi::{
    sift_rs_f2b_added_months, sift_rs_f2b_filter_added_granule, sift_rs_f2b_key_runs,
    sift_rs_f2b_live_granule_rows, sift_rs_f2b_overlay_rows, sift_rs_f2b_rowset_run_of,
    sift_rs_f2b_slab_bounds_meets_span, sift_rs_f2b_slab_row_in_span,
    sift_rs_f2b_span_meets_scaled,
};
use super::super::over_rowset_ffi::{
    sift_rs_f2b_entry_meets_span, sift_rs_f2b_rowset_finish_cols, sift_rs_f2b_rowset_put_rows,
    sift_rs_f2b_rowset_room,
};
use super::super::pg_leaf::sift_pg_mcxt_switch;
use super::super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::super::scope_caches::CSiftScopeSpan;
use super::super::scope_cfg_api::{
    sift_f2s_map_part_exact, sift_f2s_maps_slot_complete, sift_f2s_predicate_slab,
};
use super::super::scope_ops_api::{sift_f2s_mem_hold, sift_f2s_mem_release, sift_f2s_mem_slab};
use super::super::scope_structs::{CScopeParts, CScopeSlot};
use super::super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_parts_visibility_begin, sift_f2s_slot_gdir,
    sift_f2s_slot_gran_map, sift_f2s_slot_phys, sift_f2s_slot_zone,
};
use super::super::slot_rt::{
    sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put, sift_f2s_slot_leaf_exact,
};
use super::super::store_structs::{CGenMap, CManifestRead, CSiftPart, sift_pg_meta_map};
use super::super::w5a_structs::{
    CPlanSnapshot, CScopeRowSetFull, CScopeRowsFull, CScopeSlotFull, OFF_PARTS_LIST_MEAS,
    OFF_PARTS_LIVE_OVERLAY, OFF_PARTS_NEED_COMPLETE_MAPS, OFF_PARTS_PX_BUILT, OFF_PARTS_PX_PART,
    OFF_PARTS_READ_SLAB, OFF_PARTS_XC, parts_field, reset_parts_gcx, scale_time_i64,
    sift_pg_phase_visit_w5a, sift_pg_w5a_bridge_is_replacement, sift_pg_w5a_bridge_unnamed,
    sift_pg_w5a_cdi_gran_remaps, sift_pg_w5a_cdi_read_tids, sift_pg_w5a_col_map_info,
    sift_pg_w5a_entry_overlaps, sift_pg_w5a_l0_bounds_wanted, sift_pg_w5a_part_open_desc,
    sift_pg_w5a_part_overlaps, sift_pg_w5a_part_read_section, sift_pg_w5a_part_read_vers,
    sift_pg_w5a_pdel_idx_chain, sift_pg_w5a_pdel_idx_has, sift_pg_w5a_pdel_may_hit_part,
    sift_pg_w5a_pending_dead_head, sift_pg_w5a_seg_corrupt, sift_pg_w5a_store_f2_rel,
    sift_pg_w5a_store_time_cols, sift_pg_w5a_tier_host_prime,
    sift_pg_w5a_vis_granule_inserts_settled, sift_pg_w5a_vis_inserted_cached, slot_part_open,
};

#[allow(unused_imports)]
use super::*;

pub(super) unsafe fn added_part_granule(
    a_ptr: *mut CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    checked: &mut bool,
) -> bool {
    let gr = SIFT_GRANULE_ROWS;
    let mut live = [0u16; 8192];
    let mut rows = [0u16; 8192];
    let mut gone: *const u16 = ptr::null();
    let ngone = unsafe { sift_f2s_granule_excl(p_ptr, s_ptr, g, &mut gone) };
    let nlive = if ngone > 0 {
        let nrows = unsafe { (*sift_f2s_slot_gdir(p_ptr, s_ptr).add(g as usize)).nrows };
        unsafe { sift_rs_f2b_live_granule_rows(u32::from(nrows), gone, ngone, live.as_mut_ptr()) }
    } else {
        0
    };
    if ngone > 0 && nlive == 0 {
        return true;
    }
    let mut gcx: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            gcx = match reset_parts_gcx(p_ptr, eb) {
                Ok(c) => c,
                Err(st) => return st,
            };
            SiftStatus::Ok
        });
    }
    let old = unsafe { sift_pg_mcxt_switch(gcx) };
    let mut r: CScopeRowsFull = unsafe { core::mem::zeroed() };
    unsafe {
        sift_f2s_decode_cols(
            p_ptr,
            s_ptr,
            g,
            if ngone > 0 {
                live.as_ptr()
            } else {
                ptr::null()
            },
            nlive,
            SIFT_F2S_NEED_MEMBER,
            &mut r,
        );
    }
    let mut members: *mut i64 = ptr::null_mut();
    let mut n = 0u32;
    let only_keys = !unsafe { (*a_ptr).only_keys }.is_null();
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            members = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                (r.n.max(1) as usize) * 8,
                0,
                false,
                eb,
            )
            .cast();
            if members.is_null() {
                return SiftStatus::ErrOom;
            }
            sift_rs_f2b_filter_added_granule(
                r.member,
                r.member_null,
                r.excluded.cast(),
                if ngone > 0 {
                    live.as_ptr()
                } else {
                    ptr::null()
                },
                r.n,
                only_keys,
                Some(over_owns_any_cb),
                p_ptr.cast(),
                members,
                rows.as_mut_ptr(),
                &mut n,
                eb,
            )
        });
        let _ = sift_pg_mcxt_switch(old);
    }
    if n == 0 {
        return true;
    }
    if !*checked && !unsafe { slot_paths_exact(p_ptr, s_ptr) } {
        return false;
    }
    *checked = true;
    let _ = unsafe { sift_pg_mcxt_switch((*p_ptr).gcx) };
    let sc = unsafe { &*(*p_ptr).sc.cast::<CScopeCfgFull>() };
    let mut selected: CScopeRowsFull = unsafe { core::mem::zeroed() };
    selected.want_extra = if unsafe { (*a_ptr).want_rings } && sc.nrings > 1 {
        ((1u32 << (sc.nrings - 1)) - 1) as u8
    } else {
        0
    };
    unsafe {
        sift_f2s_decode_cols(
            p_ptr,
            s_ptr,
            g,
            rows.as_ptr(),
            n,
            SIFT_F2S_NEED_ALL & !SIFT_F2S_NEED_MEMBER,
            &mut selected,
        );
        selected.member = members;
        let mut mn: *mut u8 = ptr::null_mut();
        pg_rs_call((*p_ptr).rel, |eb| {
            mn = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                n.max(1) as usize,
                0,
                true,
                eb,
            )
            .cast();
            if mn.is_null() {
                SiftStatus::ErrOom
            } else {
                SiftStatus::Ok
            }
        });
        selected.member_null = mn;
        let _ = sift_pg_mcxt_switch(old);
        sift_f2s_rowset_room(a_ptr, n);
        sift_rs_f2b_rowset_put_rows(
            a_ptr.cast(),
            (&raw const selected).cast(),
            rows.as_ptr(),
            n,
            0,
            0,
            sc.nrings.max(0) as u32,
            sc.shape.ndims,
            sc.shape.nmeas,
        );
    }
    let _ = gr;
    true
}

pub(super) unsafe fn add_unnamed_slot(
    p_ptr: *mut CScopeParts,
    d: *const CSiftPartDesc,
    part_id: u64,
    dead: *const c_void,
) {
    let mut part: *mut c_void = ptr::null_mut();
    let ng = if unsafe { (*d).ngranules } == 0 {
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_part_open_desc((*p_ptr).rel, d, part_id as u32, &mut part, eb)
            })
        };
        unsafe { (*part.cast::<CSiftPart>()).hdr.ngranules }
    } else {
        unsafe { (*d).ngranules }
    };
    if ng == 0 {
        return;
    }
    let p = unsafe { &mut *p_ptr };
    if p.n + p.nadd == p.cap {
        let nc = (p.cap * 2).max(16);
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let ns = sift_host_realloc(
                    p.s.cast(),
                    ptr::null_mut(),
                    (nc as usize) * size_of::<CScopeSlot>(),
                    eb,
                );
                if ns.is_null() {
                    return SiftStatus::ErrOom;
                }
                p.s = ns.cast();
                p.cap = nc;
                SiftStatus::Ok
            });
        }
    }
    let sl = unsafe { p.s.add((p.n + p.nadd) as usize) };
    p.nadd += 1;
    unsafe {
        ptr::write_bytes(sl, 0, 1);
        (*sl).part_gen = (*d).part_gen;
        (*sl).part_id = part_id;
        (*sl).d = *d;
        (*sl).ng = ng;
        (*sl).part = part;
        (*sl).bridge_dead = dead;
    }
}

/// Replaces `sift_f2s_overlay_open` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_overlay_open(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
    m_ptr: *const SiftScopeMetaC,
) -> bool {
    let plan = unsafe { &*plan_ptr };
    let mr = CManifestRead {
        entries: plan.partitions.cast_mut(),
        n: plan.npartitions,
        _pad: 0,
        version: plan.manifest_version,
        _rest: 0,
    };
    let cap = unsafe { sift_f2s_overlay_cap(p_ptr) };
    unsafe {
        *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_OVERLAY) = true;
        sift_f2s_parts_visibility_begin(p_ptr, plan_ptr);
    }
    // add_unnamed_parts
    let mut named = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            sift_pg_meta_map(m_ptr.cast(), &mut named, eb)
        })
    };
    for k in 0..plan.npartitions.max(0) as usize {
        let pl = unsafe { &*plan.partlists.add(k) };
        let pid = unsafe { (*plan.partitions.add(k)).part_id };
        for j in 0..pl.nparts.max(0) as usize {
            let pd = unsafe { pl.parts.add(j) };
            let mut at = 0u32;
            if !unsafe { sift_f2s_gen_map_find(&named, (*pd).part_gen, &mut at) }
                && !unsafe { sift_pg_w5a_bridge_is_replacement(p_ptr, (*pd).part_gen) }
            {
                unsafe { add_unnamed_slot(p_ptr, pd, pid, ptr::null()) };
            }
        }
    }
    let mut nbu = 0u32;
    let bu = unsafe { sift_pg_w5a_bridge_unnamed(p_ptr, &mut nbu) };
    for i in 0..nbu as usize {
        let b = unsafe { &*bu.add(i) };
        if !unsafe { sift_pg_w5a_bridge_is_replacement(p_ptr, b.desc.part_gen) } {
            unsafe { add_unnamed_slot(p_ptr, &b.desc, b.part_id, b.dead) };
        }
    }
    // load_partitions
    unsafe { sift_pg_phase_visit_w5a(12) };
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
    unsafe { sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut _tc) };
    let mut f_buf = [0u64; 39];
    unsafe { sift_pg_w5a_store_f2_rel(p.store.cast(), f_buf.as_mut_ptr().cast()) };
    let mut ks = [0u64; 227];
    let mut ks_empty = false;
    let use_ks = unsafe {
        sift_f2s_added_keyset(
            p_ptr.cast(),
            (&raw const mr).cast(),
            f_buf.as_ptr().cast(),
            ks.as_mut_ptr().cast(),
            &mut ks_empty,
        )
    };
    let have_mask = p.nfkeys > 0
        && p.nchanged == 0
        && !m_ptr.is_null()
        && (p.bridge_rows != 0
            || unsafe { sift_f2s_pend_need_mask(p_ptr.cast(), (&raw const mr).cast()) });
    let mr_n = mr.n.max(0) as usize;
    let mut wanted = vec![!have_mask; mr_n.max(1)];
    let mut part_at = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    unsafe {
        let rs_arr = {
            let mut ptr_r: *mut bool = ptr::null_mut();
            pg_rs_call(p.rel, |eb| {
                ptr_r = sift_host_alloc(ptr::null_mut(), ptr::null_mut(), mr_n.max(1), 0, true, eb)
                    .cast();
                if ptr_r.is_null() {
                    SiftStatus::ErrOom
                } else {
                    SiftStatus::Ok
                }
            });
            ptr_r
        };
        *parts_field::<*mut bool>(p_ptr, OFF_PARTS_READ_SLAB) = rs_arr;
        sift_f2s_gen_map_init(&mut part_at, mr_n as u32);
        for k in 0..mr_n {
            sift_f2s_gen_map_put(&mut part_at, (*mr.entries.add(k)).part_id + 1, k as u32);
        }
    }
    let mask = if have_mask {
        let mk = unsafe { sift_f2s_keys_mask(p_ptr.cast(), &p.added_span) };
        for i in 0..(p.n + p.nadd) as usize {
            let sl = unsafe { &*p.s.add(i) };
            let mut k = 0u32;
            if unsafe { sift_f2s_gen_map_find(&part_at, sl.part_id + 1, &mut k) }
                && (i >= p.n as usize || unsafe { sift_rmask_want_span(mk.cast(), sl.base, sl.ng) })
            {
                wanted[k as usize] = true;
            }
        }
        mk
    } else {
        ptr::null()
    };
    let read_slab = unsafe { *parts_field::<*mut bool>(p_ptr, OFF_PARTS_READ_SLAB) };
    let px_part = unsafe { *parts_field::<*mut *const c_void>(p_ptr, OFF_PARTS_PX_PART) };
    let px_built = unsafe { *parts_field::<*mut bool>(p_ptr, OFF_PARTS_PX_BUILT) };
    let (mut npend, mut eligible, mut rows, mut ok) = (u64::from(p.bridge_rows), 0u64, 0u64, true);
    for k in 0..mr_n {
        if !ok {
            break;
        }
        let e = unsafe { &*mr.entries.add(k) };
        let tail = unsafe { &*p.tails.add(k) };
        let keys_ok = !span_empty(p.added_span)
            && !ks_empty
            && (!use_ks || unsafe { sift_pg_w5a_entry_overlaps(e, ks.as_ptr().cast()) });
        let sl_ok = keys_ok
            && unsafe {
                sift_pg_w5a_l0_bounds_wanted(
                    p.store.cast(),
                    tail,
                    if use_ks {
                        ks.as_ptr().cast()
                    } else {
                        ptr::null()
                    },
                )
            }
            && sift_rs_f2b_slab_bounds_meets_span(
                p.added_span,
                sc.time_leaf,
                sc.time_unit,
                tc0 as i16,
                tc1 as i16,
                tail.l0_bounds.flags,
                SIFT_L0B_HAS_TIME0,
                SIFT_L0B_HAS_TIME1,
                tail.l0_bounds.time_min[0],
                tail.l0_bounds.time_max[0],
                tail.l0_bounds.time_min[1],
                tail.l0_bounds.time_max[1],
            );
        unsafe { *read_slab.add(k) = sl_ok };
        let cd_flags = unsafe { *(p.tails.add(k).cast::<u8>().add(76).cast::<u16>()) };
        wanted[k] = keys_ok
            && (wanted[k] || tail.has_col_delta)
            && sift_rs_f2b_entry_meets_span(
                p.added_span,
                sc.time_leaf,
                sc.time_unit,
                tc0 as i16,
                tc1 as i16,
                e.flags,
                SIFT_PARTENTRY_HAS_TIME0,
                SIFT_PARTENTRY_HAS_TIME1,
                SIFT_CDLA_DIRTY_TIME0,
                SIFT_CDLA_DIRTY_TIME1,
                e.time_min[0],
                e.time_max[0],
                e.time_min[1],
                e.time_max[1],
                tail.has_col_delta,
                u32::from(cd_flags),
            );
        if !wanted[k] && !sl_ok {
            continue;
        }
        let (mut dead, mut ndead) = (ptr::null_mut::<u64>(), 0i32);
        let mut idx: *const c_void = ptr::null();
        unsafe {
            pg_rs_call(p.rel, |eb| {
                let rs = sift_pg_w5a_pending_dead_head(
                    p.rel,
                    e.part_id,
                    tail.pd_head,
                    p.snap,
                    &mut dead,
                    &mut ndead,
                    eb,
                );
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let rs = sift_pg_w5a_pdel_idx_chain(dead, ndead, &mut idx, eb);
                if !dead.is_null() {
                    sift_host_free(dead.cast());
                }
                rs
            });
            *px_part.add(k) = idx;
            *px_built.add(k) = true;
        }
        npend += ndead.max(0) as u64;
        ok = npend <= cap;
    }
    for i in 0..(p.n + p.nadd) as usize {
        if !ok {
            break;
        }
        let s_ptr = unsafe { p.s.add(i) };
        let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
        let settled = unsafe { sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin) };
        let mut k = 0u32;
        if !unsafe { sift_f2s_gen_map_find(&part_at, s.part_id + 1, &mut k) } {
            s.partition = -1;
            continue;
        }
        let ku = k as usize;
        s.partition = k as i32;
        s.pruned = !wanted[ku]
            || (use_ks && !unsafe { sift_pg_w5a_part_overlaps(&s.d, ks.as_ptr().cast()) });
        if s.pruned {
            continue;
        }
        eligible += s.d.nrows;
        let px_p = unsafe { *px_part.add(ku) };
        let pending_hits = !px_p.is_null()
            && (unsafe { (*p.tails.add(ku)).has_col_delta }
                || unsafe { sift_pg_w5a_pdel_may_hit_part(px_p, &s.d) });
        let px_hits = pending_hits || !s.bridge_dead.is_null();
        s.px = unsafe {
            sift_f2s_slot_pending(
                p_ptr.cast(),
                s_ptr.cast(),
                if pending_hits {
                    px_p.cast()
                } else {
                    ptr::null()
                },
            )
            .cast()
        };
        if i >= p.n as usize {
            s.unseen = px_hits || !settled;
            rows += s.d.nrows;
        } else if !settled
            && (!have_mask || unsafe { sift_rmask_want_span(mask.cast(), s.base, s.ng) })
        {
            let budget = cap.saturating_sub(rows);
            let dir = unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr) };
            let part = unsafe { slot_part_open(p_ptr, s_ptr) };
            let xc = unsafe { parts_field::<c_void>(p_ptr, OFF_PARTS_XC) };
            let mut unseen = 0u64;
            for off in 0..s.ng {
                if unseen > budget {
                    break;
                }
                let g = s.phys_first + off;
                if unsafe {
                    sift_pg_w5a_vis_granule_inserts_settled(&s.d, dir.add(g as usize), xmin)
                } {
                    continue;
                }
                let mut vers: *mut [u32; 2] = ptr::null_mut();
                unsafe {
                    pg_rs_call(p.rel, |eb| {
                        let gcx = match reset_parts_gcx(p_ptr, eb) {
                            Ok(c) => c,
                            Err(st) => return st,
                        };
                        let old = sift_pg_mcxt_switch(gcx);
                        let rs = sift_pg_w5a_part_read_vers(p.rel, part, dir, g, &mut vers, eb);
                        let _ = sift_pg_mcxt_switch(old);
                        rs
                    });
                }
                for r in 0..usize::from(unsafe { (*dir.add(g as usize)).nrows }) {
                    if unseen > budget {
                        break;
                    }
                    let v = unsafe { *vers.add(r) };
                    if !unsafe { sift_pg_w5a_vis_inserted_cached(xc, v[0], v[1]) } {
                        unseen += 1;
                    }
                }
            }
            rows += unseen;
            s.unseen = px_hits || unseen > 0;
        } else {
            s.unseen = px_hits;
        }
        ok = rows <= cap;
    }
    if !ok {
        unsafe { sift_pg_w4_xs_fallback(c"overlay row limit exceeded".as_ptr()) };
        return false;
    }
    if !unsafe { sift_f2s_replacements(p_ptr, cap, eligible) } {
        return false;
    }
    // part_paths_exact
    let list_meas = unsafe { *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS) };
    if p.path_meas.any()
        || p.map_meas.any()
        || list_meas.any()
        || (p.excl_leaf >= 0 && unsafe { sift_pg_store_is_table(p.store) })
    {
        let all_sp = CSiftScopeSpan {
            lo: 0,
            hi: 0,
            all: true,
            hi_open: false,
            pad: [0; 6],
        };
        let none: SiftScopeReadMaskC = unsafe { core::mem::zeroed() };
        let pm_mask = if p.nfkeys != 0 {
            unsafe { sift_f2s_keys_mask(p_ptr.cast(), &all_sp).cast() }
        } else {
            &raw const none
        };
        for i in 0..p.n.max(0) as usize {
            if i % SIFT_TIER_FETCH_BATCH == 0 {
                unsafe {
                    sift_f2s_prime_slots(
                        p_ptr,
                        i as i32,
                        (i + SIFT_TIER_FETCH_BATCH).min(p.n as usize) as i32,
                        pm_mask,
                        false,
                    )
                };
            }
            let sl = unsafe { p.s.add(i) };
            if !unsafe { (*sl).pruned }
                && unsafe { (*sl).part_gen } != 0
                && unsafe { sift_rmask_want_span(pm_mask, (*sl).base, (*sl).ng) }
                && !unsafe { slot_paths_exact(p_ptr, sl) }
            {
                return false;
            }
        }
    }
    // added_open
    let p_cx = unsafe { sift_pg_mcxt_of(p_ptr.cast()) };
    let old = unsafe { sift_pg_mcxt_switch(p_cx) };
    let mut a = p.added.cast::<CScopeRowSetFull>();
    let mut aok = true;
    if p.nadd > 0 {
        if a.is_null() {
            a = unsafe { sift_f2s_rowset_new(p_ptr, true) };
        }
        for i in p.n..(p.n + p.nadd) {
            let iu = i as usize;
            let sl = unsafe { p.s.add(iu) };
            if unsafe { (*sl).pruned } {
                continue;
            }
            unsafe { super::super::w5a_structs::sift_pg_w5a_xs_add(1, 1) };
            let mut key: super::super::hot_cache_ffi::CSiftSlabCacheKey =
                unsafe { core::mem::zeroed() };
            let first = unsafe { (*a).n };
            if unsafe { sift_f2s_added_part_cached(a, p_ptr, i, &mut key) } {
                continue;
            }
            if ((i - p.n) as usize) % SIFT_TIER_FETCH_BATCH == 0 {
                unsafe {
                    sift_f2s_prime_slots(
                        p_ptr,
                        i,
                        (p.n + p.nadd).min(i + SIFT_TIER_FETCH_BATCH as i32),
                        ptr::null(),
                        false,
                    )
                };
            }
            let mut checked = false;
            for g in 0..unsafe { (*sl).ng } {
                let in_sp = if p.added_span.all || sc.time_leaf < 0 {
                    true
                } else {
                    let z = unsafe { sift_f2s_slot_zone(p_ptr, sl, sc.time_leaf, g) };
                    (z.flags & SIFT_ZONE_NONE) == 0
                        && sift_rs_f2b_span_meets_scaled(p.added_span, z.min, z.max, sc.time_unit)
                };
                if !in_sp {
                    continue;
                }
                unsafe {
                    (*a).cur_slot = i;
                    (*a).cur_g = g;
                }
                if !unsafe { added_part_granule(a, p_ptr, sl, g, &mut checked) } {
                    aok = false;
                    break;
                }
            }
            if !aok {
                break;
            }
            if key.part_gen != 0 {
                unsafe { sift_f2s_cache_added_part(a, p_ptr, sl, &key, first) };
            }
        }
    }
    for k in 0..mr_n {
        if !aok {
            break;
        }
        if !unsafe { *read_slab.add(k) } {
            continue;
        }
        aok = unsafe {
            sift_f2s_added_slab_cached(
                &mut a,
                p_ptr,
                mr.entries.add(k),
                p.tails.add(k),
                *px_part.add(k),
                p_cx,
                &mut rows,
                cap,
            )
        };
    }
    if aok && !a.is_null() && unsafe { (*a).n } > 0 {
        unsafe { sift_f2s_rowset_finish(p_ptr, a) };
    }
    let _ = unsafe { sift_pg_mcxt_switch(old) };
    unsafe {
        (*p_ptr).added = if aok && !a.is_null() && (*a).n > 0 {
            a.cast()
        } else {
            ptr::null_mut()
        }
    };
    aok
}
