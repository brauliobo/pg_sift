use crate::deadkeys::{
    sift_bm25_row_max_bound, sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_bytes,
    sift_rs_deadkeys_clear, sift_rs_deadkeys_evict_all, sift_rs_deadkeys_evict_one,
    sift_rs_deadkeys_has_bounds, sift_rs_deadkeys_note, sift_rs_deadkeys_note_bound,
    sift_rs_deadkeys_oldest,
};
pub(super) use crate::dispatch::eval::eval_mtab_count;
pub(super) use crate::dispatch::io::{
    pg_cache_limit_bytes, pg_cache_lock, pg_cache_stress, pg_cache_tick, pg_cache_unlock,
    pg_rel_locator, seg_sr_release,
};
use crate::dispatch::io::{
    pg_cache_register, pg_call_mostly_dead_try, pg_dir_segs, pg_merge_phase,
};
#[cfg(all(feature = "testing", feature = "host-pg"))]
use crate::dispatch::stats::update_merge_work;
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::{
    alloc_typed, mcxt_create, pg_mcxt_current, pg_mcxt_delete, pg_pfree, res_to_status,
    unwrap_or_raise,
};
use crate::liveness::{seg_page_mask_live_rs, sift_rs_r3_seg_live_docs};
use crate::merge::{
    SiftMergePolicy, SiftMergeQueue, sift_rs_merge_immutables, sift_rs_merge_irreducible,
    sift_rs_merge_pick_plan, sift_rs_merge_replace,
};
use crate::seg_abi::{CSiftDocChunk, CSiftSegment, SIFT_SEG_DIRTY};
use crate::segment::{
    seg_block_dl_rs, seg_block_field_dl_rs, seg_nfields_rs, sift_rs_r3_seg_open, sift_seg_close,
};
use crate::{SiftBm25, SiftSegEntry};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::host_result;
const SIFT_MERGE_DEAD_PCT: c_int = 25;
use crate::consts::SIFT_BLK_PAGES;
/* =========================================================================
 * 1. bm25/merge/merge.h
 * ========================================================================= */
unsafe fn merge_mostly_dead(
    index: *mut HostRel,
    e: *const SiftSegEntry,
    dead_pct: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        let e_ref = &*e;
        if (e_ref.flags & SIFT_SEG_DIRTY) == 0 {
            return Ok(false);
        }
        let segcx = mcxt_create(pg_mcxt_current(), c"sift merge dead check", true)?;
        let res = (|| -> Result<bool, SiftError> {
            let mut seg = ptr::null_mut();
            host_result!(sift_rs_r3_seg_open(index, e, segcx, false, &mut seg))?;
            let mut live = 0u64;
            let live_res = host_result!(sift_rs_r3_seg_live_docs(seg, &mut live));
            sift_seg_close(seg);
            live_res?;
            Ok(live * 100 <= e_ref.ndocs * ((100 - dead_pct) as u64))
        })();
        pg_mcxt_delete(segcx);
        res
    }
}
pub unsafe fn sift_merge_irreducible(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    max_merge_bytes: u64,
) -> c_int {
    let mut nsegs: c_int = 0;
    unsafe {
        let segs = pg_dir_segs(snap, &mut nsegs);
        sift_rs_merge_irreducible(opt_slice(segs, nsegs.max(0) as usize), max_merge_bytes)
    }
}
unsafe fn merge_immutables(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    pol: &SiftMergePolicy,
    q: &mut SiftMergeQueue,
) -> Result<(), SiftError> {
    let mut nsegs: c_int = 0;
    let mut comps = 0i64;
    unsafe {
        let segs = pg_dir_segs(snap, &mut nsegs);
        pg_merge_phase(0);
        q.order = alloc_typed::<*const SiftSegEntry>(
            pg_mcxt_current(),
            nsegs.max(1) as usize,
            false,
            false,
        )?;
        sift_rs_merge_immutables(
            opt_slice(segs, nsegs.max(0) as usize),
            nsegs,
            pol.max_merge_bytes,
            q,
            &mut comps,
        );
        #[cfg(all(feature = "testing", feature = "host-pg"))]
        update_merge_work(|m| {
            m.visits += i64::from(nsegs);
            m.additions += i64::from(q.n);
            m.orderings += 1;
            m.comparisons += comps;
        });
    }
    Ok(())
}
pub unsafe fn sift_merge_replace(
    q: *mut SiftMergeQueue,
    snap: *mut sift_abi::HostSnap,
    n: c_int,
    out: *const SiftSegEntry,
) {
    let mut nsegs: c_int = 0;
    let mut comps: i64 = 0;
    unsafe {
        let segs = pg_dir_segs(snap.cast(), &mut nsegs).cast_mut();
        pg_merge_phase(1);
        sift_rs_merge_replace(&mut *q, segs, n, out, &mut comps);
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
) -> Result<c_int, SiftError> {
    unsafe {
        let order = opt_slice(q.order, q.n.max(0) as usize);
        for (i, &e) in order.iter().enumerate() {
            let is_dead = if let Some(cb) = pol.mostly_dead {
                pg_call_mostly_dead_try(cb, index, e)?
            } else {
                let pct = if pol.dead_pct != 0 {
                    pol.dead_pct
                } else {
                    SIFT_MERGE_DEAD_PCT
                };
                merge_mostly_dead(index, e, pct)?
            };
            if is_dead {
                q.first = i as c_int;
                *sel = *e;
                return Ok(1);
            }
        }
        Ok(0)
    }
}
pub unsafe extern "C" fn sift_merge_pick_dead(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut q = SiftMergeQueue::default();
    let res = unsafe {
        let pol_ref = &*pol;
        merge_immutables(snap, pol_ref, &mut q).and_then(|()| {
            let r = merge_pick_dead_inner(index, pol_ref, &mut q, &mut *sel);
            pg_pfree(q.order);
            r
        })
    };
    unwrap_or_raise(res)
}
pub unsafe extern "C" fn sift_merge_pick(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut local = SiftMergeQueue::default();
    let res = unsafe {
        let pol_ref = &*pol;
        pg_merge_phase(2);
        let q = if !pol_ref.queue.is_null() {
            &mut *pol_ref.queue
        } else {
            &mut local
        };
        let r = (|| -> Result<c_int, SiftError> {
            if q.order.is_null() {
                merge_immutables(snap, pol_ref, q)?;
            }
            let picked = sift_rs_merge_pick_plan(pol, q, force, sel);
            if picked < 0 {
                merge_pick_dead_inner(index, pol_ref, q, &mut *sel)
            } else {
                Ok(picked)
            }
        })();
        if pol_ref.queue.is_null() && !q.order.is_null() {
            pg_pfree(q.order);
        }
        r
    };
    unwrap_or_raise(res)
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
        unsafe { pg_cache_register(slot, name.as_ptr(), oldest, evict_one, evict_all, bytes) };
        flag.store(true, Ordering::Relaxed);
    }
}
fn with_deadkeys_locked(f: impl FnOnce(usize, u64, bool)) {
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
pub(crate) unsafe fn sift_deadkeys_has_bounds(seg: *const CSiftSegment) -> bool {
    unsafe {
        let seg = &*seg;
        sift_rs_deadkeys_has_bounds(pg_rel_locator(seg.index), seg.entry.seg_gen)
    }
}
pub(crate) unsafe fn sift_deadkeys_note_bound(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    b: c_int,
    bound: u8,
) {
    unsafe {
        let seg = &*seg;
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note_bound(
                pg_rel_locator(seg.index),
                seg.entry.seg_gen,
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
#[allow(clippy::too_many_arguments)]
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
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let dc_ref = &*dc;
                sift_pg_base::guard::copy_opt(tm, tmc, SIFT_BLK_PAGES);
                sift_deadkeys_clear(seg, dc_ref.sb, b, tmc);
                let mut pages = 0u32;
                for (pg, row) in opt_slice_mut(tmc, SIFT_BLK_PAGES).iter_mut().enumerate() {
                    let mut has = 0u64;
                    for &w in row.iter() {
                        has |= w;
                    }
                    if has != 0 && dc_ref.dirty {
                        has = seg_page_mask_live_rs(
                            &mut *seg,
                            dc_ref,
                            (b as usize) * SIFT_BLK_PAGES + pg,
                            row.as_mut_ptr(),
                        )? as u64;
                    }
                    if has != 0 {
                        pages |= 1u32 << pg;
                    }
                }
                *live_pages = pages;
                let a = opt_slice(tm.cast::<u8>(), SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 8);
                let c = opt_slice(tmc.cast::<u8>(), SIFT_BLK_PAGES * SIFT_OFFMASK_WORDS * 8);
                *changed_out = a != c;
                Ok(())
            })(),
            eb,
        )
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
    tmc: *mut [u64; SIFT_OFFMASK_WORDS],
    live_pages: u32,
    tf: *const u8,
    zero: *const u16,
    out_bound: *mut u8,
    eb: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        res_to_status(
            (|| -> Result<(), SiftError> {
                let dc_ref = &*dc;
                if live_pages == 0 {
                    sift_deadkeys_note_bound(seg, term_off, dc_ref.sb, b, 0);
                    *out_bound = 0;
                    return Ok(());
                }
                let mut r = SiftBm25 {
                    k1,
                    b: bm_b,
                    avgdl: (&*(&*seg).hdr).avgdl_ref,
                    c0: 0.0,
                    c1: 0.0,
                };
                let mut dl: [*const u16; SIFT_BLK_PAGES] = [ptr::null(); SIFT_BLK_PAGES];
                let nf = if field != 0 {
                    seg_nfields_rs(&mut *seg)?
                } else {
                    0
                };
                if field != 0 && nf >= c_int::from(field) {
                    r.avgdl = sift_seg_field_avgdl_ref(seg, c_int::from(field) - 1);
                    seg_block_field_dl_rs(
                        &mut *seg,
                        dc_ref,
                        b as usize,
                        live_pages,
                        (c_int::from(field) - 1) as usize,
                        dl.as_mut_ptr(),
                    )?;
                } else {
                    seg_block_dl_rs(&mut *seg, dc_ref, b as usize, live_pages, dl.as_mut_ptr())?;
                }
                if r.avgdl <= 0.0 {
                    r.avgdl = 1.0;
                }
                let tm_sl = opt_slice(tm, SIFT_BLK_PAGES);
                let tmc_sl = opt_slice(tmc, SIFT_BLK_PAGES);
                let (mut max_q, mut rank) = (0u8, 0u32);
                for (pg, &dl_pg) in dl.iter().enumerate() {
                    let drow = if !dl_pg.is_null() { dl_pg } else { zero };
                    max_q = sift_bm25_row_max_bound(
                        &r,
                        tm_sl[pg].as_ptr(),
                        tmc_sl[pg].as_ptr(),
                        tf,
                        drow,
                        max_q,
                        cur_bound,
                        &mut rank,
                    );
                    if max_q >= cur_bound {
                        *out_bound = cur_bound;
                        return Ok(());
                    }
                }
                if max_q < cur_bound {
                    sift_deadkeys_note_bound(seg, term_off, dc_ref.sb, b, max_q);
                }
                *out_bound = max_q;
                Ok(())
            })(),
            eb,
        )
    }
}
pub(crate) unsafe fn sift_deadkeys_note(seg: *const CSiftSegment, key: u64) {
    unsafe {
        let seg = &*seg;
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note(
                pg_rel_locator(seg.index),
                seg.entry.seg_gen,
                key,
                limit,
                tick,
                stress,
            );
        });
    }
}
pub(crate) unsafe fn sift_deadkeys_clear(
    seg: *const CSiftSegment,
    sb: u32,
    b: c_int,
    res: *mut [u64; SIFT_OFFMASK_WORDS],
) -> bool {
    unsafe {
        let seg = &*seg;
        sift_rs_deadkeys_clear(
            pg_rel_locator(seg.index),
            seg.entry.seg_gen,
            sb,
            b,
            res,
            pg_cache_tick(),
        )
    }
}
pub(crate) unsafe fn sift_deadkeys_apply_bounds(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
    unsafe {
        let seg = &*seg;
        sift_rs_deadkeys_apply_bounds(
            pg_rel_locator(seg.index),
            seg.entry.seg_gen,
            term_off,
            sb,
            disk,
            out,
            pg_cache_tick(),
        )
    }
}
