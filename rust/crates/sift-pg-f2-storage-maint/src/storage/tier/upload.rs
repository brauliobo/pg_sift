use crate::c::sift_host_check_interrupts;
use crate::f2::storage::abi::{SIFT_TIER_CHUNK, sift_r3_tier_single_put_max};
pub(crate) use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_MISMATCH, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2::storage::tier::io::CTierObjInfo;
pub(crate) use crate::f2::storage::tier::obj::{
    SiftRemotePartHeaderC, SiftTierPartRefC, sift_tier_obj_build, sift_tier_obj_build_v2, sift_tier_obj_free,
};
pub(crate) use crate::f2::storage::tier::obj_parse::{
    sift_tier_obj_parse_header, sift_tier_obj_parse_tail, sift_tier_obj_parse_v2_root,
};
use crate::f2::storage::tier::prefetch::{RemoteRange, RustTierPrefetch};
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_tier::crypto::{SHA256_LEN, Sha256, crc32c_extend, hex_encode};
pub use sift_f2_tier::wire::{RemoteIdxEntry, RemoteRootMeta};
use sift_f2_tier::wire::{SIFT_REMOTE_V2_ROOT_MAX, SIFT_TIER_OBJ_V2, SIFT_TIER_REMOTE_ONLY};
use sift_host::SiftError;
use sift_pg_base::guard::cstr_or_empty;
/// C-ABI mirror of `SiftTierIdxLeafCache` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTierIdxLeafCache {
    pub blk_off: u64,
    pub nranges: u32,
    pub _pad: u32,
    pub ranges: *mut RemoteRange,
    pub used: u64,
}
const _: () = assert!(size_of::<CTierIdxLeafCache>() == 32);
/// C-ABI mirror of `SiftTierRemote` (504 bytes).
#[repr(C)]
#[derive(Debug)]
pub struct CTierRemote {
    pub key: [c_char; 160],
    pub ref_data: SiftTierPartRefC,
    pub hdr: SiftRemotePartHeaderC,
    pub image: *mut u8,
    pub ranges: *mut RemoteRange,
    pub verified_gen: *mut u64,
    pub index_levels: u16,
    pub _pad0: u16,
    pub root_nentries: u32,
    pub root_entries: *mut RemoteIdxEntry,
    pub leaf_cache: [CTierIdxLeafCache; 4],
    pub leaf_clock: u64,
    pub pf: *mut RustTierPrefetch,
}
const _: () = assert!(size_of::<CTierRemote>() == 504);
impl CTierRemote {
    pub(crate) fn name(&self) -> &str {
        // SAFETY: the name is written once, when the part is opened, and ends with a zero byte.
        unsafe { cstr_or_empty(self.key.as_ptr()) }
    }
}
pub use sift_abi::ffi::CByteRange;
const _: () = assert!(size_of::<CByteRange>() == 16);
pub use crate::f2::storage::abi::CTierReadReq;
/// C-ABI mirror of `SiftTierObj` (168 bytes).
#[repr(C)]
#[derive(Debug, Default)]
pub struct CTierObj {
    pub hdr: SiftRemotePartHeaderC,
    pub part: *const sift_pg_col::host::types::CSiftPart,
    pub tail: *mut u8,
    pub tail_len: u64,
    pub src_len: u64,
    pub src_read: *const c_void,
    pub src_arg: *mut c_void,
    pub is_v2: bool,
    pub tail_ready: bool,
    pub _pad: [u8; 6],
    pub work_ranges: *mut RemoteRange,
    pub stream_hashed: u64,
    pub range_cursor: u32,
    pub _pad2: u32,
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}
const _: () = assert!(size_of::<CTierObj>() == 168);
use crate::f2::storage::tier::policy::op_dispatch::{CTierSrc, sift_r3_tier_obj_digest_try};
use crate::f2::storage::tier::store::{Store, Uploaded};
use sift_f2_tier::wire::key_ok;
impl CTierObj {
    /// The bytes of the object, read out of the part.
    fn source(&self) -> CTierSrc {
        // SAFETY: the three source fields are laid out as a source, and the builder of the object filled them.
        unsafe { (&raw const self.src_len).cast::<CTierSrc>().read() }
    }
}
#[inline]
pub(crate) fn stream_base(r: &CTierRemote) -> u64 {
    if (r.ref_data.flags & SIFT_TIER_OBJ_V2) != 0 {
        0
    } else {
        (size_of::<SiftRemotePartHeaderC>() as u64) + u64::from(r.hdr.header_len)
    }
}
#[inline]
fn ref_hash(sha: &[u8; SHA256_LEN]) -> [u64; 2] {
    let mut out = [0u64; 2];
    unsafe { sift_pg_base::guard::copy_opt(sha.as_ptr(), out.as_mut_ptr().cast::<u8>(), 16) };
    out
}
pub(crate) fn header_names_ref(
    hdr: &SiftRemotePartHeaderC,
    rref: &SiftTierPartRefC,
    key: &str,
    err: &mut SiftTierErrC,
) -> c_int {
    if hdr.total_len != rref.byte_len
        || hdr.header_len != rref.header_len
        || hdr.part_gen != rref.part_gen
        || hdr.part_id != rref.part_id
    {
        return write_tier_err(
            err,
            SIFT_TIER_E_MISMATCH,
            &format!("object {key} is not part {} of the directory", rref.part_gen),
        );
    }
    SIFT_TIER_OK
}
fn same_bytes(
    be: &mut Store<'_>,
    key: &str,
    src: &CTierSrc,
    off: u64,
    n: u64,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut want = vec![0u8; n as usize];
        let mut got = vec![0u8; n as usize];
        src.fill(off, &mut want)?;
        let mut rc = be.read(key, off, &mut got, tier_err)?;
        if rc == SIFT_TIER_OK && want != got {
            rc = write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!("the store returned other bytes than were put at offset {off}"),
            );
        }
        Ok(rc)
    }
}
fn digest_stored(
    be: &mut Store<'_>,
    key: &str,
    len: u64,
    crc_out: &mut u32,
    sha_out: &mut [u8; SHA256_LEN],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        let mut buf = vec![0u8; SIFT_TIER_CHUNK.min(len.max(1)) as usize];
        let mut hasher = Sha256::new();
        let (mut crc, mut rc) = (0u32, SIFT_TIER_OK);
        for off in (0..len).step_by(SIFT_TIER_CHUNK as usize) {
            let n = SIFT_TIER_CHUNK.min(len - off);
            sift_pg_base::host_result!(sift_host_check_interrupts())?;
            let chunk = &mut buf[..n as usize];
            rc = be.read(key, off, chunk, tier_err)?;
            if rc != SIFT_TIER_OK {
                break;
            }
            hasher.update(chunk);
            crc = crc32c_extend(crc, chunk);
        }
        *sha_out = hasher.finalize();
        *crc_out = crc;
        Ok(rc)
    }
}
fn check_stored(
    be: &mut Store<'_>,
    key: &str,
    obj: &CTierObj,
    put_info: &CTierObjInfo,
    crc: u32,
    sha: &[u8; SHA256_LEN],
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        let (rc, info) = be.head(key, tier_err)?;
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        let put_etag = cstr_or_empty(put_info.etag.as_ptr());
        let got_etag = cstr_or_empty(info.etag.as_ptr());
        let etag_diff = !put_etag.is_empty() && !got_etag.is_empty() && put_etag != got_etag;
        if info.len != obj.src_len || etag_diff {
            return Ok(write_tier_err(
                tier_err,
                SIFT_TIER_E_MISMATCH,
                &format!(
                    "the store holds {} bytes (ETag differs: {}), {} were put",
                    info.len,
                    if put_etag != got_etag { "yes" } else { "no" },
                    obj.src_len
                ),
            ));
        }
        let src = obj.source();
        if obj.is_v2 {
            let rc2 = same_bytes(be, key, &src, obj.root_off, u64::from(obj.root_len), tier_err)?;
            if rc2 != SIFT_TIER_OK {
                return Ok(rc2);
            }
        } else {
            let rc2 = same_bytes(be, key, &src, 0, size_of::<SiftRemotePartHeaderC>() as u64, tier_err)?;
            if rc2 != SIFT_TIER_OK {
                return Ok(rc2);
            }
            let rc3 = same_bytes(be, key, &src, obj.hdr.footer_off, obj.tail_len, tier_err)?;
            if rc3 != SIFT_TIER_OK {
                return Ok(rc3);
            }
            let mut ranges: *mut RemoteRange = ptr::null_mut();
            let rc4 = sift_tier_obj_parse_tail(&obj.hdr, obj.tail.cast(), (&raw mut ranges).cast(), tier_err);
            sift_pg_base::guard::free_opt(ranges);
            if rc4 != SIFT_TIER_OK {
                return Ok(rc4);
            }
        }
        if be.is_local() {
            let mut got_crc = 0u32;
            let mut got_sha = [0u8; SHA256_LEN];
            let rcd = digest_stored(be, key, obj.src_len, &mut got_crc, &mut got_sha, tier_err)?;
            if rcd != SIFT_TIER_OK {
                return Ok(rcd);
            }
            if got_crc != crc || &got_sha != sha {
                return Ok(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_MISMATCH,
                    "the object read back does not have the digest of the object put",
                ));
            }
        }
        Ok(SIFT_TIER_OK)
    }
}
fn verify_object(
    be: &mut Store<'_>,
    key: &str,
    rref: &SiftTierPartRefC,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    let (rc, info) = be.head(key, tier_err)?;
    if rc != SIFT_TIER_OK {
        return Ok(rc);
    }
    if info.len != rref.byte_len {
        return Ok(write_tier_err(
            tier_err,
            SIFT_TIER_E_MISMATCH,
            &format!("object {key} holds {} bytes, the directory says {}", info.len, rref.byte_len),
        ));
    }
    let mut crc = 0u32;
    let mut sha = [0u8; SHA256_LEN];
    let rcd = digest_stored(be, key, info.len, &mut crc, &mut sha, tier_err)?;
    if rcd != SIFT_TIER_OK {
        return Ok(rcd);
    }
    let h = ref_hash(&sha);
    if crc != rref.stream_crc32c || h != rref.obj_hash {
        return Ok(write_tier_err(
            tier_err,
            SIFT_TIER_E_MISMATCH,
            &format!("object {key} is not the object the directory names (checksum or SHA-256 differs)"),
        ));
    }
    Ok(SIFT_TIER_OK)
}

pub unsafe fn sift_rs_tier_upload_opts(
    be: &mut Store<'_>,
    key: &str,
    part: *const sift_pg_col::host::types::CSiftPart,
    policy_id: u32,
    now: i64,
    v2: bool,
    rref: *mut SiftTierPartRefC,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        if !key_ok(key) {
            return Ok(write_tier_err(tier_err, SIFT_TIER_E_ARG, &format!("{key} is not an object name")));
        }
        let mut obj = CTierObj::default();
        let build_rc = if v2 {
            sift_tier_obj_build_v2((&raw mut obj).cast(), part.cast(), tier_err)
        } else {
            sift_tier_obj_build((&raw mut obj).cast(), part.cast(), tier_err)
        };
        if build_rc != SIFT_TIER_OK {
            return Ok(build_rc);
        }
        struct ObjGuard(*mut CTierObj);
        impl Drop for ObjGuard {
            fn drop(&mut self) {
                unsafe { sift_tier_obj_free(self.0.cast()) };
            }
        }
        let _guard = ObjGuard(&raw mut obj);
        let mut up = Uploaded::default();
        if obj.src_len > sift_r3_tier_single_put_max() && !be.is_local() {
            up = be.put_parts(key, &obj.source(), tier_err)?;
        } else {
            sift_r3_tier_obj_digest_try(&mut obj, &mut up.crc, up.sha.as_mut_ptr())?;
            (up.rc, up.info) = be.put(key, &obj.source(), &hex_encode(&up.sha), tier_err)?;
        }
        let Uploaded { mut rc, info, crc, sha } = up;
        if rc == SIFT_TIER_OK {
            rc = check_stored(be, key, &obj, &info, crc, &sha, tier_err)?;
        }
        if rc == SIFT_TIER_OK {
            let (part_gen, part_id, image_len) = {
                let p = part.cast::<u8>();
                (
                    p.cast::<u64>().read(),
                    p.add(8).cast::<u32>().read_unaligned(),
                    p.add(24).cast::<u32>().read_unaligned(),
                )
            };
            let mut tail = [0u8; 24];
            if v2 {
                tail[0..8].copy_from_slice(&obj.root_off.to_le_bytes());
                tail[8..12].copy_from_slice(&obj.root_len.to_le_bytes());
                tail[12..16].copy_from_slice(&obj.root_crc32c.to_le_bytes());
                tail[16..24].copy_from_slice(&obj.root_digest.to_le_bytes());
            } else {
                let es = cstr_or_empty(info.etag.as_ptr()).as_bytes();
                let n = es.len().min(24);
                tail[..n].copy_from_slice(&es[..n]);
            }
            rref.write(SiftTierPartRefC {
                part_gen,
                part_id,
                flags: SIFT_TIER_REMOTE_ONLY | if v2 { SIFT_TIER_OBJ_V2 } else { 0 },
                byte_len: obj.src_len,
                header_len: image_len,
                stream_crc32c: crc,
                obj_hash: ref_hash(&sha),
                policy_id,
                rel_number: 0,
                tiered_at: now,
                expires_at: 0,
                tail,
            });
        }
        Ok(rc)
    }
}
pub unsafe fn sift_rs_tier_check_object(
    be: &mut Store<'_>,
    ks: &str,
    r: &SiftTierPartRefC,
    tier_err: &mut SiftTierErrC,
) -> Result<c_int, SiftError> {
    unsafe {
        let (mut rc, info) = be.head(ks, tier_err)?;
        if rc != SIFT_TIER_OK {
            return Ok(rc);
        }
        let mut hdr = SiftRemotePartHeaderC::default();
        if (r.flags & SIFT_TIER_OBJ_V2) != 0 {
            let root_off = u64::from_le_bytes(r.tail[0..8].try_into().unwrap_or([0; 8]));
            let root_len = u32::from_le_bytes(r.tail[8..12].try_into().unwrap_or([0; 4]));
            if info.len != r.byte_len
                || root_len > SIFT_REMOTE_V2_ROOT_MAX
                || root_off.saturating_add(u64::from(root_len)) != r.byte_len
            {
                return Ok(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_MISMATCH,
                    &format!("v2 object {ks} has invalid size or root locator"),
                ));
            }
            let mut root = vec![0u8; root_len as usize];
            rc = be.read(ks, root_off, &mut root, tier_err)?;
            let (mut image, mut rmeta) = (ptr::null_mut(), RemoteRootMeta::default());
            let mut iranges: *mut RemoteRange = ptr::null_mut();
            let mut rentries: *mut RemoteIdxEntry = ptr::null_mut();
            if rc == SIFT_TIER_OK {
                rc = sift_tier_obj_parse_v2_root(
                    root.as_ptr().cast(),
                    root_len,
                    r as *const SiftTierPartRefC,
                    &mut hdr,
                    &mut image,
                    (&raw mut rmeta).cast(),
                    (&raw mut iranges).cast(),
                    (&raw mut rentries).cast(),
                    tier_err,
                );
            }
            if rc == SIFT_TIER_OK {
                rc = header_names_ref(&hdr, r, ks, tier_err);
            }
            for p in [image.cast::<u8>(), iranges.cast::<u8>(), rentries.cast::<u8>()] {
                sift_pg_base::guard::free_opt(p);
            }
            if rc == SIFT_TIER_OK {
                rc = verify_object(be, ks, r, tier_err)?;
            }
        } else {
            let hdr_sz = size_of::<SiftRemotePartHeaderC>() as u64;
            if info.len < hdr_sz {
                return Ok(write_tier_err(
                    tier_err,
                    SIFT_TIER_E_MISMATCH,
                    &format!("object {ks} holds {} bytes, fewer than its header", info.len),
                ));
            }
            let mut first = [0u8; size_of::<SiftRemotePartHeaderC>()];
            rc = be.read(ks, 0, &mut first, tier_err)?;
            if rc == SIFT_TIER_OK {
                rc = sift_tier_obj_parse_header(first.as_ptr().cast(), &mut hdr, tier_err);
            }
            if rc == SIFT_TIER_OK {
                rc = header_names_ref(&hdr, r, ks, tier_err);
            }
            if rc == SIFT_TIER_OK {
                rc = verify_object(be, ks, r, tier_err)?;
            }
        }
        Ok(rc)
    }
}
