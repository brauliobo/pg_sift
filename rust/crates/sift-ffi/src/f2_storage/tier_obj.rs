//! C-ABI FFI exports for `.siftpart` ver 1/2 object builder & streaming digest
//! (`src/col/f2/tier/obj.c`), part 1 of 2 (with `tier_obj_parse.rs`).

use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;
use sift_abi::pg::BLCKSZ;

use sift_f2_tier::crypto::{SHA256_LEN, Sha256, crc32c_extend};
use sift_f2_tier::obj::v2_index_plan;
use sift_f2_tier::wire::{
    RemoteFooter, RemoteIdxBlockHdr, RemoteIdxEntry, RemotePartHeader, RemoteRange, RemoteRootMeta,
    RemoteTrailerV2, SIFT_REMOTE_FOOTER_MAGIC, SIFT_REMOTE_IDX_BLK_MAGIC, SIFT_REMOTE_MAX_BYTES,
    SIFT_REMOTE_PART_MAGIC, SIFT_REMOTE_PART_VERSION, SIFT_REMOTE_PART_VERSION_V2,
    SIFT_REMOTE_TRAILER_V2_MAGIC, SIFT_REMOTE_V2_INT_FANOUT, SIFT_REMOTE_V2_LEAF_RANGES,
    SIFT_REMOTE_V2_MAX_LEVELS, SIFT_REMOTE_V2_ROOT_MAGIC, SIFT_REMOTE_V2_ROOT_MAX,
    SIFT_TIER_MAX_RUN_BYTES, SIFT_TIER_OBJ_V2, TierPartRef, TierRefTail, TierRefV2, object_key,
};

use crate::c_host::sift_host_check_interrupts;
use crate::f2_storage::tier::{
    SIFT_TIER_E_ARG, SIFT_TIER_E_TOO_LARGE, SIFT_TIER_OK, SiftTierErrC, write_tier_err,
};
use crate::f2_storage::{host_palloc, host_pfree};

const DIGEST_CHUNK: u64 = 1 << 20;
const MAX_RANGES_BASE: u32 = 1 << 24;

/// C-ABI mirror of `SiftTierPartRef` (96 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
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

impl SiftTierPartRefC {
    pub(crate) fn to_wire(self) -> TierPartRef {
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

/// C-ABI mirror of `SiftRemotePartHeader` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRemotePartHeaderC {
    pub magic: u32,
    pub version: u16,
    pub hdr_size: u16,
    pub flags: u32,
    pub header_len: u32,
    pub part_gen: u64,
    pub part_id: u32,
    pub nranges: u32,
    pub stream_len: u64,
    pub footer_off: u64,
    pub total_len: u64,
    pub image_crc32c: u32,
    pub hdr_crc32c: u32,
}

impl From<RemotePartHeader> for SiftRemotePartHeaderC {
    fn from(h: RemotePartHeader) -> Self {
        Self {
            magic: h.magic,
            version: h.version,
            hdr_size: h.hdr_size,
            flags: h.flags,
            header_len: h.header_len,
            part_gen: h.part_gen,
            part_id: h.part_id,
            nranges: h.nranges,
            stream_len: h.stream_len,
            footer_off: h.footer_off,
            total_len: h.total_len,
            image_crc32c: h.image_crc32c,
            hdr_crc32c: h.hdr_crc32c,
        }
    }
}

impl From<&SiftRemotePartHeaderC> for RemotePartHeader {
    fn from(h: &SiftRemotePartHeaderC) -> Self {
        Self {
            magic: h.magic,
            version: h.version,
            hdr_size: h.hdr_size,
            flags: h.flags,
            header_len: h.header_len,
            part_gen: h.part_gen,
            part_id: h.part_id,
            nranges: h.nranges,
            stream_len: h.stream_len,
            footer_off: h.footer_off,
            total_len: h.total_len,
            image_crc32c: h.image_crc32c,
            hdr_crc32c: h.hdr_crc32c,
        }
    }
}

/// C-ABI mirror of `SiftRemoteRange` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRemoteRangeC {
    pub col: u32,
    pub granule: u32,
    pub off: u64,
    pub len: u32,
    pub crc32c: u32,
}

impl From<RemoteRange> for SiftRemoteRangeC {
    fn from(r: RemoteRange) -> Self {
        Self {
            col: r.col,
            granule: r.granule,
            off: r.off,
            len: r.len,
            crc32c: r.crc32c,
        }
    }
}

/// C-ABI mirror of `SiftRemoteIdxEntry` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRemoteIdxEntryC {
    pub first_off: u64,
    pub last_end: u64,
    pub blk_off: u64,
    pub blk_len: u32,
    pub blk_crc32c: u32,
}

impl From<RemoteIdxEntry> for SiftRemoteIdxEntryC {
    fn from(e: RemoteIdxEntry) -> Self {
        Self {
            first_off: e.first_off,
            last_end: e.last_end,
            blk_off: e.blk_off,
            blk_len: e.blk_len,
            blk_crc32c: e.blk_crc32c,
        }
    }
}

/// C-ABI mirror of `SiftRemoteRootMeta` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRemoteRootMetaC {
    pub magic: u32,
    pub index_levels: u16,
    pub pad: u16,
    pub nentries: u32,
    pub entries_crc32c: u32,
    pub idx_off: u64,
    pub idx_len: u64,
}

impl From<RemoteRootMeta> for SiftRemoteRootMetaC {
    fn from(m: RemoteRootMeta) -> Self {
        Self {
            magic: m.magic,
            index_levels: m.index_levels,
            pad: 0,
            nentries: m.nentries,
            entries_crc32c: m.entries_crc32c,
            idx_off: m.idx_off,
            idx_len: m.idx_len,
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
    RemotePartHeader::from(h).encode(&mut buf);
    buf
}

fn encode_footer(nranges: u32, table_crc32c: u32) -> [u8; RemoteFooter::WIRE_SIZE] {
    let mut buf = [0u8; RemoteFooter::WIRE_SIZE];
    RemoteFooter {
        magic: SIFT_REMOTE_FOOTER_MAGIC,
        nranges,
        table_crc32c,
        pad: 0,
    }
    .encode(&mut buf);
    buf
}

fn encode_idx_hdr(
    level: u16,
    nentries: u32,
    payload_crc32c: u32,
) -> [u8; RemoteIdxBlockHdr::WIRE_SIZE] {
    let mut buf = [0u8; RemoteIdxBlockHdr::WIRE_SIZE];
    RemoteIdxBlockHdr {
        magic: SIFT_REMOTE_IDX_BLK_MAGIC,
        level,
        pad: 0,
        nentries,
        payload_crc32c,
    }
    .encode(&mut buf);
    buf
}

fn header_crc(h: &SiftRemotePartHeaderC) -> u32 {
    let mut c = *h;
    c.hdr_crc32c = 0;
    let buf = encode_hdr(&c);
    crc32c_extend(0, &buf)
}

/// # Safety
/// `out` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_object_key_ver(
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
    // SAFETY: `out` holds `cap > bytes.len()` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), out, bytes.len());
        *out.add(bytes.len()) = 0;
    }
    bytes.len() as i32
}

/// # Safety
/// `out` must hold `cap` writable bytes; `ref_p` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_ref_key(
    out: *mut c_char,
    cap: usize,
    scope_id: u64,
    ref_p: *const SiftTierPartRefC,
) -> i32 {
    if ref_p.is_null() {
        return -1;
    }
    // SAFETY: `ref_p` is valid.
    let r = unsafe { &*ref_p };
    // SAFETY: forwards to `sift_tier_object_key_ver`.
    unsafe {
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

unsafe fn stream_crc_feed(o: &mut SiftTierObjC, off: u64, buf: &[u8]) {
    let end = off + (buf.len() as u64);
    // SAFETY: `o.part` is valid while `o` is alive.
    let nranges = unsafe { (*o.part).nranges };
    while o.range_cursor < nranges {
        // SAFETY: `o.work_ranges` holds `nranges` entries.
        let range = unsafe { &mut *o.work_ranges.add(o.range_cursor as usize) };
        if range.off >= end {
            break;
        }
        let from = off.max(range.off);
        let to = end.min(range.off + u64::from(range.len));
        let slice_b = &buf[(from - off) as usize..(to - off) as usize];
        range.crc32c = crc32c_extend(range.crc32c, slice_b);
        if to == range.off + u64::from(range.len) {
            o.range_cursor += 1;
        } else {
            break;
        }
    }
    o.stream_hashed = end;
}

unsafe fn v2_finalize_tail(o: &mut SiftTierObjC) {
    if o.tail_ready {
        return;
    }
    // SAFETY: `o.part` is valid while `o` is alive.
    let part = unsafe { &*o.part };
    let (levels, idx_bytes, root_n) = v2_index_plan(part.nranges);
    let mut cur_obj_off = part.stream_len;
    let mut p = o.tail;

    let mut entries: Vec<RemoteIdxEntry> = Vec::new();
    if levels > 0 {
        let nleaves = part.nranges.div_ceil(SIFT_REMOTE_V2_LEAF_RANGES);
        entries.reserve(nleaves as usize);
        for i in 0..nleaves {
            let first = i * SIFT_REMOTE_V2_LEAF_RANGES;
            let cnt = SIFT_REMOTE_V2_LEAF_RANGES.min(part.nranges - first);
            let pay_bytes = (cnt as usize) * RemoteRange::WIRE_SIZE;
            let blk_len = RemoteIdxBlockHdr::WIRE_SIZE + pay_bytes;
            // SAFETY: `o.work_ranges[first..first+cnt]` is valid.
            let r_slice = unsafe {
                slice::from_raw_parts(o.work_ranges.add(first as usize).cast::<u8>(), pay_bytes)
            };
            let bh_bytes = encode_idx_hdr(0, cnt, crc32c_extend(0, r_slice));
            // SAFETY: `p` lies inside `o.tail[..o.tail_len]`.
            unsafe {
                ptr::copy_nonoverlapping(bh_bytes.as_ptr(), p, RemoteIdxBlockHdr::WIRE_SIZE);
                ptr::copy_nonoverlapping(
                    r_slice.as_ptr(),
                    p.add(RemoteIdxBlockHdr::WIRE_SIZE),
                    pay_bytes,
                );
            }
            // SAFETY: `p[..blk_len]` was just written.
            let blk_crc = crc32c_extend(0, unsafe { slice::from_raw_parts(p, blk_len) });
            // SAFETY: `first` and `first + cnt - 1` are `< part.nranges`.
            let (first_off, last_end) = unsafe {
                let f = &*o.work_ranges.add(first as usize);
                let l = &*o.work_ranges.add((first + cnt - 1) as usize);
                (f.off, l.off + u64::from(l.len))
            };
            entries.push(RemoteIdxEntry {
                first_off,
                last_end,
                blk_off: cur_obj_off,
                blk_len: blk_len as u32,
                blk_crc32c: blk_crc,
            });
            // SAFETY: advancing within `o.tail`.
            p = unsafe { p.add(blk_len) };
            cur_obj_off += blk_len as u64;
        }
        for lvl in 1..levels {
            let nent = entries.len() as u32;
            let np = nent.div_ceil(SIFT_REMOTE_V2_INT_FANOUT);
            let mut next = Vec::with_capacity(np as usize);
            for i in 0..np {
                let first = (i * SIFT_REMOTE_V2_INT_FANOUT) as usize;
                let cnt = (SIFT_REMOTE_V2_INT_FANOUT as usize).min(entries.len() - first);
                let pay_bytes = cnt * RemoteIdxEntry::WIRE_SIZE;
                let blk_len = RemoteIdxBlockHdr::WIRE_SIZE + pay_bytes;
                let mut pay = vec![0u8; pay_bytes];
                for (k, e) in entries[first..first + cnt].iter().enumerate() {
                    e.encode(&mut pay[k * RemoteIdxEntry::WIRE_SIZE..]);
                }
                let bh_bytes = encode_idx_hdr(lvl, cnt as u32, crc32c_extend(0, &pay));
                // SAFETY: `p` lies inside `o.tail[..o.tail_len]`.
                unsafe {
                    ptr::copy_nonoverlapping(bh_bytes.as_ptr(), p, RemoteIdxBlockHdr::WIRE_SIZE);
                    ptr::copy_nonoverlapping(
                        pay.as_ptr(),
                        p.add(RemoteIdxBlockHdr::WIRE_SIZE),
                        pay_bytes,
                    );
                }
                // SAFETY: `p[..blk_len]` was just written.
                let blk_crc = crc32c_extend(0, unsafe { slice::from_raw_parts(p, blk_len) });
                next.push(RemoteIdxEntry {
                    first_off: entries[first].first_off,
                    last_end: entries[first + cnt - 1].last_end,
                    blk_off: cur_obj_off,
                    blk_len: blk_len as u32,
                    blk_crc32c: blk_crc,
                });
                // SAFETY: advancing within `o.tail`.
                p = unsafe { p.add(blk_len) };
                cur_obj_off += blk_len as u64;
            }
            entries = next;
        }
    }

    let root_ptr = p;
    let hdr_bytes = encode_hdr(&o.hdr);
    // SAFETY: `p` lies inside `o.tail[..o.tail_len]`.
    unsafe {
        ptr::copy_nonoverlapping(hdr_bytes.as_ptr(), p, RemotePartHeader::WIRE_SIZE);
        p = p.add(RemotePartHeader::WIRE_SIZE);
        ptr::copy_nonoverlapping(part.image.cast::<u8>(), p, part.image_len as usize);
        p = p.add(part.image_len as usize);
    }

    let mut ent_bytes = Vec::new();
    if levels == 0 && root_n > 0 {
        let len_b = (root_n as usize) * RemoteRange::WIRE_SIZE;
        // SAFETY: `o.work_ranges` holds `root_n` entries.
        let rs = unsafe { slice::from_raw_parts(o.work_ranges.cast::<u8>(), len_b) };
        ent_bytes.extend_from_slice(rs);
    } else {
        ent_bytes.resize(entries.len() * RemoteIdxEntry::WIRE_SIZE, 0);
        for (k, e) in entries.iter().enumerate() {
            e.encode(&mut ent_bytes[k * RemoteIdxEntry::WIRE_SIZE..]);
        }
    }
    let mut rmeta_bytes = [0u8; RemoteRootMeta::WIRE_SIZE];
    RemoteRootMeta {
        magic: SIFT_REMOTE_V2_ROOT_MAGIC,
        index_levels: levels,
        pad: 0,
        nentries: root_n,
        entries_crc32c: if ent_bytes.is_empty() {
            0
        } else {
            crc32c_extend(0, &ent_bytes)
        },
        idx_off: part.stream_len,
        idx_len: idx_bytes,
    }
    .encode(&mut rmeta_bytes);
    // SAFETY: `p` lies inside `o.tail[..o.tail_len]`.
    unsafe {
        ptr::copy_nonoverlapping(rmeta_bytes.as_ptr(), p, RemoteRootMeta::WIRE_SIZE);
        p = p.add(RemoteRootMeta::WIRE_SIZE);
        if !ent_bytes.is_empty() {
            ptr::copy_nonoverlapping(ent_bytes.as_ptr(), p, ent_bytes.len());
            p = p.add(ent_bytes.len());
        }
    }
    // SAFETY: `p >= root_ptr` within `o.tail`.
    let before_tr = unsafe { p.offset_from(root_ptr) } as usize;
    // SAFETY: `root_ptr[..before_tr]` was just written.
    let root_pre_crc = crc32c_extend(0, unsafe { slice::from_raw_parts(root_ptr, before_tr) });
    let mut tr_bytes = [0u8; RemoteTrailerV2::WIRE_SIZE];
    RemoteTrailerV2 {
        magic: SIFT_REMOTE_TRAILER_V2_MAGIC,
        version: u32::from(SIFT_REMOTE_PART_VERSION_V2),
        root_off: o.root_off,
        root_len: o.root_len,
        root_crc32c: root_pre_crc,
        total_len: o.hdr.total_len,
    }
    .encode(&mut tr_bytes);
    // SAFETY: `p` has room for `RemoteTrailerV2::WIRE_SIZE`.
    unsafe {
        ptr::copy_nonoverlapping(tr_bytes.as_ptr(), p, RemoteTrailerV2::WIRE_SIZE);
    }
    // SAFETY: `root_ptr[..o.root_len]` is completely written.
    let root_slice = unsafe { slice::from_raw_parts(root_ptr, o.root_len as usize) };
    o.root_crc32c = crc32c_extend(0, root_slice);
    let mut sha = Sha256::new();
    sha.update(root_slice);
    let rdigest = sha.finalize();
    o.root_digest = u64::from_le_bytes(rdigest[0..8].try_into().unwrap_or([0; 8]));
    o.tail_ready = true;
}

unsafe fn finalize_base_tail(o: &mut SiftTierObjC, nranges: u32) {
    let table_len = (nranges as usize) * RemoteRange::WIRE_SIZE;
    // SAFETY: `o.tail` has `table_len + RemoteFooter::WIRE_SIZE` writable bytes.
    unsafe {
        if table_len > 0 {
            ptr::copy_nonoverlapping(o.work_ranges.cast::<u8>(), o.tail, table_len);
        }
        let table_crc = crc32c_extend(0, slice::from_raw_parts(o.tail, table_len));
        let fbuf = encode_footer(nranges, table_crc);
        ptr::copy_nonoverlapping(
            fbuf.as_ptr(),
            o.tail.add(table_len),
            RemoteFooter::WIRE_SIZE,
        );
    }
    o.tail_ready = true;
}

unsafe extern "C" fn obj_read_base(arg: *mut c_void, mut off: u64, mut n: u64, dst: *mut c_void) {
    // SAFETY: `arg` points to `SiftTierObjC`.
    let o = unsafe { &mut *arg.cast::<SiftTierObjC>() };
    // SAFETY: `o.part` is valid.
    let part = unsafe { &*o.part };
    let image_at = RemotePartHeader::WIRE_SIZE as u64;
    let stream_at = image_at + u64::from(o.hdr.header_len);
    let tail_at = o.hdr.footer_off;
    let mut out = dst.cast::<u8>();

    while n > 0 {
        let take: u64;
        if off < image_at {
            take = n.min(image_at - off);
            let hbuf = encode_hdr(&o.hdr);
            // SAFETY: `out` has room for `take` bytes.
            unsafe {
                ptr::copy_nonoverlapping(hbuf.as_ptr().add(off as usize), out, take as usize);
            }
        } else if off < stream_at {
            take = n.min(stream_at - off);
            // SAFETY: `part.image` has `header_len` readable bytes.
            unsafe {
                ptr::copy_nonoverlapping(
                    part.image.cast::<u8>().add((off - image_at) as usize),
                    out,
                    take as usize,
                );
            }
        } else if off < tail_at {
            take = n.min(tail_at - off);
            if let Some(read_fn) = part.read_stream {
                // SAFETY: invokes caller's `read_stream` callback.
                unsafe { read_fn(part.arg, off - stream_at, take, out.cast()) };
            }
            if !o.tail_ready && !o.work_ranges.is_null() && off - stream_at == o.stream_hashed {
                // SAFETY: `out` holds `take` freshly read bytes.
                let slice_b = unsafe { slice::from_raw_parts(out, take as usize) };
                // SAFETY: updates per-range CRCs in `o.work_ranges`.
                unsafe { stream_crc_feed(o, off - stream_at, slice_b) };
            }
        } else {
            if !o.tail_ready && !o.work_ranges.is_null() {
                // SAFETY: finalizes v1 range table and footer CRC.
                unsafe { finalize_base_tail(o, part.nranges) };
            }
            take = n;
            // SAFETY: `off - tail_at + take <= o.tail_len`.
            unsafe {
                ptr::copy_nonoverlapping(o.tail.add((off - tail_at) as usize), out, take as usize);
            }
        }
        // SAFETY: advancing output pointer within caller's buffer.
        out = unsafe { out.add(take as usize) };
        off += take;
        n -= take;
    }
}

unsafe extern "C" fn obj_read_v2(arg: *mut c_void, mut off: u64, mut n: u64, dst: *mut c_void) {
    // SAFETY: `arg` points to `SiftTierObjC`.
    let o = unsafe { &mut *arg.cast::<SiftTierObjC>() };
    // SAFETY: `o.part` is valid.
    let part = unsafe { &*o.part };
    let stream_len = part.stream_len;
    let mut out = dst.cast::<u8>();

    while n > 0 {
        let take: u64;
        if off < stream_len {
            take = n.min(stream_len - off);
            if let Some(read_fn) = part.read_stream {
                // SAFETY: invokes caller's `read_stream` callback.
                unsafe { read_fn(part.arg, off, take, out.cast()) };
            }
            if !o.tail_ready && off == o.stream_hashed {
                // SAFETY: `out` holds `take` freshly read bytes.
                let slice_b = unsafe { slice::from_raw_parts(out, take as usize) };
                // SAFETY: updates per-range CRCs.
                unsafe { stream_crc_feed(o, off, slice_b) };
            }
        } else {
            if !o.tail_ready {
                // SAFETY: finalizes v2 tail.
                unsafe { v2_finalize_tail(o) };
            }
            take = n;
            // SAFETY: `off - stream_len + take <= o.tail_len`.
            unsafe {
                ptr::copy_nonoverlapping(
                    o.tail.add((off - stream_len) as usize),
                    out,
                    take as usize,
                );
            }
        }
        // SAFETY: advancing output pointer within caller's buffer.
        out = unsafe { out.add(take as usize) };
        off += take;
        n -= take;
    }
}

unsafe fn check_part(p: &SiftTierPartSrcC, v2: bool, err: *mut SiftTierErrC) -> i32 {
    if p.image.is_null()
        || p.image_len == 0
        || p.image_len > (BLCKSZ as u32)
        || p.read_stream.is_none()
        || p.part_gen == 0
        || (!v2 && p.nranges > MAX_RANGES_BASE)
        || (p.nranges > 0 && p.ranges.is_null())
    {
        // SAFETY: `err` is null or valid.
        return unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_ARG,
                "the part to tier has no image of at most a page, stream reader or generation",
            )
        };
    }
    let mut end = 0u64;
    for i in 0..p.nranges {
        // SAFETY: `p.ranges` holds `p.nranges` entries.
        let r = unsafe { &*p.ranges.add(i as usize) };
        if r.len == 0
            || r.len > SIFT_TIER_MAX_RUN_BYTES
            || r.off < end
            || r.off > p.stream_len
            || u64::from(r.len) > p.stream_len - r.off
        {
            let msg = format!(
                "range {i} of the part is empty, longer than a read run, overlaps the one before or ends past the stream"
            );
            // SAFETY: `err` is null or valid.
            return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, &msg) };
        }
        end = r.off + u64::from(r.len);
    }
    if !v2 {
        let fixed = (RemotePartHeader::WIRE_SIZE as u64)
            + u64::from(p.image_len)
            + u64::from(p.nranges) * (RemoteRange::WIRE_SIZE as u64)
            + (RemoteFooter::WIRE_SIZE as u64);
        if p.stream_len > SIFT_REMOTE_MAX_BYTES.saturating_sub(fixed) {
            let msg = format!(
                "the part is larger than one object ({SIFT_REMOTE_MAX_BYTES} bytes) can hold"
            );
            // SAFETY: `err` is null or valid.
            return unsafe { write_tier_err(err, SIFT_TIER_E_TOO_LARGE, &msg) };
        }
    }
    SIFT_TIER_OK
}

unsafe fn init_obj_common(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    p: &SiftTierPartSrcC,
    version: u16,
    tail_len: u64,
    footer_off: u64,
    total_len: u64,
    copy_to_tail: bool,
    read_fn: unsafe extern "C" fn(*mut c_void, u64, u64, *mut c_void),
) {
    // SAFETY: `obj` is valid writable storage; allocates `tail` and `work_ranges` in host context.
    unsafe {
        ptr::write_bytes(obj, 0, 1);
        let o = &mut *obj;
        o.is_v2 = version == SIFT_REMOTE_PART_VERSION_V2;
        o.part = part;
        o.tail_len = tail_len;
        o.tail = host_palloc(tail_len as usize, true);
        if p.nranges > 0 {
            let table_len = (p.nranges as usize) * RemoteRange::WIRE_SIZE;
            o.work_ranges = host_palloc(table_len, false).cast::<SiftRemoteRangeC>();
            ptr::copy_nonoverlapping(p.ranges, o.work_ranges, p.nranges as usize);
            for i in 0..(p.nranges as usize) {
                (*o.work_ranges.add(i)).crc32c = 0;
            }
            if copy_to_tail {
                ptr::copy_nonoverlapping(p.ranges.cast::<u8>(), o.tail, table_len);
            }
        }
        let img_slice = slice::from_raw_parts(p.image.cast::<u8>(), p.image_len as usize);
        o.hdr = SiftRemotePartHeaderC {
            magic: SIFT_REMOTE_PART_MAGIC,
            version,
            hdr_size: RemotePartHeader::WIRE_SIZE as u16,
            flags: 0,
            header_len: p.image_len,
            part_gen: p.part_gen,
            part_id: p.part_id,
            nranges: p.nranges,
            stream_len: p.stream_len,
            footer_off,
            total_len,
            image_crc32c: crc32c_extend(0, img_slice),
            hdr_crc32c: 0,
        };
        o.hdr.hdr_crc32c = header_crc(&o.hdr);
        o.src = SiftTierSrcC {
            len: total_len,
            read: Some(read_fn),
            arg: obj.cast(),
        };
    }
}

/// # Safety
/// `obj`, `part` must be valid; `err` may be null or valid writable `SiftTierErrC`.
pub unsafe extern "C" fn sift_tier_obj_build(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    err: *mut SiftTierErrC,
) -> i32 {
    if obj.is_null() || part.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null tier object or part") };
    }
    // SAFETY: `part` is valid.
    let p = unsafe { &*part };
    // SAFETY: validates `p`.
    let st = unsafe { check_part(p, false, err) };
    if st != SIFT_TIER_OK {
        return st;
    }
    let table_len = u64::from(p.nranges) * (RemoteRange::WIRE_SIZE as u64);
    let tail_len = table_len + (RemoteFooter::WIRE_SIZE as u64);
    let footer_off = (RemotePartHeader::WIRE_SIZE as u64) + u64::from(p.image_len) + p.stream_len;
    // SAFETY: initializes `obj` and writes the initial v1 footer.
    unsafe {
        init_obj_common(
            obj,
            part,
            p,
            SIFT_REMOTE_PART_VERSION,
            tail_len,
            footer_off,
            footer_off + tail_len,
            true,
            obj_read_base,
        );
        let fbuf = encode_footer(p.nranges, 0);
        ptr::copy_nonoverlapping(
            fbuf.as_ptr(),
            (*obj).tail.add(table_len as usize),
            RemoteFooter::WIRE_SIZE,
        );
    }
    SIFT_TIER_OK
}

/// # Safety
/// `obj`, `part` must be valid; `err` may be null or valid writable `SiftTierErrC`.
pub unsafe extern "C" fn sift_tier_obj_build_v2(
    obj: *mut SiftTierObjC,
    part: *const SiftTierPartSrcC,
    err: *mut SiftTierErrC,
) -> i32 {
    if obj.is_null() || part.is_null() {
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_ARG, "null tier object or part") };
    }
    // SAFETY: `part` is valid.
    let p = unsafe { &*part };
    // SAFETY: validates `p`.
    let st = unsafe { check_part(p, true, err) };
    if st != SIFT_TIER_OK {
        return st;
    }
    let (levels, idx_bytes, root_n) = v2_index_plan(p.nranges);
    if levels > SIFT_REMOTE_V2_MAX_LEVELS {
        // SAFETY: `err` is null or valid.
        return unsafe {
            write_tier_err(
                err,
                SIFT_TIER_E_TOO_LARGE,
                "the part exceeds the maximum Remote Object v2 index depth",
            )
        };
    }
    let entries_bytes = if levels == 0 {
        root_n * (RemoteRange::WIRE_SIZE as u32)
    } else {
        root_n * (RemoteIdxEntry::WIRE_SIZE as u32)
    };
    let root_len = (RemotePartHeader::WIRE_SIZE as u32)
        + p.image_len
        + (RemoteRootMeta::WIRE_SIZE as u32)
        + entries_bytes
        + (RemoteTrailerV2::WIRE_SIZE as u32);
    if root_len > SIFT_REMOTE_V2_ROOT_MAX {
        let msg = format!(
            "the v2 metadata root ({root_len} bytes) exceeds {SIFT_REMOTE_V2_ROOT_MAX} bytes"
        );
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_TOO_LARGE, &msg) };
    }
    if p.stream_len > SIFT_REMOTE_MAX_BYTES
        || idx_bytes + u64::from(root_len) > SIFT_REMOTE_MAX_BYTES - p.stream_len
    {
        let msg =
            format!("the part is larger than one object ({SIFT_REMOTE_MAX_BYTES} bytes) can hold");
        // SAFETY: `err` is null or valid.
        return unsafe { write_tier_err(err, SIFT_TIER_E_TOO_LARGE, &msg) };
    }
    let root_off = p.stream_len + idx_bytes;
    let tail_len = idx_bytes + u64::from(root_len);
    // SAFETY: initializes `obj` and records v2 root locator.
    unsafe {
        init_obj_common(
            obj,
            part,
            p,
            SIFT_REMOTE_PART_VERSION_V2,
            tail_len,
            root_off,
            root_off + u64::from(root_len),
            false,
            obj_read_v2,
        );
        (*obj).root_off = root_off;
        (*obj).root_len = root_len;
    }
    SIFT_TIER_OK
}

/// # Safety
/// `obj` must be null or initialized by `sift_tier_obj_build{,_v2}`.
pub unsafe extern "C" fn sift_tier_obj_free(obj: *mut SiftTierObjC) {
    if obj.is_null() {
        return;
    }
    // SAFETY: frees host allocations owned by `obj`.
    unsafe {
        host_pfree((*obj).tail.cast());
        host_pfree((*obj).work_ranges.cast());
        (*obj).tail = ptr::null_mut();
        (*obj).work_ranges = ptr::null_mut();
    }
}

/// # Safety
/// `obj` must be initialized; `crc` must be writable u32; `sha` must hold 32 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tier_obj_digest(obj: *mut SiftTierObjC, crc: *mut u32, sha: *mut u8) {
    if obj.is_null() || crc.is_null() || sha.is_null() {
        return;
    }
    // SAFETY: `obj` and `obj.part` are valid.
    let o = unsafe { &mut *obj };
    // SAFETY: `o.part` is valid.
    let part = unsafe { &*o.part };
    let mut hasher = Sha256::new();
    let mut c = 0u32;
    o.stream_hashed = 0;
    o.range_cursor = 0;
    o.tail_ready = false;
    for i in 0..(part.nranges as usize) {
        // SAFETY: `o.work_ranges` holds `part.nranges` entries.
        unsafe { (*o.work_ranges.add(i)).crc32c = 0 };
    }
    if !o.is_v2 {
        let hbuf = encode_hdr(&o.hdr);
        hasher.update(&hbuf);
        c = crc32c_extend(c, &hbuf);
        // SAFETY: `part.image` holds `part.image_len` readable bytes.
        let img =
            unsafe { slice::from_raw_parts(part.image.cast::<u8>(), part.image_len as usize) };
        hasher.update(img);
        c = crc32c_extend(c, img);
    }
    let mut buf = vec![0u8; DIGEST_CHUNK as usize];
    let mut off = 0u64;
    while off < part.stream_len {
        let n = DIGEST_CHUNK.min(part.stream_len - off);
        let mut eb = sift_abi::SiftErrBuf::zeroed();
        // SAFETY: `sift_host_check_interrupts` wraps PG `CHECK_FOR_INTERRUPTS` without longjmp.
        let _ = unsafe { sift_host_check_interrupts(&mut eb) };
        if let Some(read_fn) = part.read_stream {
            // SAFETY: `buf` holds `n <= DIGEST_CHUNK` writable bytes.
            unsafe { read_fn(part.arg, off, n, buf.as_mut_ptr().cast()) };
        }
        let chunk = &buf[..n as usize];
        hasher.update(chunk);
        c = crc32c_extend(c, chunk);
        // SAFETY: feeds stream chunk into `o.work_ranges`.
        unsafe { stream_crc_feed(o, off, chunk) };
        off += n;
    }
    if o.is_v2 {
        // SAFETY: finalizes v2 tail.
        unsafe { v2_finalize_tail(o) };
    } else {
        // SAFETY: writes v1 range table and footer CRC into `o.tail`.
        unsafe { finalize_base_tail(o, part.nranges) };
    }
    // SAFETY: `o.tail` holds `o.tail_len` initialized bytes.
    let tail_slice = unsafe { slice::from_raw_parts(o.tail, o.tail_len as usize) };
    hasher.update(tail_slice);
    c = crc32c_extend(c, tail_slice);
    let digest = hasher.finalize();
    // SAFETY: `crc` and `sha` are valid writable outputs.
    unsafe {
        *crc = c;
        ptr::copy_nonoverlapping(digest.as_ptr(), sha, SHA256_LEN);
    }
}
