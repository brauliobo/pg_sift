use crate::consts::SIFT_SIMD_ALIGN;
use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_tick, pg_rel_locator};
use crate::host::{alloc_aligned, pg_mcxt_current, rs_register_drop, unwrap_or_raise};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::requests::Request;
use crate::rank_abi::CSiftParHit;
use crate::runs::RunSpool;
use crate::seg_abi::CSiftStreamReader;
use core::cell::RefCell;
use core::ffi::{c_int, c_void};
use core::ptr;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicPtr, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
use sift_pg_base::abi::engine::SiftSnapVisKey;
use sift_pg_base::pg::{McxtOps, McxtRef, PgSlice};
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
    InOrder { spool: RunSpool, remaining: u64 },
    Failed,
}
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
use sift_pg_sys::pg::MCXT_ALLOC_NO_OOM;
#[inline]
unsafe fn pg_cache_free(buf: SegmentBytes) {
    unsafe { crate::bm25::sift_cache_free(buf.0.as_ptr().cast()) }
}
use crate::caches_api::CacheRegistration;
#[inline]
unsafe fn pg_cache_alloc_aligned_no_oom(cx: McxtRef<'_>, size: usize, align: usize) -> Option<SegmentBytes> {
    let raw = unsafe {
        crate::pg::server::MemoryContextAllocAligned(cx.as_ptr(), size, align, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM)
    };
    Some(SegmentBytes(NonNull::slice_from_raw_parts(NonNull::new(raw)?.cast(), size)))
}
#[inline]
unsafe fn pg_semi_snapshot_ok(snap: &sift_abi::HostSnap, xmax_out: &mut u64) -> bool {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 1;
    a.context = snap.as_ptr().cast();
    let a = unwrap_or_raise(unsafe { a.invoke() });
    *xmax_out = a.value;
    a.success
}
// The adopted context owns the visibility XIDs and values until eviction.
struct CachedSet {
    cx: McxtRef<'static>,
    vis: SiftSnapVisKey,
    values: PgSlice<'static, i64>,
}
// Only a pinned entry exposes the buffer. Eviction transfers it to pg_cache_free.
struct SegmentBytes(NonNull<[core::mem::MaybeUninit<u8>]>);
sift_pg_base::pg_backend_local! {
    static SETS: RefCell<SemiCache<CachedSet>> = RefCell::default();
    static SEGMENTS: RefCell<SegCacheState<SegmentBytes>> = RefCell::default();
}
unsafe fn pg_semi_vis_copy(snap: &sift_abi::HostSnap, cx: McxtRef<'_>, xbytes: usize) -> SiftSnapVisKey {
    unsafe {
        let xids = unwrap_or_raise(cx.alloc_zeroed_slice::<u32>(xbytes / size_of::<u32>()));
        crate::bm25::sift_snap_vis_copy(snap, xids)
    }
}
#[inline]
pub(crate) fn pg_misc_stat_inc(kind: c_int) {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 2;
    a.kind = i64::from(kind);
    unwrap_or_raise(unsafe { a.invoke() });
}
/* =========================================================================
 * 3. HitSpill (`bm25/tbc_pg_host.c` part 1)
 * ========================================================================= */
/// # Safety
/// The context must outlive the spill.
pub(crate) unsafe fn hitspill_begin(
    mcxt: McxtRef<'_>,
    work_mem_kb: c_int,
    ordered: bool,
) -> Result<HitSpill, SiftError> {
    // SAFETY: the caller's.
    let cx = unsafe { McxtRef::<'static>::from_raw(mcxt.as_ptr()) };
    let hits = if ordered {
        // SAFETY: the spool belongs to this value until the end.
        let spool = cx.switch(|| unsafe { RunSpool::local((work_mem_kb.max(0) as usize) * 1024) })?;
        Hits::InOrder { spool, remaining: 0 }
    } else {
        Hits::Unsorted(ByteSort::begin(work_mem_kb, Reads::Once, cx)?)
    };
    Ok(HitSpill { hits })
}
impl HitSpill {
    pub(crate) fn put(&mut self, key: u64, root: u64, score: f32) -> Result<(), SiftError> {
        let hit = hit_to_bytes(key, root, score);
        match &mut self.hits {
            Hits::Unsorted(sort) => sort.put(&hit)?,
            Hits::InOrder { spool, remaining } => {
                spool.write(&hit)?;
                *remaining += 1;
            }
            Hits::Sorted(_) | Hits::Failed => {
                return Err(SiftError::invariant("sift: hits are added after their sort"));
            }
        }
        Ok(())
    }
    pub(crate) fn finish(&mut self) -> Result<(), SiftError> {
        self.hits = match core::mem::replace(&mut self.hits, Hits::Failed) {
            Hits::Unsorted(sort) => Hits::Sorted(sort.finish()?),
            Hits::InOrder { spool, remaining } => {
                let rewound = spool.rewind();
                self.hits = Hits::InOrder { spool, remaining };
                return rewound;
            }
            hits => hits,
        };
        Ok(())
    }
    /// The next key, root and score.
    pub(crate) fn next(&mut self) -> Result<Option<CSiftParHit>, SiftError> {
        let mut hit = [0u8; HIT_BYTES];
        match &mut self.hits {
            Hits::Sorted(sort) => match sort.next()? {
                Some(bytes) => hit.copy_from_slice(bytes),
                None => return Ok(None),
            },
            Hits::InOrder { spool, remaining } if *remaining > 0 => {
                spool.read(&mut hit)?;
                *remaining -= 1;
            }
            _ => return Ok(None),
        }
        let (key, root, score) = hit_from_bytes(&hit);
        Ok(Some(CSiftParHit { key, root, score }))
    }
}
unsafe extern "C" fn semi_oldest_cb(_ctx: *mut c_void) -> u64 {
    SETS.with(|sets| sets.borrow().oldest())
}
unsafe extern "C" fn semi_evict_cb(_ctx: *mut c_void) -> bool {
    let Some(set) = SETS.with(|sets| sets.borrow_mut().evict_one()) else { return false };
    let cx = set.cx.as_ptr();
    drop(set);
    unsafe { crate::bm25::sift_cache_delete_context(cx) };
    true
}
pub(crate) unsafe fn sift_semi_cache_get<'a>(
    dim: u32,
    attno: i16,
    quals: &[u8],
    snapshot: &sift_abi::HostSnap,
    into: McxtRef<'a>,
) -> Result<Option<PgSlice<'a, i64>>, SiftError> {
    let mut xmax = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return Ok(None);
        }
        let sees_same = |set: &CachedSet| crate::bm25::sift_snap_vis_equal(&set.vis, snapshot);
        let key = SemiKey::new(dim, attno, quals, xmax);
        let tick = pg_cache_tick();
        let found = SETS
            .with(|sets| {
                let mut sets = sets.borrow_mut();
                let set = sets.find(&key, Some(tick), sees_same)?;
                Some(into.copy_slice(&set.values))
            })
            .transpose()?;
        if found.is_some() {
            pg_misc_stat_inc(0);
        }
        Ok(found)
    }
}
pub(crate) unsafe fn sift_semi_cache_put(
    dim: u32,
    attno: i16,
    quals: &[u8],
    snapshot: &sift_abi::HostSnap,
    set: &[i64],
) {
    let mut xmax = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return;
        }
        let xbytes = crate::bm25::sift_snap_vis_bytes(snapshot);
        let sees_same = |set: &CachedSet| crate::bm25::sift_snap_vis_equal(&set.vis, snapshot);
        let need = quals.len() + 1 + size_of_val(set) + xbytes;
        static KIND: CacheRegistration = CacheRegistration::new(
            c"bm25_semi_sets",
            crate::caches_api::CacheCallbacks {
                oldest: semi_oldest_cb,
                evict_one: semi_evict_cb,
                evict_all: None,
                bytes: None,
            },
        );
        KIND.register();
        if !crate::bm25::sift_cache_room(need + 1024)
            || SETS
                .with(|sets| sets.borrow_mut().find(&SemiKey::new(dim, attno, quals, xmax), None, sees_same).is_some())
        {
            return;
        }
        let cx = crate::bm25::sift_cache_create_context_in(pg_mcxt_current(), c"sift cache semi set".as_ptr());
        let Some(context) = cx.as_ref() else { return };
        let vis = pg_semi_vis_copy(snapshot, context, xbytes);
        let values = unwrap_or_raise(context.copy_slice(set));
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
            match place {
                Ok(at) => SETS.with(|sets| sets.borrow_mut().clear_slot(at)),
                Err(slot) => drop(slot),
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
                static KIND: CacheRegistration = CacheRegistration::new(
                    c"bm25_segcache",
                    crate::caches_api::CacheCallbacks {
                        oldest: seg_oldest_cb,
                        evict_one: seg_evict_cb,
                        evict_all: None,
                        bytes: None,
                    },
                );
                KIND.register();
                SEGCACHE_CX.store(scx, Ordering::Relaxed);
            }
            let key = seg_key(*core::ptr::from_ref(pg_rel_locator(&*sr.index)).cast(), sr, kind, id, size);
            let mut pinned = SEGMENTS.with(|cache| cache.borrow_mut().lookup_pin(&key, pg_cache_tick()));
            if pinned.is_none() && crate::bm25::sift_cache_room(size) {
                let fresh = pg_cache_alloc_aligned_no_oom(&*scx.cast::<sift_abi::HostMemCtx>(), size, SIFT_SIMD_ALIGN);
                if let Some(bytes) = fresh {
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
        let raw =
            unwrap_or_raise(alloc_aligned::<u8>(mcxt.as_ref(), size, SIFT_SIMD_ALIGN, false)).as_mut_ptr().cast::<u8>();
        *obj = raw.cast();
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_has(sr: *const CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
    unsafe {
        let sr = &*sr;
        SEGMENTS.with(|cache| {
            cache.borrow().has(&seg_key(*core::ptr::from_ref(pg_rel_locator(&*sr.index)).cast(), sr, kind, id, size))
        })
    }
}
pub unsafe fn sift_segcache_drop_file(loc: &CRelFileLocator) {
    unsafe {
        for unused in SEGMENTS
            .with(|cache| cache.borrow_mut().drop_file(RelFileLocator::new(loc.spc_oid, loc.db_oid, loc.rel_number)))
        {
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
