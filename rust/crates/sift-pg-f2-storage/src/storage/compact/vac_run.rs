//! FFI bridge for `sift-f2-compact::{vac_orch,vac_run_exec}` backing
//! `src/col/f2/vacuum/run.c` via a single-switch `SIFT_HOST_TRY` dispatcher.

use core::ffi::{c_int, c_void};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::vac_orch::{
    CleanStampCheck, VacCompactPartCtx, VacCompactPartHost, VacGroupSummary, VacPartInfo,
    clean_stamp_matches, run_vac_compact_partition,
};
use sift_f2_compact::vac_run_exec::{
    VacRunMainHost, run_fold_high_cd, run_hand_off, run_vacuum_step_body, scan_clean_maint_entries,
};
use sift_f2_compact::vac_sweep::{SweepInputs, VacSweepHost};
use sift_f2_compact::vac_tail::{RelocInputs, VacTailHost};
use sift_host::SiftError;

use crate::f2::storage::abi::base::INVALID_BLOCK_NUMBER;
use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::common::invalid_err;
use crate::f2::storage::compact::vac_orch::{CW14VacOp, entry_to_info};
use crate::ffi_guard;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftMaintCleanStamp` (`src/core/maint/sched.h`, 80 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftMaintCleanStamp {
    pub db: u32,
    pub spc: u32,
    pub relnum: u32,
    pub high_water: u32,
    pub manifest_version: u64,
    pub next_gen: u64,
    pub scope_dir_gen: u64,
    pub tier_dir_gen: u64,
    pub reusable_blocks: u64,
    pub hot_cut: i64,
    pub state_flags: u32,
    pub npartitions: u32,
    pub meta_free: u32,
    pub has_hot_parts: bool,
    pub _pad: [u8; 3],
}

/// C-ABI group summary passed to `sift_rs_vac_run_compact_part`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CW14VacGroupIn {
    pub output_bytes: u64,
    pub n: c_int,
    pub is_join: bool,
    pub keep_level: bool,
    pub runs_in_mode: bool,
    pub drains_l0: bool,
    pub is_l0_group: bool,
    pub _pad: [u8; 3],
}

/// C-ABI context for `sift_rs_vac_run_compact_part`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CW14VacPartCtx {
    pub budget: u64,
    pub spent: u64,
    pub output_budget: u64,
    pub horizon_u64: u64,
    pub l0_count: u32,
    pub l0_max: u32,
    pub mode: c_int,
    pub paced_tier: c_int,
    pub compact_flags: u8,
    pub all: bool,
    pub l0_only: bool,
    pub keep_dead: bool,
    pub paced: bool,
    pub is_autovac: bool,
    pub _pad: [u8; 2],
}

/// Mirror of `SiftVacSweepInputs` (`vacuum/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVacSweepInputs {
    pub preagg: bool,
    pub list_lookup: bool,
    pub snapshot_blocked: bool,
    pub autovac: bool,
    pub par_worker: bool,
    pub cleanup: bool,
    pub in_parallel: bool,
    pub local_buffers: bool,
    pub hold: bool,
    pub vacuum_workers: c_int,
    pub parallel_workers: c_int,
    pub maintenance_workers: c_int,
    pub nentries: c_int,
}

/// Mirror of `SiftVacRelocInputs` (`vacuum/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftVacRelocInputs {
    pub reusable: u64,
    pub dead_before: u64,
    pub total_l0: u64,
    pub tuples_removed: f64,
    pub high_water: u32,
    pub has_l0_count: bool,
}

const _: () = assert!(core::mem::size_of::<CSiftMaintCleanStamp>() == 80);
const _: () = assert!(core::mem::size_of::<CSiftVacSweepInputs>() == 28);
const _: () = assert!(core::mem::size_of::<CSiftVacRelocInputs>() == 40);

use crate::f2::storage::compact::exec_core::vac_run_api::vac_run_op_try;

fn call_run_idx(ctx: *mut c_void, op: c_int, idx: usize) -> Result<CW14VacOp, SiftError> {
    call_run(
        ctx,
        op,
        CW14VacOp {
            i0: idx as i32,
            ..Default::default()
        },
    )
}

fn call_run(ctx: *mut c_void, op: c_int, mut m: CW14VacOp) -> Result<CW14VacOp, SiftError> {
    // SAFETY: dispatches directly to Rust `vac_run_op_try`.
    unsafe { vac_run_op_try(ctx, op, &mut m)? };
    Ok(m)
}

struct PgVcpHost {
    ctx: *mut c_void,
}

impl VacCompactPartHost for PgVcpHost {
    fn quarantine_bp_for(&mut self, blocks: u64) -> Result<bool, SiftError> {
        Ok(call_run(
            self.ctx,
            1,
            CW14VacOp {
                u0: blocks,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn pacer_should_yield(&mut self, tier: i32) -> Result<bool, SiftError> {
        Ok(call_run(
            self.ctx,
            2,
            CW14VacOp {
                i0: tier,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn can_rewrite(&mut self, output_bytes: u64, nparts: i32) -> Result<bool, SiftError> {
        Ok(call_run(
            self.ctx,
            3,
            CW14VacOp {
                u0: output_bytes,
                i0: nparts,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn maint_skip(&mut self, reason: i32) {
        let _ = call_run(
            self.ctx,
            4,
            CW14VacOp {
                i0: reason,
                ..Default::default()
            },
        );
    }
    fn maint_skip_until(&mut self, reason: i32, xid: u64) {
        let _ = call_run(
            self.ctx,
            4,
            CW14VacOp {
                i0: reason,
                u0: xid,
                b0: true,
                ..Default::default()
            },
        );
    }
    fn maint_stage_write(&mut self, idx: i32, total: i32) {
        let _ = call_run(
            self.ctx,
            5,
            CW14VacOp {
                i0: idx,
                i1: total,
                ..Default::default()
            },
        );
    }
    fn compact_group(
        &mut self,
        group_idx: usize,
        action: i32,
        keep_level: bool,
        progress: &mut bool,
    ) -> Result<(bool, u64, i32), SiftError> {
        let r = call_run(
            self.ctx,
            6,
            CW14VacOp {
                i0: group_idx as i32,
                i1: action,
                b0: keep_level,
                b1: *progress,
                ..Default::default()
            },
        )?;
        *progress = r.b1;
        Ok((r.b0, r.u0, r.i0))
    }
    fn post_group_cleanup(&mut self, bytes_out: u64) {
        let _ = call_run(
            self.ctx,
            7,
            CW14VacOp {
                u0: bytes_out,
                ..Default::default()
            },
        );
    }
    fn check_post_more_and_l2(
        &mut self,
        progress: bool,
        written: u64,
    ) -> Result<(bool, bool), SiftError> {
        let r = call_run(
            self.ctx,
            8,
            CW14VacOp {
                b0: progress,
                u0: written,
                ..Default::default()
            },
        )?;
        Ok((r.b0, r.b1))
    }
    fn request_l2(&mut self) -> Result<(), SiftError> {
        call_run(self.ctx, 9, CW14VacOp::default())?;
        Ok(())
    }
}

/// Runs `sift_f2_vac_compact_partition` group loop (`run.c`).
///
/// # Safety
/// `groups` holds `ngroups` entries; output/inout pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vac_run_compact_part(
    host_ctx: *mut c_void,
    pctx: *const CW14VacPartCtx,
    groups: *const CW14VacGroupIn,
    ngroups: c_int,
    written_inout: *mut u64,
    progress_inout: *mut bool,
    step_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `pctx` validated non-null.
        let pc = unsafe { pctx.as_ref() }.ok_or_else(|| invalid_err("null pctx"))?;
        if written_inout.is_null() || progress_inout.is_null() || step_out.is_null() {
            return Err(invalid_err("null run_compact_part out"));
        }
        let ctx = VacCompactPartCtx {
            budget: pc.budget,
            spent: pc.spent,
            output_budget: pc.output_budget,
            horizon_u64: pc.horizon_u64,
            l0_count: pc.l0_count,
            l0_max: pc.l0_max,
            mode: pc.mode,
            compact_flags: pc.compact_flags,
            all: pc.all,
            l0_only: pc.l0_only,
            keep_dead: pc.keep_dead,
            paced: pc.paced,
            paced_tier: pc.paced_tier,
            is_autovac: pc.is_autovac,
        };
        // SAFETY: `groups` holds `ngroups` entries.
        let cg = unsafe { opt_slice(groups, ngroups.max(0) as usize) };
        let gs: Vec<VacGroupSummary> = cg
            .iter()
            .enumerate()
            .map(|(index, g)| VacGroupSummary {
                index,
                n: g.n,
                output_bytes: g.output_bytes,
                is_join: g.is_join,
                keep_level: g.keep_level,
                runs_in_mode: g.runs_in_mode,
                drains_l0: g.drains_l0,
                is_l0_group: g.is_l0_group,
            })
            .collect();
        // SAFETY: non-null inout pointers.
        let (mut written, mut progress) = unsafe { (*written_inout, *progress_inout) };
        let mut host = PgVcpHost { ctx: host_ctx };
        let step = run_vac_compact_partition(&mut host, &ctx, &gs, &mut written, &mut progress)?;
        // SAFETY: non-null output pointers.
        unsafe {
            *written_inout = written;
            *progress_inout = progress;
            *step_out = step;
        }
        Ok(())
    })
}

/// Runs `sift_f2_vac_fold_high_cd` (`run.c`).
///
/// # Safety
/// Output/inout pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vac_fold_high_cd(
    host_ctx: *mut c_void,
    ngens: c_int,
    budget: u64,
    worker_paced: bool,
    written_inout: *mut u64,
    progress_inout: *mut bool,
    step_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if written_inout.is_null() || progress_inout.is_null() || step_out.is_null() {
            return Err(invalid_err("null fold_high_cd arg"));
        }
        // SAFETY: non-null inout pointers.
        let (mut written, mut progress) = unsafe { (*written_inout, *progress_inout) };
        let step = run_fold_high_cd(
            ngens.max(0) as usize,
            budget,
            worker_paced,
            &mut written,
            &mut progress,
            || {
                Ok(call_run(
                    host_ctx,
                    2,
                    CW14VacOp {
                        i0: 1,
                        ..Default::default()
                    },
                )?
                .b0)
            },
            |i, prog| {
                let r = call_run(
                    host_ctx,
                    10,
                    CW14VacOp {
                        i0: i as i32,
                        b1: *prog,
                        ..Default::default()
                    },
                )?;
                *prog = r.b1;
                Ok((r.b0, r.u0))
            },
            || {
                let r = call_run(host_ctx, 11, CW14VacOp::default())?;
                Ok((r.u0, r.b0))
            },
            || Ok(call_run(host_ctx, 12, CW14VacOp::default())?.b0),
        )?;
        // SAFETY: non-null output pointers.
        unsafe {
            *written_inout = written;
            *progress_inout = progress;
            *step_out = step;
        }
        Ok(())
    })
}

/// Runs `hand_off` (`run.c`).
///
/// # Safety
/// `entries` holds `n` entries; `ok_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_vac_hand_off(
    host_ctx: *mut c_void,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    backpressure: bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if ok_out.is_null() {
            return Err(invalid_err("null ok_out"));
        }
        // SAFETY: `entries` holds `n` entries.
        let es = unsafe { opt_slice(entries, n.max(0) as usize) };
        let infos: Vec<VacPartInfo> = es.iter().map(entry_to_info).collect();
        let ok = run_hand_off(
            &infos,
            backpressure,
            |i, bg| {
                let r = call_run(
                    host_ctx,
                    20,
                    CW14VacOp {
                        i0: i as i32,
                        b0: bg,
                        ..Default::default()
                    },
                )?;
                Ok((r.i0, r.b0))
            },
            |i| Ok(call_run_idx(host_ctx, 21, i)?.i0),
            |i| Ok(call_run_idx(host_ctx, 22, i)?.b0),
            |i| Ok(call_run_idx(host_ctx, 23, i)?.b0),
            |i| Ok(call_run_idx(host_ctx, 24, i)?.b0),
            |i| {
                call_run_idx(host_ctx, 25, i)?;
                Ok(())
            },
            || Ok(call_run(host_ctx, 26, CW14VacOp::default())?.b0),
        )?;
        // SAFETY: `ok_out` non-null.
        unsafe { *ok_out = ok };
        Ok(())
    })
}

struct PgVacMainHost {
    ctx: *mut c_void,
}

impl PgVacMainHost {
    fn run(&self, op: c_int, m: CW14VacOp) -> Result<CW14VacOp, SiftError> {
        call_run(self.ctx, op, m)
    }

    fn act(&self, op: c_int) -> Result<(), SiftError> {
        self.run(op, CW14VacOp::default())?;
        Ok(())
    }

    fn ask(&self, op: c_int) -> Result<bool, SiftError> {
        Ok(self.run(op, CW14VacOp::default())?.b0)
    }

    fn flag(&self, op: c_int, b0: bool) -> Result<CW14VacOp, SiftError> {
        self.run(
            op,
            CW14VacOp {
                b0,
                ..Default::default()
            },
        )
    }

    fn at(&self, op: c_int, entry: usize) -> Result<CW14VacOp, SiftError> {
        call_run_idx(self.ctx, op, entry)
    }

    fn fill<T>(&self, op: c_int, out: &mut T) -> Result<(), SiftError> {
        self.run(
            op,
            CW14VacOp {
                p0: core::ptr::from_mut(out).cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
}

impl VacRunMainHost for PgVacMainHost {
    fn fast_path_clean(&mut self, changed: bool) -> Result<bool, SiftError> {
        Ok(self.flag(30, changed)?.b0)
    }
    fn settle_phase(&mut self, full: bool, settle_bp: bool) -> Result<bool, SiftError> {
        let m = CW14VacOp {
            b0: full,
            b1: settle_bp,
            ..Default::default()
        };
        Ok(self.run(33, m)?.b0)
    }
    fn seal_tier_and_handoff(
        &mut self,
        full: bool,
        backpressure: bool,
    ) -> Result<(u64, i32, bool), SiftError> {
        let m = CW14VacOp {
            b0: full,
            b1: backpressure,
            ..Default::default()
        };
        let r = self.run(34, m)?;
        Ok((r.u0, r.i0, r.b0))
    }
}

impl VacSweepHost for PgVacMainHost {
    fn sweep_inputs(&mut self) -> Result<SweepInputs, SiftError> {
        let mut c = CSiftVacSweepInputs::default();
        self.fill(40, &mut c)?;
        Ok(SweepInputs {
            has_preagg: c.preagg,
            has_list_lookup: c.list_lookup,
            snapshot_blocked: c.snapshot_blocked,
            is_autovac: c.autovac,
            is_par_worker: c.par_worker,
            mode_is_cleanup: c.cleanup,
            in_par_mode: c.in_parallel,
            uses_local_bufs: c.local_buffers,
            vac_hold: c.hold,
            vac_par_workers: c.vacuum_workers,
            max_par_workers: c.parallel_workers,
            max_par_maint_workers: c.maintenance_workers,
            nentries: c.nentries,
        })
    }
    fn owe_compactions(&mut self) -> Result<(), SiftError> {
        self.act(41)
    }
    fn planned_groups(
        &mut self,
        entry: usize,
        backpressure: bool,
        mode: i32,
    ) -> Result<i32, SiftError> {
        let m = CW14VacOp {
            i0: entry as i32,
            i1: mode,
            b0: backpressure,
            ..Default::default()
        };
        Ok(self.run(42, m)?.i0)
    }
    fn trace_compactions(&mut self, planned: u64) -> Result<(), SiftError> {
        let m = CW14VacOp {
            u0: planned,
            ..Default::default()
        };
        self.run(43, m)?;
        Ok(())
    }
    fn open_window(
        &mut self,
        first: usize,
        backpressure: bool,
    ) -> Result<(bool, usize), SiftError> {
        let m = CW14VacOp {
            i0: first as i32,
            b0: backpressure,
            ..Default::default()
        };
        let r = self.run(44, m)?;
        Ok((r.b0, r.i0.max(1) as usize))
    }
    fn window_step(&mut self, slot: usize) -> Result<(i32, u64), SiftError> {
        let r = self.at(45, slot)?;
        Ok((r.i0, r.u0))
    }
    fn compact_foreground(
        &mut self,
        entry: usize,
        backpressure: bool,
        fold_high_cd: bool,
        written: &mut u64,
        cd_written: &mut u64,
    ) -> Result<i32, SiftError> {
        let m = CW14VacOp {
            i0: entry as i32,
            b0: backpressure,
            b1: fold_high_cd,
            u0: *written,
            u1: *cd_written,
            ..Default::default()
        };
        let r = self.run(46, m)?;
        *written = r.u0;
        *cd_written = r.u1;
        Ok(r.i0)
    }
    fn delta_work_remains(&mut self, entry: usize) -> Result<bool, SiftError> {
        Ok(self.at(47, entry)?.b0)
    }
    fn finish_sweep(&mut self, finished: &[u32]) -> Result<(), SiftError> {
        let m = CW14VacOp {
            i0: finished.len() as i32,
            cp0: finished.as_ptr().cast(),
            ..Default::default()
        };
        self.run(48, m)?;
        Ok(())
    }
}

impl VacTailHost for PgVacMainHost {
    fn fsm_reclaim(&mut self) -> Result<u64, SiftError> {
        Ok(self.run(31, CW14VacOp::default())?.u0)
    }
    fn quarantine_bp(&mut self) -> Result<bool, SiftError> {
        self.ask(32)
    }
    fn step_spent(&mut self) -> Result<bool, SiftError> {
        self.ask(37)
    }
    fn merge_neighbours(&mut self) -> Result<(), SiftError> {
        self.act(50)
    }
    fn say_deferred(&mut self, written: u64) -> Result<(), SiftError> {
        let m = CW14VacOp {
            u0: written,
            ..Default::default()
        };
        self.run(51, m)?;
        Ok(())
    }
    fn pace(&mut self) -> Result<(), SiftError> {
        self.act(52)
    }
    fn scope_state(&mut self) -> Result<(bool, bool), SiftError> {
        let r = self.run(53, CW14VacOp::default())?;
        Ok((r.b0, r.b1))
    }
    fn refresh_scopes(&mut self, merged: bool) -> Result<i32, SiftError> {
        Ok(self.flag(54, merged)?.i0)
    }
    fn defer_scopes(&mut self, scoped: bool) -> Result<(), SiftError> {
        self.flag(55, scoped)?;
        Ok(())
    }
    fn pack_tails(&mut self) -> Result<i32, SiftError> {
        Ok(self.run(56, CW14VacOp::default())?.i0)
    }
    fn reloc_inputs(&mut self) -> Result<RelocInputs, SiftError> {
        let mut c = CSiftVacRelocInputs::default();
        self.fill(60, &mut c)?;
        Ok(RelocInputs {
            reusable: c.reusable,
            meta_before_dead: c.dead_before,
            total_l0: c.total_l0,
            tuples_removed: c.tuples_removed,
            high_water: c.high_water,
            has_l0_count: c.has_l0_count,
        })
    }
    fn relocate_tail(&mut self, merged: bool, skip_current: bool) -> Result<bool, SiftError> {
        let m = CW14VacOp {
            b0: merged,
            b1: skip_current,
            ..Default::default()
        };
        Ok(self.run(61, m)?.b0)
    }
    fn rehome_due(&mut self) -> Result<bool, SiftError> {
        self.ask(62)
    }
    fn drain_meta_pool(&mut self) -> Result<(), SiftError> {
        self.act(63)
    }
    fn owe_tail(&mut self) -> Result<bool, SiftError> {
        self.ask(70)
    }
    fn shrink_tail(&mut self) -> Result<(bool, bool), SiftError> {
        let r = self.run(71, CW14VacOp::default())?;
        Ok((r.b0, r.b1))
    }
    fn reclaim_maintenance(&mut self) -> Result<(), SiftError> {
        self.act(72)
    }
    fn clear_asked(&mut self) -> Result<(), SiftError> {
        self.act(73)
    }
    fn note_ok(&mut self, changed: bool) -> Result<(), SiftError> {
        self.flag(74, changed)?;
        Ok(())
    }
    fn may_record_clean(&mut self) -> Result<bool, SiftError> {
        self.ask(75)
    }
    fn record_clean(&mut self, settled_version: u64) -> Result<(), SiftError> {
        let m = CW14VacOp {
            u0: settled_version,
            ..Default::default()
        };
        self.run(76, m)?;
        Ok(())
    }
    fn end_run(&mut self, lock_skipped: bool) -> Result<(), SiftError> {
        self.flag(77, lock_skipped)?;
        Ok(())
    }
}

/// Runs the phase state machine of `sift_f2_vacuum_run_step` (`run.c`).
///
/// # Safety
/// Output pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vac_run_step_body(
    host_ctx: *mut c_void,
    mode: c_int,
    changed: bool,
    budget: u64,
    step_out: *mut c_int,
    vac_done_out: *mut bool,
    vac_owed_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if step_out.is_null() || vac_done_out.is_null() || vac_owed_out.is_null() {
            return Err(invalid_err("null run_step_body arg"));
        }
        let mut host = PgVacMainHost { ctx: host_ctx };
        let (rstep, vdone, vowed) = run_vacuum_step_body(&mut host, mode, changed, budget)?;
        // SAFETY: output pointers non-null.
        unsafe {
            *step_out = rstep;
            *vac_done_out = vdone;
            *vac_owed_out = vowed;
        }
        Ok(())
    })
}

/// Evaluates `clean_maint_fast_path` and the `clean_maint_record` entry scan (`run.c`).
///
/// # Safety
/// `clean` / `entries` pointers match counts; output pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe extern "C" fn sift_rs_vac_clean_and_reloc(
    clean: *const CSiftMaintCleanStamp,
    entries: *const CSiftPartitionEntry,
    nentries: c_int,
    hot_mask: u16,
    op: c_int,
    u_args: *const u64,
    i_args: *const i64,
    out_b0: *mut bool,
    out_b1: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if out_b0.is_null() {
            return Err(invalid_err("null out_b0"));
        }
        match op {
            0 => {
                if clean.is_null() {
                    return Err(invalid_err("null clean"));
                }
                // SAFETY: `clean` non-null; `u_args` holds 15 u64s; `i_args` holds 1 i64.
                let (c, u, i) = unsafe { (*clean, opt_slice(u_args, 15), opt_slice(i_args, 1)) };
                let live = CleanStampCheck {
                    manifest_version: u[0],
                    next_gen: u[1],
                    scope_dir_gen: u[2],
                    tier_dir_gen: u[3],
                    state_flags: u[4] as u32,
                    npartitions: u[5] as u32,
                    high_water: u[6] as u32,
                    total_dead: u[7],
                    jrnl_blk: u[8] as u32,
                    failures_consec: u[9] as u32,
                    nblocks: u[10] as u32,
                    meta_free: u[11] as u32,
                    quarantine_blocks: u[12],
                    struct_pending_blocks: u[13],
                    reusable_blocks: u[14],
                    cut_at: i[0],
                };
                let ok = clean_stamp_matches(
                    &live,
                    c.manifest_version,
                    c.next_gen,
                    c.scope_dir_gen,
                    c.tier_dir_gen,
                    c.state_flags,
                    c.npartitions,
                    c.high_water,
                    c.meta_free,
                    c.reusable_blocks,
                    c.hot_cut,
                    c.has_hot_parts,
                    INVALID_BLOCK_NUMBER,
                );
                // SAFETY: `out_b0` non-null.
                unsafe { *out_b0 = ok };
            }
            1 => {
                // SAFETY: `entries` holds `nentries` entries.
                let es = unsafe { opt_slice(entries, nentries.max(0) as usize) };
                let infos: Vec<VacPartInfo> = es.iter().map(entry_to_info).collect();
                match scan_clean_maint_entries(&infos, INVALID_BLOCK_NUMBER, hot_mask) {
                    Some(hot) => {
                        // SAFETY: output pointers valid.
                        unsafe {
                            *out_b0 = true;
                            if !out_b1.is_null() {
                                *out_b1 = hot;
                            }
                        }
                    }
                    // SAFETY: `out_b0` non-null.
                    None => unsafe { *out_b0 = false },
                }
            }
            _ => return Err(invalid_err("bad vac_clean_and_reloc op")),
        }
        Ok(())
    })
}
