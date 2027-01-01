use crate::SiftBm25;
use crate::consts::SIFT_BLK_PAGES;
use crate::deadkeys::{
    sift_bm25_row_max_bound, sift_rs_deadkeys_apply_bounds, sift_rs_deadkeys_bytes, sift_rs_deadkeys_clear,
    sift_rs_deadkeys_evict_all, sift_rs_deadkeys_evict_one, sift_rs_deadkeys_has_bounds, sift_rs_deadkeys_note,
    sift_rs_deadkeys_note_bound, sift_rs_deadkeys_oldest,
};
pub(super) use crate::dispatch::io::{
    pg_cache_limit_bytes, pg_cache_lock, pg_cache_stress, pg_cache_tick, pg_cache_unlock, pg_rel_locator,
    seg_sr_release,
};
use crate::fielddl_api::sift_seg_field_avgdl_ref;
use crate::liveness::seg_page_mask_live_rs;
use crate::rank_abi::BlockMask;
use crate::seg_abi::{CSiftDocChunk, CSiftSegment};
use crate::segment::{field_block, seg_block_dl_rs, seg_nfields_rs};
use core::ffi::{c_int, c_void};
use core::ptr;
use core::sync::atomic::{AtomicBool, Ordering};

use sift_host::SiftError;
use sift_pg_base::abi::shared_types::{CCacheKind, SyncCacheKind};
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_cache_register(kind: &'static CCacheKind);
}
#[cfg(feature = "host-pg")]
use crate::bm25::sift_cache_register;

pub(crate) struct CacheRegistration {
    registered: AtomicBool,
    kind: SyncCacheKind,
}
pub(crate) struct CacheCallbacks {
    pub oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    pub evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    pub evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    pub bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
}
impl CacheRegistration {
    pub(crate) const fn new(name: &'static core::ffi::CStr, callbacks: CacheCallbacks) -> Self {
        let CacheCallbacks { oldest, evict_one, evict_all, bytes } = callbacks;
        Self {
            registered: AtomicBool::new(false),
            kind: SyncCacheKind(CCacheKind {
                name: name.as_ptr(),
                oldest: Some(oldest),
                evict_one: Some(evict_one),
                evict_all,
                counts: ptr::null_mut(),
                bytes,
                ctx: ptr::null_mut(),
            }),
        }
    }
    pub(crate) unsafe fn register(&'static self) {
        if !self.registered.load(Ordering::Relaxed) {
            unsafe { sift_cache_register(&self.kind.0) };
            self.registered.store(true, Ordering::Relaxed);
        }
    }
}
macro_rules! register_cache {
    ($name:expr, $oldest:expr, $evict_one:expr, $evict_all:expr, $bytes:expr $(,)?) => {{
        use $crate::caches_api::{CacheCallbacks, CacheRegistration};
        static KIND: CacheRegistration = CacheRegistration::new(
            $name,
            CacheCallbacks { oldest: $oldest, evict_one: $evict_one, evict_all: $evict_all, bytes: $bytes },
        );
        KIND.register();
    }};
}
pub(crate) use register_cache;
fn with_deadkeys_locked(f: impl FnOnce(usize, u64, bool)) {
    unsafe {
        let limit = pg_cache_limit_bytes();
        if limit == 0 {
            return;
        }
        pg_cache_lock();
        crate::caches_api::register_cache!(
            c"bm25_dead_docs",
            sift_rs_deadkeys_oldest,
            sift_rs_deadkeys_evict_one,
            Some(sift_rs_deadkeys_evict_all),
            Some(sift_rs_deadkeys_bytes),
        );
        f(limit, pg_cache_tick(), pg_cache_stress());
        pg_cache_unlock();
    }
}
pub(crate) unsafe fn sift_deadkeys_has_bounds(seg: &CSiftSegment) -> bool {
    unsafe { sift_rs_deadkeys_has_bounds(*pg_rel_locator(seg.index()), seg.entry.seg_gen) }
}
pub(crate) unsafe fn sift_deadkeys_note_bound(seg: &CSiftSegment, term_off: u64, sb: u32, b: c_int, bound: u8) {
    unsafe {
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note_bound(
                *pg_rel_locator(seg.index()),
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
pub(crate) unsafe fn deadkeys_live_block(
    seg: &mut CSiftSegment,
    dc: &CSiftDocChunk,
    b: usize,
    tm: &BlockMask,
    tmc: &mut BlockMask,
) -> Result<Option<u32>, SiftError> {
    *tmc = *tm;
    unsafe { sift_deadkeys_clear(seg, dc.sb, b as c_int, tmc) };
    let mut pages = 0;
    for (pg, row) in tmc.iter_mut().enumerate() {
        if row.iter().all(|&word| word == 0) {
            continue;
        }
        if !dc.dirty || unsafe { seg_page_mask_live_rs(seg, dc, b * SIFT_BLK_PAGES + pg, row) }? != 0 {
            pages |= 1u32 << pg;
        }
    }
    Ok((tm != tmc).then_some(pages))
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn deadkeys_tighten_bound(
    seg: &mut CSiftSegment,
    dc_ref: &CSiftDocChunk,
    b: c_int,
    term_off: u64,
    bm: &SiftBm25,
    field: u8,
    cur_bound: u8,
    tm: &BlockMask,
    tmc: &BlockMask,
    live_pages: u32,
    tf: Option<&[u8]>,
    zero: &[u16],
) -> Result<u8, SiftError> {
    unsafe {
        if live_pages == 0 {
            sift_deadkeys_note_bound(seg, term_off, dc_ref.sb, b, 0);
            return Ok(0);
        }
        let mut r = SiftBm25 { k1: bm.k1, b: bm.b, avgdl: seg.header().avgdl_ref, c0: 0.0, c1: 0.0 };
        let nf = if field != 0 { seg_nfields_rs(seg)? } else { 0 };
        let dl = if field != 0 && nf >= c_int::from(field) {
            r.avgdl = sift_seg_field_avgdl_ref(seg, c_int::from(field) - 1);
            field_block(seg, dc_ref, b as usize, live_pages, (c_int::from(field) - 1) as usize)?
        } else {
            seg_block_dl_rs(seg, dc_ref, b as usize, live_pages)?
        };
        if r.avgdl <= 0.0 {
            r.avgdl = 1.0;
        }
        let (mut max_q, mut rank) = (0u8, 0u32);
        for (pg, row) in dl.iter().enumerate() {
            let drow = row.unwrap_or(&zero);
            max_q = sift_bm25_row_max_bound(&r, &tm[pg], &tmc[pg], tf, drow, max_q, cur_bound, &mut rank);
            if max_q >= cur_bound {
                return Ok(cur_bound);
            }
        }
        sift_deadkeys_note_bound(seg, term_off, dc_ref.sb, b, max_q);
        Ok(max_q)
    }
}
pub(crate) unsafe fn sift_deadkeys_note(seg: &CSiftSegment, key: u64) {
    unsafe {
        with_deadkeys_locked(|limit, tick, stress| {
            sift_rs_deadkeys_note(*pg_rel_locator(seg.index()), seg.entry.seg_gen, key, limit, tick, stress);
        });
    }
}
pub(crate) unsafe fn sift_deadkeys_clear(seg: &CSiftSegment, sb: u32, b: c_int, res: &mut BlockMask) -> bool {
    unsafe { sift_rs_deadkeys_clear(*pg_rel_locator(seg.index()), seg.entry.seg_gen, sb, b, res, pg_cache_tick()) }
}
pub(crate) unsafe fn sift_deadkeys_apply_bounds(
    seg: &CSiftSegment,
    term_off: u64,
    sb: u32,
    bounds: &mut [u8; crate::consts::SIFT_BLKS_PER_SB],
) -> bool {
    unsafe {
        sift_rs_deadkeys_apply_bounds(
            *pg_rel_locator(seg.index()),
            seg.entry.seg_gen,
            term_off,
            sb,
            bounds,
            pg_cache_tick(),
        )
    }
}
