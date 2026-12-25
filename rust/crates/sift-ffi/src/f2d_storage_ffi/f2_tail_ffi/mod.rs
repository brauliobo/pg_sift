//! Format 2 tail relocation host and C-ABI entrypoints
//! (replaces `src/host_pg/f2_tail_pg.c` and `flip3_f2_storage/tail_relocate_ffi.rs`).

pub mod collect;
mod collect_scopes;
pub mod move_ops;
pub mod prims;
mod prims_tail;
pub mod rehome;
pub mod stream_ops;

use core::ffi::{c_int, c_void};
use core::mem::zeroed;
use core::ptr;

use sift_abi::format::SIFT_BOUND_BYTES;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_wire::tail_pass::rehome::Stats;
use sift_f2_wire::tail_pass::relocate::{
    self, Cursor, Holders, Host, Item, PiecesMove, Policy, Rewrite,
};
use sift_f2_wire::tail_plan::{self, Part, Pick, Span};
use sift_host::SiftError;

use crate::f2d_storage_ffi::abi::CExtent;
use crate::f2d_storage_ffi::err_from_buf;
use crate::f2d_storage_ffi::pg_prims::{
    pace_pay, sift_f2_pg_check_interrupts_try, vac_delay_point,
};
use crate::guard::{opt_slice, run_ffi};
use crate::r3_core_ffi::horizon::sift_horizon_vacuum_read_end;
use crate::r3_core_ffi::memtrack::sift_mem_release_os;
use crate::r3_f1_ct_ffi::core_space_ops::sift_maint_standby_streams;
use crate::r3_f2_pc_ffi::{pg_mcxt_delete, pg_mcxt_reset, pg_rs_call_out};
use crate::tbc_rest_ffi::shm_lease::sift_lease_gen_cursor;

use self::collect::{slab_run_start, tail_collect};
use self::move_ops::{tail_move_below, tail_move_pieces};
use self::prims::{
    CTail, CTailPart, CTailRelSnap, CTailResume, PIECES_MOVED, PIECES_NO_ROOM,
    SIFT_TAIL_MAX_PIECES, sift_f2s3_chk_mcxt_create_try, sift_f2s3_chk_mcxt_switch,
    sift_f2s3_tail_cursor_get_try, sift_f2s3_tail_cursor_set_try,
    sift_f2s3_tail_fsm_alloc_below_try, sift_f2s3_tail_mcxt_bytes, sift_f2s3_tail_meta_hw,
    sift_f2s3_tail_misc_try, sift_f2s3_tail_rel_snap_try, sift_f2s3_tail_stats_ptr,
    sift_f2s3_tail_write_pref_cb_try,
};
use self::rehome::run_rehome_impl;
use crate::f2d_storage_ffi::pg_prims::sift_f2_pg_horizon_vac_begin_try;

struct RelocateHost {
    rel: *mut c_void,
    store: *const c_void,
    horizon: u64,
    outer: *mut c_void,
    pass: *mut c_void,
    run_outer: *mut c_void,
    move_cx: *mut c_void,
    tail: CTail,
}

impl RelocateHost {
    unsafe fn new(rel: *mut c_void, store: *const c_void, horizon: u64) -> Self {
        Self {
            rel,
            store,
            horizon,
            outer: ptr::null_mut(),
            pass: ptr::null_mut(),
            run_outer: ptr::null_mut(),
            move_cx: ptr::null_mut(),
            // SAFETY: POD.
            tail: unsafe { zeroed() },
        }
    }

    fn snap(&self) -> Result<CTailRelSnap, SiftError> {
        let mut out = CTailRelSnap::default();
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `sift_f2s3_tail_rel_snap_try` uses `SIFT_HOST_TRY`.
        let st =
            unsafe { sift_f2s3_tail_rel_snap_try(self.rel, self.store, false, &mut out, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(out)
    }

    fn fsm_u64(&self, action: c_int, a: u64, b: u64) -> Result<u64, SiftError> {
        unsafe { prims::tail_fsm_u64(self.rel, action, a, b) }
    }
}

impl<'t> Host<'t> for RelocateHost {
    type Error = SiftError;

    fn step_active(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap()?.step_active)
    }

    fn step_spent(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap()?.step_spent)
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

    fn pace(&mut self) -> Result<(), SiftError> {
        vac_delay_point()?;
        pace_pay()
    }

    fn standby_blocks_tail(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap()?.standby_blocks_tail)
    }

    fn standby_streams(&mut self) -> Result<bool, SiftError> {
        Ok(sift_maint_standby_streams())
    }

    fn xid_unassignable(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap()?.xid_unassignable)
    }

    fn paced_keeps_dead(&mut self) -> Result<bool, SiftError> {
        Ok(self.snap()?.paced_keeps_dead)
    }

    fn high_water(&mut self) -> Result<u32, SiftError> {
        Ok(self.snap()?.high_water)
    }

    fn gen_floor(&mut self) -> Result<u64, SiftError> {
        let s = self.snap()?;
        // SAFETY: `s.locator` is a valid `RelFileLocator`.
        let cursor = unsafe { sift_lease_gen_cursor((&raw const s.locator).cast()) };
        Ok(s.next_gen.min(cursor))
    }

    fn nblocks(&mut self) -> Result<u32, SiftError> {
        Ok(self.snap()?.nblocks)
    }

    fn reusable_blocks(&mut self) -> Result<u64, SiftError> {
        Ok(self.snap()?.reusable)
    }

    fn slab_rehome_start(&mut self, high_water: u32) -> Result<u32, SiftError> {
        Ok(self.fsm_u64(8, u64::from(high_water), 0)? as u32)
    }

    fn meta_used_from(&mut self, block: u32) -> Result<u32, SiftError> {
        Ok(self.fsm_u64(7, u64::from(block), 0)? as u32)
    }

    fn tail_shrink(&mut self, relocated: bool) -> Result<(), SiftError> {
        let _ = self.fsm_u64(1, u64::from(relocated), 0)?;
        Ok(())
    }

    fn reclaim(&mut self) -> Result<(), SiftError> {
        let _ = self.fsm_u64(2, 0, 0)?;
        Ok(())
    }

    fn rehome(&mut self) -> Result<(bool, bool), SiftError> {
        // SAFETY: `self.rel` is valid.
        unsafe { run_rehome_impl(self.rel) }
    }

    fn open_pass(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: creates pass context and switches into it.
        let st = unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift tail relocate".as_ptr(), &mut self.pass, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: switches into `self.pass`.
        self.outer = unsafe { sift_f2s3_chk_mcxt_switch(self.pass) };
        Ok(())
    }

    fn reset_pass(&mut self) -> Result<(), SiftError> {
        // SAFETY: resets `self.pass`.
        unsafe { pg_mcxt_reset(self.pass) };
        Ok(())
    }

    fn close_pass(&mut self, release: bool) -> Result<(), SiftError> {
        // SAFETY: measures allocated bytes, switches back to `self.outer`, deletes `self.pass`.
        let freed = unsafe { sift_f2s3_tail_mcxt_bytes(self.pass, true) };
        unsafe {
            sift_f2s3_chk_mcxt_switch(self.outer);
            pg_mcxt_delete(self.pass);
        }
        self.pass = ptr::null_mut();
        if release {
            sift_mem_release_os(freed);
        }
        Ok(())
    }

    fn open_run(&mut self) -> Result<(), SiftError> {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: switches into `self.pass` to parent `move_cx`.
        let st = unsafe {
            sift_f2s3_chk_mcxt_create_try(c"sift tail move".as_ptr(), &mut self.move_cx, &mut eb)
        };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        // SAFETY: switches into `self.move_cx` and begins vacuum read horizon.
        self.run_outer = unsafe { sift_f2s3_chk_mcxt_switch(self.move_cx) };
        let st = unsafe { sift_f2_pg_horizon_vac_begin_try(self.rel, &mut eb) };
        if st != SiftStatus::Ok {
            return Err(err_from_buf(st, &eb));
        }
        Ok(())
    }

    fn close_run(&mut self) -> Result<(), SiftError> {
        // SAFETY: restores context, deletes `move_cx`, ends vacuum read horizon.
        unsafe {
            sift_f2s3_chk_mcxt_switch(self.run_outer);
            pg_mcxt_delete(self.move_cx);
            sift_horizon_vacuum_read_end(self.rel);
        }
        self.move_cx = ptr::null_mut();
        Ok(())
    }

    fn collect(&mut self, key: &mut [u8; SIFT_BOUND_BYTES]) -> Result<Holders<'t>, SiftError> {
        let s = self.snap()?;
        let slab_lo = unsafe { slab_run_start(self.rel, s.high_water)? };
        // SAFETY: switches into `self.pass` so `self.tail` arrays live for the run.
        unsafe { sift_f2s3_chk_mcxt_switch(self.pass) };
        let t_res = unsafe {
            tail_collect(
                self.rel,
                s.high_water,
                s.nscopes,
                slab_lo,
                key,
                ptr::null_mut(),
            )
        };
        // SAFETY: always switches back to `self.move_cx`.
        unsafe { sift_f2s3_chk_mcxt_switch(self.move_cx) };
        self.tail = t_res?;
        let n = usize::try_from(self.tail.n).unwrap_or(0);
        // SAFETY: `self.tail.{span,part,item}` live in `self.pass` for the run.
        let (span, part, item) = unsafe {
            (
                opt_slice(self.tail.span, n),
                opt_slice(self.tail.part, n),
                opt_slice(self.tail.item, n),
            )
        };
        Ok(Holders {
            high_water: s.high_water,
            span: span.to_vec(),
            // SAFETY: each part's `stream` lives in `self.pass` for the run.
            part: part.iter().map(|p| unsafe { p.as_part() }).collect(),
            item: item
                .iter()
                .map(|i| Item {
                    generation: i.generation,
                    level: i.level,
                    packed: i.packed,
                })
                .collect(),
            slab_pins: self.tail.slab_pins,
            complete: self.tail.complete,
        })
    }

    fn reset_move(&mut self) -> Result<(), SiftError> {
        // SAFETY: resets per-move scratch context.
        unsafe { pg_mcxt_reset(self.move_cx) };
        Ok(())
    }

    fn move_pieces(
        &mut self,
        at: usize,
        cut: u32,
        whole: Option<&Pick>,
    ) -> Result<PiecesMove, SiftError> {
        // SAFETY: `at < self.tail.n`.
        let (span, item, part) = unsafe {
            (
                &*self.tail.span.add(at),
                &*self.tail.item.add(at),
                &*self.tail.part.add(at),
            )
        };
        let rc = unsafe { tail_move_pieces(self.rel, span.kind, item, part, cut, whole)? };
        Ok(match rc {
            PIECES_MOVED => PiecesMove::Moved,
            PIECES_NO_ROOM => PiecesMove::NoRoom,
            _ => PiecesMove::Skipped,
        })
    }

    fn move_below(
        &mut self,
        at: usize,
        pick: &Pick,
        keep_dead: bool,
    ) -> Result<Rewrite, SiftError> {
        // SAFETY: `at < self.tail.n`.
        let (span, item) = unsafe { (&*self.tail.span.add(at), &*self.tail.item.add(at)) };
        let (moved, rewritten) = unsafe {
            tail_move_below(
                self.rel,
                self.store,
                span,
                item,
                pick,
                self.horizon,
                keep_dead,
            )?
        };
        Ok(Rewrite { moved, rewritten })
    }

    fn refresh_scopes(&mut self) -> Result<(), SiftError> {
        let s = self.snap()?;
        if s.scoped && !s.standby_blocks_tail {
            let mut eb = SiftErrBuf::zeroed();
            // op 7 = `sift_f2_scope_request_refresh(rel)`.
            let st = unsafe { sift_f2s3_tail_misc_try(self.rel, 7, 0, 0, ptr::null(), &mut eb) };
            if st != SiftStatus::Ok {
                return Err(err_from_buf(st, &eb));
            }
        }
        Ok(())
    }
}

/// # Safety
/// `rel` and `store` must be valid; `lock_skipped` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tail_relocate_ex(
    rel: *mut c_void,
    store: *const c_void,
    horizon: u64,
    _hot_cut: i64,
    skip_scope: bool,
    keep_dead: bool,
    skip_gen_from: u64,
    lock_skipped: *mut bool,
) -> bool {
    if !lock_skipped.is_null() {
        // SAFETY: `lock_skipped` is writable.
        unsafe { *lock_skipped = false };
    }
    // SAFETY: resets backend-local `sift_rehome_stats` to `"idle"`.
    unsafe {
        let mut idle: Stats = zeroed();
        idle.reason = c"idle".as_ptr();
        *sift_f2s3_tail_stats_ptr() = idle;
    }
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let mut host = RelocateHost::new(rel, store, horizon);
                let step = host.step_active()?;
                let mut cursor = Cursor::default();
                if step {
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2s3_tail_cursor_get_try(rel, &mut cursor, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                }
                let policy = Policy {
                    skip_scope,
                    keep_dead,
                    skip_gen_from,
                };
                let mut skipped = false;
                let more = relocate::relocate(&mut host, policy, &mut cursor, &mut skipped)?;
                if step {
                    let mut ceb = SiftErrBuf::zeroed();
                    let st = sift_f2s3_tail_cursor_set_try(rel, &cursor, &mut ceb);
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                }
                if skipped && !lock_skipped.is_null() {
                    *lock_skipped = true;
                }
                *out = more;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` and `store` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_tail_relocate(
    rel: *mut c_void,
    store: *const c_void,
    horizon: u64,
    hot_cut: i64,
) {
    // SAFETY: forwards to `sift_f2_tail_relocate_ex`.
    unsafe {
        let _ = sift_f2_tail_relocate_ex(
            rel,
            store,
            horizon,
            hot_cut,
            false,
            false,
            0,
            ptr::null_mut(),
        );
    }
}

/// # Safety
/// `rel` must be valid; `guard` may be null; `write_fn` is a valid C callback.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tail_write_below_cut(
    rel: *mut c_void,
    want_blocks: u64,
    cut: u32,
    guard: *mut c_void,
    write_fn: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
) -> bool {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, false, |out, eb| {
            run_ffi(eb, || {
                let max = want_blocks.min(SIFT_TAIL_MAX_PIECES) as usize;
                let mut ext: Vec<CExtent> = if max > 0 {
                    vec![zeroed(); max]
                } else {
                    Vec::new()
                };
                let mut n: c_int = 0;
                let mut ceb = SiftErrBuf::zeroed();
                if max > 0 {
                    let st = sift_f2s3_tail_fsm_alloc_below_try(
                        rel,
                        want_blocks,
                        cut,
                        false,
                        ext.as_mut_ptr(),
                        max as c_int,
                        &mut n,
                        &mut ceb,
                    );
                    if st != SiftStatus::Ok {
                        return Err(err_from_buf(st, &ceb));
                    }
                }
                let ext_ptr = if n > 0 { ext.as_ptr() } else { ptr::null() };
                let st = sift_f2s3_tail_write_pref_cb_try(
                    rel, ext_ptr, n, guard, write_fn, arg, &mut ceb,
                );
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                *out = n > 0;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel` must be a valid open PostgreSQL `Relation`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tail_slab_run_start(rel: *mut c_void, high_water: u32) -> u32 {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, high_water, |out, eb| {
            run_ffi(eb, || {
                *out = slab_run_start(rel, high_water)?;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `rel`, `meta`, and `key` must be valid; `resume` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tail_collect(
    rel: *mut c_void,
    meta: *const c_void,
    slab_lo: u32,
    key: *mut u8,
    resume: *mut CTailResume,
) -> CTail {
    // SAFETY: `pg_rs_call_out` drops all Rust locals before any PG error raise.
    unsafe {
        pg_rs_call_out(rel, zeroed(), |out, eb| {
            run_ffi(eb, || {
                let mut k = [0u8; SIFT_BOUND_BYTES];
                ptr::copy_nonoverlapping(key, k.as_mut_ptr(), SIFT_BOUND_BYTES);
                let hw = sift_f2s3_tail_meta_hw(meta);
                let mut snap = CTailRelSnap::default();
                let mut ceb = SiftErrBuf::zeroed();
                let st = sift_f2s3_tail_rel_snap_try(rel, ptr::null(), false, &mut snap, &mut ceb);
                if st != SiftStatus::Ok {
                    return Err(err_from_buf(st, &ceb));
                }
                let t = tail_collect(rel, hw, snap.nscopes, slab_lo, &mut k, resume)?;
                ptr::copy_nonoverlapping(k.as_ptr(), key, SIFT_BOUND_BYTES);
                *out = t;
                Ok(())
            })
        })
    }
}

/// # Safety
/// `span` holds `n` spans and `out` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tail_pick(
    span: *const Span,
    n: c_int,
    hw: u32,
    free_blocks: u64,
    min_gap: u32,
    out: *mut Pick,
) -> bool {
    // SAFETY: caller contract.
    let sl = unsafe { opt_slice(span, usize::try_from(n).unwrap_or(0)) };
    let (pick, found) = tail_plan::pick(sl, hw, free_blocks, min_gap);
    // SAFETY: `out` is writable.
    unsafe { *out = pick };
    found
}

/// # Safety
/// `span` and `part` hold `n` entries; `cut` is writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tail_pick_cut(
    span: *const Span,
    part: *const CTailPart,
    n: c_int,
    hw: u32,
    require_end: bool,
    free_blocks: u64,
    min_gap: u32,
    from: u32,
    cut: *mut u32,
) -> bool {
    let n = usize::try_from(n).unwrap_or(0);
    // SAFETY: caller contract.
    let (span, part) = unsafe { (opt_slice(span, n), opt_slice(part, n)) };
    // SAFETY: each part names its `nstream` extents for the call.
    let parts: Vec<Part<'_>> = part.iter().map(|p| unsafe { p.as_part() }).collect();
    let found = tail_plan::pick_cut(span, &parts, hw, require_end, free_blocks, min_gap, from);
    found.is_some_and(|(at, enough)| {
        // SAFETY: `cut` is writable.
        unsafe { *cut = at };
        enough
    })
}
