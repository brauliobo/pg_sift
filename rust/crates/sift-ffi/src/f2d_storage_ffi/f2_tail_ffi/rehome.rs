//! Format 2 metadata slab rehoming host (replaces `src/host_pg/f2_tail_pg_rehome.c`
//! and `flip3_f2_storage/tail_rehome_ffi.rs`).

use core::ffi::{CStr, c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tail_pass::rehome::{self, Collected, Counters, Host, Lock, Meta, Space, Stats};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CRelFileLocator;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_check_interrupts_try;
use crate::f2d_storage_ffi::{check_eb, err_from_buf};
use crate::guard::run_ffi;
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_reading;
use crate::r3_core_ffi::memtrack::sift_mem_budget_bytes;
use crate::r3_core_ffi::progress_ops::sift_progress_step;
use crate::r3_core_ffi::worker::sift_worker_paced;
use crate::r3_f1_ct_ffi::core_space_ops::sift_maint_standby_streams;
use crate::r3_f2_fm_ffi::fsm_rehome_coalesce::sift_fsm_meta_move_set;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call_out};

use super::collect::{sample_tail, tail_collect, tail_rehome_manifest, tail_relist};
use super::move_ops::tail_move_pieces;
use super::prims::{
    CTail, CTailIoSnap, CTailLockRes, CTailOwnerCounters, CTailRelSnap, CTailResume, HEADER_ONLY,
    PIECES_MOVED, SIFT_TAIL_MOVE_HOLDERS, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_tail_fsm_action_try, sift_f2s3_tail_io_snap, sift_f2s3_tail_mcxt_bytes,
    sift_f2s3_tail_mcxt_current, sift_f2s3_tail_meta_hw, sift_f2s3_tail_mf_rehome_owners_try,
    sift_f2s3_tail_misc_try, sift_f2s3_tail_owner_counters, sift_f2s3_tail_rehome_packed_try,
    sift_f2s3_tail_rel_snap_try, sift_f2s3_tail_stats_ptr, sift_f2s3_tail_unlock_rel,
    sift_f2s3_tail_visit,
};

const SIFT_BUDGET_MAINT_MEM: c_int = 2;
const SIFT_BLCKSZ: u64 = 8192;

struct RehomeHost {
    rel: *mut c_void,
    locator: CRelFileLocator,
    pass: *mut c_void,
    window: *mut c_void,
    high_water: u32,
    nscopes: c_int,
    tail: CTail,
    resume: CTailResume,
    io: CTailIoSnap,
}

impl RehomeHost {
    unsafe fn new(rel: *mut c_void, pass: *mut c_void) -> Self {
        Self {
            rel,
            // SAFETY: all POD structs.
            locator: unsafe { zeroed() },
            pass,
            window: ptr::null_mut(),
            high_water: 0,
            nscopes: 0,
            // SAFETY: POD.
            tail: unsafe { zeroed() },
            // SAFETY: POD.
            resume: unsafe { zeroed() },
            io: CTailIoSnap::default(),
        }
    }

    fn snap(&self, need_fsm_stats: bool) -> Result<CTailRelSnap, SiftError> {
        let mut out = CTailRelSnap::default();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_tail_rel_snap_try` uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2s3_tail_rel_snap_try(self.rel, ptr::null(), need_fsm_stats, &mut out, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }

    fn fsm_u64(&self, action: c_int, a: u64, b: u64) -> Result<u64, SiftError> {
        unsafe { super::prims::tail_fsm_u64(self.rel, action, a, b) }
    }
}

impl Host for RehomeHost {
    type Error = SiftError;

    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap(false)?.standby_blocks_tail)
    }

    fn standby_streams(&mut self) -> Result<bool, SiftError> {
        Ok(sift_maint_standby_streams())
    }

    fn vacuum_reading(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.rel` is a valid open `Relation`.
        Ok(unsafe { sift_horizon_vacuum_reading(self.rel) })
    }

    fn scanned_here(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap(false)?.scanned_here)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2_pg_check_interrupts_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2_pg_check_interrupts_try(&mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn mark_io(&mut self) -> Result<(), SiftError> {
        let budget = sift_mem_budget_bytes(SIFT_BUDGET_MAINT_MEM, 1, 1).min(2 << 20);
        self.resume.budget = budget;
        self.resume.limit = SIFT_TAIL_MOVE_HOLDERS.min(budget / (64 * 1024)) as c_int;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: switches into `self.pass` to parent the window context.
        let old = unsafe { sift_f2s3_chk_mcxt_switch(self.pass) };
        let st = unsafe {
            sift_f2s3_chk_mcxt_create_try(
                c"sift tail rehome window".as_ptr(),
                &mut self.window,
                &mut eb,
            )
        };
        // SAFETY: restores previous context.
        unsafe { sift_f2s3_chk_mcxt_switch(old) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: reads PG BufferUsage + WalUsage counters.
        unsafe { sift_f2s3_tail_io_snap(&mut self.io) };
        Ok(())
    }

    fn account_io(&mut self) -> Result<(), SiftError> {
        let mut now = CTailIoSnap::default();
        // SAFETY: reads PG BufferUsage + WalUsage counters.
        unsafe { sift_f2s3_tail_io_snap(&mut now) };
        // SAFETY: `sift_rehome_stats` is backend-local global.
        let s = unsafe { &mut *sift_f2s3_tail_stats_ptr() };
        s.hits = s.hits.wrapping_add((now.hits - self.io.hits) as u64);
        s.reads = s.reads.wrapping_add((now.reads - self.io.reads) as u64);
        s.dirtied = s
            .dirtied
            .wrapping_add((now.dirtied - self.io.dirtied) as u64);
        s.written = s
            .written
            .wrapping_add((now.written - self.io.written) as u64);
        s.wal = s.wal.wrapping_add(now.wal.wrapping_sub(self.io.wal));
        s.temp_read = s
            .temp_read
            .wrapping_add((now.temp_read - self.io.temp_read) as u64);
        s.temp_written = s
            .temp_written
            .wrapping_add((now.temp_written - self.io.temp_written) as u64);
        Ok(())
    }

    fn meta(&mut self) -> Result<Meta, SiftError> {
        let s = self.snap(false)?;
        self.high_water = s.high_water;
        self.nscopes = s.nscopes;
        Ok(Meta {
            high_water: s.high_water,
            manifest_version: s.manifest_version,
            nscopes: s.nscopes,
        })
    }

    fn same_file(&mut self) -> Result<bool, SiftError> {
        let s = self.snap(false)?;
        Ok(s.locator.spc_oid == self.locator.spc_oid
            && s.locator.db_oid == self.locator.db_oid
            && s.locator.rel_number == self.locator.rel_number)
    }

    fn slab_rehome_start(&mut self, high_water: u32) -> Result<u32, SiftError> {
        Ok(self.fsm_u64(8, u64::from(high_water), 0)? as u32)
    }

    fn rehome_cut(&mut self, top: u32, high_water: u32) -> Result<u32, SiftError> {
        // SAFETY: testing phase counter (`rehome_begin_visits`).
        unsafe { sift_f2s3_tail_visit(6) };
        self.locator = self.snap(false)?.locator;
        Ok(self.fsm_u64(9, u64::from(top), u64::from(high_water))? as u32)
    }

    fn rehome_ready(&mut self, top: u32, cut: u32) -> Result<bool, SiftError> {
        Ok(self.fsm_u64(10, u64::from(top), u64::from(cut))? != 0)
    }

    fn slab_room_below(&mut self, cut: u32) -> Result<bool, SiftError> {
        Ok(self.fsm_u64(11, u64::from(cut), 0)? != 0)
    }

    fn meta_short_below(&mut self, cut: u32) -> Result<u32, SiftError> {
        Ok(self.fsm_u64(6, u64::from(cut), 1)? as u32)
    }

    fn meta_used_from(&mut self, cut: u32) -> Result<u32, SiftError> {
        Ok(self.fsm_u64(7, u64::from(cut), 0)? as u32)
    }

    fn reusable_blocks(&mut self) -> Result<u64, SiftError> {
        Ok(self.snap(false)?.reusable)
    }

    fn nblocks(&mut self) -> Result<u32, SiftError> {
        Ok(self.snap(false)?.nblocks)
    }

    fn space(&mut self) -> Result<Space, SiftError> {
        let s = self.snap(true)?;
        Ok(Space {
            nblocks: s.nblocks,
            reusable: s.reusable,
            quarantine: s.quarantine,
            struct_pending: s.struct_pending,
            meta_free: s.meta_free,
        })
    }

    fn suffix_matured(&mut self, nblocks: u32) -> Result<u64, SiftError> {
        self.fsm_u64(12, u64::from(nblocks), 0)
    }

    fn drain_pool_and_reclaim(&mut self) -> Result<(), SiftError> {
        let _ = self.fsm_u64(4, 0, 0)?;
        Ok(())
    }

    fn reclaim_exclusive(&mut self) -> Result<(), SiftError> {
        let _ = self.fsm_u64(3, 0, 0)?;
        Ok(())
    }

    fn meta_move(&mut self, on: bool) -> Result<(), SiftError> {
        // SAFETY: sets/clears FSM meta-move target.
        unsafe {
            let _ = sift_fsm_meta_move_set(if on { self.rel } else { ptr::null_mut() });
        }
        Ok(())
    }

    fn rehome_lists(&mut self, cut: u32) -> Result<u64, SiftError> {
        self.fsm_u64(13, u64::from(cut), 0)
    }

    fn tail_shrink(&mut self) -> Result<(), SiftError> {
        let _ = self.fsm_u64(1, 0, 0)?;
        Ok(())
    }

    fn rehome_owners(&mut self, cut: u32, cursor: &mut u64) -> Result<(bool, i32), SiftError> {
        let mut moved: c_int = 0;
        let mut done = false;
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_tail_mf_rehome_owners_try` uses `SIFT_HOST_TRY`.
        let st = unsafe {
            sift_f2s3_tail_mf_rehome_owners_try(
                self.rel, cut, cursor, &mut moved, &mut done, &mut eb,
            )
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok((done, moved))
    }

    fn collect(&mut self, cut: u32) -> Result<Collected, SiftError> {
        let mut key = self.resume.key;
        let r_ptr = &raw mut self.resume;
        // SAFETY: `self.rel` and `r_ptr` are valid.
        self.tail = unsafe {
            tail_collect(
                self.rel,
                self.high_water,
                self.nscopes,
                cut,
                &mut key,
                r_ptr,
            )?
        };
        self.resume.key = key;
        Ok(Collected {
            holders: self.tail.n,
            lists: self.tail.nlists,
            offset: self.resume.offset,
            scope: self.resume.scope,
            checkpoint: self.resume.checkpoint.part_id != 0,
            incomplete: self.resume.incomplete,
            directory_done: self.resume.directory_done,
        })
    }

    fn rehome_manifest(&mut self, cut: u32) -> Result<bool, SiftError> {
        // SAFETY: `self.rel` and `self.tail` are valid.
        unsafe { tail_rehome_manifest(self.rel, cut, &self.tail) }
    }

    fn rehome_holders(&mut self, cut: u32) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        let mut move_cx = ptr::null_mut();
        check_eb(
            unsafe {
                sift_f2s3_chk_mcxt_create_try(
                    c"sift tail header move".as_ptr(),
                    &mut move_cx,
                    &mut eb,
                )
            },
            &eb,
        )?;
        // SAFETY: switches into `move_cx`, restores and deletes on exit.
        let old = unsafe { sift_f2s3_chk_mcxt_switch(move_cx) };
        let hres = (|| -> Result<(), SiftError> {
            let n = usize::try_from(self.tail.n).unwrap_or(0);
            for i in 0..n {
                // SAFETY: `i < n` within `tail.{part,span,item}`.
                let (part, span, item) = unsafe {
                    (
                        &*self.tail.part.add(i),
                        &*self.tail.span.add(i),
                        &*self.tail.item.add(i),
                    )
                };
                if part.meta_hi == self.tail.high_water {
                    let mv = unsafe {
                        tail_move_pieces(self.rel, span.kind, item, part, HEADER_ONLY, None)?
                    };
                    if mv == PIECES_MOVED {
                        let _ = self.fsm_u64(3, 0, 0)?;
                    }
                }
                // SAFETY: samples peak memory and resets scratch context.
                unsafe {
                    sample_tail(&self.tail);
                    pg_mcxt_reset(move_cx);
                }
            }
            Ok(())
        })();
        // SAFETY: restores context and deletes `move_cx`.
        unsafe {
            sift_f2s3_chk_mcxt_switch(old);
            pg_mcxt_delete(move_cx);
        }
        hres?;
        // SAFETY: `sift_f2s3_tail_rehome_packed_try` uses `SIFT_HOST_TRY`.
        let st = unsafe { sift_f2s3_tail_rehome_packed_try(self.rel, cut, &self.tail, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn open_window(&mut self) -> Result<Lock, SiftError> {
        let mut lock = CTailLockRes::default();
        let mut eb = SiftErrBuf::zeroed();
        // action 14 = `sift_fsm_tail_lock(rel, false)`.
        let st = unsafe {
            sift_f2s3_tail_fsm_action_try(self.rel, 14, 0, 0, ptr::null_mut(), &mut lock, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        if !lock.lock_skipped && !lock.standby_skipped {
            // SAFETY: switches into `self.window`.
            unsafe { sift_f2s3_chk_mcxt_switch(self.window) };
        }
        Ok(Lock {
            lock_skipped: lock.lock_skipped,
            standby_skipped: lock.standby_skipped,
        })
    }

    fn note_lock_yield(&mut self, lock_skipped: bool) -> Result<(), SiftError> {
        if lock_skipped && sift_worker_paced() {
            let mut eb = SiftErrBuf::zeroed();
            // op 5 = `sift_pacer_note_lock_yield(RelationGetRelid(rel))`.
            let st = unsafe { sift_f2s3_tail_misc_try(self.rel, 5, 0, 0, ptr::null(), &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        Ok(())
    }

    fn close_window(&mut self) -> Result<(), SiftError> {
        // SAFETY: clears meta_move, unlocks relation, switches back to `self.pass`.
        unsafe {
            let _ = sift_fsm_meta_move_set(ptr::null_mut());
            sift_f2s3_tail_unlock_rel(self.rel);
            sift_f2s3_chk_mcxt_switch(self.pass);
        }
        Ok(())
    }

    fn counters(&mut self) -> Result<Counters, SiftError> {
        let mut c = CTailOwnerCounters::default();
        // SAFETY: reads owner & xlog counters.
        unsafe { sift_f2s3_tail_owner_counters(&mut c) };
        Ok(Counters {
            list_pages: c.list_pages,
            page_writes: c.page_writes,
            owner_writes: c.owner_writes,
            owner_peak: c.owner_peak,
        })
    }

    fn reset_window(&mut self) -> Result<u64, SiftError> {
        // SAFETY: measures and resets `self.window`.
        let cur = unsafe { sift_f2s3_tail_mcxt_bytes(self.window, false) };
        let bytes = self.resume.peak.max(cur) as u64;
        // SAFETY: resets `self.window`.
        unsafe { pg_mcxt_reset(self.window) };
        Ok(bytes)
    }

    fn relist_checkpoint(&mut self, version: u64) -> Result<bool, SiftError> {
        let entry = self.resume.checkpoint;
        // SAFETY: switches into `self.window`, runs relist, restores `self.pass` and resets.
        unsafe { sift_f2s3_chk_mcxt_switch(self.window) };
        let res = unsafe { tail_relist(self.rel, &entry, version) };
        // SAFETY: restores `self.pass` and resets `self.window`.
        unsafe {
            sift_f2s3_chk_mcxt_switch(self.pass);
            pg_mcxt_reset(self.window);
        }
        self.resume.prepared = entry.part_id;
        self.resume.checkpoint.part_id = 0;
        res
    }

    fn report(&mut self, advanced: u64, written: u64) -> Result<(), SiftError> {
        // SAFETY: reads `sift_rehome_stats.holders`.
        let holders = unsafe { (*sift_f2s3_tail_stats_ptr()).holders };
        let mut eb = SiftErrBuf::zeroed();
        // op 4 = `sift_maint_stage(SIFT_PHASE_RELOCATE, holders, 0)`.
        let st = unsafe { sift_f2s3_tail_misc_try(self.rel, 4, holders, 0, ptr::null(), &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        sift_progress_step(advanced as i64, written.saturating_mul(SIFT_BLCKSZ));
        Ok(())
    }

    fn gate(&mut self, finishing: bool) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // op 6 = `SIFT_F2_GATE(finishing ? REHOME_FINISH : REHOME_WINDOW)`.
        let st = unsafe {
            sift_f2s3_tail_misc_try(self.rel, 6, u64::from(finishing), 0, ptr::null(), &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }
}

pub(super) unsafe fn run_rehome_impl(rel: *mut c_void) -> Result<(bool, bool), SiftError> {
    // SAFETY: testing phase counter (`rehome_run_visits`).
    unsafe { sift_f2s3_tail_visit(7) };
    let pass = unsafe { sift_f2s3_tail_mcxt_current() };
    let mut host = unsafe { RehomeHost::new(rel, pass) };
    // SAFETY: `sift_rehome_stats` is backend-local global.
    let stats: &mut Stats = unsafe { &mut *sift_f2s3_tail_stats_ptr() };
    let mut skipped = false;
    let done = rehome::run(&mut host, stats, &mut skipped)?;
    Ok((done, skipped))
}

/// # Safety
/// `rel` and `meta` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_reclaimable_blocks(
    rel: *mut c_void,
    meta: *const c_void,
    top: u32,
) -> u64 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, 0u64, |out, eb| {
            run_ffi(eb, || {
                let mut host = RehomeHost::new(rel, ptr::null_mut());
                let space = host.space()?;
                let hw = sift_f2s3_tail_meta_hw(meta);
                *out = rehome::reclaimable(&mut host, &space, hw, top)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tail_rehome_settled(rel: *mut c_void) -> bool {
    // SAFETY: `sift_rehome_stats.reason` is null or a static C string.
    let reason = unsafe { (*sift_f2s3_tail_stats_ptr()).reason };
    if reason.is_null() {
        return false;
    }
    // SAFETY: valid C string.
    if unsafe { CStr::from_ptr(reason) }.to_bytes() != b"complete" {
        return false;
    }
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut host = RehomeHost::new(rel, ptr::null_mut());
                *out = rehome::settled(&mut host)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be valid; `lock_skipped` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tail_rehome_run(
    rel: *mut c_void,
    lock_skipped: *mut bool,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, true, |out, eb| {
            run_ffi(eb, || {
                let (done, skipped) = run_rehome_impl(rel)?;
                if skipped && !lock_skipped.is_null() {
                    *lock_skipped = true;
                }
                *out = done;
                Ok(())
            })
        })
    }
}
