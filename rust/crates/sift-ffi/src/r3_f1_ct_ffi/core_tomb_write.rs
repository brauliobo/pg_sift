//! Live C-ABI cutover for pair journal page summaries, directory pruning, header checks,
//! and tombstone rewrite orchestration in `src/core/f1/tomb/{hdr.c, write.c}`, backed by
//! `sift-maint::tomb_ops`.

use crate::r3_f1_ct_ffi::f1_shims::{
    sift_f1lt_visit_journal_summary, sift_f1tw_lock_try, sift_f1tw_prepare_dv2_try,
    sift_f1tw_rewrite_alloc_hdr_try, sift_f1tw_rewrite_drain_and_publish_try,
    sift_f1tw_rewrite_finish_hdr_try, sift_f1tw_rewrite_flush_page_try, sift_f1tw_rewrite_keep_try,
    sift_f1tw_tomb_corrupt_try, sift_f1tw_unlock,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::pg::{INVALID_BLOCK_NUMBER, INVALID_BUFFER};
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_maint::tomb_ops::{
    PairJournalSummary, SIFT_TOMB_CAP, build_journal_summary, tomb_chan_same,
};

use crate::c_host::sift_host_free;
use crate::guard::{host_try, opt_slice, run_ffi};
use crate::r3_core_ffi::pg_rs_call;
use crate::r3_f1_ct_ffi::core_lane::{sift_rs_f1_blocks_to_extents, sift_rs_f1_lane_blocks};
use crate::r3_f1_ct_ffi::core_store::{sift_rs_f1_dir_reload, sift_rs_f1_store_new_gen};
use crate::r3_f1_ct_ffi::core_tomb::{CSiftTomb, as_tomb_slice};
use crate::r3_f1_ct_ffi::core_tomb_abi::{CSiftTombLog, CSiftTombWalk};
use crate::r3_f1_ct_ffi::core_tomb_iter::{
    sift_rs_f1_tomb_walk_begin, sift_rs_f1_tomb_walk_next_rec, sift_tomb_walk_end,
};
use crate::r3_f1_ct_ffi::core_tomb_runtime::{
    sift_rs_f1_tomb_flatten, sift_rs_f1_tomb_sync, sift_tomb_find_seg, tomb_reset,
};
use crate::r3_f1_ct_ffi::{CSiftExtent, CSiftSegEntry};

/// C-ABI `PairJournalPageSummaryV1` matching `src/core/f1/tomb/tomb.h` (56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CPairJournalPageSummaryV1 {
    pub block: u32,
    pub next: u32,
    pub min_xid: u32,
    pub max_xid: u32,
    pub nent: u16,
    pub jcount: u16,
    pub flags: u32,
    pub tag_bits: [u64; 4],
}

const _: () = assert!(size_of::<CPairJournalPageSummaryV1>() == 56);

impl CPairJournalPageSummaryV1 {
    #[inline]
    pub const fn to_rs(self) -> PairJournalSummary {
        PairJournalSummary {
            block: self.block,
            next: self.next,
            min_xid: self.min_xid,
            max_xid: self.max_xid,
            nent: self.nent,
            jcount: self.jcount,
            flags: self.flags,
            tag_bits: self.tag_bits,
        }
    }

    #[inline]
    pub const fn from_rs(s: PairJournalSummary) -> Self {
        Self {
            block: s.block,
            next: s.next,
            min_xid: s.min_xid,
            max_xid: s.max_xid,
            nent: s.nent,
            jcount: s.jcount,
            flags: s.flags,
            tag_bits: s.tag_bits,
        }
    }
}

/// C-ABI `SiftTombChan` matching `src/core/f1/tomb/tomb.h` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftTombChan {
    pub flags: u32,
    pub base_xid: u32,
    pub witness: [u32; 2],
}

const _: () = assert!(size_of::<CSiftTombChan>() == 16);

/// Direct C export: `tomb_journal_make_summary`.
///
/// # Safety
/// When `n > 0`, `entries` must point to `n` readable `CSiftTomb` entries.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn tomb_journal_make_summary(
    block: u32,
    next: u32,
    entries: *const CSiftTomb,
    n: u32,
) -> CPairJournalPageSummaryV1 {
    // SAFETY: updates backend visit counter.
    unsafe { sift_f1lt_visit_journal_summary() };
    // SAFETY: `entries` holds `n` readable entries when non-null.
    let sl = unsafe { opt_slice(entries, n as usize) };
    CPairJournalPageSummaryV1::from_rs(build_journal_summary(block, next, as_tomb_slice(sl)))
}

/// Evaluates `chan_same` (`src/core/f1/tomb/hdr.c`).
///
/// # Safety
/// `old` and `neu` must point to valid `CSiftTombChan` values.
pub unsafe extern "C" fn sift_rs_f1_tomb_chan_same(
    old: *const CSiftTombChan,
    neu: *const CSiftTombChan,
) -> bool {
    // SAFETY: caller passes valid pointers.
    let (Some(o), Some(n)) = (unsafe { old.as_ref() }, unsafe { neu.as_ref() }) else {
        return false;
    };
    tomb_chan_same(
        o.flags, o.base_xid, o.witness, n.flags, n.base_xid, n.witness,
    )
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct CRewriteState {
    pub(crate) hb: i32,
    pub(crate) prev: i32,
    pub(crate) dbuf: i32,
    pub(crate) head: u32,
    pub(crate) dh: u32,
    pub(crate) dt: u32,
    pub(crate) np: u32,
    pub(crate) dnp: u32,
}

pub(crate) type TombKeepFn = unsafe extern "C" fn(*mut CSiftTomb, *mut c_void) -> bool;
pub(crate) type TombKeepDvFn = unsafe extern "C" fn(*mut CSiftTomb, u32, *mut c_void) -> bool;

fn rewrite_dv_inner(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> Result<u64, SiftError> {
    loop {
        host_try(|eb| unsafe { sift_f1tw_lock_try(rel, false, eb) })?;
        let dir_slot = unsafe { (*t).dir };
        let cxt = unsafe { (*t).cxt };
        host_try(|eb| unsafe { sift_rs_f1_dir_reload(rel, dir_slot, cxt.cast(), eb) })?;
        let old_ptr = unsafe { sift_tomb_find_seg(*dir_slot) };
        if old_ptr.is_null() {
            unsafe { sift_f1tw_unlock(rel, false) };
            host_try(|eb| unsafe {
                sift_f1tw_tomb_corrupt_try(rel, c"There is no tombstone segment.".as_ptr(), eb)
            })?;
            unreachable!();
        }
        let old = unsafe { *old_ptr };
        let old_gen = old.generation;
        unsafe { tomb_reset(t, ptr::null()) };
        host_try(|eb| unsafe { sift_rs_f1_tomb_sync(rel, t, *dir_slot, true, eb) })?;
        host_try(|eb| unsafe { sift_rs_f1_tomb_flatten(t, eb) })?;

        let mut generation = 0u64;
        host_try(|eb| unsafe { sift_rs_f1_store_new_gen(rel, &mut generation, eb) })?;
        let has_lineage = unsafe { (*t).keys.lineage != 0 };
        let mut dv2 = false;
        host_try(|eb| unsafe { sift_f1tw_prepare_dv2_try(rel, has_lineage, &mut dv2, eb) })?;

        let mut st = CRewriteState {
            hb: INVALID_BUFFER,
            prev: INVALID_BUFFER,
            dbuf: INVALID_BUFFER,
            head: INVALID_BLOCK_NUMBER,
            dh: INVALID_BLOCK_NUMBER,
            dt: INVALID_BLOCK_NUMBER,
            np: 0,
            dnp: 0,
        };
        host_try(|eb| unsafe { sift_f1tw_rewrite_alloc_hdr_try(rel, generation, &mut st, eb) })?;

        let mut wk = unsafe { core::mem::zeroed::<CSiftTombWalk>() };
        host_try(|eb| unsafe { sift_rs_f1_tomb_walk_begin(&mut wk, t, eb) })?;
        struct WalkEnd(*mut CSiftTombWalk);
        impl Drop for WalkEnd {
            fn drop(&mut self) {
                unsafe { sift_tomb_walk_end(self.0) };
            }
        }
        let _we = WalkEnd(&raw mut wk);

        let mut rec = [CSiftTomb::default(); SIFT_TOMB_CAP];
        let mut page_ents = Vec::<CSiftTomb>::with_capacity(SIFT_TOMB_CAP);
        let mut nrec = 0u32;
        let mut ent: *mut CSiftTomb = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_f1_tomb_walk_next_rec(&mut wk, rec.as_mut_ptr(), &mut nrec, &mut ent, eb)
        })?;

        let mut kept = 0u64;
        let mut dec = false;
        let mut kpg = false;
        while !ent.is_null() {
            page_ents.clear();
            while !ent.is_null() {
                if !dec {
                    host_try(|eb| unsafe {
                        sift_f1tw_rewrite_keep_try(keep, keep_dv, ent, nrec, arg, &mut kpg, eb)
                    })?;
                }
                if kpg && page_ents.len() + nrec as usize > SIFT_TOMB_CAP {
                    dec = true;
                    break;
                }
                dec = false;
                if kpg {
                    let sl = unsafe { opt_slice(ent, nrec as usize) };
                    page_ents.extend_from_slice(sl);
                    kept += u64::from(nrec);
                }
                ent = ptr::null_mut();
                host_try(|eb| unsafe {
                    sift_rs_f1_tomb_walk_next_rec(
                        &mut wk,
                        rec.as_mut_ptr(),
                        &mut nrec,
                        &mut ent,
                        eb,
                    )
                })?;
            }
            host_try(|eb| unsafe {
                sift_f1tw_rewrite_flush_page_try(
                    rel,
                    generation,
                    has_lineage,
                    dv2,
                    page_ents.as_ptr(),
                    page_ents.len() as u32,
                    &mut st,
                    eb,
                )
            })?;
        }
        drop(_we);

        let mut fresh = CSiftSegEntry::default();
        host_try(|eb| unsafe {
            sift_f1tw_rewrite_finish_hdr_try(
                rel, t, &old, generation, kept, &mut st, &mut fresh, eb,
            )
        })?;

        let mut nb2: c_int = 0;
        let mut bl: *mut u32 = ptr::null_mut();
        host_try(|eb| unsafe { sift_rs_f1_lane_blocks(rel, &old, &mut nb2, &mut bl, eb) })?;
        let last_seen = unsafe { (*t).last };
        if last_seen == INVALID_BLOCK_NUMBER {
            nb2 = 0;
        } else if !bl.is_null() && nb2 > 0 {
            let bsl = unsafe { opt_slice(bl, nb2 as usize) };
            if let Some(pos) = bsl.iter().position(|&b| b == last_seen) {
                nb2 = (pos + 1) as c_int;
            }
        }
        let mut nbuilt: c_int = 0;
        let mut built: *mut CSiftExtent = ptr::null_mut();
        host_try(|eb| unsafe {
            sift_rs_f1_blocks_to_extents(bl, nb2, old.header_blk, &mut nbuilt, &mut built, eb)
        })?;
        struct BuiltDrop(*mut CSiftExtent);
        impl Drop for BuiltDrop {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    unsafe { sift_host_free(self.0.cast()) };
                }
            }
        }
        let _bd = BuiltDrop(built);

        unsafe { sift_f1tw_unlock(rel, false) };
        host_try(|eb| unsafe { sift_f1tw_lock_try(rel, true, eb) })?;
        host_try(|eb| unsafe { sift_rs_f1_dir_reload(rel, dir_slot, cxt.cast(), eb) })?;
        let old2_ptr = unsafe { sift_tomb_find_seg(*dir_slot) };
        if old2_ptr.is_null() {
            unsafe { sift_f1tw_unlock(rel, true) };
            host_try(|eb| unsafe {
                sift_f1tw_tomb_corrupt_try(rel, c"There is no tombstone segment.".as_ptr(), eb)
            })?;
            unreachable!();
        }
        let old2 = unsafe { *old2_ptr };
        if old2.generation != old_gen {
            unsafe { sift_f1tw_unlock(rel, true) };
            continue;
        }

        let mut total_kept = kept;
        host_try(|eb| unsafe {
            sift_f1tw_rewrite_drain_and_publish_try(
                rel,
                t,
                &old2,
                &fresh,
                built,
                nbuilt,
                kept,
                &mut total_kept,
                eb,
            )
        })?;
        return Ok(total_kept);
    }
}

fn call_rewrite_dv(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> u64 {
    let mut out = 0u64;
    unsafe {
        pg_rs_call(rel, |eb| {
            run_ffi(eb, || {
                out = rewrite_dv_inner(rel, t, keep, keep_dv, arg)?;
                Ok(())
            })
        })
    };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_rewrite_dv(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    keep_dv: Option<TombKeepDvFn>,
    arg: *mut c_void,
) -> u64 {
    call_rewrite_dv(rel, t, keep, keep_dv, arg)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tomb_rewrite(
    rel: *mut c_void,
    t: *mut CSiftTombLog,
    keep: TombKeepFn,
    arg: *mut c_void,
) -> u64 {
    call_rewrite_dv(rel, t, keep, None, arg)
}
