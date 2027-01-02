use crate::col::types::sift_flip7_dc_retire_ring_slot;
use crate::root::col::dictcache::{
    AskEnt, CachedObj, DictKey, RELATIONS_CHANGED, RelLoc, cache, dict_cached_built_cb, drop_rel_unpinned, ensure_init,
    find_and_pin, has_room, insert_entry, settle_growth, sift_cache_budget_explicit, sift_cache_limit_bytes,
    sift_flip7_dc_alloc_bisect, sift_flip7_dc_alloc_bisect_slots, sift_flip7_dc_alloc_lens,
    sift_flip7_dc_backend_cache_kb, sift_flip7_dc_dict_meta, sift_flip7_dc_dict_set_built, sift_flip7_dc_entry_key,
    sift_flip7_dc_head_matches, sift_flip7_dc_mem_allocated, sift_flip7_dc_note_hit, sift_flip7_dc_rel_exists,
    sift_flip7_dc_seg_key, sift_flip7_dc_snap_gen, vacate_key,
};
#[cfg(feature = "testing")]
use crate::root::col::dictcache::{sift_cdict_cache_stats, sift_stream_dict_stats};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::Ordering;
use sift_abi::HostMemCtx;
use sift_abi::handles::{SegGOrdHead, SiftColSegment};
use sift_pg_base::pg::{McxtOps, McxtRef, RelFields};
use sift_pg_col::datum_cache::CacheChunk;
use std::collections::HashSet;
const CDICT_SLOT_BYTES: usize = 20;
const CDICT_DEFAULT_BUDGET_BYTES: usize = 32 * 1024 * 1024;
const DICT_ASKS_KEPT: usize = 1024;
use sift_abi::col::DICT_PARSE_THRESHOLD as DICT_PARSE_AFTER;
const RETIRE_MEMO: usize = 32;
const BISECT_SLOTS_MAX: u32 = 8192;
const HEAD_COL: i32 = -1;
const ZONES_UNIT: u32 = u32::MAX - 1;
const BISECT_UNIT: u32 = u32::MAX - 2;
const SETS_UNIT: u32 = u32::MAX - 3;
const PTS_UNIT: u32 = u32::MAX - 4;
const GORDH_UNIT: u32 = u32::MAX - 5;
const SLOTS_UNIT: u32 = u32::MAX - 6;
#[cfg(feature = "testing")]
pub fn sift_stream_dict_count(delta: c_int) {
    if delta > 0 {
        sift_stream_dict_stats.parsed.fetch_add(1, Ordering::Relaxed);
    }
    let prev = sift_stream_dict_stats.live.fetch_add(delta as i64 as u64, Ordering::Relaxed);
    let live = prev.wrapping_add_signed(delta as i64);
    sift_stream_dict_stats.peak.fetch_max(live, Ordering::Relaxed);
}
#[cfg(feature = "testing")]
pub fn sift_cdict_cache_bytes() -> usize {
    cache().cache_bytes
}
/// Where the cache keeps one object of a segment.
struct SegmentSlot<'a> {
    key: DictKey,
    mcxt: Option<McxtRef<'a>>,
}
impl<'a> SegmentSlot<'a> {
    fn of(seg: &'a SiftColSegment, col: c_int, unit: u32) -> Self {
        let (mut key, mut mcxt) = (DictKey::default(), ptr::null_mut());
        let mcxt = unsafe {
            sift_flip7_dc_seg_key(seg, col, unit, &mut key, &mut mcxt);
            (!mcxt.is_null()).then(|| McxtRef::from_raw(mcxt))
        };
        Self { key, mcxt }
    }
    fn of_c(seg: &'a sift_pg_col::host::types::SiftColSegmentC, col: c_int, unit: u32) -> Self {
        Self::of(unsafe { &*ptr::from_ref(seg).cast::<SiftColSegment>() }, col, unit)
    }
    /// The object, pinned in `mcxt`, or None.
    fn find(&self) -> Option<CachedObj> {
        if !cache().is_registered() {
            return None;
        }
        find_and_pin(&self.key, self.mcxt)
    }
    fn keep(self, cx: McxtRef<'_>, obj: CachedObj) {
        let size = sift_flip7_dc_mem_allocated(cx);
        let _ = ensure_init();
        if vacate_key(&self.key) && has_room(size) {
            let _ = insert_entry(self.key, cx, obj, size, self.mcxt);
        }
    }
    /// The object, made by `make` in a context of its own when the cache has none.
    fn find_or_make(self, make: impl FnOnce(McxtRef<'_>) -> Option<CacheChunk<'_>>) -> Option<CachedObj> {
        if let Some(found) = self.find() {
            return Some(found);
        }
        let (cx, obj_raw, _) = match self.mcxt {
            Some(parent) => make(parent)?.into_raw_parts(),
            None => sift_pg_base::pg::mcxt::with_current(|p| {
                Ok::<_, sift_host::SiftError>(make(p).map(CacheChunk::into_raw_parts))
            })
            .ok()??,
        };
        let obj = CachedObj::from_raw(obj_raw)?;
        self.keep(unsafe { McxtRef::from_raw(cx) }, obj);
        Some(obj)
    }
    /// What the readers of this dictionary asked for so far.
    fn asks<R>(&self, note: impl FnOnce(&mut AskEnt) -> R) -> R {
        let _ = ensure_init();
        let mut st = cache();
        if st.asks.len() >= DICT_ASKS_KEPT && !st.asks.contains_key(&self.key) {
            st.asks.clear();
        }
        note(st.asks.entry(self.key).or_default())
    }
}
fn head_key(index: &sift_abi::HostRel, entry: &sift_abi::handles::SiftSegEntry) -> DictKey {
    let mut key = DictKey::default();
    unsafe { sift_flip7_dc_entry_key(index, entry, HEAD_COL, u32::MAX, &mut key) };
    key
}
fn drop_removed_relations() {
    sift_pg_base::pg::frame::global::result(|| {
        let rels: Vec<RelLoc> = cache().by_rel.keys().copied().collect();
        for rel in rels {
            if !sift_flip7_dc_rel_exists(rel.spc_oid, rel.rel_number)? {
                drop_rel_unpinned(rel, None);
            }
        }
        Ok(())
    });
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_retire(
    index: Option<&sift_abi::HostRel>,
    snap: Option<&sift_pg_base::abi::engine::CSiftDirSnapshot>,
) {
    let (Some(index), Some(snap)) = (index, snap) else { return };
    if !cache().is_registered() {
        return;
    }
    if RELATIONS_CHANGED.swap(false, Ordering::AcqRel) {
        drop_removed_relations();
    }
    let (at, version, nsegs) = (index.locator(), snap.version, snap.nsegs);
    let loc = RelLoc { spc_oid: at.spc_oid, db_oid: at.db_oid, rel_number: at.rel_number };
    let has_entries = {
        let mut st = cache();
        st.is_newer(loc, version, RETIRE_MEMO, || sift_flip7_dc_retire_ring_slot() as usize)
            && st.by_rel.contains_key(&loc)
    };
    if has_entries {
        let live: HashSet<u64> = (0..nsegs).map(|i| unsafe { sift_flip7_dc_snap_gen(snap, i) }).collect();
        drop_rel_unpinned(loc, Some(&live));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_head_find(
    index: Option<&sift_abi::HostRel>,
    entry: Option<&sift_abi::handles::SiftSegEntry>,
    h: Option<&sift_abi::handles::SiftSegHeaderData>,
    mcxt: Option<&HostMemCtx>,
) -> *const sift_abi::handles::SegHead {
    let (Some(index), Some(entry), Some(h)) = (index, entry, h) else { return ptr::null() };
    if !cache().is_registered() {
        return ptr::null();
    }
    let k = head_key(index, entry);
    let kept = {
        let st = cache();
        st.entries.get(&k).and_then(|id| st.by_id.get(id)).map(|e| e.obj as *const sift_abi::handles::SegHead)
    };
    if kept.is_none_or(|kept| !unsafe { sift_flip7_dc_head_matches(&*kept, h) }) {
        unsafe { sift_flip7_dc_note_hit(kept.is_some()) };
        return ptr::null();
    }
    let Some(pinned) = find_and_pin(&k, mcxt) else { return ptr::null() };
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.head_hits.fetch_add(1, Ordering::Relaxed);
    pinned.as_ptr().cast()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_head_keep(
    index: Option<&sift_abi::HostRel>,
    entry: Option<&sift_abi::handles::SiftSegEntry>,
    cx: Option<&HostMemCtx>,
    hd: *mut sift_abi::handles::SegHead,
    mcxt: Option<&HostMemCtx>,
) {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.head_loads.fetch_add(1, Ordering::Relaxed);
    let (Some(index), Some(entry), Some(cx), Some(obj)) = (index, entry, cx, CachedObj::from_raw(hd.cast())) else {
        return;
    };
    let key = head_key(index, entry);
    SegmentSlot { key, mcxt }.keep(cx, obj);
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_zones_find(seg: Option<&SiftColSegment>, col: c_int) -> *mut sift_abi::handles::ZoneArrays {
    let Some(seg) = seg else { return ptr::null_mut() };
    let found = SegmentSlot::of(seg, col, ZONES_UNIT).find();
    #[cfg(feature = "testing")]
    if found.is_some() {
        sift_cdict_cache_stats.zone_hits.fetch_add(1, Ordering::Relaxed);
    }
    found.map_or(ptr::null_mut(), CachedObj::as_ptr).cast()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_zones_keep(
    seg: Option<&SiftColSegment>,
    col: c_int,
    cx: Option<&HostMemCtx>,
    z: *mut sift_abi::handles::ZoneArrays,
) {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.zone_loads.fetch_add(1, Ordering::Relaxed);
    if let Some(seg) = seg {
        keep_segment_unit(seg, col, ZONES_UNIT, cx, CachedObj::from_raw(z.cast()));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_pts_find(seg: Option<&SiftColSegment>) -> *mut sift_abi::handles::SegPts {
    seg.and_then(|seg| SegmentSlot::of(seg, HEAD_COL, PTS_UNIT).find())
        .map_or(ptr::null_mut(), CachedObj::as_ptr)
        .cast()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_pts_keep(
    seg: Option<&SiftColSegment>,
    cx: Option<&HostMemCtx>,
    p: *mut sift_abi::handles::SegPts,
) {
    if let Some(seg) = seg {
        keep_segment_unit(seg, HEAD_COL, PTS_UNIT, cx, CachedObj::from_raw(p.cast()));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_gordh_find(seg: Option<&SiftColSegment>, col: c_int) -> *mut SegGOrdHead {
    seg.and_then(|seg| SegmentSlot::of(seg, col, GORDH_UNIT).find()).map_or(ptr::null_mut(), CachedObj::as_ptr).cast()
}
fn keep_segment_unit(seg: &SiftColSegment, col: c_int, unit: u32, cx: Option<McxtRef<'_>>, obj: Option<CachedObj>) {
    if let (Some(obj), Some(cx)) = (obj, cx) {
        SegmentSlot::of(seg, col, unit).keep(cx, obj);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_gordh_keep(
    seg: Option<&SiftColSegment>,
    col: c_int,
    cx: Option<&HostMemCtx>,
    h: *mut SegGOrdHead,
) {
    if let Some(seg) = seg {
        keep_segment_unit(seg, col, GORDH_UNIT, cx, CachedObj::from_raw(h.cast()));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_gordh_grew(seg: Option<&SiftColSegment>, col: c_int, bytes: usize) {
    let Some(seg) = seg else { return };
    let slot = SegmentSlot::of(seg, col, GORDH_UNIT);
    let id = cache().entries.get(&slot.key).copied();
    if let Some(id) = id {
        settle_growth(id, bytes);
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_sets_find(seg: Option<&SiftColSegment>, col: c_int) -> *mut c_void {
    seg.and_then(|seg| SegmentSlot::of(seg, col, SETS_UNIT).find()).map_or(ptr::null_mut(), CachedObj::as_ptr)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_sets_keep(
    seg: Option<&SiftColSegment>,
    col: c_int,
    cx: Option<&HostMemCtx>,
    sets: *mut c_void,
) {
    if let Some(seg) = seg {
        keep_segment_unit(seg, col, SETS_UNIT, cx, CachedObj::from_raw(sets));
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_dict_asked(seg: Option<&SiftColSegment>, col: c_int) -> u32 {
    seg.map_or(0, |seg| {
        SegmentSlot::of(seg, col, u32::MAX).asks(|e| {
            e.asks = e.asks.wrapping_add(1);
            e.asks
        })
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_dict_spent(seg: Option<&SiftColSegment>, col: c_int, add: u64) -> u64 {
    seg.map_or(0, |seg| {
        SegmentSlot::of(seg, col, u32::MAX).asks(|e| {
            e.spent = e.spent.wrapping_add(add);
            e.spent
        })
    })
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_dict_nokeep(seg: Option<&SiftColSegment>, col: c_int) -> bool {
    seg.is_some_and(|seg| SegmentSlot::of(seg, col, u32::MAX).asks(|e| e.nokeep))
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_cache_budget() -> usize {
    let limit = sift_cache_limit_bytes();
    let explicit = sift_cache_budget_explicit();
    let cache_kb = unsafe { sift_flip7_dc_backend_cache_kb() };
    if !explicit && cache_kb > 0 { limit.max(CDICT_DEFAULT_BUDGET_BYTES) } else { limit }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cdict_parsed_bytes(nbytes: usize, n: u32) -> usize {
    nbytes + (n as usize) * (size_of::<u32>() + CDICT_SLOT_BYTES)
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_dict_heavy(seg: Option<&SiftColSegment>, col: c_int, spent: u64) {
    if let Some(seg) = seg {
        SegmentSlot::of(seg, col, u32::MAX).asks(|e| {
            e.asks = e.asks.max(DICT_PARSE_AFTER);
            e.spent = e.spent.max(spent);
        });
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_dict_peek(seg: Option<&SiftColSegment>, col: c_int) -> *mut sift_abi::handles::SiftCDict {
    let Some(seg) = seg else { return ptr::null_mut() };
    let slot = SegmentSlot::of(seg, col, u32::MAX);
    let found = find_and_pin(&slot.key, slot.mcxt);
    #[cfg(feature = "testing")]
    if found.is_some() {
        sift_cdict_cache_stats.hits.fetch_add(1, Ordering::Relaxed);
    }
    found.map_or(ptr::null_mut(), CachedObj::as_ptr).cast()
}
pub unsafe fn sift_rs_cseg_dict_keep(
    seg: *const c_void,
    col: c_int,
    cx: *mut HostMemCtx,
    d: *mut c_void,
) -> *mut c_void {
    #[cfg(feature = "testing")]
    sift_cdict_cache_stats.loads.fetch_add(1, Ordering::Relaxed);
    let _ = ensure_init();
    let Some(obj) = CachedObj::from_raw(d) else { return d };
    if cx.is_null() {
        return d;
    }
    let (slot, n, needs_built_cb, size, cx_ref) = unsafe {
        let slot = SegmentSlot::of(&*seg.cast::<SiftColSegment>(), col, u32::MAX);
        let (mut n, mut needs_built_cb) = (0u32, false);
        sift_flip7_dc_dict_meta(&*d.cast(), &mut n, &mut needs_built_cb);
        let size = sift_flip7_dc_mem_allocated(McxtRef::from_raw(cx)) + (n as usize) * CDICT_SLOT_BYTES;
        (slot, n, needs_built_cb, size, McxtRef::from_raw(cx))
    };
    let _ = n;
    if !has_room(size) {
        slot.asks(|e| e.nokeep = true);
        return d;
    }
    let kept = insert_entry(slot.key, cx_ref, obj, size, slot.mcxt);
    if let Some(id) = kept.filter(|_| needs_built_cb) {
        unsafe { sift_flip7_dc_dict_set_built(&mut *d.cast(), dict_cached_built_cb, id) };
    }
    d
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_bisect_find(
    seg: Option<&SiftColSegment>,
    col: c_int,
) -> *mut sift_abi::handles::SiftCBisect {
    seg.and_then(|seg| SegmentSlot::of(seg, col, BISECT_UNIT).find()).map_or(ptr::null_mut(), CachedObj::as_ptr).cast()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_bisect(seg: Option<&SiftColSegment>, col: c_int) -> *mut sift_abi::handles::SiftCBisect {
    let Some(seg) = seg else { return ptr::null_mut() };
    let slot = SegmentSlot::of(seg, col, BISECT_UNIT);
    slot.find_or_make(sift_flip7_dc_alloc_bisect).map_or(ptr::null_mut(), CachedObj::as_ptr).cast()
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_cseg_bisect_slots(
    seg: Option<&SiftColSegment>,
    col: c_int,
    n: u32,
) -> *mut sift_abi::handles::SiftCBisectSlots {
    let Some(seg) = seg else { return ptr::null_mut() };
    let slot = SegmentSlot::of(seg, col, SLOTS_UNIT);
    let slots = (n / 4).checked_next_power_of_two().unwrap_or(BISECT_SLOTS_MAX).clamp(256, BISECT_SLOTS_MAX);
    slot.find_or_make(|cx| sift_flip7_dc_alloc_bisect_slots(cx, slots))
        .map_or(ptr::null_mut(), CachedObj::as_ptr)
        .cast()
}
pub fn sift_cseg_lens_find(
    seg: &sift_pg_col::host::types::SiftColSegmentC,
    unit: u32,
    col: c_int,
    arena: Option<&HostMemCtx>,
) -> *const c_void {
    let slot = SegmentSlot::of_c(seg, col, unit);
    let found = SegmentSlot { mcxt: arena, ..slot }.find();
    #[cfg(feature = "testing")]
    if found.is_some() {
        sift_cdict_cache_stats.hits.fetch_add(1, Ordering::Relaxed);
    }
    found.map_or(ptr::null(), |o| o.as_ptr().cast_const())
}
pub fn sift_cseg_lens_keep(
    seg: &sift_pg_col::host::types::SiftColSegmentC,
    unit: u32,
    col: c_int,
    counts: &[u32],
    nelems: u32,
) {
    let _ = ensure_init();
    let slot = SegmentSlot::of_c(seg, col, unit);
    if counts.iter().any(|&c| c > u16::MAX.into())
        || !vacate_key(&slot.key)
        || !has_room(16 + counts.len() * size_of::<u16>())
    {
        return;
    }
    let Some((cx, lens, size)) = sift_pg_base::pg::mcxt::with_current(|parent| {
        Ok::<_, sift_host::SiftError>(sift_flip7_dc_alloc_lens(parent, counts, nelems).map(CacheChunk::into_raw_parts))
    })
    .ok()
    .flatten() else {
        return;
    };
    if let Some(obj) = CachedObj::from_raw(lens) {
        #[cfg(feature = "testing")]
        sift_cdict_cache_stats.loads.fetch_add(1, Ordering::Relaxed);
        let _ = insert_entry(slot.key, unsafe { McxtRef::from_raw(cx) }, obj, size, None);
    }
}
