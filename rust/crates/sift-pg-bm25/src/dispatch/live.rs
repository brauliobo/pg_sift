#[cfg(feature = "host-pg")]
use crate::bm25::{
    sift_live_clear, sift_live_copy, sift_live_dirty, sift_live_ndead, sift_live2_bounds_header,
    sift_live2_bounds_read, sift_live2_clear, sift_live2_dead, sift_live2_dead_all,
    sift_live2_dead_fields, sift_live2_dirty, sift_live2_header, sift_live2_region,
    sift_live2_set_bounds, sift_live2_set_dead, sift_live2_write,
};
use crate::bmw128::SiftLive2BoundEntryC;
use crate::dispatch::{host_try_out, host_try_void};
use crate::livebounds_api::CSiftLive2BoundsHdr;
use crate::seg_abi::{
    CSiftDocSBRef, CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData, CSiftSegment, CSiftStreamReader,
};
use crate::{SiftAnalyzerConfig, SiftSegEntry};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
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
    fn embed_live2_region(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        sbidx: u32,
        len: *mut u64,
    ) -> u64;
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
    fn embed_live2_dead_fields(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        out: *mut u64,
    ) -> bool;
    #[link_name = "sift_live2_dead_all"]
    fn embed_live2_dead_all(l: *const CSiftLive, h: *const CSiftLive2HeaderData, out: *mut u32);
    #[link_name = "sift_docdir_get"]
    fn embed_docdir_get(
        seg: *mut CSiftSegment,
        nsb: u32,
        dir: *mut *mut CSiftDocSBRef,
        rank_base: *mut *mut u64,
        handle: *mut *mut c_void,
    ) -> bool;
    #[link_name = "sift_docdir_ready"]
    fn embed_docdir_ready(handle: *mut c_void);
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
#[inline]
pub(crate) unsafe fn seg_live_write(
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_live_write(wt, seg_gen, nsb, nbits, first, npages);
            #[cfg(not(feature = "host-pg"))]
            embed_live_write(wt, seg_gen, nsb, nbits, first, npages);
        })
    }
}
pub(crate) struct SegLive2WriteArgs<'a0> {
    pub(crate) wt: *mut sift_abi::HostWriteTarget,
    pub(crate) seg_gen: u64,
    pub(crate) nsb: u32,
    pub(crate) nslots: u32,
    pub(crate) reg: *mut c_void,
    pub(crate) rows: *mut c_void,
    pub(crate) fields: bool,
    pub(crate) first: *mut u32,
    pub(crate) npages: *mut u32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn seg_live2_write(
    SegLive2WriteArgs {
        wt,
        seg_gen,
        nsb,
        nslots,
        reg,
        rows,
        fields,
        first,
        npages,
        err,
    }: SegLive2WriteArgs<'_>,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_write(
                wt,
                seg_gen,
                nsb,
                nslots,
                reg.cast(),
                rows.cast(),
                fields,
                first,
                npages,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live2_write(wt, seg_gen, nsb, nslots, reg, rows, fields, first, npages);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live_dirty(
    l: *const CSiftLive,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live_dirty(l.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live_dirty(l, out);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live_copy(
    l: *const CSiftLive,
    off: u64,
    len: usize,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live_copy(l.cast(), off, len as u64, out);
            #[cfg(not(feature = "host-pg"))]
            embed_live_copy(l, off, len, out);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live_ndead(
    l: *const CSiftLive,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                u64::from(sift_live_ndead(l.cast()))
            }
            #[cfg(not(feature = "host-pg"))]
            {
                u64::from(embed_live_ndead(l))
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live_clear(
    l: *const CSiftLive,
    sbidx: u32,
    dead: *const u64,
    nd: c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live_clear(l.cast(), sbidx, dead, nd);
            #[cfg(not(feature = "host-pg"))]
            embed_live_clear(l, sbidx, dead, nd);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_header(
    l: *const CSiftLive,
    h: *mut CSiftLive2HeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_header(l.cast(), h.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_live2_header(l, h);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_dirty(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_dirty(l.cast(), h.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_dirty(l, h, out);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_region(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    sbidx: u32,
    len: *mut u64,
    out_start: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out_start, err, || {
            #[cfg(feature = "host-pg")]
            {
                sift_live2_region(l.cast(), h.cast(), sbidx, len)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_region(l, h, sbidx, len)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_clear(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    sbidx: u32,
    bits: *const u64,
    nd: c_int,
    dead: *mut CSiftLive2Dead,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_clear(l.cast(), h.cast(), sbidx, bits, nd, dead);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_clear(l, h, sbidx, bits, nd, dead);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_dead(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    slot: u32,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                sift_live2_dead(l.cast(), h.cast(), slot)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_dead(l, h, slot)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_live2_set_dead(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    slot: u32,
    nslots: u32,
    dead: *const u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_set_dead(l.cast(), h.cast(), slot, nslots, dead);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_set_dead(l, h, slot, nslots, dead);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_mark_dirty(
    index: *mut HostRel,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_seg_mark_dirty(index, entry.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_seg_mark_dirty(index, entry);
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_live2_bounds_read(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    bounds_out: *mut *mut c_void,
    mcxt: *mut sift_abi::HostMemCtx,
    n_out: &mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(n_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                sift_live2_bounds_read(l.cast(), h.cast(), bounds_out.cast(), mcxt)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_bounds_read(l, h, bounds_out, mcxt)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_live2_bounds_header(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    bh: *mut CSiftLive2BoundsHdr,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(ok_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                sift_live2_bounds_header(l.cast(), h.cast(), bh.cast())
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_bounds_header(l, h, bh)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_live2_set_bounds(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    entries: *const SiftLive2BoundEntryC,
    nout: u32,
    ndead: u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_set_bounds(l.cast(), h.cast(), entries.cast(), nout, ndead);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_set_bounds(l, h, entries, nout, ndead);
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_live2_dead_fields(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u64,
    ok_out: &mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(ok_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                sift_live2_dead_fields(l.cast(), h.cast(), out)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_dead_fields(l, h, out)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_live2_dead_all(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            sift_live2_dead_all(l.cast(), h.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_dead_all(l, h, out);
        })
    }
}
/* ---- Cache, docdir, segcache, dir, misc ---- */
#[inline]
pub(crate) unsafe fn seg_docdir_get(
    seg: *mut CSiftSegment,
    nsb: u32,
    dir: *mut *mut CSiftDocSBRef,
    rank_base: *mut *mut u64,
    handle: *mut *mut c_void,
    out_hit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out_hit, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::entry::cache_api::sift_docdir_get(seg, nsb, dir, rank_base, handle)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_docdir_get(seg, nsb, dir, rank_base, handle)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_docdir_ready(handle: *mut c_void) {
    #[cfg(feature = "host-pg")]
    crate::entry::cache_api::sift_docdir_ready(handle);
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        embed_docdir_ready(handle)
    };
}
#[inline]
pub(crate) unsafe fn segcache_has(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::entry::cache_api::sift_segcache_has(sr, kind, id, size) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_segcache_has(sr, kind, id, size) }
    }
}
pub(crate) struct SegcacheGetArgs {
    pub(crate) seg: *mut CSiftSegment,
    pub(crate) kind: c_int,
    pub(crate) id: u64,
    pub(crate) size: usize,
    pub(crate) obj: *mut *mut c_void,
    pub(crate) handle: *mut *mut c_void,
    pub(crate) out_hit: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn segcache_get(
    SegcacheGetArgs {
        seg,
        kind,
        id,
        size,
        obj,
        handle,
        out_hit,
        err,
    }: SegcacheGetArgs,
) -> SiftStatus {
    unsafe {
        pg_segcache_get_sr(PgSegcacheGetSrArgs {
            sr: &raw mut (*seg).sr,
            kind,
            id,
            size,
            mcxt: (*seg).mcxt,
            obj,
            handle,
            hit_out: out_hit,
            err,
        })
    }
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
pub(crate) struct PgSegcacheGetSrArgs {
    pub(crate) sr: *mut CSiftStreamReader,
    pub(crate) kind: c_int,
    pub(crate) id: u64,
    pub(crate) size: usize,
    pub(crate) mcxt: *mut sift_abi::HostMemCtx,
    pub(crate) obj: *mut *mut c_void,
    pub(crate) handle: *mut *mut c_void,
    pub(crate) hit_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn pg_segcache_get_sr(
    PgSegcacheGetSrArgs {
        sr,
        kind,
        id,
        size,
        mcxt,
        obj,
        handle,
        hit_out,
        err,
    }: PgSegcacheGetSrArgs,
) -> SiftStatus {
    unsafe {
        host_try_out(hit_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::entry::cache_api::sift_segcache_get(sr, kind, id, size, mcxt, obj, handle)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_segcache_get(sr, kind, id, size, mcxt, obj, handle)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_rel_locator(rel: *mut HostRel) -> *const CRelFileLocator {
    unsafe { pg_leaf!(crate::dispatch::Bm25Cache; i0: 7, p0: rel).run() }
        .p1
        .cast()
}
#[inline]
pub(crate) fn pg_cache_limit_bytes() -> usize {
    unsafe { pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).run() }.u0 as usize
}
#[inline]
pub(crate) fn pg_cache_tick() -> u64 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).run() }.u1
}
#[inline]
pub(crate) fn pg_cache_stress() -> bool {
    unsafe { pg_leaf!(crate::dispatch::Bm25Cache; i0: 7).run() }.b0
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
    let _ = unsafe {
        pg_leaf!(crate::dispatch::Bm25Cache; i0: 10, i1: i64::from(slot), p0: name.cast_mut(), p1: oldest as *mut u8, p2: evict_one as *mut u8, p3: evict_all as *mut u8, p4: bytes as *mut u8)
        .run()
    };
}
#[inline]
pub(crate) unsafe fn pg_dir_segs(
    snap: *const sift_pg_base::abi::engine::CSiftDirSnapshot,
    nsegs_out: &mut c_int,
) -> *const SiftSegEntry {
    let c = unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: snap.cast_mut()).run() };
    *nsegs_out = c.i1 as c_int;
    c.p1.cast()
}
#[inline]
pub(crate) unsafe fn pg_dir_version(dir: *const c_void) -> u32 {
    unsafe { pg_leaf!(crate::dispatch::Bm25Directory; i0: 0, p0: dir.cast_mut()).run() }.u0 as u32
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_seg_index_nfields_pg(
    index: *mut HostRel,
    out: &mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            let mut cfg = SiftAnalyzerConfig::default();
            let st = pg_analyzer_cfg_from_index(index, &raw mut cfg, err);
            if st == SiftStatus::Ok {
                *out = c_int::from(cfg.nfields);
            }
            st
        }
        #[cfg(not(feature = "host-pg"))]
        {
            let _ = (index, err);
            *out = 0;
            SiftStatus::Ok
        }
    }
}
#[inline]
pub(crate) unsafe fn pg_analyzer_cfg_from_index(
    index: *mut HostRel,
    cfg: *mut SiftAnalyzerConfig,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::entry::misc_api::sift_analyzer_config_from_index(index, cfg);
            #[cfg(not(feature = "host-pg"))]
            embed_analyzer_config_from_index(index, cfg);
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_budget_check_label(
    bytes: usize,
    limit_kb: c_int,
    what: *const c_char,
    guc: *const c_char,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            bm25_budget_check(bytes, limit_kb, what, guc, ptr::null())
        })
    }
}
#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn pg_bulkdelete_stats_add(
    stats: *mut sift_abi::handles::SiftAggScanStats,
    kept: i64,
    removed: i64,
) {
    let _ = unsafe {
        pg_leaf!(crate::dispatch::Bm25Directory; i0: 5, p0: stats, i1: kept, i2: removed).run()
    };
}
