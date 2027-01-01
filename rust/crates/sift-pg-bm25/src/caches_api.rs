use crate::SiftBm25;
use crate::consts::SIFT_BLK_PAGES;
use crate::deadkeys::{
    sift_bm25_row_max_bound, sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_bytes, sift_rs_deadkeys_clear,
    sift_rs_deadkeys_evict_all, sift_rs_deadkeys_evict_one, sift_rs_deadkeys_has_bounds, sift_rs_deadkeys_note,
    sift_rs_deadkeys_note_bound, sift_rs_deadkeys_oldest,
};
pub(super) use crate::dispatch::eval::eval_mtab_count;
use crate::dispatch::io::pg_cache_register;
pub(super) use crate::dispatch::io::{
    pg_cache_limit_bytes, pg_cache_lock, pg_cache_stress, pg_cache_tick, pg_cache_unlock, pg_rel_locator,
    seg_sr_release,
};
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::host::res_to_status;
use crate::liveness::seg_page_mask_live_rs;
use crate::seg_abi::{CSiftDocChunk, CSiftSegment};
use crate::segment::{seg_block_dl_rs, seg_block_field_dl_rs, seg_nfields_rs};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
/* =========================================================================
 * 1. bm25/deadkeys.h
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
        sift_rs_deadkeys_has_bounds(pg_rel_locator(&*seg.index), seg.entry.seg_gen)
    }
}
pub(crate) unsafe fn sift_deadkeys_note_bound(seg: *const CSiftSegment, term_off: u64, sb: u32, b: c_int, bound: u8) {
    unsafe {
        let seg = &*seg;
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note_bound(
                pg_rel_locator(&*seg.index),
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
                let mut r = SiftBm25 { k1, b: bm_b, avgdl: (&*(&*seg).hdr).avgdl_ref, c0: 0.0, c1: 0.0 };
                let mut dl: [*const u16; SIFT_BLK_PAGES] = [ptr::null(); SIFT_BLK_PAGES];
                let nf = if field != 0 { seg_nfields_rs(&mut *seg)? } else { 0 };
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
            sift_rs_deadkeys_note(pg_rel_locator(&*seg.index), seg.entry.seg_gen, key, limit, tick, stress);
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
        sift_rs_deadkeys_clear(pg_rel_locator(&*seg.index), seg.entry.seg_gen, sb, b, res, pg_cache_tick())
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
            pg_rel_locator(&*seg.index),
            seg.entry.seg_gen,
            term_off,
            sb,
            disk,
            out,
            pg_cache_tick(),
        )
    }
}
