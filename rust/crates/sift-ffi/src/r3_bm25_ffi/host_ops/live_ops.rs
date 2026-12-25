//! Liveness, cache, and dir host op wrappers (split from `io_ops.rs`).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::{CRelFileLocator, CSiftExtent};
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op, call_op_ok};
use crate::bm25_engine::SiftAnalyzerConfig;
use crate::bm25_engine::bmw128::SiftLive2BoundEntryC;
use crate::bm25_simd::SiftGrp;
use crate::flip1_bm25::livebounds_api::CSiftLive2BoundsHdr;
use crate::flip1_bm25::{SiftCur, SiftSegEntry, SiftTermInfo};
use crate::r3_bm25_ffi::runs::CSiftSpoolRef;
use crate::r3_bm25_ffi::seg_abi::{
    CItemPointerData, CSiftDocSBRef, CSiftLive, CSiftLive2Dead, CSiftLive2HeaderData,
    CSiftSegHeaderData, CSiftSegment, CSiftSpoolPool, CSiftStreamReader,
};

/* ---- Liveness (op 34) ---- */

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
        call_op(
            34,
            0,
            |c| {
                c.p[0] = wt;
                c.u[0] = seg_gen;
                c.u[1] = u64::from(nsb);
                c.u[2] = nbits;
                c.p[1] = first.cast();
                c.p[2] = npages.cast();
            },
            err,
        )
        .0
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
        call_op(
            34,
            1,
            |c| {
                c.p[0] = wt;
                c.u[0] = seg_gen;
                c.u[1] = u64::from(nsb);
                c.u[2] = u64::from(nslots);
                c.p[1] = reg;
                c.p[2] = rows;
                c.b[0] = fields;
                c.p[3] = first.cast();
                c.p[4] = npages.cast();
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_dirty(
    l: *const CSiftLive,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            34,
            2,
            |c| {
                c.p[0] = l.cast_mut().cast();
                c.p[1] = out.cast();
            },
            err,
        )
        .0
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
        call_op(
            34,
            3,
            |c| {
                c.p[0] = l.cast_mut().cast();
                c.u[0] = off;
                c.u[1] = len as u64;
                c.p[1] = out.cast();
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live_ndead(
    l: *const CSiftLive,
    out: *mut u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(34, 4, |c| c.p[0] = l.cast_mut().cast(), err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[0] };
    }
    st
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
        call_op(
            34,
            5,
            |c| {
                c.p[0] = l.cast_mut().cast();
                c.u[0] = u64::from(sbidx);
                c.p[1] = dead.cast_mut().cast();
                c.i[1] = i64::from(nd);
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_header(
    l: *const CSiftLive,
    h: *mut CSiftLive2HeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            34,
            6,
            |c| {
                c.p[0] = l.cast_mut().cast();
                c.p[1] = h.cast();
            },
            err,
        )
        .0
    }
}

#[inline]
unsafe fn live2_p3(
    sub: i64,
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    p2: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            34,
            sub,
            &[l.cast_mut().cast(), h.cast_mut().cast(), p2],
            &[],
            &[],
            &[],
            err,
        )
        .0
    }
}

#[inline]
unsafe fn live2_bool(
    sub: i64,
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    p2: *mut c_void,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call_bool(
            34,
            sub,
            &[l.cast_mut().cast(), h.cast_mut().cast(), p2],
            &[],
            &[],
            &[],
            ok_out,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_live2_dirty(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { live2_p3(7, l, h, out.cast(), err) }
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
    let (st, c) = unsafe {
        super::host_call(
            34,
            8,
            &[l.cast_mut().cast(), h.cast_mut().cast(), len.cast()],
            &[],
            &[u64::from(sbidx)],
            &[],
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out_start = c.u[1] };
    }
    st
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
        super::host_call(
            34,
            9,
            &[
                l.cast_mut().cast(),
                h.cast_mut().cast(),
                bits.cast_mut().cast(),
                dead.cast(),
            ],
            &[i64::from(nd)],
            &[u64::from(sbidx)],
            &[],
            err,
        )
        .0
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
    let (st, c) = unsafe {
        super::host_call(
            34,
            10,
            &[l.cast_mut().cast(), h.cast_mut().cast()],
            &[],
            &[u64::from(slot)],
            &[],
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.u[1] as u32 };
    }
    st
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
        call_op(
            34,
            11,
            |c| {
                c.p[0] = l.cast_mut().cast();
                c.p[1] = h.cast_mut().cast();
                c.u[0] = u64::from(slot);
                c.u[1] = u64::from(nslots);
                c.p[2] = dead.cast_mut().cast();
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_mark_dirty(
    index: *mut c_void,
    entry: *mut SiftSegEntry,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            34,
            12,
            |c| {
                c.p[0] = index;
                c.p[1] = entry.cast();
            },
            err,
        )
        .0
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
    let (st, c) = unsafe {
        super::host_call(
            34,
            13,
            &[
                l.cast_mut().cast(),
                h.cast_mut().cast(),
                bounds_out.cast(),
                mcxt,
            ],
            &[],
            &[],
            &[],
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *n_out = c.u[0] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_live2_bounds_header(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    bh: *mut CSiftLive2BoundsHdr,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { live2_bool(14, l, h, bh.cast(), ok_out, err) }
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
        super::host_call(
            34,
            15,
            &[
                l.cast_mut().cast(),
                h.cast_mut().cast(),
                entries.cast_mut().cast(),
            ],
            &[],
            &[u64::from(nout), u64::from(ndead)],
            &[],
            err,
        )
        .0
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
    unsafe { live2_bool(16, l, h, out.cast(), ok_out, err) }
}

#[inline]
pub(crate) unsafe fn r3_host_live2_dead_all(
    l: *const CSiftLive,
    h: *const CSiftLive2HeaderData,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { live2_p3(17, l, h, out.cast(), err) }
}

/* ---- Cache, docdir, segcache, dir, misc (op 35..36) ---- */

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
        super::host_call_bool(
            35,
            0,
            &[seg.cast(), dir.cast(), rank_base.cast(), handle.cast()],
            &[],
            &[u64::from(nsb)],
            &[],
            out_hit,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_docdir_ready(handle: *mut c_void) {
    let _ = unsafe { call_op_ok(35, 1, |c| c.p[0] = handle) };
}

#[inline]
pub(crate) unsafe fn r3_seg_segcache_has(
    sr: *const CSiftStreamReader,
    kind: c_int,
    id: u64,
    size: usize,
) -> bool {
    unsafe {
        call_op_ok(35, 2, |c| {
            c.p[0] = sr.cast_mut().cast();
            c.i[1] = i64::from(kind);
            c.u[0] = id;
            c.u[1] = size as u64;
        })
    }
    .b[0]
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
        super::host_call_bool(
            35,
            3,
            &[seg.cast(), obj.cast(), handle.cast()],
            &[i64::from(kind)],
            &[id, size as u64],
            &[],
            out_hit,
            err,
        )
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_segcache_ready(handle: *mut c_void) {
    let _ = unsafe { call_op_ok(35, 4, |c| c.p[0] = handle) };
}

#[inline]
pub(crate) unsafe fn r3_host_segcache_can_keep(bytes: usize) -> bool {
    unsafe { call_op_ok(35, 5, |c| c.u[0] = bytes as u64) }.b[0]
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
        super::host_call_bool(
            35,
            6,
            &[sr.cast(), mcxt, obj.cast(), handle.cast()],
            &[i64::from(kind)],
            &[id, size as u64],
            &[],
            hit_out,
            err,
        )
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
    let _ = unsafe { call_op_ok(35, 8, |_| {}) };
}

#[inline]
pub(crate) unsafe fn r3_host_cache_unlock() {
    let _ = unsafe { call_op_ok(35, 9, |_| {}) };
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
        call_op(
            36,
            3,
            |c| {
                c.p[0] = index;
                c.p[1] = cfg.cast();
            },
            err,
        )
        .0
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
        call_op(
            36,
            4,
            |c| {
                c.u[0] = bytes as u64;
                c.i[1] = i64::from(limit_kb);
                c.p[0] = what.cast_mut().cast();
                c.p[1] = guc.cast_mut().cast();
                c.p[2] = ptr::null_mut();
            },
            err,
        )
        .0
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
