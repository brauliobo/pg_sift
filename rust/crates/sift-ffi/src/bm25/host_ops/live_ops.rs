//! Liveness, cache, and dir host op wrappers under `r3_host_try`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CRelFileLocator;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op_ok, host_try_out, host_try_void};
use crate::bm25::seg_abi::{
    CSiftDocSBRef, CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData, CSiftSegment, CSiftStreamReader,
};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::bmw128::SiftLive2BoundEntryC;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip1_bm25::livebounds_api::CSiftLive2BoundsHdr;

unsafe extern "C" {
    pub(crate) fn bm25_budget_check(
        bytes: usize,
        limit_kb: c_int,
        what: *const c_char,
        guc: *const c_char,
        hint: *const c_char,
    );
}

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    fn sift_host_cache_lock();
    fn sift_host_cache_unlock();
    #[link_name = "sift_live_write"]
    fn embed_live_write(
        wt: *mut c_void,
        seg_gen: u64,
        nsb: u32,
        nbits: u64,
        first: *mut u32,
        npages: *mut u32,
    );
    #[link_name = "sift_live2_write"]
    fn embed_live2_write(
        wt: *mut c_void,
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
    fn embed_seg_mark_dirty(index: *mut c_void, entry: *mut SiftSegEntry);
    #[link_name = "sift_live2_bounds_read"]
    fn embed_live2_bounds_read(
        l: *const CSiftLive,
        h: *const CSiftLive2HeaderData,
        out: *mut *mut c_void,
        mcxt: *mut c_void,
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
        mcxt: *mut c_void,
        obj: *mut *mut c_void,
        handle: *mut *mut c_void,
    ) -> bool;
    #[link_name = "sift_analyzer_config_from_index"]
    fn embed_analyzer_config_from_index(index: *mut c_void, cfg: *mut SiftAnalyzerConfig);
}

/* ---- Liveness (direct under r3_host_try) ---- */

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_live_write(
    wt: *mut c_void,
    seg_gen: u64,
    nsb: u32,
    nbits: u64,
    first: *mut u32,
    npages: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live::sift_live_write(
                wt, seg_gen, nsb, nbits, first, npages,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live_write(wt, seg_gen, nsb, nbits, first, npages);
        })
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_live2_write(
    wt: *mut c_void,
    seg_gen: u64,
    nsb: u32,
    nslots: u32,
    reg: *mut c_void,
    rows: *mut c_void,
    fields: bool,
    first: *mut u32,
    npages: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_write(
                wt, seg_gen, nsb, nslots, reg, rows, fields, first, npages,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live2_write(wt, seg_gen, nsb, nslots, reg, rows, fields, first, npages);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_dirty(
    l: *const CSiftLive,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live_dirty(l.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live_dirty(l, out);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_copy(
    l: *const CSiftLive,
    off: u64,
    len: usize,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live_copy(l.cast(), off, len as u64, out);
            #[cfg(not(feature = "host-pg"))]
            embed_live_copy(l, off, len, out);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_ndead(
    l: *const CSiftLive,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                u64::from(crate::r3_f1_ct_ffi::core_f1_live2::sift_live_ndead(
                    l.cast(),
                ))
            }
            #[cfg(not(feature = "host-pg"))]
            {
                u64::from(embed_live_ndead(l))
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_clear(
    l: *const CSiftLive,
    sbidx: u32,
    dead: *const u64,
    nd: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live_clear(l.cast(), sbidx, dead, nd);
            #[cfg(not(feature = "host-pg"))]
            embed_live_clear(l, sbidx, dead, nd);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_header(
    l: *const CSiftLive,
    h: *mut CSiftLive2HeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_header(l.cast(), h.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_live2_header(l, h);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_dirty(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_dirty(l.cast(), h.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_dirty(l, h, out);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_region(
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
                crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_region(
                    l.cast(),
                    h.cast(),
                    sbidx,
                    len,
                )
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_region(l, h, sbidx, len)
            }
        })
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_live2_clear(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    sbidx: u32,
    bits: *const u64,
    nd: c_int,
    dead: *mut CSiftLive2Dead,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_clear(
                l.cast(),
                h.cast(),
                sbidx,
                bits,
                nd,
                dead.cast(),
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live2_clear(l, h, sbidx, bits, nd, dead);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_dead(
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
                crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_dead(l.cast(), h.cast(), slot)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_dead(l, h, slot)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_set_dead(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    slot: u32,
    nslots: u32,
    dead: *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_set_dead(
                l.cast(),
                h.cast(),
                slot,
                nslots,
                dead,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live2_set_dead(l, h, slot, nslots, dead);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_mark_dirty(
    index: *mut c_void,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live::sift_seg_mark_dirty(index, entry.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_seg_mark_dirty(index, entry);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_bounds_read(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    bounds_out: *mut *mut c_void,
    mcxt: *mut c_void,
    n_out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(n_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_bounds_read(
                    l.cast(),
                    h.cast(),
                    bounds_out,
                    mcxt,
                )
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_bounds_read(l, h, bounds_out, mcxt)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_bounds_header(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    bh: *mut CSiftLive2BoundsHdr,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(ok_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_bounds_header(
                    l.cast(),
                    h.cast(),
                    bh.cast(),
                )
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_bounds_header(l, h, bh)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_set_bounds(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    entries: *const SiftLive2BoundEntryC,
    nout: u32,
    ndead: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_set_bounds(
                l.cast(),
                h.cast(),
                entries.cast(),
                nout,
                ndead,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_live2_set_bounds(l, h, entries, nout, ndead);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_dead_fields(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u64,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(ok_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_dead_fields(l.cast(), h.cast(), out)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_live2_dead_fields(l, h, out)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_dead_all(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_f1_ct_ffi::core_f1_live2::sift_live2_dead_all(l.cast(), h.cast(), out);
            #[cfg(not(feature = "host-pg"))]
            embed_live2_dead_all(l, h, out);
        })
    }
}

/* ---- Cache, docdir, segcache, dir, misc ---- */

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_docdir_get(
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
                crate::bm25::pg_cache_api::sift_docdir_get(seg, nsb, dir, rank_base, handle)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_docdir_get(seg, nsb, dir, rank_base, handle)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_docdir_ready(handle: *mut c_void) {
    #[cfg(feature = "host-pg")]
    crate::bm25::pg_cache_api::sift_docdir_ready(handle);
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        embed_docdir_ready(handle);
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_segcache_has(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::bm25::pg_cache_api::sift_segcache_has(sr, kind, id, size) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_segcache_has(sr, kind, id, size) }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_segcache_get(
    seg: *mut CSiftSegment,
    kind: c_int,
    id: u64,
    size: usize,
    obj: *mut *mut c_void,
    handle: *mut *mut c_void,
    out_hit: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        r3_host_segcache_get_sr(
            &raw mut (*seg).sr,
            kind,
            id,
            size,
            (*seg).mcxt,
            obj,
            handle,
            out_hit,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_segcache_ready(handle: *mut c_void) {
    #[cfg(feature = "host-pg")]
    crate::bm25::pg_cache_api::sift_segcache_ready(handle);
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        embed_segcache_ready(handle);
    }
}

#[inline]
pub(crate) unsafe fn r3_host_segcache_can_keep(bytes: usize) -> bool {
    #[cfg(feature = "host-pg")]
    {
        crate::bm25::pg_cache_api::sift_segcache_can_keep(bytes)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_segcache_can_keep(bytes) }
    }
}

#[inline]
pub(crate) unsafe fn r3_host_segcache_has(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
) -> bool {
    unsafe { r3_seg_segcache_has(sr, kind, id, size) }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_host_segcache_get_sr(
    sr: *mut CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
    mcxt: *mut c_void,
    obj: *mut *mut c_void,
    handle: *mut *mut c_void,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(hit_out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::pg_cache_api::sift_segcache_get(sr, kind, id, size, mcxt, obj, handle)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_segcache_get(sr, kind, id, size, mcxt, obj, handle)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_rel_locator(rel: *mut c_void) -> *const CRelFileLocator {
    unsafe { call_op_ok(35, 7, |c| c.p[0] = rel) }.p[1].cast()
}

#[inline]
pub(crate) unsafe fn r3_host_cache_limit_bytes() -> usize {
    unsafe { call_op_ok(35, 7, |_| {}) }.u[0] as usize
}

#[inline]
pub(crate) unsafe fn r3_host_cache_tick() -> u64 {
    unsafe { call_op_ok(35, 7, |_| {}) }.u[1]
}

#[inline]
pub(crate) unsafe fn r3_host_cache_stress() -> bool {
    unsafe { call_op_ok(35, 7, |_| {}) }.b[0]
}

#[inline]
pub(crate) unsafe fn r3_host_cache_lock() {
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        sift_host_cache_lock()
    };
}

#[inline]
pub(crate) unsafe fn r3_host_cache_unlock() {
    #[cfg(not(feature = "host-pg"))]
    unsafe {
        sift_host_cache_unlock()
    };
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_host_cache_register(
    slot: c_int,
    name: *const c_char,
    oldest: unsafe extern "C" fn(*mut c_void) -> u64,
    evict_one: unsafe extern "C" fn(*mut c_void) -> bool,
    evict_all: unsafe extern "C" fn(*mut c_void),
    bytes: unsafe extern "C" fn(*mut c_void) -> usize,
) {
    let _ = unsafe {
        call_op_ok(35, 10, |c| {
            c.i[1] = i64::from(slot);
            c.p[0] = name.cast_mut().cast();
            c.p[1] = oldest as *mut c_void;
            c.p[2] = evict_one as *mut c_void;
            c.p[3] = evict_all as *mut c_void;
            c.p[4] = bytes as *mut c_void;
        })
    };
}

#[inline]
pub(crate) unsafe fn r3_host_dir_segs(
    snap: *const c_void,
    nsegs_out: *mut c_int,
) -> *const SiftSegEntry {
    let c = unsafe { call_op_ok(36, 0, |c| c.p[0] = snap.cast_mut()) };
    unsafe { *nsegs_out = c.i[1] as c_int };
    c.p[1].cast()
}

#[inline]
pub(crate) unsafe fn r3_host_dir_version(dir: *const c_void) -> u32 {
    unsafe { call_op_ok(36, 0, |c| c.p[0] = dir.cast_mut()) }.u[0] as u32
}

#[cfg(feature = "host-pg")]
#[inline]
pub(crate) unsafe fn r3_host_seg_index_nfields_pg(
    index: *mut c_void,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    #[cfg(feature = "host-pg")]
    {
        let mut cfg = SiftAnalyzerConfig::zeroed();
        let st = unsafe { r3_host_analyzer_cfg_from_index(index, &raw mut cfg, err) };
        if st == SiftStatus::Ok {
            unsafe { *out = c_int::from(cfg.nfields) };
        }
        st
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (index, err);
        unsafe { *out = 0 };
        SiftStatus::Ok
    }
}

#[inline]
pub(crate) unsafe fn r3_host_analyzer_cfg_from_index(
    index: *mut c_void,
    cfg: *mut SiftAnalyzerConfig,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::pg_misc_api::sift_analyzer_config_from_index(index, cfg);
            #[cfg(not(feature = "host-pg"))]
            embed_analyzer_config_from_index(index, cfg);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_budget_check_label(
    bytes: usize,
    limit_kb: c_int,
    what: *const c_char,
    guc: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            bm25_budget_check(bytes, limit_kb, what, guc, ptr::null())
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_bulkdelete_stats_add(stats: *mut c_void, kept: i64, removed: i64) {
    let _ = unsafe {
        call_op_ok(36, 5, |c| {
            c.p[0] = stats;
            c.i[1] = kept;
            c.i[2] = removed;
        })
    };
}
