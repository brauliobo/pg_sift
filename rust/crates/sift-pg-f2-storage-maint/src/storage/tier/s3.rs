use crate::f2::storage::abi::{SIFT_TIER_ETAG_LEN, SIFT_TIER_FETCH_BATCH, sift_r3_tier_single_put_max};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_IO, SIFT_TIER_E_NO_CRED, SIFT_TIER_E_NOT_FOUND, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_OK,
    SiftTierErrC, map_tier_status, write_tier_err,
};
use crate::f2::storage::tier::curl_policy::CSiftCurl;
use crate::f2::storage::tier::io::{CTierBackend, CTierObjInfo};
use crate::f2::storage::tier::policy::op_dispatch::CTierSrc;
use core::ffi::{CStr, c_char, c_int, c_long, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_tier::chunk_cache::RangeGet;
use sift_f2_tier::crypto::EMPTY_SHA256_HEX;
use sift_f2_tier::s3::{S3Config, S3RangeResponse, S3RequestBuilder, retryable_http_status};
use sift_f2_tier::sigv4::{SigHeader, SigV4Input, sigv4_sign, uri_encode};
use sift_f2_tier::wire::key_ok;
use sift_host::SiftError;
use std::ffi::CString;
use std::fs::File;
use std::io::{BufRead, BufReader};
/// C-ABI mirror of `SiftCurlReq` in `src/col/f2/tier/ffi.h` (200 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CCurlReq {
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
    pub etag: [c_char; SIFT_TIER_ETAG_LEN],
}
const _: () = assert!(size_of::<CCurlReq>() == 200);
impl Default for CCurlReq {
    fn default() -> Self {
        Self {
            method: ptr::null(),
            url: ptr::null(),
            headers: ptr::null(),
            nheaders: 0,
            _pad0: 0,
            upload: ptr::null(),
            cleanup: false,
            _pad1: [0; 7],
            dst: ptr::null_mut(),
            dst_cap: 0,
            grow: ptr::null_mut(),
            grow_len: 0,
            status: 0,
            received: 0,
            content_length: u64::MAX,
            has_content_range: false,
            bad_content_range: false,
            _pad2: [0; 6],
            cr_start: 0,
            cr_end: 0,
            cr_total: u64::MAX,
            etag: [0; SIFT_TIER_ETAG_LEN],
        }
    }
}
pub type GetenvFn = unsafe extern "C" fn(name: *const c_char) -> *const c_char;
#[repr(C)]
#[derive(Debug)]
pub struct CS3Be {
    pub base: CTierBackend,
    pub curl: *mut CSiftCurl,
    pub getenv_fn: Option<GetenvFn>,
    pub path_style: bool,
    pub scheme: String,
    pub host: String,
    pub bucket: String,
    pub prefix: String,
    pub region: String,
    pub access: String,
    pub secret: String,
    pub token: String,
    pub(crate) inflight: std::collections::HashMap<usize, Box<crate::f2::storage::tier::s3_open::S3AsyncReq>>,
}
#[derive(Debug)]
pub(crate) struct PreparedReq {
    _method: CString,
    _url: CString,
    _hdr_cstrs: Vec<CString>,
    hdr_ptrs: Vec<*const c_char>,
}
impl PreparedReq {
    pub(crate) fn apply_to(&self, r: &mut CCurlReq) {
        r.method = self._method.as_ptr();
        r.url = self._url.as_ptr();
        r.headers = self.hdr_ptrs.as_ptr();
        r.nheaders = self.hdr_ptrs.len() as i32;
    }
}
use crate::f2::storage::tier::remote_api::{curl_perform, curl_perform_batch};
pub(crate) fn env_value(getenv_fn: Option<GetenvFn>, name: &str) -> Option<String> {
    if let Some(f) = getenv_fn {
        let cname = CString::new(name).ok()?;
        let p = unsafe { f(cname.as_ptr()) };
        if p.is_null() {
            return None;
        }
        let s = unsafe { CStr::from_ptr(p) }.to_str().ok()?;
        return (!s.is_empty()).then(|| s.to_owned());
    }
    std::env::var(name).ok().filter(|v| !v.is_empty())
}
fn load_credential(
    getenv_fn: Option<GetenvFn>,
    name: &str,
    cap: usize,
    err: &mut SiftTierErrC,
) -> Result<Option<String>, ()> {
    if let Some(v) = env_value(getenv_fn, name) {
        if v.len() >= cap {
            {
                let _ = write_tier_err(err, SIFT_TIER_E_NO_CRED, &format!("{name} is longer than {} bytes", cap - 1));
            }
            return Err(());
        }
        return Ok(Some(v));
    }
    let fname = format!("{name}_FILE");
    let Some(path) = env_value(getenv_fn, &fname) else {
        return Ok(None);
    };
    let Ok(f) = File::open(&path) else {
        {
            let _ = write_tier_err(err, SIFT_TIER_E_NO_CRED, &format!("the file named by {fname} cannot be read"));
        }
        return Err(());
    };
    let mut reader = BufReader::new(f);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) | Err(_) => {
            {
                let _ = write_tier_err(err, SIFT_TIER_E_NO_CRED, &format!("the file named by {fname} cannot be read"));
            }
            return Err(());
        }
        Ok(_) => {}
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    if trimmed.len() >= cap {
        {
            let _ = write_tier_err(
                err,
                SIFT_TIER_E_NO_CRED,
                &format!("the first line of the file named by {fname} is longer than {} bytes", cap - 1),
            );
        }
        return Err(());
    }
    Ok((!trimmed.is_empty()).then(|| trimmed.to_owned()))
}
pub(crate) fn load_credentials_into(
    getenv_fn: Option<GetenvFn>,
    err: &mut SiftTierErrC,
) -> Option<(String, String, String)> {
    let Ok(Some(access)) = load_credential(getenv_fn, "AWS_ACCESS_KEY_ID", 128, err) else {
        if err.code == SIFT_TIER_OK {
            let _ = write_tier_err(
                err,
                SIFT_TIER_E_NO_CRED,
                "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or their _FILE variants) are not set in the environment of the server",
            );
        }
        return None;
    };
    let Ok(Some(secret)) = load_credential(getenv_fn, "AWS_SECRET_ACCESS_KEY", 128, err) else {
        if err.code == SIFT_TIER_OK {
            let _ = write_tier_err(
                err,
                SIFT_TIER_E_NO_CRED,
                "AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (or their _FILE variants) are not set in the environment of the server",
            );
        }
        return None;
    };
    let Ok(tok_opt) = load_credential(getenv_fn, "AWS_SESSION_TOKEN", 2048, err) else {
        return None;
    };
    Some((access, secret, tok_opt.unwrap_or_default()))
}
pub(crate) fn parse_endpoint(ep: &str) -> Option<(String, String)> {
    S3Config::parse_endpoint(ep).ok()
}
fn amz_now() -> String {
    S3RequestBuilder::current_amz_date()
}

pub(crate) fn s3_prepare(
    b: &CS3Be,
    method: &str,
    key: Option<&str>,
    query: &str,
    range_off: u64,
    range_len: u64,
    payload_hash: &str,
    err: &mut SiftTierErrC,
) -> Result<PreparedReq, c_int> {
    let mut raw = String::new();
    if b.path_style {
        raw.push('/');
        raw.push_str(&b.bucket);
    }
    if let Some(k) = key {
        if !b.prefix.is_empty() {
            raw.push('/');
            raw.push_str(&b.prefix);
        }
        raw.push('/');
        raw.push_str(k);
    }
    let raw_path = if raw.is_empty() { "/" } else { raw.as_str() };
    let uri = uri_encode(raw_path, true);
    if raw_path.len() >= 1100 || uri.len() >= 1400 {
        return Err(write_tier_err(err, SIFT_TIER_E_ARG, "the object name is too long"));
    }
    let date = amz_now();
    let range_s =
        if range_len > 0 { format!("bytes={range_off}-{}", range_off + range_len - 1) } else { String::new() };
    let mut hdrs: Vec<SigHeader<'_>> = vec![
        SigHeader { name: "host", value: &b.host },
        SigHeader { name: "x-amz-content-sha256", value: payload_hash },
        SigHeader { name: "x-amz-date", value: &date },
    ];
    if !b.token.is_empty() {
        hdrs.push(SigHeader { name: "x-amz-security-token", value: &b.token });
    }
    if range_len > 0 {
        hdrs.push(SigHeader { name: "range", value: &range_s });
    }
    let sig_in = SigV4Input {
        method,
        canon_uri: &uri,
        canon_query: query,
        headers: &hdrs,
        payload_hash,
        amz_date: &date,
        region: &b.region,
        service: "s3",
        access_key: &b.access,
        secret_key: &b.secret,
    };
    let sig = match sigv4_sign(&sig_in) {
        Ok(s) => s,
        Err(e) => {
            return Err(write_tier_err(err, map_tier_status(e.status), &e.msg));
        }
    };
    let mut hdr_cstrs = Vec::with_capacity(hdrs.len());
    hdr_cstrs
        .push(CString::new(format!("Authorization: {}", sig.authorization)).unwrap_or_else(|_| CString::default()));
    for h in &hdrs[1..] {
        hdr_cstrs.push(CString::new(format!("{}: {}", h.name, h.value)).unwrap_or_else(|_| CString::default()));
    }
    let hdr_ptrs: Vec<*const c_char> = hdr_cstrs.iter().map(|s| s.as_ptr()).collect();
    let url_s = if query.is_empty() {
        format!("{}://{}{}", b.scheme, b.host, uri)
    } else {
        format!("{}://{}{}?{}", b.scheme, b.host, uri, query)
    };
    Ok(PreparedReq {
        _method: CString::new(method).unwrap_or_else(|_| CString::default()),
        _url: CString::new(url_s).unwrap_or_else(|_| CString::default()),
        _hdr_cstrs: hdr_cstrs,
        hdr_ptrs,
    })
}
pub(crate) fn reload_credentials(b: &mut CS3Be) -> bool {
    let mut ignored = SiftTierErrC::default();
    let Some((a, s, t)) = load_credentials_into(b.getenv_fn, &mut ignored) else {
        return false;
    };
    if a != b.access || s != b.secret || t != b.token {
        b.access = a;
        b.secret = s;
        b.token = t;
        true
    } else {
        false
    }
}

fn s3_send(
    b: &CS3Be,
    method: &str,
    key: Option<&str>,
    query: &str,
    off: u64,
    len: u64,
    payload_hash: &str,
    r: &mut CCurlReq,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let prep = match s3_prepare(b, method, key, query, off, len, payload_hash, tier_err) {
        Ok(p) => p,
        Err(rc) => return Ok(rc),
    };
    prep.apply_to(r);
    let res = unsafe { curl_perform(b.curl, core::ptr::from_mut(r).cast(), tier_err) };
    r.headers = ptr::null();
    r.nheaders = 0;
    r.url = ptr::null();
    res
}

pub(crate) fn s3_request(
    b: &mut CS3Be,
    method: &str,
    key: Option<&str>,
    query: &str,
    off: u64,
    len: u64,
    payload_hash: &str,
    r: &mut CCurlReq,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let rc = s3_send(b, method, key, query, off, len, payload_hash, r, tier_err)?;
    if rc == SIFT_TIER_OK && (r.status == 400 || r.status == 403) && reload_credentials(b) {
        return s3_send(b, method, key, query, off, len, payload_hash, r, tier_err);
    }
    Ok(rc)
}
pub(crate) fn http_fail(r: &CCurlReq, err: &mut SiftTierErrC, what: &str, key: &str) -> c_int {
    let code = if r.status == 404 { SIFT_TIER_E_NOT_FOUND } else { SIFT_TIER_E_IO };
    write_tier_err(err, code, &format!("{what} of object {key}: the store answered HTTP {}", r.status))
}
pub(crate) fn validate_range_response(r: &CCurlReq, key: &str, off: u64, len: u64, err: &mut SiftTierErrC) -> c_int {
    match (S3RangeResponse {
        status: r.status,
        has_content_range: r.has_content_range,
        bad_content_range: r.bad_content_range,
        cr_start: r.cr_start,
        cr_end: r.cr_end,
        content_length: r.content_length,
        received: r.received,
        key,
        off,
        len,
    })
    .validate()
    {
        Ok(()) => SIFT_TIER_OK,
        Err(e) => write_tier_err(err, map_tier_status(e.status), &e.msg),
    }
}
impl CS3Be {
    pub(crate) fn get(
        &mut self,
        key: &str,
        off: u64,
        dst: &mut [u8],
        err: &mut SiftTierErrC,
    ) -> Result<c_int, SiftError> {
        if dst.is_empty() {
            return Ok(SIFT_TIER_OK);
        }
        if !key_ok(key) {
            return Ok(not_a_name(key, err));
        }
        let len = dst.len() as u64;
        let mut r = CCurlReq { dst: dst.as_mut_ptr().cast(), dst_cap: len, ..CCurlReq::default() };
        let rc = s3_request(self, "GET", Some(key), "", off, len, EMPTY_SHA256_HEX, &mut r, err)?;
        Ok(if rc == SIFT_TIER_OK { validate_range_response(&r, key, off, len, err) } else { rc })
    }
    fn plain(&mut self, method: &str, key: &str, err: &mut SiftTierErrC) -> Result<(c_int, CCurlReq), SiftError> {
        let mut r = CCurlReq::default();
        if !key_ok(key) {
            return Ok((not_a_name(key, err), r));
        }
        let rc = s3_request(self, method, Some(key), "", 0, 0, EMPTY_SHA256_HEX, &mut r, err)?;
        Ok((rc, r))
    }
    pub(crate) fn head(&mut self, key: &str, err: &mut SiftTierErrC) -> Result<(c_int, CTierObjInfo), SiftError> {
        let (mut rc, r) = self.plain("HEAD", key, err)?;
        if rc == SIFT_TIER_OK && (r.status / 100 != 2 || r.content_length == u64::MAX) {
            rc = http_fail(&r, err, "the HEAD", key);
        }
        let info = if rc == SIFT_TIER_OK {
            CTierObjInfo { len: r.content_length, etag: r.etag }
        } else {
            CTierObjInfo::default()
        };
        Ok((rc, info))
    }
    pub(crate) fn del(&mut self, key: &str, err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
        let (mut rc, r) = self.plain("DELETE", key, err)?;
        if rc == SIFT_TIER_OK && r.status / 100 != 2 && r.status != 404 {
            rc = http_fail(&r, err, "the DELETE", key);
        }
        Ok(rc)
    }
    /// # Safety
    /// `src.read` reads every range below `src.len` with `src.arg`.
    pub(crate) unsafe fn put(
        &mut self,
        key: &str,
        src: &CTierSrc,
        sha_hex: &str,
        err: &mut SiftTierErrC,
    ) -> Result<(c_int, CTierObjInfo), SiftError> {
        unsafe {
            let none = CTierObjInfo::default();
            if !key_ok(key) || sha_hex.len() != 64 {
                let msg = format!("{key} is not an object name or its digest is not SHA-256");
                return Ok((write_tier_err(err, SIFT_TIER_E_ARG, &msg), none));
            }
            if src.len > sift_r3_tier_single_put_max() {
                return Ok((write_tier_err(err, SIFT_TIER_E_TOO_LARGE, "the object is larger than one PUT"), none));
            }
            let mut r = CCurlReq { upload: ptr::from_ref(src).cast(), ..CCurlReq::default() };
            let mut rc = s3_request(self, "PUT", Some(key), "", 0, 0, sha_hex, &mut r, err)?;
            if rc == SIFT_TIER_OK && r.status / 100 != 2 {
                rc = http_fail(&r, err, "the PUT", key);
            }
            Ok((rc, if rc == SIFT_TIER_OK { CTierObjInfo { len: src.len, etag: r.etag } } else { none }))
        }
    }
    pub(crate) fn get_batch(&mut self, gets: &mut [RangeGet<'_>], err: &mut SiftTierErrC) -> Result<c_int, SiftError> {
        let n = gets.len();
        if n > SIFT_TIER_FETCH_BATCH {
            let msg = format!("{n} ranges in one batch, at most {SIFT_TIER_FETCH_BATCH}");
            return Ok(write_tier_err(err, SIFT_TIER_E_ARG, &msg));
        }
        if n == 0 {
            return Ok(SIFT_TIER_OK);
        }
        let mut reqs = [CCurlReq::default(); SIFT_TIER_FETCH_BATCH];
        let mut preps: Vec<PreparedReq> = Vec::with_capacity(n);
        for (r, g) in reqs.iter_mut().zip(gets.iter_mut()) {
            if !key_ok(g.key) {
                return Ok(not_a_name(g.key, err));
            }
            if g.dst.is_empty() {
                return Ok(write_tier_err(err, SIFT_TIER_E_ARG, &format!("an empty range of {}", g.key)));
            }
            (r.dst, r.dst_cap) = (g.dst.as_mut_ptr().cast(), g.dst.len() as u64);
            match s3_prepare(self, "GET", Some(g.key), "", g.off, r.dst_cap, EMPTY_SHA256_HEX, err) {
                Ok(p) => preps.push(p),
                Err(rc) => return Ok(rc),
            }
        }
        for (r, p) in reqs.iter_mut().zip(&preps) {
            p.apply_to(r);
        }
        // SAFETY: the first `n` requests point into `preps` and into the exclusively borrowed targets, which outlive the call.
        let rc = unsafe { curl_perform_batch(self.curl, reqs.as_mut_ptr().cast(), n as c_int, err) }?;
        drop(preps);
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        for (r, g) in reqs.iter().zip(gets) {
            let rc = validate_range_response(r, g.key, g.off, g.dst.len() as u64, err);
            if rc == SIFT_TIER_OK {
                continue;
            }
            if !(matches!(r.status, 0 | 400 | 403) || retryable_http_status(r.status as u16)) {
                return Ok(rc);
            }
            let rc = self.get(g.key, g.off, g.dst, err)?;
            if rc != SIFT_TIER_OK {
                return Ok(rc);
            }
        }
        Ok(SIFT_TIER_OK)
    }
}
fn not_a_name(key: &str, err: &mut SiftTierErrC) -> c_int {
    write_tier_err(err, SIFT_TIER_E_ARG, &format!("{key} is not an object name"))
}
