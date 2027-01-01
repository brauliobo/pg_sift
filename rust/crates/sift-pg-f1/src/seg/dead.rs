//! Caches and resolves dead-row heap addresses for dirty Format 1 segment units.
use crate::core::SiftCUnitViewC;
use crate::host::{sift_cache_room, sift_r3_cache_delete_context};
use crate::leaf::segment_callbacks::{
    sift_r3_cunit_row_keys, sift_r3_dead_cache_init, sift_r3_dead_entry_alloc, sift_r3_live_ndead, sift_r3_rel_locator,
    sift_r3_work_mem_kb,
};
use crate::seg::core::{cseg_live, cseg_unit_view, scan_bound, unit_stored_dirty};
use crate::seg::segment::Segment;
use core::cell::RefCell;
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
use std::collections::{BTreeSet, HashMap};
use std::rc::Rc;
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct DeadUnitKey {
    db: u32,
    rel: u32,
    seg_gen: u64,
    unit: u32,
}
struct CachedRows {
    cx: *mut HostMemCtx,
    rows: *const [u64],
}
impl CachedRows {
    fn rows(&self) -> &[u64] {
        // SAFETY: the entry owns the initialized allocation until its last reader drops it.
        unsafe { &*self.rows }
    }
}
impl Drop for CachedRows {
    fn drop(&mut self) {
        // SAFETY: each allocation has its own child context.
        unsafe { sift_r3_cache_delete_context(self.cx) };
    }
}
struct DeadEnt {
    stamp: u32,
    rows: Rc<CachedRows>,
    tick: u64,
}
#[derive(Default)]
struct DeadCache {
    parent: Option<McxtRef<'static>>,
    map: HashMap<DeadUnitKey, DeadEnt>,
    lru: BTreeSet<(u64, DeadUnitKey)>,
}
sift_pg_base::pg_backend_local! {
    static DEAD_CACHE: RefCell<DeadCache> = RefCell::new(DeadCache::default());
}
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
    DEAD_CACHE.with_borrow(|c| c.lru.first().map_or(u64::MAX, |&(tick, _)| tick))
}
pub extern "C" fn sift_rs_dead_evict_one() -> bool {
    DEAD_CACHE
        .with_borrow_mut(|cache| {
            let (_, key) = cache.lru.pop_first()?;
            cache.map.remove(&key)
        })
        .is_some()
}
pub extern "C" fn sift_rs_dead_evict_all() {
    drop(DEAD_CACHE.with_borrow_mut(|cache| {
        cache.lru.clear();
        core::mem::take(&mut cache.map)
    }));
}
fn dead_get(key: DeadUnitKey, stamp: u32) -> Option<Rc<CachedRows>> {
    DEAD_CACHE.with_borrow_mut(|DeadCache { map, lru, .. }| {
        let e = map.get_mut(&key)?;
        if e.stamp != stamp {
            return None;
        }
        lru.remove(&(e.tick, key));
        e.tick = crate::host::sift_cache_tick();
        lru.insert((e.tick, key));
        Some(e.rows.clone())
    })
}
fn dead_put(key: DeadUnitKey, stamp: u32, dead: &[u64]) -> Result<(), SiftError> {
    let (parent, old) = DEAD_CACHE.with_borrow_mut(|cache| {
        let old = cache.map.remove(&key);
        if let Some(e) = &old {
            cache.lru.remove(&(e.tick, key));
        }
        (cache.parent, old)
    });
    drop(old);
    let parent = if let Some(parent) = parent {
        parent
    } else {
        // SAFETY: the registered cache context lives for the backend.
        let cx = unsafe { McxtRef::from_raw(sift_r3_dead_cache_init()?) };
        DEAD_CACHE.with_borrow_mut(|c| c.parent = Some(cx));
        cx
    };
    // SAFETY: cache callbacks may evict other entries, with no cache borrow held here.
    if !unsafe { sift_cache_room(size_of_val(dead) + 4096) } {
        return Ok(());
    }
    // SAFETY: the new child context supplies enough slots for the whole unit.
    let (cx, dst) = unsafe { sift_r3_dead_entry_alloc(sift_pg_base::pg::context(parent.as_ptr()), dead.len() as u32)? };
    unsafe { sift_pg_base::guard::write_slice(dst, dead) };
    let rows = Rc::new(CachedRows { cx, rows: ptr::slice_from_raw_parts(dst, dead.len()) });
    let tick = crate::host::sift_cache_tick();
    DEAD_CACHE.with_borrow_mut(|cache| {
        cache.lru.insert((tick, key));
        cache.map.insert(key, DeadEnt { stamp, rows, tick });
    });
    Ok(())
}
pub(crate) fn dead_fits(seg: Segment<'_>) -> Result<bool, SiftError> {
    // SAFETY: `seg` is an open segment.
    let ndead = sift_r3_live_ndead(seg)?;
    let work_mem_kb = sift_r3_work_mem_kb();
    Ok(ndead.saturating_mul(size_of::<u64>() as u64) <= work_mem_kb.saturating_mul(1024))
}
pub(super) fn dead_ordinals(live: &[u64], n: usize) -> impl Iterator<Item = u32> {
    live[..n.div_ceil(64)].iter().enumerate().flat_map(move |(w, &word)| {
        let mut bits = !word & (u64::MAX >> (64 - (n - w * 64).min(64)));
        core::iter::from_fn(move || {
            if bits == 0 {
                return None;
            }
            let row = w as u32 * 64 + bits.trailing_zeros();
            bits &= bits - 1;
            Some(row)
        })
    })
}
pub(crate) struct SegmentDeadRows<'a> {
    memory: McxtRef<'a>,
    values: &'a mut [u64],
    len: usize,
}
impl<'a> SegmentDeadRows<'a> {
    pub(crate) fn new(memory: McxtRef<'a>) -> Self {
        Self { memory, values: &mut [], len: 0 }
    }
    pub(crate) fn finish(self) -> &'a mut [u64] {
        &mut self.values[..self.len]
    }
    fn append(&mut self, n: usize) -> Result<&mut [u64], SiftError> {
        let end = self.len + n;
        if end > u32::MAX as usize {
            return Err(crate::seg::seg_corrupt("Too many dead rows in the segment."));
        }
        let cap = self.values.len();
        if end > cap {
            let next = (2 * cap).min(u32::MAX as usize).max(end);
            let p = if cap == 0 { ptr::null_mut() } else { self.values.as_mut_ptr().cast() };
            // SAFETY: only this accumulator holds the huge chunk. Initialize its new tail before borrowing it.
            unsafe {
                let data =
                    crate::common::regrow_huge_in(self.memory.as_ptr(), p, next * size_of::<u64>())?.cast::<u64>();
                sift_pg_base::zero::zero_slice(data.add(cap), next - cap);
                self.values = crate::guard::opt_slice_mut(data, next);
            }
        }
        let start = core::mem::replace(&mut self.len, end);
        Ok(&mut self.values[start..end])
    }
    pub(crate) fn add_unit(&mut self, seg: Segment<'_>, u: u32) -> Result<bool, SiftError> {
        let scan_bound = scan_bound(seg, u);
        if !scan_bound && !unit_stored_dirty(seg, u)? {
            return Ok(true);
        }
        let stamp = sift_r3_live_ndead(seg)? as u32;
        let (db, rel) = sift_r3_rel_locator(seg);
        let key = DeadUnitKey { db, rel, seg_gen: seg.entry.seg_gen, unit: u };
        if !scan_bound && let Some(hit) = dead_get(key, stamp) {
            let rows = hit.rows();
            self.append(rows.len())?.copy_from_slice(rows);
            dead_stat(0);
            return Ok(true);
        }
        let mut view = SiftCUnitViewC::default();
        if !cseg_unit_view(seg, u, &mut view)? {
            return Ok(false);
        }
        let unit = &seg.units()[u as usize];
        let n = unit.nrows as usize;
        let mut live = vec![0; crate::seg::net::col_nwords(unit.nrows).max(8)];
        cseg_live(seg, u, &mut live)?;
        let ords: Vec<_> = dead_ordinals(&live, n).collect();
        let dst = self.append(ords.len())?;
        if !dst.is_empty() {
            let sb = if view.keyed { 0 } else { unit.id };
            // SAFETY: the parsed view covers these ordinals and the output has one slot per key.
            unsafe { sift_r3_cunit_row_keys(&mut view, sb, &ords, dst)? };
        }
        if !scan_bound {
            dead_put(key, stamp, dst)?;
        }
        dead_stat(1);
        Ok(true)
    }
}
/// # Safety
/// The scan exclusively owns the initialized chunk returned by its previous call.
pub(crate) unsafe fn unit_dead(
    seg: Segment<'_>,
    u: u32,
    memory: McxtRef<'_>,
    dead: &mut *mut u64,
    ndead: &mut u32,
    room: &mut u32,
) -> Result<bool, SiftError> {
    let values = unsafe { crate::guard::opt_slice_mut(*dead, *room as usize) };
    let mut rows = SegmentDeadRows { memory, values, len: *ndead as usize };
    let result = rows.add_unit(seg, u);
    if rows.values.len() > *room as usize {
        *dead = rows.values.as_mut_ptr();
        *room = rows.values.len() as u32;
    }
    if result.is_ok() {
        *ndead = rows.len as u32;
    }
    result
}
