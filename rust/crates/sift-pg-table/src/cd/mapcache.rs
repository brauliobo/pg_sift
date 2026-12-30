use crate::cd::xlog::CSiftColDeltaAnchor;
pub use crate::common::sift_col_delta_part_map_unref;
pub(super) use crate::common::sift_f2_inval_hits;
use crate::common::{
    SNAPSHOT_MVCC, SUBXACT_EVENT_ABORT_SUB, XACT_EVENT_ABORT, XACT_EVENT_COMMIT,
    XACT_EVENT_PARALLEL_ABORT, XACT_EVENT_PARALLEL_COMMIT, XACT_EVENT_PREPARE,
};
pub use crate::host::sift_cache_room;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
pub(super) use sift_abi::pg::BLCKSZ;
use sift_abi::xid::xid_precedes;
use sift_shm::RelFileLocator;
pub(super) use sift_table_f2::col_delta::map_writers::{
    MapWriters, advance_max_xid as advance_max,
};
use std::collections::{HashMap, HashSet, VecDeque};
pub(super) const ALL_ATTRS: u64 = u64::MAX;
pub(super) const PG_UINT32_MAX: u32 = u32::MAX;
pub use crate::col_delta_abi::CSiftColDeltaWatch;
use crate::common::SIFT_XSTAT_COMMITTED;
pub(super) use sift_pg_col::host::types::MapKey;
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
            unsafe { sift_col_delta_part_map_unref(old_map.cast()) };
        }
        for (_, (m, _)) in old_parts {
            if !m.is_null() {
                unsafe { sift_col_delta_part_map_unref(m.cast()) };
            }
        }
    }
    pub(super) fn set_map(&mut self, part_gen: u64, map: *mut c_void, bytes: usize) {
        if self.key.part_gen != 0 {
            let old = core::mem::replace(&mut self.map, map);
            self.map_bytes = bytes;
            if !old.is_null() {
                unsafe { sift_col_delta_part_map_unref(old.cast()) };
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
            unsafe { sift_col_delta_part_map_unref(old.cast()) };
        }
    }
    pub(super) fn widen(&mut self, want: u64) {
        if (want & self.skipped_bloom) == 0 {
            self.built_bloom |= want;
            return;
        }
        self.clear_maps();
        self.watch = crate::col_delta_abi::CSiftColDeltaWatch::default();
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
        let tick = crate::host::sift_cache_tick();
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
sift_pg_base::pg_backend_local! {
    pub(super) static MC: RefCell<MapCacheState> = RefCell::new(MapCacheState::default());
}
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
pub(super) use crate::cd::delta_events::sift_col_delta_watch_matches;
pub(super) use crate::leaf::cd_maint::mc_cache_commit as sift_r3_mc_cache_commit;
pub(super) use crate::leaf::cd_maint::mc_map_ref as sift_r3_mc_map_ref;
pub(super) use crate::leaf::cd_maint::mc_map_ref_checked as sift_r3_mc_map_ref_checked;
pub(super) use crate::leaf::cd_maint::mc_register_hooks as sift_r3_mc_register_hooks;
pub(super) use crate::leaf::cd_maint::mc_req_info_try as sift_r3_mc_req_info_try;
pub(super) use crate::leaf::cd_maint::mc_tail_info_try as sift_r3_mc_tail_info_try;
pub(super) use crate::leaf::cd_maint::{mc_xid_in_snap, mc_xid_settled_status};
pub(super) fn slot_settled_for(s: &MapSlot, info: &CMapCacheReqInfo, vis: *mut c_void) -> bool {
    unsafe {
        if info.snap_type != SNAPSHOT_MVCC {
            return true;
        }
        let xips = if !info.suboverflowed && !info.xip.is_null() && info.xcnt > 0 {
            sift_pg_base::guard::opt_slice(info.xip, info.xcnt as usize)
        } else {
            &[]
        };
        let subxips = if !info.suboverflowed && !info.subxip.is_null() && info.subxcnt > 0 {
            sift_pg_base::guard::opt_slice(info.subxip, info.subxcnt.max(0) as usize)
        } else {
            &[]
        };
        if let Some(res) = s.writers.settled_for_mvcc(
            info.snap_xmin,
            info.snap_xmax,
            info.suboverflowed,
            xips,
            subxips,
        ) {
            return res;
        }
        for &xid in &s.writers.recent {
            if mc_xid_in_snap(xid, vis.cast()) {
                return false;
            }
        }
        true
    }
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
    unsafe {
        if xmin < 3 {
            return true;
        }
        let s = &mut *ctx.cast::<SettledCtx<'_>>();
        if xmin != s.last {
            s.last = xmin;
            let (mut is_cur, mut in_prog, mut xstat, mut aborted) = (false, false, 0, false);
            mc_xid_settled_status(
                s.vis.cast(),
                xmin,
                &mut is_cur,
                &mut in_prog,
                &mut xstat,
                &mut aborted,
            );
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
}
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
pub extern "C" fn sift_rs_mc_evict_all(_ctx: *mut c_void) {
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let keys: Vec<MapKey> = st.lru.iter().copied().collect();
        for k in keys {
            st.retire_slot(&k);
        }
    });
}
pub extern "C" fn sift_rs_mc_invalidate(hashvalue: u32) {
    MC.with(|c| {
        let mut st = c.borrow_mut();
        let victims = crate::common::matching_keys(st.slots.iter(), |s| unsafe {
            sift_f2_inval_hits(s.relhash, hashvalue)
        });
        for k in victims {
            st.retire_slot(&k);
        }
    });
}
pub fn sift_rs_mc_xact_event(event: c_int, is_subxact: bool) {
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
