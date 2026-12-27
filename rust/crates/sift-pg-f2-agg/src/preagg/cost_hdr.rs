//! C-ABI FFI cutover for `src/col/f2/agg/preagg_cost_hdr.c` (`col/f2/agg/preagg_cost_hdr.h`):
//! Bounded O(1) sweep-resistant 2-queue (cold LIFO / hot LRU) cache for derived
//! preagg ledger headers, cube stats, and family metadata.

pub(crate) use crate::leaf::ops::{
    sift_f2e_pg_cost_hdr_load_miss, sift_f2e_pg_cost_hdr_sample_family_meta,
};
use core::ffi::{c_int, c_void};
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::F2AggLeafArgs;
use std::sync::Mutex;

use crate::preagg::source_preds::SIFT_PREAGG_MAX_CUBES;

const DERIVED_HDR_CACHE_SIZE: usize = 64;

const HDR_Q_NONE: u8 = 0;
const HDR_Q_COLD: u8 = 1;
const HDR_Q_HOT: u8 = 2;

use crate::consts::SIFT_PSYN_HAS_FAMILY_META;
use sift_pg_f2_storage::consts::SIFT_PSYN_IS_GLOBAL;

pub use sift_abi::ffi::CRelFileLocator;

/// C-ABI layout of `PreaggCubeStatsCache`.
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
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

/// Looks up or loads the cached derived link header & sampled cube stats
/// (`sift_agg_preagg_cached_header`), propagating host read/corruption errors.
///
/// # Safety
/// `index`, `meta`, `out`, `stats_out`, and `hit_out` must be valid pointers; `syn` may be null.
pub(crate) unsafe fn sift_rs_agg_preagg_cached_header(
    index: *mut HostRel,
    meta: *const c_void,
    syn: *const c_void,
    out: *mut c_void,
    stats_out: &mut CPreaggCubeStatsCache,
    hit_out: &mut bool,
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

        if find_matching_entry(&key, true, |e| {
            if e.header.len() != hdr_bytes {
                return false;
            }
            unsafe {
                core::ptr::copy_nonoverlapping(e.header.as_ptr(), out.cast::<u8>(), hdr_bytes);
                *stats_out = e.cube_stats;
                *hit_out = true;
            }
            true
        }) {
            return Ok(());
        }

        let mut hdr = vec![0u8; hdr_bytes];
        let mut fm = vec![0u8; fm_bytes];
        let mut stats = CPreaggCubeStatsCache::default();
        let mut syn_flags = 0u32;
        sift_pg_base::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded C hook reads synopsis or ledger + samples cube stats.
            unsafe {
                sift_f2e_pg_cost_hdr_load_miss(
                    index,
                    meta,
                    syn,
                    &mut hdr,
                    &mut stats,
                    &mut syn_flags,
                    &mut fm,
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

unsafe fn read_cost_hdr_key(index: *mut HostRel, meta: *const c_void) -> CostHdrKey {
    let rel = unsafe { leaf::primitives_pg::RelationGetDescr::new(index.cast()).query() };
    let link = unsafe {
        F2AggLeafArgs::default()
            .ptrs((core::ptr::null_mut::<core::ffi::c_void>(), meta.cast_mut()))
            .qb(103)
    };
    CostHdrKey {
        hdr_bytes: link.u[0] as usize,
        fm_bytes: link.u[1] as usize,
        loc: CRelFileLocator {
            spc_oid: rel.oid3,
            db_oid: rel.oid4,
            rel_number: rel.oid5,
        },
        link_blk: link.w[0],
        nlinks: link.w[1],
        link_gen: link.u[2],
    }
}

fn find_matching_entry(
    key: &CostHdrKey,
    promote_hot: bool,
    read: impl FnOnce(&CacheEntry) -> bool,
) -> bool {
    let Ok(mut guard) = HDR_CACHE.lock() else {
        return false;
    };
    let cache = guard.get_or_insert_with(HdrCache::new);
    let Some(i) = cache.entries[..cache.nused]
        .iter()
        .position(|e| key.matches(e))
    else {
        return false;
    };
    let hit = read(&cache.entries[i]);
    if hit && promote_hot {
        cache.unlink(i as i8);
        cache.push_front(HDR_Q_HOT, i as i8);
    }
    hit
}

impl CostHdrKey {
    fn matches(&self, entry: &CacheEntry) -> bool {
        entry.valid
            && entry.locator == self.loc
            && entry.link_blk == self.link_blk
            && entry.nlinks == self.nlinks
            && entry.link_gen == self.link_gen
    }
}

/// Looks up or samples cached `SiftPreaggFamilyMeta` (`sift_agg_preagg_cached_family_meta`),
/// propagating host read/corruption errors.
///
/// # Safety
/// `index`, `meta`, `out`, and `has_out` must be valid pointers.
pub(crate) unsafe fn sift_rs_agg_preagg_cached_family_meta(
    index: *mut HostRel,
    meta: *const c_void,
    is_global: bool,
    out: *mut c_void,
    has_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: non-throwing accessors.
        let key = unsafe { read_cost_hdr_key(index, meta) };
        let fm_bytes = key.fm_bytes;
        if find_matching_entry(&key, false, |e| {
            if !e.family_meta_loaded || e.family_meta_global != is_global {
                return false;
            }
            if e.has_family_meta && e.family_meta.len() == fm_bytes && !out.is_null() {
                unsafe {
                    core::ptr::copy_nonoverlapping(
                        e.family_meta.as_ptr(),
                        out.cast::<u8>(),
                        fm_bytes,
                    )
                };
            }
            *has_out = e.has_family_meta;
            true
        }) {
            return Ok(());
        }

        let mut fm = vec![0u8; fm_bytes];
        let mut has = false;
        sift_pg_base::guard::host_try(|eb| {
            // SAFETY: SIFT_HOST_TRY-guarded C hook samples family meta.
            unsafe {
                sift_f2e_pg_cost_hdr_sample_family_meta(
                    index, meta, is_global, &mut fm, &mut has, eb,
                )
            }
        })?;
        if has && !out.is_null() {
            // SAFETY: `out` has `fm_bytes` writable bytes.
            unsafe {
                core::ptr::copy_nonoverlapping(fm.as_ptr(), out.cast::<u8>(), fm_bytes);
            }
        }
        *has_out = has;
        if let Ok(mut guard) = HDR_CACHE.lock() {
            let cache = guard.get_or_insert_with(HdrCache::new);
            if let Some(e) = cache.entries[..cache.nused]
                .iter_mut()
                .find(|e| key.matches(e))
            {
                e.family_meta = if has { fm } else { Vec::new() };
                e.has_family_meta = has;
                e.family_meta_global = is_global;
                e.family_meta_loaded = true;
            }
        }
        Ok(())
    })
}
