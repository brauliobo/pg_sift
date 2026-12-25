//! Format 1 per-unit dead-row TID cache (`src/col/f1/seg/dead.c` cutover).

use core::mem::size_of;
use core::ptr;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::host_helpers::host_alloc;
use crate::flip2_f1::SiftCUnitViewC;
use crate::r3_f1_bm_ffi::seg::{SiftColSegmentC, sift_r3_cseg_live, sift_r3_unit_dirty};

#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct DeadKey {
    db: u32,
    rel: u32,
    seg_gen: u64,
    unit: u32,
}

struct DeadEnt {
    stamp: u32,
    n: u32,
    dead: *mut u64,
    cx: *mut HostMemCtx,
    tick: u64,
}

// SAFETY: PostgreSQL backend is single-threaded.
unsafe impl Send for DeadEnt {}

struct DeadCache {
    cxt: *mut HostMemCtx,
    map: HashMap<DeadKey, DeadEnt>,
    lru: BTreeMap<(u64, DeadKey), ()>,
}

// SAFETY: PostgreSQL backend is single-threaded.
unsafe impl Send for DeadCache {}

static DEAD_CACHE: Mutex<Option<DeadCache>> = Mutex::new(None);

use crate::r3_f2_fm_ffi::fm_leaf::sift_r3_cache_delete_context;

unsafe extern "C" {
    #[cfg(feature = "testing")]
    static mut sift_col_gdead_stat: [u64; 3];

    fn sift_r3_dead_cache_init(cx_out: *mut *mut HostMemCtx, err: *mut SiftErrBuf) -> SiftStatus;
    fn sift_r3_dead_entry_alloc(
        parent: *mut HostMemCtx,
        n: u32,
        cx_out: *mut *mut HostMemCtx,
        buf_out: *mut *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_cache_room(bytes: usize) -> bool;
    fn sift_r3_live_ndead(
        seg: *mut SiftColSegmentC,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_work_mem_kb() -> u64;
    fn sift_r3_rel_locator(seg: *const SiftColSegmentC, db_out: *mut u32, rel_out: *mut u32);
    fn sift_r3_dv_has_unit(seg: *const SiftColSegmentC, u: u32) -> bool;
    fn sift_r3_cseg_unit_view(
        seg: *mut SiftColSegmentC,
        u: u32,
        v: *mut SiftCUnitViewC,
        ok_out: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
    fn sift_r3_cunit_row_keys(
        v: *const SiftCUnitViewC,
        sb: u32,
        ords: *const u32,
        n: u32,
        out: *mut u64,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
fn dead_stat(_idx: usize) {
    #[cfg(feature = "testing")]
    // SAFETY: PG testing counter in single-threaded backend.
    unsafe {
        sift_col_gdead_stat[_idx] += 1;
    }
}

/// Cache eviction callback: oldest tick of cached dead-row lists.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dead_oldest() -> u64 {
    let guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|c| c.lru.first_key_value().map(|(&(tick, _), _)| tick))
        .unwrap_or(u64::MAX)
}

/// Cache eviction callback: evict the oldest dead-row list.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dead_evict_one() -> bool {
    let cx = {
        let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cache) = guard.as_mut() else {
            return false;
        };
        let Some(((_, key), _)) = cache.lru.pop_first() else {
            return false;
        };
        cache.map.remove(&key).map(|e| e.cx)
    };
    if let Some(cx) = cx {
        // SAFETY: `cx` is a child context created under `dead_cxt`.
        unsafe { sift_r3_cache_delete_context(cx) };
        true
    } else {
        false
    }
}

/// Cache eviction callback: evict all dead-row lists.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dead_evict_all() {
    let cxs: Vec<*mut HostMemCtx> = {
        let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        let Some(cache) = guard.as_mut() else {
            return;
        };
        cache.lru.clear();
        cache.map.drain().map(|(_, e)| e.cx).collect()
    };
    for cx in cxs {
        // SAFETY: `cx` is a child context created under `dead_cxt`.
        unsafe { sift_r3_cache_delete_context(cx) };
    }
}

unsafe fn dead_put(key: DeadKey, stamp: u32, dead: &[u64]) -> Result<(), SiftError> {
    let (parent_cx, old_cx) = {
        let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_mut() {
            let old = c.map.remove(&key).map(|e| {
                c.lru.remove(&(e.tick, key));
                e.cx
            });
            (c.cxt, old)
        } else {
            drop(guard);
            let mut cxt: *mut HostMemCtx = ptr::null_mut();
            // SAFETY: creates cache context and registers cache kind.
            crate::guard::host_try(|eb| unsafe { sift_r3_dead_cache_init(&mut cxt, eb) })?;
            let mut g2 = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            let c = g2.get_or_insert_with(|| DeadCache {
                cxt,
                map: HashMap::new(),
                lru: BTreeMap::new(),
            });
            let old = c.map.remove(&key).map(|e| {
                c.lru.remove(&(e.tick, key));
                e.cx
            });
            (c.cxt, old)
        }
    };
    if let Some(ocx) = old_cx {
        // SAFETY: `ocx` was owned by the evicted entry.
        unsafe { sift_r3_cache_delete_context(ocx) };
    }
    let need_bytes = std::mem::size_of_val(dead) + 4096;
    // SAFETY: checks backend cache budget (may call eviction callbacks, so lock is NOT held).
    if !unsafe { sift_cache_room(need_bytes) } {
        return Ok(());
    }
    let mut cx: *mut HostMemCtx = ptr::null_mut();
    let mut dst: *mut u64 = ptr::null_mut();
    crate::guard::host_try(|eb| {
        // SAFETY: allocates entry context and buffer under `parent_cx`.
        unsafe { sift_r3_dead_entry_alloc(parent_cx, dead.len() as u32, &mut cx, &mut dst, eb) }
    })?;
    if !dead.is_empty() {
        // SAFETY: `dst` has room for `dead.len()` u64s.
        unsafe { ptr::copy_nonoverlapping(dead.as_ptr(), dst, dead.len()) };
    }
    let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
    let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(c) = guard.as_mut() {
        c.lru.insert((tick, key), ());
        c.map.insert(
            key,
            DeadEnt {
                stamp,
                n: dead.len() as u32,
                dead: dst,
                cx,
                tick,
            },
        );
    }
    Ok(())
}

pub(crate) unsafe fn cseg_dead_fits_impl(seg: *mut SiftColSegmentC) -> Result<bool, SiftError> {
    let mut ndead = 0u64;
    // SAFETY: reads segment dead count.
    crate::guard::host_try(|eb| unsafe { sift_r3_live_ndead(seg, &mut ndead, eb) })?;
    // SAFETY: reads PG `work_mem` GUC.
    let work_mem_kb = unsafe { sift_r3_work_mem_kb() };
    Ok(ndead.saturating_mul(size_of::<u64>() as u64) <= work_mem_kb.saturating_mul(1024))
}

/// Appends the heap addresses of dead rows of unit `u` to `*dead` (grown in `mcxt`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn cseg_unit_dead_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    mcxt: *mut HostMemCtx,
    dead: *mut *mut u64,
    ndead: *mut u32,
    room: *mut u32,
) -> Result<bool, SiftError> {
    let mut dirty = false;
    crate::guard::host_try(|eb| {
        // SAFETY: checks whether unit `u` is dirty.
        unsafe { sift_r3_unit_dirty(seg, u, &mut dirty, eb) }
    })?;
    if !dirty {
        return Ok(true);
    }
    let mut ndead_seg = 0u64;
    crate::guard::host_try(|eb| {
        // SAFETY: reads segment dead count.
        unsafe { sift_r3_live_ndead(seg, &mut ndead_seg, eb) }
    })?;
    let stamp = ndead_seg as u32;
    let mut db = 0u32;
    let mut rel = 0u32;
    // SAFETY: reads relation locator from `seg->index`.
    unsafe { sift_r3_rel_locator(seg, &mut db, &mut rel) };
    // SAFETY: `seg` is valid.
    let key = DeadKey {
        db,
        rel,
        // SAFETY: `seg` is valid and non-null per caller contract.
        seg_gen: unsafe { (*seg).entry.seg_gen },
        unit: u,
    };
    // SAFETY: checks whether scan DV overlays unit `u`.
    let scan_bound = unsafe { sift_r3_dv_has_unit(seg, u) };

    let hit: Option<(*const u64, u32)> = if !scan_bound {
        let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        guard.as_mut().and_then(|c| {
            let e = c.map.get_mut(&key)?;
            if e.stamp != stamp {
                return None;
            }
            c.lru.remove(&(e.tick, key));
            e.tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
            c.lru.insert((e.tick, key), ());
            Some((e.dead as *const u64, e.n))
        })
    } else {
        None
    };

    let (cached_ptr, nd, ords, v_opt) = if let Some((ptr, n)) = hit {
        (Some(ptr), n, Vec::new(), None)
    } else {
        // SAFETY: `SiftCUnitViewC` is a plain C struct initialized by `sift_r3_cseg_unit_view`.
        let mut v: SiftCUnitViewC = unsafe { core::mem::zeroed() };
        let mut ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: reads unit view.
            unsafe { sift_r3_cseg_unit_view(seg, u, &mut v, &mut ok, eb) }
        })?;
        if !ok {
            return Ok(false);
        }
        // SAFETY: `u < seg.nsb`.
        let n = unsafe { (*(*seg).sbdir.add(u as usize)).nrows };
        let nw = crate::r3_f1_bm_ffi::seg::net::col_nwords(n).max(8);
        let mut live = vec![0u64; nw];
        crate::guard::host_try(|eb| {
            // SAFETY: reads liveness bitmap for unit `u`.
            unsafe { sift_r3_cseg_live(seg, u, live.as_mut_ptr(), eb) }
        })?;
        let mut ords = Vec::new();
        let full_words = (n as usize) / 64;
        let rem = (n as usize) % 64;
        for (w, &lv) in live.iter().enumerate().take((n as usize).div_ceil(64)) {
            let mask = if w == full_words {
                if rem == 0 { 0 } else { (1u64 << rem) - 1 }
            } else {
                u64::MAX
            };
            let mut b = (!lv) & mask;
            while b != 0 {
                let tz = b.trailing_zeros();
                ords.push((w as u32) * 64 + tz);
                b &= b - 1;
            }
        }
        (None, ords.len() as u32, ords, Some(v))
    };

    // SAFETY: `ndead`, `room`, `dead` are valid pointers.
    let cur_ndead = unsafe { *ndead };
    // SAFETY: `room` is valid and within bounds per caller contract.
    let cur_room = unsafe { *room };
    if cur_ndead + nd > cur_room {
        let new_room = cur_room.saturating_mul(2).max(cur_ndead + nd).max(1);
        // SAFETY: grows `*dead` in `mcxt`.
        unsafe {
            *dead = crate::r3_f1_bm_ffi::regrow_huge_in(
                mcxt,
                (*dead).cast(),
                (new_room as usize) * size_of::<u64>(),
            )?
            .cast();
        }
        // SAFETY: `room` is valid.
        unsafe { *room = new_room };
    }
    if let Some(src) = cached_ptr {
        if nd > 0 {
            // SAFETY: destination slice has room for `nd` u64s.
            unsafe { ptr::copy_nonoverlapping(src, (*dead).add(cur_ndead as usize), nd as usize) };
        }
        dead_stat(0);
    } else if let Some(v) = v_opt {
        // SAFETY: `u < seg.nsb`.
        let sb = if v.keyed {
            0
        } else {
            // SAFETY: `seg` is valid and non-null per caller contract.
            unsafe { (*(*seg).sbdir.add(u as usize)).id }
        };
        let dst = if nd > 0 {
            // SAFETY: destination slice has room for `nd` u64s.
            unsafe { (*dead).add(cur_ndead as usize) }
        } else {
            ptr::null_mut()
        };
        if nd > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: decodes row keys for dead ordinals into `dst`.
                unsafe { sift_r3_cunit_row_keys(&v, sb, ords.as_ptr(), nd, dst, eb) }
            })?;
        }
        if !scan_bound {
            let slice = if nd > 0 {
                // SAFETY: `dst` has `nd` valid u64s.
                unsafe { core::slice::from_raw_parts(dst, nd as usize) }
            } else {
                &[]
            };
            // SAFETY: caches dead list for `(db, rel, gen, u)`.
            unsafe { dead_put(key, stamp, slice)? };
        }
        dead_stat(1);
    }
    // SAFETY: updates `*ndead`.
    unsafe { *ndead = cur_ndead + nd };
    let _ = host_alloc;
    Ok(true)
}

/// FFI entrypoint for `sift_cseg_dead_fits`.
///
/// # Safety
/// `seg`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_cseg_dead_fits(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: `seg` is valid.
        let ok = unsafe { cseg_dead_fits_impl(seg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// FFI entrypoint for `sift_cseg_unit_dead`.
///
/// # Safety
/// All pointers must be valid.
pub unsafe extern "C" fn sift_rs_cseg_unit_dead(
    seg: *mut SiftColSegmentC,
    u: u32,
    mcxt: *mut HostMemCtx,
    dead: *mut *mut u64,
    ndead: *mut u32,
    room: *mut u32,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    crate::ffi_guard!(err, {
        // SAFETY: all pointers are valid.
        let ok = unsafe { cseg_unit_dead_impl(seg, u, mcxt, dead, ndead, room)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}
