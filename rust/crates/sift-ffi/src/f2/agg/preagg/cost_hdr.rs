//! C-ABI FFI cutover for `src/col/f2/agg/preagg_cost_hdr.c` (`col/f2/agg/preagg_cost_hdr.h`):
//! Bounded O(1) sweep-resistant 2-queue (cold LIFO / hot LRU) cache for derived
//! preagg ledger headers, cube stats, and family metadata.

pub(crate) use crate::f2e_f2agg_ffi::leaf_f2e::{
    sift_f2e_pg_cost_hdr_load_miss, sift_f2e_pg_cost_hdr_meta_key,
    sift_f2e_pg_cost_hdr_sample_family_meta, sift_f2e_pg_cost_hdr_sizes,
};
use core::ffi::{c_int, c_void};
use std::sync::Mutex;

use crate::f2e_f2agg_ffi::preagg_source_preds::SIFT_PREAGG_MAX_CUBES;

const DERIVED_HDR_CACHE_SIZE: usize = 64;

const HDR_Q_NONE: u8 = 0;
const HDR_Q_COLD: u8 = 1;
const HDR_Q_HOT: u8 = 2;

use crate::f2::agg::consts::SIFT_PSYN_HAS_FAMILY_META;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_PSYN_IS_GLOBAL;

pub use sift_abi::ffi::CRelFileLocator;

/// C-ABI mirror of `PreaggCubeStatsCache` (`src/col/f2/agg/preagg_cost_hdr.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CPreaggCubeStatsCache {
    pub ncubes: c_int,
    pub cube_bytes: [u64; SIFT_PREAGG_MAX_CUBES],
    pub cube_cells: [f64; SIFT_PREAGG_MAX_CUBES],
    pub soa_blocks: [u32; SIFT_PREAGG_MAX_CUBES],
    pub lead_keys: [u32; SIFT_PREAGG_MAX_CUBES],
    pub total_cube_bytes: u64,
    pub sample_part_bytes: u64,
    pub valid: bool,
}

impl Default for CPreaggCubeStatsCache {
    fn default() -> Self {
        Self {
            ncubes: 0,
            cube_bytes: [0; SIFT_PREAGG_MAX_CUBES],
            cube_cells: [0.0; SIFT_PREAGG_MAX_CUBES],
            soa_blocks: [0; SIFT_PREAGG_MAX_CUBES],
            lead_keys: [0; SIFT_PREAGG_MAX_CUBES],
            total_cube_bytes: 0,
            sample_part_bytes: 0,
            valid: false,
        }
    }
}

#[derive(Clone, Default)]
struct CacheEntry {
    locator: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
    header: Vec<u8>,
    cube_stats: CPreaggCubeStatsCache,
    family_meta_loaded: bool,
    family_meta_global: bool,
    has_family_meta: bool,
    family_meta: Vec<u8>,
    prev: i8,
    next: i8,
    queue: u8,
    valid: bool,
}

#[derive(Copy, Clone)]
struct Queue {
    head: i8,
    tail: i8,
}

struct HdrCache {
    entries: Vec<CacheEntry>,
    cold: Queue,
    hot: Queue,
    nused: usize,
}

impl HdrCache {
    fn new() -> Self {
        Self {
            entries: vec![CacheEntry::default(); DERIVED_HDR_CACHE_SIZE],
            cold: Queue { head: -1, tail: -1 },
            hot: Queue { head: -1, tail: -1 },
            nused: 0,
        }
    }

    fn unlink(&mut self, slot: i8) {
        let su = slot as usize;
        let prev = self.entries[su].prev;
        let next = self.entries[su].next;
        let is_cold = self.entries[su].queue == HDR_Q_COLD;
        let q = if is_cold {
            &mut self.cold
        } else {
            &mut self.hot
        };
        if prev >= 0 {
            self.entries[prev as usize].next = next;
        } else {
            q.head = next;
        }
        if next >= 0 {
            self.entries[next as usize].prev = prev;
        } else {
            q.tail = prev;
        }
        self.entries[su].prev = -1;
        self.entries[su].next = -1;
        self.entries[su].queue = HDR_Q_NONE;
    }

    fn push_front(&mut self, qid: u8, slot: i8) {
        let su = slot as usize;
        let q = if qid == HDR_Q_COLD {
            &mut self.cold
        } else {
            &mut self.hot
        };
        self.entries[su].prev = -1;
        self.entries[su].next = q.head;
        if q.head >= 0 {
            self.entries[q.head as usize].prev = slot;
        } else {
            q.tail = slot;
        }
        q.head = slot;
        self.entries[su].queue = qid;
    }
}

static HDR_CACHE: Mutex<Option<HdrCache>> = Mutex::new(None);

use crate::ffi_guard;
use sift_abi::{SiftErrBuf, SiftStatus};

/// Looks up or loads the cached derived link header & sampled cube stats
/// (`sift_agg_preagg_cached_header`), propagating host read/corruption errors.
///
/// # Safety
/// `index`, `meta`, `out`, `stats_out`, and `hit_out` must be valid pointers; `syn` may be null.
pub(crate) unsafe fn sift_rs_agg_preagg_cached_header(
    index: *mut c_void,
    meta: *const c_void,
    syn: *const c_void,
    out: *mut c_void,
    stats_out: *mut CPreaggCubeStatsCache,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: non-throwing accessors.
        let key = unsafe { read_cost_hdr_key(index, meta) };
        let CostHdrKey {
            hdr_bytes,
            fm_bytes,
            loc,
            link_blk,
            nlinks,
            link_gen,
        } = key;

        if let Some((hdr, stats)) = find_matching_entry(&key, true, |e| {
            (e.header.len() == hdr_bytes).then(|| (e.header.clone(), e.cube_stats))
        }) {
            // SAFETY: `out` has `hdr_bytes` writable bytes; `stats_out`/`hit_out` valid.
            unsafe {
                core::ptr::copy_nonoverlapping(hdr.as_ptr(), out.cast::<u8>(), hdr_bytes);
                *stats_out = stats;
                *hit_out = true;
            }
            return Ok(());
        }

        let mut hdr = vec![0u8; hdr_bytes];
        let mut fm = vec![0u8; fm_bytes];
        let mut stats = CPreaggCubeStatsCache::default();
        let mut syn_flags = 0u32;
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded C hook reads synopsis or ledger + samples cube stats.
            unsafe {
                sift_f2e_pg_cost_hdr_load_miss(
                    index,
                    meta,
                    syn,
                    hdr.as_mut_ptr(),
                    &mut stats,
                    &mut syn_flags,
                    fm.as_mut_ptr(),
                    eb,
                )
            }
        })?;
        // SAFETY: `out`, `stats_out`, and `hit_out` are valid writable pointers.
        unsafe {
            core::ptr::copy_nonoverlapping(hdr.as_ptr(), out.cast::<u8>(), hdr_bytes);
            *stats_out = stats;
            *hit_out = false;
        }

        if let Ok(mut guard) = HDR_CACHE.lock() {
            let cache = guard.get_or_insert_with(HdrCache::new);
            let mut slot = -1i8;
            for i in 0..cache.nused {
                if cache.entries[i].valid && cache.entries[i].locator == loc {
                    slot = i as i8;
                    break;
                }
            }
            let was_match = slot >= 0;
            let chosen = if was_match {
                cache.unlink(slot);
                slot
            } else if cache.nused < DERIVED_HDR_CACHE_SIZE {
                let s = cache.nused as i8;
                cache.nused += 1;
                s
            } else if cache.cold.head >= 0 {
                let s = cache.cold.head;
                cache.unlink(s);
                s
            } else {
                let s = cache.hot.tail;
                cache.unlink(s);
                s
            };
            let has_fm = !syn.is_null() && (syn_flags & SIFT_PSYN_HAS_FAMILY_META) != 0;
            cache.entries[chosen as usize] = CacheEntry {
                locator: loc,
                link_blk,
                nlinks,
                link_gen,
                header: hdr,
                cube_stats: stats,
                family_meta_loaded: has_fm,
                family_meta_global: has_fm && (syn_flags & SIFT_PSYN_IS_GLOBAL) != 0,
                has_family_meta: has_fm,
                family_meta: if has_fm { fm } else { Vec::new() },
                prev: -1,
                next: -1,
                queue: HDR_Q_NONE,
                valid: true,
            };
            cache.push_front(if was_match { HDR_Q_HOT } else { HDR_Q_COLD }, chosen);
        }
        Ok(())
    })
}

struct CostHdrKey {
    hdr_bytes: usize,
    fm_bytes: usize,
    loc: CRelFileLocator,
    link_blk: u32,
    nlinks: u32,
    link_gen: u64,
}

unsafe fn read_cost_hdr_key(index: *mut c_void, meta: *const c_void) -> CostHdrKey {
    let mut key = CostHdrKey {
        hdr_bytes: 0,
        fm_bytes: 0,
        loc: CRelFileLocator::default(),
        link_blk: 0,
        nlinks: 0,
        link_gen: 0,
    };
    // SAFETY: non-throwing accessors.
    unsafe {
        sift_f2e_pg_cost_hdr_sizes(&mut key.hdr_bytes, &mut key.fm_bytes);
        sift_f2e_pg_cost_hdr_meta_key(
            index,
            meta,
            &mut key.loc,
            &mut key.link_blk,
            &mut key.nlinks,
            &mut key.link_gen,
        );
    }
    key
}

fn find_matching_entry<R>(
    key: &CostHdrKey,
    promote_hot: bool,
    f: impl FnOnce(&CacheEntry) -> Option<R>,
) -> Option<R> {
    let mut guard = HDR_CACHE.lock().ok()?;
    let cache = guard.get_or_insert_with(HdrCache::new);
    for i in 0..cache.nused {
        let e = &cache.entries[i];
        if !e.valid || e.locator != key.loc {
            continue;
        }
        if e.link_blk == key.link_blk
            && e.nlinks == key.nlinks
            && e.link_gen == key.link_gen
            && let Some(res) = f(e)
        {
            if promote_hot {
                cache.unlink(i as i8);
                cache.push_front(HDR_Q_HOT, i as i8);
            }
            return Some(res);
        }
        break;
    }
    None
}

/// Looks up or samples cached `SiftPreaggFamilyMeta` (`sift_agg_preagg_cached_family_meta`),
/// propagating host read/corruption errors.
///
/// # Safety
/// `index`, `meta`, `out`, and `has_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_agg_preagg_cached_family_meta(
    index: *mut c_void,
    meta: *const c_void,
    is_global: bool,
    out: *mut c_void,
    has_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: non-throwing accessors.
        let key = unsafe { read_cost_hdr_key(index, meta) };
        let CostHdrKey {
            hdr_bytes: _hdr_bytes,
            fm_bytes,
            loc,
            link_blk,
            nlinks,
            link_gen,
        } = key;

        if let Some((has, fm)) = find_matching_entry(&key, false, |e| {
            (e.family_meta_loaded && e.family_meta_global == is_global).then(|| {
                let has = e.has_family_meta;
                (
                    has,
                    if has {
                        e.family_meta.clone()
                    } else {
                        Vec::new()
                    },
                )
            })
        }) {
            if has && fm.len() == fm_bytes && !out.is_null() {
                // SAFETY: `out` has `fm_bytes` writable bytes.
                unsafe {
                    core::ptr::copy_nonoverlapping(fm.as_ptr(), out.cast::<u8>(), fm_bytes);
                }
            }
            // SAFETY: `has_out` is valid.
            unsafe { *has_out = has };
            return Ok(());
        }

        let mut fm = vec![0u8; fm_bytes];
        let mut has = false;
        crate::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded C hook samples family meta.
            unsafe {
                sift_f2e_pg_cost_hdr_sample_family_meta(
                    index,
                    meta,
                    is_global,
                    fm.as_mut_ptr(),
                    &mut has,
                    eb,
                )
            }
        })?;
        if has && !out.is_null() {
            // SAFETY: `out` has `fm_bytes` writable bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(fm.as_ptr(), out.cast::<u8>(), fm_bytes);
            }
        }
        // SAFETY: `has_out` is valid.
        unsafe { *has_out = has };
        if let Ok(mut guard) = HDR_CACHE.lock() {
            let cache = guard.get_or_insert_with(HdrCache::new);
            for i in 0..cache.nused {
                let e = &mut cache.entries[i];
                if e.valid
                    && e.locator == loc
                    && e.link_blk == link_blk
                    && e.nlinks == nlinks
                    && e.link_gen == link_gen
                {
                    e.family_meta = if has { fm } else { Vec::new() };
                    e.has_family_meta = has;
                    e.family_meta_global = is_global;
                    e.family_meta_loaded = true;
                    break;
                }
            }
        }
        Ok(())
    })
}
