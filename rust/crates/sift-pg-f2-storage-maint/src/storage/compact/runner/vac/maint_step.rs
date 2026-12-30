use crate::f2::storage::abi::base::{
    pg_alloc, pg_free, sift_f2d_current_mcxt, sift_f2d_mcxt_delete,
};
use crate::f2::storage::abi::structs::{CSiftCompactCut, CSiftPartitionEntry};
use crate::f2::storage::compact::vac_orch::{
    CW14MaintStepIn, sift_rs_vac_maint_step, sift_rs_vac_note_flushes,
};
use crate::f2::storage::part::prune::sift_f2_store_cut;
use crate::f2::storage::root::pg_prims::VacReadGuard;
use crate::host::{
    sift_colz_cctx_release, sift_horizon_vacuum_read_end, sift_maint_here_available,
    sift_maint_step_bytes, sift_maint_worker_budget_bytes, sift_mem_release_os, sift_worker_paced,
};
use crate::storage::compact::runner::pg_try::{pg_try, pg_try_void, run_pg_call, run_pg_call_out};
use crate::storage::compact::runner::rust_deps::sift_f2_store_open;
pub use crate::storage::compact::runner::vac::maint::vac_maint_op_try;
use crate::storage::compact::runner::vac::maint_api::*;
use crate::storage::compact::runner::vac::req_plan_api::sift_f2_maint_request;
use crate::storage::compact::runner::vac::run_types::CSiftColMeta;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::frame::pg_result;
use sift_pg_base::zero::FromZeros;
pub unsafe extern "C" fn sift_f2_maint_note_flushes(
    rel: *mut HostRel,
    entries: *const CSiftPartitionEntry,
    n: c_int,
) {
    unsafe {
        if !sift_maint_here_available() {
            return;
        }
        let store = sift_f2_store_open(rel);
        let cut_raw = sift_f2_store_cut(store.cast());
        let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
        let mut hctx = MaintHostCtx {
            rel,
            store,
            claim: ptr::null(),
            flush_entries: entries,
            horizon: 0,
            cut,
            cx: ptr::null_mut(),
            plan: ptr::null_mut(),
            caller: ptr::null_mut(),
            keep_dead: sift_f2v_keeps_dead(rel),
            backpressure: false,
            vac_read_active: false,
        };
        sift_f2_maint_note_parts(rel, entries, n, false);
        let l0_thr = l0_threshold(rel);
        let settle_min = if sift_derived_base_has_derived(rel.cast()) {
            1u32
        } else {
            2u32
        };
        let mut waits = false;
        pg_result(rel, || {
            sift_rs_vac_note_flushes(
                (&raw mut hctx).cast(),
                opt_slice(entries, n.max(0) as usize),
                l0_thr,
                settle_min,
                &mut waits,
            )
        });
        if waits && sift_f2_l0_crowded(rel) {
            let _ = sift_f2_maint_request(rel, SIFT_MK_COMPACT_PART, 0, ptr::null());
        }
    }
}
pub unsafe extern "C" fn sift_f2_rescan_rel(rel: *mut HostRel) {
    unsafe {
        run_pg_call(rel, || {
            let mut meta: CSiftColMeta = FromZeros::new_zeroed();
            let mp = &raw mut meta;
            pg_try_void(move || sift_f2v_meta_read(rel, mp))?;
            let index = sift_f2v_rel_is_index(rel);
            if (index && !sift_f2v_rel_indisvalid(rel))
                || (meta.manifest_version <= 1 && meta.total_rows == 0 && meta.total_dead == 0)
            {
                return Ok(());
            }
            {
                let _vac = VacReadGuard::begin(rel)?;
                pg_try_void(move || {
                    let mr = sift_f2v_maint_read_all(rel);
                    let horizon = sift_standby_safe_horizon(rel, false);
                    for i in 0..mr.n.max(0) as usize {
                        let e = mr.entries.add(i);
                        if sift_l0_slab_due(rel, e, horizon).state != SIFT_SLAB_ABSENT {
                            let _ = sift_f2_maint_request(
                                rel,
                                SIFT_MK_SLAB_FLUSH,
                                (*e).part_id,
                                (*e).key_lo.as_ptr(),
                            );
                        }
                        if sift_pend_del_worker_ready(rel, e, true) {
                            let _ = sift_f2_maint_request(
                                rel,
                                SIFT_MK_PEND_DEL_FOLD,
                                (*e).part_id,
                                (*e).key_lo.as_ptr(),
                            );
                        }
                        let _ = sift_f2_vac_request_compact(rel, e, false);
                    }
                    let _ = sift_f2_maint_queue_rewrites(
                        rel,
                        &mr,
                        sift_fsm_quarantine_backpressure(rel),
                    );
                    pg_free(mr.entries);
                })?;
            }
            let sflags = meta.state_flags;
            pg_try_void(move || {
                if index && sift_col_track_on(rel) && (sflags & SIFT_META_FLAG_DELETES_HEARD) == 0 {
                    let _ = sift_f2_maint_request(rel, SIFT_MK_TRACK_SEAL, 0, ptr::null());
                }
            })
        });
    }
}
pub unsafe extern "C" fn sift_f2_maint_step(
    rel: *mut HostRel,
    claim: *const CSiftMaintClaim,
) -> c_int {
    unsafe {
        run_pg_call_out(rel, SIFT_MSTEP_DONE, || {
            let store = pg_try(move || sift_f2_store_open(rel))?;
            let index = (*(*store).host).host_kind == SIFT_F2_HOST_INDEX;
            let caller = sift_f2d_current_mcxt();
            let (cx, plan) = pg_try(move || {
                let c1 = sift_mem_allocset_create(caller, c"sift compaction".as_ptr());
                let c2 = sift_mem_allocset_create(caller, c"sift compaction plan".as_ptr());
                (c1, c2)
            })?;
            let mut prev_ring = ptr::null_mut();
            sift_f2v_maint_ring_swap(true, &mut prev_ring);
            let start = sift_f2v_now_us();
            let horizon = pg_try(move || sift_standby_safe_horizon(rel, false))?;
            let cut_raw = sift_f2_store_cut(store.cast());
            let cut: CSiftCompactCut = ptr::read((&raw const cut_raw).cast());
            let keep_dead = sift_f2v_keeps_dead(rel);
            let l0_thr = pg_try(move || l0_threshold(rel))?;
            let mut hctx = MaintHostCtx {
                rel,
                store,
                claim,
                flush_entries: ptr::null(),
                horizon,
                cut,
                cx,
                plan,
                caller,
                keep_dead,
                backpressure: false,
                vac_read_active: false,
            };
            let cl = &*claim;
            let in_ctx = CW14MaintStepIn {
                kind: cl.kind,
                tier: cl.tier,
                db: cl.db,
                l0_threshold: l0_thr,
                part_id: cl.part_id,
                enqueued_at: cl.enqueued_at,
                budget: sift_f2_step_budget(),
                started_bytes: sift_maint_step_bytes(),
                cursor: cl.cursor,
                is_index: index,
                indisvalid: if index {
                    sift_f2v_rel_indisvalid(rel)
                } else {
                    true
                },
                keep_dead,
                vacuum_truncate: (*store).opts.vacuum_truncate,
                worker_paced: sift_worker_paced(),
                _pad: [0; 3],
            };
            struct MaintStepGuard {
                rel: *mut HostRel,
                vac_active: *mut bool,
                prev_ring: *mut c_void,
                mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
                plan: *mut HostMemCtx,
                cx: *mut HostMemCtx,
            }
            impl Drop for MaintStepGuard {
                fn drop(&mut self) {
                    unsafe {
                        if *self.vac_active {
                            sift_horizon_vacuum_read_end(self.rel);
                        }
                        let mut pr = self.prev_ring;
                        sift_f2v_maint_ring_swap(false, (&raw mut pr).cast());
                        self.mcxt.take();
                        sift_colz_cctx_release();
                        sift_f2d_mcxt_delete(self.plan);
                        sift_f2d_mcxt_delete(self.cx);
                    }
                }
            }
            let (mut step, mut job) = (SIFT_MSTEP_DONE, SIFT_JOB_MERGE);
            let (mut standby_skipped, mut note_ok) = (false, false);
            {
                let _fin = MaintStepGuard {
                    rel,
                    vac_active: &raw mut hctx.vac_read_active,
                    prev_ring: prev_ring.cast(),
                    mcxt: Some(sift_pg_base::pg::PgMcxtGuard::switch(caller)),
                    plan,
                    cx,
                };
                sift_rs_vac_maint_step(
                    (&raw mut hctx).cast(),
                    &in_ctx,
                    &mut step,
                    &mut job,
                    &mut standby_skipped,
                    &mut note_ok,
                )?;
            }
            sift_mem_release_os(sift_maint_worker_budget_bytes(1, 1));
            let db = cl.db;
            let is_flush = cl.kind == SIFT_MK_SLAB_FLUSH;
            pg_try_void(move || {
                if standby_skipped {
                    sift_maint_note_tail_deferred(db);
                } else if note_ok {
                    sift_col_meta_note_ok(rel, job, start, is_flush);
                }
            })?;
            let _ = pg_alloc;
            let _ = sift_manifest_read_range;
            Ok(step)
        })
    }
}
#[cfg(feature = "testing")]
pub unsafe fn sift_f2v_has_sub_l2_parts(rel: *mut HostRel, claim: *mut CSiftMaintClaim) -> bool {
    unsafe {
        run_pg_call_out(rel, false, || {
            let _vac = VacReadGuard::begin(rel)?;
            pg_try(move || {
                let mr = sift_f2v_plan_cache_dir(rel);
                let mut found = false;
                for i in 0..mr.n.max(0) as usize {
                    if found {
                        break;
                    }
                    let e = &*mr.entries.add(i);
                    if (*claim).part_id == 0 || e.part_id == (*claim).part_id {
                        (*claim).part_key = e.key_lo;
                        let mut np: c_int = 0;
                        let parts = sift_manifest_read_parts(rel, e, &mut np);
                        for j in 0..np.max(0) as usize {
                            if (*parts.add(j)).level
                                < crate::storage::compact::runner::pg_try::SIFT_MAX_PART_LEVEL as u8
                            {
                                found = true;
                                break;
                            }
                        }
                        pg_free(parts);
                    }
                }
                pg_free(mr.entries);
                found
            })
        })
    }
}
pub use crate::f2::storage::compact::runner::adopt_api::sift_mem_allocset_create;
#[cfg(feature = "testing")]
use crate::storage::compact::runner::vac::pg_leaves::sift_f2v_plan_cache_dir;
