use super::INVALID_BLOCK_NUMBER;

use crate::scope::store::Phase;
use crate::scope::store::abi::SIFT_BRIDGE_MAX_HOPS;
use crate::scope::store::build_cur::sift_rs_f2b_extents_overlap;
use crate::scope::store::lineage::api::{sift_f2s_foreach_summary, sift_f2s_lineage_prune};
use crate::scope::store::pg::{
    sift_pg_horizon_vac_begin, sift_pg_w6a_bridge_cv_broadcast, sift_pg_w6a_bridge_lock,
    sift_pg_w6a_bridge_part_extents, sift_pg_w6a_bridge_rel_flags, sift_pg_w6a_bridge_shm,
    sift_pg_w6a_bridge_shm_cached, sift_pg_w6a_bridge_stripe, sift_pg_w6a_bridge_unlock, sift_pg_w6a_dv_stream_len,
    sift_pg_w6a_proc_alive, sift_pg_w6a_proc_self, sift_pg_w6a_top_fxid,
};
use crate::scope::store::types::CGenMap;
use crate::shared::SiftPartDesc;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::{CRelFileLocator, CSiftExtent};

use sift_f2_scope_store::cur_bridge_alg::propagate_bridge_named;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
pub mod bridge_lifecycle;
pub use self::bridge_lifecycle::*;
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
#[derive(Copy, Clone)]
#[repr(C)]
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
#[inline]
pub(super) fn loc_eq(a: CRelFileLocator, b: CRelFileLocator) -> bool {
    a.spc_oid == b.spc_oid && a.db_oid == b.db_oid && a.rel_number == b.rel_number
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) bridge_get(create: bool) -> *mut BridgeShmState => { let mut ptr_out = ptr::null_mut(); { crate::pg_try_fn(core::ptr::null_mut(), || { sift_pg_w6a_bridge_shm(create, size_of::<BridgeShmState>(), &mut ptr_out) }); } ptr_out.cast() };
}
#[inline]
pub(super) fn owner_alive(e: &BridgeEntry) -> bool {
    sift_pg_w6a_proc_alive(e.owner_pid, e.owner_procno)
}
pub(super) fn bridge_reap_dead_builds(st: &mut BridgeStripeState) {
    Phase::ReapDeadBuilds.visit();
    for b in &mut st.builds {
        if b.in_use && !sift_pg_w6a_proc_alive(b.owner_pid, b.owner_procno) {
            b.in_use = false;
        }
    }
}
pub(super) fn bridge_min_build_serial(st: &BridgeStripeState, loc: CRelFileLocator) -> u64 {
    let mut min_serial = u64::MAX;
    Phase::MinBuildSerial.visit();
    for b in &st.builds {
        if b.in_use
            && loc_eq(b.locator, loc)
            && sift_pg_w6a_proc_alive(b.owner_pid, b.owner_procno)
            && b.since_serial < min_serial
        {
            min_serial = b.since_serial;
        }
    }
    min_serial
}
pub(super) fn bridge_reap_dead(st: &mut BridgeStripeState) {
    for e in &mut st.entries {
        if e.in_use && !e.ready && !owner_alive(e) {
            e.in_use = false;
        }
    }
    for c in &mut st.consumers {
        if c.in_use && !sift_pg_w6a_proc_alive(c.owner_pid, c.owner_procno) {
            c.in_use = false;
        }
    }
}
crate::scope::store::pg::pg_safe_fns! {
    pub(super) bridge_lock_stripe(s: &mut BridgeShmState, loc: CRelFileLocator) -> (i32, &mut BridgeStripeState) => { let si = { sift_pg_w6a_bridge_stripe(&loc) }; sift_pg_w6a_bridge_lock(si, true, false); let st = &mut s.stripe[si as usize]; bridge_reap_dead(st); (si, st) };
}
pub(super) fn with_locked_stripe<R>(
    s: &mut BridgeShmState,
    si: i32,
    exclusive: bool,
    f: impl FnOnce(&mut BridgeStripeState) -> R,
) -> R {
    sift_pg_w6a_bridge_lock(si, exclusive, false);
    let res = f(&mut s.stripe[si as usize]);
    sift_pg_w6a_bridge_unlock(si, false);
    res
}
pub(super) fn consumer_slot_update(slot: i32, set_ver: bool, snap_version: u64) {
    if slot < 0 {
        return;
    }
    let s = bridge_get(false);
    if s.is_null() {
        return;
    }
    let (si, idx, pid) = slot_stripe_pid(slot, SIFT_BRIDGE_CONSUMER_SLOTS);
    with_locked_stripe(unsafe { &mut *s }, si, true, |st| {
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
pub(super) fn slot_stripe_pid(slot: i32, per_stripe: usize) -> (i32, usize, i32) {
    let (mut pid, mut procno) = (0i32, 0i32);
    sift_pg_w6a_proc_self(&mut pid, &mut procno);
    (slot / per_stripe as i32, (slot % per_stripe as i32) as usize, pid)
}
fn bridge_input_extents(
    rel: &HostRel,
    part_id: u64,
    inputs: &[u8],
    stride: usize,
    ndesc: usize,
) -> Result<Option<Vec<CSiftExtent>>, sift_host::SiftError> {
    unsafe {
        let cx = crate::scope::store::common::mcxt_create_child(c"sift bridge input extents", false)?;
        let mut ext = Vec::new();
        let res = (0..ndesc).try_fold(true, |ok, i| {
            if !ok {
                return Ok(false);
            }
            let desc = &*inputs.as_ptr().add(i * stride).cast::<SiftPartDesc>();
            let old = sift_pg_base::pg::PgMcxtGuard::switch(cx);
            let read = sift_pg_w6a_bridge_part_extents(rel, part_id, desc, &mut ext, SIFT_BRIDGE_MAX_EXTENTS);
            drop(old);
            let fits = read?;
            host_mcxt_reset(cx)?;
            Ok::<_, sift_host::SiftError>(fits)
        });
        host_mcxt_delete(cx)?;
        Ok(res?.then_some(ext))
    }
}
#[inline]
pub(super) fn part_dv_sig(d: &SiftPartDesc, stream_len: u32) -> u64 {
    sift_f2_scope_store::cur_bridge_alg::part_dv_signature(d.part_gen, d.dv_blk, stream_len, d.dv_gen, d.ndead)
}
pub unsafe fn sift_f2s_bridge_begin(
    rel: *mut HostRel,
    part_id: u64,
    inputs: *const u8,
    stride: usize,
    nold: i32,
    outputs: *const SiftPartDesc,
    nnew: i32,
) -> i32 {
    unsafe {
        Phase::BridgeBegin.visit();
        if nold <= 0 || nold as usize > SIFT_BRIDGE_MAX_OLD || nnew as usize > SIFT_BRIDGE_MAX_NEW {
            return -1;
        }
        let s = bridge_get(true);
        if s.is_null() {
            return -1;
        }
        let Some((ext, new_sigs)) = crate::pg_result_val(rel.as_ref(), || {
            let in_bytes = opt_slice(inputs, (nold as usize) * stride);
            let Some(ext) = bridge_input_extents(&*rel, part_id, in_bytes, stride, nold as usize)? else {
                return Ok(None);
            };
            let mut new_sigs = [0u64; SIFT_BRIDGE_MAX_NEW];
            for (i, d) in opt_slice(outputs, nnew as usize).iter().enumerate() {
                let mut len = 0;
                if d.dv_blk != INVALID_BLOCK_NUMBER {
                    sift_pg_w6a_dv_stream_len(&*rel, d.dv_blk, &mut len)?;
                }
                new_sigs[i] = part_dv_sig(d, len);
            }
            Ok(Some((ext, new_sigs)))
        }) else {
            return -1;
        };
        let fence = sift_pg_w6a_top_fxid();
        let loc = (*rel).locator();
        let (mut pid, mut procno) = (0i32, 0i32);
        sift_pg_w6a_proc_self(&mut pid, &mut procno);
        let (si, st_ptr) = bridge_lock_stripe(&mut *s, loc);
        let st = &mut *st_ptr;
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
            e.nextents = ext.len() as u32;
            e.extents[..ext.len()].copy_from_slice(&ext);
            for j in 0..nold as usize {
                sift_pg_base::guard::copy_opt(inputs.add(j * stride).cast::<SiftPartDesc>(), &mut e.old_parts[j], 1);
            }
            let outputs_s = sift_pg_base::guard::opt_slice(outputs, nnew as usize);
            for j in 0..nnew as usize {
                e.new_gens[j] = outputs_s[j].part_gen;
                e.new_dv_sigs[j] = new_sigs[j];
            }
            slot += si * SIFT_BRIDGE_STRIPE_SLOTS as i32;
        }
        sift_pg_w6a_bridge_unlock(si, false);
        slot
    }
}
pub extern "C" fn sift_f2s_bridge_finish(slot: i32, committed: bool) {
    if slot < 0 {
        return;
    }
    let s = bridge_get(false);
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
pub extern "C" fn sift_f2s_bridge_fence(rel: Option<&HostRel>, start: u32, nblocks: u32, release: u64) -> bool {
    let Some(rel) = rel else {
        return false;
    };
    let rel = rel.as_ptr();
    unsafe {
        let s = sift_pg_w6a_bridge_shm_cached().cast::<BridgeShmState>();
        if s.is_null() {
            return false;
        }
        let loc = (*rel).locator();
        let si = sift_pg_w6a_bridge_stripe(&loc);
        let mut held = false;
        {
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
                held = sift_rs_f2b_extents_overlap(
                    opt_slice(e.extents.as_ptr().cast(), e.nextents as usize),
                    start,
                    nblocks,
                );
            }
            sift_pg_w6a_bridge_unlock(si, true);
        }
        held
    }
}
pub fn sift_f2s_bridge_attach() {
    let _ = bridge_get(false);
}
pub unsafe extern "C" fn sift_f2s_bridge_needed(rel: *mut HostRel) -> bool {
    unsafe {
        let (mut is_col_or_tbl, mut is_scoped, mut has_deps) = (false, false, false);
        crate::pg_result(rel, || {
            sift_pg_w6a_bridge_rel_flags(&*rel, &mut is_col_or_tbl, &mut is_scoped, &mut has_deps)
        });
        if !is_col_or_tbl {
            return false;
        }
        if is_scoped || has_deps || sift_f2s_lineage_has_consumers(&*rel) {
            return true;
        }
        let s = bridge_get(false);
        if s.is_null() {
            return false;
        }
        let loc = (*rel).locator();
        let si = sift_pg_w6a_bridge_stripe(&loc);
        {
            sift_pg_w6a_bridge_lock(si, false, false);
            let active = bridge_min_build_serial(&(*s).stripe[si as usize], loc) != u64::MAX;
            sift_pg_w6a_bridge_unlock(si, false);
            active
        }
    }
}
pub(crate) fn sift_f2s_lineage_consumer_begin(base: Option<&sift_abi::HostRel>, index_oid: u32) -> i32 {
    let s = bridge_get(true);
    if s.is_null() {
        return -1;
    }
    let Some(base) = base else { return -1 };
    let loc = base.locator();
    let (mut pid, mut procno) = (0i32, 0i32);
    sift_pg_w6a_proc_self(&mut pid, &mut procno);
    let (si, st_ptr) = unsafe { bridge_lock_stripe(&mut *s, loc) };
    let st = st_ptr;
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
    sift_pg_w6a_bridge_unlock(si, false);
    slot
}
pub(crate) fn sift_f2s_lineage_consumer_set_version(slot: i32, snap_version: u64) {
    consumer_slot_update(slot, true, snap_version);
}
pub(crate) fn sift_f2s_lineage_consumer_end(slot: i32) {
    consumer_slot_update(slot, false, 0);
}
pub fn sift_f2s_lineage_has_consumers(base: &HostRel) -> bool {
    unsafe {
        let s = bridge_get(false);
        if s.is_null() {
            return false;
        }
        let loc = base.locator();
        let si = sift_pg_w6a_bridge_stripe(&loc);
        let mut any = false;
        sift_pg_w6a_bridge_lock(si, false, false);
        for c in &(*s).stripe[si as usize].consumers {
            if c.in_use && loc_eq(c.base_loc, loc) && sift_pg_w6a_proc_alive(c.owner_pid, c.owner_procno) {
                any = true;
                break;
            }
        }
        sift_pg_w6a_bridge_unlock(si, false);
        any
    }
}
sift_pg_base::pg_plain_fns! {
    pub sift_f2s_bridge_prune(rel: *mut HostRel) -> () => { bridge_prune({ &*rel }, true); };
}
pub(super) fn bridge_prune(host: &HostRel, prune_lineage: bool) {
    unsafe {
        let rel = host.as_ptr();
        let s = bridge_get(false);
        if s.is_null() {
            if prune_lineage {
                {
                    sift_f2s_lineage_prune(&*rel)
                };
            }
            return;
        }
        let loc = host.locator();
        let si = { sift_pg_w6a_bridge_stripe(&loc) };
        let mut inputs = [BridgeInputs::default(); SIFT_BRIDGE_STRIPE_SLOTS];
        let mut have = false;
        {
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
                {
                    sift_f2s_lineage_prune(&*rel)
                };
            }
            return;
        }
        if sift_f2s_lineage_has_consumers(host) {
            return;
        }
        let (cx, old) = {
            crate::f2::scope::store::common::mcxt_create_switch(
                rel.cast::<sift_abi::HostRel>().as_ref(),
                c"sift scope bridge refs",
                false,
            )
        };
        {
            crate::pg_result(rel, || sift_pg_horizon_vac_begin(rel))
        };
        let all_read = sift_f2s_foreach_summary(&*rel, |summary| {
            let old = sift_pg_base::pg::PgMcxtGuard::switch(summary.owner);
            let gens = crate::pg_result_val(rel.as_ref(), || CGenMap::from_summary(summary));
            for inp in inputs.iter_mut() {
                for j in 0..inp.n as usize {
                    if inp.named {
                        break;
                    }
                    inp.named = gens.find(inp.gens[j]).is_some();
                }
            }
            drop(old);
        });
        if all_read {
            let mut named = inputs.each_ref().map(|input| input.named);
            let old: Vec<&[u64]> = inputs.iter().map(|input| &input.gens[..input.n as usize]).collect();
            let new: Vec<&[u64]> = inputs.iter().map(|input| &input.new_gens[..input.nnew as usize]).collect();
            propagate_bridge_named(&old, &new, &mut named, SIFT_BRIDGE_MAX_HOPS as usize);
            for (input, named) in inputs.iter_mut().zip(named) {
                input.named = named;
            }
        }
        crate::scope::store::types::sift_pg_horizon_vac_end(rel);
        drop(old);
        crate::pg_result(rel, || host_mcxt_delete(cx.cast()));
        if all_read {
            {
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
            {
                sift_f2s_lineage_prune(&*rel)
            };
        }
    }
}
