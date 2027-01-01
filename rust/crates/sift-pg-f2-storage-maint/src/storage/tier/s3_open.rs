use crate::c::sift_host_interrupt_pending;
use crate::f2::storage::abi::LISTING_CAP;
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SIFT_TIER_E_URI, SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::f2::storage::tier::io::{CTierBackend, CTierOpen, ListCursor, Listing};
use crate::f2::storage::tier::prefetch::CTierAsyncDone;
use crate::f2::storage::tier::s3::{
    CCurlReq, CS3Be, GetenvFn, PreparedReq, env_value, http_fail, load_credentials_into, parse_endpoint,
    reload_credentials, s3_prepare, s3_request, validate_range_response,
};
use core::ffi::c_int;
use core::ptr;
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::s3::{parse_list_v2_xml, retryable_http_status};
use sift_f2_tier::sigv4::uri_encode;
use sift_f2_tier::wire::key_ok;
use sift_pg_base::guard::cstr_or_empty;
#[derive(Debug)]
pub(crate) struct S3AsyncReq {
    curl_req: CCurlReq,
    _prep: PreparedReq,
    xfer: u64,
    slot: usize,
    key: String,
    off: u64,
    dst: Vec<u8>,
}
use super::curl_policy::sift_curl_open;
use crate::f2::storage::tier::remote_api::{
    sift_curl_multi_cancel, sift_curl_multi_pop, sift_curl_multi_step, sift_curl_multi_submit,
};
impl CS3Be {
    pub(crate) fn list(
        &mut self,
        prefix: &str,
        page: &mut Listing,
        err: &mut SiftTierErrC,
    ) -> Result<c_int, sift_host::SiftError> {
        page.keys.clear();
        let full = if self.prefix.is_empty() { prefix.to_owned() } else { format!("{}/{prefix}", self.prefix) };
        let enc = uri_encode(&full, false);
        let token = match core::mem::take(&mut page.cursor) {
            ListCursor::Token(t) => format!("continuation-token={}&", uri_encode(&t, false)),
            _ => String::new(),
        };
        let query = format!("{token}list-type=2&max-keys={LISTING_CAP}&prefix={enc}");
        let mut body_ptr = ptr::null_mut();
        let mut r = CCurlReq { grow: &mut body_ptr, ..CCurlReq::default() };
        let mut rc = s3_request(self, "GET", None, &query, 0, 0, EMPTY_SHA256_HEX, &mut r, err)?;
        // SAFETY: the request left null or a NUL-terminated body that it allocated for us.
        let body = unsafe {
            let body = sift_pg_base::guard::cstr_or_empty(body_ptr).to_owned();
            sift_pg_base::guard::free_opt(body_ptr);
            body
        };
        if rc == SIFT_TIER_OK && r.status != 200 {
            rc = http_fail(&r, err, "the listing", prefix);
        }
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        let mut parsed = match parse_list_v2_xml(&body, &self.prefix, prefix) {
            Ok(parsed) => parsed,
            Err(e) => return Ok(write_tier_err(err, map_tier_status(e.status), &e.msg)),
        };
        if let Some(next) = parsed.next_cursor {
            page.cursor = ListCursor::Token(next);
        }
        if parsed.keys.len() > LISTING_CAP {
            parsed.keys.truncate(LISTING_CAP);
            rc = write_tier_err(err, SIFT_TIER_E_IO, &format!("the listing of {prefix} exceeds its page size"));
        }
        page.keys = parsed.keys;
        Ok(rc)
    }
}
pub(crate) unsafe fn sift_r3_s3_async_submit(
    b: &mut CS3Be,
    owner: usize,
    ks: &str,
    off: u64,
    mut dst: Vec<u8>,
    slot: usize,
    err: &mut SiftTierErrC,
) -> Result<usize, c_int> {
    unsafe {
        let len = dst.len() as u64;
        if !key_ok(ks) {
            return Err(write_tier_err(err, SIFT_TIER_E_ARG, &format!("{ks} is not an object name")));
        }
        if len == 0 {
            return Err(write_tier_err(err, SIFT_TIER_E_ARG, &format!("an empty range of {ks}")));
        }
        let prep = match s3_prepare(b, "GET", Some(ks), "", off, len, EMPTY_SHA256_HEX, err) {
            Ok(p) => p,
            Err(rc) => return Err(rc),
        };
        let mut boxed = Box::new(S3AsyncReq {
            curl_req: CCurlReq { dst: dst.as_mut_ptr().cast(), dst_cap: len, ..CCurlReq::default() },
            _prep: prep,
            xfer: 0,
            slot,
            key: ks.to_owned(),
            off,
            dst,
        });
        boxed._prep.apply_to(&mut boxed.curl_req);
        let key = (&raw mut *boxed) as usize;
        boxed.xfer = sift_curl_multi_submit(&b.curl, owner, &mut boxed.curl_req, key, err)?;
        b.inflight.insert(key, boxed);
        let mut inflight = 0;
        sift_curl_multi_step(&b.curl, owner, 0, &mut inflight, err);
        Ok(key)
    }
}
pub(crate) unsafe fn sift_r3_s3_async_step(
    b: &mut CS3Be,
    owner: usize,
    wait_ms: c_int,
    inflight: &mut c_int,
    err: &mut SiftTierErrC,
) -> c_int {
    unsafe { sift_curl_multi_step(&b.curl, owner, wait_ms, inflight, err) }
}
pub(crate) unsafe fn sift_rs_s3_async_pop(
    b: &mut CS3Be,
    owner: usize,
) -> Result<Option<CTierAsyncDone>, sift_host::SiftError> {
    unsafe {
        let mut terr = SiftTierErrC::default();
        let Some((ud, mut st_tier)) = sift_curl_multi_pop(&b.curl, owner, &mut terr) else {
            return Ok(None);
        };
        let Some(mut req) = b.inflight.remove(&ud) else {
            return Ok(None);
        };
        if st_tier == SIFT_TIER_OK {
            st_tier = validate_range_response(&req.curl_req, &req.key, req.off, req.dst.len() as u64, &mut terr);
            let code = req.curl_req.status as u16;
            if st_tier != SIFT_TIER_OK
                && (retryable_http_status(code)
                    || ((req.curl_req.status == 400 || req.curl_req.status == 403) && reload_credentials(b)))
            {
                terr = SiftTierErrC::default();
                st_tier = b.get(&req.key, req.off, &mut req.dst, &mut terr)?;
            }
        } else if !sift_host_interrupt_pending() {
            terr = SiftTierErrC::default();
            st_tier = b.get(&req.key, req.off, &mut req.dst, &mut terr)?;
        }
        Ok(Some(CTierAsyncDone { slot: req.slot, data: req.dst, status: st_tier, err: terr }))
    }
}
pub(crate) unsafe fn sift_r3_s3_async_cancel(b: &mut CS3Be, req: usize) {
    sift_pg_base::ffi_catch_or!((), unsafe {
        let Some(r) = b.inflight.remove(&req) else {
            return;
        };
        sift_curl_multi_cancel(&b.curl, r.xfer);
    });
}
impl Drop for CS3Be {
    fn drop(&mut self) {
        unsafe {
            self.secret.as_bytes_mut().fill(0);
            self.token.as_bytes_mut().fill(0);
        }
    }
}
pub(crate) unsafe fn sift_tier_s3_open(
    open: &CTierOpen,
    r2: bool,
    bucket_s: &str,
    prefix_s: &str,
    err: &mut SiftTierErrC,
) -> Option<Box<CS3Be>> {
    unsafe {
        let Ok(curl) =
            sift_curl_open((!open.curl_soname.is_null()).then(|| core::ffi::CStr::from_ptr(open.curl_soname)), err)
        else {
            return None;
        };
        let getenv_fn: Option<GetenvFn> = open.getenv_fn;
        let region_env = env_value(getenv_fn, "AWS_REGION").or_else(|| env_value(getenv_fn, "AWS_DEFAULT_REGION"));
        let ep_s = cstr_or_empty(open.endpoint);
        let (scheme, host, path_style) = if !ep_s.is_empty() {
            let Some((sc, ho)) = parse_endpoint(ep_s) else {
                {
                    let _ = write_tier_err(
                        err,
                        SIFT_TIER_E_URI,
                        "the endpoint must be http://host[:port] or https://host[:port], with no user, path or query",
                    );
                }
                return None;
            };
            (sc, ho, true)
        } else if r2 {
            {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_URI,
                    "an r2:// location needs the endpoint of the account (https://<account>.r2.cloudflarestorage.com)",
                );
            }
            return None;
        } else if let Some(ref reg) = region_env {
            let ps = bucket_s.contains('.');
            let ho = if ps { format!("s3.{reg}.amazonaws.com") } else { format!("{bucket_s}.s3.{reg}.amazonaws.com") };
            ("https".to_owned(), ho, ps)
        } else {
            {
                let _ = write_tier_err(
                    err,
                    SIFT_TIER_E_URI,
                    "an s3:// location needs AWS_REGION in the environment of the server, or an endpoint",
                );
            }
            return None;
        };
        let region = if r2 { "auto".to_owned() } else { region_env.unwrap_or_else(|| "us-east-1".to_owned()) };
        let Some((access, secret, token)) = load_credentials_into(getenv_fn, err) else {
            return None;
        };
        let boxed = Box::new(CS3Be {
            base: CTierBackend { is_local: false },
            curl,
            getenv_fn,
            path_style,
            scheme,
            host,
            bucket: bucket_s.to_owned(),
            prefix: prefix_s.to_owned(),
            region,
            access,
            secret,
            token,
            inflight: std::collections::HashMap::new(),
        });
        Some(boxed)
    }
}
