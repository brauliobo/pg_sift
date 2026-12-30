use crate::f2::storage::common::{host_palloc, host_palloc_slice, host_pfree};
use crate::f2::storage::tier::core::{
    SIFT_TIER_E_ARG, SIFT_TIER_OK, SiftTierErrC, map_tier_status, write_tier_err,
};
use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_f2_tier::crypto::{SHA256_LEN, Sha256, crc32c_extend};
pub use sift_f2_tier::wire::{
    RemoteIdxEntry as SiftRemoteIdxEntryC, RemotePartHeader as SiftRemotePartHeaderC,
    RemoteRange as SiftRemoteRangeC, RemoteRootMeta as SiftRemoteRootMetaC,
};
use sift_f2_tier::wire::{
    RemotePartHeader, SIFT_TIER_OBJ_V2, TierPartRef, TierRefTail, TierRefV2, object_key,
};
use sift_f2_tier::writer::{
    INVALID_PART, feed_ranges, hash_stream, initialize_buffers, plan_object, tail_size,
    valid_shape, write_base_tail, write_v2_tail,
};
use sift_pg_base::guard::{copy_opt, opt_slice, opt_slice_mut};
/// C-ABI mirror of `SiftTierPartRef` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftTierPartRefC {
    pub part_gen: u64,
    pub part_id: u32,
    pub flags: u32,
    pub byte_len: u64,
    pub header_len: u32,
    pub stream_crc32c: u32,
    pub obj_hash: [u64; 2],
    pub policy_id: u32,
    pub rel_number: u32,
    pub tiered_at: i64,
    pub expires_at: i64,
    pub tail: [u8; 24],
}
sift_pg_base::from_zeros!(SiftTierPartRefC);
impl SiftTierPartRefC {
    pub fn to_wire(self) -> TierPartRef {
        let tail = if (self.flags & SIFT_TIER_OBJ_V2) != 0 {
            let v2 = TierRefV2 {
                root_off: u64::from_le_bytes(self.tail[0..8].try_into().unwrap_or([0; 8])),
                root_len: u32::from_le_bytes(self.tail[8..12].try_into().unwrap_or([0; 4])),
                root_crc32c: u32::from_le_bytes(self.tail[12..16].try_into().unwrap_or([0; 4])),
                root_digest: u64::from_le_bytes(self.tail[16..24].try_into().unwrap_or([0; 8])),
            };
            TierRefTail::V2(v2)
        } else {
            TierRefTail::BaseEtag(self.tail)
        };
        TierPartRef {
            part_gen: self.part_gen,
            part_id: self.part_id,
            flags: self.flags,
            byte_len: self.byte_len,
            header_len: self.header_len,
            stream_crc32c: self.stream_crc32c,
            obj_hash: self.obj_hash,
            policy_id: self.policy_id,
            rel_number: self.rel_number,
            tiered_at: self.tiered_at,
            expires_at: self.expires_at,
            tail,
        }
    }
}
/// C-ABI mirror of `SiftTierSrc`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierSrcC {
    pub len: u64,
    pub read: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
}
/// C-ABI mirror of `SiftTierPartSrc`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierPartSrcC {
    pub part_gen: u64,
    pub part_id: u32,
    pub image: *const c_void,
    pub image_len: u32,
    pub stream_len: u64,
    pub read_stream: Option<unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void)>,
    pub arg: *mut c_void,
    pub ranges: *const SiftRemoteRangeC,
    pub nranges: u32,
}
/// C-ABI mirror of `SiftTierObj`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTierObjC {
    pub hdr: SiftRemotePartHeaderC,
    pub part: *const SiftTierPartSrcC,
    pub tail: *mut u8,
    pub tail_len: u64,
    pub src: SiftTierSrcC,
    pub is_v2: bool,
    pub tail_ready: bool,
    pub work_ranges: *mut SiftRemoteRangeC,
    pub stream_hashed: u64,
    pub range_cursor: u32,
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}
fn encode_hdr(h: &SiftRemotePartHeaderC) -> [u8; RemotePartHeader::WIRE_SIZE] {
    let mut buf = [0u8; RemotePartHeader::WIRE_SIZE];
    h.encode(&mut buf);
    buf
}
pub unsafe fn sift_tier_object_key_ver(
    out: *mut c_char,
    cap: usize,
    scope_id: u64,
    rel_number: u32,
    part_id: u32,
    part_gen: u64,
    v2: bool,
) -> i32 {
    if out.is_null() || cap == 0 {
        return -1;
    }
    let key = object_key(scope_id, rel_number, part_id, part_gen, v2);
    let bytes = key.as_bytes();
    if bytes.is_empty() || bytes.len() >= cap {
        return -1;
    }
    unsafe {
        sift_pg_base::guard::copy_opt(bytes.as_ptr().cast::<c_char>(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}
pub unsafe extern "C" fn sift_tier_ref_key(
    out: *mut c_char,
    cap: usize,
    scope_id: u64,
    ref_p: *const SiftTierPartRefC,
) -> i32 {
    unsafe {
        if ref_p.is_null() {
            return -1;
        }
        let r = &*ref_p;
        sift_tier_object_key_ver(
            out,
            cap,
            scope_id,
            r.rel_number,
            r.part_id,
            r.part_gen,
            (r.flags & SIFT_TIER_OBJ_V2) != 0,
        )
    }
}
fn stream_crc_feed(o: &mut SiftTierObjC, ranges: &mut [SiftRemoteRangeC], off: u64, buf: &[u8]) {
    o.range_cursor += feed_ranges(&mut ranges[o.range_cursor as usize..], off, buf) as u32;
    o.stream_hashed = off + buf.len() as u64;
}

fn finalize_tail(o: &mut SiftTierObjC, ranges: &[SiftRemoteRangeC], image: &[u8], tail: &mut [u8]) {
    if o.is_v2 {
        let root = write_v2_tail(&o.hdr, image, ranges, tail);
        o.root_crc32c = root.root_crc32c;
        o.root_digest = root.root_digest;
    } else {
        write_base_tail(ranges, tail, true);
    }
    o.tail_ready = true;
}

unsafe extern "C" fn obj_read(arg: *mut c_void, mut off: u64, n: u64, dst: *mut c_void) {
    unsafe {
        let o = &mut *arg.cast::<SiftTierObjC>();
        let part = &*o.part;
        let ranges = opt_slice_mut(o.work_ranges, part.nranges as usize);
        let image = opt_slice(part.image.cast::<u8>(), part.image_len as usize);
        let tail = opt_slice_mut(o.tail, o.tail_len as usize);
        let image_at = if o.is_v2 {
            0
        } else {
            RemotePartHeader::WIRE_SIZE as u64
        };
        let stream_at = if o.is_v2 {
            0
        } else {
            image_at + u64::from(o.hdr.header_len)
        };
        let tail_at = stream_at + part.stream_len;
        let mut out = opt_slice_mut(
            dst.cast::<MaybeUninit<u8>>(),
            n.min(o.hdr.total_len.saturating_sub(off)) as usize,
        );
        while !out.is_empty() {
            let end = if off < image_at {
                image_at
            } else if off < stream_at {
                stream_at
            } else if off < tail_at {
                tail_at
            } else {
                o.hdr.total_len
            };
            let take = out.len().min((end - off) as usize);
            let (chunk, rest) = out.split_at_mut(take);
            let ptr = chunk.as_mut_ptr().cast::<u8>();
            if off < image_at {
                let header = encode_hdr(&o.hdr);
                copy_opt(header[off as usize..].as_ptr(), ptr, take);
            } else if off < stream_at {
                copy_opt(image[(off - image_at) as usize..].as_ptr(), ptr, take);
            } else if off < tail_at {
                let pos = off - stream_at;
                if let Some(read_fn) = part.read_stream {
                    read_fn(part.arg, pos, take as u64, ptr.cast());
                    if !o.tail_ready && (o.is_v2 || !ranges.is_empty()) && pos == o.stream_hashed {
                        stream_crc_feed(o, ranges, pos, opt_slice(ptr, take));
                    }
                }
            } else {
                if !o.tail_ready && (o.is_v2 || !ranges.is_empty()) {
                    finalize_tail(o, ranges, image, tail);
                }
                copy_opt(tail[(off - tail_at) as usize..].as_ptr(), ptr, take);
            }
            out = rest;
            off += take as u64;
        }
    }
}
unsafe fn build_object(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    v2: bool,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe {
        if obj.is_null() || part.is_null() {
            return write_tier_err(err, SIFT_TIER_E_ARG, "null tier object or part");
        }
        let p = &*part;
        if !valid_shape(p.part_gen, p.image_len as usize, p.nranges as usize, v2)
            || p.read_stream.is_none()
            || p.image.is_null()
            || (p.nranges > 0 && p.ranges.is_null())
        {
            return write_tier_err(err, SIFT_TIER_E_ARG, INVALID_PART);
        }
        let image = opt_slice(p.image.cast::<u8>(), p.image_len as usize);
        let ranges = opt_slice(p.ranges, p.nranges as usize);
        let hdr = match plan_object(p.part_gen, p.part_id, image, p.stream_len, ranges, v2) {
            Ok(hdr) => hdr,
            Err(e) => return write_tier_err(err, map_tier_status(e.status), &e.msg),
        };
        let tail_len = tail_size(&hdr);
        let tail = host_palloc(tail_len as usize, true);
        let work_ranges = host_palloc_slice(ranges);
        if let Err(e) = initialize_buffers(
            &hdr,
            opt_slice_mut(work_ranges, ranges.len()),
            opt_slice_mut(tail, tail_len as usize),
        ) {
            host_pfree(work_ranges);
            host_pfree(tail);
            return write_tier_err(err, map_tier_status(e.status), &e.msg);
        }
        obj.write(SiftTierObjC {
            hdr,
            part,
            tail,
            tail_len,
            src: SiftTierSrcC {
                len: hdr.total_len,
                read: Some(obj_read),
                arg: obj.cast(),
            },
            is_v2: v2,
            tail_ready: false,
            work_ranges,
            stream_hashed: 0,
            range_cursor: 0,
            root_off: if v2 { hdr.footer_off } else { 0 },
            root_len: if v2 {
                (hdr.total_len - hdr.footer_off) as u32
            } else {
                0
            },
            root_crc32c: 0,
            root_digest: 0,
        });
        SIFT_TIER_OK
    }
}

pub unsafe fn sift_tier_obj_build(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe { build_object(obj, part, false, err) }
}

pub unsafe fn sift_tier_obj_build_v2(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    err: *mut SiftTierErrC,
) -> i32 {
    unsafe { build_object(obj, part, true, err) }
}
pub unsafe fn sift_tier_obj_free(obj: *mut SiftTierObjC) {
    if obj.is_null() {
        return;
    }
    unsafe {
        host_pfree((*obj).tail);
        host_pfree((*obj).work_ranges);
        (*obj).tail = ptr::null_mut();
        (*obj).work_ranges = ptr::null_mut();
    }
}
pub unsafe fn sift_tier_obj_digest(obj: *mut SiftTierObjC, crc: *mut u32, sha: *mut u8) {
    unsafe {
        if obj.is_null() || crc.is_null() || sha.is_null() {
            return;
        }
        let o = &mut *obj;
        let part = &*o.part;
        let ranges = opt_slice_mut(o.work_ranges, part.nranges as usize);
        let image = opt_slice(part.image.cast::<u8>(), part.image_len as usize);
        let tail = opt_slice_mut(o.tail, o.tail_len as usize);
        let mut hasher = Sha256::new();
        let mut c = 0u32;
        o.stream_hashed = 0;
        o.range_cursor = 0;
        o.tail_ready = false;
        if !o.is_v2 {
            let hbuf = encode_hdr(&o.hdr);
            hasher.update(&hbuf);
            c = crc32c_extend(c, &hbuf);
            hasher.update(image);
            c = crc32c_extend(c, image);
        }
        let read = |off, chunk: &mut [u8]| {
            #[cfg(feature = "host-pg")]
            sift_pg_base::pg::check_interrupts()?;
            let mut fill = || {
                if let Some(read_fn) = part.read_stream {
                    read_fn(part.arg, off, chunk.len() as u64, chunk.as_mut_ptr().cast());
                }
            };
            #[cfg(feature = "host-pg")]
            {
                sift_pg_base::pg::pg_try_call(&mut fill)
            }
            #[cfg(not(feature = "host-pg"))]
            {
                Ok::<_, core::convert::Infallible>(fill())
            }
        };
        let result = hash_stream(part.stream_len, ranges, &mut hasher, c, read);
        c = match result {
            Ok(crc) => crc,
            #[cfg(feature = "host-pg")]
            Err(e) => {
                sift_pg_base::pg::frame::pg_result(ptr::null_mut(), || Err(e));
                return;
            }
        };
        o.stream_hashed = part.stream_len;
        o.range_cursor = part.nranges;
        finalize_tail(o, ranges, image, tail);
        hasher.update(tail);
        c = crc32c_extend(c, tail);
        let digest = hasher.finalize();
        *crc = c;
        sift_pg_base::guard::copy_opt(digest.as_ptr(), sha, SHA256_LEN);
    }
}
sift_pg_base::from_zeros!(SiftTierObjC);
