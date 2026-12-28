use crate::deadkeys::{
    SiftBm25RowMaxBoundArgs, SiftRsDeadkeysNoteBoundArgs, sift_bm25_row_max_bound,
    sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_bytes, sift_rs_deadkeys_clear,
    sift_rs_deadkeys_evict_all, sift_rs_deadkeys_evict_one, sift_rs_deadkeys_has_bounds,
    sift_rs_deadkeys_note, sift_rs_deadkeys_note_bound, sift_rs_deadkeys_oldest,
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
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
const SIFT_MERGE_DEAD_PCT: c_int = 25;
use crate::consts::SIFT_BLK_PAGES;
pub(super) use crate::dispatch::eval::eval_mtab_count;
use crate::dispatch::io::pg_cache_register;
pub(super) use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_lock};
pub(super) use crate::dispatch::io::{
    pg_cache_stress, pg_cache_tick, pg_cache_unlock, pg_rel_locator, seg_sr_release,
};
use crate::dispatch::io::{pg_call_mostly_dead_try, pg_dir_segs, pg_merge_phase};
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
    eb: &mut SiftErrBuf,
) -> SiftStatus {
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
            let mut live = 0u64;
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
    q: *mut SiftMergeQueue,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
    let mut nsegs: c_int = 0;
    let mut comps = 0i64;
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
        sift_rs_merge_immutables(
            opt_slice(segs, nsegs.max(0) as usize),
            nsegs,
            pol.max_merge_bytes,
            &mut *q,
            &mut comps,
        );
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
    picked_out: &mut c_int,
    eb: &mut SiftErrBuf,
) -> SiftStatus {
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
pub unsafe extern "C" fn sift_merge_pick_dead(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut q = SiftMergeQueue::default();
    let mut picked: c_int = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        let qp = &raw mut q;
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
pub unsafe extern "C" fn sift_merge_pick(
    index: *mut HostRel,
    pol: *const SiftMergePolicy,
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    force: bool,
    sel: *mut SiftSegEntry,
) -> c_int {
    let mut local = SiftMergeQueue::default();
    let mut picked: c_int = 0;
    let mut eb = SiftErrBuf::default();
    let st = unsafe {
        pg_merge_phase(2);
        let q = if !(*pol).queue.is_null() {
            (*pol).queue
        } else {
            (&raw mut local)
        };
        let mut st = SiftStatus::Ok;
        if (*q).order.is_null() {
            st = merge_immutables(snap, &*(pol), q, &mut eb);
        }
        if st == SiftStatus::Ok {
            picked = sift_rs_merge_pick_plan(pol, &mut *q, force, sel);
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
pub(crate) unsafe fn sift_deadkeys_note(seg: *const CSiftSegment, key: u64) {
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
pub(crate) unsafe fn sift_deadkeys_clear(
    seg: *const CSiftSegment,
    sb: u32,
    b: c_int,
    res: *mut [u64; SIFT_OFFMASK_WORDS],
) -> bool {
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
pub(crate) unsafe fn sift_deadkeys_has_bounds(seg: *const CSiftSegment) -> bool {
    unsafe { sift_rs_deadkeys_has_bounds(pg_rel_locator((*seg).index), (*seg).entry.seg_gen) }
}
pub(crate) unsafe fn sift_deadkeys_apply_bounds(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    disk: *const u8,
    out: *mut u8,
) -> bool {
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
pub(crate) unsafe fn sift_deadkeys_note_bound(
    seg: *const CSiftSegment,
    term_off: u64,
    sb: u32,
    b: c_int,
    bound: u8,
) {
    unsafe {
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note_bound(SiftRsDeadkeysNoteBoundArgs {
                rel: pg_rel_locator((*seg).index),
                seg_gen: (*seg).entry.seg_gen,
                term_off,
                sb,
                b,
                bound,
                limit_bytes: limit,
                tick,
                stress,
            });
        });
    }
}
pub(crate) struct DeadkeysLiveBlockStatusArgs<'a0, 'a1> {
    pub(crate) seg: *mut CSiftSegment,
    pub(crate) dc: *const CSiftDocChunk,
    pub(crate) b: c_int,
    pub(crate) tm: *const [u64; SIFT_OFFMASK_WORDS],
    pub(crate) tmc: *mut [u64; SIFT_OFFMASK_WORDS],
    pub(crate) live_pages: &'a0 mut u32,
    pub(crate) changed_out: &'a1 mut bool,
    pub(crate) eb: *mut SiftErrBuf,
}
pub(crate) unsafe fn deadkeys_live_block_status(
    DeadkeysLiveBlockStatusArgs {
        seg,
        dc,
        b,
        tm,
        tmc,
        live_pages,
        changed_out,
        eb,
    }: DeadkeysLiveBlockStatusArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        ptr::copy_nonoverlapping(tm, tmc, SIFT_BLK_PAGES);
        sift_deadkeys_clear(seg, (*dc).sb, b, tmc);
        let mut pages = 0u32;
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
                    &*dc,
                    b * (SIFT_BLK_PAGES as i32) + (pg as i32),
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
pub(crate) struct DeadkeysTightenBoundStatusArgs {
    pub(crate) seg: *mut CSiftSegment,
    pub(crate) dc: *const CSiftDocChunk,
    pub(crate) b: c_int,
    pub(crate) term_off: u64,
    pub(crate) k1: f32,
    pub(crate) bm_b: f32,
    pub(crate) field: u8,
    pub(crate) cur_bound: u8,
    pub(crate) tm: *const [u64; SIFT_OFFMASK_WORDS],
    pub(crate) tmc: *const [u64; SIFT_OFFMASK_WORDS],
    pub(crate) live_pages: u32,
    pub(crate) tf: *const u8,
    pub(crate) zero: *const u16,
    pub(crate) out_bound: *mut u8,
    pub(crate) eb: *mut SiftErrBuf,
}
pub(crate) unsafe fn deadkeys_tighten_bound_status(
    DeadkeysTightenBoundStatusArgs {
        seg,
        dc,
        b,
        term_off,
        k1,
        bm_b,
        field,
        cur_bound,
        tm,
        tmc,
        live_pages,
        tf,
        zero,
        out_bound,
        eb,
    }: DeadkeysTightenBoundStatusArgs,
) -> SiftStatus {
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
                &*dc,
                b,
                live_pages,
                c_int::from(field) - 1,
                dl.as_mut_ptr(),
                eb,
            ));
        } else {
            crate::try_status!(sift_rs_r3_seg_block_dl(
                seg,
                &*dc,
                b,
                live_pages,
                dl.as_mut_ptr(),
                eb
            ));
        }
        if r.avgdl <= 0.0 {
            r.avgdl = 1.0;
        }
        let (mut max_q, mut rank) = (0u8, 0u32);
        for (pg, &dl_pg) in dl.iter().enumerate() {
            let drow = if !dl_pg.is_null() { dl_pg } else { zero };
            max_q = sift_bm25_row_max_bound(SiftBm25RowMaxBoundArgs {
                bm: &r,
                all_row: (*tm.add(pg)).as_ptr(),
                live_row: (*tmc.add(pg)).as_ptr(),
                tf,
                drow,
                max_q,
                cur_bound,
                rankp: &mut rank,
            });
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
