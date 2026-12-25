//! Segment writer/reader/callback host op wrappers (split from `io_ops.rs`).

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

/* ---- Segment errors, SW, SR, callbacks, liveness, cache, dir (op 30..36) ---- */

#[inline]
pub(crate) unsafe fn r3_seg_corrupt_msg(
    index: *mut c_void,
    seg_gen: u64,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            30,
            0,
            |c| {
                c.p[0] = index;
                c.u[0] = seg_gen;
                c.p[1] = msg.cast_mut().cast();
            },
            err,
        )
        .0
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_corrupt_hdr(
    index: *mut c_void,
    seg_gen: u64,
    h_gen: u64,
    ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    avgdl_ref: f32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            30,
            1,
            |c| {
                c.p[0] = index;
                c.u[0] = seg_gen;
                c.u[1] = h_gen;
                c.u[2] = ndocs;
                c.u[3] = u64::from(sb_lo);
                c.u[4] = u64::from(sb_hi);
                c.f[0] = f64::from(avgdl_ref);
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_bad_format_err(
    index: *mut c_void,
    fmt: u8,
    max_fmt: u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            30,
            2,
            |c| {
                c.p[0] = index;
                c.u[0] = u64::from(fmt);
                c.u[1] = u64::from(max_fmt);
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_wt_bm25_f21(wt: *mut c_void) -> bool {
    unsafe { call_op_ok(31, 0, |c| c.p[0] = wt) }.b[0]
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { super::host_call(31, 1, &[wt], &[], &[seg_gen], &[], err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[1] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_tell(sw: *const c_void) -> u64 {
    unsafe { call_op_ok(31, 2, |c| c.p[0] = sw.cast_mut()) }.u[0]
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_write(
    sw: *mut c_void,
    src: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            31,
            3,
            |c| {
                c.p[0] = sw;
                c.p[1] = src.cast_mut();
                c.u[0] = len as u64;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_write_spool(
    sw: *mut c_void,
    sp: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            31,
            4,
            |c| {
                c.p[0] = sw;
                c.p[1] = sp;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_finish(
    sw: *mut c_void,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { call_op(31, 5, |c| c.p[0] = sw, err) };
    if st == SiftStatus::Ok {
        unsafe {
            *out_ext = c.p[1].cast();
            *out_n = c.i[1] as c_int;
        }
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_seg_wt_write_seghdr(
    wt: *mut c_void,
    hdr: *const CSiftSegHeaderData,
    ext: *const CSiftExtent,
    n: c_int,
    out_blk: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            31,
            6,
            |c| {
                c.p[0] = wt;
                c.p[1] = hdr.cast_mut().cast();
                c.p[2] = ext.cast_mut().cast();
                c.i[1] = i64::from(n);
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out_blk = c.u[0] as u32 };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_host_attr_src_try(
    wt: *mut c_void,
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe { super::host_call(31, 7, &[wt, mcxt], &[], &[], &[], err) };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2] };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_seg_read_header(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    out: *mut *mut CSiftSegHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            32,
            0,
            |c| {
                c.p[0] = index;
                c.p[1] = entry.cast_mut().cast();
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.p[2].cast() };
    }
    st
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_init(
    sr: *mut CSiftStreamReader,
    index: *mut c_void,
    extents: *const CSiftExtent,
    nextents: c_int,
    seg_gen: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            32,
            1,
            &[sr.cast(), index, extents.cast_mut().cast()],
            &[i64::from(nextents)],
            &[seg_gen],
            &[],
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_read(
    sr: *mut CSiftStreamReader,
    off: u64,
    len: usize,
    dst: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            32,
            2,
            |c| {
                c.p[0] = sr.cast();
                c.u[0] = off;
                c.u[1] = len as u64;
                c.p[1] = dst;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_unlock(sr: *mut CSiftStreamReader) {
    let _ = unsafe { call_op_ok(32, 3, |c| c.p[0] = sr.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_release(sr: *mut CSiftStreamReader) {
    let _ = unsafe { call_op_ok(32, 4, |c| c.p[0] = sr.cast()) };
}

#[inline]
pub(crate) unsafe fn r3_seg_call_progress(
    cb: unsafe extern "C" fn(*mut c_void, u64),
    arg: *mut c_void,
    ndocs: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            33,
            0,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.p[1] = arg;
                c.u[0] = ndocs;
            },
            err,
        )
        .0
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_call_attr_fetch(
    cb: unsafe extern "C" fn(*mut c_void, u32, *const u16, c_int, *mut i64, *mut u8),
    arg: *mut c_void,
    blk: u32,
    offs: *const u16,
    n: c_int,
    vals: *mut i64,
    st: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            33,
            1,
            &[
                cb as *mut c_void,
                arg,
                offs.cast_mut().cast(),
                vals.cast(),
                st.cast(),
            ],
            &[i64::from(n)],
            &[u64::from(blk)],
            &[],
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_attr_close(
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            33,
            2,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.p[1] = arg;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_read_term(
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
    out: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        call_op(
            33,
            3,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.p[1] = arg;
                c.p[2] = out.cast();
                c.u[0] = len as u64;
            },
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_bulkdelete_cb(
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    tid: *mut CItemPointerData,
    state: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (st, c) = unsafe {
        call_op(
            33,
            4,
            |c| {
                c.p[0] = cb as *mut c_void;
                c.p[1] = tid.cast();
                c.p[2] = state;
            },
            err,
        )
    };
    if st == SiftStatus::Ok {
        unsafe { *out = c.b[0] };
    }
    st
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_sink_docs(
    cb: unsafe extern "C" fn(*mut c_void, *const u64, *const u16, *const u16, c_int),
    arg: *mut c_void,
    keys: *const u64,
    dl: *const u16,
    fdl: *const u16,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            33,
            5,
            &[
                cb as *mut c_void,
                arg,
                keys.cast_mut().cast(),
                dl.cast_mut().cast(),
                fdl.cast_mut().cast(),
            ],
            &[i64::from(n)],
            &[],
            &[],
            err,
        )
        .0
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sink_term(
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo),
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        super::host_call(
            33,
            6,
            &[
                cb as *mut c_void,
                arg,
                term.cast_mut().cast(),
                info.cast_mut().cast(),
            ],
            &[i64::from(len)],
            &[],
            &[],
            err,
        )
        .0
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn r3_seg_sink_postings(
    cb: unsafe extern "C" fn(
        *mut c_void,
        *const u64,
        *const u8,
        *const u16,
        *const u8,
        *const u32,
        c_int,
    ),
    arg: *mut c_void,
    keys: *const u64,
    tf: *const u8,
    dl: *const u16,
    pos: *const u8,
    plen: *const u32,
    n: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let p = [
        cb as *mut c_void,
        arg,
        keys.cast_mut().cast(),
        tf.cast_mut().cast(),
        dl.cast_mut().cast(),
        pos.cast_mut().cast(),
        plen.cast_mut().cast(),
    ];
    unsafe { super::host_call(33, 7, &p, &[i64::from(n)], &[], &[], err).0 }
}
