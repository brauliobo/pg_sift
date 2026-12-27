//! Direct C-ABI entrypoints for merge policy, deadkeys cache, wide-leaf memo,
//! and prefix union cache (replaces `src/bm25/bridge/caches.c`).

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::deadkeys::{
    sift_bm25_row_max_bound, sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_bytes,
    sift_rs_deadkeys_clear, sift_rs_deadkeys_evict_all, sift_rs_deadkeys_evict_one,
    sift_rs_deadkeys_has_bounds, sift_rs_deadkeys_note, sift_rs_deadkeys_note_bound,
    sift_rs_deadkeys_oldest,
};
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{pg_alloc, pg_mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_pfree};
use crate::liveness::{sift_rs_r3_seg_live_docs, sift_rs_r3_seg_page_mask_live};
use crate::merge::{
    SiftMergePolicy, SiftMergeQueue, sift_rs_merge_immutables, sift_rs_merge_irreducible,
    sift_rs_merge_pick_plan, sift_rs_merge_replace,
};
use crate::query_api::check_r3;
use crate::seg_abi::{CSiftDocChunk, CSiftSegment, SIFT_SEG_DIRTY};
use crate::segment::{
    sift_rs_r3_seg_block_dl, sift_rs_r3_seg_block_field_dl, sift_rs_r3_seg_nfields,
    sift_rs_r3_seg_open, sift_seg_close,
};
use crate::{SiftBm25, SiftSegEntry};

const SIFT_MERGE_DEAD_PCT: c_int = 25;
use crate::consts::SIFT_BLK_PAGES;

pub(super) use crate::dispatch::eval::eval_mtab_count;
pub(super) use crate::dispatch::io::pg_cache_limit_bytes;
pub(super) use crate::dispatch::io::pg_cache_lock;
use crate::dispatch::io::pg_cache_register;
pub(super) use crate::dispatch::io::pg_cache_stress;
pub(super) use crate::dispatch::io::pg_cache_tick;
pub(super) use crate::dispatch::io::pg_cache_unlock;
use crate::dispatch::io::pg_call_mostly_dead_try;
use crate::dispatch::io::pg_dir_segs;
use crate::dispatch::io::pg_merge_phase;
pub(super) use crate::dispatch::io::pg_rel_locator;
pub(super) use crate::dispatch::io::seg_sr_release;
#[cfg(all(feature = "testing", feature = "host-pg"))]
use crate::dispatch::stats::update_merge_work;

/* =========================================================================
 * 1. bm25/merge/merge.h
 * ========================================================================= */

unsafe fn merge_mostly_dead(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    dead_pct: c_int,
    out: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: checks dirty flag, opens segment in small temporary context, computes dead ratio.
    unsafe {
        if ((*e).flags & SIFT_SEG_DIRTY) == 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let mut segcx = ptr::null_mut();
        crate::try_status!(pg_mcxt_create(
            pg_mcxt_current(),
            c"sift merge dead check".as_ptr(),
            true,
            &mut segcx,
            eb,
        ));
        let mut seg = ptr::null_mut();
        let st2 = sift_rs_r3_seg_open(index, e, segcx, false, &mut seg, eb);
        let st3 = if st2 == SiftStatus::Ok {
            let mut live: u64 = 0;
            let st_live = sift_rs_r3_seg_live_docs(seg, &mut live, eb);
            sift_seg_close(seg);
            if st_live == SiftStatus::Ok {
                *out = live * 100 <= (*e).ndocs * ((100 - dead_pct) as u64);
            }
            st_live
        } else {
            st2
        };
        pg_mcxt_delete(segcx);
        st3
    }
}

/// Counts irreducible segments in `snap` (`sift_merge_irreducible`).
///
/// # Safety
/// `snap` must be valid.
pub unsafe fn sift_merge_irreducible(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    max_merge_bytes: u64,
) -> c_int {
    let mut nsegs: c_int = 0;
    // SAFETY: extracts segments array from snapshot and delegates to Rust.
    unsafe {
        let segs = pg_dir_segs(snap, &mut nsegs);
        sift_rs_merge_irreducible(segs, nsegs, max_merge_bytes)
    }
}

unsafe fn merge_immutables(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    pol: &SiftMergePolicy,
    q: *mut SiftMergeQueue,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut nsegs: c_int = 0;
    let mut comps: i64 = 0;
    // SAFETY: populates merge queue from snapshot segments.
    unsafe {
        let segs = pg_dir_segs(snap, &mut nsegs);
        pg_merge_phase(0);
        let bytes = (nsegs.max(1) as usize) * size_of::<*const SiftSegEntry>();
        let mut raw = ptr::null_mut();
        crate::try_status!(pg_alloc(
            pg_mcxt_current(),
            bytes,
            false,
            false,
            &mut raw,
            eb
        ));
        (*q).order = raw.cast::<*const SiftSegEntry>();
        sift_rs_merge_immutables(segs, nsegs, pol.max_merge_bytes, q, &mut comps);
        #[cfg(all(feature = "testing", feature = "host-pg"))]
        update_merge_work(|m| {
            m.visits += i64::from(nsegs);
            m.additions += i64::from((*q).n);
            m.orderings += 1;
            m.comparisons += comps;
        });
    }
    SiftStatus::Ok
}

/// Replaces `n` merged segments in `q` with `out` (`sift_merge_replace`).
///
/// # Safety
/// `q` and `snap` must be valid.
pub unsafe fn sift_merge_replace(
    q: *mut SiftMergeQueue,
    snap: *mut c_void,
    n: c_int,
    out: *const SiftSegEntry,
) {
    let mut nsegs: c_int = 0;
    let mut comps: i64 = 0;
    // SAFETY: delegates to Rust merge queue replacement.
    unsafe {
        let segs = pg_dir_segs(snap.cast(), &mut nsegs).cast_mut();
        pg_merge_phase(1);
        sift_rs_merge_replace(q, segs, n, out, &mut comps);
        #[cfg(all(feature = "testing", feature = "host-pg"))]
        update_merge_work(|m| {
            m.removals += i64::from(n);
            m.comparisons += comps;
            m.additions += i64::from(!out.is_null());
        });
    }
}

unsafe fn merge_pick_dead_inner(
    index: *mut HostRel,
    pol: &SiftMergePolicy,
    q: &mut SiftMergeQueue,
    sel: &mut SiftSegEntry,
    picked_out: &mut c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: iterates merge queue checking dead threshold.
    unsafe {
        for i in 0..q.n {
            let e = *q.order.add(i as usize);
            let mut is_dead = false;
            let st = if let Some(cb) = pol.mostly_dead {
                pg_call_mostly_dead_try(cb, index, e, &mut is_dead, eb)
            } else {
                let pct = if pol.dead_pct != 0 {
                    pol.dead_pct
                } else {
                    SIFT_MERGE_DEAD_PCT
                };
                merge_mostly_dead(index, e, pct, &mut is_dead, eb)
            };
            sift_pg_base::try_status!(st);
            if is_dead {
                q.first = i;
                *sel = *e;
                *picked_out = 1;
                return SiftStatus::Ok;
            }
        }
        *picked_out = 0;
        SiftStatus::Ok
    }
}

/// Picks a single mostly-dead segment to rewrite (`sift_merge_pick_dead`).
///
/// # Safety
/// `index`, `pol`, `snap`, and `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_pick_dead(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut q = MaybeUninit::<SiftMergeQueue>::zeroed();
    let mut picked: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: builds temporary queue, picks dead segment, frees queue order.
    let st = unsafe {
        let qp = q.as_mut_ptr();
        let st1 = merge_immutables(snap, &*(pol), qp, &mut eb);
        if st1 != SiftStatus::Ok {
            st1
        } else {
            let st2 = merge_pick_dead_inner(
                index,
                &*(pol),
                &mut *(qp),
                &mut *(sel),
                &mut picked,
                &mut eb,
            );
            pg_pfree((*qp).order);
            st2
        }
    };
    check_r3(st, &eb);
    picked
}

/// Picks segments to merge according to `pol` (`sift_merge_pick`).
///
/// # Safety
/// `index`, `pol`, `snap`, and `sel` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_merge_pick(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut local = MaybeUninit::<SiftMergeQueue>::zeroed();
    let mut picked: c_int = 0;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: delegates to Rust merge picker and dead-segment fallback.
    let st = unsafe {
        pg_merge_phase(2);
        let q = if !(*pol).queue.is_null() {
            (*pol).queue
        } else {
            local.as_mut_ptr()
        };
        let mut st = SiftStatus::Ok;
        if (*q).order.is_null() {
            st = merge_immutables(snap, &*(pol), q, &mut eb);
        }
        if st == SiftStatus::Ok {
            picked = sift_rs_merge_pick_plan(pol, q, force, sel);
            if picked < 0 {
                st = merge_pick_dead_inner(
                    index,
                    &*(pol),
                    &mut *(q),
                    &mut *(sel),
                    &mut picked,
                    &mut eb,
                );
            }
        }
        if (*pol).queue.is_null() && !(*q).order.is_null() {
            pg_pfree((*q).order);
        }
        st
    };
    check_r3(st, &eb);
    picked
}

/* =========================================================================
 * 2. bm25/deadkeys.h
 * ========================================================================= */

static DEADKEYS_REG: AtomicBool = AtomicBool::new(false);

pub(super) unsafe fn ensure_cache_reg(
    flag: &AtomicBool,
    slot: c_int,
    name: &'static core::ffi::CStr,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
) {
    if !flag.load(Ordering::Relaxed) {
        // SAFETY: caller holds `pg_cache_lock()`.
        unsafe { pg_cache_register(slot, name.as_ptr(), oldest, evict_one, evict_all, bytes) };
        flag.store(true, Ordering::Relaxed);
    }
}

fn with_deadkeys_locked(f: impl FnOnce(usize, u64, bool)) {
    // SAFETY: acquires cache lock, ensures registration, invokes `f`, releases lock.
    unsafe {
        let limit = pg_cache_limit_bytes();
        if limit == 0 {
            return;
        }
        pg_cache_lock();
        ensure_cache_reg(
            &DEADKEYS_REG,
            0,
            c"bm25_dead_docs",
            sift_rs_deadkeys_oldest,
            sift_rs_deadkeys_evict_one,
            sift_rs_deadkeys_evict_all,
            sift_rs_deadkeys_bytes,
        );
        f(limit, pg_cache_tick(), pg_cache_stress());
        pg_cache_unlock();
    }
}

/// Records a dead key for `seg` (`sift_deadkeys_note`).
///
/// # Safety
/// `seg` must be valid.
pub(crate) unsafe fn sift_deadkeys_note(seg: *const CSiftSegment, key: u64) {
    // SAFETY: delegates to locked cache helper.
    unsafe {
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note(
                pg_rel_locator((*seg).index),
                (*seg).entry.seg_gen,
                key,
                limit,
                tick,
                stress,
            );
        });
    }
}

/// Clears cached dead keys from block mask `res` (`sift_deadkeys_clear`).
///
/// # Safety
/// `seg` and `res` must be valid.
pub(crate) unsafe extern "C" fn sift_deadkeys_clear(
    seg: *const CSiftSegment,
    sb: u32,
    b: c_int,
    res: *mut [u64; SIFT_OFFMASK_WORDS],
) -> bool {
    // SAFETY: `seg` and `res` are valid.
    unsafe {
        sift_rs_deadkeys_clear(
            pg_rel_locator((*seg).index),
            (*seg).entry.seg_gen,
            sb,
            b,
            res,
            pg_cache_tick(),
        )
    }
}

/// Returns whether `seg` has cached dead-key bound overrides (`sift_deadkeys_has_bounds`).
///
/// # Safety
/// `seg` must be valid.
pub(crate) unsafe extern "C" fn sift_deadkeys_has_bounds(seg: *const CSiftSegment) -> bool {
    // SAFETY: `seg` is valid.
    unsafe { sift_rs_deadkeys_has_bounds(pg_rel_locator((*seg).index), (*seg).entry.seg_gen) }
}

/// Applies cached bound overrides over `disk` into `out` (`sift_deadkeys_apply_bounds`).
///
/// # Safety
/// `seg`, `disk`, and `out` must be valid.
pub(crate) unsafe extern "C" fn sift_deadkeys_apply_bounds(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    // SAFETY: `seg`, `disk`, and `out` are valid.
    unsafe {
        sift_rs_deadkeys_apply_bounds(
            pg_rel_locator((*seg).index),
            (*seg).entry.seg_gen,
            term_off,
            sb,
            disk,
            out,
            pg_cache_tick(),
        )
    }
}

/// Records a tightened block bound in the deadkeys cache (`sift_deadkeys_note_bound`).
///
/// # Safety
/// `seg` must be valid.
pub(crate) unsafe fn sift_deadkeys_note_bound(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    b: c_int,
    bound: u8,
) {
    // SAFETY: delegates to locked cache helper.
    unsafe {
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note_bound(
                pg_rel_locator((*seg).index),
                (*seg).entry.seg_gen,
                term_off,
                sb,
                b,
                bound,
                limit,
                tick,
                stress,
            );
        });
    }
}

pub(crate) unsafe fn deadkeys_live_block_status(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    b: c_int,
    tm: *const [u64; SIFT_OFFMASK_WORDS],
    tmc: *mut [u64; SIFT_OFFMASK_WORDS],
    live_pages: &mut u32,
    changed_out: &mut bool,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: copies `tm` to `tmc`, clears dead keys, and intersects with segment liveness.
    unsafe {
        ptr::copy_nonoverlapping(tm, tmc, SIFT_BLK_PAGES);
        sift_deadkeys_clear(seg, (*dc).sb, b, tmc);
        let mut pages: u32 = 0;
        for pg in 0..SIFT_BLK_PAGES {
            let row = &mut *tmc.add(pg);
            let mut has = 0u64;
            for &w in row.iter() {
                has |= w;
            }
            if has != 0 && (*dc).dirty {
                let mut live_cnt: c_int = 0;
                crate::try_status!(sift_rs_r3_seg_page_mask_live(
                    seg,
                    dc,
                    b * (SIFT_BLK_PAGES as c_int) + (pg as c_int),
                    row.as_mut_ptr(),
                    &mut live_cnt,
                    eb,
                ));
                has = live_cnt as u64;
            }
            if has != 0 {
                pages |= 1u32 << pg;
            }
        }
        *live_pages = pages;
        let a =
            core::slice::from_raw_parts(tm.cast::<u8>(), SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 8);
        let c =
            core::slice::from_raw_parts(tmc.cast::<u8>(), SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 8);
        *changed_out = a != c;
        SiftStatus::Ok
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn deadkeys_tighten_bound_status(
    seg: *mut CSiftSegment,
    dc: *const CSiftDocChunk,
    b: c_int,
    term_off: u64,
    k1: f32,
    bm_b: f32,
    field: u8,
    cur_bound: u8,
    tm: *const [u64; SIFT_OFFMASK_WORDS],
    tmc: *const [u64; SIFT_OFFMASK_WORDS],
    live_pages: u32,
    tf: *const u8,
    zero: *const u16,
    out_bound: *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: recomputes max bound across live postings in block `b`.
    unsafe {
        if live_pages == 0 {
            sift_deadkeys_note_bound(seg, term_off, (*dc).sb, b, 0);
            *out_bound = 0;
            return SiftStatus::Ok;
        }
        let mut r = SiftBm25 {
            k1,
            b: bm_b,
            avgdl: (*(*seg).hdr).avgdl_ref,
            c0: 0.0,
            c1: 0.0,
        };
        let mut dl: [*const u16; SIFT_BLK_PAGES] = [ptr::null(); SIFT_BLK_PAGES];
        let mut nf: c_int = 0;
        if field != 0 {
            crate::try_status!(sift_rs_r3_seg_nfields(seg, &mut nf, eb));
        }
        if field != 0 && nf >= c_int::from(field) {
            r.avgdl = sift_seg_field_avgdl_ref(seg, c_int::from(field) - 1);
            crate::try_status!(sift_rs_r3_seg_block_field_dl(
                seg,
                dc,
                b,
                live_pages,
                c_int::from(field) - 1,
                dl.as_mut_ptr(),
                eb,
            ));
        } else {
            crate::try_status!(sift_rs_r3_seg_block_dl(
                seg,
                dc,
                b,
                live_pages,
                dl.as_mut_ptr(),
                eb
            ));
        }
        if r.avgdl <= 0.0 {
            r.avgdl = 1.0;
        }
        let mut max_q: u8 = 0;
        let mut rank: u32 = 0;
        for (pg, &dl_pg) in dl.iter().enumerate() {
            let drow = if !dl_pg.is_null() { dl_pg } else { zero };
            max_q = sift_bm25_row_max_bound(
                &r,
                (*tm.add(pg)).as_ptr(),
                (*tmc.add(pg)).as_ptr(),
                tf,
                drow,
                max_q,
                cur_bound,
                &mut rank,
            );
            if max_q >= cur_bound {
                *out_bound = cur_bound;
                return SiftStatus::Ok;
            }
        }
        if max_q < cur_bound {
            sift_deadkeys_note_bound(seg, term_off, (*dc).sb, b, max_q);
        }
        *out_bound = max_q;
        SiftStatus::Ok
    }
}
