use crate::bm25::{sift_sw_write_spool, sift_wt_write_seghdr};
use crate::dispatch::{host_try_out, host_try_void};
use crate::seg_abi::{CItemPointerData, CSiftSegHeaderData, CSiftStreamReader};
use crate::{SiftSegEntry, SiftTermInfo};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::ffi::CSiftExtent;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg_leaf;
#[cfg(not(feature = "host-pg"))]
unsafe extern "C" {
    #[link_name = "sift_wt_bm25_f21"]
    fn embed_wt_bm25_f21(wt: *const sift_abi::HostWriteTarget) -> bool;
    #[link_name = "sift_sw_begin"]
    fn embed_sw_begin(
        wt: *mut sift_abi::HostWriteTarget,
        seg_gen: u64,
    ) -> *mut sift_pg_base::abi::engine::CStreamWriter;
    #[link_name = "sift_sw_tell"]
    fn embed_sw_tell(sw: *const sift_pg_base::abi::engine::CStreamWriter) -> u64;
    #[link_name = "sift_sw_write"]
    fn embed_sw_write(
        sw: *mut sift_pg_base::abi::engine::CStreamWriter,
        src: *const u8,
        len: usize,
    );
    #[link_name = "sift_sw_finish"]
    fn embed_sw_finish(
        sw: *mut sift_pg_base::abi::engine::CStreamWriter,
        n: *mut c_int,
    ) -> *mut CSiftExtent;
    #[link_name = "sift_attr_src"]
    fn embed_attr_src(
        wt: *mut sift_abi::HostWriteTarget,
        mcxt: *mut sift_abi::HostMemCtx,
    ) -> *mut c_void;
    #[link_name = "sift_seg_read_header"]
    fn embed_seg_read_header(
        index: *mut HostRel,
        entry: *const SiftSegEntry,
    ) -> *mut CSiftSegHeaderData;
    #[link_name = "sift_sr_init"]
    fn embed_sr_init(
        sr: *mut CSiftStreamReader,
        index: *mut HostRel,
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
pub(crate) unsafe fn seg_corrupt_msg(
    index: *mut HostRel,
    seg_gen: u64,
    msg: *const c_char,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 0, p0: index, u0: seg_gen, p1: msg.cast_mut())
            .with_status(err)
            .0
    }
}
pub(crate) struct SegCorruptHdrArgs<'a0> {
    pub(crate) index: *mut HostRel,
    pub(crate) seg_gen: u64,
    pub(crate) h_gen: u64,
    pub(crate) ndocs: u64,
    pub(crate) sb_lo: u32,
    pub(crate) sb_hi: u32,
    pub(crate) avgdl_ref: f32,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn seg_corrupt_hdr(
    SegCorruptHdrArgs {
        index,
        seg_gen,
        h_gen,
        ndocs,
        sb_lo,
        sb_hi,
        avgdl_ref,
        err,
    }: SegCorruptHdrArgs<'_>,
) -> SiftStatus {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 1, p0: index, u0: seg_gen, u1: h_gen, u2: ndocs, u3: u64::from(sb_lo), u4: u64::from(sb_hi), f0: f64::from(avgdl_ref))
        .with_status(err)
        .0
    }
}
#[inline]
pub(crate) unsafe fn seg_bad_format_err(
    index: *mut HostRel,
    fmt: u8,
    max_fmt: u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 2, p0: index, u0: u64::from(fmt), u1: u64::from(max_fmt))
        .with_status(err)
        .0
    }
}
/* ---- Stream writer & reader (direct under pg_try) ---- */
#[inline]
pub(crate) unsafe fn seg_wt_bm25_f21(wt: *mut sift_abi::HostWriteTarget) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe { crate::bm25::sift_wt_bm25_f21(wt) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        unsafe { embed_wt_bm25_f21(wt) }
    }
}
#[inline]
pub(crate) unsafe fn seg_sw_begin(
    wt: *mut sift_abi::HostWriteTarget,
    seg_gen: u64,
    out: *mut *mut sift_pg_base::abi::engine::CStreamWriter,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::sift_sw_begin(wt, seg_gen)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_sw_begin(wt, seg_gen)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_sw_tell(sw: *const sift_pg_base::abi::engine::CStreamWriter) -> u64 {
    unsafe {
        #[cfg(feature = "host-pg")]
        {
            (*sw).pos
        }
        #[cfg(not(feature = "host-pg"))]
        {
            embed_sw_tell(sw)
        }
    }
}
#[inline]
pub(crate) unsafe fn seg_sw_write(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    src: *const u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sw_write(sw, src.cast(), len);
            #[cfg(not(feature = "host-pg"))]
            embed_sw_write(sw, src, len);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_sw_write_spool(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    sp: *mut sift_abi::handles::SiftAggSpec,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || sift_sw_write_spool(sw, sp.cast())) }
}
#[inline]
pub(crate) unsafe fn seg_sw_finish(
    sw: *mut sift_pg_base::abi::engine::CStreamWriter,
    out_ext: *mut *mut CSiftExtent,
    out_n: *mut c_int,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            let mut n: c_int = 0;
            #[cfg(feature = "host-pg")]
            let ext = crate::bm25::sift_sw_finish(sw, &mut n);
            #[cfg(not(feature = "host-pg"))]
            let ext = embed_sw_finish(sw, &mut n);
            *out_ext = ext;
            *out_n = n;
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_wt_write_seghdr(
    wt: *mut sift_abi::HostWriteTarget,
    hdr: *const CSiftSegHeaderData,
    ext: *const CSiftExtent,
    n: c_int,
    out_blk: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out_blk, err, || {
            sift_wt_write_seghdr(wt, hdr.cast(), ext.cast(), n as u32, ptr::null(), 0)
        })
    }
}
#[inline]
pub(crate) unsafe fn pg_attr_src_try(
    wt: *mut sift_abi::HostWriteTarget,
    mcxt: *mut sift_abi::HostMemCtx,
    out: &mut *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::index_access::doc::sift_attr_src(wt, mcxt).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_attr_src(wt, mcxt)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_read_header(
    index: *mut HostRel,
    entry: *const SiftSegEntry,
    out: *mut *mut CSiftSegHeaderData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_out(out, err, || {
            #[cfg(feature = "host-pg")]
            {
                crate::bm25::sift_seg_read_header(index, entry.cast()).cast()
            }
            #[cfg(not(feature = "host-pg"))]
            {
                embed_seg_read_header(index, entry)
            }
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_sr_init(
    sr: *mut CSiftStreamReader,
    index: *mut HostRel,
    extents: *const CSiftExtent,
    nextents: c_int,
    seg_gen: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_init(sr.cast(), index, extents, nextents, seg_gen);
            #[cfg(not(feature = "host-pg"))]
            embed_sr_init(sr, index, extents, nextents, seg_gen);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_sr_read(
    sr: *mut CSiftStreamReader,
    off: u64,
    len: usize,
    dst: *mut u8,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        host_try_void(err, || {
            #[cfg(feature = "host-pg")]
            let src = crate::bm25::sift_sr_get(sr.cast(), off, len, dst.cast());
            #[cfg(not(feature = "host-pg"))]
            let src = embed_sr_get(sr, off, len, dst.cast());
            if src != dst.cast_const().cast() {
                ptr::copy_nonoverlapping(src.cast::<u8>(), dst.cast::<u8>(), len);
            }
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_unlock(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_unlock(sr);
        })
    }
}
#[inline]
pub(crate) unsafe fn seg_sr_unlock(sr: *mut CSiftStreamReader) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_unlock(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_unlock(sr);
        })
    };
}
#[inline]
pub(crate) unsafe fn seg_sr_release(sr: *mut CSiftStreamReader) {
    let mut eb = SiftErrBuf::default();
    let _ = unsafe {
        host_try_void(&raw mut eb, || {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_release(sr.cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_release(sr);
        })
    };
}
/* ---- Direct callback trampolines (under pg_try) ---- */
#[inline]
pub(crate) unsafe fn seg_call_progress(
    cb: unsafe extern "C" fn(*mut c_void, u64),
    arg: *mut c_void,
    ndocs: u64,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, ndocs)) }
}
pub(crate) struct SegCallAttrFetchArgs<'a0> {
    pub(crate) cb: unsafe extern "C" fn(*mut c_void, u32, *const u16, c_int, *mut i64, *mut u8),
    pub(crate) arg: *mut c_void,
    pub(crate) blk: u32,
    pub(crate) offs: *const u16,
    pub(crate) n: c_int,
    pub(crate) vals: *mut i64,
    pub(crate) st: *mut u8,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn seg_call_attr_fetch(
    SegCallAttrFetchArgs {
        cb,
        arg,
        blk,
        offs,
        n,
        vals,
        st,
        err,
    }: SegCallAttrFetchArgs<'_>,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, blk, offs, n, vals, st)) }
}
#[inline]
pub(crate) unsafe fn seg_call_attr_close(
    cb: unsafe extern "C" fn(*mut c_void),
    arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg)) }
}
#[inline]
pub(crate) unsafe fn seg_call_read_term(
    cb: unsafe extern "C" fn(*mut c_void, *mut c_void, usize),
    arg: *mut c_void,
    out: *mut u8,
    len: usize,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, out.cast(), len)) }
}
#[inline]
pub(crate) unsafe fn seg_call_bulkdelete_cb(
    cb: unsafe extern "C" fn(*mut CItemPointerData, *mut c_void) -> bool,
    tid: *mut CItemPointerData,
    state: *mut c_void,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_out(out, err, || cb(tid, state)) }
}
#[inline]
pub(crate) unsafe fn seg_sink_docs(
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
pub(crate) unsafe fn seg_sink_term(
    cb: unsafe extern "C" fn(*mut c_void, *const u8, c_int, *const SiftTermInfo),
    arg: *mut c_void,
    term: *const u8,
    len: c_int,
    info: *const SiftTermInfo,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, term, len, info)) }
}
pub(crate) struct SegSinkPostingsArgs<'a0> {
    pub(crate) cb: unsafe extern "C" fn(
        *mut c_void,
        *const u64,
        *const u8,
        *const u16,
        *const u8,
        *const u32,
        c_int,
    ),
    pub(crate) arg: *mut c_void,
    pub(crate) keys: *const u64,
    pub(crate) tf: *const u8,
    pub(crate) dl: *const u16,
    pub(crate) pos: *const u8,
    pub(crate) plen: *const u32,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
#[inline]
pub(crate) unsafe fn seg_sink_postings(
    SegSinkPostingsArgs {
        cb,
        arg,
        keys,
        tf,
        dl,
        pos,
        plen,
        n,
        err,
    }: SegSinkPostingsArgs<'_>,
) -> SiftStatus {
    unsafe { host_try_void(err, || cb(arg, keys, tf, dl, pos, plen, n)) }
}
