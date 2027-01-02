#[cfg(not(feature = "host-pg"))]
use crate::SiftAnalyzerConfig;
use crate::SiftSegEntry;
#[cfg(feature = "host-pg")]
use crate::bm25::{
    sift_live_copy, sift_live_dirty, sift_live_ndead, sift_live2_bounds_header, sift_live2_bounds_read,
    sift_live2_dead, sift_live2_dead_all, sift_live2_dead_fields, sift_live2_dirty, sift_live2_header,
    sift_live2_region, sift_live2_write,
};
use crate::runs::RunSpool;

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
    safe seg_live_ndead(l: &CSiftLive) -> u64
        => pg: u64::from(sift_live_ndead(&*ptr::from_ref(l).cast()));
           embed: u64::from(embed_live_ndead(l));
    safe seg_live_dirty(l: &CSiftLive, out: &mut [u8]) -> ()
        => pg: sift_live_dirty(&*ptr::from_ref(l).cast(), out);
           embed: embed_live_dirty(l, out[..(l.nsb.div_ceil(8)) as usize].as_mut_ptr());
    safe seg_live_copy(l: &CSiftLive, off: u64, out: &mut [u8]) -> ()
        => pg: sift_live_copy(&*ptr::from_ref(l).cast(), off, out);
           embed: embed_live_copy(l, off, out.len(), out.as_mut_ptr());
    safe seg_live2_header(l: &CSiftLive) -> CSiftLive2HeaderData
        => pg: *ptr::from_ref(&sift_live2_header(&*ptr::from_ref(l).cast())).cast::<CSiftLive2HeaderData>();
           embed: { let mut h = CSiftLive2HeaderData::default(); embed_live2_header(l, &raw mut h); h };
    safe seg_live2_dirty(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u8]) -> ()
        => pg: sift_live2_dirty(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), out);
           embed: embed_live2_dirty(l, h, out[..(h.nsb.div_ceil(8)) as usize].as_mut_ptr());
    safe seg_live2_region(l: &CSiftLive, h: &CSiftLive2HeaderData, sbidx: u32) -> (u64, u64)
        => pg: { let range = sift_live2_region(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), sbidx); (range.start, range.end - range.start) };
           embed: { let mut n = 0; (embed_live2_region(l, h, sbidx, &raw mut n), n) };
    safe seg_live2_dead(l: &CSiftLive, h: &CSiftLive2HeaderData, slot: u32) -> u32
        => pg: sift_live2_dead(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), slot);
           embed: embed_live2_dead(l, h, slot);
    safe pg_live2_dead_all(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u32]) -> ()
        => pg: sift_live2_dead_all(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast(), out);
           embed: embed_live2_dead_all(l, h, out[..(h.nslots) as usize].as_mut_ptr());
    safe pg_live2_dead_fields(l: &CSiftLive, h: &CSiftLive2HeaderData, out: &mut [u64; SIFT_MAX_FIELDS]) -> bool
        => pg: sift_live2_dead_fields(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast()).map(|fields| *out = fields).is_some();
           embed: embed_live2_dead_fields(l, h, out.as_mut_ptr());
    safe pg_live2_bounds_header(l: &CSiftLive, h: &CSiftLive2HeaderData) -> Option<CSiftLive2BoundsHdr>
        => pg: sift_live2_bounds_header(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast()).map(|b: SiftLive2BoundsHdrC| *ptr::from_ref(&b).cast::<CSiftLive2BoundsHdr>());
           embed: { let mut b = CSiftLive2BoundsHdr::default(); embed_live2_bounds_header(l, h, &raw mut b).then_some(b) };
}
// The callers of these keep the host handles that they pass open.
crate::dispatch::bm25_dual_try! {
    safe seg_live_write(wt: &sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nbits: u64) -> (u32, u32)
        => pg: { let mut at = (0, 0); crate::bm25::sift_live_write(wt.as_ptr(), seg_gen, nsb, nbits, &raw mut at.0, &raw mut at.1); at };
           embed: { let mut at = (0, 0); embed_live_write(wt.as_ptr(), seg_gen, nsb, nbits, &raw mut at.0, &raw mut at.1); at };
    safe seg_live2_write(wt: &sift_abi::HostWriteTarget, seg_gen: u64, nsb: u32, nslots: u32, reg: RunSpool, rows: RunSpool, fields: bool) -> (u32, u32)
        => pg: { let mut at = (0, 0); sift_live2_write(wt.as_ptr(), seg_gen, nsb, nslots, reg.into_spool().as_ptr().cast(), rows.into_spool().as_ptr().cast(), fields, &raw mut at.0, &raw mut at.1); at };
           embed: { let mut at = (0, 0); embed_live2_write(wt.as_ptr(), seg_gen, nsb, nslots, reg.into_spool().as_ptr().cast(), rows.into_spool().as_ptr().cast(), fields, &raw mut at.0, &raw mut at.1); at };
    safe pg_live2_bounds_read(l: &CSiftLive, h: &CSiftLive2HeaderData, mcxt: Option<&sift_abi::HostMemCtx>) -> (*mut c_void, u32)
        => pg: {
            let read = sift_live2_bounds_read(&*ptr::from_ref(l).cast(), &*ptr::from_ref(h).cast());
            let mut kept = ptr::null_mut();
            if !read.is_empty() {
                let bytes = read.as_flattened();
                kept = unwrap_or_raise(sift_pg_base::pg::mem::palloc_aligned_in_checked(crate::host::context_ptr(mcxt), bytes.len(), 8, false));
                sift_pg_base::guard::write_slice(kept, bytes);
            }
            (kept.cast(), read.len() as u32)
        };
           embed: { let mut b = ptr::null_mut::<c_void>(); let n = embed_live2_bounds_read(l, h, &raw mut b, crate::host::context_ptr(mcxt)); (b, n) };
}
/* ---- Cache, docdir, segcache, dir, misc ---- */
/// A shared cache entry: whether it was there, the object and the pin to mark it ready.
pub(crate) struct Cached {
    pub hit: bool,
    pub obj: *mut c_void,
    pub handle: Option<CachePin>,
}
pub(crate) struct CachePin(core::ptr::NonNull<c_void>);
impl CachePin {
    pub(crate) fn ready(self) {
        #[cfg(feature = "host-pg")]
        crate::entry::cache_api::sift_segcache_ready(self.0.as_ptr());
        #[cfg(not(feature = "host-pg"))]
        unsafe {
            embed_segcache_ready(self.0.as_ptr())
        };
    }
}
pub(crate) fn pg_segcache_get_sr(
    sr: &CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
    mcxt: Option<&sift_abi::HostMemCtx>,
) -> Result<Cached, SiftError> {
    let (mut obj, mut pin) = (ptr::null_mut(), ptr::null_mut());
    let hit = crate::bm25_try! {
        #[cfg(feature = "host-pg")]
        {
            crate::entry::cache_api::sift_segcache_get(
                sr,
                kind,
                id,
                size,
                crate::host::context_ptr(mcxt),
                &mut obj,
                &mut pin,
            )
        }
        #[cfg(not(feature = "host-pg"))]
        {
            embed_segcache_get(sr, kind, id, size, crate::host::context_ptr(mcxt), &mut obj, &mut pin)
        }
    }?;
    Ok(Cached { hit, obj, handle: core::ptr::NonNull::new(pin).map(CachePin) })
}
crate::pg_safe_fns! {
#[inline]
pub(crate) fn segcache_has(sr: &CSiftStreamReader, kind: c_int, id: u64, size: usize) -> bool {
        #[cfg(feature = "host-pg")]
        {
            crate::entry::cache_api::sift_segcache_has(sr, kind, id, size)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            embed_segcache_has(sr, kind, id, size)
        }
    }
}
#[inline]
pub(crate) fn segcache_get(seg: &mut CSiftSegment, kind: c_int, id: u64, size: usize) -> Result<Cached, SiftError> {
    // SAFETY: the context of a segment is the one of its reader.
    pg_segcache_get_sr(&seg.sr, kind, id, size, seg.context())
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
pub(crate) fn pg_rel_locator(rel: &HostRel) -> &CRelFileLocator {
    unwrap_or_raise(relation_locator(rel).ok_or_else(|| sift_host::SiftError::invariant("missing index locator")))
}
crate::pg_safe_fns! {
pub(crate) fn relation_locator(rel: &HostRel) -> Option<&CRelFileLocator> {
        unwrap_or_raise(pg_leaf!(crate::dispatch::Bm25Cache; p0: rel.as_ptr()).try_run())
            .p1
            .cast::<CRelFileLocator>()
            .as_ref()
    }
}
#[inline]
fn cache_state() -> crate::dispatch::Bm25Cache {
    crate::bm25_unwrap! {crate::dispatch::Bm25Cache::default().try_run()}
}
#[inline]
pub(crate) fn pg_cache_limit_bytes() -> usize {
    cache_state().u0 as usize
}
#[inline]
pub(crate) fn pg_cache_tick() -> u64 {
    cache_state().u1
}
#[inline]
pub(crate) fn pg_cache_stress() -> bool {
    cache_state().b0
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
crate::pg_safe_fns! {
/// # Safety
/// `snap` must be a directory snapshot that outlives the segments.
#[inline]
pub(crate) fn pg_dir_segs(snap: &sift_abi::handles::SiftDirSnapshot) -> &[SiftSegEntry] {
        #[cfg(feature = "host-pg")]
        {
            let snap = &*core::ptr::from_ref(snap).cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>();
            crate::guard::opt_slice(snap.segs_ptr().cast(), snap.nsegs.max(0) as usize)
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let c = unwrap_or_raise(
                pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: core::ptr::from_ref(snap).cast_mut()).try_run(),
            );
            crate::guard::opt_slice(c.p1.cast(), c.i1.max(0) as usize)
        }
    }
}
#[cfg(feature = "host-pg")]
pub(crate) use crate::entry::misc_api::index_analyzer_config;

/// # Safety
/// `index` must be an index of the host.
#[cfg(not(feature = "host-pg"))]
pub(crate) fn index_analyzer_config(index: &HostRel) -> Result<SiftAnalyzerConfig, SiftError> {
    let mut config = SiftAnalyzerConfig::default();
    // SAFETY: the host fills in the options of its index.
    crate::bm25_try! {embed_analyzer_config_from_index(index.as_ptr(), &raw mut config)}?;
    Ok(config)
}
crate::pg_safe_fns! {
#[inline]
pub(crate) fn pg_dir_version(dir: &sift_abi::handles::SiftDirSnapshot) -> u32 {
        #[cfg(feature = "host-pg")]
        {
            (*core::ptr::from_ref(dir).cast::<sift_pg_base::abi::engine::CSiftDirSnapshot>()).version
        }
        #[cfg(not(feature = "host-pg"))]
        {
            unwrap_or_raise(
                pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: core::ptr::from_ref(dir).cast_mut()).try_run(),
            )
            .u0 as u32
        }
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) fn pg_seg_index_nfields_pg(index: &HostRel) -> Result<c_int, SiftError> {
    Ok(c_int::from(index_analyzer_config(index)?.nfields))
}
#[inline]
pub(crate) fn pg_budget_check_label(
    bytes: usize,
    limit_kb: c_int,
    what: &core::ffi::CStr,
    guc: &core::ffi::CStr,
) -> Result<(), SiftError> {
    crate::bm25_try! {bm25_budget_check(bytes, limit_kb, what.as_ptr(), guc.as_ptr(), ptr::null())}
}
