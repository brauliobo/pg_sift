//! Live C-ABI cutover for `src/col/f2/gpu/chunk.c` (`sift_gpu_chunk_key`,
//! `sift_gpu_leaf_ok`, `sift_gpu_part_eligible`, `sift_gpu_granule_eligible`,
//! `sift_gpu_chunk_fill`), backed by `sift-gpu`.

use crate::col::gran::tramps_b::sift_chunk_validity_len;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
pub use sift_abi::agg::SIFT_CELL_F8;
pub use sift_abi::agg::SIFT_CELL_INT;
pub use sift_abi::agg::SIFT_CELL_STR;
use sift_abi::ffi::CRelFileLocator;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_PART_EXT_REMOTE;
use sift_abi::format::SIFT_ZONE_HAS_NAN;
use sift_abi::format::SIFT_ZONE_NONE;

use sift_abi::SiftErrBuf;
use sift_gpu::{
    SIFT_VK_CF_ALL_NULL, SIFT_VK_CF_ALL_VALID, SIFT_VK_CF_LZ4, SIFT_VK_CF_NONNULL_SPARSE,
    SIFT_VK_CF_NULL_SPARSE, SIFT_VK_ENC_ALL_NULL, SIFT_VK_ENC_ALP, SIFT_VK_ENC_ALP_RD,
    SIFT_VK_ENC_BOOL_BITS, SIFT_VK_ENC_DICT_CODE, SIFT_VK_ENC_FLOAT_RAW, SIFT_VK_ENC_INT_CONST,
    SIFT_VK_ENC_INT_DELTA, SIFT_VK_ENC_INT_FOR, SIFT_VK_ENC_NUM64, SIFT_VK_ENC_RLE, SiftVkKey,
    sift_gpu_chunk_key as gpu_chunk_key_rs,
};

use crate::c_host::sift_host_alloc;
use crate::col::f2::prefetch::CGranuleDesc;
use crate::f2d_storage_ffi::abi::CPartDesc;
use crate::f2d_storage_ffi::granule_abi::{CChunkRef, CGranuleHeader, CGranuleView, CZone};
use crate::f2d_storage_ffi::part_vis_ffi::{sift_vis_granule_class, sift_vis_part_class};
use crate::flip5_agg_exec::gpu_unwrap::sift_gpu_blob_unwrap;

#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_AUTO;
#[allow(unused_imports)]
pub use crate::abi::consts::SIFT_CHINT_BOOL;
pub use crate::col::common::SIFT_CHINT_NUM64;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_VIS_GRANULE_SETTLED;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_KEY_ANY;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_NONNULL_SPARSE;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_NULL_SPARSE;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_ENC_PART_DICT;
use crate::col::common::SIFT_ENC_FRAMED;
use crate::col::common::SIFT_ENC_MASK;

#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_ALL_NULL;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_ALL_VALID;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_COMPRESSED;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_ELEMS;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_HAS_KINDS;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_CHUNK_HAS_OVERFLOW;

/// C-ABI mirror of `SiftVkChunk` in `src/agg/vk/vk.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVkChunk {
    pub key: SiftVkKey,
    pub bytes: *const c_void,
    pub len: u32,
    pub enc: u32,
    pub flags: u32,
    pub nrows: u32,
    pub nnonnull: u32,
    pub vlen: u32,
    pub rawlen: u32,
    pub w: u32,
    pub base: i64,
}

const _: () = assert!(core::mem::size_of::<SiftVkKey>() == 40);
const _: () = assert!(core::mem::size_of::<CSiftVkChunk>() == 88);

use crate::f2d_storage_ffi::stor_pg::sift_r3_gpu_init_stringinfo;
use sift_abi::ffi::CStringInfoData;

#[inline]
fn refuse(why: *mut *const c_char, msg: &'static core::ffi::CStr) -> bool {
    if !why.is_null() {
        // SAFETY: caller guarantees `why` is writable.
        unsafe { *why = msg.as_ptr() };
    }
    false
}

#[inline]
const fn enc_ok(enc: u32) -> bool {
    matches!(
        enc,
        SIFT_VK_ENC_INT_FOR
            | SIFT_VK_ENC_INT_DELTA
            | SIFT_VK_ENC_INT_CONST
            | SIFT_VK_ENC_DICT_CODE
            | SIFT_VK_ENC_FLOAT_RAW
            | SIFT_VK_ENC_ALL_NULL
            | SIFT_VK_ENC_BOOL_BITS
            | SIFT_VK_ENC_NUM64
            | SIFT_VK_ENC_RLE
            | SIFT_VK_ENC_ALP
            | SIFT_VK_ENC_ALP_RD
    )
}

#[inline]
const fn blob_enc(enc: u32) -> bool {
    matches!(
        enc,
        SIFT_VK_ENC_INT_FOR
            | SIFT_VK_ENC_INT_DELTA
            | SIFT_VK_ENC_DICT_CODE
            | SIFT_VK_ENC_RLE
            | SIFT_VK_ENC_ALP
            | SIFT_VK_ENC_NUM64
    )
}

#[inline]
const fn null_flags(ref_: &CChunkRef) -> u32 {
    if (ref_.flags & SIFT_CHUNK_ALL_NULL) != 0 {
        SIFT_VK_CF_ALL_NULL
    } else if (ref_.flags & SIFT_CHUNK_ALL_VALID) != 0 {
        SIFT_VK_CF_ALL_VALID
    } else if (ref_.enc & SIFT_ENC_NULL_SPARSE) != 0 {
        SIFT_VK_CF_NULL_SPARSE
    } else if (ref_.enc & SIFT_ENC_NONNULL_SPARSE) != 0 {
        SIFT_VK_CF_NONNULL_SPARSE
    } else {
        0
    }
}

#[inline]
fn field_of(z: &CZone, kind: c_int, all_null: bool, out: &mut CSiftVkChunk) -> bool {
    if all_null {
        return true;
    }
    if kind as u32 == SIFT_CELL_STR {
        out.w = 4;
        return true;
    }
    if kind as u32 == SIFT_CELL_F8 {
        out.w = 8;
        return true;
    }
    if (z.flags & SIFT_ZONE_NONE) != 0 {
        return false;
    }
    let range = (z.max as u64).wrapping_sub(z.min as u64);
    out.base = z.min;
    out.w = if range == 0 {
        0
    } else if range <= 0xFF {
        1
    } else if range <= 0xFFFF {
        2
    } else if range <= 0xFFFF_FFFF {
        4
    } else {
        8
    };
    true
}

unsafe fn unwrap_chunk(out: &mut CSiftVkChunk, body_off: u32, why: *mut *const c_char) -> bool {
    let raw = out.bytes.cast::<u8>();
    if u64::from(body_off) + 8 > u64::from(out.len) {
        return refuse(why, c"a chunk is shorter than its blob");
    }
    // SAFETY: `body_off + 4 <= out.len`.
    let blen = u32::from_ne_bytes(unsafe {
        let p = raw.add(body_off as usize);
        [*p, *p.add(1), *p.add(2), *p.add(3)]
    });
    let tail = u64::from(body_off) + 8 + ((u64::from(blen) + 7) & !7u64);
    if tail > u64::from(out.len) {
        return refuse(why, c"the blob of a chunk is longer than the chunk");
    }
    let mut blob = CStringInfoData::EMPTY;
    // SAFETY: initializes PG `StringInfoData` in `CurrentMemoryContext`.
    unsafe { sift_r3_gpu_init_stringinfo((&raw mut blob).cast()) };
    // SAFETY: `raw + body_off + 8` holds `blen` readable bytes.
    if !unsafe {
        sift_gpu_blob_unwrap(
            raw.add(body_off as usize + 8),
            blen,
            (&raw mut blob).cast(),
            why,
        )
    } {
        return false;
    }
    if blob.len == 0 {
        return true;
    }
    let head = [blob.len as u32, 0u32];
    let tail_len = (out.len as usize) - (tail as usize);
    let total = (body_off as usize) + 8 + (blob.len as usize) + tail_len;
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: allocates contiguous unwrapped chunk in `CurrentMemoryContext`.
    let dst = unsafe {
        sift_host_alloc(
            ptr::null_mut(),
            ptr::null_mut(),
            total.max(1),
            8,
            false,
            &mut eb,
        )
    }
    .cast::<u8>();
    if dst.is_null() {
        return refuse(why, c"out of memory unwrapping a chunk for the device");
    }
    // SAFETY: `dst` holds `total` writable bytes; source slices are non-overlapping.
    unsafe {
        let mut at = 0usize;
        if body_off > 0 {
            ptr::copy_nonoverlapping(raw, dst.add(at), body_off as usize);
            at += body_off as usize;
        }
        ptr::copy_nonoverlapping(head.as_ptr().cast::<u8>(), dst.add(at), 8);
        at += 8;
        ptr::copy_nonoverlapping(blob.data.cast::<u8>(), dst.add(at), blob.len as usize);
        at += blob.len as usize;
        if tail_len > 0 {
            ptr::copy_nonoverlapping(raw.add(tail as usize), dst.add(at), tail_len);
        }
    }
    out.bytes = dst.cast();
    out.len = total as u32;
    out.rawlen = total as u32;
    true
}

/// # Safety
/// `loc` must point to a valid `RelFileLocator`.
pub unsafe extern "C" fn sift_gpu_chunk_key(
    loc: *const CRelFileLocator,
    part_id: u32,
    part_gen: u64,
    phys: u32,
    granule: u32,
) -> SiftVkKey {
    // SAFETY: caller guarantees valid `loc`.
    let l = unsafe { &*loc };
    gpu_chunk_key_rs(
        l.spc_oid,
        l.db_oid,
        u64::from(l.rel_number),
        part_id,
        part_gen,
        phys,
        granule,
    )
}

pub extern "C" fn sift_gpu_leaf_ok(kind: c_int, hint: u8) -> bool {
    if kind as u32 == SIFT_CELL_F8 {
        return hint == SIFT_CHINT_AUTO;
    }
    kind as u32 == SIFT_CELL_INT
        && (hint == SIFT_CHINT_AUTO || hint == SIFT_CHINT_NUM64 || hint == SIFT_CHINT_BOOL)
}

/// # Safety
/// `d`, `cls`, `why` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_part_eligible(
    d: *const CPartDesc,
    snap_xmin: u64,
    cls: *mut c_int,
    why: *mut *const c_char,
) -> bool {
    // SAFETY: caller guarantees valid `d`.
    let desc = unsafe { &*d };
    let level = (desc.level & 0xFF) as u8;
    let ext_flags = (desc.level >> 8) as u8;
    if level == 0 {
        return refuse(why, c"a level 0 part is read on the CPU");
    }
    if (ext_flags & SIFT_PART_EXT_REMOTE) != 0 {
        return refuse(why, c"a part in object storage is read on the CPU");
    }
    // SAFETY: `d` is valid; `cls` is writable.
    unsafe { *cls = sift_vis_part_class(d, false, snap_xmin) };
    true
}

/// # Safety
/// `d` and `g` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_gpu_granule_eligible(
    d: *const CPartDesc,
    g: *const CGranuleDesc,
    snap_xmin: u64,
) -> bool {
    // SAFETY: `CGranuleDesc` and `f2d_storage_ffi::abi::CGranuleDesc` are identical 64-byte layouts.
    unsafe { sift_vis_granule_class(d, g.cast(), 0, false, snap_xmin) == SIFT_VIS_GRANULE_SETTLED }
}

/// # Safety
/// `v`, `z`, `out`, `why` must be valid pointers.
pub(crate) unsafe fn sift_gpu_chunk_fill(
    v: *const CGranuleView,
    phys: c_int,
    kind: c_int,
    z: *const CZone,
    out: *mut CSiftVkChunk,
    why: *mut *const c_char,
) -> bool {
    // SAFETY: caller guarantees valid `v`, `z`, `out`.
    let view = unsafe { &*v };
    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
    let hdr = unsafe { &*view.hdr };
    let nrows = u32::from(hdr.nrows);
    if phys < 0 || (phys + 1) >= c_int::from(hdr.nchunks) {
        return refuse(why, c"the column is not in the granule");
    }
    let idx = (phys + 1) as usize;
    // SAFETY: `chunks` is flexible array member immediately following `CGranuleHeader`.
    let ref_ptr = unsafe {
        view.hdr
            .cast::<u8>()
            .add(core::mem::size_of::<CGranuleHeader>())
            .cast::<CChunkRef>()
            .add(idx)
    };
    // SAFETY: `idx < hdr.nchunks`.
    let r = unsafe { &*ref_ptr };
    let enc = u32::from(r.enc & SIFT_ENC_MASK);
    if (r.flags & (SIFT_CHUNK_HAS_KINDS | SIFT_CHUNK_HAS_OVERFLOW | SIFT_CHUNK_ELEMS)) != 0
        || (r.enc & (SIFT_ENC_KEY_ANY | SIFT_ENC_FRAMED)) != 0
        || (kind as u32 != SIFT_CELL_STR && (r.enc & SIFT_ENC_PART_DICT) != 0)
    {
        return refuse(
            why,
            c"a chunk holds exceptions, elements or a dictionary of strings",
        );
    }
    if kind as u32 == SIFT_CELL_STR
        && (enc != SIFT_VK_ENC_DICT_CODE || (r.enc & SIFT_ENC_PART_DICT) == 0)
    {
        return refuse(
            why,
            c"a string chunk is not coded by the dictionary of its part",
        );
    }
    if !enc_ok(enc) {
        return refuse(why, c"a chunk has an encoding the device does not decode");
    }
    // SAFETY: caller guarantees valid `z`.
    let zone = unsafe { &*z };
    if enc == SIFT_VK_ENC_ALP && (zone.flags & SIFT_ZONE_HAS_NAN) != 0 {
        return refuse(
            why,
            c"a float chunk may hold NaNs apart from its keys, which the device does not patch in",
        );
    }
    let mut flags = null_flags(r);
    // SAFETY: computes pointer to chunk `idx` identically to `sift_granule_chunk_ptr`.
    let chunk_ptr = unsafe {
        if !view.chunks.is_null() {
            *view.chunks.add(idx)
        } else {
            view.rec.add(r.off as usize)
        }
    };
    // SAFETY: caller guarantees `out` is writable.
    let o = unsafe { &mut *out };
    o.bytes = chunk_ptr.cast();
    o.len = r.len;
    o.rawlen = r.len;
    if (r.flags & SIFT_CHUNK_COMPRESSED) != 0 {
        if r.len < 8 {
            return refuse(why, c"a wrapped chunk is shorter than its header");
        }
        // SAFETY: `r.len >= 8` and `chunk_ptr` holds `r.len` readable bytes.
        let hdr_bytes = unsafe { slice::from_raw_parts(chunk_ptr.cast::<u8>(), 8) };
        let alg = u32::from_ne_bytes([hdr_bytes[0], hdr_bytes[1], hdr_bytes[2], hdr_bytes[3]]);
        let rawlen = u32::from_ne_bytes([hdr_bytes[4], hdr_bytes[5], hdr_bytes[6], hdr_bytes[7]]);
        if alg != u32::from(SIFT_CC_ALG_LZ4) {
            return refuse(
                why,
                c"a chunk is wrapped in zstd, which the device does not unwrap",
            );
        }
        flags |= SIFT_VK_CF_LZ4;
        o.rawlen = rawlen;
    }
    o.enc = enc;
    o.flags = flags;
    o.nrows = nrows;
    o.nnonnull = if (flags & SIFT_VK_CF_ALL_NULL) != 0 {
        0
    } else if (flags & SIFT_VK_CF_ALL_VALID) != 0 {
        nrows
    } else {
        r.nnonnull
    };
    o.vlen = if (flags & (SIFT_VK_CF_ALL_NULL | SIFT_VK_CF_ALL_VALID)) != 0 {
        0
    } else {
        // SAFETY: `ref_ptr` is valid for `nrows`.
        unsafe { sift_chunk_validity_len(ref_ptr.cast(), nrows as c_int) }
    };
    if (flags & SIFT_VK_CF_ALL_NULL) == 0 && (flags & SIFT_VK_CF_LZ4) == 0 && blob_enc(enc) {
        let body_off = o.vlen + if enc == SIFT_VK_ENC_NUM64 { 8 } else { 0 };
        // SAFETY: unwraps zstd codec nodes if present.
        if !unsafe { unwrap_chunk(o, body_off, why) } {
            return false;
        }
    }
    o.w = 0;
    o.base = 0;
    if !field_of(zone, kind, (flags & SIFT_VK_CF_ALL_NULL) != 0, o) {
        return refuse(why, c"the zone of a column holds no range of its values");
    }
    true
}
