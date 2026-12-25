//! Thin C-ABI shims bridging `src/col/f2/tier/{curl.c, policy.c}` to
//! `#![forbid(unsafe_code)]` `sift-f2-tier::{curl_state, fc_shm}`.

use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::curl_state::{
    CurlMultiState, SC_ABORTED_BY_CALLBACK, SC_OK, curl_is_transient_error,
};
use sift_f2_tier::fc_shm::curl_is_transient_status;

use crate::f2_storage::tier::{SIFT_TIER_E_IO, SIFT_TIER_OK, SiftTierErrC, write_tier_err};
use crate::ffi_guard;
use crate::guard::opt_slice;

/// C-ABI mirror of `SiftCurlReq` (`src/col/f2/tier/int.h`, 200 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCurlReq {
    pub method: *const c_char,
    pub url: *const c_char,
    pub headers: *const *const c_char,
    pub nheaders: c_int,
    pub _pad0: u32,
    pub upload: *const c_void,
    pub cleanup: bool,
    pub _pad1: [u8; 7],
    pub dst: *mut c_char,
    pub dst_cap: u64,
    pub grow: *mut *mut c_char,
    pub grow_len: u64,
    pub status: c_long,
    pub received: u64,
    pub content_length: u64,
    pub has_content_range: bool,
    pub bad_content_range: bool,
    pub _pad2: [u8; 6],
    pub cr_start: u64,
    pub cr_end: u64,
    pub cr_total: u64,
    pub etag: [c_char; 64],
}

const _: () = assert!(size_of::<CSiftCurlReq>() == 200);

/// C-ABI mirror of `Xfer` (`src/col/f2/tier/curl.c`, 56 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCurlXferData {
    pub r: *mut CSiftCurlReq,
    pub sent: u64,
    pub held: *mut c_void,
    pub hdr_status: c_long,
    pub retry_after_s: c_long,
    pub grow_cap: u64,
    pub overflow: bool,
    pub _pad: [u8; 7],
}

const _: () = assert!(size_of::<CCurlXferData>() == 56);

/// C-ABI mirror of `CurlMessage` (`src/col/f2/tier/curl.c`, 24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
struct CCurlMessage {
    msg_type: c_int,
    _pad: u32,
    easy: *mut c_void,
    result: c_int,
    _pad2: u32,
}

const _: () = assert!(size_of::<CCurlMessage>() == 24);

/// C-ABI mirror of `SiftCurl` vtable + handles (`src/col/f2/tier/curl.c`).
#[repr(C)]
#[derive(Debug)]
pub struct CSiftCurl {
    pub cx: *mut c_void,
    pub lib: *mut c_void,
    pub easy: *mut c_void,
    pub multi: *mut c_void,
    pub rs: *mut c_void,
    pub global_init: unsafe extern "C" fn(c_long) -> c_int,
    pub easy_init: unsafe extern "C" fn() -> *mut c_void,
    pub easy_setopt: *const c_void,
    pub easy_perform: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub easy_getinfo: *const c_void,
    pub easy_reset: unsafe extern "C" fn(*mut c_void),
    pub easy_cleanup: unsafe extern "C" fn(*mut c_void),
    pub easy_strerror: unsafe extern "C" fn(c_int) -> *const c_char,
    pub slist_append: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    pub multi_init: unsafe extern "C" fn() -> *mut c_void,
    pub multi_add: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub multi_remove: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    pub multi_perform: unsafe extern "C" fn(*mut c_void, *mut c_int) -> c_int,
    pub multi_poll: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, c_int, *mut c_int) -> c_int,
    pub multi_cleanup: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub multi_info: unsafe extern "C" fn(*mut c_void, *mut c_int) -> *const c_void,
    pub slist_free_all: unsafe extern "C" fn(*mut c_void),
}

pub(crate) use crate::r3_f2_pc_ffi::tier_curl_cb::{
    curl_response_code, curl_set_options, sift_curl_c_free_err, sift_curl_c_interrupt_pending,
    sift_curl_c_rethrow,
};

unsafe extern "C" {
    fn sift_wait(w: c_int, ms: c_long);
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

#[inline]
pub(crate) unsafe fn sift_curl_c_wait_nap(ms: c_long) {
    unsafe { sift_wait(0, ms) }
}

/// Opens libcurl via `dlopen` and initializes `CSiftCurl` (replaces C `sift_curl_open`).
///
/// # Safety
/// `out` and `err` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_open(
    soname: *const c_char,
    out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    use crate::f2_storage::tier::SIFT_TIER_E_NO_CURL;
    #[cfg(target_os = "macos")]
    const DEFAULT_LIB: &CStr = c"libcurl.4.dylib";
    #[cfg(not(target_os = "macos"))]
    const DEFAULT_LIB: &CStr = c"libcurl.so.4";
    #[cfg(target_os = "macos")]
    const DL_FLAGS: c_int = 0x2 | 0x4;
    #[cfg(not(target_os = "macos"))]
    const DL_FLAGS: c_int = 0x2;

    let name_p = if soname.is_null() {
        DEFAULT_LIB.as_ptr()
    } else {
        soname
    };
    let name_s = unsafe { CStr::from_ptr(name_p) }.to_string_lossy();
    unsafe { out.write(ptr::null_mut()) };
    let cx = unsafe { crate::f2_storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut()) };
    let Ok(raw_c) = (unsafe { crate::r3_f2_pc_ffi::pg_alloc_in(cx, size_of::<CSiftCurl>(), true) })
    else {
        return unsafe {
            write_tier_err(err, SIFT_TIER_E_NO_CURL, "out of memory opening libcurl")
        };
    };
    let c = raw_c.cast::<CSiftCurl>();
    let lib = unsafe { dlopen(name_p, DL_FLAGS) };
    if lib.is_null() {
        unsafe { crate::c_host::sift_host_free(c.cast()) };
        return unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_NO_CURL,
                &format!(
                    "{name_s} cannot be loaded: s3:// and r2:// locations need libcurl on the server host; install it or use a file:// location"
                ),
            )
        };
    }
    unsafe { (*c).lib = lib };
    const SYMS: [&CStr; 17] = [
        c"curl_global_init",
        c"curl_easy_init",
        c"curl_easy_setopt",
        c"curl_easy_perform",
        c"curl_easy_getinfo",
        c"curl_easy_reset",
        c"curl_easy_cleanup",
        c"curl_easy_strerror",
        c"curl_slist_append",
        c"curl_multi_init",
        c"curl_multi_add_handle",
        c"curl_multi_remove_handle",
        c"curl_multi_perform",
        c"curl_multi_poll",
        c"curl_multi_cleanup",
        c"curl_multi_info_read",
        c"curl_slist_free_all",
    ];
    let mut ptrs = [ptr::null_mut::<c_void>(); 17];
    for (i, sym) in SYMS.iter().enumerate() {
        let p = unsafe { dlsym(lib, sym.as_ptr()) };
        if p.is_null() {
            unsafe {
                dlclose(lib);
                crate::c_host::sift_host_free(c.cast());
            }
            return unsafe {
                write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CURL,
                    &format!(
                        "{name_s} has no {}: it is not a libcurl this build can use",
                        sym.to_string_lossy()
                    ),
                )
            };
        }
        ptrs[i] = p;
    }
    unsafe {
        let dst = (&raw mut (*c).global_init).cast::<*mut c_void>();
        ptr::copy_nonoverlapping(ptrs.as_ptr(), dst, 17);
        (*c).cx = cx;
        let ok = ((*c).global_init)(3) == SC_OK;
        let easy = if ok {
            ((*c).easy_init)()
        } else {
            ptr::null_mut()
        };
        let multi = if !easy.is_null() {
            ((*c).multi_init)()
        } else {
            ptr::null_mut()
        };
        if !ok || easy.is_null() || multi.is_null() {
            if !easy.is_null() {
                ((*c).easy_cleanup)(easy);
            }
            dlclose(lib);
            crate::c_host::sift_host_free(c.cast());
            return write_tier_err(
                err,
                SIFT_TIER_E_NO_CURL,
                &format!("{name_s} did not initialize"),
            );
        }
        (*c).easy = easy;
        (*c).multi = multi;
        (*c).rs = Box::into_raw(Box::new(CurlMultiState::new())).cast();
        out.write(c.cast());
    }
    SIFT_TIER_OK
}

/// Closes `CSiftCurl`, releasing libcurl handles and `dlclose`ing the library.
///
/// # Safety
/// `c` must be a valid `CSiftCurl` opened by `sift_curl_open`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_curl_close(c: *mut c_void) {
    if c.is_null() {
        return;
    }
    let cp = c.cast::<CSiftCurl>();
    unsafe {
        curl_state_close_inner(cp);
        if !(*cp).multi.is_null() {
            ((*cp).multi_cleanup)((*cp).multi);
        }
        if !(*cp).easy.is_null() {
            ((*cp).easy_cleanup)((*cp).easy);
        }
        if !(*cp).lib.is_null() {
            dlclose((*cp).lib);
        }
        crate::c_host::sift_host_free(c);
    }
}

fn req_reset_reply(r: &mut CSiftCurlReq) {
    r.status = 0;
    r.received = 0;
    r.grow_len = 0;
    if !r.grow.is_null() {
        // SAFETY: `r.grow` points to caller's `char *` slot.
        let p = unsafe { *r.grow };
        if !p.is_null() {
            // SAFETY: `*r.grow` holds at least 1 writable byte.
            unsafe { p.write(0) };
        }
    }
    r.content_length = u64::MAX;
    r.has_content_range = false;
    r.bad_content_range = false;
    r.cr_start = 0;
    r.cr_end = 0;
    r.cr_total = u64::MAX;
    r.etag[0] = 0;
}

unsafe fn push_headers(c: &CSiftCurl, r: &CSiftCurlReq) -> Result<*mut c_void, *mut c_void> {
    let mut list: *mut c_void = ptr::null_mut();
    // SAFETY: `r.headers` holds `r.nheaders` valid C strings.
    let hdrs = unsafe { opt_slice(r.headers, r.nheaders.max(0) as usize) };
    for &h in hdrs {
        // SAFETY: calls loaded libcurl `curl_slist_append`.
        let next = unsafe { (c.slist_append)(list, h) };
        if next.is_null() {
            return Err(list);
        }
        list = next;
    }
    if !r.upload.is_null() {
        // SAFETY: calls loaded libcurl `curl_slist_append` with static `"Expect:"`.
        let next = unsafe { (c.slist_append)(list, c"Expect:".as_ptr()) };
        if next.is_null() {
            return Err(list);
        }
        list = next;
    }
    Ok(list)
}

unsafe fn easy_acquire(c: &CSiftCurl, st: &mut CurlMultiState) -> *mut c_void {
    if let Some(h) = st.pop_pooled_easy() {
        let p = h as *mut c_void;
        // SAFETY: calls loaded libcurl `curl_easy_reset`.
        unsafe { (c.easy_reset)(p) };
        return p;
    }
    // SAFETY: calls loaded libcurl `curl_easy_init`.
    unsafe { (c.easy_init)() }
}

unsafe fn easy_release(c: &CSiftCurl, st: &mut CurlMultiState, h: *mut c_void, reuse: bool) {
    if h.is_null() {
        return;
    }
    if st.release_easy(h as usize, reuse) {
        // SAFETY: calls loaded libcurl `curl_easy_reset`.
        unsafe { (c.easy_reset)(h) };
    } else {
        // SAFETY: calls loaded libcurl `curl_easy_cleanup`.
        unsafe { (c.easy_cleanup)(h) };
    }
}

unsafe fn drain_multi_info(c: *mut CSiftCurl, st: &mut CurlMultiState) {
    // SAFETY: `c` is a valid `CSiftCurl`.
    let cr = unsafe { &*c };
    let mut left: c_int = 0;
    loop {
        // SAFETY: calls loaded libcurl `curl_multi_info_read`.
        let raw = unsafe { (cr.multi_info)(cr.multi, &mut left) };
        if raw.is_null() {
            break;
        }
        // SAFETY: `raw` is a valid `CURLMsg`.
        let msg = unsafe { &*raw.cast::<CCurlMessage>() };
        if msg.msg_type != 1 {
            continue;
        }
        if let Some((req_p, added, headers_p)) = st.complete_by_easy(msg.easy as usize, msg.result)
        {
            if msg.result == SC_OK {
                // SAFETY: `req_p` is valid and `msg.easy` is valid until released below.
                unsafe {
                    (*(req_p as *mut CSiftCurlReq)).status = curl_response_code(c, msg.easy);
                }
            }
            if added {
                // SAFETY: calls loaded libcurl `curl_multi_remove_handle`.
                unsafe { (cr.multi_remove)(cr.multi, msg.easy) };
            }
            // SAFETY: releases or pools `msg.easy`.
            unsafe { easy_release(cr, st, msg.easy, msg.result == SC_OK) };
            if headers_p != 0 {
                // SAFETY: frees libcurl slist.
                unsafe { (cr.slist_free_all)(headers_p as *mut c_void) };
            }
        }
    }
}

unsafe fn curl_st<'a>(c: *mut CSiftCurl) -> &'a mut CurlMultiState {
    // SAFETY: `c.rs` is an owned `Box<CurlMultiState>`.
    unsafe { &mut *(*c).rs.cast::<CurlMultiState>() }
}

/// Cancels all active transfers, cleans up pooled easy handles, and drops `CurlMultiState`.
unsafe fn curl_state_close_inner(c: *mut CSiftCurl) {
    if c.is_null() {
        return;
    }
    // SAFETY: `c` is valid; `c.rs` is null or a `Box<CurlMultiState>`.
    unsafe {
        let raw = (*c).rs;
        if raw.is_null() {
            return;
        }
        (*c).rs = ptr::null_mut();
        let mut st = Box::from_raw(raw.cast::<CurlMultiState>());
        let cr = &*c;
        for xf in st.drain_all() {
            if xf.added && xf.easy != 0 {
                (cr.multi_remove)(cr.multi, xf.easy as *mut c_void);
            }
            if xf.easy != 0 {
                (cr.easy_cleanup)(xf.easy as *mut c_void);
            }
            if xf.headers != 0 {
                (cr.slist_free_all)(xf.headers as *mut c_void);
            }
            if xf.xfer_box != 0 {
                let bx = Box::from_raw(xf.xfer_box as *mut CCurlXferData);
                if !bx.held.is_null() {
                    sift_curl_c_free_err(bx.held);
                }
            }
        }
        for easy in st.drain_pool() {
            (cr.easy_cleanup)(easy as *mut c_void);
        }
    }
}

/// Submits one async transfer onto `SiftCurl`'s persistent `CURLM` (`sift_curl_multi_submit`).
///
/// # Safety
/// All pointers must be valid per `sift_curl_multi_submit` contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_curl_multi_submit(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    r: *mut CSiftCurlReq,
    ud: *mut c_void,
    out: *mut *mut c_void,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `out`, `r`, and `c` are valid.
        unsafe {
            out.write(ptr::null_mut());
            req_reset_reply(&mut *r);
        }
        // SAFETY: `c`, `r`, and `c.rs` are valid.
        let (cr, st, req) = unsafe { (&*c, curl_st(c), &mut *r) };
        // SAFETY: acquires an easy handle from pool or libcurl.
        let easy = unsafe { easy_acquire(cr, st) };
        if easy.is_null() {
            // SAFETY: `tier_err` and `rc_out` are writable.
            unsafe {
                let _ =
                    write_tier_err(tier_err, SIFT_TIER_E_IO, "no memory for the async transfer");
                rc_out.write(SIFT_TIER_E_IO);
            }
            return Ok(());
        }
        // SAFETY: builds libcurl header slist.
        let hdrs = match unsafe { push_headers(cr, req) } {
            Ok(h) => h,
            Err(partial) => {
                // SAFETY: cleans up easy handle and partial header list.
                unsafe {
                    easy_release(cr, st, easy, false);
                    if !partial.is_null() {
                        (cr.slist_free_all)(partial);
                    }
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        "no memory for the async transfer",
                    );
                    rc_out.write(SIFT_TIER_E_IO);
                }
                return Ok(());
            }
        };
        let xfer_box = Box::into_raw(Box::new(CCurlXferData {
            r,
            sent: 0,
            held: ptr::null_mut(),
            hdr_status: 0,
            retry_after_s: 0,
            grow_cap: 0,
            overflow: false,
            _pad: [0; 7],
        }));
        // SAFETY: configures curl easy options and adds handle to multi handle.
        let mut crc = unsafe { curl_set_options(c, easy, r, xfer_box, hdrs) };
        if crc == SC_OK {
            // SAFETY: calls loaded libcurl `curl_multi_add_handle`.
            crc = unsafe { (cr.multi_add)(cr.multi, easy) };
        }
        if crc != SC_OK {
            // SAFETY: cleans up on error.
            unsafe {
                easy_release(cr, st, easy, false);
                if !hdrs.is_null() {
                    (cr.slist_free_all)(hdrs);
                }
                drop(Box::from_raw(xfer_box));
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    "cannot add transfer to persistent multi handle",
                );
                rc_out.write(SIFT_TIER_E_IO);
            }
            return Ok(());
        }
        let id = st.add_xfer(
            owner as usize,
            ud as usize,
            r as usize,
            xfer_box as usize,
            easy as usize,
            hdrs as usize,
        );
        // SAFETY: `out` and `rc_out` are writable.
        unsafe {
            out.write(id as usize as *mut c_void);
            rc_out.write(SIFT_TIER_OK);
        }
        Ok(())
    })
}

/// Advances the persistent `CURLM` handle (`sift_curl_multi_step`).
///
/// # Safety
/// `c`, `tier_err`, and `rc_out` must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_curl_multi_step(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    wait_ms: c_int,
    owner_inflight: *mut c_int,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `c` and `c.rs` are valid.
        let (cr, st) = unsafe { (&*c, curl_st(c)) };
        // SAFETY: drains completed curl messages.
        unsafe { drain_multi_info(c, st) };
        let (owner_done, any_active) = st.step_scan(owner as usize);
        let mut crc: c_int = 0;
        let mut running: c_int = 0;
        // SAFETY: checks PG interrupt flag and calls libcurl multi poll/perform.
        unsafe {
            if wait_ms > 0 && !owner_done && any_active && !sift_curl_c_interrupt_pending() {
                crc = (cr.multi_poll)(
                    cr.multi,
                    ptr::null_mut(),
                    0,
                    wait_ms.min(100),
                    ptr::null_mut(),
                );
            }
            if crc == 0 && any_active {
                crc = (cr.multi_perform)(cr.multi, &mut running);
            }
            drain_multi_info(c, st);
        }
        let inflight = st.count_owner_inflight(owner as usize) as c_int;
        // SAFETY: out pointers are writable.
        unsafe {
            if !owner_inflight.is_null() {
                owner_inflight.write(inflight);
            }
            if crc != 0 {
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    "persistent multi transfer step failed",
                );
                rc_out.write(SIFT_TIER_E_IO);
            } else {
                rc_out.write(SIFT_TIER_OK);
            }
        }
        Ok(())
    })
}

/// Pops one completed transfer for `owner` (`sift_curl_multi_pop`).
/// Returns any held `ErrorData *` in `held_out` so C rethrows outside Rust frames.
///
/// # Safety
/// All out pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_curl_multi_pop(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    req_out: *mut *mut CSiftCurlReq,
    ud_out: *mut *mut c_void,
    status_out: *mut c_int,
    held_out: *mut *mut c_void,
    found_out: *mut bool,
    tier_err: *mut SiftTierErrC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: out pointers initialized safely.
        unsafe {
            held_out.write(ptr::null_mut());
            found_out.write(false);
        }
        // SAFETY: `c` and `c.rs` are valid.
        let (cr, st) = unsafe { (&*c, curl_st(c)) };
        // SAFETY: drains completed curl messages.
        unsafe { drain_multi_info(c, st) };
        let Some(xf) = st.pop_done(owner as usize) else {
            return Ok(());
        };
        // SAFETY: `xf.xfer_box` was allocated by `Box::into_raw` in `submit`.
        let bx = unsafe { Box::from_raw(xf.xfer_box as *mut CCurlXferData) };
        if !bx.held.is_null() {
            // SAFETY: return held PG error for C to rethrow safely.
            unsafe {
                held_out.write(bx.held);
                found_out.write(true);
            }
            return Ok(());
        }
        let tst = if xf.result == SC_OK {
            SIFT_TIER_OK
        } else if xf.result == SC_ABORTED_BY_CALLBACK {
            // SAFETY: `tier_err` is writable.
            unsafe { write_tier_err(tier_err, SIFT_TIER_E_IO, "the transfer was interrupted") }
        } else {
            let reason = if bx.overflow {
                "the response is longer than expected".to_string()
            } else {
                // SAFETY: calls loaded libcurl `curl_easy_strerror`.
                let sp = unsafe { (cr.easy_strerror)(xf.result) };
                if sp.is_null() {
                    "curl error".to_string()
                } else {
                    // SAFETY: `sp` is a valid static C string from libcurl.
                    unsafe { CStr::from_ptr(sp) }.to_string_lossy().into_owned()
                }
            };
            // SAFETY: `tier_err` is writable.
            unsafe {
                write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("the transfer failed: {reason}"),
                )
            }
        };
        // SAFETY: out pointers are writable.
        unsafe {
            req_out.write(bx.r);
            ud_out.write(xf.ud as *mut c_void);
            status_out.write(tst);
            found_out.write(true);
        }
        Ok(())
    })
}

/// Cancels an active or completed transfer handle (`sift_curl_multi_cancel`).
///
/// # Safety
/// `c` must be valid; `target` is null or an opaque transfer ID from `submit`.
pub(crate) unsafe fn sift_rs_curl_multi_cancel(
    c: *mut CSiftCurl,
    target: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if c.is_null() || target.is_null() {
            return Ok(());
        }
        // SAFETY: `c` and `c.rs` are valid.
        let (cr, st) = unsafe { (&*c, curl_st(c)) };
        let Some(xf) = st.remove_by_id(target as usize as u64) else {
            return Ok(());
        };
        // SAFETY: cleans up curl easy handle, headers, and xfer data.
        unsafe {
            if xf.added && xf.easy != 0 {
                (cr.multi_remove)(cr.multi, xf.easy as *mut c_void);
            }
            easy_release(cr, st, xf.easy as *mut c_void, false);
            if xf.headers != 0 {
                (cr.slist_free_all)(xf.headers as *mut c_void);
            }
            if xf.xfer_box != 0 {
                let bx = Box::from_raw(xf.xfer_box as *mut CCurlXferData);
                if !bx.held.is_null() {
                    sift_curl_c_free_err(bx.held);
                }
            }
        }
        Ok(())
    })
}

unsafe fn drain_completed_xfers(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    xfers: &mut [*mut c_void],
    held: &mut *mut c_void,
    eb: &mut SiftErrBuf,
) {
    loop {
        let mut done_req: *mut CSiftCurlReq = ptr::null_mut();
        let mut ud: *mut c_void = ptr::null_mut();
        let mut item_st: c_int = SIFT_TIER_OK;
        let mut found = false;
        // SAFETY: delegates to `sift_rs_curl_multi_pop`.
        unsafe {
            let _ = sift_rs_curl_multi_pop(
                c,
                owner,
                &mut done_req,
                &mut ud,
                &mut item_st,
                held,
                &mut found,
                ptr::null_mut(),
                eb,
            );
        }
        if !found || !(*held).is_null() {
            break;
        }
        let idx = ud as usize;
        if idx < xfers.len() {
            xfers[idx] = ptr::null_mut();
        }
    }
}

/// Runs a synchronous batch of transfers over the persistent `CURLM` (`sift_curl_perform_batch`).
///
/// # Safety
/// `c` and `requests[0..n)` must be valid; out pointers writable.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_curl_perform_batch(
    c: *mut CSiftCurl,
    requests: *mut CSiftCurlReq,
    n: c_int,
    tier_err: *mut SiftTierErrC,
    held_out: *mut *mut c_void,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: out pointers initialized safely.
        unsafe {
            held_out.write(ptr::null_mut());
            rc_out.write(SIFT_TIER_OK);
        }
        let count = n.max(0) as usize;
        let owner = requests.cast::<c_void>();
        let mut xfers: Vec<*mut c_void> = vec![ptr::null_mut(); count];
        let mut st = SIFT_TIER_OK;
        let mut inflight: c_int = 0;
        let mut eb = SiftErrBuf::zeroed();
        for (i, slot) in xfers.iter_mut().enumerate() {
            // SAFETY: `requests.add(i)` is valid for `i < count`.
            let req = unsafe { requests.add(i) };
            // SAFETY: delegates to our own `sift_rs_curl_multi_submit`.
            let s = unsafe {
                sift_rs_curl_multi_submit(
                    c,
                    owner,
                    req,
                    i as *mut c_void,
                    slot,
                    tier_err,
                    &mut st,
                    &mut eb,
                )
            };
            if s != SiftStatus::Ok || st != SIFT_TIER_OK {
                break;
            }
        }
        if st == SIFT_TIER_OK {
            // SAFETY: delegates to `sift_rs_curl_multi_step`.
            unsafe {
                let _ =
                    sift_rs_curl_multi_step(c, owner, 0, &mut inflight, tier_err, &mut st, &mut eb);
            }
        }
        let mut held: *mut c_void = ptr::null_mut();
        // SAFETY: non-throwing interrupt check + pop/step loop.
        while st == SIFT_TIER_OK && inflight > 0 && !unsafe { sift_curl_c_interrupt_pending() } {
            // SAFETY: pops all completed transfers for this batch.
            unsafe { drain_completed_xfers(c, owner, &mut xfers, &mut held, &mut eb) };
            if !held.is_null() {
                break;
            }
            if inflight > 0 {
                // SAFETY: delegates to `sift_rs_curl_multi_step`.
                unsafe {
                    let _ = sift_rs_curl_multi_step(
                        c,
                        owner,
                        100,
                        &mut inflight,
                        tier_err,
                        &mut st,
                        &mut eb,
                    );
                }
            }
        }
        // SAFETY: final drain when uninterrupted.
        if st == SIFT_TIER_OK && held.is_null() && !unsafe { sift_curl_c_interrupt_pending() } {
            // SAFETY: pops any remaining completed transfers.
            unsafe { drain_completed_xfers(c, owner, &mut xfers, &mut held, &mut eb) };
        }
        for xf in xfers {
            if !xf.is_null() {
                // SAFETY: cancels any remaining unpopped transfer.
                unsafe {
                    let _ = sift_rs_curl_multi_cancel(c, xf, &mut eb);
                }
            }
        }
        // SAFETY: out pointers are writable.
        unsafe {
            held_out.write(held);
            rc_out.write(st);
        }
        Ok(())
    })
}

/// Runs one synchronous libcurl attempt (`perform_once` in `curl.c`).
///
/// # Safety
/// All pointers must be valid per contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_curl_perform_once(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    tier_err: *mut SiftTierErrC,
    again_out: *mut bool,
    retry_after_out: *mut c_long,
    aborted_out: *mut bool,
    held_out: *mut *mut c_void,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: out pointers and `c`/`r` are valid.
        let (cr, req) = unsafe { (&*c, &mut *r) };
        req_reset_reply(req);
        // SAFETY: calls loaded libcurl `curl_easy_reset` and initializes outputs.
        unsafe {
            (cr.easy_reset)(cr.easy);
            again_out.write(false);
            retry_after_out.write(0);
            aborted_out.write(false);
            held_out.write(ptr::null_mut());
        }
        // SAFETY: builds libcurl header slist.
        let hdrs = match unsafe { push_headers(cr, req) } {
            Ok(h) => h,
            Err(partial) => {
                // SAFETY: frees partial slist and sets error.
                unsafe {
                    if !partial.is_null() {
                        (cr.slist_free_all)(partial);
                    }
                    let _ = write_tier_err(
                        tier_err,
                        SIFT_TIER_E_IO,
                        "no memory for the headers of the request",
                    );
                    rc_out.write(SIFT_TIER_E_IO);
                }
                return Ok(());
            }
        };
        let mut x = CCurlXferData {
            r,
            sent: 0,
            held: ptr::null_mut(),
            hdr_status: 0,
            retry_after_s: 0,
            grow_cap: 0,
            overflow: false,
            _pad: [0; 7],
        };
        let mut status: c_long = 0;
        // SAFETY: configures easy options, performs transfer, reads response code, frees headers.
        let crc = unsafe {
            let mut code = curl_set_options(c, cr.easy, r, &mut x, hdrs);
            if code == SC_OK {
                code = (cr.easy_perform)(cr.easy);
            }
            if code == SC_OK {
                status = curl_response_code(c, cr.easy);
            }
            if !hdrs.is_null() {
                (cr.slist_free_all)(hdrs);
            }
            code
        };
        req.status = status;
        let again =
            (crc == SC_OK && curl_is_transient_status(status)) || curl_is_transient_error(crc);
        // SAFETY: writes outputs.
        unsafe {
            retry_after_out.write(x.retry_after_s);
            again_out.write(again);
            if !x.held.is_null() {
                held_out.write(x.held);
                rc_out.write(SIFT_TIER_E_IO);
                return Ok(());
            }
            if crc == SC_ABORTED_BY_CALLBACK {
                aborted_out.write(true);
                let _ = write_tier_err(tier_err, SIFT_TIER_E_IO, "the transfer was interrupted");
                rc_out.write(SIFT_TIER_E_IO);
                return Ok(());
            }
            if crc != SC_OK {
                let reason = if x.overflow {
                    "the response is longer than expected".to_string()
                } else {
                    let sp = (cr.easy_strerror)(crc);
                    if sp.is_null() {
                        "curl error".to_string()
                    } else {
                        CStr::from_ptr(sp).to_string_lossy().into_owned()
                    }
                };
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    &format!("the transfer failed: {reason}"),
                );
                rc_out.write(SIFT_TIER_E_IO);
                return Ok(());
            }
            rc_out.write(SIFT_TIER_OK);
        }
        Ok(())
    })
}
