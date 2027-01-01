#[cfg(not(feature = "host-pg"))]
use crate::SiftAnalyzerConfig;
use crate::SiftSegEntry;
#[cfg(feature = "host-pg")]
use crate::bm25::{
    sift_live_copy, sift_live_dirty, sift_live_ndead, sift_live2_bounds_header, sift_live2_bounds_read,
    sift_live2_dead, sift_live2_dead_all, sift_live2_dead_fields, sift_live2_dirty, sift_live2_header,
    sift_live2_region, sift_live2_set_bounds, sift_live2_set_dead, sift_live2_write,
};
use crate::bmw128::SiftLive2BoundEntryC;
use crate::runs::RunSpool;

use crate::dispatch::host_try;
use crate::host::unwrap_or_raise;
use crate::livebounds_api::CSiftLive2BoundsHdr;
use crate::seg_abi::{CSiftLive, CSiftLive2HeaderData, CSiftSegment, CSiftStreamReader, SIFT_MAX_FIELDS};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
#[cfg(feature = "host-pg")]
use sift_f1_store::live::SiftLive2BoundsHdrC;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg_leaf;
sift_pg_base::pg_extern! {
    pub(crate) fn bm25_budget_check(bytes: usize, limit_kb: c_int, what: *const c_char, guc: *const c_char, hint: *const c_char);
}
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_host_cache_lock();
    fn sift_host_cache_unlock();
    #[link_name = "sift_live_write"]
    fn embed_live_write(
        wt: *mut sift_abi::HostWriteTarget,
        seg_gen: u64,
        nsb: u32,
        nbits: u64,
        first: *mut u32,
        npages: *mut u32,
    );
    #[link_name = "sift_live2_write"]
    fn embed_live2_write(
        wt: *mut sift_abi::HostWriteTarget,
        seg_gen: u64,
        nsb: u32,
        nslots: u32,
        reg: *mut c_void,
        rows: *mut c_void,
        fields: bool,
        first: *mut u32,
        npages: *mut u32,
    );
    #[link_name = "sift_live_dirty"]
    fn embed_live_dirty(l: *const CSiftLive, out: *mut u8);
    #[link_name = "sift_live_copy"]
    fn embed_live_copy(l: *const CSiftLive, off: u64, len: usize, out: *mut u8);
    #[link_name = "sift_live_ndead"]
    fn embed_live_ndead(l: *const CSiftLive) -> u32;
    #[link_name = "sift_live2_header"]
    fn embed_live2_header(l: *const CSiftLive, h: *mut CSiftLive2HeaderData);
    #[link_name = "sift_live2_dirty"]
    fn embed_live2_dirty(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u8);
    #[link_name = "sift_live2_region"]
    fn embed_live2_region(l: *const CSiftLive, h: *const CSiftLive2HeaderData, sbidx: u32, len: *mut u64) -> u64;
    #[link_name = "sift_live2_dead"]
    fn embed_live2_dead(l: *const CSiftLive, h: *const CSiftLive2HeaderData, slot: u32) -> u32;
    #[link_name = "sift_live2_set_dead"]
    fn embed_live2_set_dead(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        slot: u32,
        nslots: u32,
        dead: *const u32,
    );
    #[link_name = "sift_live2_bounds_read"]
    fn embed_live2_bounds_read(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        out: *mut *mut c_void,
        mcxt: *mut sift_abi::HostMemCtx,
    ) -> u32;
    #[link_name = "sift_live2_bounds_header"]
    fn embed_live2_bounds_header(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        bh: *mut CSiftLive2BoundsHdr,
    ) -> bool;
    #[link_name = "sift_live2_set_bounds"]
    fn embed_live2_set_bounds(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        entries: *const SiftLive2BoundEntryC,
        nout: u32,
        ndead: u32,
    );
    #[link_name = "sift_live2_dead_fields"]
    fn embed_live2_dead_fields(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u64) -> bool;
    #[link_name = "sift_live2_dead_all"]
    fn embed_live2_dead_all(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u32);
    #[link_name = "sift_segcache_has"]
    fn embed_segcache_has(sr: *const CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool;
    #[link_name = "sift_segcache_ready"]
    fn embed_segcache_ready(handle: *mut c_void);
    #[link_name = "sift_segcache_can_keep"]
    fn embed_segcache_can_keep(bytes: usize) -> bool;
    #[link_name = "sift_segcache_get"]
    fn embed_segcache_get(
        sr: *const CSiftStreamReader,
        kind: c_int,
        id: u64,
        size: usize,
        mcxt: *mut sift_abi::HostMemCtx,
        obj: *mut *mut c_void,
        handle: *mut *mut c_void,
    ) -> bool;
    #[link_name = "sift_analyzer_config_from_index"]
    fn embed_analyzer_config_from_index(index: *mut HostRel, cfg: *mut SiftAnalyzerConfig);
}
/* ---- Liveness (direct under pg_try) ---- */
/// `out` as a pointer, for a host call that writes `need` values.
#[cfg(not(feature = "host-pg"))]
fn room<T>(out: &mut [T], need: u32) -> *mut T {
    assert!(out.len() >= need as usize, "short liveness buffer");
    out.as_mut_ptr()
}
crate::dispatch::bm25_dual_try! {
    safe seg_live_ndead(l: &CSiftLive) -> u64
        => pg: u64::from(sift_live_ndead(&*ptr::from_ref(l).cast()));
           embed: u64::from(embed_live_ndead(l));
    safe seg_live_dirty(l: &CSiftLive, out: &mut [u8]) -> ()
        => pg: sift_live_dirty(&*ptr::from_ref(l).cast(), out);
           embed: embed_live_dirty(l, room(out, l.nsb.div_ceil(8)));
    safe seg_live_copy(l: &CSiftLive, off: u64, out: &mut [u8]) -> ()
        => pg: sift_live_copy(&*ptr::from_ref(l).cast(), off, out);
           embed: embed_live_copy(l, off, out.len(), out.as_mut_ptr());
    safe seg_live2_header(l: &CSiftLive) -> CSiftLive2HeaderData
        => pg: *ptr::from_ref(&sift_live2_header(&*ptr::from_ref(l).cast())).cast::<CSiftLive2HeaderData>();
           embed: { let mut h = CSiftLive2HeaderData::default(); embed_live2_header(l, &raw mut h); h };
    safe seg_live2_dirty(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u8]) -> ()
        => pg: sift_live2_dirty(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), out);
           embed: embed_live2_dirty(l, h, room(out, h.nsb.div_ceil(8)));
    safe seg_live2_region(l: &CSiftLive, h: &CSiftLive2HeaderData, sbidx: u32) -> (u64, u64)
        => pg: { let range = sift_live2_region(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), sbidx); (range.start, range.end - range.start) };
           embed: { let mut n = 0; (embed_live2_region(l, h, sbidx, &raw mut n), n) };
    safe seg_live2_dead(l: &CSiftLive, h: &CSiftLive2HeaderData, slot: u32) -> u32
        => pg: sift_live2_dead(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), slot);
           embed: embed_live2_dead(l, h, slot);
    safe seg_live2_set_dead(l: &CSiftLive, h: &CSiftLive2HeaderData, slot: u32, dead: &[u32]) -> ()
        => pg: sift_live2_set_dead(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), slot, dead);
           embed: embed_live2_set_dead(l, h, slot, dead.len() as u32, dead.as_ptr());
    safe pg_live2_dead_all(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u32]) -> ()
        => pg: sift_live2_dead_all(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), out);
           embed: embed_live2_dead_all(l, h, room(out, h.nslots));
    safe pg_live2_dead_fields(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u64; SIFT_MAX_FIELDS]) -> bool
        => pg: sift_live2_dead_fields(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast()).map(|fields| *out = fields).is_some();
           embed: embed_live2_dead_fields(l, h, out.as_mut_ptr());
    safe pg_live2_bounds_header(l: &CSiftLive, h: &CSiftLive2HeaderData) -> Option<CSiftLive2BoundsHdr>
        => pg: sift_live2_bounds_header(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast()).map(|b: SiftLive2BoundsHdrC| *ptr::from_ref(&b).cast::<CSiftLive2BoundsHdr>());
           embed: { let mut b = CSiftLive2BoundsHdr::default(); embed_live2_bounds_header(l, h, &raw mut b).then_some(b) };
    safe pg_live2_set_bounds(l: &CSiftLive, h: &CSiftLive2HeaderData, entries: &[SiftLive2BoundEntryC], ndead: u32) -> ()
        => pg: sift_live2_set_bounds(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), opt_slice(entries.as_ptr().cast(), entries.len()), ndead);
           embed: embed_live2_set_bounds(l, h, entries.as_ptr(), entries.len() as u32, ndead);
}
// The callers of these keep the host handles that they pass open.
crate::dispatch::bm25_dual_try! {
    out seg_live_write(wt: *mut sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nbits: u64) -> (u32, u32)
        => pg: { let mut at = (0, 0); crate::bm25::sift_live_write(wt, seg_gen, nsb, nbits, &raw mut at.0, &raw mut at.1); at };
           embed: { let mut at = (0, 0); embed_live_write(wt, seg_gen, nsb, nbits, &raw mut at.0, &raw mut at.1); at };
    out seg_live2_write(wt: *mut sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nslots: u32, reg: RunSpool, rows: RunSpool, fields: bool) -> (u32, u32)
        => pg: { let mut at = (0, 0); sift_live2_write(wt, seg_gen, nsb, nslots, reg.into_raw().cast(), rows.into_raw().cast(), fields, &raw mut at.0, &raw mut at.1); at };
           embed: { let mut at = (0, 0); embed_live2_write(wt, seg_gen, nsb, nslots, reg.into_raw().cast(), rows.into_raw().cast(), fields, &raw mut at.0, &raw mut at.1); at };
    out pg_live2_bounds_read(l: &CSiftLive, h: &CSiftLive2HeaderData, mcxt: *mut sift_abi::HostMemCtx) -> (*mut c_void, u32)
        => pg: {
            let read = sift_live2_bounds_read(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast());
            let mut kept = ptr::null_mut();
            if !read.is_empty() {
                let bytes = read.as_flattened();
                kept = unwrap_or_raise(sift_pg_base::pg::mem::palloc_aligned_in_checked(mcxt, bytes.len(), 8, false));
                sift_pg_base::guard::write_slice(kept, bytes);
            }
            (kept.cast(), read.len() as u32)
        };
           embed: { let mut b = ptr::null_mut::<c_void>(); let n = embed_live2_bounds_read(l, h, &raw mut b, mcxt); (b, n) };
}
/* ---- Cache, docdir, segcache, dir, misc ---- */
/// A shared cache entry: whether it was there, the object and the pin to mark it ready.
#[derive(Default)]
pub(crate) struct Cached {
    pub hit: bool,
    pub obj: *mut c_void,
    pub handle: *mut c_void,
}
crate::dispatch::bm25_dual_try! {
    out pg_segcache_get_sr(sr: &mut CSiftStreamReader, kind: c_int, id: u64, size: usize, mcxt: *mut sift_abi::HostMemCtx) -> Cached
        => pg: { let mut c = Cached::default(); c.hit = crate::entry::cache_api::sift_segcache_get(sr, kind, id, size, mcxt, &raw mut c.obj, &raw mut c.handle); c };
           embed: { let mut c = Cached::default(); c.hit = embed_segcache_get(sr, kind, id, size, mcxt, &raw mut c.obj, &raw mut c.handle); c };
}
#[inline]
pub(crate) fn segcache_has(sr: &CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
    #[cfg(feature = "host-pg")]
    use crate::entry::cache_api::sift_segcache_has as has;
    #[cfg(not(feature = "host-pg"))]
    use embed_segcache_has as has;
    // SAFETY: the reader is live.
    unsafe { has(sr, kind, id, size) }
}
#[inline]
pub(crate) fn segcache_get(seg: &mut CSiftSegment, kind: c_int, id: u64, size: usize) -> Result<Cached, SiftError> {
    // SAFETY: the context of a segment is the one of its reader.
    unsafe { pg_segcache_get_sr(&mut seg.sr, kind, id, size, seg.mcxt) }
}
#[inline]
pub(crate) unsafe fn segcache_ready(handle: *mut c_void) {
    #[cfg(feature = "host-pg")]
    crate::entry::cache_api::sift_segcache_ready(handle);
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        embed_segcache_ready(handle)
    };
}
#[inline]
pub(crate) fn pg_segcache_can_keep(bytes: usize) -> bool {
    #[cfg(feature = "host-pg")]
    {
        crate::entry::cache_api::sift_segcache_can_keep(bytes)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_segcache_can_keep(bytes) }
    }
}
#[inline]
pub(crate) unsafe fn pg_rel_locator(rel: &HostRel) -> *const CRelFileLocator {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; i0: 7, p0: rel.as_ptr()).try_run()) }.p1.cast()
}
#[inline]
pub(crate) fn pg_cache_limit_bytes() -> usize {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).try_run()) }.u0 as usize
}
#[inline]
pub(crate) fn pg_cache_tick() -> u64 {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).try_run()) }.u1
}
#[inline]
pub(crate) fn pg_cache_stress() -> bool {
    unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).try_run()) }.b0
}
#[inline]
pub(crate) fn pg_cache_lock() {
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        sift_host_cache_lock()
    };
}
#[inline]
pub(crate) fn pg_cache_unlock() {
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        sift_host_cache_unlock()
    };
}
#[inline]
pub(crate) unsafe fn pg_cache_register(
    slot: c_int,
    name: *const c_char,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
) {
    unsafe {
        unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; i0: 10, i1: i64::from(slot), p0: name.cast_mut(), p1: oldest as *mut u8, p2: evict_one as *mut u8, p3: evict_all as *mut u8, p4: bytes as *mut u8)
        .try_run())
    };
}
/// # Safety
/// `snap` must be a directory snapshot that outlives the segments.
#[inline]
pub(crate) unsafe fn pg_dir_segs<'a>(snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot) -> &'a [SiftSegEntry] {
    // SAFETY: the caller upholds the contract.
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            crate::guard::opt_slice((*snap).segs_ptr().cast(), (*snap).nsegs.max(0) as usize)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let c = unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: snap.cast_mut()).try_run());
            crate::guard::opt_slice(c.p1.cast(), c.i1.max(0) as usize)
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::entry::misc_api::index_analyzer_config;

/// # Safety
/// `index` must be an index of the host.
#[cfg(not(feature = "host-pg"))]
pub(crate) unsafe fn index_analyzer_config(index: *mut HostRel) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut config = SiftAnalyzerConfig::default();
    // SAFETY: the host fills in the options of its index.
    unsafe { host_try(|| embed_analyzer_config_from_index(index, &raw mut config)) }?;
    Ok(config)
}
#[inline]
pub(crate) unsafe fn pg_dir_version(dir: *const c_void) -> u32 {
    #[cfg(feature = "host-pg")]
    {
        unsafe { (*dir.cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>()).version }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).try_run()) }.u0
            as u32
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_seg_index_nfields_pg(index: &HostRel) -> Result<c_int, SiftError> {
    unsafe { Ok(c_int::from(index_analyzer_config(index.as_ptr())?.nfields)) }
}
#[inline]
pub(crate) unsafe fn pg_budget_check_label(
    bytes: usize,
    limit_kb: c_int,
    what: *const c_char,
    guc: *const c_char,
) -> Result<(), SiftError> {
    unsafe { host_try(|| bm25_budget_check(bytes, limit_kb, what, guc, ptr::null())) }
}
