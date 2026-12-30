use crate::f2::storage::abi::base::{pg_free, sift_f2d_mcxt_reset};
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::common::compact_visit;
use crate::f2::storage::compact::core::sift_compact_light_maybe;
use crate::f2::storage::compact::runner::part_io::{
    sift_compact_merge_due, sift_compact_merge_neighbours,
};
use crate::f2::storage::compact::vac_orch::{cur_from_c, cur_to_c, entry_to_info};
use crate::f2::storage::compact::vac_req_seal::sift_f2_vac_seal_parts;
use crate::f2::storage::l0::ops::l0_api::sift_l0_slab_flush_at;
use crate::f2::storage::root::pg_prims::{VacReadGuard, vac_delay_point};
use crate::host::sift_horizon_vacuum_read_end;
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void, run_pg_call};
use crate::storage::compact::runner::vac::maint_api::*;
use crate::storage::compact::runner::vac::req_plan_api::{
    sift_f2_maint_request, sift_f2_maint_request_settle, sift_f2_maint_request_tier,
    sift_f2_vac_request_parts,
};
use crate::storage::compact::runner::vac::run_api::{
    sift_f2_vac_compact_partition, sift_f2_vac_fold_high_cd, sift_f2_vac_shrink_tail,
};
use core::ptr;
use sift_f2_compact::vac::maint_exec::{
    MaintStepCtx, MaintStepHost, MaintStepOut, run_maint_step, run_note_flushes,
};
use sift_f2_compact::vac::orch::{CompactWalkHost, VacMaintCursor, VacPartInfo};
use sift_f2_compact::visit::CompactVisit;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;

struct PgMaintHost<'a> {
    ctx: &'a mut MaintHostCtx,
    last_raw: Vec<CSiftPartitionEntry>,
    fresh_raw: CSiftPartitionEntry,
}

impl PgMaintHost<'_> {
    fn raw_for(&self, e: &VacPartInfo) -> CSiftPartitionEntry {
        if self.fresh_raw.part_id == e.part_id && self.fresh_raw.key_lo == e.key_lo {
            return self.fresh_raw;
        }
        self.last_raw
            .iter()
            .find(|r| r.part_id == e.part_id && r.key_lo == e.key_lo)
            .copied()
            .unwrap_or(self.fresh_raw)
    }

    fn read_entries(
        &mut self,
        whole: bool,
        key_lo: *const u8,
    ) -> Result<Vec<VacPartInfo>, SiftError> {
        let (rel, claim) = (self.ctx.rel, self.ctx.claim);
        let rd = unsafe {
            pg_try(move || {
                if whole {
                    sift_manifest_read_leaf_from(rel, key_lo)
                } else {
                    sift_f2v_maint_read_claim(rel, claim)
                }
            })?
        };
        let slice = unsafe { opt_slice(rd.entries, rd.n.max(0) as usize) };
        self.last_raw = slice.to_vec();
        let infos = self.last_raw.iter().map(entry_to_info).collect();
        let ptr = rd.entries;
        if !ptr.is_null() {
            unsafe { pg_try_void(move || pg_free(ptr))? };
        }
        Ok(infos)
    }
}

impl CompactWalkHost for PgMaintHost<'_> {
    fn visit(&mut self, visit: CompactVisit) {
        compact_visit(visit);
    }

    fn read_batch(
        &mut self,
        whole: bool,
        key_lo: &[u8; 40],
    ) -> Result<Vec<VacPartInfo>, SiftError> {
        self.read_entries(whole, key_lo.as_ptr())
    }

    fn find_fresh(
        &mut self,
        part_id: u64,
        key_lo: &[u8; 40],
    ) -> Result<Option<VacPartInfo>, SiftError> {
        let rel = self.ctx.rel;
        let key_ptr = key_lo.as_ptr();
        let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
        let fp = &raw mut fresh;
        let found = unsafe { pg_try(move || sift_manifest_find_entry(rel, part_id, key_ptr, fp))? };
        if found {
            self.fresh_raw = fresh;
            Ok(Some(entry_to_info(&fresh)))
        } else {
            Ok(None)
        }
    }

    fn settle_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let (rel, horizon) = (self.ctx.rel, self.ctx.horizon);
        unsafe {
            pg_try(move || {
                let min_l0 = if sift_derived_base_has_derived(rel.cast()) {
                    1u16
                } else {
                    2u16
                };
                raw.l0_count >= min_l0
                    && sift_l0_slab_due(rel, &raw, horizon).state == SIFT_SLAB_ABSENT
            })
        }
    }

    fn fold_pages(&mut self, e: &VacPartInfo) -> Result<u32, SiftError> {
        let raw = self.raw_for(e);
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_f2_fold_pages(rel, &raw)) }
    }

    fn partition_dead_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let rel = self.ctx.rel;
        unsafe { pg_try(move || partition_dead_due(rel, &raw)) }
    }

    fn single_dead_l0(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let rel = self.ctx.rel;
        unsafe { pg_try(move || single_dead_l0(rel, &raw)) }
    }

    fn l0_crowded(&mut self) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_f2_l0_crowded(rel)) }
    }

    fn pacer_defer_p2(&mut self) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_pacer_defer(SIFT_TIER_P2 as u32, sift_f2v_rel_id(rel))) }
    }

    fn maint_stage_scan(&mut self, idx: i32, total: i32) {
        let _ = pg_try_void(move || sift_maint_stage(1, idx as u64, total as u64));
    }

    fn maint_skip(&mut self, reason: i32) {
        let _ = pg_try_void(move || sift_maint_skip(reason as u32));
    }

    fn fold_high_cd(&mut self, e: &VacPartInfo) -> Result<(i32, u64, bool), SiftError> {
        let raw = self.raw_for(e);
        let cr = &mut *self.ctx;
        let (rel, store, horizon, cut, cx, plan, keep_dead) = (
            cr.rel,
            cr.store,
            cr.horizon,
            cr.cut,
            cr.cx,
            cr.plan,
            cr.keep_dead,
        );
        unsafe {
            pg_try(move || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan);
                let (mut cd_w, mut prog) = (0u64, false);
                let step = sift_f2_vac_fold_high_cd(
                    rel,
                    &(*store).spec,
                    &raw,
                    horizon,
                    cut,
                    cx,
                    &mut cd_w,
                    keep_dead,
                    &mut prog,
                );
                drop(_mcxt);
                sift_f2d_mcxt_reset(plan);
                (step, cd_w, prog)
            })
        }
    }

    fn compact_partition(
        &mut self,
        e: &VacPartInfo,
        compact_flags: u8,
        written: &mut u64,
    ) -> Result<(i32, bool), SiftError> {
        let raw = self.raw_for(e);
        let cr = &mut *self.ctx;
        let (rel, store, horizon, cut, cx, claim, backpressure, keep_dead, plan) = (
            cr.rel,
            cr.store,
            cr.horizon,
            cr.cut,
            cr.cx,
            cr.claim,
            cr.backpressure,
            cr.keep_dead,
            cr.plan,
        );
        let mut w = *written;
        let (step, w_out, prog) = unsafe {
            pg_try(move || {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(plan);
                #[cfg(feature = "testing")]
                let settle = (*claim).kind == SIFT_MK_L0_SETTLE;
                #[cfg(feature = "testing")]
                let (mut l0_before, mut wal_before, mut fpi_before, out_before) =
                    (0u64, 0u64, 0i64, w);
                #[cfg(feature = "testing")]
                if settle {
                    sift_f2v_settle_log_before(
                        rel,
                        &raw,
                        &mut l0_before,
                        &mut wal_before,
                        &mut fpi_before,
                    );
                }
                let mut prog = false;
                let step = sift_f2_vac_compact_partition(
                    rel,
                    &(*store).spec,
                    &raw,
                    horizon,
                    cut,
                    cx,
                    sift_f2_step_budget(),
                    &mut w,
                    claim,
                    false,
                    backpressure,
                    keep_dead,
                    compact_flags,
                    &mut prog,
                );
                #[cfg(feature = "testing")]
                if settle {
                    sift_f2v_settle_log_after(
                        rel, &raw, l0_before, out_before, w, wal_before, fpi_before,
                    );
                }
                drop(_mcxt);
                sift_f2d_mcxt_reset(plan);
                (step, w, prog)
            })?
        };
        *written = w_out;
        Ok((step, prog))
    }

    fn request_tier(&mut self, kind: i32, tier: i32, e: &VacPartInfo) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let rel = self.ctx.rel;
        unsafe {
            pg_try(move || {
                sift_f2_maint_request_tier(rel, kind, tier, raw.part_id, raw.key_lo.as_ptr())
            })
        }
    }
}

impl MaintStepHost for PgMaintHost<'_> {
    fn read_claim_entries(&mut self) -> Result<Vec<VacPartInfo>, SiftError> {
        self.read_entries(false, ptr::null())
    }

    fn slab_due(&mut self, e: &VacPartInfo) -> Result<(i32, u32, u64), SiftError> {
        let raw = self.raw_for(e);
        let (rel, horizon) = (self.ctx.rel, self.ctx.horizon);
        let sl = unsafe { pg_try(move || sift_l0_slab_due(rel, &raw, horizon))? };
        Ok((sl.state, sl.head, sl.wait_xid))
    }

    fn slab_flush_at(&mut self, e: &VacPartInfo, head: u32) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let (rel, store) = (self.ctx.rel, self.ctx.store);
        unsafe {
            pg_try(move || {
                sift_l0_slab_flush_at(
                    rel,
                    raw.part_id,
                    raw.key_lo.as_ptr(),
                    &raw const (*store).spec,
                    head,
                )
            })
        }
    }

    fn pend_del_ready(&mut self, e: &VacPartInfo, is_p0: bool) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_pend_del_worker_ready(rel, &raw, is_p0)) }
    }

    fn del_bulk_fold(&mut self, e: &VacPartInfo) -> Result<(), SiftError> {
        let raw = self.raw_for(e);
        let (rel, store) = (self.ctx.rel, self.ctx.store);
        unsafe {
            pg_try_void(move || {
                let _ = sift_del_bulk(
                    rel,
                    raw.part_id,
                    raw.key_lo.as_ptr(),
                    ptr::null(),
                    0,
                    true,
                    &(*store).spec,
                );
            })
        }
    }

    fn step_spent(&mut self, budget: u64) -> Result<bool, SiftError> {
        unsafe { pg_try(move || sift_maint_step_spent(budget)) }
    }

    fn step_bytes(&mut self) -> Result<u64, SiftError> {
        unsafe { pg_try(sift_maint_step_bytes) }
    }

    fn step_active_budget_exceeded(&mut self, budget: u64) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try(move || {
                sift_maint_step_active()
                    && sift_maint_step_bytes() + sift_maint_page_write_cost(rel, 1) > budget
            })
        }
    }

    fn vacuum_delay_and_pace(&mut self) -> Result<(), SiftError> {
        let _ = vac_delay_point();
        pg_try_void(sift_f2_pace_pay)
    }

    fn pace_pay(&mut self) -> Result<(), SiftError> {
        pg_try_void(sift_f2_pace_pay)
    }

    fn quarantine_backpressure(&mut self) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        let bp = unsafe { pg_try(move || sift_fsm_quarantine_backpressure(rel))? };
        self.ctx.backpressure = bp;
        Ok(bp)
    }

    fn fsm_reclaim_maint(&mut self) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        pg_try_void(move || sift_fsm_reclaim_maintenance(rel))
    }

    fn note_pend_del_parts(&mut self) -> Result<(), SiftError> {
        let (rel, claim) = (self.ctx.rel, self.ctx.claim);
        unsafe {
            pg_try_void(move || {
                run_pg_call(rel, || {
                    let _vac = VacReadGuard::begin(rel)?;
                    pg_try_void(move || {
                        let rd = sift_f2v_maint_read_claim(rel, claim);
                        sift_f2_maint_note_parts(rel, rd.entries, rd.n, true);
                        pg_free(rd.entries);
                    })
                });
            })
        }
    }

    fn request_tail_if_due(&mut self) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try_void(move || {
                if sift_maint_here_available() {
                    let _ = sift_f2_request_tail_if_due(rel);
                }
            })
        }
    }

    fn merge_neighbours(&mut self) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try_void(move || {
                let _ = sift_compact_merge_neighbours(rel);
            })
        }
    }

    fn pack_tails(&mut self) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try_void(move || {
                let _ = sift_compact_pack_tails(rel);
            })
        }
    }

    fn scope_refresh(&mut self) -> Result<i32, SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_f2_scope_refresh(rel)) }
    }

    fn has_pack_owners_compat(&mut self) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try(move || (sift_f2v_meta_compat_flags(rel) & SIFT_COMPAT_PACK_OWNERS) != 0) }
    }

    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError> {
        unsafe { pg_try(sift_maint_standby_blocks_tail) }
    }

    fn shrink_tail(
        &mut self,
        cursor: &mut VacMaintCursor,
    ) -> Result<(bool, bool, bool), SiftError> {
        let mut cc = cur_to_c(cursor);
        let (rel, horizon, hot_cut) = (self.ctx.rel, self.ctx.horizon, self.ctx.cut.at);
        let (cc_out, standby, lock_skipped, more) = unsafe {
            pg_try(move || {
                let sh = sift_f2_vac_shrink_tail(rel, horizon, hot_cut, &mut cc);
                let more = if sh.standby_skipped {
                    false
                } else {
                    let m = cc.active || cc.rewind;
                    if !cc.active {
                        cc.rewind = false;
                    }
                    m
                };
                (cc, sh.standby_skipped, sh.lock_skipped, more)
            })?
        };
        *cursor = cur_from_c(&cc_out);
        Ok((standby, lock_skipped, more))
    }

    fn pacer_note_lock_yield(&mut self) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try_void(move || sift_pacer_note_lock_yield(sift_f2v_rel_id(rel))) }
    }

    fn set_cursor(&mut self, cursor: &VacMaintCursor) -> Result<(), SiftError> {
        let cc = cur_to_c(cursor);
        let claim = self.ctx.claim;
        unsafe { pg_try_void(move || sift_maint_set_cursor(claim.cast(), (&raw const cc).cast())) }
    }

    fn track_seal_step(&mut self, is_probe: bool, enqueued_at: i64) -> Result<i32, SiftError> {
        let rel = self.ctx.rel;
        unsafe { pg_try(move || sift_f2_track_seal_step(rel, true, is_probe, enqueued_at)) }
    }

    fn maint_stage(&mut self, phase: i32, done: i32, total: i32) {
        let _ = pg_try_void(move || sift_maint_stage(phase as u32, done as u64, total as u64));
    }

    fn maint_skip_until(&mut self, reason: i32, xid: u64) {
        let _ = pg_try_void(move || sift_maint_skip_until(reason as u32, xid));
    }

    fn post_compact_target(
        &mut self,
        target: &VacPartInfo,
        backpressure: bool,
    ) -> Result<bool, SiftError> {
        let raw = self.raw_for(target);
        let (rel, horizon) = (self.ctx.rel, self.ctx.horizon);
        unsafe {
            pg_try(move || {
                let mut fresh: CSiftPartitionEntry = FromZeros::new_zeroed();
                sift_f2_vac_seal_parts(rel, horizon, &raw, ptr::null_mut());
                let due = !backpressure
                    && sift_manifest_find_entry(rel, raw.part_id, raw.key_lo.as_ptr(), &mut fresh)
                    && sift_compact_merge_due(rel, (&raw const fresh).cast());
                sift_f2s_bridge_prune(rel);
                due
            })
        }
    }

    fn chain_after_compact(
        &mut self,
        merge_due: bool,
        backpressure: bool,
    ) -> Result<(), SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try_void(move || {
                if merge_due {
                    let _ = sift_f2_maint_request(rel, SIFT_MK_MERGE_PART, 0, ptr::null());
                }
                if sift_f2_scoped(rel) {
                    let _ = sift_f2_scope_request_refresh(rel);
                }
                if !backpressure {
                    let _ = sift_f2_request_tail_if_due(rel);
                }
            })
        }
    }

    fn check_struct_pending_reclaim(&mut self) -> Result<bool, SiftError> {
        let rel = self.ctx.rel;
        unsafe {
            pg_try(move || {
                if sift_fsm_stats_fast(rel).struct_pending_blocks == 0 {
                    return false;
                }
                sift_fsm_reclaim_maintenance(rel);
                let pk = sift_fsm_quarantine_peek(rel);
                pk.struct_pending_blocks > 0
                    && !pk.struct_reader_blocked
                    && !pk.struct_replay_blocked
            })
        }
    }

    fn with_vac_read_guard<F, T>(&mut self, f: F) -> Result<T, SiftError>
    where
        F: FnOnce(&mut Self) -> Result<T, SiftError>,
    {
        let rel = self.ctx.rel;
        unsafe { pg_try_void(move || sift_horizon_vacuum_read_begin(rel))? };
        self.ctx.vac_read_active = true;
        let res = f(self);
        if self.ctx.vac_read_active {
            self.ctx.vac_read_active = false;
            let _ = unsafe { pg_try_void(move || sift_horizon_vacuum_read_end(rel)) };
        }
        res
    }
}

pub(crate) unsafe fn run_maint_step_host(
    ctx: &mut MaintHostCtx,
    in_ctx: &MaintStepCtx,
) -> Result<MaintStepOut, SiftError> {
    let mut host = PgMaintHost {
        ctx,
        last_raw: Vec::new(),
        fresh_raw: FromZeros::new_zeroed(),
    };
    run_maint_step(&mut host, in_ctx)
}

pub(crate) unsafe fn run_note_flushes_host(
    ctx: &mut MaintHostCtx,
    entries: &[CSiftPartitionEntry],
    l0_threshold: u32,
    settle_min: u32,
) -> Result<bool, SiftError> {
    let infos: Vec<VacPartInfo> = entries.iter().map(entry_to_info).collect();
    let (rel, store, cut, keep_dead) = (ctx.rel, ctx.store, ctx.cut, ctx.keep_dead);
    let mut horizon = ctx.horizon;
    let waits = run_note_flushes(
        &infos,
        l0_threshold,
        settle_min,
        |i| {
            let fe = entries[i];
            unsafe {
                pg_try_void(move || {
                    sift_f2_maint_request_settle(rel, fe.part_id, fe.key_lo.as_ptr());
                })
            }
        },
        |i| {
            let fe = entries[i];
            unsafe {
                pg_try(move || {
                    sift_compact_light_maybe(
                        (&raw const fe).cast(),
                        (&raw const cut).cast(),
                        keep_dead,
                    )
                })
            }
        },
        |i| {
            let fe = entries[i];
            let mut h = horizon;
            let (due, kind, h_out) = unsafe {
                pg_try(move || {
                    let mut k = SIFT_MK_COMPACT_PART;
                    if h == 0 {
                        h = sift_standby_safe_horizon(rel, false);
                    }
                    let due = partition_compact_due(rel, store, &fe, h, cut, keep_dead, &mut k);
                    (due, k, h)
                })?
            };
            horizon = h_out;
            Ok(due.then_some((kind, h_out)))
        },
        |i, kind, tier, urg, hor| {
            let fe = entries[i];
            unsafe {
                pg_try_void(move || {
                    let _ = sift_f2_vac_request_parts(
                        rel,
                        kind,
                        tier,
                        urg,
                        fe.part_id,
                        fe.key_lo.as_ptr(),
                        true,
                        hor,
                    );
                })
            }
        },
        |i, kind| {
            let fe = entries[i];
            unsafe {
                pg_try_void(move || {
                    let _ = sift_f2_maint_request(rel, kind, fe.part_id, fe.key_lo.as_ptr());
                })
            }
        },
    )?;
    ctx.horizon = horizon;
    Ok(waits)
}
