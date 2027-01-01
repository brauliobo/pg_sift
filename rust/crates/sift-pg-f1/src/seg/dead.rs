//! Caches and resolves dead-row heap addresses for dirty Format 1 segment units.
use crate::core::SiftCUnitViewC;
use crate::host::{sift_cache_room, sift_r3_cache_delete_context};
use crate::leaf::segment_callbacks::{
    sift_r3_cunit_row_keys, sift_r3_dead_cache_init, sift_r3_dead_entry_alloc, sift_r3_dv_has_unit, sift_r3_live_ndead,
    sift_r3_rel_locator, sift_r3_work_mem_kb,
};
use crate::seg::core::{cseg_live, cseg_unit_view, unit_dirty};
use crate::seg::segment::Segment;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::McxtRef;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct DeadUnitKey {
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
unsafe impl Send for DeadEnt {}
struct DeadCache {
    cxt: *mut HostMemCtx,
    map: HashMap<DeadUnitKey, DeadEnt>,
    lru: BTreeMap<(u64, DeadUnitKey), ()>,
}
unsafe impl Send for DeadCache {}
static DEAD_CACHE: Mutex<Option<DeadCache>> = Mutex::new(None);
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_col_gdead_stat: [u64; 3];
}
#[inline]
fn dead_stat(_idx: usize) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_col_gdead_stat[_idx] += 1
    };
}
pub extern "C" fn sift_rs_dead_oldest() -> u64 {
    let guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref().and_then(|c| c.lru.first_key_value().map(|(&(tick, _), _)| tick)).unwrap_or(u64::MAX)
}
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
        unsafe { sift_r3_cache_delete_context(cx) };
        true
    } else {
        false
    }
}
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
        unsafe { sift_r3_cache_delete_context(cx) };
    }
}
fn dead_put(key: DeadUnitKey, stamp: u32, dead: &[u64]) -> Result<(), SiftError> {
    unsafe {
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
                let cxt = sift_r3_dead_cache_init()?;
                let mut g2 = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
                let c = g2.get_or_insert_with(|| DeadCache { cxt, map: HashMap::new(), lru: BTreeMap::new() });
                let old = c.map.remove(&key).map(|e| {
                    c.lru.remove(&(e.tick, key));
                    e.cx
                });
                (c.cxt, old)
            }
        };
        if let Some(ocx) = old_cx {
            sift_r3_cache_delete_context(ocx);
        }
        let need_bytes = size_of_val(dead) + 4096;
        if !sift_cache_room(need_bytes) {
            return Ok(());
        }
        let (cx, dst) = sift_r3_dead_entry_alloc(parent_cx, dead.len() as u32)?;
        sift_pg_base::guard::write_slice(dst, dead);
        let tick = crate::host::sift_cache_tick();
        let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(c) = guard.as_mut() {
            c.lru.insert((tick, key), ());
            c.map.insert(key, DeadEnt { stamp, n: dead.len() as u32, dead: dst, cx, tick });
        }
        Ok(())
    }
}
pub(crate) fn dead_fits(seg: Segment<'_>) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment.
    let ndead = sift_r3_live_ndead(seg)?;
    let work_mem_kb = sift_r3_work_mem_kb();
    Ok(ndead.saturating_mul(size_of::<u64>() as u64) <= work_mem_kb.saturating_mul(1024))
}
pub(crate) unsafe fn unit_dead(
    seg: Segment<'_>,
    u: u32,
    mcxt: McxtRef<'_>,
    dead: &mut *mut u64,
    ndead: &mut u32,
    room: &mut u32,
) -> Result<bool, SiftError> {
    if !unit_dirty(seg, u)? {
        return Ok(true);
    }
    unsafe {
        let ndead_seg = sift_r3_live_ndead(seg)?;
        let stamp = ndead_seg as u32;
        let (db, rel) = sift_r3_rel_locator(seg);
        let key = DeadUnitKey { db, rel, seg_gen: seg.entry.seg_gen, unit: u };
        let scan_bound = sift_r3_dv_has_unit(seg.as_ptr(), u);
        let hit: Option<(*const u64, u32)> = if !scan_bound {
            let mut guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
            guard.as_mut().and_then(|c| {
                let e = c.map.get_mut(&key)?;
                if e.stamp != stamp {
                    return None;
                }
                c.lru.remove(&(e.tick, key));
                e.tick = crate::host::sift_cache_tick();
                c.lru.insert((e.tick, key), ());
                Some((e.dead as *const u64, e.n))
            })
        } else {
            None
        };
        let (cached_ptr, nd, ords, v_opt) = if let Some((ptr, n)) = hit {
            (Some(ptr), n, Vec::new(), None)
        } else {
            let mut v = SiftCUnitViewC::default();
            if !cseg_unit_view(seg, u, &mut v)? {
                return Ok(false);
            }
            let n = seg.units()[u as usize].nrows;
            let nw = crate::seg::net::col_nwords(n).max(8);
            let mut live = vec![0u64; nw];
            cseg_live(seg, u, &mut live)?;
            let (mut ords, full_words, rem) = (Vec::new(), (n as usize) / 64, (n as usize) % 64);
            for (w, &lv) in live.iter().enumerate().take((n as usize).div_ceil(64)) {
                let mask = if w == full_words { if rem == 0 { 0 } else { (1u64 << rem) - 1 } } else { u64::MAX };
                let mut b = (!lv) & mask;
                while b != 0 {
                    let tz = b.trailing_zeros();
                    ords.push((w as u32) * 64 + tz);
                    b &= b - 1;
                }
            }
            (None, ords.len() as u32, ords, Some(v))
        };
        let (cur_ndead, cur_room) = (*ndead, *room);
        if cur_ndead + nd > cur_room {
            let new_room = cur_room.saturating_mul(2).max(cur_ndead + nd).max(1);
            *dead =
                crate::common::regrow_huge_in(mcxt.as_ptr(), (*dead).cast(), (new_room as usize) * size_of::<u64>())?
                    .cast();
            *room = new_room;
        }
        if let Some(src) = cached_ptr {
            if nd > 0 {
                sift_pg_base::guard::copy_opt(src, (*dead).add(cur_ndead as usize), nd as usize);
            }
            dead_stat(0);
        } else if let Some(mut v) = v_opt {
            let sb = if v.keyed { 0 } else { seg.units()[u as usize].id };
            let dst = if nd > 0 { (*dead).add(cur_ndead as usize) } else { ptr::null_mut() };
            if nd > 0 {
                sift_r3_cunit_row_keys(&mut v, sb, &ords, crate::guard::opt_slice_mut(dst, nd as usize))?;
            }
            if !scan_bound {
                let slice = if nd > 0 { crate::guard::opt_slice(dst, nd as usize) } else { &[] };
                dead_put(key, stamp, slice)?;
            }
            dead_stat(1);
        }
        *ndead = cur_ndead + nd;
        Ok(true)
    }
}
