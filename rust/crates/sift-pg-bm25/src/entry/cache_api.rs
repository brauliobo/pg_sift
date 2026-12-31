use crate::dispatch::io::{pg_cache_limit_bytes, pg_cache_tick, pg_rel_locator};
use crate::host::{
    alloc_aligned, alloc_typed, pg_alloc_res, pg_mcxt_current, pg_pfree, pg_spool_close, rs_register_drop,
    spool_budget, spool_read, spool_rewind, spool_write, unwrap_or_raise,
};
use crate::index_access::byte_sort::{ByteSort, Reads, SortedBytes};
use crate::index_access::requests::Request;
use crate::seg_abi::CSiftStreamReader;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use sift_abi::ffi::CRelFileLocator;
use sift_host::SiftError;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[cfg(feature = "testing")]
use sift_pg_core::sys::shm::bm25_cache::sift_rs_segcache_bytes;
use sift_pg_core::sys::shm::bm25_cache::{
    CSemiSlot, SiftRsSegcacheLookupPinArgs, SiftRsSemiFindArgs, sift_rs_hitspill_decode, sift_rs_hitspill_encode,
    sift_rs_segcache_abort_new, sift_rs_segcache_drop_file, sift_rs_segcache_evict_one, sift_rs_segcache_has,
    sift_rs_segcache_insert_pin, sift_rs_segcache_lookup_pin, sift_rs_segcache_oldest, sift_rs_segcache_ready,
    sift_rs_segcache_unpin, sift_rs_semi_clear_slot, sift_rs_semi_evict_one, sift_rs_semi_find, sift_rs_semi_insert,
    sift_rs_semi_oldest,
};
const HIT_BYTES: usize = 20;
use crate::consts::SIFT_SIMD_ALIGN;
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
unsafe fn memory_context_alloc_aligned(
    context: *mut sift_abi::HostMemCtx,
    size: usize,
    alignto: usize,
    flags: c_int,
) -> *mut u8 {
    unsafe { crate::pg::server::MemoryContextAllocAligned(context, size, alignto, flags) }
}
use sift_pg_base::abi::consts::MCXT_ALLOC_HUGE;
const MCXT_ALLOC_NO_OOM: c_int = 0x02;
#[inline]
unsafe fn pg_cache_free(ptr: *mut c_void) {
    unsafe { crate::bm25::sift_cache_free(ptr) };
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
unsafe fn pg_cache_alloc_aligned_no_oom(cx: *mut sift_abi::HostMemCtx, size: usize, align: usize) -> *mut c_void {
    unsafe { memory_context_alloc_aligned(cx.cast(), size, align, MCXT_ALLOC_HUGE | MCXT_ALLOC_NO_OOM).cast() }
}
#[inline]
unsafe fn pg_semi_snapshot_ok(snap: *mut sift_abi::HostSnap, xmax_out: &mut u64) -> bool {
    let mut a = crate::index_access::requests::CacheAction::default();
    a.action = 1;
    a.context = snap.cast();
    let _ = unsafe { a.call(ptr::null_mut()) };
    *xmax_out = a.value;
    a.success
}
unsafe fn pg_semi_vis_eq(vis: *const c_void, snap: *mut sift_abi::HostSnap) -> bool {
    unsafe { crate::bm25::sift_snap_vis_equal(vis.cast(), snap) }
}
#[inline]
unsafe fn pg_semi_vis_copy(snap: *mut sift_abi::HostSnap, cx: *mut sift_abi::HostMemCtx, xbytes: usize) -> *mut c_void {
    unsafe {
        let vis =
            crate::pg::server::MemoryContextAlloc(cx.cast(), size_of::<sift_pg_base::abi::engine::SiftSnapVisKey>())
                .cast::<sift_pg_base::abi::engine::SiftSnapVisKey>();
        let xids = if xbytes > 0 {
            crate::pg::server::MemoryContextAlloc(cx.cast(), xbytes).cast::<u32>()
        } else {
            ptr::null_mut()
        };
        *vis = crate::bm25::sift_snap_vis_copy(snap, xids);
        vis.cast()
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
    mcxt: *mut sift_abi::HostMemCtx,
    work_mem_kb: c_int,
    ordered: bool,
) -> Result<*mut HitSpill, SiftError> {
    // SAFETY: the caller's.
    let cx = unsafe { McxtRef::<'static>::from_raw(mcxt) };
    let hits = if ordered {
        // SAFETY: the spool belongs to this value until the end.
        let spool = cx.switch(|| unsafe { spool_budget((work_mem_kb.max(0) as usize) * 1024) })?;
        Hits::InOrder { spool, remaining: 0 }
    } else {
        Hits::Unsorted(ByteSort::begin(work_mem_kb, Reads::Once, cx)?)
    };
    // SAFETY: the new chunk has room for the value.
    unsafe {
        let spill = alloc_typed::<HitSpill>(mcxt, 1, false, false)?;
        spill.write(HitSpill { hits });
        Ok(spill)
    }
}
impl HitSpill {
    fn put(&mut self, key: u64, root: u64, score: f32) -> Result<(), SiftError> {
        let mut hit = [0u8; HIT_BYTES];
        // SAFETY: the buffer has the size of a hit.
        unsafe { sift_rs_hitspill_encode(key, root, score, hit.as_mut_ptr()) };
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
        let (mut key, mut root, mut score) = (0, 0, 0.0);
        // SAFETY: the buffer has the size of a hit.
        unsafe { sift_rs_hitspill_decode(hit.as_ptr(), &raw mut key, &raw mut root, &raw mut score) };
        Ok(Some((key, root, score)))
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
        if !key.is_null() {
            *key = hit.0;
        }
        (*root, *score) = (hit.1, hit.2);
    }
    Ok(true)
}
pub(crate) unsafe fn sift_hitspill_begin(
    mcxt: *mut sift_abi::HostMemCtx,
    work_mem_kb: c_int,
    ordered: bool,
) -> *mut HitSpill {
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
    sift_rs_semi_oldest()
}
unsafe extern "C" fn semi_evict_cb(_ctx: *mut c_void) -> bool {
    let cx = sift_rs_semi_evict_one();
    if cx.is_null() {
        return false;
    }
    unsafe { crate::bm25::sift_cache_delete_context(cx.cast()) };
    true
}
pub unsafe fn sift_semi_cache_get(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: *mut sift_abi::HostSnap,
    into: *mut sift_abi::HostMemCtx,
    set: &mut *mut i64,
    nset: &mut c_int,
) -> bool {
    let (mut xmax, mut src) = (0u64, ptr::null());
    let mut n: c_int = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax)
            || !sift_rs_semi_find(SiftRsSemiFindArgs {
                dim,
                attno,
                quals,
                xmax,
                snap: snapshot,
                vis_eq: pg_semi_vis_eq,
                tick: pg_cache_tick(),
                out_set: &mut src,
                out_nset: &mut n,
            })
        {
            return false;
        }
        pg_misc_stat_inc(0);
        *nset = n;
        *set = ptr::null_mut();
        if n > 0 {
            let bytes = (n as usize) * size_of::<i64>();
            let raw = unwrap_or_raise(pg_alloc_res::<i64>(into, bytes, false, false));
            sift_pg_base::guard::copy_opt(src, raw, n.max(0) as usize);
            *set = raw;
        }
        true
    }
}
pub unsafe fn sift_semi_cache_put(
    dim: u32,
    attno: i16,
    quals: *const c_char,
    snapshot: *mut sift_abi::HostSnap,
    set: *const i64,
    nset: c_int,
) {
    let mut xmax: u64 = 0;
    unsafe {
        if !pg_semi_snapshot_ok(snapshot, &mut xmax) {
            return;
        }
        let xbytes = crate::bm25::sift_snap_vis_bytes(snapshot);
        let qlen = sift_pg_base::cstr::cstr_bytes(quals).len();
        let need = qlen + 1 + (nset.max(0) as usize) * size_of::<i64>() + xbytes;
        if !SEMI_REG.load(Ordering::Relaxed) {
            pg_cache_register_extra(1, c"bm25_semi_sets".as_ptr(), semi_oldest_cb, semi_evict_cb, None, None);
            SEMI_REG.store(true, Ordering::Relaxed);
        }
        if !crate::bm25::sift_cache_room(need + 1024)
            || sift_rs_semi_find(SiftRsSemiFindArgs {
                dim,
                attno,
                quals,
                xmax,
                snap: snapshot,
                vis_eq: pg_semi_vis_eq,
                tick: 0,
                out_set: ptr::null_mut(),
                out_nset: ptr::null_mut(),
            })
        {
            return;
        }
        let cx = crate::bm25::sift_cache_create_context_in(pg_mcxt_current(), c"sift cache semi set".as_ptr());
        let vis = pg_semi_vis_copy(snapshot, cx, xbytes);
        let mut copy: *mut i64 = ptr::null_mut();
        if nset > 0 {
            let bytes = (nset as usize) * size_of::<i64>();
            let raw = unwrap_or_raise(pg_alloc_res::<i64>(cx, bytes, false, false));
            sift_pg_base::guard::copy_opt(set, raw, nset.max(0) as usize);
            copy = raw;
        }
        let slot = CSemiSlot {
            cx: cx.cast(),
            dim,
            attno,
            _pad: 0,
            quals: crate::pg::externs::MemoryContextStrdup(cx, quals),
            xmax,
            vis,
            nset,
            _pad2: 0,
            set: copy,
            used: pg_cache_tick(),
        };
        let mut idx = sift_rs_semi_insert(&slot);
        if idx < 0 {
            let _ = semi_evict_cb(ptr::null_mut());
            idx = sift_rs_semi_insert(&slot);
        }
        crate::bm25::sift_cache_adopt(cx);
        if idx < 0 || !crate::bm25::sift_cache_commit() {
            if idx >= 0 {
                sift_rs_semi_clear_slot(idx);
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
        let obj = sift_rs_segcache_unpin(h, pg_cache_tick());
        if !obj.is_null() {
            pg_cache_free(obj);
        }
    }
}
unsafe extern "C" fn seg_oldest_cb(_ctx: *mut c_void) -> u64 {
    sift_rs_segcache_oldest()
}
unsafe extern "C" fn seg_evict_cb(_ctx: *mut c_void) -> bool {
    let obj = sift_rs_segcache_evict_one();
    if obj.is_null() {
        return false;
    }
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
            let loc = pg_rel_locator(sr.index).cast();
            let mut ready = false;
            let mut o = ptr::null_mut();
            let mut h = sift_rs_segcache_lookup_pin(SiftRsSegcacheLookupPinArgs {
                loc,
                generation: sr.seg_gen,
                id,
                size,
                kind,
                tick: pg_cache_tick(),
                out_obj: &mut o,
                out_ready: &mut ready,
            });
            if h == 0 && crate::bm25::sift_cache_room(size) {
                o = pg_cache_alloc_aligned_no_oom(scx.cast(), size, SIFT_SIMD_ALIGN);
                if !o.is_null() {
                    h = sift_rs_segcache_insert_pin(loc, sr.seg_gen, id, size, kind, o, pg_cache_tick());
                    if !crate::bm25::sift_cache_commit() {
                        let d = sift_rs_segcache_abort_new(h);
                        if !d.is_null() {
                            pg_cache_free(d);
                        }
                        h = 0;
                    }
                }
            }
            if h != 0 {
                rs_register_drop(mcxt, core::ptr::with_exposed_provenance_mut(h as usize), seg_unpin_void);
                *obj = o;
                *handle = core::ptr::with_exposed_provenance_mut(h as usize);
                return ready;
            }
        }
        pg_misc_stat_inc(2);
        let raw = unwrap_or_raise(alloc_aligned::<u8>(mcxt, size, SIFT_SIMD_ALIGN, false));
        *obj = raw.cast();
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_segcache_has(sr: *const CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
    unsafe {
        let sr = &*sr;
        sift_rs_segcache_has(pg_rel_locator(sr.index).cast(), sr.seg_gen, id, size, kind)
    }
}
pub unsafe fn sift_segcache_drop_file(loc: *const CRelFileLocator) {
    unsafe { sift_rs_segcache_drop_file(loc.cast(), pg_cache_free) };
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_segcache_ready(handle: *mut c_void) {
    if !handle.is_null() {
        sift_rs_segcache_ready(handle as usize as u64);
    }
}
#[cfg(feature = "testing")]
pub fn sift_segcache_bytes() -> usize {
    sift_rs_segcache_bytes()
}
