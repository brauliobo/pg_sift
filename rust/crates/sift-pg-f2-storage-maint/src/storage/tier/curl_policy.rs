use crate::f2::storage::tier::core::{SIFT_TIER_E_IO, SIFT_TIER_OK, SiftTierErrC, write_tier_err};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_tier::curl_state::{
    CurlMultiState, SC_ABORTED_BY_CALLBACK, SC_OK, curl_is_transient_error,
};
use sift_f2_tier::fc_shm::curl_is_transient_status;
/// C-ABI mirror of `SiftCurlReq` (`src/col/f2/tier/ffi.h`, 200 bytes).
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
    pub cx: *mut sift_abi::HostMemCtx,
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
pub(crate) use crate::f2::storage::tier::curl_cb::{
    curl_response_code, curl_set_options, sift_curl_c_free_err, sift_curl_c_interrupt_pending,
    sift_curl_c_rethrow,
};
use crate::host::sift_wait;
unsafe extern "C" {
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
use crate::abi::externs::{dlclose, dlopen};
#[inline]
pub(crate) fn sift_curl_c_wait_nap(ms: c_long) {
    unsafe { sift_wait(0, ms) }
}
pub(crate) unsafe fn sift_curl_open(
    soname: *const c_char,
    err: *mut SiftTierErrC,
) -> Result<*mut CSiftCurl, c_int> {
    unsafe {
        use crate::f2::storage::tier::core::SIFT_TIER_E_NO_CURL;
        const DEFAULT_LIB: &CStr = if cfg!(target_os = "macos") {
            c"libcurl.4.dylib"
        } else {
            c"libcurl.so.4"
        };
        const DL_FLAGS: c_int = if cfg!(target_os = "macos") {
            0x2 | 0x4
        } else {
            0x2
        };
        let name_p = if soname.is_null() {
            DEFAULT_LIB.as_ptr()
        } else {
            soname
        };
        let name_s = sift_pg_base::cstr::cstr_lossy(name_p);
        let cx = crate::f2::storage::col_delta::sift_cd_pg_mcxt_op(0, ptr::null_mut());
        let Ok(raw_c) = crate::f2::storage::common::pg_alloc_in(cx, size_of::<CSiftCurl>(), true)
        else {
            return Err(write_tier_err(
                err,
                SIFT_TIER_E_NO_CURL,
                "out of memory opening libcurl",
            ));
        };
        let c = raw_c.cast::<CSiftCurl>();
        let lib = dlopen(name_p, DL_FLAGS);
        if lib.is_null() {
            crate::c::sift_host_free(c);
            return Err(write_tier_err(
                err,
                SIFT_TIER_E_NO_CURL,
                &format!(
                    "{name_s} cannot be loaded: s3:// and r2:// locations need libcurl on the server host; install it or use a file:// location"
                ),
            ));
        }
        let cr = &mut *c;
        cr.lib = lib;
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
        let mut ptrs = [ptr::null_mut(); 17];
        for (i, sym) in SYMS.iter().enumerate() {
            let p = dlsym(lib, sym.as_ptr());
            if p.is_null() {
                dlclose(lib);
                crate::c::sift_host_free(c);
                return Err(write_tier_err(
                    err,
                    SIFT_TIER_E_NO_CURL,
                    &format!(
                        "{name_s} has no {}: it is not a libcurl this build can use",
                        sym.to_string_lossy()
                    ),
                ));
            }
            ptrs[i] = p;
        }
        let dst = (&raw mut cr.global_init).cast::<*mut c_void>();
        sift_pg_base::guard::copy_opt(ptrs.as_ptr(), dst, 17);
        cr.cx = cx;
        let ok = (cr.global_init)(3) == SC_OK;
        let easy = if ok {
            (cr.easy_init)()
        } else {
            ptr::null_mut()
        };
        let multi = if !easy.is_null() {
            (cr.multi_init)()
        } else {
            ptr::null_mut()
        };
        if !ok || easy.is_null() || multi.is_null() {
            if !easy.is_null() {
                (cr.easy_cleanup)(easy);
            }
            dlclose(lib);
            crate::c::sift_host_free(c);
            return Err(write_tier_err(
                err,
                SIFT_TIER_E_NO_CURL,
                &format!("{name_s} did not initialize"),
            ));
        }
        cr.easy = easy;
        cr.multi = multi;
        cr.rs = Box::into_raw(Box::new(CurlMultiState::new())).cast();
        Ok(c)
    }
}
pub(crate) unsafe fn sift_curl_close(c: *mut CSiftCurl) {
    if c.is_null() {
        return;
    }
    unsafe {
        {
            let cp = &mut *c;
            curl_state_close_inner(cp);
            if !cp.multi.is_null() {
                (cp.multi_cleanup)(cp.multi);
            }
            if !cp.easy.is_null() {
                (cp.easy_cleanup)(cp.easy);
            }
            if !cp.lib.is_null() {
                dlclose(cp.lib);
            }
        }
        crate::c::sift_host_free(c);
    }
}
fn req_reset_reply(r: &mut CSiftCurlReq) {
    unsafe {
        r.status = 0;
        r.received = 0;
        r.grow_len = 0;
        if !r.grow.is_null() {
            let p = *r.grow;
            if !p.is_null() {
                p.write(0);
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
}
fn push_headers(c: &CSiftCurl, r: &CSiftCurlReq) -> Result<*mut c_void, *mut c_void> {
    unsafe {
        let mut list: *mut c_void = ptr::null_mut();
        let hdrs = opt_slice(r.headers, r.nheaders.max(0) as usize);
        for &h in hdrs {
            let next = (c.slist_append)(list, h);
            if next.is_null() {
                return Err(list);
            }
            list = next;
        }
        if !r.upload.is_null() {
            let next = (c.slist_append)(list, c"Expect:".as_ptr());
            if next.is_null() {
                return Err(list);
            }
            list = next;
        }
        Ok(list)
    }
}
fn easy_acquire(c: &CSiftCurl, st: &mut CurlMultiState) -> *mut c_void {
    unsafe {
        if let Some(h) = st.pop_pooled_easy() {
            let p = h as *mut u8;
            (c.easy_reset)(p.cast());
            return p.cast();
        }
        (c.easy_init)()
    }
}
unsafe fn easy_release(c: &CSiftCurl, st: &mut CurlMultiState, h: *mut c_void, reuse: bool) {
    unsafe {
        if h.is_null() {
            return;
        }
        if st.release_easy(h as usize, reuse) {
            (c.easy_reset)(h);
        } else {
            (c.easy_cleanup)(h);
        }
    }
}
unsafe fn drain_multi_info(c: *mut CSiftCurl, st: &mut CurlMultiState) {
    unsafe {
        let cr = &*c;
        let mut left: c_int = 0;
        loop {
            let raw = (cr.multi_info)(cr.multi, &mut left);
            if raw.is_null() {
                break;
            }
            let msg = &*raw.cast::<CCurlMessage>();
            if msg.msg_type != 1 {
                continue;
            }
            if let Some((req_p, added, headers_p)) =
                st.complete_by_easy(msg.easy as usize, msg.result)
            {
                if msg.result == SC_OK {
                    let req = &mut *(req_p as *mut CSiftCurlReq);
                    req.status = curl_response_code(c, msg.easy);
                }
                if added {
                    (cr.multi_remove)(cr.multi, msg.easy);
                }
                easy_release(cr, st, msg.easy, msg.result == SC_OK);
                if headers_p != 0 {
                    (cr.slist_free_all)((headers_p as *mut u8).cast());
                }
            }
        }
    }
}
unsafe fn curl_st<'a>(c: &CSiftCurl) -> &'a mut CurlMultiState {
    unsafe { &mut *c.rs.cast::<CurlMultiState>() }
}
unsafe fn curl_state_close_inner(cr: &mut CSiftCurl) {
    unsafe {
        let raw = cr.rs;
        cr.rs = ptr::null_mut();
        let Some(mut st) = sift_pg_base::guard::take_raw_box(raw.cast::<CurlMultiState>()) else {
            return;
        };
        for xf in st.drain_all() {
            if xf.added && xf.easy != 0 {
                (cr.multi_remove)(cr.multi, (xf.easy as *mut u8).cast());
            }
            if xf.easy != 0 {
                (cr.easy_cleanup)((xf.easy as *mut u8).cast());
            }
            if xf.headers != 0 {
                (cr.slist_free_all)((xf.headers as *mut u8).cast());
            }
            if let Some(bx) = sift_pg_base::guard::take_raw_box(xf.xfer_box as *mut CCurlXferData) {
                if !bx.held.is_null() {
                    sift_curl_c_free_err(bx.held.cast());
                }
            }
        }
        for easy in st.drain_pool() {
            (cr.easy_cleanup)((easy as *mut u8).cast());
        }
    }
}
pub(crate) unsafe fn sift_rs_curl_multi_submit(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    r: *mut CSiftCurlReq,
    ud: *mut c_void,
    tier_err: *mut SiftTierErrC,
) -> Result<(c_int, *mut c_void), sift_host::SiftError> {
    unsafe {
        req_reset_reply(&mut *r);
        let (cr, st, req) = (&*c, curl_st(&*c), &mut *r);
        let easy = easy_acquire(cr, st);
        if easy.is_null() {
            let _ = write_tier_err(tier_err, SIFT_TIER_E_IO, "no memory for the async transfer");
            return Ok((SIFT_TIER_E_IO, ptr::null_mut()));
        }
        let hdrs = match push_headers(cr, req) {
            Ok(h) => h,
            Err(partial) => {
                easy_release(cr, st, easy, false);
                if !partial.is_null() {
                    (cr.slist_free_all)(partial);
                }
                let _ =
                    write_tier_err(tier_err, SIFT_TIER_E_IO, "no memory for the async transfer");
                return Ok((SIFT_TIER_E_IO, ptr::null_mut()));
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
        let mut crc = curl_set_options(c, easy, r, xfer_box, hdrs);
        if crc == SC_OK {
            crc = (cr.multi_add)(cr.multi, easy);
        }
        if crc != SC_OK {
            easy_release(cr, st, easy, false);
            if !hdrs.is_null() {
                (cr.slist_free_all)(hdrs);
            }
            sift_pg_base::guard::drop_raw_box(xfer_box);
            let _ = write_tier_err(
                tier_err,
                SIFT_TIER_E_IO,
                "cannot add transfer to persistent multi handle",
            );
            return Ok((SIFT_TIER_E_IO, ptr::null_mut()));
        }
        let id = st.add_xfer(
            owner as usize,
            ud as usize,
            r as usize,
            xfer_box as usize,
            easy as usize,
            hdrs as usize,
        );
        Ok((
            SIFT_TIER_OK,
            core::ptr::with_exposed_provenance_mut(id as usize),
        ))
    }
}
pub(crate) unsafe fn sift_rs_curl_multi_step(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    wait_ms: c_int,
    owner_inflight: *mut c_int,
    tier_err: *mut SiftTierErrC,
) -> Result<c_int, sift_host::SiftError> {
    unsafe {
        let (cr, st) = (&*c, curl_st(&*c));
        drain_multi_info(c, st);
        let (owner_done, any_active) = st.step_scan(owner as usize);
        let mut crc: c_int = 0;
        let mut running: c_int = 0;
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
        let inflight = st.count_owner_inflight(owner as usize) as i32;
        if !owner_inflight.is_null() {
            owner_inflight.write(inflight);
        }
        if crc != 0 {
            let _ = write_tier_err(
                tier_err,
                SIFT_TIER_E_IO,
                "persistent multi transfer step failed",
            );
            Ok(SIFT_TIER_E_IO)
        } else {
            Ok(SIFT_TIER_OK)
        }
    }
}

pub(crate) struct CurlPop {
    pub req: *mut CSiftCurlReq,
    pub ud: *mut c_void,
    pub status: c_int,
    pub held: *mut sift_abi::PgErrorData,
}

pub(crate) unsafe fn sift_rs_curl_multi_pop(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    tier_err: *mut SiftTierErrC,
) -> Result<Option<CurlPop>, sift_host::SiftError> {
    unsafe {
        let (cr, st) = (&*c, curl_st(&*c));
        drain_multi_info(c, st);
        let Some(xf) = st.pop_done(owner as usize) else {
            return Ok(None);
        };
        let Some(bx) = sift_pg_base::guard::take_raw_box(xf.xfer_box as *mut CCurlXferData) else {
            return Ok(None);
        };
        if !bx.held.is_null() {
            return Ok(Some(CurlPop {
                req: ptr::null_mut(),
                ud: ptr::null_mut(),
                status: SIFT_TIER_OK,
                held: bx.held.cast(),
            }));
        }
        let tst = if xf.result == SC_OK {
            SIFT_TIER_OK
        } else if xf.result == SC_ABORTED_BY_CALLBACK {
            write_tier_err(tier_err, SIFT_TIER_E_IO, "the transfer was interrupted")
        } else {
            let reason = if bx.overflow {
                "the response is longer than expected".to_string()
            } else {
                let sp = (cr.easy_strerror)(xf.result);
                if sp.is_null() {
                    "curl error".to_string()
                } else {
                    CStr::from_ptr(sp).to_string_lossy().into_owned()
                }
            };
            write_tier_err(
                tier_err,
                SIFT_TIER_E_IO,
                &format!("the transfer failed: {reason}"),
            )
        };
        Ok(Some(CurlPop {
            req: bx.r,
            ud: (xf.ud as *mut u8).cast(),
            status: tst,
            held: ptr::null_mut(),
        }))
    }
}
pub(crate) unsafe fn sift_rs_curl_multi_cancel(
    c: *mut CSiftCurl,
    target: *mut sift_abi::PgNode,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if c.is_null() || target.is_null() {
            return Ok(());
        }
        let (cr, st) = (&*c, curl_st(&*c));
        let Some(xf) = st.remove_by_id(target as usize as u64) else {
            return Ok(());
        };
        if xf.added && xf.easy != 0 {
            (cr.multi_remove)(cr.multi, (xf.easy as *mut u8).cast());
        }
        easy_release(cr, st, (xf.easy as *mut u8).cast(), false);
        if xf.headers != 0 {
            (cr.slist_free_all)((xf.headers as *mut u8).cast());
        }
        if let Some(bx) = sift_pg_base::guard::take_raw_box(xf.xfer_box as *mut CCurlXferData) {
            if !bx.held.is_null() {
                sift_curl_c_free_err(bx.held.cast());
            }
        }
        Ok(())
    }
}
unsafe fn drain_completed_xfers(
    c: *mut CSiftCurl,
    owner: *mut c_void,
    xfers: &mut [*mut c_void],
    held: &mut *mut sift_abi::PgErrorData,
) {
    while let Ok(Some(pop)) = unsafe { sift_rs_curl_multi_pop(c, owner, ptr::null_mut()) } {
        if !pop.held.is_null() {
            *held = pop.held;
            break;
        }
        let idx = pop.ud as usize;
        if idx < xfers.len() {
            xfers[idx] = ptr::null_mut();
        }
    }
}
pub(crate) unsafe fn sift_rs_curl_perform_batch(
    c: *mut CSiftCurl,
    requests: *mut CSiftCurlReq,
    n: c_int,
    tier_err: *mut SiftTierErrC,
) -> Result<(c_int, *mut sift_abi::PgErrorData), sift_host::SiftError> {
    unsafe {
        let count = n.max(0) as usize;
        let owner = requests.cast();
        let mut xfers: Vec<*mut c_void> = vec![ptr::null_mut(); count];
        let mut st = SIFT_TIER_OK;
        let mut inflight: c_int = 0;
        let reqs = opt_slice_mut(requests, count);
        for (i, (slot, req)) in xfers.iter_mut().zip(reqs.iter_mut()).enumerate() {
            let Ok((rc, id)) =
                sift_rs_curl_multi_submit(c, owner, req, (i as *mut u8).cast(), tier_err)
            else {
                break;
            };
            *slot = id;
            st = rc;
            if st != SIFT_TIER_OK {
                break;
            }
        }
        if st == SIFT_TIER_OK {
            if let Ok(rc) = sift_rs_curl_multi_step(c, owner, 0, &mut inflight, tier_err) {
                st = rc;
            }
        }
        let mut held = ptr::null_mut();
        while st == SIFT_TIER_OK && inflight > 0 && !sift_curl_c_interrupt_pending() {
            drain_completed_xfers(c, owner, &mut xfers, &mut held);
            if !held.is_null() {
                break;
            }
            if inflight > 0 {
                if let Ok(rc) = sift_rs_curl_multi_step(c, owner, 100, &mut inflight, tier_err) {
                    st = rc;
                }
            }
        }
        if st == SIFT_TIER_OK && held.is_null() && !sift_curl_c_interrupt_pending() {
            drain_completed_xfers(c, owner, &mut xfers, &mut held);
        }
        for xf in xfers {
            if !xf.is_null() {
                let _ = sift_rs_curl_multi_cancel(c, xf.cast());
            }
        }
        Ok((st, held))
    }
}

pub(crate) struct CurlOnce {
    pub again: bool,
    pub retry_after_s: c_long,
    pub aborted: bool,
    pub held: *mut sift_abi::PgErrorData,
    pub rc: c_int,
}

pub(crate) unsafe fn sift_rs_curl_perform_once(
    c: *mut CSiftCurl,
    r: *mut CSiftCurlReq,
    tier_err: *mut SiftTierErrC,
) -> Result<CurlOnce, sift_host::SiftError> {
    unsafe {
        let (cr, req) = (&*c, &mut *r);
        req_reset_reply(req);
        (cr.easy_reset)(cr.easy);
        let mut out = CurlOnce {
            again: false,
            retry_after_s: 0,
            aborted: false,
            held: ptr::null_mut(),
            rc: SIFT_TIER_OK,
        };
        let hdrs = match push_headers(cr, req) {
            Ok(h) => h,
            Err(partial) => {
                if !partial.is_null() {
                    (cr.slist_free_all)(partial);
                }
                let _ = write_tier_err(
                    tier_err,
                    SIFT_TIER_E_IO,
                    "no memory for the headers of the request",
                );
                out.rc = SIFT_TIER_E_IO;
                return Ok(out);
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
        let crc = {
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
        out.again =
            (crc == SC_OK && curl_is_transient_status(status)) || curl_is_transient_error(crc);
        out.retry_after_s = x.retry_after_s;
        if !x.held.is_null() {
            out.held = x.held.cast();
            out.rc = SIFT_TIER_E_IO;
            return Ok(out);
        }
        if crc == SC_ABORTED_BY_CALLBACK {
            out.aborted = true;
            let _ = write_tier_err(tier_err, SIFT_TIER_E_IO, "the transfer was interrupted");
            out.rc = SIFT_TIER_E_IO;
            return Ok(out);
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
            out.rc = SIFT_TIER_E_IO;
            return Ok(out);
        }
        Ok(out)
    }
}
