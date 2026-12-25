//! Pure-Rust shared-memory compaction bridge for live scope summaries
//! (replaces 100% of `src/col/f2/scope/bridge.c`).

#![allow(unused_imports)]
use super::super::pg_host::{
    sift_pg_horizon_vac_begin, sift_pg_rel_locator, sift_pg_w6a_bridge_cv_broadcast,
    sift_pg_w6a_bridge_cv_cancel, sift_pg_w6a_bridge_cv_prepare, sift_pg_w6a_bridge_cv_sleep,
    sift_pg_w6a_bridge_lock, sift_pg_w6a_bridge_part_extents, sift_pg_w6a_bridge_register_exit,
    sift_pg_w6a_bridge_register_xact, sift_pg_w6a_bridge_rel_flags, sift_pg_w6a_bridge_shm,
    sift_pg_w6a_bridge_shm_cached, sift_pg_w6a_bridge_stripe, sift_pg_w6a_bridge_unlock,
    sift_pg_w6a_cur_subxid, sift_pg_w6a_dv_stream_len, sift_pg_w6a_ext_vec_add,
    sift_pg_w6a_part_read_tids, sift_pg_w6a_phase_visit, sift_pg_w6a_proc_alive,
    sift_pg_w6a_proc_self, sift_pg_w6a_top_fxid,
};
use core::cell::Cell;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::format::SIFT_PART_FLAG_PACKED_SLOT;
use sift_abi::{SiftErrBuf, SiftStatus};

use crate::c_host::sift_host_free;
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2a_cube_ffi::abi::SiftScopeMetaC;
use crate::r3_f2_pc_ffi::pg_rs_call;

use super::super::INVALID_BLOCK_NUMBER;
use super::super::build_cur_bridge_ffi::{
    sift_rs_f2b_bhold_defer, sift_rs_f2b_bhold_drain, sift_rs_f2b_bhold_has_room,
    sift_rs_f2b_bhold_push, sift_rs_f2b_bhold_remove, sift_rs_f2b_bhold_subxact,
    sift_rs_f2b_bridge_propagate_named, sift_rs_f2b_extents_overlap, sift_rs_f2b_part_dv_sig,
};
use super::super::cur_rt::sift_f2s_meta_map;
use super::super::cur_twohop_ffi::sift_rs_f2b_bridge_coverage_walk;
use super::super::delta_rt::sift_host_pg_mcxt_reset;
use super::super::named_parts_ffi::CBridgeDeletes;
use super::super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::super::scope_lineage_api::{
    sift_f2s_foreach_summary, sift_f2s_lineage_has_folded, sift_f2s_lineage_prune,
};
use super::super::slot_rt::{sift_f2s_gen_map_find, sift_f2s_gen_map_put};
use super::super::store_structs::CGenMap;
use super::super::w6_structs::{CExtVec, SIFT_BRIDGE_MAX_HOPS, SIFT_SCOPE_OVERLAY_MAX_ROWS};

#[allow(unused_imports)]
use super::*;

/// Replaces `sift_f2s_bridge_prune_shm` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_prune_shm(rel: *mut c_void) {
    let prev = BRIDGE_SKIP_LINEAGE.with(|c| c.replace(true));
    struct Reset(bool);
    impl Drop for Reset {
        fn drop(&mut self) {
            BRIDGE_SKIP_LINEAGE.with(|c| c.set(self.0));
        }
    }
    let _guard = Reset(prev);
    unsafe { sift_f2s_bridge_prune(rel) };
}

/// Replaces `sift_f2s_bridge_lookup` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_lookup(
    rel: *mut c_void,
    old_gen: u64,
    out_desc: *mut SiftPartDesc,
    out_part_id: *mut u64,
    out_old_parts: *mut SiftPartDesc,
    out_nold: *mut u32,
    out_new_gens: *mut u64,
    out_new_dv_sigs: *mut u64,
    out_nnew: *mut u32,
) -> bool {
    let s = unsafe { bridge_get(false) };
    if s.is_null()
        || unsafe { sift_f2s_lineage_has_folded(rel, &old_gen, 1, true, ptr::null_mut()) }
    {
        return false;
    }
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    unsafe { sift_pg_w6a_bridge_cv_prepare(si) };
    for _ in 0..SIFT_BRIDGE_WAIT_ITERS {
        let mut pending = false;
        let mut found = false;
        unsafe {
            sift_pg_w6a_bridge_lock(si, false, false);
            for e in &(*s).stripe[si as usize].entries {
                if found {
                    break;
                }
                if !e.in_use || !loc_eq(e.locator, loc) {
                    continue;
                }
                for j in 0..e.nold as usize {
                    if e.old_parts[j].part_gen != old_gen {
                        continue;
                    }
                    if !e.ready {
                        pending |= owner_alive(e);
                        break;
                    }
                    *out_desc = e.old_parts[j];
                    *out_part_id = e.part_id;
                    *out_nold = e.nold;
                    ptr::copy_nonoverlapping(e.old_parts.as_ptr(), out_old_parts, e.nold as usize);
                    *out_nnew = e.nnew;
                    if e.nnew > 0 {
                        ptr::copy_nonoverlapping(
                            e.new_gens.as_ptr(),
                            out_new_gens,
                            e.nnew as usize,
                        );
                        ptr::copy_nonoverlapping(
                            e.new_dv_sigs.as_ptr(),
                            out_new_dv_sigs,
                            e.nnew as usize,
                        );
                    }
                    found = true;
                    break;
                }
            }
            sift_pg_w6a_bridge_unlock(si, false);
        }
        if found || !pending {
            unsafe { sift_pg_w6a_bridge_cv_cancel() };
            return found;
        }
        unsafe { sift_pg_w6a_bridge_cv_sleep(si, SIFT_BRIDGE_WAIT_MS) };
    }
    unsafe { sift_pg_w6a_bridge_cv_cancel() };
    false
}

pub(super) unsafe extern "C" fn bridge_cov_lookup_cb(
    ctx: *mut c_void,
    gen_val: u64,
    found_out: *mut bool,
    old_gens: *mut u64,
    old_rows: *mut u64,
    nold_out: *mut u32,
    new_gens: *mut u64,
    nnew_out: *mut u32,
    _err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut desc: SiftPartDesc = unsafe { core::mem::zeroed() };
    let mut inputs: [SiftPartDesc; SIFT_BRIDGE_MAX_OLD] = unsafe { core::mem::zeroed() };
    let mut part_id = 0u64;
    let mut sigs = [0u64; SIFT_BRIDGE_MAX_NEW];
    let (mut nold, mut nnew) = (0u32, 0u32);
    let found = unsafe {
        sift_f2s_bridge_lookup(
            ctx,
            gen_val,
            &mut desc,
            &mut part_id,
            inputs.as_mut_ptr(),
            &mut nold,
            new_gens,
            sigs.as_mut_ptr(),
            &mut nnew,
        )
    };
    unsafe { *found_out = found };
    if found {
        unsafe {
            super::super::w6_externs::sift_pg_w6b_note_stat(9, 1, 0, core::ptr::null());
            for i in 0..nold as usize {
                *old_gens.add(i) = inputs[i].part_gen;
                *old_rows.add(i) = inputs[i].nrows.saturating_sub(inputs[i].ndead);
            }
            *nold_out = nold;
            *nnew_out = nnew;
        }
    }
    SiftStatus::Ok
}

/// Replaces `sift_f2s_bridge_coverage` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_coverage(
    rel: *mut c_void,
    retired: *const u64,
    nretired: u32,
    live_ptr: *const CGenMap,
    named_ptr: *const CGenMap,
    covered: *mut CGenMap,
    unnamed_rows: *mut u64,
) -> bool {
    let live = unsafe { &*live_ptr };
    let named = unsafe { &*named_ptr };
    let mut cov_gens: *mut u64 = ptr::null_mut();
    let mut ncov = 0u32;
    let mut added_unnamed = 0u64;
    let mut ok = false;
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_rs_f2b_bridge_coverage_walk(
                retired,
                nretired,
                live.gen_arr,
                live.mask + 1,
                named.gen_arr,
                named.mask + 1,
                SIFT_BRIDGE_MAX_HOPS,
                rel,
                bridge_cov_lookup_cb,
                &mut cov_gens,
                &mut ncov,
                &mut added_unnamed,
                &mut ok,
                eb,
            )
        });
        if ok {
            for i in 0..ncov as usize {
                sift_f2s_gen_map_put(covered, *cov_gens.add(i), 0);
            }
            *unnamed_rows += added_unnamed;
        }
        if !cov_gens.is_null() {
            sift_host_free(cov_gens.cast());
        }
    }
    ok
}

/// Replaces `sift_f2s_bridge_deletes` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_deletes(
    rel: *mut c_void,
    snap: *mut c_void,
    desc_ptr: *const SiftPartDesc,
    part_id: u64,
    expected_sig: u64,
    dead: *mut CBridgeDeletes,
) -> bool {
    let desc = unsafe { &*desc_ptr };
    let mut slen = 0u32;
    if desc.dv_blk != INVALID_BLOCK_NUMBER {
        unsafe {
            pg_rs_call(rel, |eb| {
                sift_pg_w6a_dv_stream_len(rel, desc.dv_blk, &mut slen, eb)
            })
        };
    }
    if part_dv_sig(desc, slen) == expected_sig || desc.dv_blk == INVALID_BLOCK_NUMBER {
        return true;
    }
    let mut cx: *mut c_void = ptr::null_mut();
    let old = unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(rel, |eb| {
            sift_pg_mcxt_create(
                cur.cast(),
                c"sift bridge deletes".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        });
        sift_pg_mcxt_switch(cx.cast())
    };
    let mut ok = true;
    let mut eb = SiftErrBuf::zeroed();
    let st = (|| -> SiftStatus {
        let mut part: *mut c_void = ptr::null_mut();
        let rs = unsafe {
            super::super::pg_leaf::sift_pg_part_open_desc(
                rel,
                desc_ptr.cast(),
                part_id as u32,
                &mut part,
                &mut eb,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut dir: *const crate::f2d_storage_ffi::abi::CGranuleDesc = ptr::null();
        let rs = unsafe {
            super::super::w5a_structs::sift_pg_w5a_part_granule_dir(
                rel,
                part,
                (&raw mut dir).cast(),
                &mut eb,
            )
        };
        if rs != SiftStatus::Ok {
            return rs;
        }
        let mut dv: *mut super::super::scope_structs::CScopeDv = ptr::null_mut();
        let rs = unsafe {
            super::super::absorb_rt::sift_pg_dv_read_for_part(
                rel,
                desc_ptr.cast(),
                part_id as u32,
                part,
                &mut dv,
                &mut eb,
            )
        };
        if rs != SiftStatus::Ok || dv.is_null() {
            return rs;
        }
        let ndirty = unsafe { (*dv).ndirty };
        let mut vis = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
        let d = unsafe { &mut *dead };
        for i in 0..ndirty.max(0) as usize {
            let gr = unsafe { (*dv).gran.add(i) };
            let mut n = 0u32;
            let rs = unsafe {
                super::super::w5a_structs::sift_pg_w5a_dv_visible_rows(
                    gr,
                    snap,
                    vis.as_mut_ptr(),
                    vis.len() as u32,
                    &mut n,
                    &mut eb,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            if n == 0 {
                continue;
            }
            if n > SIFT_SCOPE_OVERLAY_MAX_ROWS - d.n {
                ok = false;
                break;
            }
            let mut tids: *mut u64 = ptr::null_mut();
            let rs = unsafe {
                sift_pg_w6a_part_read_tids(
                    rel,
                    part,
                    dir.cast(),
                    (*gr).granule_id,
                    &mut tids,
                    &mut eb,
                )
            };
            if rs != SiftStatus::Ok {
                return rs;
            }
            if d.n + n > d.cap {
                let cap = SIFT_SCOPE_OVERLAY_MAX_ROWS
                    .min((d.n + n).max(64u32.max(d.cap.saturating_mul(2))));
                let nb = (cap as usize) * size_of::<u64>();
                let np = if d.tids.is_null() {
                    unsafe {
                        crate::c_host::sift_host_alloc(
                            old.cast(),
                            ptr::null_mut(),
                            nb,
                            0,
                            false,
                            &mut eb,
                        )
                    }
                } else {
                    unsafe {
                        crate::c_host::sift_host_realloc(
                            d.tids.cast(),
                            ptr::null_mut(),
                            nb,
                            &mut eb,
                        )
                    }
                };
                if np.is_null() {
                    if !tids.is_null() {
                        unsafe { crate::c_host::sift_host_free(tids.cast()) };
                    }
                    return SiftStatus::ErrOom;
                }
                d.tids = np.cast();
                d.cap = cap;
            }
            for j in 0..n as usize {
                unsafe { *d.tids.add(d.n as usize) = *tids.add(usize::from(vis[j])) };
                d.n += 1;
            }
            if !tids.is_null() {
                unsafe { crate::c_host::sift_host_free(tids.cast()) };
            }
        }
        SiftStatus::Ok
    })();
    unsafe {
        let _ = sift_pg_mcxt_switch(old);
        let mut eb2 = SiftErrBuf::zeroed();
        let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb2);
        if st != SiftStatus::Ok {
            pg_rs_call(rel, |e| {
                *e = eb;
                st
            });
        }
    }
    ok
}

pub(super) unsafe fn bridge_build_release_slot(slot: i32) {
    let s = unsafe { sift_pg_w6a_bridge_shm_cached().cast::<BridgeShmState>() };
    if slot < 0 || s.is_null() {
        return;
    }
    let si = slot / SIFT_BRIDGE_STRIPE_BUILDS as i32;
    let idx = (slot % SIFT_BRIDGE_STRIPE_BUILDS as i32) as usize;
    let (mut pid, mut procno) = (0i32, 0i32);
    unsafe { sift_pg_w6a_proc_self(&mut pid, &mut procno) };
    unsafe {
        with_locked_stripe(s, si, true, |st| {
            let b = &mut st.builds[idx];
            if b.in_use && b.owner_pid == pid {
                b.in_use = false;
            }
        });
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_bridge_exit_cb() {
    let mut slots = [0i32; SIFT_BRIDGE_STRIPES * SIFT_BRIDGE_STRIPE_BUILDS];
    let n = unsafe { sift_rs_f2b_bhold_drain(slots.as_mut_ptr(), slots.len() as u32) };
    unsafe { sift_pg_w6a_phase_visit(3) };
    for &sl in &slots[..n as usize] {
        unsafe { bridge_build_release_slot(sl) };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_bridge_xact_cb(is_end: bool) {
    if is_end {
        unsafe { sift_rs_f2b_bridge_exit_cb() };
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f2b_bridge_subxact_cb(
    is_abort: bool,
    my_subid: u32,
    parent_subid: u32,
) {
    let mut rel = [0i32; SIFT_BRIDGE_STRIPES * SIFT_BRIDGE_STRIPE_BUILDS];
    unsafe { sift_pg_w6a_phase_visit(4) };
    let n = unsafe {
        sift_rs_f2b_bhold_subxact(
            is_abort,
            my_subid,
            parent_subid,
            rel.as_mut_ptr(),
            rel.len() as u32,
        )
    };
    for &sl in &rel[..n as usize] {
        unsafe { bridge_build_release_slot(sl) };
    }
}

/// Replaces `sift_f2s_bridge_build_begin` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_build_begin(rel: *mut c_void) -> i32 {
    unsafe { sift_pg_w6a_phase_visit(5) };
    let s = unsafe { bridge_get(true) };
    if s.is_null() || !sift_rs_f2b_bhold_has_room() {
        return -1;
    }
    unsafe { sift_pg_w6a_bridge_register_exit() };
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let (mut pid, mut procno) = (0i32, 0i32);
    unsafe { sift_pg_w6a_proc_self(&mut pid, &mut procno) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    let mut slot = -1i32;
    unsafe {
        sift_pg_w6a_bridge_lock(si, true, false);
        let st = &mut (*s).stripe[si as usize];
        bridge_reap_dead_builds(st);
        let mut free_i = 0usize;
        while free_i < SIFT_BRIDGE_STRIPE_BUILDS && st.builds[free_i].in_use {
            free_i += 1;
        }
        if free_i < SIFT_BRIDGE_STRIPE_BUILDS {
            let mut since = st.serial;
            for e in &st.entries {
                if e.in_use && !e.ready && loc_eq(e.locator, loc) && e.serial <= since {
                    since = e.serial - 1;
                }
            }
            st.builds[free_i] = BridgeBuild {
                in_use: true,
                owner_pid: pid,
                owner_procno: procno,
                locator: loc,
                since_serial: since,
            };
            slot = si * SIFT_BRIDGE_STRIPE_BUILDS as i32 + free_i as i32;
        }
        sift_pg_w6a_bridge_unlock(si, false);
    }
    if slot >= 0 {
        sift_rs_f2b_bhold_push(slot);
    }
    slot
}

/// Replaces `sift_f2s_bridge_build_end` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_build_end(slot: i32, defer_to_xact: bool) {
    unsafe { sift_pg_w6a_phase_visit(6) };
    if slot < 0 {
        return;
    }
    if defer_to_xact {
        unsafe { sift_pg_w6a_bridge_register_xact() };
        sift_rs_f2b_bhold_defer(slot, unsafe { sift_pg_w6a_cur_subxid() });
        return;
    }
    sift_rs_f2b_bhold_remove(slot);
    unsafe { bridge_build_release_slot(slot) };
}

/// Replaces `sift_f2s_bridge_drop_part` (`src/col/f2/scope/bridge.c`).
#[cfg(feature = "testing")]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_drop_part(rel: *mut c_void, part_id: u64) -> i32 {
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        return 0;
    }
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    let mut dropped = 0i32;
    unsafe {
        sift_pg_w6a_bridge_lock(si, true, false);
        for e in &mut (*s).stripe[si as usize].entries {
            if e.in_use && loc_eq(e.locator, loc) && e.part_id == part_id {
                e.in_use = false;
                dropped += 1;
            }
        }
        sift_pg_w6a_bridge_unlock(si, false);
    }
    dropped
}
