//! Segment writer/reader/callback host op wrappers under `r3_host_try`.

use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::ffi::CSiftExtent;
use sift_abi::{SiftErrBuf, SiftStatus};

use super::{call_op, host_try_out, host_try_void};
use crate::bm25::seg_abi::{CItemPointerData, CSiftSegHeaderData, CSiftStreamReader};
use crate::flip1_bm25::{SiftSegEntry, SiftTermInfo};

use crate::sys::runtime::stream::{sift_sw_write_spool, sift_wt_write_seghdr};

#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    #[link_name = "sift_wt_bm25_f21"]
    fn embed_wt_bm25_f21(wt: *const c_void) -> bool;
    #[link_name = "sift_sw_begin"]
    fn embed_sw_begin(wt: *mut c_void, seg_gen: u64) -> *mut c_void;
    #[link_name = "sift_sw_tell"]
    fn embed_sw_tell(sw: *const c_void) -> u64;
    #[link_name = "sift_sw_write"]
    fn embed_sw_write(sw: *mut c_void, src: *const c_void, len: usize);
    #[link_name = "sift_sw_finish"]
    fn embed_sw_finish(sw: *mut c_void, n: *mut c_int) -> *mut CSiftExtent;
    #[link_name = "sift_attr_src"]
    fn embed_attr_src(wt: *mut c_void, mcxt: *mut c_void) -> *mut c_void;
    #[link_name = "sift_seg_read_header"]
    fn embed_seg_read_header(
        index: *mut c_void,
        entry: *const SiftSegEntry,
    ) -> *mut CSiftSegHeaderData;
    #[link_name = "sift_sr_init"]
    fn embed_sr_init(
        sr: *mut CSiftStreamReader,
        index: *mut c_void,
        extents: *const CSiftExtent,
        nextents: c_int,
        seg_gen: u64,
    );
    #[link_name = "sift_sr_get"]
    fn embed_sr_get(
        sr: *mut CSiftStreamReader,
        off: u64,
        len: usize,
        scratch: *mut c_void,
    ) -> *const c_void;
    #[link_name = "sift_sr_unlock"]
    fn embed_sr_unlock(sr: *mut CSiftStreamReader);
    #[link_name = "sift_sr_release"]
    fn embed_sr_release(sr: *mut CSiftStreamReader);
}

/* ---- Segment error reporters (op 30) ---- */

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

/* ---- Stream writer & reader (direct under r3_host_try) ---- */

#[inline]
pub(crate) unsafe fn r3_seg_wt_bm25_f21(wt: *mut c_void) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_core_ffi::crt::io_stream::sift_wt_bm25_f21(wt) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_wt_bm25_f21(wt) }
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_begin(
    wt: *mut c_void,
    seg_gen: u64,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::r3_core_ffi::crt::io_stream::sift_sw_begin(wt, seg_gen).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_sw_begin(wt, seg_gen)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_tell(sw: *const c_void) -> u64 {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::r3_core_ffi::writer::sift_sw_tell(sw.cast()) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_sw_tell(sw) }
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_write(
    sw: *mut c_void,
    src: *const c_void,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_core_ffi::crt::io_stream::sift_sw_write(sw.cast(), src, len);
            #[cfg(not(feature = "host-pg"))]
            embed_sw_write(sw, src, len);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_write_spool(
    sw: *mut c_void,
    sp: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_sw_write_spool(sw, sp)) }
}

#[inline]
pub(crate) unsafe fn r3_seg_sw_finish(
    sw: *mut c_void,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            let mut n: c_int = 0;
            #[cfg(feature = "host-pg")]
            let ext = crate::r3_core_ffi::crt::io_stream::sift_sw_finish(sw.cast(), &mut n).cast();
            #[cfg(not(feature = "host-pg"))]
            let ext = embed_sw_finish(sw, &mut n);
            *out_ext = ext;
            *out_n = n;
        })
    }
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
    unsafe {
        host_try_out(out_blk, err, || {
            sift_wt_write_seghdr(wt, hdr.cast(), ext.cast(), n as u32, ptr::null(), 0)
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_host_attr_src_try(
    wt: *mut c_void,
    mcxt: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::pg_a::doc::sift_attr_src(wt, mcxt).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_attr_src(wt, mcxt)
            }
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_read_header(
    index: *mut c_void,
    entry: *const SiftSegEntry,
    out: *mut *mut CSiftSegHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::r3_f1_ct_ffi::core_f1_live::sift_seg_read_header(index, entry.cast()).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_seg_read_header(index, entry)
            }
        })
    }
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
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::r3_core_ffi::crt::io_reader::sift_sr_init(
                sr.cast(),
                index,
                extents.cast(),
                nextents,
                seg_gen,
            );
            #[cfg(not(feature = "host-pg"))]
            embed_sr_init(sr, index, extents, nextents, seg_gen);
        })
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
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            let src = crate::r3_core_ffi::crt::io_reader::sift_sr_get(sr.cast(), off, len, dst);
            #[cfg(not(feature = "host-pg"))]
            let src = embed_sr_get(sr, off, len, dst);
            if src != dst.cast_const() {
                ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), len);
            }
            #[cfg(feature = "host-pg")]
            crate::r3_core_ffi::reader::sift_sr_unlock(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_unlock(sr);
        })
    }
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_unlock(sr: *mut CSiftStreamReader) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            #[cfg(feature = "host-pg")]
            crate::r3_core_ffi::reader::sift_sr_unlock(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_unlock(sr);
        })
    };
}

#[inline]
pub(crate) unsafe fn r3_seg_sr_release(sr: *mut CSiftStreamReader) {
    let mut eb = SiftErrBuf::zeroed();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            #[cfg(feature = "host-pg")]
            crate::r3_core_ffi::reader::sift_sr_release(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_release(sr);
        })
    };
}

/* ---- Direct callback trampolines (under r3_host_try) ---- */

#[inline]
pub(crate) unsafe fn r3_seg_call_progress(
    cb: unsafe extern "C" fn(*mut c_void, u64),
    arg: *mut c_void,
    ndocs: u64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, ndocs)) }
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
    unsafe { host_try_void(err, || cb(arg, blk, offs, n, vals, st)) }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_attr_close(
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg)) }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_read_term(
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
    out: *mut u8,
    len: usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, out.cast(), len)) }
}

#[inline]
pub(crate) unsafe fn r3_seg_call_bulkdelete_cb(
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    tid: *mut CItemPointerData,
    state: *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(tid, state)) }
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
    unsafe { host_try_void(err, || cb(arg, keys, dl, fdl, n)) }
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
    unsafe { host_try_void(err, || cb(arg, term, len, info)) }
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
    unsafe { host_try_void(err, || cb(arg, keys, tf, dl, pos, plen, n)) }
}
