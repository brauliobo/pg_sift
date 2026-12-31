//! Block compression with lz4 and zstd. Without them, as in the embedded hosts, no codec is available.
#[cfg(feature = "host-pg")]
use crate::abi::consts::SIFT_ZSTD_DICT_MIN_BYTES;
#[cfg(feature = "host-pg")]
use crate::abi::consts::SIFT_ZSTD_L2_LEVEL;
#[cfg(feature = "host-pg")]
use crate::c::{sift_host_alloc, sift_host_free};
#[cfg(feature = "host-pg")]
use core::cell::RefCell;
use core::ffi::{c_int, c_uint};
#[cfg(feature = "host-pg")]
use core::ptr;
use sift_abi::format::{SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD};
#[cfg(feature = "host-pg")]
use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_host::SiftError;
#[cfg(feature = "host-pg")]
const LZ4_MAX_INPUT_SIZE: usize = 0x7E00_0000;
#[cfg(feature = "host-pg")]
const SIFT_ZSTD_DICT_MIN_SAMPLES: c_uint = 64;
#[cfg(feature = "host-pg")]
const ZSTD_RESET_SESSION_AND_PARAMETERS: c_int = 3;
#[cfg(feature = "host-pg")]
const ZSTD_DLM_BY_REF: c_int = 1;
#[cfg(feature = "host-pg")]
const ZSTD_DCT_AUTO: c_int = 0;
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ZstdCompressionParameters {
    window_log: c_uint,
    chain_log: c_uint,
    hash_log: c_uint,
    search_log: c_uint,
    min_match: c_uint,
    target_length: c_uint,
    strategy: c_int,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ZstdInBuffer {
    src: *const u8,
    size: usize,
    pos: usize,
}
#[cfg(feature = "host-pg")]
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct ZstdOutBuffer {
    dst: *mut u8,
    size: usize,
    pos: usize,
}
#[cfg(feature = "host-pg")]
unsafe extern "C" {
    fn sift_host_codec_context() -> *mut HostMemCtx;
    safe fn LZ4_compressBound(input_size: c_int) -> c_int;
    fn LZ4_compress_default(src: *const u8, dst: *mut u8, src_size: c_int, dst_capacity: c_int) -> c_int;
    fn LZ4_compress_HC(
        src: *const u8,
        dst: *mut u8,
        src_size: c_int,
        dst_capacity: c_int,
        compression_level: c_int,
    ) -> c_int;
    fn LZ4_decompress_safe(src: *const u8, dst: *mut u8, compressed_size: c_int, dst_capacity: c_int) -> c_int;
    fn LZ4_decompress_safe_partial(
        src: *const u8,
        dst: *mut u8,
        compressed_size: c_int,
        target_output_size: c_int,
        dst_capacity: c_int,
    ) -> c_int;
    fn ZSTD_compressBound(src_size: usize) -> usize;
    fn ZSTD_isError(code: usize) -> c_uint;
    fn ZSTD_createCCtx() -> *mut sift_abi::handles::ZstdCCtx;
    fn ZSTD_freeCCtx(cctx: *mut sift_abi::handles::ZstdCCtx) -> usize;
    fn ZSTD_initStaticCCtx(workspace: *mut u8, workspace_size: usize) -> *mut sift_abi::handles::ZstdCCtx;
    fn ZSTD_estimateCCtxSize(max_compression_level: c_int) -> usize;
    fn ZSTD_estimateCCtxSize_usingCParams(c_params: ZstdCompressionParameters) -> usize;
    fn ZSTD_getCParams(
        compression_level: c_int,
        estimated_src_size: u64,
        dict_size: usize,
    ) -> ZstdCompressionParameters;
    fn ZSTD_CCtx_reset(cctx: *mut sift_abi::handles::ZstdCCtx, reset: c_int) -> usize;
    fn ZSTD_CCtx_setCParams(cctx: *mut sift_abi::handles::ZstdCCtx, cparams: ZstdCompressionParameters) -> usize;
    fn ZSTD_compress2(
        cctx: *mut sift_abi::handles::ZstdCCtx,
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
    ) -> usize;
    fn ZSTD_compressCCtx(
        cctx: *mut sift_abi::handles::ZstdCCtx,
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
        compression_level: c_int,
    ) -> usize;
    fn ZSTD_compress(
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
        compression_level: c_int,
    ) -> usize;
    fn ZSTD_createDCtx() -> *mut sift_abi::handles::ZstdDCtx;
    fn ZSTD_freeDCtx(dctx: *mut sift_abi::handles::ZstdDCtx) -> usize;
    fn ZSTD_estimateDCtxSize() -> usize;
    fn ZSTD_initStaticDCtx(workspace: *mut u8, workspace_size: usize) -> *mut sift_abi::handles::ZstdDCtx;
    fn ZSTD_decompressDCtx(
        dctx: *mut sift_abi::handles::ZstdDCtx,
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
    ) -> usize;
    fn ZSTD_decompress(dst: *mut u8, dst_capacity: usize, src: *const u8, src_size: usize) -> usize;
    fn ZSTD_decompressStream(
        zds: *mut sift_abi::handles::ZstdDCtx,
        output: *mut ZstdOutBuffer,
        input: *mut ZstdInBuffer,
    ) -> usize;
    fn ZDICT_trainFromBuffer(
        dict_buffer: *mut u8,
        dict_buffer_capacity: usize,
        samples_buffer: *const u8,
        samples_sizes: *const usize,
        nb_samples: c_uint,
    ) -> usize;
    fn ZDICT_isError(error_code: usize) -> c_uint;
    fn ZSTD_createCDict(
        dict_buffer: *const u8,
        dict_size: usize,
        compression_level: c_int,
    ) -> *mut sift_abi::handles::ZstdCDict;
    fn ZSTD_freeCDict(cdict: *mut sift_abi::handles::ZstdCDict) -> usize;
    fn ZSTD_estimateDDictSize(dict_size: usize, dict_load_method: c_int) -> usize;
    fn ZSTD_initStaticDDict(
        workspace: *mut u8,
        workspace_size: usize,
        dict_buffer: *const u8,
        dict_size: usize,
        dict_load_method: c_int,
        dict_content_type: c_int,
    ) -> *const sift_abi::handles::ZstdDDict;
    fn ZSTD_compress_usingCDict(
        cctx: *mut sift_abi::handles::ZstdCCtx,
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
        cdict: *const sift_abi::handles::ZstdCDict,
    ) -> usize;
    fn ZSTD_decompress_usingDDict(
        dctx: *mut sift_abi::handles::ZstdDCtx,
        dst: *mut u8,
        dst_capacity: usize,
        src: *const u8,
        src_size: usize,
        ddict: *const sift_abi::handles::ZstdDDict,
    ) -> usize;
}
#[cfg(feature = "host-pg")]
struct ZstdTls {
    pool_thread: bool,
    cctx: *mut sift_abi::handles::ZstdCCtx,
    cctx_work: *mut u8,
    cctx_size: usize,
    dctx: *mut sift_abi::handles::ZstdDCtx,
    dctx_work: *mut u8,
}
#[cfg(feature = "host-pg")]
impl ZstdTls {
    const fn new() -> Self {
        Self {
            pool_thread: false,
            cctx: ptr::null_mut(),
            cctx_work: ptr::null_mut(),
            cctx_size: 0,
            dctx: ptr::null_mut(),
            dctx_work: ptr::null_mut(),
        }
    }
}
#[cfg(all(feature = "host-pg", target_os = "linux"))]
unsafe extern "C" {
    fn gettid() -> c_int;
}
#[cfg(all(feature = "host-pg", target_os = "linux"))]
use crate::abi::externs::getpid;
#[cfg(all(feature = "host-pg", target_os = "macos"))]
unsafe extern "C" {
    fn pthread_main_np() -> c_int;
}
#[cfg(feature = "host-pg")]
fn is_worker_thread(pool_flag: bool) -> bool {
    if pool_flag {
        return true;
    }
    #[cfg(target_os = "linux")]
    {
        // On Linux, a PostgreSQL backend's main thread has tid == pid; spawned
        // worker pthreads (even without `sift_colz_thread_init`) must never
        // touch PostgreSQL MemoryContexts.
        // SAFETY: `getpid` and `gettid` are infallible, thread-safe libc calls.
        unsafe { gettid() != getpid() }
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: `pthread_main_np` is an infallible, thread-safe libc call.
        unsafe { pthread_main_np() == 0 }
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        false
    }
}
#[cfg(feature = "host-pg")]
thread_local! {
    static ZSTD_TLS: RefCell<ZstdTls> = const { RefCell::new(ZstdTls::new()) };
}
#[cfg(feature = "host-pg")]
fn zstd_cctx_for(need: usize) -> *mut sift_abi::handles::ZstdCCtx {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (pool_thread, cur_cctx, cur_size, old_work) = ZSTD_TLS.with(|cell| {
            let mut st = cell.borrow_mut();
            if is_worker_thread(st.pool_thread) {
                return (true, st.cctx, 0, ptr::null_mut());
            }
            if need <= st.cctx_size {
                return (false, st.cctx, st.cctx_size, ptr::null_mut());
            }
            let old = core::mem::replace(&mut st.cctx_work, ptr::null_mut());
            st.cctx = ptr::null_mut();
            st.cctx_size = 0;
            (false, ptr::null_mut(), 0, old)
        });
        if pool_thread {
            if !cur_cctx.is_null() {
                return cur_cctx;
            }
            let cctx = ZSTD_createCCtx();
            ZSTD_TLS.with(|cell| {
                cell.borrow_mut().cctx = cctx;
            });
            return cctx;
        }
        if need <= cur_size {
            return cur_cctx;
        }
        if !old_work.is_null() {
            sift_host_free(old_work);
        }
        let mut eb = SiftErrBuf::default();
        // `sift_host_alloc` uses `MCXT_ALLOC_NO_OOM` inside `SIFT_HOST_TRY`.
        let work = {
            let cx = sift_host_codec_context();
            sift_host_alloc(cx, ptr::null_mut(), need, 8, false, &mut eb)
        };
        let cctx = if !work.is_null() { ZSTD_initStaticCCtx(work, need) } else { ptr::null_mut() };
        let prev_work = ZSTD_TLS.with(|cell| {
            let mut st = cell.borrow_mut();
            let prev = core::mem::replace(&mut st.cctx_work, work);
            st.cctx = cctx;
            st.cctx_size = if cctx.is_null() { 0 } else { need };
            prev
        });
        if !prev_work.is_null() {
            sift_host_free(prev_work);
        }
        cctx
    }
}
#[cfg(feature = "host-pg")]
fn zstd_dctx_get() -> *mut sift_abi::handles::ZstdDCtx {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (pool_thread, existing) = ZSTD_TLS.with(|cell| {
            let st = cell.borrow();
            (st.pool_thread, st.dctx)
        });
        if !existing.is_null() {
            return existing;
        }
        if is_worker_thread(pool_thread) {
            let dctx = ZSTD_createDCtx();
            ZSTD_TLS.with(|cell| {
                cell.borrow_mut().dctx = dctx;
            });
            return dctx;
        }
        let need = ZSTD_estimateDCtxSize();
        if need == 0 {
            return ptr::null_mut();
        }
        let mut eb = SiftErrBuf::default();
        // (a child of `SiftBackendCacheContext`, matching `zstd_cctx_for`); `sift_host_alloc`
        // uses `MCXT_ALLOC_NO_OOM` inside `SIFT_HOST_TRY`.
        let work = {
            let cx = sift_host_codec_context();
            sift_host_alloc(cx, ptr::null_mut(), need, 8, false, &mut eb)
        };
        if work.is_null() {
            return ptr::null_mut();
        }
        let dctx = ZSTD_initStaticDCtx(work, need);
        if dctx.is_null() {
            sift_host_free(work);
            return ptr::null_mut();
        }
        let old_work = ZSTD_TLS.with(|cell| {
            let mut st = cell.borrow_mut();
            let old = core::mem::replace(&mut st.dctx_work, work);
            st.dctx = dctx;
            old
        });
        if !old_work.is_null() {
            sift_host_free(old_work);
        }
        dctx
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_colz_available(alg: c_int) -> bool {
    #[cfg(feature = "host-pg")]
    {
        alg == c_int::from(SIFT_CC_ALG_LZ4) || alg == c_int::from(SIFT_CC_ALG_ZSTD)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (alg, SIFT_CC_ALG_LZ4, SIFT_CC_ALG_ZSTD);
        false
    }
}
#[unsafe(no_mangle)]
pub extern "C" fn sift_colz_bound(alg: c_int, n: usize) -> usize {
    #[cfg(feature = "host-pg")]
    {
        if alg == c_int::from(SIFT_CC_ALG_LZ4) {
            if n <= LZ4_MAX_INPUT_SIZE {
                let b = LZ4_compressBound(n as c_int);
                return if b > 0 { b as usize } else { 0 };
            }
            return 0;
        }
        if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            // SAFETY: pure size computation in libzstd.
            return unsafe { ZSTD_compressBound(n) };
        }
        0
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (alg, n);
        0
    }
}
pub fn sift_colz_thread_init() {
    #[cfg(feature = "host-pg")]
    ZSTD_TLS.with(|cell| {
        cell.borrow_mut().pool_thread = true;
    });
}
pub fn sift_colz_cctx_release() {
    #[cfg(feature = "host-pg")]
    {
        let (cctx, cctx_work, dctx_work) = ZSTD_TLS.with(|cell| {
            let mut st = cell.borrow_mut();
            let cctx = core::mem::replace(&mut st.cctx, ptr::null_mut());
            let cctx_work = core::mem::replace(&mut st.cctx_work, ptr::null_mut());
            st.cctx_size = 0;
            let dctx_work = core::mem::replace(&mut st.dctx_work, ptr::null_mut());
            if !dctx_work.is_null() {
                st.dctx = ptr::null_mut();
            }
            (cctx, cctx_work, dctx_work)
        });
        if !cctx_work.is_null() {
            // SAFETY: `cctx_work` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(cctx_work) };
        } else if !cctx.is_null() {
            // SAFETY: `cctx` without `cctx_work` was created by `ZSTD_createCCtx`.
            unsafe { ZSTD_freeCCtx(cctx) };
        }
        if !dctx_work.is_null() {
            // SAFETY: `dctx_work` was allocated via `sift_host_alloc`.
            unsafe { sift_host_free(dctx_work) };
        }
    }
}
pub extern "C" fn sift_colz_cctx_bytes() -> usize {
    #[cfg(feature = "host-pg")]
    {
        ZSTD_TLS.with(|cell| cell.borrow().cctx_size)
    }
    #[cfg(not(feature = "host-pg"))]
    {
        0
    }
}
pub extern "C" fn sift_colz_thread_fini() {
    sift_colz_cctx_release();
    #[cfg(feature = "host-pg")]
    ZSTD_TLS.with(|cell| {
        let mut st = cell.borrow_mut();
        if st.dctx_work.is_null() && !st.dctx.is_null() {
            // SAFETY: `dctx` without `dctx_work` was created by `ZSTD_createDCtx`.
            unsafe { ZSTD_freeDCtx(st.dctx) };
            st.dctx = ptr::null_mut();
        }
    });
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colz_compress(
    alg: c_int,
    level: c_int,
    src: *const u8,
    n: usize,
    dst: *mut u8,
    cap: usize,
) -> usize {
    #[cfg(feature = "host-pg")]
    {
        if alg == c_int::from(SIFT_CC_ALG_LZ4) {
            if n > LZ4_MAX_INPUT_SIZE {
                return 0;
            }
            let cap_i = cap.min(c_int::MAX as usize) as c_int;
            let r = unsafe {
                if level >= 3 {
                    LZ4_compress_HC(src.cast(), dst.cast(), n as c_int, cap_i, level)
                } else {
                    LZ4_compress_default(src.cast(), dst.cast(), n as c_int, cap_i)
                }
            };
            return if r > 0 { r as usize } else { 0 };
        }
        if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            let zl = if level != 0 { level } else { 3 };
            let capped = n > 65_536 && zl > 3;
            let mut cp = unsafe { ZSTD_getCParams(if capped { zl.min(12) } else { zl }, n as u64, 0) };
            if capped {
                if cp.chain_log > 16 {
                    cp.chain_log = 16;
                }
                if cp.hash_log > 16 {
                    cp.hash_log = 16;
                }
            }
            let cx = unsafe { zstd_cctx_for(ZSTD_estimateCCtxSize_usingCParams(cp)) };
            let r = unsafe {
                if !cx.is_null()
                    && capped
                    && ZSTD_isError(ZSTD_CCtx_reset(cx, ZSTD_RESET_SESSION_AND_PARAMETERS)) == 0
                    && ZSTD_isError(ZSTD_CCtx_setCParams(cx, cp)) == 0
                {
                    ZSTD_compress2(cx, dst.cast(), cap, src.cast(), n)
                } else if !cx.is_null() {
                    ZSTD_compressCCtx(cx, dst.cast(), cap, src.cast(), n, zl)
                } else {
                    ZSTD_compress(dst.cast(), cap, src.cast(), n, zl)
                }
            };
            return if unsafe { ZSTD_isError(r) } != 0 { 0 } else { r };
        }
        0
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (alg, level, src, n, dst, cap);
        0
    }
}
#[cfg(feature = "host-pg")]
unsafe fn decode_zstd(dctx: *mut sift_abi::handles::ZstdDCtx, src: &[u8], dst: *mut u8, rawlen: usize) -> bool {
    // SAFETY: the context and both buffers are live for the call.
    unsafe { ZSTD_decompressDCtx(dctx, dst, rawlen, src.as_ptr(), src.len()) == rawlen }
}
pub unsafe extern "C" fn sift_colz_decompress(
    alg: c_int,
    src: *const u8,
    clen: usize,
    dst: *mut u8,
    rawlen: usize,
) -> bool {
    #[cfg(feature = "host-pg")]
    {
        if alg == c_int::from(SIFT_CC_ALG_LZ4) {
            if clen > c_int::MAX as usize || rawlen > c_int::MAX as usize {
                return false;
            }
            return unsafe { LZ4_decompress_safe(src.cast(), dst.cast(), clen as c_int, rawlen as c_int) }
                == rawlen as c_int;
        }
        if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            unsafe {
                let dctx = zstd_dctx_get();
                if dctx.is_null() || clen == 0 {
                    return ZSTD_decompress(dst.cast(), rawlen, src.cast(), clen) == rawlen;
                }
                let bytes = crate::guard::opt_slice(src.cast::<u8>(), clen);
                return decode_zstd(dctx, bytes, dst.cast(), rawlen);
            }
        }
        false
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (alg, src, clen, dst, rawlen);
        false
    }
}
pub unsafe fn sift_colz_decompress_prefix(alg: c_int, src: *const u8, clen: usize, dst: *mut u8, len: usize) -> bool {
    #[cfg(feature = "host-pg")]
    {
        if alg == c_int::from(SIFT_CC_ALG_LZ4) {
            if clen > c_int::MAX as usize || len > c_int::MAX as usize {
                return false;
            }
            return unsafe { LZ4_decompress_safe_partial(src, dst, clen as c_int, len as c_int, len as c_int) }
                == len as c_int;
        }
        if alg == c_int::from(SIFT_CC_ALG_ZSTD) {
            unsafe {
                let cx = ZSTD_createDCtx();
                if cx.is_null() {
                    return false;
                }
                let mut input = ZstdInBuffer { src, size: clen, pos: 0 };
                let mut output = ZstdOutBuffer { dst, size: len, pos: 0 };
                let rc = ZSTD_decompressStream(cx, &mut output, &mut input);
                ZSTD_freeDCtx(cx);
                return ZSTD_isError(rc) == 0 && output.pos == len;
            }
        }
        false
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (alg, src, clen, dst, len);
        false
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colz_zstd_train_dict(
    dst: *mut u8,
    cap: usize,
    samples_buf: *const u8,
    sample_sizes: *const usize,
    nsamples: c_uint,
) -> usize {
    #[cfg(feature = "host-pg")]
    {
        if nsamples < SIFT_ZSTD_DICT_MIN_SAMPLES || cap < SIFT_ZSTD_DICT_MIN_BYTES {
            return 0;
        }
        unsafe {
            let r = ZDICT_trainFromBuffer(dst.cast(), cap, samples_buf, sample_sizes, nsamples);
            if ZDICT_isError(r) != 0 { 0 } else { r }
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (dst, cap, samples_buf, sample_sizes, nsamples);
        0
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colz_zstd_create_cdict(
    dict: *const u8,
    dict_len: usize,
) -> *mut sift_abi::handles::ZstdCDict {
    #[cfg(feature = "host-pg")]
    {
        // SAFETY: caller guarantees `dict[..dict_len]` is readable.
        unsafe { ZSTD_createCDict(dict, dict_len, SIFT_ZSTD_L2_LEVEL) }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (dict, dict_len);
        core::ptr::null_mut()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colz_zstd_free_cdict(cdict: *mut sift_abi::handles::ZstdCDict) {
    #[cfg(feature = "host-pg")]
    if !cdict.is_null() {
        // SAFETY: `cdict` was allocated by `ZSTD_createCDict`.
        unsafe { ZSTD_freeCDict(cdict) };
    }
    #[cfg(not(feature = "host-pg"))]
    let _ = cdict;
}
pub unsafe extern "C" fn sift_colz_zstd_create_ddict(
    cx: *mut sift_abi::HostMemCtx,
    dict: *const u8,
    dict_len: usize,
) -> *const sift_abi::handles::ZstdDDict {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            let n = ZSTD_estimateDDictSize(dict_len, ZSTD_DLM_BY_REF);
            let mut eb = SiftErrBuf::default();
            let work = sift_host_alloc(cx, ptr::null_mut(), n, 8, false, &mut eb);
            if work.is_null() {
                return ptr::null();
            }
            ZSTD_initStaticDDict(work, n, dict, dict_len, ZSTD_DLM_BY_REF, ZSTD_DCT_AUTO)
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cx, dict, dict_len);
        core::ptr::null()
    }
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_colz_compress_zdict(
    cdict: *const sift_abi::handles::ZstdCDict,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    dcap: usize,
) -> usize {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            let cx = zstd_cctx_for(ZSTD_estimateCCtxSize(SIFT_ZSTD_L2_LEVEL));
            if cx.is_null() {
                return 0;
            }
            let r = ZSTD_compress_usingCDict(cx, dst.cast(), dcap, src.cast(), slen, cdict);
            if ZSTD_isError(r) != 0 { 0 } else { r }
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (cdict, src, slen, dst, dcap);
        0
    }
}
pub unsafe extern "C" fn sift_colz_decompress_zdict(
    ddict: *const sift_abi::handles::ZstdDDict,
    src: *const u8,
    slen: usize,
    dst: *mut u8,
    dlen: usize,
) -> bool {
    #[cfg(feature = "host-pg")]
    {
        unsafe {
            let dctx = zstd_dctx_get();
            if !dctx.is_null() {
                return ZSTD_decompress_usingDDict(dctx, dst.cast(), dlen, src.cast(), slen, ddict) == dlen;
            }
            let tmp = ZSTD_createDCtx();
            if tmp.is_null() {
                return false;
            }
            let ok = ZSTD_decompress_usingDDict(tmp, dst.cast(), dlen, src.cast(), slen, ddict) == dlen;
            ZSTD_freeDCtx(tmp);
            ok
        }
    }
    #[cfg(not(feature = "host-pg"))]
    {
        let _ = (ddict, src, slen, dst, dlen);
        false
    }
}

const MISSING_HINT: &str = if cfg!(feature = "host-pg") {
    "Rebuild pg_sift with liblz4/libzstd support."
} else {
    "Use PostgreSQL host for compressed column chunks."
};

fn require(alg: u8) -> Result<(), SiftError> {
    if available(alg) {
        return Ok(());
    }
    Err(SiftError::unsupported("compression algorithm is not available in this build", MISSING_HINT))
}
/// Whether this build can compress with `alg`, a `SIFT_CC_ALG_*` code.
#[inline]
pub fn available(alg: u8) -> bool {
    sift_colz_available(alg.into())
}
/// The bytes that `len` bytes need at most when compressed with `alg`; 0 when it cannot take them.
#[inline]
pub fn bound(alg: u8, len: usize) -> usize {
    sift_colz_bound(alg.into(), len)
}
/// The number of bytes written to `dst`. Level 0 is the default of the codec.
pub fn compress(alg: u8, level: i32, src: &[u8], dst: &mut [u8]) -> Result<usize, SiftError> {
    require(alg)?;
    // SAFETY: both pointers come from slices of the given lengths.
    match unsafe { sift_colz_compress(alg.into(), level, src.as_ptr(), src.len(), dst.as_mut_ptr(), dst.len()) } {
        0 => Err(SiftError::limit(
            "compressed output did not fit destination buffer",
            "Provide a buffer sized with sift_colz_bound().",
        )),
        len => Ok(len),
    }
}
/// The compressed length, when `src` fits in `dst` and gets smaller.
pub fn shrink(alg: u8, level: i32, src: &[u8], dst: &mut [u8]) -> Option<usize> {
    compress(alg, level, src, dst).ok().filter(|&len| len < src.len())
}
/// Fills `dst`, whose length is the one before compression.
pub fn decompress(alg: u8, src: &[u8], dst: &mut [u8]) -> Result<(), SiftError> {
    require(alg)?;
    // SAFETY: both pointers come from slices of the given lengths.
    if unsafe { sift_colz_decompress(alg.into(), src.as_ptr(), src.len(), dst.as_mut_ptr(), dst.len()) } {
        return Ok(());
    }
    Err(SiftError::corrupt_data("compressed stream failed decompression"))
}

#[unsafe(no_mangle)]
pub static sift_vtbl_colz: crate::FnTable<5> = crate::FnTable([
    sift_colz_cctx_bytes as *const (),
    sift_colz_zstd_create_ddict as *const (),
    sift_colz_decompress as *const (),
    sift_colz_decompress_zdict as *const (),
    sift_colz_thread_fini as *const (),
]);
