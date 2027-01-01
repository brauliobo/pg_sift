use core::ffi::{CStr, c_int};
use core::ptr;
use sift_pg_base::pg::RelFields as _;
use sift_pg_base::zero::FromZeros;

use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_f2_wire::tail_pass::rehome::{self, Collected, Counters, Host, Lock, Meta, Space, Stats};
use sift_host::SiftError;

use crate::f2::manifest::fm::AccessExclusive;
use crate::f2::manifest::fsm::check::{
    sift_rs_fsm_meta_move_short_below, sift_rs_fsm_meta_short_below, sift_rs_fsm_meta_used_from,
    sift_rs_fsm_rehome_cut, sift_rs_fsm_rehome_ready, sift_rs_fsm_slab_rehome_start,
};
use crate::f2::manifest::fsm::rehome_coalesce::{rehome_lists, sift_fsm_meta_move_set, slab_room_below};
use crate::f2::manifest::fsm::rt_release::{meta_pool_drain, reclaim_rel};
use crate::f2::manifest::fsm::shrink::{suffix_blocks, tail_lock, tail_shrink};
use crate::f2::storage::abi::base::CRelFileLocator;
use crate::f2::storage::common::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call_out};
use crate::guard::run_ffi;

use super::collect::{sample_tail, tail_collect, tail_rehome_manifest, tail_relist};
use super::move_ops::tail_move_pieces;
use super::prims::{
    CTail, CTailIoSnap, CTailOwnerCounters, CTailRelSnap, CTailResume, HEADER_ONLY, PIECES_MOVED,
    SIFT_FSM_REHOME_SLACK, SIFT_TAIL_MOVE_HOLDERS, sift_f2s3_chk_mcxt_create_try, sift_f2s3_tail_io_snap,
    sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_mcxt_current, sift_f2s3_tail_mf_rehome_owners_try,
    sift_f2s3_tail_owner_counters, sift_f2s3_tail_rehome_packed_try, sift_f2s3_tail_rel_snap_try,
    sift_f2s3_tail_stats_ptr, sift_f2s3_tail_visit,
};

use crate::abi::SIFT_BUDGET_MAINT_MEM;

use crate::f2::consts::SIFT_BLCKSZ;

struct RehomeHost<'r> {
    rel: &'r HostRel,
    lock: Option<AccessExclusive<'r>>,
    /// The key that the part lists it writes are in.
    key_sig: u32,
    locator: CRelFileLocator,
    pass: Option<&'r HostMemCtx>,
    window: *mut HostMemCtx,
    window_mcxt: Option<sift_pg_base::pg::PgMcxtGuard>,
    high_water: u32,
    nscopes: c_int,
    tail: CTail,
    resume: CTailResume,
    io: CTailIoSnap,
}

impl<'r> RehomeHost<'r> {
    fn new(rel: &'r HostRel, pass: Option<&'r HostMemCtx>, key_sig: u32) -> Self {
        Self {
            rel,
            key_sig,
            lock: None,
            locator: FromZeros::new_zeroed(),
            pass,
            window: ptr::null_mut(),
            window_mcxt: None,
            high_water: 0,
            nscopes: 0,
            tail: FromZeros::new_zeroed(),
            resume: FromZeros::new_zeroed(),
            io: CTailIoSnap::default(),
        }
    }

    fn snap(&self, need_fsm_stats: bool) -> Result<CTailRelSnap, SiftError> {
        unsafe { sift_f2s3_tail_rel_snap_try(self.rel, None, need_fsm_stats) }
    }
}

impl Host for RehomeHost<'_> {
    type Error = SiftError;

    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap(false)?.standby_blocks_tail)
    }

    fn standby_streams(&mut self) -> Result<bool, SiftError> {
        Ok((crate::host::bindings().f1.sift_maint_standby_streams)())
    }

    fn vacuum_reading(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `self.rel` is a valid open `Relation`.
        unsafe { (crate::host::bindings().crt.sift_horizon_vacuum_reading)(self.rel.as_ptr()) }
    }

    fn scanned_here(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap(false)?.scanned_here)
    }

    fn check_interrupts(&mut self) -> Result<(), SiftError> {
        sift_pg_base::pg::check_interrupts()?;
        Ok(())
    }

    fn mark_io(&mut self) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let budget = (crate::host::bindings().crt.sift_mem_budget_bytes)(SIFT_BUDGET_MAINT_MEM, 1, 1).min(2 << 20);
            self.resume.budget = budget;
            self.resume.limit = SIFT_TAIL_MOVE_HOLDERS.min(budget / (64 * 1024)) as i32;
            let mut eb = SiftErrBuf::default();
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(
                self.pass.map_or(core::ptr::null_mut(), sift_abi::HostMemCtx::as_ptr),
            );
            let st = sift_f2s3_chk_mcxt_create_try(c"sift tail rehome window".as_ptr(), &mut self.window, &mut eb);
            drop(_mcxt);
            sift_pg_base::pg::error::check_status(st, &eb)?;
            sift_f2s3_tail_io_snap(&mut self.io);
            Ok(())
        }
    }

    fn account_io(&mut self) -> Result<(), SiftError> {
        let mut now = CTailIoSnap::default();
        // SAFETY: reads PG BufferUsage + WalUsage counters.
        unsafe { sift_f2s3_tail_io_snap(&mut now) };
        // SAFETY: `sift_rehome_stats` is backend-local global.
        let s = unsafe { &mut *sift_f2s3_tail_stats_ptr() };
        s.hits = s.hits.wrapping_add((now.hits - self.io.hits) as u64);
        s.reads = s.reads.wrapping_add((now.reads - self.io.reads) as u64);
        s.dirtied = s.dirtied.wrapping_add((now.dirtied - self.io.dirtied) as u64);
        s.written = s.written.wrapping_add((now.written - self.io.written) as u64);
        s.wal = s.wal.wrapping_add(now.wal.wrapping_sub(self.io.wal));
        s.temp_read = s.temp_read.wrapping_add((now.temp_read - self.io.temp_read) as u64);
        s.temp_written = s.temp_written.wrapping_add((now.temp_written - self.io.temp_written) as u64);
        Ok(())
    }

    fn meta(&mut self) -> Result<Meta, SiftError> {
        let s = self.snap(false)?;
        self.high_water = s.high_water;
        self.nscopes = s.nscopes;
        Ok(Meta { high_water: s.high_water, manifest_version: s.manifest_version, nscopes: s.nscopes })
    }

    fn same_file(&mut self) -> Result<bool, SiftError> {
        let s = self.snap(false)?;
        Ok(s.locator.spc_oid == self.locator.spc_oid
            && s.locator.db_oid == self.locator.db_oid
            && s.locator.rel_number == self.locator.rel_number)
    }

    fn slab_rehome_start(&mut self, high_water: u32) -> Result<u32, SiftError> {
        sift_rs_fsm_slab_rehome_start(self.rel, high_water)
    }

    fn rehome_cut(&mut self, top: u32, high_water: u32) -> Result<u32, SiftError> {
        // SAFETY: testing phase counter (`rehome_begin_visits`).
        unsafe { sift_f2s3_tail_visit(6) };
        self.locator = self.snap(false)?.locator;
        // SAFETY: as above.
        unsafe { sift_f2s3_tail_visit(8) };
        sift_rs_fsm_rehome_cut(self.rel, top, high_water)
    }

    fn rehome_ready(&mut self, top: u32, cut: u32) -> Result<bool, SiftError> {
        sift_rs_fsm_rehome_ready(self.rel, top, cut)
    }

    fn slab_room_below(&mut self, cut: u32) -> Result<bool, SiftError> {
        slab_room_below(self.rel, cut)
    }

    fn meta_short_below(&mut self, cut: u32) -> Result<u32, SiftError> {
        sift_rs_fsm_meta_short_below(self.rel, cut, true)
    }

    fn meta_used_from(&mut self, cut: u32) -> Result<u32, SiftError> {
        sift_rs_fsm_meta_used_from(self.rel, cut)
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
        Ok(suffix_blocks(self.rel, nblocks)?.1)
    }

    fn drain_pool_and_reclaim(&mut self) -> Result<(), SiftError> {
        meta_pool_drain(self.rel)?;
        self.reclaim_exclusive()
    }

    fn reclaim_exclusive(&mut self) -> Result<(), SiftError> {
        reclaim_rel(self.rel, true, true).map(|_| ())
    }

    fn meta_move(&mut self, on: bool) -> Result<(), SiftError> {
        sift_fsm_meta_move_set(unsafe {
            <*mut sift_abi::HostRel>::as_ref(if on { self.rel.as_ptr() } else { ptr::null_mut() })
        });
        Ok(())
    }

    fn rehome_lists(&mut self, cut: u32) -> Result<u64, SiftError> {
        rehome_lists(self.rel, cut).map(u64::from)
    }

    fn tail_shrink(&mut self) -> Result<(), SiftError> {
        tail_shrink(self.rel, false).map(|_| ())
    }

    fn rehome_owners(&mut self, cut: u32, cursor: &mut u64) -> Result<(bool, i32), SiftError> {
        let mut moved: c_int = 0;
        let mut done = false;
        sift_f2s3_tail_mf_rehome_owners_try(self.rel, cut, cursor, &mut moved, &mut done)?;
        Ok((done, moved))
    }

    fn collect(&mut self, cut: u32) -> Result<Collected, SiftError> {
        let mut key = self.resume.key;
        let r_ptr = &raw mut self.resume;
        // SAFETY: `self.rel` and `r_ptr` are valid.
        self.tail = unsafe { tail_collect(self.rel, self.high_water, self.nscopes, cut, &mut key, r_ptr)? };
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
        unsafe { tail_rehome_manifest(self.rel, cut, &self.tail, self.key_sig) }
    }

    fn rehome_holders(&mut self, cut: u32) -> Result<(), SiftError> {
        // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
        unsafe {
            let mut move_cx = ptr::null_mut();
            sift_pg_base::host_result!(sift_f2s3_chk_mcxt_create_try(c"sift tail header move".as_ptr(), &mut move_cx))?;
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(move_cx);
            let hres = (|| -> Result<(), SiftError> {
                let n = usize::try_from(self.tail.n).unwrap_or(0);
                let mut any_moved = false;
                for i in 0..n {
                    let (part, span, item) =
                        (&*self.tail.part.add(i), &*self.tail.span.add(i), &*self.tail.item.add(i));
                    if part.meta_hi == self.tail.high_water {
                        if any_moved {
                            let need = (u32::try_from(part.nstream).unwrap_or(0) / 512)
                                .saturating_add(2 + SIFT_FSM_REHOME_SLACK * 2);
                            if sift_rs_fsm_meta_move_short_below(self.rel, cut, need, true)? > 0 {
                                reclaim_rel(self.rel, true, true)?;
                                any_moved = false;
                            }
                        }
                        let mv = tail_move_pieces(self.rel, span.kind, item, part, HEADER_ONLY, None)?;
                        if mv == PIECES_MOVED {
                            any_moved = true;
                        }
                    }

                    sample_tail(&self.tail);
                    pg_mcxt_reset(move_cx);
                }
                if any_moved {
                    reclaim_rel(self.rel, true, true)?;
                }
                Ok(())
            })();

            drop(_mcxt);
            pg_mcxt_delete(move_cx);

            hres?;
            sift_f2s3_tail_rehome_packed_try(self.rel, cut, &self.tail)?;
            Ok(())
        }
    }

    fn open_window(&mut self) -> Result<Lock, SiftError> {
        match tail_lock(self.rel, false)? {
            Ok(lock) => self.lock = Some(lock),
            Err(busy) => {
                return Ok(Lock { lock_skipped: busy.lock_skipped, standby_skipped: busy.standby_skipped });
            }
        }
        // SAFETY: `mark_io` made this context, which lives as long as the pass.
        self.window_mcxt = Some(unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.window) });
        Ok(Lock { lock_skipped: false, standby_skipped: false })
    }

    fn note_lock_yield(&mut self, lock_skipped: bool) -> Result<(), SiftError> {
        if lock_skipped && (crate::host::bindings().crt.sift_worker_paced)() {
            (crate::host::bindings().maint.sift_pacer_note_lock_yield)(self.rel.oid());
        }
        Ok(())
    }

    fn close_window(&mut self) -> Result<(), SiftError> {
        sift_fsm_meta_move_set(None);
        self.lock = None;
        self.window_mcxt.take();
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
        let _window_mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(self.window) };
        let res = tail_relist(self.rel, &entry, version, self.key_sig);
        drop(_window_mcxt);
        unsafe {
            pg_mcxt_reset(self.window);
        }
        self.resume.prepared = entry.part_id;
        self.resume.checkpoint.part_id = 0;
        res
    }

    fn report(&mut self, advanced: u64, written: u64) -> Result<(), SiftError> {
        // SAFETY: reads `sift_rehome_stats.holders`.
        let holders = unsafe { (*sift_f2s3_tail_stats_ptr()).holders };
        use crate::f2::storage::compact::runner::vac::run_types::SIFT_PHASE_RELOCATE;
        (crate::host::bindings().maint.sift_maint_stage)(SIFT_PHASE_RELOCATE as u32, holders, 0);
        (crate::host::bindings().crt.sift_progress_step)(advanced as i64, written.saturating_mul(SIFT_BLCKSZ));
        Ok(())
    }

    fn gate(&mut self, _finishing: bool) -> Result<(), SiftError> {
        #[cfg(feature = "testing")]
        unsafe { sift_pg_base::host_result!(super::prims::sift_tail_gate(_finishing)) }?;
        Ok(())
    }
}

pub(super) unsafe fn run_rehome_impl(rel: &HostRel, key_sig: u32) -> Result<(bool, bool), SiftError> {
    unsafe {
        // SAFETY: testing phase counter (`rehome_run_visits`).
        {
            sift_f2s3_tail_visit(7)
        };
        let pass = sift_f2s3_tail_mcxt_current();
        let mut host = RehomeHost::new(rel, pass.as_ref(), key_sig);
        // SAFETY: `sift_rehome_stats` is backend-local global.
        let stats: &mut Stats = &mut *sift_f2s3_tail_stats_ptr();
        let mut skipped = false;
        let done = rehome::run(&mut host, stats, &mut skipped)?;
        Ok((done, skipped))
    }
}

/// # Safety
/// `rel` must be open.
pub unsafe fn sift_f2_reclaimable_blocks(rel: &HostRel, hw: u32, top: u32) -> u64 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel.as_ptr(), 0u64, |out, eb| {
            run_ffi(eb, || {
                let mut host = RehomeHost::new(rel, None, 0);
                let space = host.space()?;
                *out = rehome::reclaimable(&mut host, &space, hw, top)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
pub unsafe fn sift_f2_tail_rehome_settled(rel: &HostRel) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let reason = (*sift_f2s3_tail_stats_ptr()).reason;
        if reason.is_null() {
            return false;
        }
        if CStr::from_ptr(reason).to_bytes() != b"complete" {
            return false;
        }

        pg_rs_call_out(rel.as_ptr(), false, |out, eb| {
            run_ffi(eb, || {
                let mut host = RehomeHost::new(rel, None, 0);
                *out = rehome::settled(&mut host)?;
                Ok(())
            })
        })
    }
}
