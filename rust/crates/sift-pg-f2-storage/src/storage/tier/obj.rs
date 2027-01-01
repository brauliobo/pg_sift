use core::ffi::{c_char, c_void};
use core::mem::MaybeUninit;
use core::ptr;
use sift_f2_tier::TierError;
use sift_f2_tier::chunk_cache::ObjectId;
use sift_f2_tier::crypto::{SHA256_LEN, Sha256, crc32c_extend};
pub use sift_f2_tier::wire::{
    RemoteIdxEntry as SiftRemoteIdxEntryC, RemotePartHeader as SiftRemotePartHeaderC, RemoteRange as SiftRemoteRangeC,
    RemoteRootMeta as SiftRemoteRootMetaC,
};
use sift_f2_tier::wire::{RemotePartHeader, SIFT_TIER_OBJ_V2, TierPartRef, TierRefTail, TierRefV2, object_key};
use sift_f2_tier::writer::{
    INVALID_PART, feed_ranges, hash_stream, initialize_buffers, plan_object, tail_size, valid_shape, write_base_tail,
    write_v2_tail,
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
    pub fn object(&self) -> ObjectId {
        ObjectId { hash: self.obj_hash, byte_len: self.byte_len }
    }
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
#[derive(Debug)]
pub struct TierObject<'a> {
    pub hdr: SiftRemotePartHeaderC,
    part: &'a SiftTierPartSrcC,
    pub tail: Vec<u8>,
    pub is_v2: bool,
    tail_ready: bool,
    work_ranges: Vec<SiftRemoteRangeC>,
    stream_hashed: u64,
    range_cursor: u32,
    pub root_off: u64,
    pub root_len: u32,
    pub root_crc32c: u32,
    pub root_digest: u64,
}
impl TierObject<'_> {
    pub fn source(&mut self) -> SiftTierSrcC {
        SiftTierSrcC { len: self.hdr.total_len, read: Some(obj_read), arg: ptr::from_mut(self).cast() }
    }
}
fn encode_hdr(h: &SiftRemotePartHeaderC) -> [u8; RemotePartHeader::WIRE_SIZE] {
    let mut buf = [0u8; RemotePartHeader::WIRE_SIZE];
    h.encode(&mut buf);
    buf
}
/// Writes the name of the object of a part with a zero byte after it. Returns its length, or -1 when it does not fit.
///
/// # Safety
/// `out` is null or has room for `cap` bytes, and `ref_p` is null or valid.
pub unsafe extern "C" fn sift_tier_ref_key(
    out: *mut c_char,
    cap: usize,
    scope_id: u64,
    ref_p: *const SiftTierPartRefC,
) -> i32 {
    // SAFETY: the caller upholds the contract.
    let Some(part) = (unsafe { ref_p.as_ref() }) else { return -1 };
    let is_v2 = part.flags & SIFT_TIER_OBJ_V2 != 0;
    let key = object_key(scope_id, part.rel_number, part.part_id, part.part_gen, is_v2);
    if out.is_null() || key.len() >= cap {
        return -1;
    }
    // SAFETY: `out` has room for the name and the zero byte.
    unsafe {
        out.cast::<u8>().copy_from_nonoverlapping(key.as_ptr(), key.len());
        *out.add(key.len()) = 0;
    }
    key.len() as i32
}
fn stream_crc_feed(o: &mut TierObject<'_>, off: u64, buf: &[u8]) {
    o.range_cursor += feed_ranges(&mut o.work_ranges[o.range_cursor as usize..], off, buf) as u32;
    o.stream_hashed = off + buf.len() as u64;
}

fn finalize_tail(o: &mut TierObject<'_>, image: &[u8]) {
    if o.is_v2 {
        let root = write_v2_tail(&o.hdr, image, &o.work_ranges, &mut o.tail);
        o.root_crc32c = root.root_crc32c;
        o.root_digest = root.root_digest;
    } else {
        write_base_tail(&o.work_ranges, &mut o.tail, true);
    }
    o.tail_ready = true;
}

unsafe extern "C" fn obj_read(arg: *mut c_void, mut off: u64, n: u64, dst: *mut c_void) {
    unsafe {
        let o = &mut *arg.cast::<TierObject<'_>>();
        let part = o.part;

        let image = opt_slice(part.image.cast::<u8>(), part.image_len as usize);

        let image_at = if o.is_v2 { 0 } else { RemotePartHeader::WIRE_SIZE as u64 };
        let stream_at = if o.is_v2 { 0 } else { image_at + u64::from(o.hdr.header_len) };
        let tail_at = stream_at + part.stream_len;
        let mut out = opt_slice_mut(dst.cast::<MaybeUninit<u8>>(), n.min(o.hdr.total_len.saturating_sub(off)) as usize);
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
                    if !o.tail_ready && (o.is_v2 || !o.work_ranges.is_empty()) && pos == o.stream_hashed {
                        stream_crc_feed(o, pos, opt_slice(ptr, take));
                    }
                }
            } else {
                if !o.tail_ready && (o.is_v2 || !o.work_ranges.is_empty()) {
                    finalize_tail(o, image);
                }
                copy_opt(o.tail[(off - tail_at) as usize..].as_ptr(), ptr, take);
            }
            out = rest;
            off += take as u64;
        }
    }
}
pub unsafe fn build_object(p: &SiftTierPartSrcC, v2: bool) -> Result<TierObject<'_>, TierError> {
    unsafe {
        if !valid_shape(p.part_gen, p.image_len as usize, p.nranges as usize, v2)
            || p.read_stream.is_none()
            || p.image.is_null()
            || (p.nranges > 0 && p.ranges.is_null())
        {
            return Err(TierError::arg(INVALID_PART));
        }
        let image = opt_slice(p.image.cast::<u8>(), p.image_len as usize);
        let ranges = opt_slice(p.ranges, p.nranges as usize);
        let hdr = plan_object(p.part_gen, p.part_id, image, p.stream_len, ranges, v2)?;
        let mut tail = vec![0; tail_size(&hdr) as usize];
        let mut work_ranges = ranges.to_vec();
        initialize_buffers(&hdr, &mut work_ranges, &mut tail)?;
        Ok(TierObject {
            hdr,
            part: p,
            tail,
            is_v2: v2,
            tail_ready: false,
            work_ranges,
            stream_hashed: 0,
            range_cursor: 0,
            root_off: if v2 { hdr.footer_off } else { 0 },
            root_len: if v2 { (hdr.total_len - hdr.footer_off) as u32 } else { 0 },
            root_crc32c: 0,
            root_digest: 0,
        })
    }
}
pub unsafe fn digest(o: &mut TierObject<'_>) -> Result<(u32, [u8; SHA256_LEN]), sift_host::SiftError> {
    unsafe {
        let part = o.part;

        let image = opt_slice(part.image.cast::<u8>(), part.image_len as usize);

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
        let result = hash_stream(part.stream_len, &mut o.work_ranges, &mut hasher, c, read);
        c = match result {
            Ok(crc) => crc,
            #[cfg(feature = "host-pg")]
            Err(e) => return Err(e),
        };
        o.stream_hashed = part.stream_len;
        o.range_cursor = part.nranges;
        finalize_tail(o, image);
        hasher.update(&o.tail);
        c = crc32c_extend(c, &o.tail);
        Ok((c, hasher.finalize()))
    }
}
