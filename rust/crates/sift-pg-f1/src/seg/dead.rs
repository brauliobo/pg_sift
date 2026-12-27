use crate::common::host_out;
use crate::core::SiftCUnitViewC;
use crate::seg::core::cseg_live_impl;
use crate::seg::{SiftColSegmentC, sift_r3_unit_dirty};
use crate::table::host_helpers::host_alloc;
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::host_result;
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
use crate::host::{sift_cache_room, sift_r3_cache_delete_context};
#[cfg(feature = "testing")]
unsafe extern "C" {
    static mut sift_col_gdead_stat: [u64; 3];
}
use crate::leaf::segment_callbacks::{
    sift_r3_cseg_unit_view, sift_r3_cunit_row_keys, sift_r3_dead_cache_init,
    sift_r3_dead_entry_alloc, sift_r3_dv_has_unit, sift_r3_live_ndead, sift_r3_rel_locator,
    sift_r3_work_mem_kb,
};
#[inline]
fn dead_stat(_idx: usize) {
    #[cfg(feature = "testing")]
    unsafe {
        sift_col_gdead_stat[_idx] += 1
    };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_dead_oldest() -> u64 {
    let guard = DEAD_CACHE.lock().unwrap_or_else(|e| e.into_inner());
    guard
        .as_ref()
        .and_then(|c| c.lru.first_key_value().map(|(&(tick, _), _)| tick))
        .unwrap_or(u64::MAX)
}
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
        unsafe { sift_r3_cache_delete_context(cx) };
        true
    } else {
        false
    }
}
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
            sift_r3_cache_delete_context(ocx);
        }
        let need_bytes = std::mem::size_of_val(dead) + 4096;
        if !sift_cache_room(need_bytes) {
            return Ok(());
        }
        let mut cx = ptr::null_mut();
        let dst: *mut u64 = host_out(ptr::null_mut(), |output, err| {
            sift_r3_dead_entry_alloc(parent_cx, dead.len() as u32, &mut cx, output, err)
        })?;
        sift_pg_base::guard::write_slice(dst, dead.as_ref());
        let tick = crate::host::sift_cache_tick();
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
}
pub(crate) unsafe fn cseg_dead_fits_impl(seg: *mut SiftColSegmentC) -> Result<bool, SiftError> {
    let ndead = unsafe { sift_r3_live_ndead(seg) }?;
    let work_mem_kb = sift_r3_work_mem_kb();
    Ok(ndead.saturating_mul(size_of::<u64>() as u64) <= work_mem_kb.saturating_mul(1024))
}
pub(crate) unsafe fn cseg_unit_dead_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    mcxt: *mut HostMemCtx,
    dead: *mut *mut u64,
    ndead: *mut u32,
    room: *mut u32,
) -> Result<bool, SiftError> {
    unsafe {
        let dirty =
            sift_pg_base::guard::result_out(false, |output| sift_r3_unit_dirty(seg, u, output))?;
        if !dirty {
            return Ok(true);
        }
        let ndead_seg = sift_r3_live_ndead(seg)?;
        let stamp = ndead_seg as u32;
        let (mut db, mut rel) = (0u32, 0u32);
        sift_r3_rel_locator(seg, &mut db, &mut rel);
        let key = DeadUnitKey {
            db,
            rel,
            seg_gen: (*seg).entry.seg_gen,
            unit: u,
        };
        let scan_bound = sift_r3_dv_has_unit(seg, u);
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
            let mut v: SiftCUnitViewC = core::mem::zeroed();
            let ok = host_out(false, |output, err| {
                sift_r3_cseg_unit_view(seg, u, &mut v, output, err)
            })?;
            if !ok {
                return Ok(false);
            }
            let n = (*(*seg).sbdir.add(u as usize)).nrows;
            let nw = crate::seg::net::col_nwords(n).max(8);
            let mut live = vec![0u64; nw];
            cseg_live_impl(seg, u, live.as_mut_ptr())?;
            let (mut ords, full_words, rem) = (Vec::new(), (n as usize) / 64, (n as usize) % 64);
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
        let (cur_ndead, cur_room) = (*ndead, *room);
        if cur_ndead + nd > cur_room {
            let new_room = cur_room.saturating_mul(2).max(cur_ndead + nd).max(1);
            *dead = crate::common::regrow_huge_in(
                mcxt,
                (*dead).cast(),
                (new_room as usize) * size_of::<u64>(),
            )?
            .cast();
            *room = new_room;
        }
        if let Some(src) = cached_ptr {
            if nd > 0 {
                ptr::copy_nonoverlapping(src, (*dead).add(cur_ndead as usize), nd as usize);
            }
            dead_stat(0);
        } else if let Some(v) = v_opt {
            let sb = if v.keyed {
                0
            } else {
                (*(*seg).sbdir.add(u as usize)).id
            };
            let dst = if nd > 0 {
                (*dead).add(cur_ndead as usize)
            } else {
                ptr::null_mut()
            };
            if nd > 0 {
                host_result!(sift_r3_cunit_row_keys(&v, sb, ords.as_ptr(), nd, dst))?;
            }
            if !scan_bound {
                let slice = if nd > 0 {
                    core::slice::from_raw_parts(dst, nd as usize)
                } else {
                    &[]
                };
                dead_put(key, stamp, slice)?;
            }
            dead_stat(1);
        }
        *ndead = cur_ndead + nd;
        let _ = host_alloc;
        Ok(true)
    }
}
pub unsafe fn sift_rs_cseg_dead_fits(
    seg: *mut SiftColSegmentC,
    out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let ok = cseg_dead_fits_impl(seg)?;
            *out = ok;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_cseg_unit_dead(
    seg: *mut SiftColSegmentC,
    u: u32,
    mcxt: *mut HostMemCtx,
    dead: *mut *mut u64,
    ndead: *mut u32,
    room: *mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = cseg_unit_dead_impl(seg, u, mcxt, dead, ndead, room)?;
        *out = ok;
        Ok(())
    }
}
