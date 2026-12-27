//! Pure-Rust snapshot overlay rowset, unnamed-part/slab ingestion, and
//! partition pruning runtime (replaces 100% of `src/col/f2/scope/over.c`).

#![allow(private_interfaces)]

use super::*;
use crate::scope::store::Phase;
use crate::scope::store::pg::sift_pg_w4_xs_fallback;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftStatus;
use sift_abi::format::{SIFT_GRANULE_ROWS, SIFT_ZONE_NONE};

use crate::c::sift_host_realloc;
use crate::f2::cube::abi::{SiftScopeMetaC, SiftScopeReadMaskC};
use crate::f2::cube::mask::sift_rmask_want_span;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
use sift_pg_base::pg::frame::pg_rs_call;

use crate::scope::store::caches::CSiftScopeSpan;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::cfg::structs::sift_pg_store_is_table;
use crate::scope::store::delta::api::sift_f2s_added_keyset;
use crate::scope::store::delta::api::sift_f2s_keys_mask;
use crate::scope::store::delta::api::sift_f2s_slot_pending;
use crate::scope::store::delta::rt::sift_pg_mcxt_of;
use crate::scope::store::ent_rt::sift_f2s_decode_cols;
use crate::scope::store::mem_repl_rt::sift_f2s_replacements;
use crate::scope::store::over::core::CSiftMeasMask;
use crate::scope::store::over::core::sift_f2s_pend_need_mask;
use crate::scope::store::over::core::span_empty;
use crate::scope::store::over::delta_rt::sift_f2s_added_part_cached;
use crate::scope::store::over::delta_rt::sift_f2s_added_slab_cached;
use crate::scope::store::over::delta_rt::sift_f2s_cache_added_part;
use crate::scope::store::over::exec::sift_rs_f2b_filter_added_granule;
use crate::scope::store::over::exec::sift_rs_f2b_live_granule_rows;
use crate::scope::store::over::exec::sift_rs_f2b_slab_bounds_meets_span;
use crate::scope::store::over::exec::sift_rs_f2b_span_meets_scaled;
use crate::scope::store::over::rowset::sift_rs_f2b_entry_meets_span;
use crate::scope::store::over::rowset::sift_rs_f2b_rowset_put_rows;
use crate::scope::store::pg_leaf::sift_pg_mcxt_switch;
use crate::scope::store::query_rt::{sift_pg_vis_part_inserts_settled, sift_pg_vis_snap_xmin};
use crate::scope::store::slot_abi::{
    CPlanSnapshot, CScopeRowSetFull, CScopeRowsFull, CScopeSlotFull, OFF_PARTS_LIST_MEAS,
    OFF_PARTS_LIVE_OVERLAY, OFF_PARTS_PX_BUILT, OFF_PARTS_PX_PART, OFF_PARTS_READ_SLAB,
    OFF_PARTS_XC, parts_field, reset_parts_gcx, sift_pg_w5a_bridge_is_replacement,
    sift_pg_w5a_bridge_unnamed, sift_pg_w5a_entry_overlaps, sift_pg_w5a_l0_bounds_wanted,
    sift_pg_w5a_part_open_desc, sift_pg_w5a_part_overlaps, sift_pg_w5a_part_read_vers,
    sift_pg_w5a_pdel_idx_chain, sift_pg_w5a_pdel_may_hit_part, sift_pg_w5a_pending_dead_head,
    sift_pg_w5a_store_f2_rel, sift_pg_w5a_store_time_cols, sift_pg_w5a_vis_granule_inserts_settled,
    sift_pg_w5a_vis_inserted_cached, slot_part_open,
};
use crate::scope::store::slot_meta_rt::{
    sift_f2s_granule_excl, sift_f2s_parts_visibility_begin, sift_f2s_slot_gdir, sift_f2s_slot_zone,
};
use crate::scope::store::slot_rt::{
    sift_f2s_gen_map_find, sift_f2s_gen_map_init, sift_f2s_gen_map_put,
};
use crate::scope::store::structs::{CScopeParts, CScopeSlot};
use crate::scope::store::types::CGenMap;
use crate::scope::store::types::CManifestRead;
use crate::scope::store::types::sift_pg_meta_map;

pub(crate) unsafe fn added_part_granule(
    a_ptr: *mut CScopeRowSetFull,
    p_ptr: *mut CScopeParts,
    s_ptr: *mut CScopeSlot,
    g: u32,
    checked: &mut bool,
) -> bool {
    let gr = SIFT_GRANULE_ROWS;
    let mut live = [0u16; 8192];
    let mut rows = [0u16; 8192];
    let mut gone = ptr::null();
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
    let mut gcx: *mut sift_abi::HostMemCtx = ptr::null_mut();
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
            members = crate::f2::scope::store::common::host_alloc_cur(
                (r.n.max(1) as usize) * 8,
                false,
                eb,
            )
            .cast();
            if members.is_null() {
                return SiftStatus::ErrOom;
            }
            crate::guard::run_ffi(eb, || {
                sift_rs_f2b_filter_added_granule(
                    r.member,
                    r.member_null,
                    r.excluded,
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
                )
            })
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
            mn =
                crate::f2::scope::store::common::host_alloc_cur(n.max(1) as usize, true, eb).cast();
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

pub(crate) unsafe fn add_unnamed_slot(
    p_ptr: *mut CScopeParts,
    d: *const CSiftPartDesc,
    part_id: u64,
    dead: *const c_void,
) {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut part = ptr::null_mut();
        let ng = if (*d).ngranules == 0 {
            pg_rs_call((*p_ptr).rel, |eb| {
                sift_pg_w5a_part_open_desc((*p_ptr).rel, d, part_id as u32, &mut part, eb)
            });
            (*part).hdr.ngranules
        } else {
            (*d).ngranules
        };
        if ng == 0 {
            return;
        }
        let p = &mut *p_ptr;
        if p.n + p.nadd == p.cap {
            let nc = (p.cap * 2).max(16);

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
        let sl = p.s.add((p.n + p.nadd) as usize);
        p.nadd += 1;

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
pub(crate) unsafe fn sift_f2s_overlay_open(
    p_ptr: *mut CScopeParts,
    plan_ptr: *const CPlanSnapshot,
    m_ptr: *const SiftScopeMetaC,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let plan = &*plan_ptr;
        let mr = CManifestRead {
            entries: plan.partitions.cast_mut(),
            n: plan.npartitions,
            _pad: 0,
            version: plan.manifest_version,
            _rest: 0,
        };
        let cap = sift_f2s_overlay_cap(p_ptr);

        *parts_field::<bool>(p_ptr, OFF_PARTS_LIVE_OVERLAY) = true;
        sift_f2s_parts_visibility_begin(p_ptr, plan_ptr);

        // add_unnamed_parts
        let mut named = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };
        pg_rs_call((*p_ptr).rel, |eb| sift_pg_meta_map(m_ptr, &mut named, eb));
        for (k, pl) in
            sift_pg_base::guard::opt_slice(plan.partlists, plan.npartitions.max(0) as usize)
                .iter()
                .enumerate()
        {
            let pid = (*plan.partitions.add(k)).part_id;
            for j in 0..pl.nparts.max(0) as usize {
                let pd = pl.parts.add(j);
                let mut at = 0u32;
                if !sift_f2s_gen_map_find(&named, (*pd).part_gen, &mut at)
                    && !sift_pg_w5a_bridge_is_replacement(p_ptr, (*pd).part_gen)
                {
                    add_unnamed_slot(p_ptr, pd, pid, ptr::null());
                }
            }
        }
        let mut nbu = 0u32;
        let bu = sift_pg_w5a_bridge_unnamed(p_ptr, &mut nbu);
        for b in sift_pg_base::guard::opt_slice(bu, nbu as usize) {
            if !sift_pg_w5a_bridge_is_replacement(p_ptr, b.desc.part_gen) {
                add_unnamed_slot(p_ptr, &b.desc, b.part_id, b.dead);
            }
        }
        // load_partitions
        Phase::LoadPartitions.visit();
        let p = &*p_ptr;
        let sc = &*p.sc.cast::<CScopeCfgFull>();
        let xmin = sift_pg_vis_snap_xmin(p.snap);
        let (mut tc0, mut tc1, mut _tc) = (0i32, 0i32, 0i32);
        sift_pg_w5a_store_time_cols(p.store.cast(), &mut tc0, &mut tc1, &mut _tc);
        let mut f_buf = [0u64; 39];
        sift_pg_w5a_store_f2_rel(p.store.cast(), f_buf.as_mut_ptr().cast());
        let mut ks = [0u64; 227];
        let mut ks_empty = false;
        let use_ks = sift_f2s_added_keyset(
            p_ptr.cast(),
            (&raw const mr).cast(),
            f_buf.as_ptr().cast(),
            ks.as_mut_ptr().cast(),
            &mut ks_empty,
        );
        let have_mask = p.nfkeys > 0
            && p.nchanged == 0
            && !m_ptr.is_null()
            && (p.bridge_rows != 0
                || sift_f2s_pend_need_mask(p_ptr.cast(), (&raw const mr).cast()));
        let mr_n = mr.n.max(0) as usize;
        let mut wanted = vec![!have_mask; mr_n.max(1)];
        let mut part_at = CGenMap {
            gen_arr: ptr::null_mut(),
            val_arr: ptr::null_mut(),
            mask: 0,
            _pad: 0,
        };

        let rs_arr = {
            let mut ptr_r: *mut bool = ptr::null_mut();
            pg_rs_call(p.rel, |eb| {
                ptr_r =
                    crate::f2::scope::store::common::host_alloc_cur(mr_n.max(1), true, eb).cast();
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

        let mask = if have_mask {
            let mk = sift_f2s_keys_mask(p_ptr, &p.added_span);
            for i in 0..(p.n + p.nadd) as usize {
                let sl = &*p.s.add(i);
                let mut k = 0u32;
                if sift_f2s_gen_map_find(&part_at, sl.part_id + 1, &mut k)
                    && (i >= p.n as usize || sift_rmask_want_span(mk.cast(), sl.base, sl.ng))
                {
                    wanted[k as usize] = true;
                }
            }
            mk
        } else {
            ptr::null()
        };
        let read_slab = *parts_field::<*mut bool>(p_ptr, OFF_PARTS_READ_SLAB);
        let px_part = { *parts_field::<*mut *const c_void>(p_ptr, OFF_PARTS_PX_PART) };
        let px_built = *parts_field::<*mut bool>(p_ptr, OFF_PARTS_PX_BUILT);
        let (mut npend, mut eligible, mut rows, mut ok) =
            (u64::from(p.bridge_rows), 0u64, 0u64, true);
        for k in 0..mr_n {
            if !ok {
                break;
            }
            let (e, tail) = (&*mr.entries.add(k), &*p.tails.add(k));
            let keys_ok = !span_empty(p.added_span)
                && !ks_empty
                && (!use_ks || sift_pg_w5a_entry_overlaps(e, ks.as_ptr().cast()));
            let sl_ok = keys_ok
                && sift_pg_w5a_l0_bounds_wanted(
                    p.store.cast(),
                    tail,
                    if use_ks {
                        ks.as_ptr().cast()
                    } else {
                        ptr::null()
                    },
                )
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
            *read_slab.add(k) = sl_ok;
            let cd_flags = *(p.tails.add(k).byte_add(76).cast::<u16>());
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
                    OVERLAY_DIRTY_TIME0,
                    OVERLAY_DIRTY_TIME1,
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
            let mut idx = ptr::null();

            pg_rs_call(p.rel, |eb| {
                crate::try_status!(sift_pg_w5a_pending_dead_head(
                    p.rel,
                    e.part_id,
                    tail.pd_head,
                    p.snap,
                    &mut dead,
                    &mut ndead,
                    eb,
                ));
                let rs = sift_pg_w5a_pdel_idx_chain(dead, ndead, &mut idx, eb);
                sift_pg_base::guard::free_opt(dead);
                rs
            });
            *px_part.add(k) = idx;
            *px_built.add(k) = true;

            npend += ndead.max(0) as u64;
            ok = npend <= cap;
        }
        for i in 0..(p.n + p.nadd) as usize {
            if !ok {
                break;
            }
            let s_ptr = p.s.add(i);
            let s = &mut *s_ptr.cast::<CScopeSlotFull>();
            let settled = sift_pg_vis_part_inserts_settled((&raw const s.d).cast(), xmin);
            let mut k = 0u32;
            if !sift_f2s_gen_map_find(&part_at, s.part_id + 1, &mut k) {
                s.partition = -1;
                continue;
            }
            let ku = k as usize;
            s.partition = k as i32;
            s.pruned =
                !wanted[ku] || (use_ks && !sift_pg_w5a_part_overlaps(&s.d, ks.as_ptr().cast()));
            if s.pruned {
                continue;
            }
            eligible += s.d.nrows;
            let px_p = *px_part.add(ku);
            let pending_hits = !px_p.is_null()
                && ((*p.tails.add(ku)).has_col_delta || sift_pg_w5a_pdel_may_hit_part(px_p, &s.d));
            let px_hits = pending_hits || !s.bridge_dead.is_null();
            s.px = sift_f2s_slot_pending(
                p_ptr,
                s_ptr.cast(),
                if pending_hits {
                    px_p.cast()
                } else {
                    ptr::null()
                },
            )
            .cast();
            if i >= p.n as usize {
                s.unseen = px_hits || !settled;
                rows += s.d.nrows;
            } else if !settled && (!have_mask || sift_rmask_want_span(mask.cast(), s.base, s.ng)) {
                let budget = cap.saturating_sub(rows);
                let dir = sift_f2s_slot_gdir(p_ptr, s_ptr);
                let part = slot_part_open(p_ptr, s_ptr);
                let xc = parts_field::<c_void>(p_ptr, OFF_PARTS_XC);
                let mut unseen = 0u64;
                for off in 0..s.ng {
                    if unseen > budget {
                        break;
                    }
                    let g = s.phys_first + off;
                    if sift_pg_w5a_vis_granule_inserts_settled(&s.d, dir.add(g as usize), xmin) {
                        continue;
                    }
                    let mut vers: *mut [u32; 2] = ptr::null_mut();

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

                    for r in 0..usize::from((*dir.add(g as usize)).nrows) {
                        if unseen > budget {
                            break;
                        }
                        let v = *vers.add(r);
                        if !sift_pg_w5a_vis_inserted_cached(xc, v[0], v[1]) {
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
            sift_pg_w4_xs_fallback(c"overlay row limit exceeded".as_ptr());
            return false;
        }
        if !sift_f2s_replacements(p_ptr, cap, eligible) {
            return false;
        }
        // part_paths_exact
        let list_meas = *parts_field::<CSiftMeasMask>(p_ptr, OFF_PARTS_LIST_MEAS);
        if p.path_meas.any()
            || p.map_meas.any()
            || list_meas.any()
            || (p.excl_leaf >= 0 && sift_pg_store_is_table(p.store))
        {
            let all_sp = CSiftScopeSpan {
                lo: 0,
                hi: 0,
                all: true,
                hi_open: false,
                pad: [0; 6],
            };
            let none: SiftScopeReadMaskC = core::mem::zeroed();
            let pm_mask = if p.nfkeys != 0 {
                sift_f2s_keys_mask(p_ptr, &all_sp).cast()
            } else {
                &raw const none
            };
            for i in 0..p.n.max(0) as usize {
                if i % SIFT_TIER_FETCH_BATCH == 0 {
                    sift_f2s_prime_slots(
                        p_ptr,
                        i as i32,
                        (i + SIFT_TIER_FETCH_BATCH).min(p.n as usize) as i32,
                        pm_mask,
                        false,
                    );
                }
                let sl = p.s.add(i);
                if !(*sl).pruned
                    && (*sl).part_gen != 0
                    && sift_rmask_want_span(pm_mask, (*sl).base, (*sl).ng)
                    && !slot_paths_exact(p_ptr, sl)
                {
                    return false;
                }
            }
        }
        // added_open
        let p_cx = sift_pg_mcxt_of(p_ptr);
        let old = sift_pg_mcxt_switch(p_cx);
        let mut a = p.added.cast::<CScopeRowSetFull>();
        let mut aok = true;
        if p.nadd > 0 {
            if a.is_null() {
                a = sift_f2s_rowset_new(p_ptr, true);
            }
            for i in p.n..(p.n + p.nadd) {
                let iu = i as usize;
                let sl = p.s.add(iu);
                if (*sl).pruned {
                    continue;
                }
                crate::scope::store::slot_abi::sift_pg_w5a_xs_add(1, 1);
                let mut key: crate::scope::store::hot_cache::CSiftSlabCacheKey =
                    core::mem::zeroed();
                let first = (*a).n;
                if sift_f2s_added_part_cached(a, p_ptr, i, &mut key) {
                    continue;
                }
                if ((i - p.n) as usize) % SIFT_TIER_FETCH_BATCH == 0 {
                    sift_f2s_prime_slots(
                        p_ptr,
                        i,
                        (p.n + p.nadd).min(i + SIFT_TIER_FETCH_BATCH as i32),
                        ptr::null(),
                        false,
                    );
                }
                let mut checked = false;
                for g in 0..(*sl).ng {
                    let in_sp = if p.added_span.all || sc.time_leaf < 0 {
                        true
                    } else {
                        let z = sift_f2s_slot_zone(p_ptr, sl, sc.time_leaf, g);
                        (z.flags & SIFT_ZONE_NONE) == 0
                            && sift_rs_f2b_span_meets_scaled(
                                p.added_span,
                                z.lo_bits as i64,
                                z.hi_bits as i64,
                                sc.time_unit,
                            )
                    };
                    if !in_sp {
                        continue;
                    }

                    (*a).cur_slot = i;
                    (*a).cur_g = g;

                    if !added_part_granule(a, p_ptr, sl, g, &mut checked) {
                        aok = false;
                        break;
                    }
                }
                if !aok {
                    break;
                }
                if key.part_gen != 0 {
                    sift_f2s_cache_added_part(a, p_ptr, sl, &key, first);
                }
            }
        }
        for k in 0..mr_n {
            if !aok {
                break;
            }
            if !*read_slab.add(k) {
                continue;
            }
            aok = sift_f2s_added_slab_cached(
                &mut a,
                p_ptr,
                mr.entries.add(k),
                p.tails.add(k),
                *px_part.add(k),
                p_cx,
                &mut rows,
                cap,
            );
        }
        if aok && !a.is_null() && (*a).n > 0 {
            sift_f2s_rowset_finish(p_ptr, a);
        }
        let _ = sift_pg_mcxt_switch(old);

        (*p_ptr).added = if aok && !a.is_null() && (*a).n > 0 {
            a.cast()
        } else {
            ptr::null_mut()
        };
        aok
    }
}
