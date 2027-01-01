use crate::consts::SIFT_SIMD_ALIGN;
use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_tick, pg_rel_locator};
use crate::host::{
    alloc_aligned, alloc_typed, pg_alloc_res, pg_mcxt_current, pg_pfree, pg_spool_close, rs_register_drop,
    spool_budget, spool_read, spool_rewind, spool_write, unwrap_or_raise,
};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::requests::Request;
use crate::seg_abi::CSiftStreamReader;
use core::cell::RefCell;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
use sift_pg_base::abi::engine::SiftSnapVisKey;
use sift_pg_base::pg::{McxtOps, McxtRef};
use sift_pg_core::sys::shm::bm25_cache::{
    HIT_BYTES, SegCacheState, SegKey, SemiCache, SemiKey, SemiSlot, hit_from_bytes, hit_to_bytes,
};
use sift_shm::RelFileLocator;
/// The hits of a search that has more of them than fit in memory.
#[derive(Debug)]
pub struct HitSpill {
    hits: Hits,
}
#[derive(Debug)]
enum Hits {
    Unsorted(ByteSort<'static>),
    Sorted(SortedBytes<'static>),
    InOrder { spool: *mut c_void, remaining: u64 },
    Failed,
}
#[inline]
unsafe fn memory_context_alloc_aligned(context: McxtRef<'_>, size: usize, alignto: usize, flags: c_int) -> *mut u8 {
    unsafe { crate::pg::server::MemoryContextAllocAligned(context.as_ptr(), size, alignto, flags) }
}
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
use sift_pg_sys::pg::MCXT_ALLOC_NO_OOM;
#[inline]
unsafe fn pg_cache_free(buf: SegmentBytes) {
    unsafe { crate::bm25::sift_cache_free(buf.0.as_ptr().cast()) }
}
#[inline]
pub(crate) unsafe fn pg_cache_register_extra(
    slot: c_int,
    name: *const c_char,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: Option<unsafe extern "C" fn(*mut c_void)>,
    bytes: Option<unsafe extern "C" fn(*mut c_void) -> usize>,
) {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 0;
    a.kind = i64::from(slot);
    a.context = crate::host::ffi_input(name);
    a.name = crate::host::ffi_input(oldest as *const ());
    a.callback = (evict_one as *mut u8).cast();
    a.release = evict_all.map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
    a.reset = bytes.map_or(ptr::null_mut(), |f| (f as *mut u8).cast());
    let _ = unsafe { a.call(ptr::null_mut()) };
}
#[inline]
unsafe fn pg_cache_alloc_aligned_no_oom(cx: McxtRef<'_>, size: usize, align: usize) -> *mut c_void {
    unsafe { memory_context_alloc_aligned(cx, size, align, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM).cast() }
}
#[inline]
unsafe fn pg_semi_snapshot_ok(snap: Option<&sift_abi::HostSnap>, xmax_out: &mut u64) -> bool {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 1;
    a.context = snap.map_or(::core::ptr::null_mut(), |r| r.as_ptr()).cast();
    let _ = unsafe { a.call(ptr::null_mut()) };
    *xmax_out = a.value;
    a.success
}
// The adopted context owns the visibility XIDs and values until eviction.
struct CachedSet {
    cx: NonNull<sift_abi::HostMemCtx>,
    vis: SiftSnapVisKey,
    values: NonNull<[i64]>,
}
// Only a pinned entry exposes the buffer. Eviction transfers it to pg_cache_free.
struct SegmentBytes(NonNull<[core::mem::MaybeUninit<u8>]>);
sift_pg_base::pg_backend_local! {
    static SETS: RefCell<SemiCache<CachedSet>> = RefCell::default();
    static SEGMENTS: RefCell<SegCacheState<SegmentBytes>> = RefCell::default();
}
unsafe fn pg_semi_vis_copy(snap: Option<&sift_abi::HostSnap>, cx: McxtRef<'_>, xbytes: usize) -> SiftSnapVisKey {
    unsafe {
        let xids = if xbytes > 0 {
            crate::pg::server::MemoryContextAlloc(cx.as_ptr(), xbytes).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        crate::bm25::sift_snap_vis_copy(snap.map_or(ptr::null_mut(), |r| r.as_ptr()), xids)
    }
}
#[inline]
pub(crate) fn pg_misc_stat_inc(kind: c_int) {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 2;
    a.kind = i64::from(kind);
    let _ = unsafe { a.call(ptr::null_mut()) };
}
/* =========================================================================
 * 3. HitSpill (`bm25/tbc_pg_host.c` part 1)
 * ========================================================================= */
/// # Safety
/// `mcxt` must live until [`sift_hitspill_end`], and so must the result not be used after it.
pub(crate) unsafe fn hitspill_begin(
    mcxt: McxtRef<'_>,
    work_mem_kb: c_int,
    ordered: bool,
) -> Result<*mut HitSpill, SiftError> {
    // SAFETY: the caller's.
    let cx = unsafe { McxtRef::<'static>::from_raw(mcxt.as_ptr()) };
    let hits = if ordered {
        // SAFETY: the spool belongs to this value until the end.
        let spool = cx.switch(|| unsafe { spool_budget((work_mem_kb.max(0) as usize) * 1024) })?;
        Hits::InOrder { spool, remaining: 0 }
    } else {
        Hits::Unsorted(ByteSort::begin(work_mem_kb, Reads::Once, cx)?)
    };
    // SAFETY: the new chunk has room for the value.
    unsafe {
        let spill = alloc_typed::<HitSpill>(Some(mcxt), 1, false, false)?;
        spill.write(HitSpill { hits });
        Ok(spill)
    }
}
impl HitSpill {
    fn put(&mut self, key: u64, root: u64, score: f32) -> Result<(), SiftError> {
        let hit = hit_to_bytes(key, root, score);
        match &mut self.hits {
            Hits::Unsorted(sort) => sort.put(&hit)?,
            Hits::InOrder { spool, remaining } => {
                // SAFETY: the spool is open.
                unsafe { spool_write(*spool, hit.as_ptr().cast(), HIT_BYTES) }?;
                *remaining += 1;
            }
            Hits::Sorted(_) | Hits::Failed => {
                return Err(SiftError::invariant("sift: hits are added after their sort"));
            }
        }
        Ok(())
    }
    fn finish(&mut self) -> Result<(), SiftError> {
        self.hits = match core::mem::replace(&mut self.hits, Hits::Failed) {
            Hits::Unsorted(sort) => Hits::Sorted(sort.finish()?),
            Hits::InOrder { spool, remaining } => {
                // SAFETY: the spool is open.
                let rewound = unsafe { spool_rewind(spool) };
                self.hits = Hits::InOrder { spool, remaining };
                return rewound;
            }
            hits => hits,
        };
        Ok(())
    }
    /// The next key, root and score.
    fn next(&mut self) -> Result<Option<(u64, u64, f32)>, SiftError> {
        let mut hit = [0u8; HIT_BYTES];
        match &mut self.hits {
            Hits::Sorted(sort) => match sort.next()? {
                Some(bytes) => hit.copy_from_slice(bytes),
                None => return Ok(None),
            },
            Hits::InOrder { spool, remaining } if *remaining > 0 => {
                // SAFETY: the spool is open, and the buffer has the size of a hit.
                unsafe { spool_read(*spool, hit.as_mut_ptr().cast(), HIT_BYTES) }?;
                *remaining -= 1;
            }
            _ => return Ok(None),
        }
        Ok(Some(hit_from_bytes(&hit)))
    }
}
impl Drop for HitSpill {
    fn drop(&mut self) {
        if let Hits::InOrder { spool, .. } = self.hits {
            // SAFETY: this value owns the spool.
            unsafe { pg_spool_close(spool) };
        }
    }
}
pub(crate) unsafe fn hitspill_put(s: *mut HitSpill, key: u64, root: u64, score: f32) -> Result<(), SiftError> {
    unsafe { (*s).put(key, root, score) }
}
pub(crate) unsafe fn hitspill_finish(s: *mut HitSpill) -> Result<(), SiftError> {
    unsafe { (*s).finish() }
}
pub(crate) unsafe fn hitspill_next_pair(
    s: *mut HitSpill,
    key: *mut u64,
    root: *mut u64,
    score: *mut f32,
) -> Result<bool, SiftError> {
    let Some(hit) = (unsafe { (*s).next() })? else { return Ok(false) };
    unsafe {
        sift_pg_base::guard::write_opt(key, hit.0);
        sift_pg_base::guard::write_opt(root, hit.1);
        *score = hit.2;
    }
    Ok(true)
}
pub(crate) unsafe fn sift_hitspill_begin(mcxt: McxtRef<'_>, work_mem_kb: c_int, ordered: bool) -> *mut HitSpill {
    unwrap_or_raise(unsafe { hitspill_begin(mcxt, work_mem_kb, ordered) })
}
pub(crate) unsafe fn sift_hitspill_put(s: *mut HitSpill, key: u64, root: u64, score: f32) {
    unwrap_or_raise(unsafe { hitspill_put(s, key, root, score) });
}
pub(crate) unsafe fn sift_hitspill_finish(s: *mut HitSpill) {
    unwrap_or_raise(unsafe { hitspill_finish(s) });
}
pub(crate) unsafe fn sift_hitspill_next_pair(s: *mut HitSpill, key: *mut u64, root: *mut u64, score: &mut f32) -> bool {
    unwrap_or_raise(unsafe { hitspill_next_pair(s, key, root, score) })
}
pub(crate) unsafe fn sift_hitspill_next(s: *mut HitSpill, key: *mut u64, score: &mut f32) -> bool {
    unsafe { sift_hitspill_next_pair(s, ptr::null_mut(), key, score) }
}
pub(crate) unsafe fn sift_hitspill_end(s: *mut HitSpill) {
    unsafe {
        s.drop_in_place();
        pg_pfree(s);
    }
}
/* =========================================================================
 * 4. Semi-join cache (`bm25/tbc_pg_host.c` part 2)
 * ========================================================================= */
static SEMI_REG: AtomicBool = AtomicBool::new(false);
unsafe extern "C" fn semi_oldest_cb(_ctx: *mut c_void) -> u64 {
    SETS.with(|sets| sets.borrow().oldest())
}
unsafe extern "C" fn semi_evict_cb(_ctx: *mut c_void) -> bool {
    let Some(set) = SETS.with(|sets| sets.borrow_mut().evict_one()) else { return false };
    unsafe { crate::bm25::sift_cache_delete_context(set.cx.as_ptr()) };
    true
}
pub unsafe fn sift_semi_cache_get(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: Option<&sift_abi::HostSnap>,
    into: Option<&sift_abi::HostMemCtx>,
    set: &mut *mut i64,
    nset: &mut c_int,
) -> bool {
    let mut xmax = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return false;
        }
        let quals = sift_pg_base::cstr::cstr_bytes(quals);
        let sees_same = |set: &CachedSet| {
            crate::bm25::sift_snap_vis_equal(&set.vis, snapshot.map_or(ptr::null_mut(), |r| r.as_ptr()))
        };
        let key = SemiKey::new(dim, attno, quals, xmax);
        let tick = pg_cache_tick();
        let found = SETS.with(|sets| {
            let mut sets = sets.borrow_mut();
            let set = sets.find(&key, Some(tick), sees_same)?;
            let values = set.values.as_ref();
            let copy = if values.is_empty() {
                Ok(ptr::null_mut())
            } else {
                pg_alloc_res::<i64>(into, core::mem::size_of_val(values), false, false).map(|raw| {
                    sift_pg_base::guard::write_slice(raw, values);
                    raw
                })
            };
            Some((values.len(), copy))
        });
        let Some((n, copy)) = found else {
            return false;
        };
        pg_misc_stat_inc(0);
        *nset = n as c_int;
        *set = unwrap_or_raise(copy);
        true
    }
}
pub unsafe fn sift_semi_cache_put(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: Option<&sift_abi::HostSnap>,
    set: *const i64,
    nset: c_int,
) {
    let mut xmax: u64 = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return;
        }
        let xbytes = crate::bm25::sift_snap_vis_bytes(snapshot.map_or(ptr::null_mut(), |r| r.as_ptr()));
        let quals = sift_pg_base::cstr::cstr_bytes(quals);
        let sees_same = |set: &CachedSet| {
            crate::bm25::sift_snap_vis_equal(&set.vis, snapshot.map_or(ptr::null_mut(), |r| r.as_ptr()))
        };
        let need = quals.len() + 1 + (nset.max(0) as usize) * size_of::<i64>() + xbytes;
        if !SEMI_REG.load(Ordering::Relaxed) {
            pg_cache_register_extra(1, c"bm25_semi_sets".as_ptr(), semi_oldest_cb, semi_evict_cb, None, None);
            SEMI_REG.store(true, Ordering::Relaxed);
        }
        if !crate::bm25::sift_cache_room(need + 1024)
            || SETS
                .with(|sets| sets.borrow_mut().find(&SemiKey::new(dim, attno, quals, xmax), None, sees_same).is_some())
        {
            return;
        }
        let cx = crate::bm25::sift_cache_create_context_in(pg_mcxt_current(), c"sift cache semi set".as_ptr());
        let Some(context) = NonNull::new(cx) else {
            return;
        };
        let vis = pg_semi_vis_copy(snapshot, &*cx, xbytes);
        let mut copy: *mut i64 = ptr::null_mut();
        if nset > 0 {
            let bytes = (nset as usize) * size_of::<i64>();
            let raw = unwrap_or_raise(pg_alloc_res::<i64>(cx.as_ref(), bytes, false, false));
            sift_pg_base::guard::copy_opt(set, raw, nset.max(0) as usize);
            copy = raw;
        }
        let values =
            NonNull::slice_from_raw_parts(NonNull::new(copy).unwrap_or_else(NonNull::dangling), nset.max(0) as usize);
        let slot = SemiSlot {
            key: SemiKey::new(dim, attno, quals, xmax),
            value: CachedSet { cx: context, vis, values },
            used: pg_cache_tick(),
        };
        let mut place = SETS.with(|sets| sets.borrow_mut().insert(slot));
        if let Err(slot) = place {
            semi_evict_cb(ptr::null_mut());
            place = SETS.with(|sets| sets.borrow_mut().insert(slot));
        }
        crate::bm25::sift_cache_adopt(cx);
        if place.is_err() || !crate::bm25::sift_cache_commit() {
            if let Ok(at) = place {
                SETS.with(|sets| sets.borrow_mut().clear_slot(at));
            }
            crate::bm25::sift_cache_delete_context(cx);
        }
    }
}
/* =========================================================================
 * 5. Segment byte cache & docdir (`bm25/tbc_pg_host.c` part 3)
 * ========================================================================= */
static SEGCACHE_CX: AtomicPtr<c_void> = AtomicPtr::new(ptr::null_mut());
unsafe extern "C" fn seg_unpin_void(handle_ptr: *mut c_void) {
    let h = handle_ptr as usize as u64;
    unsafe {
        if let Some(obj) = SEGMENTS.with(|cache| cache.borrow_mut().unpin(h, pg_cache_tick())) {
            pg_cache_free(obj);
        }
    }
}
unsafe extern "C" fn seg_oldest_cb(_ctx: *mut c_void) -> u64 {
    SEGMENTS.with(|cache| cache.borrow().oldest())
}
unsafe extern "C" fn seg_evict_cb(_ctx: *mut c_void) -> bool {
    let Some(obj) = SEGMENTS.with(|cache| cache.borrow_mut().evict_one()) else { return false };
    unsafe {
        pg_cache_free(obj);
        pg_misc_stat_inc(1);
    }
    true
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_can_keep(size: usize) -> bool {
    size <= { pg_cache_limit_bytes() } / 4
}
fn seg_key(file: RelFileLocator, sr: &CSiftStreamReader, kind: c_int, id: u64, size: usize) -> SegKey {
    SegKey { file, generation: sr.seg_gen, id, size, kind }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_get(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
    mcxt: *mut sift_abi::HostMemCtx,
    obj: *mut *mut c_void,
    handle: *mut *mut c_void,
) -> bool {
    unsafe {
        let sr = &*sr;
        *handle = ptr::null_mut();
        if sift_segcache_can_keep(size) {
            let mut scx = SEGCACHE_CX.load(Ordering::Relaxed);
            if scx.is_null() {
                scx = crate::bm25::sift_cache_create_context(c"sift cache segments".as_ptr()).cast();
                pg_cache_register_extra(2, c"bm25_segcache".as_ptr(), seg_oldest_cb, seg_evict_cb, None, None);
                SEGCACHE_CX.store(scx, Ordering::Relaxed);
            }
            let key = seg_key(*pg_rel_locator(&*sr.index).cast(), sr, kind, id, size);
            let mut pinned = SEGMENTS.with(|cache| cache.borrow_mut().lookup_pin(&key, pg_cache_tick()));
            if pinned.is_none() && crate::bm25::sift_cache_room(size) {
                let fresh = pg_cache_alloc_aligned_no_oom(&*scx.cast::<sift_abi::HostMemCtx>(), size, SIFT_SIMD_ALIGN);
                if let Some(raw) = NonNull::new(fresh) {
                    let bytes = SegmentBytes(NonNull::slice_from_raw_parts(raw.cast(), size));
                    let new = SEGMENTS.with(|cache| cache.borrow_mut().insert_pin(key, bytes, pg_cache_tick()));
                    if crate::bm25::sift_cache_commit() {
                        pinned = Some(new);
                    } else if let Some(unused) = SEGMENTS.with(|cache| cache.borrow_mut().abort_new(new.handle)) {
                        pg_cache_free(unused);
                    }
                }
            }
            if let Some(pinned) = pinned {
                let at = core::ptr::with_exposed_provenance_mut(pinned.handle as usize);
                rs_register_drop(mcxt, at, seg_unpin_void);
                *obj = SEGMENTS
                    .with(|cache| cache.borrow().object(pinned).map_or(ptr::null_mut(), |s| s.0.as_ptr().cast()));
                *handle = at;
                return pinned.ready;
            }
        }
        pg_misc_stat_inc(2);
        let raw = unwrap_or_raise(alloc_aligned::<u8>(mcxt.as_ref(), size, SIFT_SIMD_ALIGN, false));
        *obj = raw.cast();
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_has(sr: *const CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
    unsafe {
        let sr = &*sr;
        SEGMENTS.with(|cache| cache.borrow().has(&seg_key(*pg_rel_locator(&*sr.index).cast(), sr, kind, id, size)))
    }
}
pub unsafe fn sift_segcache_drop_file(loc: *const CRelFileLocator) {
    unsafe {
        for unused in SEGMENTS.with(|cache| cache.borrow_mut().drop_file(*loc.cast())) {
            pg_cache_free(unused);
        }
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_ready(handle: *mut c_void) {
    if !handle.is_null() {
        SEGMENTS.with(|cache| cache.borrow_mut().ready(handle as usize as u64));
    }
}
#[cfg(feature = "testing")]
pub fn sift_segcache_bytes() -> usize {
    SEGMENTS.with(|cache| cache.borrow().bytes())
}
