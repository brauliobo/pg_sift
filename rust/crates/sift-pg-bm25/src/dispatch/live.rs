#[cfg(not(feature = "host-pg"))]
use crate::SiftAnalyzerConfig;
use crate::SiftSegEntry;
#[cfg(feature = "host-pg")]
use crate::bm25::{
    sift_live_clear, sift_live_copy, sift_live_dirty, sift_live_ndead, sift_live2_bounds_header,
    sift_live2_bounds_read, sift_live2_clear, sift_live2_dead, sift_live2_dead_all, sift_live2_dead_fields,
    sift_live2_dirty, sift_live2_header, sift_live2_region, sift_live2_set_bounds, sift_live2_set_dead,
    sift_live2_write,
};
use crate::bmw128::SiftLive2BoundEntryC;
#[cfg(feature = "host-pg")]
use crate::consts::SIFT_MAX_FIELDS;
use crate::dispatch::host_try;
use crate::host::unwrap_or_raise;
use crate::livebounds_api::CSiftLive2BoundsHdr;
use crate::seg_abi::{CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData, CSiftSegment, CSiftStreamReader};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CRelFileLocator;
#[cfg(feature = "host-pg")]
use sift_f1_store::live::SiftLive2BoundsHdrC;
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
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
    #[link_name = "sift_live_clear"]
    fn embed_live_clear(l: *const CSiftLive, sbidx: u32, dead: *const u64, nd: c_int);
    #[link_name = "sift_live2_header"]
    fn embed_live2_header(l: *const CSiftLive, h: *mut CSiftLive2HeaderData);
    #[link_name = "sift_live2_dirty"]
    fn embed_live2_dirty(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u8);
    #[link_name = "sift_live2_region"]
    fn embed_live2_region(l: *const CSiftLive, h: *const CSiftLive2HeaderData, sbidx: u32, len: *mut u64) -> u64;
    #[link_name = "sift_live2_clear"]
    fn embed_live2_clear(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        sbidx: u32,
        bits: *const u64,
        nd: c_int,
        dead: *mut CSiftLive2Dead,
    );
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
    #[link_name = "sift_seg_mark_dirty"]
    fn embed_seg_mark_dirty(index: *mut HostRel, entry: *mut SiftSegEntry);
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
crate::dispatch::bm25_dual_try! {
    void seg_live_write(wt: *mut sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nbits: u64, first: *mut u32, npages: *mut u32)
        => pg: crate::bm25::sift_live_write(wt, seg_gen, nsb, nbits, first, npages);
           embed: embed_live_write(wt, seg_gen, nsb, nbits, first, npages);
    void seg_live2_write(wt: *mut sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nslots: u32, reg: *mut c_void, rows: *mut c_void, fields: bool, first: *mut u32, npages: *mut u32)
        => pg: sift_live2_write(wt, seg_gen, nsb, nslots, reg.cast(), rows.cast(), fields, first, npages);
           embed: embed_live2_write(wt, seg_gen, nsb, nslots, reg, rows, fields, first, npages);
    void seg_live_dirty(l: *const CSiftLive, out: *mut u8)
        => pg: sift_live_dirty(&*l.cast(), opt_slice_mut(out, (*l).nsb.div_ceil(8) as usize));
           embed: embed_live_dirty(l, out);
    void seg_live_copy(l: *const CSiftLive, off: u64, len: usize, out: *mut u8)
        => pg: sift_live_copy(&*l.cast(), off, opt_slice_mut(out, len));
           embed: embed_live_copy(l, off, len, out);
    void seg_live_clear(l: *const CSiftLive, sbidx: u32, dead: *const u64, nd: c_int)
        => pg: sift_live_clear(&*l.cast(), sbidx, opt_slice(dead, nd.max(0) as usize));
           embed: embed_live_clear(l, sbidx, dead, nd);
    void seg_live2_header(l: *const CSiftLive, h: *mut CSiftLive2HeaderData)
        => pg: h.cast::<sift_f1_store::live::SiftLive2HeaderDataC>().write(sift_live2_header(&*l.cast()));
           embed: embed_live2_header(l, h);
    void seg_live2_dirty(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u8)
        => pg: sift_live2_dirty(&*l.cast(), &*h.cast(), opt_slice_mut(out, (*h).nsb.div_ceil(8) as usize));
           embed: embed_live2_dirty(l, h, out);
    void seg_live2_clear(l: *const CSiftLive, h: *const CSiftLive2HeaderData, sbidx: u32, bits: *const u64, nd: c_int, dead: *mut CSiftLive2Dead)
        => pg: sift_live2_clear(&*l.cast(), &*h.cast(), sbidx, opt_slice(bits, nd.max(0) as usize), &*dead.cast());
           embed: embed_live2_clear(l, h, sbidx, bits, nd, dead);
    void seg_live2_set_dead(l: *const CSiftLive, h: *const CSiftLive2HeaderData, slot: u32, nslots: u32, dead: *const u32)
        => pg: sift_live2_set_dead(&*l.cast(), &*h.cast(), slot, opt_slice(dead, nslots as usize));
           embed: embed_live2_set_dead(l, h, slot, nslots, dead);
    void seg_mark_dirty(index: *mut HostRel, entry: *mut SiftSegEntry)
        => pg: crate::bm25::sift_seg_mark_dirty(index, entry.cast());
           embed: embed_seg_mark_dirty(index, entry);
    void pg_live2_set_bounds(l: *const CSiftLive, h: *const CSiftLive2HeaderData, entries: *const SiftLive2BoundEntryC, nout: u32, ndead: u32)
        => pg: sift_live2_set_bounds(&*l.cast(), &*h.cast(), opt_slice(entries.cast(), nout as usize), ndead);
           embed: embed_live2_set_bounds(l, h, entries, nout, ndead);
    void pg_live2_dead_all(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u32)
        => pg: sift_live2_dead_all(&*l.cast(), &*h.cast(), opt_slice_mut(out, (*h).nslots as usize));
           embed: embed_live2_dead_all(l, h, out);
}
crate::dispatch::bm25_dual_try! {
    out seg_live_ndead(l: *const CSiftLive) -> u64
        => pg: u64::from(sift_live_ndead(&*l.cast()));
           embed: u64::from(embed_live_ndead(l));
    out seg_live2_region(l: *const CSiftLive, h: *const CSiftLive2HeaderData, sbidx: u32, len: *mut u64) -> u64
        => pg: {
            let region = sift_live2_region(&*l.cast(), &*h.cast(), sbidx);
            len.write(region.end - region.start);
            region.start
        };
           embed: embed_live2_region(l, h, sbidx, len);
    out seg_live2_dead(l: *const CSiftLive, h: *const CSiftLive2HeaderData, slot: u32) -> u32
        => pg: sift_live2_dead(&*l.cast(), &*h.cast(), slot);
           embed: embed_live2_dead(l, h, slot);
    out pg_live2_bounds_read(l: *const CSiftLive, h: *const CSiftLive2HeaderData, bounds_out: *mut *mut c_void, mcxt: *mut sift_abi::HostMemCtx) -> u32
        => pg: {
            let read = sift_live2_bounds_read(&*l.cast(), &*h.cast());
            let mut kept = ptr::null_mut();
            if !read.is_empty() {
                let bytes = read.as_flattened();
                let room = sift_pg_base::pg::mem::palloc_aligned_in_checked(mcxt, bytes.len(), 8, false);
                kept = crate::host::unwrap_or_raise(room);
                sift_pg_base::guard::write_slice(kept, bytes);
            }
            bounds_out.write(kept.cast());
            read.len() as u32
        };
           embed: embed_live2_bounds_read(l, h, bounds_out, mcxt);
    out pg_live2_bounds_header(l: *const CSiftLive, h: *const CSiftLive2HeaderData, bh: *mut CSiftLive2BoundsHdr) -> bool
        => pg: sift_live2_bounds_header(&*l.cast(), &*h.cast()).map(|read| bh.cast::<SiftLive2BoundsHdrC>().write(read)).is_some();
           embed: embed_live2_bounds_header(l, h, bh);
    out pg_live2_dead_fields(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u64) -> bool
        => pg: sift_live2_dead_fields(&*l.cast(), &*h.cast()).map(|read| out.cast::<[u64; SIFT_MAX_FIELDS]>().write(read)).is_some();
           embed: embed_live2_dead_fields(l, h, out);
    out pg_segcache_get_sr(sr: *mut CSiftStreamReader, kind: c_int, id: u64, size: usize, mcxt: *mut sift_abi::HostMemCtx, obj: *mut *mut c_void, handle: *mut *mut c_void) -> bool
        => pg: crate::entry::cache_api::sift_segcache_get(sr, kind, id, size, mcxt, obj, handle);
           embed: embed_segcache_get(sr, kind, id, size, mcxt, obj, handle);
}
/* ---- Cache, docdir, segcache, dir, misc ---- */
#[inline]
pub(crate) unsafe fn segcache_has(sr: *const CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::sift_segcache_has(sr, kind, id, size) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_segcache_has(sr, kind, id, size) }
    }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn segcache_get(
    seg: *mut CSiftSegment,
    kind: c_int,
    id: u64,
    size: usize,
    obj: *mut *mut c_void,
    handle: *mut *mut c_void,
) -> Result<bool, SiftError> {
    unsafe { pg_segcache_get_sr(&raw mut (*seg).sr, kind, id, size, (*seg).mcxt, obj, handle) }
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
#[inline]
pub(crate) unsafe fn pg_dir_segs(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    nsegs_out: &mut c_int,
) -> *const SiftSegEntry {
    #[cfg(feature = "host-pg")]
    unsafe {
        *nsegs_out = (*snap).nsegs;
        (*snap).segs_ptr().cast()
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let c =
            unsafe { unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: snap.cast_mut()).try_run()) };
        *nsegs_out = c.i1 as c_int;
        c.p1.cast()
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
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_bulkdelete_stats_add(stats: *mut sift_abi::handles::SiftAggScanStats, kept: i64, removed: i64) {
    unsafe {
        unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Directory; i0: 5, p0: stats, i1: kept, i2: removed).try_run())
    };
}
