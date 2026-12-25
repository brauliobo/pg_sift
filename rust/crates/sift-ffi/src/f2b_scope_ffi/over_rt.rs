//! Pure-Rust snapshot overlay rowset, unnamed-part/slab ingestion, and
//! partition pruning runtime (replaces 100% of `src/col/f2/scope/over.c`).

#![allow(unused_imports)]
#![allow(private_interfaces)]

use super::pg_host::sift_pg_w4_xs_fallback;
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

use super::cfg_structs::{CRowBuf, CScopeCfgFull, base_measures_of, sift_pg_store_is_table};
use super::delta_api::{
    sift_f2s_added_keyset, sift_f2s_keys_mask, sift_f2s_px_may_hit, sift_f2s_rowset_index,
    sift_f2s_rowset_run_sink, sift_f2s_rowset_sink, sift_f2s_sink_one, sift_f2s_slot_pending,
};
use super::delta_rt::sift_pg_mcxt_of;
use super::dims_decode_rt::sift_f2s_dim_slab;
use super::ent_rt::{sift_f2s_decode_cols, sift_f2s_owns, sift_f2s_owns_any};
use super::list_decode_rt::{
    sift_f2s_leaf_path_exact, sift_f2s_list_part_exact, sift_f2s_list_slab,
};
use super::map_rows_ffi::sift_f2s_map_slab;
use super::mem_repl_rt::sift_f2s_replacements;
use super::over_core::{CSiftMeasMask, sift_f2s_pend_need_mask, span_empty};
use super::over_delta_rt::{
    sift_f2s_added_part_cached, sift_f2s_added_slab_cached, sift_f2s_cache_added_part,
    sift_f2s_slab_meas_null,
};
use super::over_exec_ffi::{
    sift_rs_f2b_added_months, sift_rs_f2b_filter_added_granule, sift_rs_f2b_key_runs,
    sift_rs_f2b_live_granule_rows, sift_rs_f2b_overlay_rows, sift_rs_f2b_rowset_run_of,
    sift_rs_f2b_slab_bounds_meets_span, sift_rs_f2b_slab_row_in_span,
    sift_rs_f2b_span_meets_scaled,
};
use super::over_rowset_ffi::{
    sift_rs_f2b_entry_meets_span, sift_rs_f2b_rowset_finish_cols, sift_rs_f2b_rowset_put_rows,
    sift_rs_f2b_rowset_room,
};
use super::pg_leaf::sift_pg_mcxt_switch;
use super::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use super::scope_caches::CSiftScopeSpan;
use super::scope_cfg_api::{
    sift_f2s_map_part_exact, sift_f2s_maps_slot_complete, sift_f2s_predicate_slab,
};
use super::scope_ops_api::{sift_f2s_mem_hold, sift_f2s_mem_release, sift_f2s_mem_slab};
use super::scope_structs::{CScopeParts, CScopeSlot};
use super::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_parts_visibility_begin, sift_f2s_slot_gdir,
    sift_f2s_slot_gran_map, sift_f2s_slot_phys, sift_f2s_slot_zone,
};
use super::slot_rt::{
    sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put, sift_f2s_slot_leaf_exact,
};
use super::store_structs::{CGenMap, CManifestRead, CSiftPart, sift_pg_meta_map};
use super::w5a_structs::{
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
#[path = "over_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) const ROWSET_FIRST_CAP: u32 = 256;
pub(super) const SEC_TID_INDEX: u16 = 257;
pub(super) const SIFT_F2S_NEED_MEMBER: u32 = 1;
pub(super) const SIFT_F2S_NEED_ALL: u32 = 0x0f;
pub(super) const SIFT_TIER_FETCH_BATCH: usize = 8;
pub(super) const SIFT_CMAP_DIRECT: i32 = 0;
pub(super) const SIFT_L0B_HAS_TIME0: u32 = 4;
pub(super) const SIFT_L0B_HAS_TIME1: u32 = 8;
pub(super) const SIFT_PARTENTRY_HAS_TIME0: u32 = 4;
pub(super) const SIFT_PARTENTRY_HAS_TIME1: u32 = 8;
pub(super) const SIFT_CDLA_DIRTY_TIME0: u32 = 1;
pub(super) const SIFT_CDLA_DIRTY_TIME1: u32 = 2;

use super::build_rt::sift_f2s_parts_rows;

pub(super) unsafe fn slot_tix(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> *mut [u8; 24] {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if s.tix.is_null() {
        let part = unsafe { slot_part_open(p_ptr, s_ptr) };
        let old = unsafe { sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast())) };
        let (mut raw, mut len) = (ptr::null_mut::<c_void>(), 0u64);
        unsafe {
            pg_rs_call((*p_ptr).rel, |eb| {
                let rs = sift_pg_w5a_part_read_section(
                    (*p_ptr).rel,
                    part,
                    SEC_TID_INDEX,
                    &mut raw,
                    &mut len,
                    eb,
                );
                let _ = sift_pg_mcxt_switch(old);
                if rs != SiftStatus::Ok {
                    return rs;
                }
                let phdr = &(*part.cast::<CSiftPart>()).hdr;
                if raw.is_null() || len != u64::from(phdr.ngranules) * 24 {
                    return sift_pg_w5a_seg_corrupt(
                        (*p_ptr).rel,
                        phdr.part_gen,
                        c"The part has no usable TID index.".as_ptr(),
                        eb,
                    );
                }
                SiftStatus::Ok
            });
        }
        s.tix = raw;
    }
    s.tix.cast()
}

pub(super) unsafe fn slot_px(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> *const c_void {
    let s = unsafe { &mut *s_ptr.cast::<CScopeSlotFull>() };
    if !s.px_lazy {
        return s.px;
    }
    let p = unsafe { &*p_ptr };
    let entries = p
        .mr_entries
        .cast::<crate::f2d_storage_ffi::abi_structs::CSiftPartitionEntry>();
    let px_part = unsafe { *parts_field::<*mut *const c_void>(p_ptr, OFF_PARTS_PX_PART) };
    let px_built = unsafe { *parts_field::<*mut bool>(p_ptr, OFF_PARTS_PX_BUILT) };
    for k in 0..p.mr_n.max(0) as usize {
        if unsafe { (*entries.add(k)).part_id } != s.part_id {
            continue;
        }
        if !unsafe { *px_built.add(k) } {
            let (mut dead, mut ndead) = (ptr::null_mut::<u64>(), 0i32);
            let mut idx: *const c_void = ptr::null();
            unsafe {
                pg_rs_call(p.rel, |eb| {
                    let rs = sift_pg_w5a_pending_dead_head(
                        p.rel,
                        s.part_id,
                        (*p.tails.add(k)).pd_head,
                        p.snap,
                        &mut dead,
                        &mut ndead,
                        eb,
                    );
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                    let old = sift_pg_mcxt_switch(sift_pg_mcxt_of(p_ptr.cast()));
                    let rs = sift_pg_w5a_pdel_idx_chain(dead, ndead, &mut idx, eb);
                    let _ = sift_pg_mcxt_switch(old);
                    if !dead.is_null() {
                        sift_host_free(dead.cast());
                    }
                    rs
                });
                *px_part.add(k) = idx;
                *px_built.add(k) = true;
            }
        }
        s.px = unsafe {
            sift_f2s_slot_pending(p_ptr.cast(), s_ptr.cast(), (*px_part.add(k)).cast()).cast()
        };
    }
    s.px_lazy = false;
    s.px
}

/// Replaces `sift_f2s_unseen_rows` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_unseen_rows(
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    rows: *mut u16,
    n: u32,
) -> u32 {
    let s = unsafe { &*s_ptr.cast::<CScopeSlotFull>() };
    if !s.unseen {
        return n;
    }
    let _ = unsafe { slot_px(p_ptr, s_ptr) };
    let p = unsafe { &*p_ptr };
    let dir = unsafe { sift_f2s_slot_gdir(p_ptr, s_ptr) };
    let part = unsafe { slot_part_open(p_ptr, s_ptr) };
    let xmin = unsafe { sift_pg_vis_snap_xmin(p.snap) };
    let mut tids: *mut u64 = ptr::null_mut();
    let mut vers: *mut [u32; 2] = ptr::null_mut();
    let px = unsafe { (*s_ptr.cast::<CScopeSlotFull>()).px };
    unsafe {
        pg_rs_call(p.rel, |eb| {
            if !px.is_null() {
                let gm = sift_f2s_slot_gran_map(p_ptr, s_ptr, g);
                let hit = sift_pg_w5a_cdi_gran_remaps(gm)
                    || sift_f2s_px_may_hit(
                        p_ptr.cast(),
                        s_ptr.cast(),
                        g,
                        slot_tix(p_ptr, s_ptr).add(g as usize).cast(),
                    );
                if hit {
                    let rs = sift_pg_w5a_cdi_read_tids(p.rel, part, dir, g, gm, &mut tids, eb);
                    if rs != SiftStatus::Ok {
                        return rs;
                    }
                }
            }
            if !sift_pg_w5a_vis_granule_inserts_settled(&s.d, dir.add(g as usize), xmin) {
                return sift_pg_w5a_part_read_vers(p.rel, part, dir, g, &mut vers, eb);
            }
            SiftStatus::Ok
        });
    }
    if tids.is_null() && vers.is_null() {
        return n;
    }
    let nr = u32::from(unsafe { (*dir.add(g as usize)).nrows });
    let xc = unsafe { parts_field::<c_void>(p_ptr, OFF_PARTS_XC) };
    let mut own = Vec::with_capacity(nr as usize);
    for r in 0..nr as usize {
        let hit_del = !tids.is_null() && unsafe { sift_pg_w5a_pdel_idx_has(px, *tids.add(r)) };
        let unseen_ins = !vers.is_null()
            && !unsafe {
                let v = *vers.add(r);
                sift_pg_w5a_vis_inserted_cached(xc, v[0], v[1])
            };
        if hit_del || unseen_ins {
            own.push(r as u16);
        }
    }
    let gr = SIFT_GRANULE_ROWS;
    let mut merged = vec![0u16; gr];
    let existing = unsafe { core::slice::from_raw_parts(rows, n as usize) };
    let (mut i, mut j, mut k) = (0usize, 0usize, 0usize);
    while i < existing.len() && j < own.len() && k < gr {
        let v = if existing[i] < own[j] {
            let x = existing[i];
            i += 1;
            x
        } else if own[j] < existing[i] {
            let x = own[j];
            j += 1;
            x
        } else {
            let x = existing[i];
            i += 1;
            j += 1;
            x
        };
        if k == 0 || merged[k - 1] != v {
            merged[k] = v;
            k += 1;
        }
    }
    for &x in &existing[i..] {
        if k < gr && (k == 0 || merged[k - 1] != x) {
            merged[k] = x;
            k += 1;
        }
    }
    for &x in &own[j..] {
        if k < gr && (k == 0 || merged[k - 1] != x) {
            merged[k] = x;
            k += 1;
        }
    }
    unsafe { ptr::copy_nonoverlapping(merged.as_ptr(), rows, k) };
    k as u32
}

/// Replaces `sift_f2s_rowset_room` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rowset_room(a_ptr: *mut CScopeRowSetFull, extra: u32) {
    let sc = unsafe { &*(*a_ptr).sc };
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_f2b_rowset_room(
                a_ptr.cast(),
                extra,
                sc.time_leaf >= 0,
                sc.nrings.max(0) as u32,
                sc.shape.ndims,
                sc.shape.nmeas,
                eb,
            )
        });
    }
}

/// Replaces `sift_f2s_rowset_new` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rowset_new(
    p_ptr: *mut CScopeParts,
    owned_only: bool,
) -> *mut CScopeRowSetFull {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let mut a: *mut CScopeRowSetFull = ptr::null_mut();
    unsafe {
        pg_rs_call(p.rel, |eb| {
            a = sift_host_alloc(
                ptr::null_mut(),
                ptr::null_mut(),
                size_of::<CScopeRowSetFull>(),
                0,
                true,
                eb,
            )
            .cast();
            if a.is_null() {
                SiftStatus::ErrOom
            } else {
                SiftStatus::Ok
            }
        });
        let ar = &mut *a;
        ar.only_keys = if owned_only && p.nfkeys > 0 {
            p_ptr
        } else {
            ptr::null_mut()
        };
        ar.want_rings = owned_only;
        ar.sc = p.sc.cast();
        ar.shape = sc.shape;
        ar.need = p.need;
        sift_f2s_rowset_room(a, ROWSET_FIRST_CAP);
    }
    a
}

/// Replaces `sift_f2s_rowset_append` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rowset_append(
    a_ptr: *mut CScopeRowSetFull,
    r_ptr: *const CScopeRowsFull,
    i: u32,
    row: u32,
) {
    let a = unsafe { &*a_ptr };
    let r = unsafe { &*r_ptr };
    if unsafe { *r.member_null.add(i as usize) } != 0 {
        return;
    }
    if !a.only_keys.is_null() {
        let okp = a.only_keys;
        if !unsafe {
            sift_f2s_owns_any(okp, *r.member.add(i as usize), (*okp).fkeys, (*okp).nfkeys)
        } {
            return;
        }
    }
    let sc = unsafe { &*a.sc };
    unsafe {
        sift_rs_f2b_rowset_put_rows(
            a_ptr.cast(),
            r_ptr.cast(),
            ptr::null(),
            1,
            i,
            row,
            sc.nrings.max(0) as u32,
            sc.shape.ndims,
            sc.shape.nmeas,
        );
    }
}

/// Replaces `sift_f2s_added_slab_rows` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_added_slab_rows(
    a: *mut CScopeRowSetFull,
    p: *mut CScopeParts,
    rb: *const CRowBuf,
    px: *const c_void,
    buf: u32,
) {
    unsafe { sift_f2s_added_rows(a, p, rb, px, buf, 0, ptr::null(), (*rb).n.max(0) as u32) };
}

/// Replaces `sift_f2s_added_rows` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_f2s_added_rows(
    a_ptr: *mut CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    rb_ptr: *const CRowBuf,
    px: *const c_void,
    buf: u32,
    g: u32,
    rows: *const u16,
    n: u32,
) {
    unsafe { sift_pg_phase_visit_w5a(11) };
    let a = unsafe { &mut *a_ptr };
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*a.sc };
    let rb = unsafe { &*rb_ptr };
    unsafe { sift_f2s_rowset_room(a_ptr, n) };
    if !sc.mem.is_null() {
        unsafe { sift_f2s_mem_hold(sc.mem.cast()) };
    }
    let rb_xmin = unsafe { *rb_ptr.cast::<u8>().add(32).cast::<*const u32>() };
    let rb_cmin = unsafe { *rb_ptr.cast::<u8>().add(40).cast::<*const u32>() };
    let rb_tid = unsafe { *rb_ptr.cast::<u8>().add(24).cast::<*const u64>() };
    let xc = unsafe { parts_field::<c_void>(p_ptr, OFF_PARTS_XC) };
    let bm = unsafe { base_measures_of(sc) }.max(0) as usize;
    let float_mm = CSiftMeasMask {
        w: sc.shape.float_meas.w,
    };
    for i in 0..n as usize {
        let r = if !rows.is_null() {
            usize::from(unsafe { *rows.add(i) })
        } else {
            i
        };
        let in_span = unsafe {
            sift_rs_f2b_slab_row_in_span(
                p.added_span,
                sc.time_leaf >= 0,
                if sc.time_leaf >= 0 {
                    *(*rb.isnull.add(sc.time_leaf as usize)).add(r)
                } else {
                    false
                },
                if sc.time_leaf >= 0 {
                    *(*rb.i.add(sc.time_leaf as usize)).add(r)
                } else {
                    0
                },
                sc.time_unit,
            )
        };
        if !in_span {
            continue;
        }
        if rows.is_null()
            && !unsafe { sift_pg_w5a_vis_inserted_cached(xc, *rb_xmin.add(r), *rb_cmin.add(r)) }
        {
            continue;
        }
        if !px.is_null() && unsafe { sift_pg_w5a_pdel_idx_has(px, *rb_tid.add(r)) } {
            continue;
        }
        if p.excl_leaf >= 0 && !unsafe { *(*rb.isnull.add(p.excl_leaf as usize)).add(r) } {
            continue;
        }
        let mut member = 0i64;
        if !unsafe { sift_f2s_mem_slab(a.sc.cast(), rb_ptr.cast(), r as i32, &mut member) } {
            continue;
        }
        if !a.only_keys.is_null() && !unsafe { sift_f2s_owns_any(p_ptr, member, p.fkeys, p.nfkeys) }
        {
            continue;
        }
        if !unsafe { sift_f2s_predicate_slab(p_ptr.cast(), rb_ptr.cast(), r as i32) } {
            continue;
        }
        let k = a.n as usize;
        unsafe {
            *a.member.add(k) = member;
            *a.src.add(k) = buf;
            *a.g.add(k) = g;
            *a.row.add(k) = r as u32;
            if !a.tid.is_null() {
                *a.tid.add(k) = *rb_tid.add(r);
            }
            if !a.time.is_null() {
                let tl = sc.time_leaf as usize;
                *a.time.add(k) = scale_time_i64(*(*rb.i.add(tl)).add(r), sc.time_unit);
                *a.time_null.add(k) = u8::from(*(*rb.isnull.add(tl)).add(r));
            }
            if a.want_rings {
                for q in 1..(sc.nrings.max(0) as usize).min(4) {
                    if !a.ring[q - 1].is_null() {
                        let rl = sc.ring_leaf[q - 1] as usize;
                        *a.ring[q - 1].add(k) =
                            scale_time_i64(*(*rb.i.add(rl)).add(r), sc.ring_unit[q - 1]);
                        *a.ring_null[q - 1].add(k) = u8::from(*(*rb.isnull.add(rl)).add(r));
                    }
                }
            }
            for d in 0..usize::from(sc.shape.ndims).min(8) {
                if !a.dim[d].is_null() {
                    *a.dim[d].add(k) = sift_f2s_dim_slab(p_ptr, rb_ptr, r as i32, d as i32);
                }
            }
            for m in 0..usize::from(sc.shape.nmeas).min(128) {
                if a.meas[m].is_null() {
                    continue;
                }
                if m >= bm {
                    if sc.list_slot_mask.test(m as u32) {
                        sift_f2s_list_slab(
                            p_ptr,
                            rb_ptr,
                            r as i32,
                            m as i32,
                            a.meas[m].add(k),
                            a.meas_null[m].add(k),
                        );
                    } else {
                        sift_f2s_map_slab(
                            p_ptr.cast(),
                            rb_ptr.cast(),
                            r as i32,
                            m as i32,
                            a.meas[m].add(k),
                            a.meas_null[m].add(k),
                        );
                    }
                    continue;
                }
                let leaf = sc.meas_leaf[m] as usize;
                *a.meas[m].add(k) = if float_mm.test(m as u32) {
                    (*(*rb.f.add(leaf)).add(r)).to_bits() as i64
                } else {
                    *(*rb.i.add(leaf)).add(r)
                };
                *a.meas_null[m].add(k) = sift_f2s_slab_meas_null(rb_ptr, leaf as i32, r as i32);
            }
        }
        a.n += 1;
    }
    if !sc.mem.is_null() {
        unsafe { sift_f2s_mem_release(sc.mem.cast()) };
    }
}

/// Replaces `sift_f2s_rowset_finish` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rowset_finish(
    p_ptr: *mut CScopeParts,
    a_ptr: *mut CScopeRowSetFull,
) {
    let a = unsafe { &mut *a_ptr };
    let sc = unsafe { &*a.sc };
    let comb = CSiftMeasMask {
        w: a.need.meas_mask.w,
    }
    .or(CSiftMeasMask {
        w: a.need.map_mask.w,
    });
    let dset_p1 = if sc.shape.ndsets >= 2
        && sc.dset_filter_meas >= 0
        && comb.test(sc.dset_filter_meas as u32)
    {
        (sc.dset_filter_meas + 1) as u8
    } else {
        0
    };
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            sift_rs_f2b_rowset_finish_cols(
                a_ptr.cast(),
                sc.nrings.max(0) as u32,
                sc.shape.ndims,
                sc.shape.nmeas,
                dset_p1,
                eb,
            )
        });
        sift_f2s_rowset_index(p_ptr.cast(), a_ptr.cast());
    }
    a.sc = ptr::null();
}

pub(super) unsafe extern "C" fn over_owns_cb(
    arg: *mut c_void,
    member: i64,
    key: i64,
    owns_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { *owns_out = sift_f2s_owns(arg.cast(), member, key) };
    SiftStatus::Ok
}

/// Replaces `sift_f2s_rowset_member_sink` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_rowset_member_sink(
    a_ptr: *const CScopeRowSetFull,
    member: i64,
    span: CSiftScopeSpan,
    k: *mut c_void,
) {
    if a_ptr.is_null() {
        return;
    }
    let a = unsafe { &*a_ptr };
    let run = unsafe { sift_rs_f2b_rowset_run_of(a.member, a.n, a.run_first, a.nruns, member) };
    if run != u32::MAX {
        unsafe { sift_f2s_rowset_run_sink(a_ptr.cast(), run, span, k.cast()) };
    }
}

/// Replaces `sift_f2s_key_runs` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_key_runs(
    p_ptr: *mut CScopeParts,
    a_ptr: *mut CScopeRowSetFull,
    key: i64,
    n: *mut u32,
) -> *mut u32 {
    let a = unsafe { &*a_ptr };
    let p = unsafe { &*p_ptr };
    let nkr = if a.nkeys > 0 && !a.key_off.is_null() {
        unsafe { *a.key_off.add(a.nkeys as usize) }
    } else {
        0
    };
    let mut runs: *mut u32 = ptr::null_mut();
    unsafe {
        pg_rs_call(p.rel, |eb| {
            sift_rs_f2b_key_runs(
                a.key_val,
                a.key_off,
                a.nkeys,
                a.key_run,
                nkr,
                a.member,
                a.n,
                a.run_first,
                a.nruns,
                p.pair_changed,
                p.npair_changed,
                key,
                over_owns_cb,
                p_ptr.cast(),
                &mut runs,
                n,
                eb,
            )
        });
    }
    runs
}

/// Replaces `sift_f2s_added_cube` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_added_cube(
    arg: *mut c_void,
    scope_key: i64,
    span: CSiftScopeSpan,
    out: *mut SiftScopeCubeAccC,
) -> bool {
    let p = unsafe { &*arg.cast::<CScopeParts>() };
    let mut k = unsafe { sift_f2s_sink_one(out.cast(), p.sc.cast()) };
    unsafe { sift_f2s_rowset_sink(arg, p.added.cast(), scope_key, span, &mut k) };
    if unsafe { (*out).row_count } > 0 {
        return true;
    }
    unsafe { sift_scube_free(out) };
    false
}

/// Replaces `sift_f2s_added_months` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_added_months(
    arg: *mut c_void,
    scope_key: i64,
    months: *mut *const i32,
) -> u32 {
    let p_ptr = arg.cast::<CScopeParts>();
    let a_ptr = unsafe { (*p_ptr).added.cast::<CScopeRowSetFull>() };
    let a = unsafe { &*a_ptr };
    let mut nruns = 0u32;
    let runs = unsafe { sift_f2s_key_runs(p_ptr, a_ptr, scope_key, &mut nruns) };
    let (mut all, mut n) = (ptr::null_mut::<i32>(), 0u32);
    unsafe {
        pg_rs_call((*p_ptr).rel, |eb| {
            sift_rs_f2b_added_months(
                runs,
                nruns,
                a.run_first,
                a.nruns,
                a.time,
                a.time_null,
                a.n,
                &mut all,
                &mut n,
                eb,
            )
        });
        if !runs.is_null() {
            sift_host_free(runs.cast());
        }
        *months = all;
    }
    n
}

/// Replaces `sift_f2s_overlay_rows` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub extern "C" fn sift_f2s_overlay_rows(object_rows: u64) -> u64 {
    sift_rs_f2b_overlay_rows(object_rows)
}

/// Replaces `sift_f2s_overlay_cap` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_overlay_cap(p: *mut CScopeParts) -> u64 {
    sift_f2s_overlay_rows(unsafe { sift_f2s_parts_rows(p) })
}

/// Replaces `sift_f2s_prime_slots` (`src/col/f2/scope/over.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_prime_slots(
    p_ptr: *mut CScopeParts,
    first: i32,
    end: i32,
    mask: *const SiftScopeReadMaskC,
    gone: bool,
) {
    let p = unsafe { &*p_ptr };
    let mut parts = [ptr::null::<CSiftPartDesc>(); SIFT_TIER_FETCH_BATCH];
    let mut n = 0usize;
    for i in first..end {
        let s = unsafe { &*p.s.add(i as usize).cast::<CScopeSlotFull>() };
        if s.pruned
            || !s.part.is_null()
            || (s.d.ext_flags & SIFT_PART_EXT_REMOTE) == 0
            || (gone && !s.dirty && !p.need_summary_excl)
            || (!mask.is_null() && i < p.n && !unsafe { sift_rmask_want_span(mask, s.base, s.ng) })
        {
            continue;
        }
        parts[n] = &s.d;
        n += 1;
    }
    if n > 1 {
        unsafe {
            pg_rs_call(p.rel, |eb| {
                sift_pg_w5a_tier_host_prime(p.rel, parts.as_ptr(), n as i32, eb)
            })
        };
    }
}

pub(super) unsafe extern "C" fn over_owns_any_cb(
    arg: *mut c_void,
    member: i64,
    owns_out: *mut bool,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = arg.cast::<CScopeParts>();
    unsafe { *owns_out = sift_f2s_owns_any(p, member, (*p).fkeys, (*p).nfkeys) };
    SiftStatus::Ok
}

pub(super) unsafe fn slot_paths_exact(p_ptr: *mut CScopeParts, s_ptr: *mut CScopeSlot) -> bool {
    let p = unsafe { &*p_ptr };
    let sc = unsafe { &*p.sc.cast::<CScopeCfgFull>() };
    let list_meas = unsafe { *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS) };
    if p.excl_leaf >= 0 && unsafe { sift_pg_store_is_table(p.store) } {
        let phys = unsafe { sift_f2s_slot_phys(p_ptr, s_ptr, p.excl_leaf) };
        let mut mode = SIFT_CMAP_DIRECT;
        unsafe {
            sift_pg_w5a_col_map_info(
                (*s_ptr).map,
                p.excl_leaf,
                ptr::null_mut(),
                &mut mode,
                ptr::null_mut(),
            )
        };
        if phys < 0
            || mode != SIFT_CMAP_DIRECT
            || !unsafe { sift_f2s_slot_leaf_exact(p_ptr, s_ptr, phys) }
        {
            return false;
        }
    }
    if p.map_meas.any() && !sc.map_meas.is_null() {
        let mm = unsafe { &*sc.map_meas };
        for j in 0..usize::from(mm.n).min(128) {
            if p.map_meas.test(u32::from(mm.entry[j].slot))
                && !unsafe {
                    sift_f2s_map_part_exact(
                        p_ptr.cast(),
                        s_ptr.cast(),
                        (&raw const mm.entry[j]).cast(),
                    )
                }
            {
                return false;
            }
        }
    }
    if list_meas.any() && !unsafe { sift_f2s_list_part_exact(p_ptr, s_ptr, list_meas) } {
        return false;
    }
    if unsafe { *parts_field::<bool>(p_ptr, OFF_PARTS_NEED_COMPLETE_MAPS) }
        && !unsafe { sift_f2s_maps_slot_complete(p_ptr.cast(), s_ptr.cast()) }
    {
        return false;
    }
    for j in 0..usize::from(sc.shape.nmeas).min(128) {
        if p.path_meas.test(j as u32)
            && !unsafe { sift_f2s_leaf_path_exact(p_ptr, s_ptr, sc.meas_leaf[j]) }
        {
            return false;
        }
    }
    true
}
