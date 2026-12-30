use crate::f2::storage::tier::curl_policy::{CCurlXferData, CSiftCurl, CSiftCurlReq};
use crate::guard::{opt_slice, opt_slice_mut};
use core::ffi::{c_char, c_int, c_long, c_void};
use core::ptr;
use sift_f2_tier::curl_state::SC_OK;
use sift_f2_tier::fc_shm::curl_timeout_secs;
use sift_f2_tier::fc_shm::{CurlHeaderAction, curl_parse_header_line};
const GROW_MAX: u64 = 64u64 << 20;
const SC_READFUNC_ABORT: usize = 0x1000_0000;
const SC_INFO_RESPONSE_CODE: c_int = 0x20_0002;
const SC_WRITEDATA: c_int = 10001;
const SC_URL: c_int = 10002;
const SC_READDATA: c_int = 10009;
const SC_HEADERDATA: c_int = 10029;
const SC_USERAGENT: c_int = 10018;
const SC_HTTPHEADER: c_int = 10023;
const SC_CUSTOMREQUEST: c_int = 10036;
const SC_XFERINFODATA: c_int = 10057;
const SC_TIMEOUT: c_int = 13;
const SC_LOW_SPEED_LIMIT: c_int = 19;
const SC_LOW_SPEED_TIME: c_int = 20;
const SC_NOPROGRESS: c_int = 43;
const SC_NOBODY: c_int = 44;
const SC_UPLOAD: c_int = 46;
const SC_FOLLOWLOCATION: c_int = 52;
const SC_CONNECTTIMEOUT: c_int = 78;
const SC_PROTOCOLS: c_int = 181;
const SC_PROTO_HTTP_HTTPS: i64 = 3;
const SC_NOSIGNAL: c_int = 99;
const SC_WRITEFUNCTION: c_int = 20011;
const SC_READFUNCTION: c_int = 20012;
const SC_HEADERFUNCTION: c_int = 20079;
const SC_XFERINFOFUNCTION: c_int = 20219;
const SC_INFILESIZE_LARGE: c_int = 30115;
#[repr(C)]
struct CSiftTierSrc {
    len: u64,
    read: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void),
    arg: *mut c_void,
}
#[repr(C)]
struct CReadArg {
    src: *const CSiftTierSrc,
    off: u64,
    n: u64,
    buf: *mut c_char,
}
unsafe extern "C" {
    fn sift_curl_c_guarded(
        fn_ptr: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
    ) -> *mut c_void;
}
sift_pg_base::pg_extern! {
    fn sift_curl_c_grow_buf(slot: *mut *mut c_char, cap: u64) -> *mut c_void;
    fn sift_curl_c_setopt(c: *mut CSiftCurl, easy: *mut c_void, kind: c_int, opt: c_int, ival: i64, pval: *const c_void) -> c_int;
    fn sift_curl_c_ctl(op: c_int, p: *mut sift_abi::PgErrorData) -> c_int;
}
#[inline]
pub(crate) fn sift_curl_c_interrupt_pending() -> bool {
    unsafe { sift_curl_c_ctl(0, ptr::null_mut()) != 0 }
}
#[inline]
pub(crate) unsafe fn sift_curl_c_free_err(held: *mut sift_abi::PgErrorData) {
    if !held.is_null() {
        unsafe {
            let _ = sift_curl_c_ctl(2, held);
        }
    }
}
#[inline]
pub(crate) unsafe fn sift_curl_c_rethrow(held: *mut sift_abi::PgErrorData) -> ! {
    unsafe {
        let _ = sift_curl_c_ctl(3, held);
    }
    sift_pg_base::guard::diverge_abort("sift_curl_c_rethrow")
}
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_curl_write_cb(
    ptr: *mut c_char,
    size: usize,
    nmemb: usize,
    ud: *mut c_void,
) -> usize {
    unsafe {
        let x = &mut *ud.cast::<CCurlXferData>();
        let r = &mut *x.r;
        let n = (size as u64).saturating_mul(nmemb as u64);
        if !r.grow.is_null() {
            if r.grow_len + n > GROW_MAX {
                x.overflow = true;
                return 0;
            }
            let need = r.grow_len + n + 1;
            if need > x.grow_cap {
                let new_cap = x.grow_cap.saturating_mul(2).max(need).min(GROW_MAX + 1);
                x.grow_cap = new_cap;
                let held = sift_curl_c_grow_buf(r.grow, new_cap);
                if !held.is_null() {
                    x.held = held;
                    return 0;
                }
            }
            {
                let start = r.grow_len as usize;
                let len = n as usize;
                let src = opt_slice(ptr, len);
                let buf = opt_slice_mut(*r.grow, start + len + 1);
                if let Some(slice) = buf.get_mut(start..start + len) {
                    slice.copy_from_slice(src);
                }
                if let Some(nul) = buf.get_mut(start + len) {
                    *nul = 0;
                }
            }
            r.grow_len += n;
        } else if !r.dst.is_null() && x.hdr_status / 100 != 2 {
            return n as usize;
        } else if !r.dst.is_null() && r.received + n <= r.dst_cap {
            let start = r.received as usize;
            let len = n as usize;
            let src = opt_slice(ptr, len);
            let dst = opt_slice_mut(r.dst, r.dst_cap as usize);
            if let Some(slice) = dst.get_mut(start..start + len) {
                slice.copy_from_slice(src);
            }
        } else if !r.dst.is_null() {
            x.overflow = true;
            return 0;
        }
        r.received += n;
        n as usize
    }
}
unsafe extern "C" fn curl_header_cb(
    ptr: *mut c_char,
    size: usize,
    nmemb: usize,
    ud: *mut c_void,
) -> usize {
    unsafe {
        let total = size.saturating_mul(nmemb);
        if total < 256 {
            let x = &mut *ud.cast::<CCurlXferData>();
            tier_curl_parse_hdr_raw(
                ptr,
                total,
                &mut x.hdr_status,
                &mut x.retry_after_s,
                &mut *x.r,
            );
        }
        total
    }
}
unsafe extern "C" fn curl_read_source(arg: *mut c_void) {
    unsafe {
        let a = &*arg.cast::<CReadArg>();
        let src = &*a.src;
        (src.read)(src.arg, a.off, a.n, a.buf.cast());
    }
}
unsafe extern "C" fn curl_read_cb(
    buf: *mut c_char,
    size: usize,
    nitems: usize,
    ud: *mut c_void,
) -> usize {
    unsafe {
        let x = &mut *ud.cast::<CCurlXferData>();
        let r = &*x.r;
        let src = &*r.upload.cast::<CSiftTierSrc>();
        let n = (size as u64)
            .saturating_mul(nitems as u64)
            .min(src.len.saturating_sub(x.sent));
        if n == 0 {
            return 0;
        }
        let mut a = CReadArg {
            src: src as *const CSiftTierSrc,
            off: x.sent,
            n,
            buf,
        };
        let held = sift_curl_c_guarded(curl_read_source, (&raw mut a).cast());
        if !held.is_null() {
            x.held = held;
            return SC_READFUNC_ABORT;
        }
        x.sent += n;
        n as usize
    }
}
unsafe extern "C" fn curl_progress_cb(
    ud: *mut c_void,
    _a: i64,
    _b: i64,
    _c: i64,
    _d: i64,
) -> c_int {
    unsafe {
        let x = &*ud.cast::<CCurlXferData>();
        let cleanup = (&*x.r).cleanup;
        if !cleanup && sift_curl_c_ctl(1, ptr::null_mut()) != 0 {
            1
        } else {
            0
        }
    }
}
pub(crate) unsafe fn curl_set_options(
    c: *mut CSiftCurl,
    easy: *mut c_void,
    r: *mut CSiftCurlReq,
    x: *mut CCurlXferData,
    hdrs: *mut c_void,
) -> c_int {
    unsafe {
        let req = &*r;
        let body_bytes = if !req.upload.is_null() {
            (&*req.upload.cast::<CSiftTierSrc>()).len
        } else {
            req.dst_cap
        };
        let secs = curl_timeout_secs(req.cleanup, body_bytes);
        let lopts: [(c_int, i64); 8] = [
            (SC_FOLLOWLOCATION, 0),
            (SC_PROTOCOLS, SC_PROTO_HTTP_HTTPS),
            (SC_NOSIGNAL, 1),
            (SC_CONNECTTIMEOUT, 10),
            (SC_LOW_SPEED_LIMIT, 1),
            (SC_LOW_SPEED_TIME, 60),
            (SC_TIMEOUT, secs),
            (SC_NOPROGRESS, 0),
        ];
        let popts: [(c_int, *const c_void); 9] = [
            (SC_URL, req.url.cast()),
            (SC_USERAGENT, c"pg_sift-tier".as_ptr().cast()),
            (SC_HTTPHEADER, hdrs),
            (
                SC_WRITEFUNCTION,
                (sift_tier_curl_write_cb as *const u8).cast(),
            ),
            (SC_WRITEDATA, x.cast()),
            (SC_HEADERFUNCTION, (curl_header_cb as *const u8).cast()),
            (SC_HEADERDATA, x.cast()),
            (SC_XFERINFOFUNCTION, (curl_progress_cb as *const u8).cast()),
            (SC_XFERINFODATA, x.cast()),
        ];
        for (opt, val) in lopts {
            let rc = sift_curl_c_setopt(c, easy, 0, opt, val, ptr::null());
            if rc != SC_OK {
                return rc;
            }
        }
        for (opt, val) in popts {
            let rc = sift_curl_c_setopt(c, easy, 1, opt, 0, val);
            if rc != SC_OK {
                return rc;
            }
        }
        let method = sift_pg_base::cstr::cstr_bytes(req.method);
        if method == b"HEAD" {
            return sift_curl_c_setopt(c, easy, 0, SC_NOBODY, 1, ptr::null());
        }
        if method == b"DELETE" {
            return sift_curl_c_setopt(c, easy, 1, SC_CUSTOMREQUEST, 0, c"DELETE".as_ptr().cast());
        }
        let mut rc = SC_OK;
        if !req.upload.is_null() {
            let len = (&*req.upload.cast::<CSiftTierSrc>()).len as i64;
            rc = sift_curl_c_setopt(c, easy, 0, SC_UPLOAD, 1, ptr::null());
            if rc == SC_OK {
                rc = sift_curl_c_setopt(c, easy, 2, SC_INFILESIZE_LARGE, len, ptr::null());
            }
            if rc == SC_OK {
                rc = sift_curl_c_setopt(
                    c,
                    easy,
                    1,
                    SC_READFUNCTION,
                    0,
                    (curl_read_cb as *const u8).cast(),
                );
            }
            if rc == SC_OK {
                rc = sift_curl_c_setopt(c, easy, 1, SC_READDATA, 0, x.cast());
            }
        }
        if rc == SC_OK && method == b"POST" {
            rc = sift_curl_c_setopt(c, easy, 1, SC_CUSTOMREQUEST, 0, c"POST".as_ptr().cast());
        }
        rc
    }
}
pub(crate) unsafe fn curl_response_code(c: *mut CSiftCurl, easy: *mut c_void) -> c_long {
    let mut status: c_long = 0;
    unsafe {
        let _ = sift_curl_c_setopt(
            c,
            easy,
            3,
            SC_INFO_RESPONSE_CODE,
            0,
            (&raw mut status).cast(),
        );
    }
    status
}

pub(crate) unsafe fn tier_curl_parse_hdr_raw(
    line: *const c_char,
    len: usize,
    hdr_status: &mut c_long,
    retry_after_s: &mut c_long,
    r: &mut CSiftCurlReq,
) {
    let bytes = unsafe { opt_slice(line.cast::<u8>(), len) };
    let text = core::str::from_utf8(bytes).unwrap_or("");
    match curl_parse_header_line(text, r.has_content_range, r.etag.len()) {
        CurlHeaderAction::None => {}
        CurlHeaderAction::HttpStatus(st) => {
            *hdr_status = c_long::try_from(st).unwrap_or(0);
            r.has_content_range = false;
            r.bad_content_range = false;
            r.cr_start = 0;
            r.cr_end = 0;
            r.cr_total = u64::MAX;
        }
        CurlHeaderAction::ContentLength(cl) => {
            r.content_length = cl;
        }
        CurlHeaderAction::ContentRangeOk { start, end, total } => {
            r.cr_start = start;
            r.cr_end = end;
            r.cr_total = total;
            r.has_content_range = true;
        }
        CurlHeaderAction::ContentRangeBad => {
            r.bad_content_range = true;
        }
        CurlHeaderAction::RetryAfterSecs(secs) => {
            *retry_after_s = c_long::try_from(secs).unwrap_or(0);
        }
        CurlHeaderAction::Etag(tag) => {
            let tb = tag.as_bytes();
            let n = tb.len().min(r.etag.len().saturating_sub(1));
            for (dst, &b) in r.etag[..n].iter_mut().zip(&tb[..n]) {
                *dst = b as c_char;
            }
            r.etag[n] = 0;
        }
    }
}
