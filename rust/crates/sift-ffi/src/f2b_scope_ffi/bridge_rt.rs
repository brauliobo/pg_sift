//! Pure-Rust shared-memory compaction bridge for live scope summaries
//! (replaces 100% of `src/col/f2/scope/bridge.c`).

#![allow(unused_imports)]
use super::pg_host::{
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

use super::INVALID_BLOCK_NUMBER;
use super::build_cur_bridge_ffi::{
    sift_rs_f2b_bhold_defer, sift_rs_f2b_bhold_drain, sift_rs_f2b_bhold_has_room,
    sift_rs_f2b_bhold_push, sift_rs_f2b_bhold_remove, sift_rs_f2b_bhold_subxact,
    sift_rs_f2b_bridge_propagate_named, sift_rs_f2b_extents_overlap, sift_rs_f2b_part_dv_sig,
};
use super::cur_rt::sift_f2s_meta_map;
use super::cur_twohop_ffi::sift_rs_f2b_bridge_coverage_walk;
use super::delta_rt::sift_host_pg_mcxt_reset;
use super::named_parts_ffi::CBridgeDeletes;
use super::pg_leaf::{
    sift_host_current_mcxt, sift_host_pg_mcxt_delete, sift_pg_mcxt_create, sift_pg_mcxt_switch,
};
use super::scope_lineage_api::{
    sift_f2s_foreach_summary, sift_f2s_lineage_has_folded, sift_f2s_lineage_prune,
};
use super::slot_rt::{sift_f2s_gen_map_find, sift_f2s_gen_map_put};
use super::store_structs::CGenMap;
use super::w6_structs::{CExtVec, SIFT_BRIDGE_MAX_HOPS, SIFT_SCOPE_OVERLAY_MAX_ROWS};

#[allow(unused_imports)]
#[path = "bridge_rt_b.rs"]
mod b;
#[allow(unused_imports)]
pub use self::b::*;

pub(super) const SIFT_BRIDGE_MAX_EXTENTS: usize = 1024;
pub(super) const SIFT_BRIDGE_MAX_OLD: usize = 32;
pub(super) const SIFT_BRIDGE_MAX_NEW: usize = 8;
pub(super) const SIFT_BRIDGE_STRIPES: usize = 8;
pub(super) const SIFT_BRIDGE_STRIPE_SLOTS: usize = 32;
pub(super) const SIFT_BRIDGE_STRIPE_BUILDS: usize = 8;
pub(super) const SIFT_BRIDGE_CONSUMER_SLOTS: usize = 16;
pub(super) const SIFT_BRIDGE_WAIT_ITERS: i32 = 50;
pub(super) const SIFT_BRIDGE_WAIT_MS: i32 = 10;

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct BridgeBuild {
    in_use: bool,
    owner_pid: i32,
    owner_procno: i32,
    locator: CRelFileLocator,
    since_serial: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct BridgeConsumer {
    in_use: bool,
    owner_pid: i32,
    owner_procno: i32,
    base_loc: CRelFileLocator,
    index_oid: u32,
    snap_version: u64,
}

#[repr(C)]
#[derive(Copy, Clone)]
pub(super) struct BridgeEntry {
    in_use: bool,
    ready: bool,
    owner_pid: i32,
    owner_procno: i32,
    locator: CRelFileLocator,
    serial: u64,
    fence: u64,
    part_id: u64,
    nold: u32,
    nnew: u32,
    nextents: u32,
    extents: [CSiftExtent; SIFT_BRIDGE_MAX_EXTENTS],
    old_parts: [SiftPartDesc; SIFT_BRIDGE_MAX_OLD],
    new_gens: [u64; SIFT_BRIDGE_MAX_NEW],
    new_dv_sigs: [u64; SIFT_BRIDGE_MAX_NEW],
}

#[repr(C)]
pub(super) struct BridgeStripeState {
    serial: u64,
    entries: [BridgeEntry; SIFT_BRIDGE_STRIPE_SLOTS],
    builds: [BridgeBuild; SIFT_BRIDGE_STRIPE_BUILDS],
    consumers: [BridgeConsumer; SIFT_BRIDGE_CONSUMER_SLOTS],
}

#[repr(C)]
pub(super) struct BridgeShmState {
    stripe: [BridgeStripeState; SIFT_BRIDGE_STRIPES],
}

#[derive(Copy, Clone)]
pub(super) struct BridgeInputs {
    serial: u64,
    n: u32,
    gens: [u64; SIFT_BRIDGE_MAX_OLD],
    nnew: u32,
    new_gens: [u64; SIFT_BRIDGE_MAX_NEW],
    named: bool,
}

impl Default for BridgeInputs {
    fn default() -> Self {
        Self {
            serial: 0,
            n: 0,
            gens: [0; SIFT_BRIDGE_MAX_OLD],
            nnew: 0,
            new_gens: [0; SIFT_BRIDGE_MAX_NEW],
            named: false,
        }
    }
}

thread_local! {
    static BRIDGE_SKIP_LINEAGE: Cell<bool> = const { Cell::new(false) };
}

#[inline]
pub(super) fn loc_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}

#[inline]
pub(super) unsafe fn bridge_get(create: bool) -> *mut BridgeShmState {
    let mut ptr_out: *mut c_void = ptr::null_mut();
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_pg_w6a_bridge_shm(create, size_of::<BridgeShmState>(), &mut ptr_out, eb)
        });
    }
    ptr_out.cast()
}

#[inline]
pub(super) unsafe fn owner_alive(e: &BridgeEntry) -> bool {
    unsafe { sift_pg_w6a_proc_alive(e.owner_pid, e.owner_procno) }
}

pub(super) unsafe fn bridge_reap_dead_builds(st: &mut BridgeStripeState) {
    unsafe { sift_pg_w6a_phase_visit(0) };
    for b in &mut st.builds {
        if b.in_use && !unsafe { sift_pg_w6a_proc_alive(b.owner_pid, b.owner_procno) } {
            b.in_use = false;
        }
    }
}

pub(super) unsafe fn bridge_min_build_serial(st: &BridgeStripeState, loc: CRelFileLocator) -> u64 {
    let mut min_serial = u64::MAX;
    unsafe { sift_pg_w6a_phase_visit(1) };
    for b in &st.builds {
        if b.in_use
            && loc_eq(b.locator, loc)
            && unsafe { sift_pg_w6a_proc_alive(b.owner_pid, b.owner_procno) }
            && b.since_serial < min_serial
        {
            min_serial = b.since_serial;
        }
    }
    min_serial
}

pub(super) unsafe fn bridge_reap_dead(st: &mut BridgeStripeState) {
    for e in &mut st.entries {
        if e.in_use && !e.ready && !unsafe { owner_alive(e) } {
            e.in_use = false;
        }
    }
    for c in &mut st.consumers {
        if c.in_use && !unsafe { sift_pg_w6a_proc_alive(c.owner_pid, c.owner_procno) } {
            c.in_use = false;
        }
    }
}

pub(super) unsafe fn bridge_lock_stripe(
    s: *mut BridgeShmState,
    loc: CRelFileLocator,
) -> (i32, *mut BridgeStripeState) {
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    unsafe { sift_pg_w6a_bridge_lock(si, true, false) };
    let st = unsafe { &mut (*s).stripe[si as usize] };
    unsafe { bridge_reap_dead(st) };
    (si, st as *mut BridgeStripeState)
}

pub(super) unsafe fn with_locked_stripe<R>(
    s: *mut BridgeShmState,
    si: i32,
    exclusive: bool,
    f: impl FnOnce(&mut BridgeStripeState) -> R,
) -> R {
    unsafe { sift_pg_w6a_bridge_lock(si, exclusive, false) };
    let res = f(unsafe { &mut (*s).stripe[si as usize] });
    unsafe { sift_pg_w6a_bridge_unlock(si, false) };
    res
}

pub(super) unsafe fn consumer_slot_update(slot: i32, set_ver: bool, snap_version: u64) {
    if slot < 0 {
        return;
    }
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        return;
    }
    let si = slot / SIFT_BRIDGE_CONSUMER_SLOTS as i32;
    let idx = (slot % SIFT_BRIDGE_CONSUMER_SLOTS as i32) as usize;
    let (mut pid, mut procno) = (0i32, 0i32);
    unsafe { sift_pg_w6a_proc_self(&mut pid, &mut procno) };
    unsafe {
        with_locked_stripe(s, si, true, |st| {
            let c = &mut st.consumers[idx];
            if c.in_use && c.owner_pid == pid {
                if set_ver {
                    c.snap_version = snap_version;
                } else {
                    c.in_use = false;
                }
            }
        });
    }
}

pub(super) unsafe fn bridge_input_extents(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    ndesc: i32,
    ext: &mut CExtVec,
) -> bool {
    let mut cx: *mut c_void = ptr::null_mut();
    let cur = unsafe { sift_host_current_mcxt() };
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_mcxt_create(
                cur.cast(),
                c"sift bridge input extents".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        })
    };
    let mut ok = true;
    for i in 0..ndesc.max(0) as usize {
        if !ok {
            break;
        }
        let desc = unsafe { &*inputs.add(i * stride).cast::<SiftPartDesc>() };
        let old = unsafe { sift_pg_mcxt_switch(cx.cast()) };
        let (mut dvext, mut ndv, mut blocks, mut nblocks) =
            (ptr::null_mut(), 0i32, ptr::null_mut(), 0i32);
        let mut eb = SiftErrBuf::zeroed();
        let st = unsafe {
            sift_pg_w6a_bridge_part_extents(
                rel,
                part_id,
                desc,
                &mut dvext,
                &mut ndv,
                &mut blocks,
                &mut nblocks,
                &mut eb,
            )
        };
        unsafe {
            let _ = sift_pg_mcxt_switch(old);
        }
        if st != SiftStatus::Ok {
            unsafe {
                let mut eb2 = SiftErrBuf::zeroed();
                let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb2);
                pg_rs_call(rel, |e| {
                    *e = eb;
                    st
                });
            }
        }
        ok = (ext.n + nblocks + ndv + 1) as usize <= SIFT_BRIDGE_MAX_EXTENTS;
        if ok {
            unsafe {
                for j in 0..nblocks.max(0) as usize {
                    let e = *blocks.add(j);
                    pg_rs_call(rel, |e2| {
                        sift_pg_w6a_ext_vec_add(ext, e.start, e.nblocks, e2)
                    });
                }
                if (desc.flags & SIFT_PART_FLAG_PACKED_SLOT as u16) != 0 {
                    pg_rs_call(rel, |e2| {
                        sift_pg_w6a_ext_vec_add(ext, desc.header_blk, 1, e2)
                    });
                }
                for j in 0..ndv.max(0) as usize {
                    let e = *dvext.add(j);
                    pg_rs_call(rel, |e2| {
                        sift_pg_w6a_ext_vec_add(ext, e.start, e.nblocks, e2)
                    });
                }
            }
        }
        unsafe { pg_rs_call(rel, |eb| sift_host_pg_mcxt_reset(cx.cast(), eb)) };
    }
    unsafe { pg_rs_call(rel, |eb| sift_host_pg_mcxt_delete(cx.cast(), eb)) };
    ok
}

#[inline]
pub(super) fn part_dv_sig(d: &SiftPartDesc, stream_len: u32) -> u64 {
    sift_rs_f2b_part_dv_sig(d.part_gen, d.dv_blk, stream_len, d.dv_gen, d.ndead)
}

/// Replaces `sift_f2s_bridge_begin` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_begin(
    rel: *mut c_void,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const SiftPartDesc,
    nnew: i32,
) -> i32 {
    unsafe { sift_pg_w6a_phase_visit(2) };
    if nold <= 0 || nold as usize > SIFT_BRIDGE_MAX_OLD || nnew as usize > SIFT_BRIDGE_MAX_NEW {
        return -1;
    }
    let s = unsafe { bridge_get(true) };
    if s.is_null() {
        return -1;
    }
    let mut ext = CExtVec {
        ext: ptr::null_mut(),
        n: 0,
        cap: 0,
    };
    if !unsafe { bridge_input_extents(rel, part_id, inputs, stride, nold, &mut ext) } {
        if !ext.ext.is_null() {
            unsafe { sift_host_free(ext.ext) };
        }
        return -1;
    }
    let mut new_sigs = [0u64; SIFT_BRIDGE_MAX_NEW];
    for i in 0..nnew.max(0) as usize {
        let out_d = unsafe { &*outputs.add(i) };
        let mut slen = 0u32;
        if out_d.dv_blk != INVALID_BLOCK_NUMBER {
            unsafe {
                pg_rs_call(rel, |eb| {
                    sift_pg_w6a_dv_stream_len(rel, out_d.dv_blk, &mut slen, eb)
                })
            };
        }
        new_sigs[i] = part_dv_sig(out_d, slen);
    }
    let fence = unsafe { sift_pg_w6a_top_fxid() };
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let (mut pid, mut procno) = (0i32, 0i32);
    unsafe { sift_pg_w6a_proc_self(&mut pid, &mut procno) };
    let (si, st_ptr) = unsafe { bridge_lock_stripe(s, loc) };
    let st = unsafe { &mut *st_ptr };
    let mut slot = -1i32;
    for i in 0..SIFT_BRIDGE_STRIPE_SLOTS {
        if !st.entries[i].in_use {
            slot = i as i32;
            break;
        }
    }
    if slot >= 0 {
        st.serial += 1;
        let serial = st.serial;
        let e = &mut st.entries[slot as usize];
        e.in_use = true;
        e.ready = false;
        e.serial = serial;
        e.fence = fence;
        e.owner_pid = pid;
        e.owner_procno = procno;
        e.locator = loc;
        e.part_id = part_id;
        e.nold = nold as u32;
        e.nnew = nnew as u32;
        e.nextents = ext.n as u32;
        if ext.n > 0 {
            unsafe {
                ptr::copy_nonoverlapping(
                    ext.ext.cast::<CSiftExtent>(),
                    e.extents.as_mut_ptr(),
                    ext.n as usize,
                )
            };
        }
        for j in 0..nold as usize {
            unsafe {
                ptr::copy_nonoverlapping(
                    inputs.add(j * stride).cast::<SiftPartDesc>(),
                    &mut e.old_parts[j],
                    1,
                )
            };
        }
        for j in 0..nnew as usize {
            e.new_gens[j] = unsafe { (*outputs.add(j)).part_gen };
            e.new_dv_sigs[j] = new_sigs[j];
        }
        slot += si * SIFT_BRIDGE_STRIPE_SLOTS as i32;
    }
    unsafe {
        sift_pg_w6a_bridge_unlock(si, false);
        if !ext.ext.is_null() {
            sift_host_free(ext.ext);
        }
    }
    slot
}

/// Replaces `sift_f2s_bridge_finish` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_finish(slot: i32, committed: bool) {
    if slot < 0 {
        return;
    }
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        return;
    }
    let si = slot / SIFT_BRIDGE_STRIPE_SLOTS as i32;
    let idx = (slot % SIFT_BRIDGE_STRIPE_SLOTS as i32) as usize;
    unsafe {
        sift_pg_w6a_bridge_lock(si, true, false);
        let e = &mut (*s).stripe[si as usize].entries[idx];
        e.ready = committed;
        e.in_use = committed;
        sift_pg_w6a_bridge_unlock(si, false);
        sift_pg_w6a_bridge_cv_broadcast(si);
    }
}

/// Replaces `sift_f2s_bridge_fence` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_fence(
    rel: *mut c_void,
    start: u32,
    nblocks: u32,
    release: u64,
) -> bool {
    let s = unsafe { sift_pg_w6a_bridge_shm_cached().cast::<BridgeShmState>() };
    if s.is_null() {
        return false;
    }
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    let mut held = false;
    unsafe {
        sift_pg_w6a_bridge_lock(si, false, true);
        let st = &(*s).stripe[si as usize];
        for e in &st.entries {
            if held {
                break;
            }
            if !e.in_use
                || !loc_eq(e.locator, loc)
                || !(e.ready || owner_alive(e))
                || super::absorb_rt::sift_pg_fxid_precedes(release, e.fence)
            {
                continue;
            }
            held =
                sift_rs_f2b_extents_overlap(e.extents.as_ptr().cast(), e.nextents, start, nblocks);
        }
        sift_pg_w6a_bridge_unlock(si, true);
    }
    held
}

/// Replaces `sift_f2s_bridge_attach` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_attach() {
    let _ = unsafe { bridge_get(false) };
}

/// Replaces `sift_f2s_bridge_needed` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_needed(rel: *mut c_void) -> bool {
    let (mut is_col_or_tbl, mut is_scoped, mut has_deps) = (false, false, false);
    unsafe {
        pg_rs_call(rel, |eb| {
            sift_pg_w6a_bridge_rel_flags(rel, &mut is_col_or_tbl, &mut is_scoped, &mut has_deps, eb)
        });
    }
    if !is_col_or_tbl {
        return false;
    }
    if is_scoped || has_deps || unsafe { sift_f2s_lineage_has_consumers(rel) } {
        return true;
    }
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        return false;
    }
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    unsafe {
        sift_pg_w6a_bridge_lock(si, false, false);
        let active = bridge_min_build_serial(&(*s).stripe[si as usize], loc) != u64::MAX;
        sift_pg_w6a_bridge_unlock(si, false);
        active
    }
}

/// Replaces `sift_f2s_lineage_consumer_begin` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_consumer_begin(base: *mut c_void, index_oid: u32) -> i32 {
    let s = unsafe { bridge_get(true) };
    if s.is_null() {
        return -1;
    }
    let loc = unsafe { sift_pg_rel_locator(base) };
    let (mut pid, mut procno) = (0i32, 0i32);
    unsafe { sift_pg_w6a_proc_self(&mut pid, &mut procno) };
    let (si, st_ptr) = unsafe { bridge_lock_stripe(s, loc) };
    let st = unsafe { &mut *st_ptr };
    let mut slot = -1i32;
    for i in 0..SIFT_BRIDGE_CONSUMER_SLOTS {
        if !st.consumers[i].in_use {
            st.consumers[i] = BridgeConsumer {
                in_use: true,
                owner_pid: pid,
                owner_procno: procno,
                base_loc: loc,
                index_oid,
                snap_version: 0,
            };
            slot = si * SIFT_BRIDGE_CONSUMER_SLOTS as i32 + i as i32;
            break;
        }
    }
    unsafe { sift_pg_w6a_bridge_unlock(si, false) };
    slot
}

/// Replaces `sift_f2s_lineage_consumer_set_version` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_consumer_set_version(slot: i32, snap_version: u64) {
    unsafe { consumer_slot_update(slot, true, snap_version) };
}

/// Replaces `sift_f2s_lineage_consumer_end` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_consumer_end(slot: i32) {
    unsafe { consumer_slot_update(slot, false, 0) };
}

/// Replaces `sift_f2s_lineage_has_consumers` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_lineage_has_consumers(base: *mut c_void) -> bool {
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        return false;
    }
    let loc = unsafe { sift_pg_rel_locator(base) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    let mut any = false;
    unsafe {
        sift_pg_w6a_bridge_lock(si, false, false);
        for c in &(*s).stripe[si as usize].consumers {
            if c.in_use
                && loc_eq(c.base_loc, loc)
                && sift_pg_w6a_proc_alive(c.owner_pid, c.owner_procno)
            {
                any = true;
                break;
            }
        }
        sift_pg_w6a_bridge_unlock(si, false);
    }
    any
}

pub(super) unsafe extern "C" fn mark_summary_cb(summary_raw: *const c_void, arg: *mut c_void) {
    let summary = unsafe { &*summary_raw.cast::<SiftScopeMetaC>() };
    let inputs = unsafe {
        core::slice::from_raw_parts_mut(arg.cast::<BridgeInputs>(), SIFT_BRIDGE_STRIPE_SLOTS)
    };
    let old = unsafe { sift_pg_mcxt_switch(summary.owner.cast()) };
    let mut gens = CGenMap {
        gen_arr: ptr::null_mut(),
        val_arr: ptr::null_mut(),
        mask: 0,
        _pad: 0,
    };
    unsafe { sift_f2s_meta_map(summary, &mut gens) };
    for inp in inputs.iter_mut() {
        for j in 0..inp.n as usize {
            if inp.named {
                break;
            }
            let mut at = 0u32;
            inp.named = unsafe { sift_f2s_gen_map_find(&gens, inp.gens[j], &mut at) };
        }
    }
    unsafe {
        let _ = sift_pg_mcxt_switch(old);
    }
}

/// Replaces `sift_f2s_bridge_prune` (`src/col/f2/scope/bridge.c`).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_bridge_prune(rel: *mut c_void) {
    let prune_lineage = !BRIDGE_SKIP_LINEAGE.with(Cell::get);
    let s = unsafe { bridge_get(false) };
    if s.is_null() {
        if prune_lineage {
            unsafe { sift_f2s_lineage_prune(rel) };
        }
        return;
    }
    let loc = unsafe { sift_pg_rel_locator(rel) };
    let si = unsafe { sift_pg_w6a_bridge_stripe(&loc) };
    let mut inputs = [BridgeInputs::default(); SIFT_BRIDGE_STRIPE_SLOTS];
    let mut have = false;
    unsafe {
        sift_pg_w6a_bridge_lock(si, false, false);
        let st = &(*s).stripe[si as usize];
        let min_build = bridge_min_build_serial(st, loc);
        for i in 0..SIFT_BRIDGE_STRIPE_SLOTS {
            let e = &st.entries[i];
            if !e.in_use || !e.ready || !loc_eq(e.locator, loc) {
                continue;
            }
            inputs[i].serial = e.serial;
            inputs[i].n = e.nold;
            inputs[i].nnew = e.nnew;
            inputs[i].named = e.serial > min_build;
            for j in 0..e.nnew as usize {
                inputs[i].new_gens[j] = e.new_gens[j];
            }
            for j in 0..e.nold as usize {
                inputs[i].gens[j] = e.old_parts[j].part_gen;
            }
            have |= !inputs[i].named;
        }
        sift_pg_w6a_bridge_unlock(si, false);
    }
    if !have {
        if prune_lineage {
            unsafe { sift_f2s_lineage_prune(rel) };
        }
        return;
    }
    if unsafe { sift_f2s_lineage_has_consumers(rel) } {
        return;
    }
    let mut cx: *mut c_void = ptr::null_mut();
    let old = unsafe {
        let cur = sift_host_current_mcxt();
        pg_rs_call(rel, |eb| {
            sift_pg_mcxt_create(
                cur.cast(),
                c"sift scope bridge refs".as_ptr(),
                false,
                &mut cx,
                eb,
            )
        });
        sift_pg_mcxt_switch(cx.cast())
    };
    unsafe { pg_rs_call(rel, |eb| sift_pg_horizon_vac_begin(rel, eb)) };
    let all_read =
        unsafe { sift_f2s_foreach_summary(rel, Some(mark_summary_cb), inputs.as_mut_ptr().cast()) };
    if all_read {
        let mut old_ptrs = [ptr::null::<u64>(); SIFT_BRIDGE_STRIPE_SLOTS];
        let mut old_lens = [0u32; SIFT_BRIDGE_STRIPE_SLOTS];
        let mut new_ptrs = [ptr::null::<u64>(); SIFT_BRIDGE_STRIPE_SLOTS];
        let mut new_lens = [0u32; SIFT_BRIDGE_STRIPE_SLOTS];
        let mut named = [false; SIFT_BRIDGE_STRIPE_SLOTS];
        for i in 0..SIFT_BRIDGE_STRIPE_SLOTS {
            old_ptrs[i] = inputs[i].gens.as_ptr();
            old_lens[i] = inputs[i].n;
            new_ptrs[i] = inputs[i].new_gens.as_ptr();
            new_lens[i] = inputs[i].nnew;
            named[i] = inputs[i].named;
        }
        unsafe {
            sift_rs_f2b_bridge_propagate_named(
                old_ptrs.as_ptr(),
                old_lens.as_ptr(),
                new_ptrs.as_ptr(),
                new_lens.as_ptr(),
                named.as_mut_ptr(),
                SIFT_BRIDGE_STRIPE_SLOTS as u32,
                SIFT_BRIDGE_MAX_HOPS,
            );
        }
        for i in 0..SIFT_BRIDGE_STRIPE_SLOTS {
            inputs[i].named = named[i];
        }
    }
    unsafe {
        super::store_structs::sift_pg_horizon_vac_end(rel);
        let _ = sift_pg_mcxt_switch(old);
        pg_rs_call(rel, |eb| sift_host_pg_mcxt_delete(cx.cast(), eb));
    }
    if all_read {
        unsafe {
            sift_pg_w6a_bridge_lock(si, true, false);
            let st = &mut (*s).stripe[si as usize];
            bridge_reap_dead_builds(st);
            let min_build = bridge_min_build_serial(st, loc);
            for i in 0..SIFT_BRIDGE_STRIPE_SLOTS {
                if inputs[i].n > 0
                    && !inputs[i].named
                    && inputs[i].serial <= min_build
                    && st.entries[i].serial == inputs[i].serial
                {
                    st.entries[i].in_use = false;
                }
            }
            sift_pg_w6a_bridge_unlock(si, false);
        }
    }
    if prune_lineage {
        unsafe { sift_f2s_lineage_prune(rel) };
    }
}
