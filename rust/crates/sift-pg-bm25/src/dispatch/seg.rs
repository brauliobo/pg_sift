use crate::SiftSegEntry;
use crate::bm25::sift_wt_write_seghdr;
use crate::dispatch::host_try;
use crate::seg_abi::{CSiftSegHeaderData, CSiftStreamReader};
#[cfg(not(feature = "host-pg"))]
use core::ffi::c_void;
use core::ffi::{c_char, c_int};
use core::ptr;
use sift_abi::HostRel;
use sift_abi::ffi::CSiftExtent;
use sift_host::SiftError;
use sift_pg_base::abi::engine::CStreamWriter;
#[cfg(feature = "host-pg")]
use sift_pg_base::pg::{context, mcxt::mcxt_current};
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
    fn embed_sw_write(sw: *mut sift_pg_base::abi::engine::CStreamWriter, src: *const u8, len: usize);
    #[link_name = "sift_sw_finish"]
    fn embed_sw_finish(sw: *mut sift_pg_base::abi::engine::CStreamWriter, n: *mut c_int) -> *mut CSiftExtent;
    #[link_name = "sift_seg_read_header"]
    fn embed_seg_read_header(index: *mut HostRel, entry: *const SiftSegEntry) -> *mut CSiftSegHeaderData;
    #[link_name = "sift_sr_init"]
    fn embed_sr_init(
        sr: *mut CSiftStreamReader,
        index: *mut HostRel,
        extents: *const CSiftExtent,
        nextents: c_int,
        seg_gen: u64,
    );
    #[link_name = "sift_sr_get"]
    fn embed_sr_get(sr: *mut CSiftStreamReader, off: u64, len: usize, scratch: *mut c_void) -> *const c_void;
    #[link_name = "sift_sr_unlock"]
    fn embed_sr_unlock(sr: *mut CSiftStreamReader);
    #[link_name = "sift_sr_release"]
    fn embed_sr_release(sr: *mut CSiftStreamReader);
}
/* ---- Segment error reporters (op 30) ---- */
#[inline]
pub(crate) unsafe fn seg_corrupt_msg(index: &HostRel, seg_gen: u64, msg: *const c_char) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 0, p0: index.as_ptr(), u0: seg_gen, p1: msg.cast_mut()).try_call()
    }
}
#[inline]
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn seg_corrupt_hdr(
    index: &HostRel,
    seg_gen: u64,
    h_gen: u64,
    ndocs: u64,
    sb_lo: u32,
    sb_hi: u32,
    avgdl_ref: f32,
) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 1, p0: index.as_ptr(), u0: seg_gen, u1: h_gen, u2: ndocs, u3: u64::from(sb_lo), u4: u64::from(sb_hi), f0: f64::from(avgdl_ref))
        .try_call()
    }
}
#[inline]
pub(crate) unsafe fn seg_bad_format_err(index: &HostRel, fmt: u8, max_fmt: u8) -> Result<(), SiftError> {
    unsafe {
        pg_leaf!(crate::dispatch::Bm25Corrupt; i0: 2, p0: index.as_ptr(), u0: u64::from(fmt), u1: u64::from(max_fmt))
            .try_call()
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
crate::dispatch::bm25_dual_try! {
    out seg_sw_begin(wt: *mut sift_abi::HostWriteTarget, seg_gen: u64) -> *mut sift_pg_base::abi::engine::CStreamWriter
        => pg: crate::bm25::sift_sw_begin(wt, seg_gen);
           embed: embed_sw_begin(wt, seg_gen);
    out seg_read_header(index: *mut HostRel, entry: *const SiftSegEntry) -> *mut CSiftSegHeaderData
        => pg: crate::bm25::sift_seg_read_header(&*index, &*entry.cast(), context(mcxt_current())).as_mut_ptr().cast();
           embed: embed_seg_read_header(index, entry);
}
crate::dispatch::bm25_dual_try! {
    void seg_sr_init(sr: *mut CSiftStreamReader, index: *mut HostRel, extents: *const CSiftExtent, nextents: c_int, seg_gen: u64)
        => pg: crate::bm25::sift_sr_init(sr.cast(), index, extents, nextents, seg_gen);
           embed: embed_sr_init(sr, index, extents, nextents, seg_gen);
}
crate::dispatch::bm25_dual_try! {
    safe seg_sw_write(sw: &mut CStreamWriter, src: &[u8]) -> ()
        => pg: crate::bm25::sift_sw_write(sw, src.as_ptr().cast(), src.len());
           embed: embed_sw_write(sw, src.as_ptr(), src.len());
    safe seg_sw_finish(sw: &mut CStreamWriter) -> (*mut CSiftExtent, c_int)
        => pg: { let mut n = 0; (crate::bm25::sift_sw_finish(sw, &mut n), n) };
           embed: { let mut n = 0; (embed_sw_finish(sw, &mut n), n) };
    safe seg_sr_read(sr: &mut CSiftStreamReader, off: u64, dst: &mut [u8]) -> ()
        => pg: { let (len, out, sr) = (dst.len(), dst.as_mut_ptr(), ptr::from_mut(sr)); copy_stream(crate::bm25::sift_sr_get(sr.cast(), off, len, out.cast()).cast(), out, len); crate::bm25::sift_sr_unlock(sr.cast()); };
           embed: { let (len, out) = (dst.len(), dst.as_mut_ptr()); copy_stream(embed_sr_get(sr, off, len, out.cast()).cast(), out, len); embed_sr_unlock(sr); };
}
/// Copies what the stream reader returned, unless it wrote `out` itself.
///
/// # Safety
/// `src` and `out` must hold `len` bytes.
unsafe fn copy_stream(src: *const u8, out: *mut u8, len: usize) {
    if src != out.cast_const() {
        // SAFETY: the caller upholds the contract.
        unsafe { sift_pg_base::guard::copy_opt(src, out, len) };
    }
}
#[inline]
pub(crate) fn seg_sw_tell(sw: &CStreamWriter) -> u64 {
    #[cfg(feature = "host-pg")]
    {
        sw.pos
    }
    #[cfg(not(feature = "host-pg"))]
    {
        // SAFETY: the writer is open.
        unsafe { embed_sw_tell(sw) }
    }
}
/// # Safety
/// `wt` must be an open write target.
#[inline]
pub(crate) unsafe fn seg_wt_write_seghdr(
    wt: *mut sift_abi::HostWriteTarget,
    hdr: &CSiftSegHeaderData,
    ext: &[CSiftExtent],
) -> Result<u32, SiftError> {
    let hdr = ptr::from_ref(hdr).cast();
    // SAFETY: the caller upholds the contract.
    unsafe { host_try(|| sift_wt_write_seghdr(wt, hdr, ext.as_ptr().cast(), ext.len() as u32, ptr::null(), 0)) }
}
#[inline]
pub(crate) fn seg_sr_unlock(sr: &mut CSiftStreamReader) {
    // SAFETY: the reader is open.
    let _ = unsafe {
        host_try(|| {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_unlock(ptr::from_mut(sr).cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_unlock(sr);
        })
    };
}
#[inline]
pub(crate) fn seg_sr_release(sr: &mut CSiftStreamReader) {
    // SAFETY: the reader is open.
    let _ = unsafe {
        host_try(|| {
            #[cfg(feature = "host-pg")]
            crate::bm25::sift_sr_release(ptr::from_mut(sr).cast());
            #[cfg(not(feature = "host-pg"))]
            embed_sr_release(sr);
        })
    };
}
