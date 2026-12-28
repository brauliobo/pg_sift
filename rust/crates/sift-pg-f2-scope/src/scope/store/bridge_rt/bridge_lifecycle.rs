use super::super::INVALID_BLOCK_NUMBER;
use super::super::cur_twohop::{SiftRsF2bBridgeCoverageWalkArgs, sift_rs_f2b_bridge_coverage_walk};
use super::super::named_parts::CBridgeDeletes;
use super::super::pg_leaf::{sift_host_pg_mcxt_delete, sift_pg_mcxt_switch};
use super::super::slot_rt::sift_f2s_gen_map_put;
use super::*;
use crate::scope::store::Phase;
use crate::scope::store::abi::{SIFT_BRIDGE_MAX_HOPS, SIFT_SCOPE_OVERLAY_MAX_ROWS};
use crate::scope::store::build_cur::{
    sift_rs_f2b_bhold_defer, sift_rs_f2b_bhold_drain, sift_rs_f2b_bhold_has_room,
    sift_rs_f2b_bhold_push, sift_rs_f2b_bhold_remove, sift_rs_f2b_bhold_subxact,
};
use crate::scope::store::lineage::api::sift_f2s_lineage_has_folded;
use crate::scope::store::pg::{
    sift_pg_rel_locator, sift_pg_w6a_bridge_cv_cancel, sift_pg_w6a_bridge_cv_prepare,
    sift_pg_w6a_bridge_cv_sleep, sift_pg_w6a_bridge_lock, sift_pg_w6a_bridge_register_exit,
    sift_pg_w6a_bridge_register_xact, sift_pg_w6a_bridge_shm_cached, sift_pg_w6a_bridge_stripe,
    sift_pg_w6a_bridge_unlock, sift_pg_w6a_cur_subxid, sift_pg_w6a_dv_stream_len,
    sift_pg_w6a_part_read_tids, sift_pg_w6a_proc_self,
};
use crate::scope::store::types::CGenMap;
use crate::shared::SiftPartDesc;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_rs_call;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_f2s_bridge_prune_shm(rel: *mut HostRel) {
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
pub(crate) struct SiftF2sBridgeLookupArgs<'a0, 'a1, 'a2> {
    pub(crate) rel: *mut HostRel,
    pub(crate) old_gen: u64,
    pub(crate) out_desc: *mut SiftPartDesc,
    pub(crate) out_part_id: &'a0 mut u64,
    pub(crate) out_old_parts: *mut SiftPartDesc,
    pub(crate) out_nold: &'a1 mut u32,
    pub(crate) out_new_gens: *mut u64,
    pub(crate) out_new_dv_sigs: *mut u64,
    pub(crate) out_nnew: &'a2 mut u32,
}
pub(crate) unsafe fn sift_f2s_bridge_lookup(
    SiftF2sBridgeLookupArgs {
        rel,
        old_gen,
        out_desc,
        out_part_id,
        out_old_parts,
        out_nold,
        out_new_gens,
        out_new_dv_sigs,
        out_nnew,
    }: SiftF2sBridgeLookupArgs<'_, '_, '_>,
) -> bool {
    unsafe {
        let s = bridge_get(false);
        if s.is_null() || { sift_f2s_lineage_has_folded(rel, &old_gen, 1, true, ptr::null_mut()) } {
            return false;
        }
        let loc = sift_pg_rel_locator(rel);
        let si = sift_pg_w6a_bridge_stripe(&loc);
        sift_pg_w6a_bridge_cv_prepare(si);
        for _ in 0..SIFT_BRIDGE_WAIT_ITERS {
            let (mut pending, mut found) = (false, false);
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
            if found || !pending {
                sift_pg_w6a_bridge_cv_cancel();
                return found;
            }
            sift_pg_w6a_bridge_cv_sleep(si, SIFT_BRIDGE_WAIT_MS);
        }
        sift_pg_w6a_bridge_cv_cancel();
        false
    }
}
#[derive(Debug)]
pub struct BridgeCovLookupCbArgs {
    pub ctx: *mut c_void,
    pub gen_val: u64,
    pub found_out: *mut bool,
    pub old_gens: *mut u64,
    pub old_rows: *mut u64,
    pub nold_out: *mut u32,
    pub new_gens: *mut u64,
    pub nnew_out: *mut u32,
    pub _err: *mut SiftErrBuf,
}
pub(super) unsafe fn bridge_cov_lookup_cb(
    BridgeCovLookupCbArgs {
        ctx,
        gen_val,
        found_out,
        old_gens,
        old_rows,
        nold_out,
        new_gens,
        nnew_out,
        _err,
    }: BridgeCovLookupCbArgs,
) -> SiftStatus {
    unsafe {
        let mut desc: SiftPartDesc = FromZeros::new_zeroed();
        let mut inputs: [SiftPartDesc; SIFT_BRIDGE_MAX_OLD] = FromZeros::new_zeroed();
        let mut part_id = 0u64;
        let mut sigs = [0u64; SIFT_BRIDGE_MAX_NEW];
        let (mut nold, mut nnew) = (0u32, 0u32);
        let found = sift_f2s_bridge_lookup(SiftF2sBridgeLookupArgs {
            rel: ctx.cast(),
            old_gen: gen_val,
            out_desc: &mut desc,
            out_part_id: &mut part_id,
            out_old_parts: inputs.as_mut_ptr(),
            out_nold: &mut nold,
            out_new_gens: new_gens,
            out_new_dv_sigs: sigs.as_mut_ptr(),
            out_nnew: &mut nnew,
        });
        *found_out = found;
        if found {
            crate::scope::store::rt::record_lineage_replay(1);
            for i in 0..nold as usize {
                *old_gens.add(i) = inputs[i].part_gen;
                *old_rows.add(i) = inputs[i].nrows.saturating_sub(inputs[i].ndead);
            }
            *nold_out = nold;
            *nnew_out = nnew;
        }
        SiftStatus::Ok
    }
}
pub(crate) unsafe fn sift_f2s_bridge_coverage(
    rel: *mut HostRel,
    retired: *const u64,
    nretired: u32,
    live: &CGenMap,
    named: &CGenMap,
    covered: *mut CGenMap,
    unnamed_rows: &mut u64,
) -> bool {
    unsafe {
        let (mut cov_gens, mut ncov, mut added_unnamed) = (ptr::null_mut(), 0u32, 0u64);
        let mut ok = false;
        crate::pg_result(rel, || {
            sift_rs_f2b_bridge_coverage_walk(SiftRsF2bBridgeCoverageWalkArgs {
                retired: opt_slice(retired, nretired as usize),
                live_gens: opt_slice(live.gen_arr, (live.mask + 1) as usize),
                named_gens: opt_slice(named.gen_arr, (named.mask + 1) as usize),
                max_hops: SIFT_BRIDGE_MAX_HOPS,
                ctx: rel.cast(),
                lookup_cb: bridge_cov_lookup_cb,
                covered_out: &mut cov_gens,
                ncovered_out: &mut ncov,
                unnamed_rows_out: &mut added_unnamed,
                ok_out: &mut ok,
            })
        });
        if ok {
            for i in 0..ncov as usize {
                sift_f2s_gen_map_put(covered, *cov_gens.add(i), 0);
            }
            *unnamed_rows += added_unnamed;
        }
        sift_pg_base::guard::free_opt(cov_gens);
        ok
    }
}
pub(crate) unsafe fn sift_f2s_bridge_deletes(
    rel: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    desc_ptr: *const SiftPartDesc,
    part_id: u64,
    expected_sig: u64,
    dead: *mut CBridgeDeletes,
) -> bool {
    unsafe {
        let desc = &*desc_ptr;
        let mut slen = 0u32;
        if desc.dv_blk != INVALID_BLOCK_NUMBER {
            pg_rs_call(rel, |eb| {
                sift_pg_w6a_dv_stream_len(rel, desc.dv_blk, &mut slen, eb)
            });
        }
        if part_dv_sig(desc, slen) == expected_sig || desc.dv_blk == INVALID_BLOCK_NUMBER {
            return true;
        }
        let (cx, old) =
            crate::f2::scope::store::common::mcxt_create_switch(rel, c"sift bridge deletes", false);
        let mut ok = true;
        let mut eb = SiftErrBuf::default();
        let st = (|| -> SiftStatus {
            let mut part = ptr::null_mut();
            crate::try_status!(super::super::pg_leaf::sift_pg_part_open_desc(
                rel,
                desc_ptr.cast(),
                part_id as u32,
                &mut part,
                &mut eb,
            ));
            let mut dir: *const crate::shared::CGranuleDesc = ptr::null();
            crate::try_status!(super::super::slot_abi::sift_pg_w5a_part_granule_dir(
                rel,
                part,
                (&raw mut dir).cast(),
                &mut eb,
            ));
            let mut dv = ptr::null_mut();
            let rs = super::super::absorb_rt::sift_pg_dv_read_for_part(
                rel.cast(),
                desc_ptr.cast(),
                part_id as u32,
                part,
                &mut dv,
                &mut eb,
            );
            if rs != SiftStatus::Ok || dv.is_null() {
                return rs;
            }
            let ndirty = (*dv).ndirty;
            let mut vis = [0u16; sift_abi::format::SIFT_GRANULE_ROWS];
            let d = &mut *dead;
            for i in 0..ndirty.max(0) as usize {
                let gr = (*dv).gran.add(i);
                let mut n = 0u32;
                crate::try_status!(super::super::slot_abi::sift_pg_w5a_dv_visible_rows(
                    gr,
                    snap,
                    vis.as_mut_ptr(),
                    vis.len() as u32,
                    &mut n,
                    &mut eb,
                ));
                if n == 0 {
                    continue;
                }
                if n > SIFT_SCOPE_OVERLAY_MAX_ROWS - d.n {
                    ok = false;
                    break;
                }
                let mut tids = ptr::null_mut();
                crate::try_status!(sift_pg_w6a_part_read_tids(
                    rel,
                    part,
                    dir.cast(),
                    (*gr).granule_id,
                    &mut tids,
                    &mut eb,
                ));
                if d.n + n > d.cap {
                    let cap = SIFT_SCOPE_OVERLAY_MAX_ROWS
                        .min((d.n + n).max(64u32.max(d.cap.saturating_mul(2))));
                    let nb = (cap as usize) * size_of::<u64>();
                    let np = if d.tids.is_null() {
                        crate::c::sift_host_alloc(old, ptr::null_mut(), nb, 0, false, &mut eb)
                    } else {
                        crate::c::sift_host_realloc(d.tids.cast(), ptr::null_mut(), nb, &mut eb)
                    };
                    if np.is_null() {
                        if !tids.is_null() {
                            crate::c::sift_host_free(tids);
                        }
                        return SiftStatus::ErrOom;
                    }
                    d.tids = np.cast();
                    d.cap = cap;
                }
                for j in 0..n as usize {
                    *d.tids.add(d.n as usize) = *tids.add(usize::from(vis[j]));
                    d.n += 1;
                }
                if !tids.is_null() {
                    crate::c::sift_host_free(tids);
                }
            }
            SiftStatus::Ok
        })();
        let _ = sift_pg_mcxt_switch(old);
        let mut eb2 = SiftErrBuf::default();
        let _ = sift_host_pg_mcxt_delete(cx.cast(), &mut eb2);
        if st != SiftStatus::Ok {
            pg_rs_call(rel, |e| {
                *e = eb;
                st
            });
        }
        ok
    }
}
pub(super) fn bridge_build_release_slot(slot: i32) {
    let s = sift_pg_w6a_bridge_shm_cached().cast::<BridgeShmState>();
    if slot < 0 || s.is_null() {
        return;
    }
    let (si, idx, pid) = super::slot_stripe_pid(slot, SIFT_BRIDGE_STRIPE_BUILDS);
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
    Phase::BuildExitCb.visit();
    if let Some(slice) = slots.get(..(n as usize).min(slots.len())) {
        for &sl in slice {
            bridge_build_release_slot(sl);
        }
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
    Phase::BuildSubxactCb.visit();
    let n = unsafe {
        sift_rs_f2b_bhold_subxact(
            is_abort,
            my_subid,
            parent_subid,
            rel.as_mut_ptr(),
            rel.len() as u32,
        )
    };
    if let Some(slice) = rel.get(..(n as usize).min(rel.len())) {
        for &sl in slice {
            bridge_build_release_slot(sl);
        }
    }
}
pub(crate) unsafe fn sift_f2s_bridge_build_begin(rel: *mut HostRel) -> i32 {
    unsafe {
        Phase::BuildBegin.visit();
        let s = bridge_get(true);
        if s.is_null() || !sift_rs_f2b_bhold_has_room() {
            return -1;
        }
        sift_pg_w6a_bridge_register_exit();
        let loc = sift_pg_rel_locator(rel);
        let (mut pid, mut procno) = (0i32, 0i32);
        sift_pg_w6a_proc_self(&mut pid, &mut procno);
        let si = sift_pg_w6a_bridge_stripe(&loc);
        let mut slot = -1i32;
        {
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
}
pub(crate) fn sift_f2s_bridge_build_end(slot: i32, defer_to_xact: bool) {
    Phase::BuildEnd.visit();
    if slot < 0 {
        return;
    }
    if defer_to_xact {
        sift_pg_w6a_bridge_register_xact();
        sift_rs_f2b_bhold_defer(slot, sift_pg_w6a_cur_subxid());
        return;
    }
    sift_rs_f2b_bhold_remove(slot);
    bridge_build_release_slot(slot);
}
#[cfg(feature = "testing")]
pub(crate) unsafe fn sift_f2s_bridge_drop_part(rel: *mut HostRel, part_id: u64) -> i32 {
    unsafe {
        let s = bridge_get(false);
        if s.is_null() {
            return 0;
        }
        let loc = sift_pg_rel_locator(rel);
        let si = sift_pg_w6a_bridge_stripe(&loc);
        let mut dropped = 0i32;
        sift_pg_w6a_bridge_lock(si, true, false);
        for e in &mut (*s).stripe[si as usize].entries {
            if e.in_use && loc_eq(e.locator, loc) && e.part_id == part_id {
                e.in_use = false;
                dropped += 1;
            }
        }
        sift_pg_w6a_bridge_unlock(si, false);
        dropped
    }
}
