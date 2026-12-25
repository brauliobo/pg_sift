//! Live C-ABI cutover for `src/table/f2/col_delta/mapcache.c`.

pub(crate) use crate::r3_core_ffi::crt::cache_prog::sift_cache_room;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
pub(super) use sift_abi::pg::BLCKSZ;
use std::collections::{HashMap, HashSet, VecDeque};

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_shm::RelFileLocator;

use crate::r3_tbl2_ffi::cd_xlog::CSiftColDeltaAnchor;
use crate::r3_tbl2_ffi::{
    SNAPSHOT_MVCC, SUBXACT_EVENT_ABORT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT,
    XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PREPARE,
};

pub(super) const ALL_ATTRS: u64 = u64::MAX;
pub(super) const PG_UINT32_MAX: u32 = u32::MAX;
const SIFT_XSTAT_COMMITTED: c_int = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftColDeltaWatch {
    pub manifest_blk: u32,
    pub manifest_gen: u64,
    pub tail_blk: u32,
    pub delta_head_blkno: u32,
    pub npages: c_int,
    pub blk: u32,
    pub head_gen: u64,
    pub head_used: u32,
    pub head_sum: u32,
    pub head_chain_pages: u16,
    pub head_prev_blk: u32,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct MapKey {
    pub(super) part_id: u64,
    pub(super) part_gen: u64,
    pub(super) loc: RelFileLocator,
    pub(super) granule: u32,
    pub(super) mvcc: bool,
}

#[derive(Clone, Debug, Default)]
pub(super) struct MapWriters {
    pub(super) settled_through: u32,
    pub(super) min_recent: u32,
    pub(super) max_recent: u32,
    pub(super) recent: HashSet<u32>,
}

impl MapWriters {
    pub(super) fn clear_recent(&mut self) {
        let _ = core::mem::take(&mut self.recent);
        self.min_recent = 0;
        self.max_recent = 0;
    }

    pub(super) fn clear(&mut self) {
        self.clear_recent();
        self.settled_through = 0;
    }

    pub(super) fn add(&mut self, xid: u32) {
        if self.recent.insert(xid) {
            if self.min_recent == 0 || xid_precedes(xid, self.min_recent) {
                self.min_recent = xid;
            }
            if self.max_recent == 0 || xid_follows(xid, self.max_recent) {
                self.max_recent = xid;
            }
        }
    }

    pub(super) fn prune(&mut self, xmin: u32) {
        if self.max_recent == 0 || !xid_precedes(self.min_recent, xmin) {
            return;
        }
        if xid_precedes(self.max_recent, xmin) {
            advance_max(&mut self.settled_through, self.max_recent);
            self.clear_recent();
            return;
        }
        let mut min_x = 0u32;
        let mut max_x = 0u32;
        let mut st = self.settled_through;
        self.recent.retain(|&x| {
            if xid_precedes(x, xmin) {
                advance_max(&mut st, x);
                false
            } else {
                if min_x == 0 || xid_precedes(x, min_x) {
                    min_x = x;
                }
                if max_x == 0 || xid_follows(x, max_x) {
                    max_x = x;
                }
                true
            }
        });
        self.settled_through = st;
        if max_x == 0 {
            self.clear_recent();
        } else {
            self.min_recent = min_x;
            self.max_recent = max_x;
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct MapSlot {
    pub(super) key: MapKey,
    pub(super) relhash: u32,
    pub(super) own: bool,
    pub(super) map: *mut c_void,
    pub(super) map_bytes: usize,
    pub(super) part_maps: HashMap<u64, (*mut c_void, usize)>,
    pub(super) part_maps_bytes: usize,
    pub(super) watch: CSiftColDeltaWatch,
    pub(super) built_bloom: u64,
    pub(super) skipped_bloom: u64,
    pub(super) writers: MapWriters,
    pub(super) cut: bool,
    pub(super) appends: u64,
    pub(super) tail_blk: u32,
    pub(super) tail_seq: u64,
    pub(super) counted: bool,
    pub(super) building: bool,
    pub(super) doomed: bool,
    pub(super) tick: u64,
}

impl MapSlot {
    pub(super) fn map_bytes(&self) -> usize {
        if self.key.part_gen == 0 {
            self.part_maps_bytes
        } else {
            self.map_bytes
        }
    }

    pub(super) fn is_point(&self) -> bool {
        !self.key.mvcc && self.key.granule != PG_UINT32_MAX
    }

    pub(super) fn get_map(&self, part_gen: u64) -> *mut c_void {
        if self.key.part_gen != 0 {
            self.map
        } else {
            self.part_maps
                .get(&part_gen)
                .map_or(ptr::null_mut(), |&(m, _)| m)
        }
    }

    pub(super) fn clear_maps(&mut self) {
        let old_map = core::mem::replace(&mut self.map, ptr::null_mut());
        self.map_bytes = 0;
        let old_parts = core::mem::take(&mut self.part_maps);
        self.part_maps_bytes = 0;
        if !old_map.is_null() {
            // SAFETY: releases reference held by cache slot.
            unsafe { sift_col_delta_part_map_unref(old_map) };
        }
        for (_, (m, _)) in old_parts {
            if !m.is_null() {
                // SAFETY: releases reference held by cache slot.
                unsafe { sift_col_delta_part_map_unref(m) };
            }
        }
    }

    pub(super) fn set_map(&mut self, part_gen: u64, map: *mut c_void, bytes: usize) {
        if self.key.part_gen != 0 {
            let old = core::mem::replace(&mut self.map, map);
            self.map_bytes = bytes;
            if !old.is_null() {
                // SAFETY: releases old map reference.
                unsafe { sift_col_delta_part_map_unref(old) };
            }
            return;
        }
        let prev = self.part_maps.insert(part_gen, (map, bytes));
        if let Some((_, old_b)) = prev {
            self.part_maps_bytes = self.part_maps_bytes.saturating_sub(old_b);
        }
        self.part_maps_bytes += bytes;
        if let Some((old, _)) = prev
            && !old.is_null()
        {
            // SAFETY: releases old map reference.
            unsafe { sift_col_delta_part_map_unref(old) };
        }
    }

    pub(super) fn widen(&mut self, want: u64) {
        if (want & self.skipped_bloom) == 0 {
            self.built_bloom |= want;
            return;
        }
        self.clear_maps();
        self.watch = CSiftColDeltaWatch::default();
        self.built_bloom |= want;
        self.skipped_bloom = 0;
        self.own = false;
        self.writers.clear();
        self.cut = false;
        self.counted = false;
    }
}

#[derive(Debug, Default)]
pub(super) struct MapCacheState {
    pub(super) initialized: bool,
    pub(super) slots: HashMap<MapKey, MapSlot>,
    pub(super) lru: VecDeque<MapKey>,
}

impl MapCacheState {
    pub(super) fn drop_slot(&mut self, key: &MapKey) {
        if let Some(mut s) = self.slots.remove(key) {
            s.clear_maps();
            s.writers.clear();
        }
        self.lru.retain(|k| k != key);
    }

    pub(super) fn retire_slot(&mut self, key: &MapKey) {
        if let Some(s) = self.slots.get_mut(key)
            && s.building
        {
            s.doomed = true;
            return;
        }
        self.drop_slot(key);
    }

    pub(super) fn touch(&mut self, key: &MapKey) {
        let tick = crate::r3_core_ffi::cachebudget_evict::sift_cache_tick();
        if let Some(s) = self.slots.get_mut(key) {
            s.tick = tick;
        }
        if self.lru.back() != Some(key) {
            self.lru.retain(|k| k != key);
            self.lru.push_back(*key);
        }
    }

    pub(super) fn cap_evict(&mut self, keep: Option<&MapKey>, point_only: bool, cap: usize) {
        let mut total: usize = self
            .slots
            .values()
            .filter(|s| !point_only || s.is_point())
            .map(MapSlot::map_bytes)
            .sum();
        if total <= cap {
            return;
        }
        let keys: Vec<MapKey> = self.lru.iter().copied().collect();
        for k in keys {
            if total <= cap {
                break;
            }
            if keep == Some(&k) {
                continue;
            }
            let Some(s) = self.slots.get(&k) else {
                continue;
            };
            if s.building || (point_only && !s.is_point()) {
                continue;
            }
            total = total.saturating_sub(s.map_bytes());
            self.drop_slot(&k);
        }
    }
}

thread_local! {
    pub(super) static MC: RefCell<MapCacheState> = RefCell::new(MapCacheState::default());
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CMapCacheReqInfo {
    pub loc: RelFileLocator,
    pub relhash: u32,
    pub part_id: u64,
    pub entry_flags: u32,
    pub manifest_blk: u32,
    pub manifest_gen: u64,
    pub disk_tail_blk: u32,
    pub appends: u64,
    pub recovery: bool,
    pub snap_type: c_int,
    pub serializable: bool,
    pub snap_xmin: u32,
    pub snap_xmax: u32,
    pub suboverflowed: bool,
    pub xcnt: u32,
    pub subxcnt: i32,
    pub xip: *const u32,
    pub subxip: *const u32,
    pub cache_limit: usize,
    pub scan_bytes: usize,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapTailInfo {
    pub has_col_delta: bool,
    pub anchor_ok: bool,
    pub anchor: CSiftColDeltaAnchor,
    pub tail_blk: u32,
    pub tail_seq: u64,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CMapGenResult {
    pub part_gen: u64,
    pub map: *mut c_void,
    pub map_bytes: usize,
}

pub(super) use crate::r3_tbl2_ffi::cd_api_ext::sift_col_delta_watch_matches;

pub(super) use crate::r3_tbl2_ffi::pg_leaf::cd_maint::{
    mc_cache_commit as sift_r3_mc_cache_commit, mc_map_ref as sift_r3_mc_map_ref,
    mc_map_ref_checked as sift_r3_mc_map_ref_checked,
    mc_register_hooks as sift_r3_mc_register_hooks, mc_req_info_try as sift_r3_mc_req_info_try,
    mc_tail_info_try as sift_r3_mc_tail_info_try, mc_xid_in_snap as sift_r3_mc_xid_in_snap,
    mc_xid_settled_status as sift_r3_mc_xid_settled_status,
};

unsafe extern "C" {
    pub(super) fn sift_col_delta_part_map_unref(map: *mut c_void);
    pub(super) fn sift_f2_inval_hits(relhash: u32, hv: u32) -> bool;
    pub(super) fn sift_pg_xid_precedes(a: u32, b: u32) -> bool;
    pub(super) fn sift_pg_xid_follows(a: u32, b: u32) -> bool;
}

#[inline]
pub(super) fn xid_precedes(a: u32, b: u32) -> bool {
    // SAFETY: pure wrap-around XID comparison via PG C wrapper.
    unsafe { sift_pg_xid_precedes(a, b) }
}

#[inline]
pub(super) fn xid_follows(a: u32, b: u32) -> bool {
    // SAFETY: pure wrap-around XID comparison via PG C wrapper.
    unsafe { sift_pg_xid_follows(a, b) }
}

#[inline]
pub(super) fn advance_max(dst: &mut u32, xid: u32) {
    if *dst == 0 || xid_follows(xid, *dst) {
        *dst = xid;
    }
}

pub(super) fn slot_settled_for(s: &MapSlot, info: &CMapCacheReqInfo, vis: *mut c_void) -> bool {
    if info.snap_type != SNAPSHOT_MVCC {
        return true;
    }
    let w = &s.writers;
    if w.settled_through != 0 && !xid_precedes(w.settled_through, info.snap_xmin) {
        return false;
    }
    if w.max_recent == 0 || xid_precedes(w.max_recent, info.snap_xmin) {
        return true;
    }
    if !xid_precedes(w.max_recent, info.snap_xmax) {
        return false;
    }
    if !info.suboverflowed {
        if !info.xip.is_null() && info.xcnt > 0 {
            // SAFETY: `xip` has `xcnt` elements from PG snapshot.
            let xips = unsafe { core::slice::from_raw_parts(info.xip, info.xcnt as usize) };
            if xips.iter().any(|x| w.recent.contains(x)) {
                return false;
            }
        }
        if !info.subxip.is_null() && info.subxcnt > 0 {
            // SAFETY: `subxip` has `subxcnt` elements from PG snapshot.
            let subxips =
                unsafe { core::slice::from_raw_parts(info.subxip, info.subxcnt as usize) };
            if subxips.iter().any(|x| w.recent.contains(x)) {
                return false;
            }
        }
        return true;
    }
    for &xid in &w.recent {
        // SAFETY: checks `XidInMVCCSnapshot(xid, vis->snap)`.
        if unsafe { sift_r3_mc_xid_in_snap(xid, vis) } {
            return false;
        }
    }
    true
}

pub(super) fn slot_hit(
    s: &MapSlot,
    entry: *const c_void,
    info: &CMapCacheReqInfo,
    tail: Option<&CMapTailInfo>,
) -> bool {
    if !s.counted || s.cut || s.appends != info.appends {
        return false;
    }
    if let Some(t) = tail {
        return s.tail_blk == t.tail_blk
            && s.tail_seq == t.tail_seq
            // SAFETY: compares watch with entry and anchor.
            && unsafe { sift_col_delta_watch_matches(&s.watch, entry, &t.anchor) };
    }
    s.tail_blk == info.disk_tail_blk
        && s.watch.manifest_blk == info.manifest_blk
        && s.watch.manifest_gen == info.manifest_gen
}

pub(super) struct SettledCtx<'a> {
    pub(super) vis: *mut c_void,
    pub(super) snap_type: c_int,
    pub(super) snap_xmin: u32,
    pub(super) scan_bytes: usize,
    pub(super) base_recent: &'a HashSet<u32>,
    pub(super) added: HashSet<u32>,
    pub(super) last: u32,
    pub(super) last_is_cur: bool,
    pub(super) last_settled: bool,
    pub(super) own: bool,
}

pub(super) unsafe extern "C" fn settled_keep_cb(ctx: *mut c_void, xmin: u32) -> bool {
    if xmin < 3 {
        return true;
    }
    // SAFETY: `ctx` is `&mut SettledCtx`.
    let s = unsafe { &mut *ctx.cast::<SettledCtx<'_>>() };
    if xmin != s.last {
        s.last = xmin;
        let mut is_cur = false;
        let mut in_prog = false;
        let mut xstat = 0;
        let mut aborted = false;
        // SAFETY: queries transaction status via PG/xid_cache.
        unsafe {
            sift_r3_mc_xid_settled_status(
                s.vis,
                xmin,
                &mut is_cur,
                &mut in_prog,
                &mut xstat,
                &mut aborted,
            );
        }
        s.last_is_cur = is_cur;
        s.last_settled = if s.snap_type != SNAPSHOT_MVCC {
            is_cur || !in_prog
        } else if xid_precedes(xmin, s.snap_xmin) {
            true
        } else if xstat != SIFT_XSTAT_COMMITTED {
            aborted
        } else if s.base_recent.contains(&xmin) || s.added.contains(&xmin) {
            true
        } else {
            let used = (s.base_recent.len() + s.added.len()) * 16;
            if s.scan_bytes == 0 || used >= s.scan_bytes {
                false
            } else {
                s.added.insert(xmin);
                true
            }
        };
    }
    if s.last_settled && !s.own && s.snap_type != SNAPSHOT_MVCC && s.last_is_cur {
        s.own = true;
    }
    s.last_settled
}

/// Cache eviction callback: returns oldest evictable tick.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_oldest(_ctx: *mut c_void) -> u64 {
    MC.with(|c| {
        let st = c.borrow();
        st.lru
            .iter()
            .filter_map(|k| st.slots.get(k))
            .find(|s| !s.building)
            .map_or(u64::MAX, |s| s.tick)
    })
}

/// Cache eviction callback: evicts one oldest unpinned slot.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_evict_one(_ctx: *mut c_void) -> bool {
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let victim = st
            .lru
            .iter()
            .find(|k| st.slots.get(k).is_some_and(|s| !s.building))
            .copied();
        if let Some(k) = victim {
            st.drop_slot(&k);
            true
        } else {
            false
        }
    })
}

/// Cache eviction callback: retires all slots.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_evict_all(_ctx: *mut c_void) {
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let keys: Vec<MapKey> = st.lru.iter().copied().collect();
        for k in keys {
            st.retire_slot(&k);
        }
    });
}

/// Relcache invalidation callback for mapcache.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_invalidate(hashvalue: u32) {
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let victims = super::matching_keys(st.slots.iter(), |s| {
            // SAFETY: pure hash comparison.
            unsafe { sift_f2_inval_hits(s.relhash, hashvalue) }
        });
        for k in victims {
            st.retire_slot(&k);
        }
    });
}

/// Xact / subxact callback for mapcache.
#[unsafe(no_mangle)]
pub extern "C" fn sift_rs_mc_xact_event(event: c_int, is_subxact: bool) {
    let commit = if is_subxact {
        if event != SUBXACT_EVENT_ABORT_SUB {
            return;
        }
        false
    } else {
        if event != XACT_EVENT_COMMIT
            && event != XACT_EVENT_ABORT
            && event != XACT_EVENT_PARALLEL_COMMIT
            && event != XACT_EVENT_PARALLEL_ABORT
            && event != XACT_EVENT_PREPARE
        {
            return;
        }
        event == XACT_EVENT_COMMIT
    };
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let own_keys: Vec<MapKey> = st
            .slots
            .iter()
            .filter(|(_, s)| s.own)
            .map(|(k, _)| *k)
            .collect();
        for k in own_keys {
            if commit {
                if let Some(s) = st.slots.get_mut(&k) {
                    s.own = false;
                }
            } else {
                st.retire_slot(&k);
            }
        }
    });
}
