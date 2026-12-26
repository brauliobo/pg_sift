//! S3 async transfer ops, backend open, and close split from `tier_s3.rs`.

use crate::f2::storage::tier::s3_api::sift_r3_s3_ops;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::s3::{parse_list_v2_xml, retryable_http_status};
use sift_f2_tier::sigv4::uri_encode;
use sift_f2_tier::wire::key_ok;

use crate::c_host::{sift_host_free, sift_host_interrupt_pending};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SIFT_TIER_E_URI, SIFT_TIER_OK, SiftTierErrC, map_tier_status,
    write_tier_err,
};
use crate::ffi_guard;

use crate::f2::storage::common::pg_alloc_cur;
use crate::f2::storage::tier::io::{
    CTierBackend, CTierListing, CTierOpen, CTierRangeGet, sift_tier_list_close,
};
use crate::f2::storage::tier::prefetch::CTierAsyncDone;
use crate::f2::storage::tier::s3::{
    CCurlReq, CS3Be, GetenvFn, PreparedReq, env_value, http_fail, load_credentials_into,
    parse_endpoint, reload_credentials, s3_get_impl, s3_prepare, s3_request,
    validate_range_response,
};
use crate::f2::storage::tier::upload::cstr_str;

use crate::f2::storage::abi::{KEY_SLOT_LEN, LISTING_CAP};

struct S3AsyncReq {
    curl_req: CCurlReq,
    _prep: PreparedReq,
    xfer: *mut c_void,
    user_ud: *mut c_void,
    key: String,
    off: u64,
    len: u64,
    dst: *mut c_void,
}

use crate::f2::storage::tier::remote_api::{
    sift_curl_multi_cancel, sift_curl_multi_pop, sift_curl_multi_step, sift_curl_multi_submit,
};

use crate::f2::storage::tier::curl_policy::{sift_curl_close, sift_curl_open};

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `s3_ops.list`.
pub(crate) unsafe extern "C" fn sift_rs_s3_list(
    be: *mut CTierBackend,
    prefix: *const c_char,
    page: *mut CTierListing,
    tier_err: *mut SiftTierErrC,
    rc_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `be` points to a `CS3Be`; `page` is valid writable storage.
        let (b, pg) = unsafe { (&mut *be.cast::<CS3Be>(), &mut *page) };
        let pref_s = cstr_str(prefix);
        pg.n = 0;
        let full = if b.prefix.is_empty() {
            pref_s.to_owned()
        } else {
            format!("{}/{pref_s}", b.prefix)
        };
        let enc = uri_encode(&full, false);
        let token = if !pg.cursor.is_null() {
            Some(uri_encode(cstr_str(pg.cursor.cast()), false))
        } else {
            None
        };
        let query = match token {
            Some(ref t) => {
                format!("continuation-token={t}&list-type=2&max-keys={LISTING_CAP}&prefix={enc}")
            }
            None => format!("list-type=2&max-keys={LISTING_CAP}&prefix={enc}"),
        };
        // SAFETY: closes previous S3 cursor if any.
        unsafe { sift_tier_list_close(be, page) };
        let mut body_ptr: *mut c_char = ptr::null_mut();
        let mut r = CCurlReq {
            grow: &mut body_ptr,
            ..CCurlReq::default()
        };
        let mut rc = s3_request(
            b,
            "GET",
            None,
            &query,
            0,
            0,
            EMPTY_SHA256_HEX,
            &mut r,
            tier_err,
        )?;
        if rc == SIFT_TIER_OK && r.status != 200 {
            rc = http_fail(&r, tier_err, "the listing", pref_s);
        }
        let body_s = if body_ptr.is_null() {
            ""
        } else {
            cstr_str(body_ptr)
        };
        if rc == SIFT_TIER_OK {
            match parse_list_v2_xml(body_s, &b.prefix, pref_s) {
                Ok(parsed) => {
                    if let Some(next_tok) = parsed.next_cursor {
                        let bytes = next_tok.as_bytes();
                        let dst = pg_alloc_cur(bytes.len() + 1, false)?;
                        // SAFETY: `dst` holds `bytes.len() + 1` writable bytes.
                        unsafe {
                            ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                            dst.add(bytes.len()).write(0);
                        }
                        pg.cursor = dst.cast();
                    }
                    for rel_k in &parsed.keys {
                        if (pg.n as usize) == LISTING_CAP {
                            // SAFETY: `tier_err` is null or writable.
                            rc = unsafe {
                                write_tier_err(
                                    tier_err,
                                    SIFT_TIER_E_IO,
                                    &format!("the listing of {pref_s} exceeds its page size"),
                                )
                            };
                            break;
                        }
                        let slot = &mut pg.keys[pg.n as usize];
                        slot.fill(0);
                        let kb = rel_k.as_bytes();
                        let n = kb.len().min(KEY_SLOT_LEN - 1);
                        for (d, &ch) in slot[..n].iter_mut().zip(&kb[..n]) {
                            *d = ch as c_char;
                        }
                        pg.n += 1;
                    }
                }
                Err(e) => {
                    // SAFETY: `tier_err` is null or writable.
                    rc = unsafe { write_tier_err(tier_err, map_tier_status(e.status), &e.msg) };
                }
            }
        }
        if !body_ptr.is_null() {
            // SAFETY: `body_ptr` was `palloc`'d by curl grow callback.
            unsafe { sift_host_free(body_ptr.cast()) };
        }
        // SAFETY: `rc_out` writable.
        unsafe { rc_out.write(rc) };
        Ok(())
    })
}

///
/// # Safety
/// Pointers must satisfy `SiftTierBackendOps.async_submit`.
pub(crate) unsafe extern "C" fn sift_r3_s3_async_submit(
    be: *mut CTierBackend,
    owner: *mut c_void,
    get: *const CTierRangeGet,
    ud: *mut c_void,
    out: *mut *mut c_void,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `out`, `be`, `get` are valid.
    let (b, g) = unsafe {
        out.write(ptr::null_mut());
        (&*be.cast::<CS3Be>(), &*get)
    };
    let ks = cstr_str(g.key);
    if !key_ok(ks) {
        // SAFETY: `err` is null or writable.
        return unsafe {
            write_tier_err(err, SIFT_TIER_E_ARG, &format!("{ks} is not an object name"))
        };
    }
    if g.len == 0 {
        // SAFETY: `err` is null or writable.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, &format!("an empty range of {ks}")) };
    }
    let prep = match s3_prepare(b, "GET", Some(ks), "", g.off, g.len, EMPTY_SHA256_HEX, err) {
        Ok(p) => p,
        Err(rc) => return rc,
    };
    let mut boxed = Box::new(S3AsyncReq {
        curl_req: CCurlReq {
            dst: g.dst.cast::<c_char>(),
            dst_cap: g.len,
            ..CCurlReq::default()
        },
        _prep: prep,
        xfer: ptr::null_mut(),
        user_ud: ud,
        key: ks.to_owned(),
        off: g.off,
        len: g.len,
        dst: g.dst,
    });
    boxed._prep.apply_to(&mut boxed.curl_req);
    let raw = Box::into_raw(boxed);
    // SAFETY: `raw` is stable heap allocation for async transfer lifetime.
    let rc = unsafe {
        sift_curl_multi_submit(
            b.curl,
            owner,
            (&raw mut (*raw).curl_req).cast(),
            raw.cast(),
            &mut (*raw).xfer,
            err,
        )
    };
    if rc != SIFT_TIER_OK {
        // SAFETY: reclaims `raw` on failure.
        drop(unsafe { Box::from_raw(raw) });
        return rc;
    }
    let mut inflight: c_int = 0;
    // SAFETY: non-blocking step kick.
    unsafe {
        let _ = sift_curl_multi_step(b.curl, owner, 0, &mut inflight, err);
        out.write(raw.cast());
    }
    SIFT_TIER_OK
}

/// Async step for S3 multi handle.
///
/// # Safety
/// Pointers must satisfy `SiftTierBackendOps.async_step`.
pub(crate) unsafe extern "C" fn sift_r3_s3_async_step(
    be: *mut CTierBackend,
    owner: *mut c_void,
    wait_ms: c_int,
    inflight: *mut c_int,
    err: *mut SiftTierErrC,
) -> c_int {
    // SAFETY: `be` points to a `CS3Be`.
    let b = unsafe { &*be.cast::<CS3Be>() };
    // SAFETY: forwards to non-throwing `sift_curl_multi_step`.
    unsafe { sift_curl_multi_step(b.curl, owner, wait_ms, inflight, err) }
}

/// # Safety
/// Called via `SIFT_RS_CALL` trampoline for `s3_ops.async_pop`.
pub(crate) unsafe extern "C" fn sift_rs_s3_async_pop(
    be: *mut CTierBackend,
    owner: *mut c_void,
    done: *mut CTierAsyncDone,
    popped_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `be` points to a `CS3Be`.
        let b = unsafe { &mut *be.cast::<CS3Be>() };
        let mut creq: *mut CCurlReq = ptr::null_mut();
        let mut ud: *mut c_void = ptr::null_mut();
        let mut st_tier = SIFT_TIER_OK;
        let mut terr = SiftTierErrC::default();
        // SAFETY: non-throwing pop.
        if !unsafe {
            sift_curl_multi_pop(
                b.curl,
                owner,
                (&raw mut creq).cast(),
                &mut ud,
                &mut st_tier,
                &mut terr,
            )
        } {
            // SAFETY: `popped_out` writable.
            unsafe { popped_out.write(false) };
            return Ok(());
        }
        // SAFETY: `ud` was created via `Box::into_raw` in `sift_r3_s3_async_submit`.
        let req = unsafe { Box::from_raw(ud.cast::<S3AsyncReq>()) };
        if st_tier == SIFT_TIER_OK {
            st_tier = validate_range_response(&req.curl_req, &req.key, req.off, req.len, &mut terr);
            let code = req.curl_req.status as u16;
            if st_tier != SIFT_TIER_OK
                && (retryable_http_status(code)
                    || ((req.curl_req.status == 400 || req.curl_req.status == 403)
                        && reload_credentials(b)))
            {
                terr = SiftTierErrC::default();
                st_tier = s3_get_impl(b, &req.key, req.off, req.len, req.dst, &mut terr)?;
            }
        // SAFETY: non-throwing interrupt flag read.
        } else if !unsafe { sift_host_interrupt_pending() } {
            terr = SiftTierErrC::default();
            st_tier = s3_get_impl(b, &req.key, req.off, req.len, req.dst, &mut terr)?;
        }
        // SAFETY: `done` and `popped_out` writable.
        unsafe {
            done.write(CTierAsyncDone {
                ud: req.user_ud,
                status: st_tier,
                err: terr,
            });
            popped_out.write(true);
        }
        Ok(())
    })
}

/// Cancels an in-flight S3 async request.
///
/// # Safety
/// `be` and optional `req` must be valid.
pub(crate) unsafe extern "C" fn sift_r3_s3_async_cancel(be: *mut CTierBackend, req: *mut c_void) {
    if req.is_null() {
        return;
    }
    // SAFETY: `be` points to a `CS3Be`, `req` to a `S3AsyncReq`.
    let (b, r) = unsafe {
        (
            &*be.cast::<CS3Be>(),
            Box::from_raw(req.cast::<S3AsyncReq>()),
        )
    };
    // SAFETY: cancels curl transfer before dropping `r` (and its header buffers).
    unsafe { sift_curl_multi_cancel(b.curl, r.xfer) };
}

/// Closes an S3 backend and zeroes secrets.
///
/// # Safety
/// `be` was allocated by `sift_tier_s3_open`.
pub(crate) unsafe extern "C" fn sift_r3_s3_close(be: *mut CTierBackend) {
    // SAFETY: `be` was created via `Box::into_raw` in `sift_tier_s3_open`.
    let mut b = unsafe { Box::from_raw(be.cast::<CS3Be>()) };
    // SAFETY: closes curl handle.
    unsafe { sift_curl_close(b.curl) };
    // Zero sensitive strings before drop.
    // SAFETY: writing zeros to owned Vec bytes.
    unsafe {
        b.secret.as_bytes_mut().fill(0);
        b.token.as_bytes_mut().fill(0);
    }
}

/// Opens an `s3://` or `r2://` storage backend.
///
/// # Safety
/// `o`, `bucket`, `prefix`, and `err` must be valid.
pub(crate) unsafe fn sift_tier_s3_open(
    o: *const CTierOpen,
    r2: bool,
    bucket: *const c_char,
    prefix: *const c_char,
    err: *mut SiftTierErrC,
) -> *mut CTierBackend {
    // SAFETY: `o` is valid.
    let open = unsafe { &*o };
    let bucket_s = cstr_str(bucket).to_owned();
    let prefix_s = cstr_str(prefix).to_owned();
    let mut curl: *mut c_void = ptr::null_mut();
    // SAFETY: non-throwing dlopen of libcurl.
    if unsafe { sift_curl_open(open.curl_soname, &mut curl, err) } != SIFT_TIER_OK {
        return ptr::null_mut();
    }
    let getenv_fn: Option<GetenvFn> = open.getenv_fn;
    let region_env =
        env_value(getenv_fn, "AWS_REGION").or_else(|| env_value(getenv_fn, "AWS_DEFAULT_REGION"));
    let ep_s = cstr_str(open.endpoint);
    let (scheme, host, path_style) = if !ep_s.is_empty() {
        let Some((sc, ho)) = parse_endpoint(ep_s) else {
            // SAFETY: closes curl and writes error.
            unsafe {
                sift_curl_close(curl);
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_URI,
                    "the endpoint must be http://host[:port] or https://host[:port], with no user, path or query",
                );
            }
            return ptr::null_mut();
        };
        (sc, ho, true)
    } else if r2 {
        // SAFETY: closes curl and writes error.
        unsafe {
            sift_curl_close(curl);
            let _ = write_tier_err(
                err,
                SIFT_TIER_E_URI,
                "an r2:// location needs the endpoint of the account (https://<account>.r2.cloudflarestorage.com)",
            );
        }
        return ptr::null_mut();
    } else if let Some(ref reg) = region_env {
        let ps = bucket_s.contains('.');
        let ho = if ps {
            format!("s3.{reg}.amazonaws.com")
        } else {
            format!("{bucket_s}.s3.{reg}.amazonaws.com")
        };
        ("https".to_owned(), ho, ps)
    } else {
        // SAFETY: closes curl and writes error.
        unsafe {
            sift_curl_close(curl);
            let _ = write_tier_err(
                err,
                SIFT_TIER_E_URI,
                "an s3:// location needs AWS_REGION in the environment of the server, or an endpoint",
            );
        }
        return ptr::null_mut();
    };
    let region = if r2 {
        "auto".to_owned()
    } else {
        region_env.unwrap_or_else(|| "us-east-1".to_owned())
    };
    let Some((access, secret, token)) = load_credentials_into(getenv_fn, err) else {
        // SAFETY: closes curl on credential failure.
        unsafe { sift_curl_close(curl) };
        return ptr::null_mut();
    };
    let boxed = Box::new(CS3Be {
        base: CTierBackend {
            ops: sift_r3_s3_ops().cast(),
            is_local: false,
            _pad: [0; 7],
        },
        curl,
        getenv_fn,
        path_style,
        scheme,
        host,
        bucket: bucket_s,
        prefix: prefix_s,
        region,
        access,
        secret,
        token,
    });
    Box::into_raw(boxed).cast::<CTierBackend>()
}
