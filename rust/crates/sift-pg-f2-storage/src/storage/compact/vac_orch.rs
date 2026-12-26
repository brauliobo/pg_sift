//! FFI bridge for `sift-f2-compact::{vac_orch,vac_maint_exec}` backing
//! `src/col/f2/vacuum/maint.c` via a single-switch `SIFT_HOST_TRY` dispatcher.

use crate::f2::storage::common::compact_visit;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_f2_compact::visit::CompactVisit;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_compact::vac_maint_exec::{
    MaintStepCtx, MaintStepHost, run_maint_step, run_note_flushes,
};
use sift_f2_compact::vac_orch::{
    CompactWalkHost, VacMaintCursor, VacPartInfo, maint_job_of, resolve_compact_policy,
};
use sift_host::SiftError;

use crate::f2::storage::abi::structs::CSiftPartitionEntry;
use crate::f2::storage::common::invalid_err;
use crate::ffi_guard;
use crate::guard::opt_slice;

/// Uniform 64-byte op message for single-switch PG host dispatchers (`vacuum/int.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CW14VacOp {
    pub u0: u64,
    pub u1: u64,
    pub u2: u64,
    pub i64_0: i64,
    pub i0: i32,
    pub i1: i32,
    pub u32_0: u32,
    pub b0: bool,
    pub b1: bool,
    pub b2: bool,
    pub u8_0: u8,
    pub cp0: *const c_void,
    pub p0: *mut c_void,
}

impl Default for CW14VacOp {
    fn default() -> Self {
        Self {
            u0: 0,
            u1: 0,
            u2: 0,
            i64_0: 0,
            i0: 0,
            i1: 0,
            u32_0: 0,
            b0: false,
            b1: false,
            b2: false,
            u8_0: 0,
            cp0: ptr::null(),
            p0: ptr::null_mut(),
        }
    }
}

/// C-ABI mirror of `SiftMaintCursor` (`src/core/maint/sched.h`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftMaintCursor {
    pub key_lo: [u8; 40],
    pub retry: c_int,
    pub active: bool,
    pub rewind: bool,
    pub compact: u8,
    pub _pad: u8,
    pub compact_part: u64,
}

/// C-ABI context for `sift_rs_vac_maint_step`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CW14MaintStepIn {
    pub kind: c_int,
    pub tier: c_int,
    pub db: u32,
    pub l0_threshold: u32,
    pub part_id: u64,
    pub enqueued_at: i64,
    pub budget: u64,
    pub started_bytes: u64,
    pub cursor: CSiftMaintCursor,
    pub is_index: bool,
    pub indisvalid: bool,
    pub keep_dead: bool,
    pub vacuum_truncate: bool,
    pub worker_paced: bool,
    pub _pad: [u8; 3],
}

const _: () = assert!(core::mem::size_of::<CW14VacOp>() == 64);
const _: () = assert!(core::mem::size_of::<CSiftMaintCursor>() == 56);

use crate::f2::storage::compact::exec_core::vac_maint_api::vac_maint_op_try;

#[inline]
pub(crate) fn entry_to_info(e: &CSiftPartitionEntry) -> VacPartInfo {
    VacPartInfo {
        part_id: e.part_id,
        key_lo: e.key_lo,
        key_hi: e.key_hi,
        nparts: e.nparts,
        l0_count: u32::from(e.l0_count),
        total_rows: e.total_rows,
        total_dead: e.total_dead,
        flags: e.flags as u16,
        l0_slab_blk: e.l0_slab_blk,
        pend_del_blk: e.pend_del_blk,
    }
}

#[inline]
fn cur_to_c(c: &VacMaintCursor) -> CSiftMaintCursor {
    CSiftMaintCursor {
        key_lo: c.key_lo,
        retry: c.retry,
        active: c.active,
        rewind: c.rewind,
        compact: c.compact,
        _pad: 0,
        compact_part: c.compact_part,
    }
}

#[inline]
fn cur_from_c(c: &CSiftMaintCursor) -> VacMaintCursor {
    VacMaintCursor {
        key_lo: c.key_lo,
        retry: c.retry,
        active: c.active,
        rewind: c.rewind,
        compact: c.compact,
        compact_part: c.compact_part,
    }
}

fn call_maint(ctx: *mut c_void, op: c_int, mut m: CW14VacOp) -> Result<CW14VacOp, SiftError> {
    // SAFETY: dispatches directly to Rust `vac_maint_op_try`.
    unsafe { vac_maint_op_try(ctx, op, &mut m)? };
    Ok(m)
}

struct PgMaintHost {
    ctx: *mut c_void,
    last_raw: Vec<CSiftPartitionEntry>,
    fresh_raw: CSiftPartitionEntry,
}

impl PgMaintHost {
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

    fn read_entries_op(
        &mut self,
        whole: bool,
        key_lo: *const u8,
    ) -> Result<Vec<VacPartInfo>, SiftError> {
        let r = call_maint(
            self.ctx,
            1,
            CW14VacOp {
                b0: whole,
                cp0: key_lo.cast(),
                ..Default::default()
            },
        )?;
        // SAFETY: `r.p0` holds `r.i0` entries allocated by C dispatcher.
        let slice = unsafe { opt_slice(r.p0.cast::<CSiftPartitionEntry>(), r.i0.max(0) as usize) };
        self.last_raw = slice.to_vec();
        let infos = self.last_raw.iter().map(entry_to_info).collect();
        let _ = call_maint(
            self.ctx,
            2,
            CW14VacOp {
                p0: r.p0,
                ..Default::default()
            },
        )?;
        Ok(infos)
    }

    fn check_part(&mut self, e: &VacPartInfo, kind: c_int) -> Result<CW14VacOp, SiftError> {
        let raw = self.raw_for(e);
        call_maint(
            self.ctx,
            4,
            CW14VacOp {
                i0: kind,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )
    }
}

impl CompactWalkHost for PgMaintHost {
    fn visit(&mut self, visit: CompactVisit) {
        compact_visit(visit);
    }

    fn read_batch(
        &mut self,
        whole: bool,
        key_lo: &[u8; 40],
    ) -> Result<Vec<VacPartInfo>, SiftError> {
        self.read_entries_op(whole, key_lo.as_ptr())
    }
    fn find_fresh(
        &mut self,
        part_id: u64,
        key_lo: &[u8; 40],
    ) -> Result<Option<VacPartInfo>, SiftError> {
        // SAFETY: zero-init C struct.
        let mut fresh: CSiftPartitionEntry = unsafe { core::mem::zeroed() };
        let r = call_maint(
            self.ctx,
            3,
            CW14VacOp {
                u0: part_id,
                cp0: key_lo.as_ptr().cast(),
                p0: ptr::addr_of_mut!(fresh).cast(),
                ..Default::default()
            },
        )?;
        if r.b0 {
            self.fresh_raw = fresh;
            Ok(Some(entry_to_info(&fresh)))
        } else {
            Ok(None)
        }
    }
    fn settle_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        Ok(self.check_part(e, 0)?.b0)
    }
    fn fold_pages(&mut self, e: &VacPartInfo) -> Result<u32, SiftError> {
        Ok(self.check_part(e, 1)?.u32_0)
    }
    fn partition_dead_due(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        Ok(self.check_part(e, 2)?.b0)
    }
    fn single_dead_l0(&mut self, e: &VacPartInfo) -> Result<bool, SiftError> {
        Ok(self.check_part(e, 3)?.b0)
    }
    fn l0_crowded(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(
            self.ctx,
            4,
            CW14VacOp {
                i0: 4,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn pacer_defer_p2(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(
            self.ctx,
            4,
            CW14VacOp {
                i0: 5,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn maint_stage_scan(&mut self, idx: i32, total: i32) {
        let _ = call_maint(
            self.ctx,
            5,
            CW14VacOp {
                i0: 1,
                i1: idx,
                u32_0: total as u32,
                ..Default::default()
            },
        );
    }
    fn maint_skip(&mut self, reason: i32) {
        let _ = call_maint(
            self.ctx,
            6,
            CW14VacOp {
                i0: reason,
                ..Default::default()
            },
        );
    }
    fn fold_high_cd(&mut self, e: &VacPartInfo) -> Result<(i32, u64, bool), SiftError> {
        let raw = self.raw_for(e);
        let r = call_maint(
            self.ctx,
            7,
            CW14VacOp {
                b0: true,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?;
        Ok((r.i0, r.u1, r.b1))
    }
    fn compact_partition(
        &mut self,
        e: &VacPartInfo,
        compact_flags: u8,
        written: &mut u64,
    ) -> Result<(i32, bool), SiftError> {
        let raw = self.raw_for(e);
        let r = call_maint(
            self.ctx,
            7,
            CW14VacOp {
                b0: false,
                u8_0: compact_flags,
                u0: *written,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?;
        *written = r.u0;
        Ok((r.i0, r.b1))
    }
    fn request_tier(&mut self, kind: i32, tier: i32, e: &VacPartInfo) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        Ok(call_maint(
            self.ctx,
            8,
            CW14VacOp {
                i0: kind,
                i1: tier,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?
        .b0)
    }
}

impl MaintStepHost for PgMaintHost {
    fn read_claim_entries(&mut self) -> Result<Vec<VacPartInfo>, SiftError> {
        self.read_entries_op(false, ptr::null())
    }
    fn slab_due(&mut self, e: &VacPartInfo) -> Result<(i32, u32, u64), SiftError> {
        let r = self.check_part(e, 6)?;
        Ok((r.i0, r.u32_0, r.u0))
    }
    fn slab_flush_at(&mut self, e: &VacPartInfo, head: u32) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        Ok(call_maint(
            self.ctx,
            9,
            CW14VacOp {
                u32_0: head,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?
        .b0)
    }
    fn pend_del_ready(&mut self, e: &VacPartInfo, is_p0: bool) -> Result<bool, SiftError> {
        let raw = self.raw_for(e);
        Ok(call_maint(
            self.ctx,
            10,
            CW14VacOp {
                b0: is_p0,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?
        .b0)
    }
    fn del_bulk_fold(&mut self, e: &VacPartInfo) -> Result<(), SiftError> {
        let raw = self.raw_for(e);
        call_maint(
            self.ctx,
            11,
            CW14VacOp {
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn step_spent(&mut self, budget: u64) -> Result<bool, SiftError> {
        Ok(call_maint(
            self.ctx,
            12,
            CW14VacOp {
                u0: budget,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn step_bytes(&mut self) -> Result<u64, SiftError> {
        Ok(call_maint(self.ctx, 13, CW14VacOp::default())?.u0)
    }
    fn step_active_budget_exceeded(&mut self, budget: u64) -> Result<bool, SiftError> {
        Ok(call_maint(
            self.ctx,
            14,
            CW14VacOp {
                u0: budget,
                ..Default::default()
            },
        )?
        .b0)
    }
    fn vacuum_delay_and_pace(&mut self) -> Result<(), SiftError> {
        call_maint(
            self.ctx,
            15,
            CW14VacOp {
                b0: true,
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn pace_pay(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 15, CW14VacOp::default())?;
        Ok(())
    }
    fn quarantine_backpressure(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(self.ctx, 16, CW14VacOp::default())?.b0)
    }
    fn fsm_reclaim_maint(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 17, CW14VacOp::default())?;
        Ok(())
    }
    fn note_pend_del_parts(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 18, CW14VacOp::default())?;
        Ok(())
    }
    fn request_tail_if_due(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 19, CW14VacOp::default())?;
        Ok(())
    }
    fn merge_neighbours(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 20, CW14VacOp::default())?;
        Ok(())
    }
    fn pack_tails(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 21, CW14VacOp::default())?;
        Ok(())
    }
    fn scope_refresh(&mut self) -> Result<i32, SiftError> {
        Ok(call_maint(self.ctx, 22, CW14VacOp::default())?.i0)
    }
    fn has_pack_owners_compat(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(self.ctx, 23, CW14VacOp::default())?.b0)
    }
    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(self.ctx, 24, CW14VacOp::default())?.b0)
    }
    fn shrink_tail(
        &mut self,
        cursor: &mut VacMaintCursor,
    ) -> Result<(bool, bool, bool), SiftError> {
        let mut cc = cur_to_c(cursor);
        let r = call_maint(
            self.ctx,
            25,
            CW14VacOp {
                p0: ptr::addr_of_mut!(cc).cast(),
                ..Default::default()
            },
        )?;
        *cursor = cur_from_c(&cc);
        Ok((r.b0, r.b1, r.b2))
    }
    fn pacer_note_lock_yield(&mut self) -> Result<(), SiftError> {
        call_maint(self.ctx, 26, CW14VacOp::default())?;
        Ok(())
    }
    fn set_cursor(&mut self, cursor: &VacMaintCursor) -> Result<(), SiftError> {
        let cc = cur_to_c(cursor);
        call_maint(
            self.ctx,
            27,
            CW14VacOp {
                cp0: ptr::addr_of!(cc).cast(),
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn track_seal_step(&mut self, is_probe: bool, enqueued_at: i64) -> Result<i32, SiftError> {
        Ok(call_maint(
            self.ctx,
            28,
            CW14VacOp {
                b0: is_probe,
                i64_0: enqueued_at,
                ..Default::default()
            },
        )?
        .i0)
    }
    fn maint_stage(&mut self, phase: i32, done: i32, total: i32) {
        let _ = call_maint(
            self.ctx,
            5,
            CW14VacOp {
                i0: phase,
                i1: done,
                u32_0: total as u32,
                ..Default::default()
            },
        );
    }
    fn maint_skip_until(&mut self, reason: i32, xid: u64) {
        let _ = call_maint(
            self.ctx,
            6,
            CW14VacOp {
                i0: reason,
                u0: xid,
                b0: true,
                ..Default::default()
            },
        );
    }
    fn post_compact_target(
        &mut self,
        target: &VacPartInfo,
        backpressure: bool,
    ) -> Result<bool, SiftError> {
        let raw = self.raw_for(target);
        Ok(call_maint(
            self.ctx,
            29,
            CW14VacOp {
                b0: backpressure,
                cp0: ptr::addr_of!(raw).cast(),
                ..Default::default()
            },
        )?
        .b0)
    }
    fn chain_after_compact(
        &mut self,
        merge_due: bool,
        backpressure: bool,
    ) -> Result<(), SiftError> {
        call_maint(
            self.ctx,
            30,
            CW14VacOp {
                b0: merge_due,
                b1: backpressure,
                ..Default::default()
            },
        )?;
        Ok(())
    }
    fn check_struct_pending_reclaim(&mut self) -> Result<bool, SiftError> {
        Ok(call_maint(self.ctx, 31, CW14VacOp::default())?.b0)
    }
    fn with_vac_read_guard<F, T>(&mut self, f: F) -> Result<T, SiftError>
    where
        F: FnOnce(&mut Self) -> Result<T, SiftError>,
    {
        call_maint(
            self.ctx,
            32,
            CW14VacOp {
                b0: true,
                ..Default::default()
            },
        )?;
        let res = f(self);
        let _ = call_maint(
            self.ctx,
            32,
            CW14VacOp {
                b0: false,
                ..Default::default()
            },
        );
        res
    }
}

/// Runs the complete `sift_f2_maint_step` state machine (`maint.c`).
///
/// # Safety
/// Input/output pointers must be valid.
pub(crate) unsafe extern "C" fn sift_rs_vac_maint_step(
    host_ctx: *mut c_void,
    in_ctx: *const CW14MaintStepIn,
    step_out: *mut c_int,
    job_out: *mut c_int,
    standby_out: *mut bool,
    note_ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `in_ctx` validated non-null.
        let c = unsafe { in_ctx.as_ref() }.ok_or_else(|| invalid_err("null in_ctx"))?;
        if step_out.is_null() || job_out.is_null() || standby_out.is_null() || note_ok_out.is_null()
        {
            return Err(invalid_err("null maint_step out"));
        }
        let ctx = MaintStepCtx {
            kind: c.kind,
            tier: c.tier,
            db: c.db,
            part_id: c.part_id,
            enqueued_at: c.enqueued_at,
            cursor: cur_from_c(&c.cursor),
            is_index: c.is_index,
            indisvalid: c.indisvalid,
            keep_dead: c.keep_dead,
            vacuum_truncate: c.vacuum_truncate,
            worker_paced: c.worker_paced,
            l0_threshold: c.l0_threshold,
            budget: c.budget,
            started_bytes: c.started_bytes,
        };
        let mut host = PgMaintHost {
            ctx: host_ctx,
            last_raw: Vec::new(),
            // SAFETY: zero-init placeholder.
            fresh_raw: unsafe { core::mem::zeroed() },
        };
        let out = run_maint_step(&mut host, &ctx)?;
        // SAFETY: output pointers non-null.
        unsafe {
            *step_out = out.step;
            *job_out = out.job_kind;
            *standby_out = out.standby_skipped;
            *note_ok_out = out.note_ok;
        }
        Ok(())
    })
}

/// Runs `sift_f2_maint_note_flushes` over `entries[0..n)` (`maint.c`).
///
/// # Safety
/// `entries` holds `n` entries; `waits_out` writable.
pub(crate) unsafe extern "C" fn sift_rs_vac_note_flushes(
    host_ctx: *mut c_void,
    entries: *const CSiftPartitionEntry,
    n: c_int,
    l0_threshold: u32,
    settle_min: u32,
    waits_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if waits_out.is_null() {
            return Err(invalid_err("null waits_out"));
        }
        // SAFETY: `entries` holds `n` entries.
        let es = unsafe { opt_slice(entries, n.max(0) as usize) };
        let infos: Vec<VacPartInfo> = es.iter().map(entry_to_info).collect();
        let waits = run_note_flushes(
            &infos,
            l0_threshold,
            settle_min,
            |i| {
                call_maint(
                    host_ctx,
                    40,
                    CW14VacOp {
                        i0: i as i32,
                        ..Default::default()
                    },
                )?;
                Ok(())
            },
            |i| {
                Ok(call_maint(
                    host_ctx,
                    41,
                    CW14VacOp {
                        i0: i as i32,
                        ..Default::default()
                    },
                )?
                .b0)
            },
            |i| {
                let r = call_maint(
                    host_ctx,
                    42,
                    CW14VacOp {
                        i0: i as i32,
                        ..Default::default()
                    },
                )?;
                Ok(r.b0.then_some((r.i0, r.u0)))
            },
            |i, kind, tier, urg, hor| {
                call_maint(
                    host_ctx,
                    43,
                    CW14VacOp {
                        i0: i as i32,
                        i1: kind,
                        u32_0: urg,
                        u0: hor,
                        i64_0: i64::from(tier),
                        b0: true,
                        ..Default::default()
                    },
                )?;
                Ok(())
            },
            |i, kind| {
                call_maint(
                    host_ctx,
                    43,
                    CW14VacOp {
                        i0: i as i32,
                        i1: kind,
                        b0: false,
                        ..Default::default()
                    },
                )?;
                Ok(())
            },
        )?;
        // SAFETY: `waits_out` is non-null.
        unsafe { *waits_out = waits };
        Ok(())
    })
}

/// Resolves compact policy (`sift_f2_compact_policy`) or job kind (`job_of`).
///
/// # Safety
/// Output pointers checked non-null before write.
pub(crate) unsafe extern "C" fn sift_rs_vac_policy_and_job(
    raw_l0_threshold: c_int,
    raw_dead_scale: f64,
    pct: c_int,
    maint_kind: c_int,
    l0_out: *mut c_int,
    scale_out: *mut f64,
    job_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (thr, sc) = resolve_compact_policy(raw_l0_threshold, raw_dead_scale, pct, 10);
        // SAFETY: output pointers checked non-null.
        unsafe {
            if !l0_out.is_null() {
                *l0_out = thr;
            }
            if !scale_out.is_null() {
                *scale_out = sc;
            }
            if !job_out.is_null() {
                *job_out = maint_job_of(maint_kind);
            }
        }
        Ok(())
    })
}
