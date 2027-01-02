use crate::c::sift_host_free;
use crate::c::sift_host_limit_get;
use crate::f2::storage::tier::core::{SIFT_TIER_OK, SiftTierErrC};
use crate::f2::storage::tier::io::CTierObjInfo;
use crate::f2::storage::tier::s3::{CCurlReq, CS3Be, http_fail, s3_request};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_f2_tier::crypto::{EMPTY_SHA256_HEX, Sha256, crc32c_extend, sha256_hex};
use sift_f2_tier::s3::{parse_complete_etag_xml, parse_upload_id_xml};
use sift_f2_tier::sigv4::uri_encode;
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
const S3_MAX_PARTS: u64 = 10_000;
use crate::f2::storage::abi::S3_PART_MIN;
#[repr(C)]
struct BufTierSrc {
    len: u64,
    read: unsafe extern "C" fn(arg: *mut c_void, off: u64, n: u64, dst: *mut u8),
    arg: *mut c_void,
}
unsafe extern "C" fn read_buffer(arg: *mut c_void, off: u64, n: u64, dst: *mut u8) {
    let (off, n) = (off as usize, n as usize);
    let src_p: *const u8 = arg.cast();
    unsafe {
        if let Some(src) = crate::guard::opt_slice(src_p, off.saturating_add(n)).get(off..off + n) {
            crate::guard::opt_slice_mut(dst, n).copy_from_slice(src);
        }
    }
}
use crate::f2::storage::tier::policy::op_dispatch::CTierSrc;
use crate::f2::storage::tier::store::Uploaded;
fn multipart_abort(b: &mut CS3Be, key: &str, query: &str) -> Result<(), SiftError> {
    let mut r = CCurlReq { cleanup: true, ..CCurlReq::default() };
    let mut ignored = SiftTierErrC::default();
    s3_request(b, "DELETE", Some(key), query, 0, 0, EMPTY_SHA256_HEX, &mut r, &mut ignored).map(|_| ())
}
fn multipart_complete(
    b: &mut CS3Be,
    key: &str,
    query: &str,
    parts_xml: &mut String,
    info: &mut CTierObjInfo,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    parts_xml.push_str("</CompleteMultipartUpload>");
    let xml_b = parts_xml.as_bytes();
    let src = BufTierSrc { len: xml_b.len() as u64, read: read_buffer, arg: xml_b.as_ptr() as *mut _ };
    let hex = sha256_hex(xml_b);
    let mut body_ptr = ptr::null_mut();
    let mut r = CCurlReq { upload: (&raw const src).cast(), grow: &mut body_ptr, ..CCurlReq::default() };
    let mut rc = s3_request(b, "POST", Some(key), query, 0, 0, &hex, &mut r, tier_err)?;
    unsafe {
        let body_s = cstr_or_empty(body_ptr);
        if rc == SIFT_TIER_OK {
            if r.status / 100 != 2 {
                rc = http_fail(&r, tier_err, "completion of the multipart upload", key);
            } else if let Some(etag) = parse_complete_etag_xml(body_s) {
                info.etag = [0; 64];
                let eb = etag.as_bytes();
                let n = eb.len().min(63);
                for (d, &ch) in info.etag[..n].iter_mut().zip(&eb[..n]) {
                    *d = ch as c_char;
                }
            } else {
                rc = http_fail(&r, tier_err, "completion of the multipart upload", key);
            }
        }
        if !body_ptr.is_null() {
            sift_host_free(body_ptr);
        }
    }
    Ok(rc)
}

fn sift_r3_s3_part_min() -> u64 {
    unsafe { sift_host_limit_get(c"s3_part_min".as_ptr(), S3_PART_MIN as i64) as u64 }
}
impl CS3Be {
    /// # Safety
    /// `src.read` reads every range below `src.len` with `src.arg`.
    pub(crate) fn put_parts(
        &mut self,
        key: &str,
        src: &CTierSrc,
        tier_err: &mut SiftTierErrC,
    ) -> Result<Uploaded, SiftError> {
        unsafe {
            let mut up = Uploaded::default();
            let empty = BufTierSrc { len: 0, read: read_buffer, arg: ptr::null_mut() };
            let mut body_ptr: *mut c_char = ptr::null_mut();
            let mut init = CCurlReq { upload: (&raw const empty).cast(), grow: &mut body_ptr, ..CCurlReq::default() };
            let mut rc = s3_request(self, "POST", Some(key), "uploads=", 0, 0, EMPTY_SHA256_HEX, &mut init, tier_err)?;
            let upload_id = if rc == SIFT_TIER_OK {
                let body_s = cstr_or_empty(body_ptr);
                if init.status / 100 != 2 {
                    rc = http_fail(&init, tier_err, "initialization of the multipart upload", key);
                    None
                } else if let Some(id) = parse_upload_id_xml(body_s) {
                    Some(id)
                } else {
                    rc = http_fail(&init, tier_err, "initialization of the multipart upload", key);
                    None
                }
            } else {
                None
            };
            sift_pg_base::guard::free_opt(body_ptr);
            let Some(uid) = upload_id else {
                return Ok(Uploaded { rc, ..up });
            };
            let query = format!("uploadId={}", uri_encode(&uid, false));
            let (total_len, part_min) = (src.len, sift_r3_s3_part_min().max(1));
            let part_size = part_min.max(total_len.saturating_add(S3_MAX_PARTS - 1) / S3_MAX_PARTS);
            let mut buf = vec![0u8; part_size.min(total_len.max(1)) as usize];
            let mut parts_xml = String::from("<CompleteMultipartUpload>");
            let mut hasher = Sha256::new();
            let mut crc = 0u32;
            let res = (|| -> Result<c_int, SiftError> {
                let mut cur_rc = SIFT_TIER_OK;
                for (idx, off) in (0..total_len).step_by(part_size as usize).enumerate() {
                    let part_no = idx as u32 + 1;
                    let piece_len = part_size.min(total_len - off);
                    src.fill(off, &mut buf[..piece_len as usize])?;
                    let slice_b = &buf[..(piece_len as usize)];
                    crc = crc32c_extend(crc, slice_b);
                    hasher.update(slice_b);
                    let hex = sha256_hex(slice_b);
                    let piece = BufTierSrc { len: piece_len, read: read_buffer, arg: buf.as_mut_ptr().cast() };
                    let mut put = CCurlReq { upload: (&raw const piece).cast(), ..CCurlReq::default() };
                    let pq = format!("partNumber={part_no}&{query}");
                    cur_rc = s3_request(self, "PUT", Some(key), &pq, 0, 0, &hex, &mut put, tier_err)?;
                    let etag_s = cstr_or_empty(put.etag.as_ptr());
                    if cur_rc == SIFT_TIER_OK
                        && (put.status / 100 != 2
                            || etag_s.is_empty()
                            || !etag_s.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-'))
                    {
                        cur_rc = http_fail(&put, tier_err, "the multipart PUT", key);
                    }
                    if cur_rc != SIFT_TIER_OK {
                        break;
                    }
                    parts_xml
                        .push_str(&format!("<Part><PartNumber>{part_no}</PartNumber><ETag>\"{etag_s}\"</ETag></Part>"));
                }
                (up.crc, up.sha) = (crc, hasher.finalize());
                if cur_rc == SIFT_TIER_OK {
                    cur_rc = multipart_complete(self, key, &query, &mut parts_xml, &mut up.info, tier_err)?;
                }
                Ok(cur_rc)
            })();
            match res {
                Ok(final_rc) => {
                    if final_rc == SIFT_TIER_OK {
                        up.info.len = total_len;
                    } else {
                        multipart_abort(self, key, &query)?;
                    }
                    Ok(Uploaded { rc: final_rc, ..up })
                }
                Err(e) => {
                    let ab = multipart_abort(self, key, &query);
                    Err::<(), _>(e).and(ab).map(|()| Uploaded { rc: SIFT_TIER_OK, ..up })
                }
            }
        }
    }
}
