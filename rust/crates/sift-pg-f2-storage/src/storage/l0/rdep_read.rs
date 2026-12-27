//! C-ABI FFI exports for Format 2.4 reverse dependency postings validation, iteration,
//! and binary-search lookup (`src/col/f2/ffi.h`), replacing the read side of `src/col/f2/rdep.c`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::{ptr, slice};

use sift_f2_part::rdep::{
    RdepDirHdr, RdepEntry, SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS,
    SIFT_RDEP_ENC_SINGLETON, SIFT_RDEP_MAGIC, SIFT_RDEP_VERSION, rdep_i64_key, varint_get,
};

#[cfg(all(feature = "testing", feature = "host-pg"))]
const PREAGG_STAT_DEP_POSTINGS_DECODED: usize = 10;

#[cfg(all(feature = "testing", feature = "host-pg"))]
unsafe extern "C" {
    static mut sift_preagg_refresh_stats: [i64; 24];
}

#[inline]
fn note_dep_posting_decoded() {
    #[cfg(all(feature = "testing", feature = "host-pg"))]
    // SAFETY: `sift_preagg_refresh_stats` is a backend-local test stat struct in PG builds.
    unsafe {
        sift_preagg_refresh_stats[PREAGG_STAT_DEP_POSTINGS_DECODED] += 1
    };
}

/// C-ABI mirror of `SiftRdepBmCtx` in `src/col/f2/ffi.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRdepBmCtx {
    pub bm: *mut u8,
    pub limit: u32,
    pub nset: u32,
}

pub type SiftRdepSliceCb = unsafe extern "C" fn(arg: *mut c_void, slice_id: u32);
pub type SiftRdepForEachCb = unsafe extern "C" fn(
    arg: *mut c_void,
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    slice_id: u32,
);
pub type SiftRdepForEachKeyCb =
    unsafe extern "C" fn(arg: *mut c_void, domain: u8, binding_id: u64, key_hash: u64);

use crate::f2::storage::l0::rdep::cmp_rdep_tuple;

#[inline]
pub const fn range_within(off: u64, len: u64, total: u64) -> bool {
    off <= total && len <= total - off
}

#[inline]
fn entry_at(bytes: &[u8], entries_off: usize, idx: usize) -> RdepEntry {
    let off = entries_off + idx * RdepEntry::WIRE_SIZE;
    // SAFETY: `RdepEntry` is 32 bytes `#[repr(C)]` matching little-endian wire layout;
    // callers validate `entries_off + nentries * 32 <= total_bytes <= bytes.len()`.
    unsafe { ptr::read_unaligned(bytes.as_ptr().add(off).cast::<RdepEntry>()) }
}

fn validate_header_slice(bytes: &[u8]) -> Result<RdepDirHdr, *const c_char> {
    if bytes.len() < RdepDirHdr::WIRE_SIZE {
        return Err(c"the reverse dependency directory header is truncated".as_ptr());
    }
    let Ok(h) = RdepDirHdr::decode(bytes) else {
        return Err(c"the reverse dependency directory header is truncated".as_ptr());
    };
    if h.magic != SIFT_RDEP_MAGIC
        || h.version != SIFT_RDEP_VERSION
        || h.flags != 0
        || h.entries_off as usize != RdepDirHdr::WIRE_SIZE
        || (h.total_bytes as usize) > bytes.len()
        || (h.total_bytes as usize) < RdepDirHdr::WIRE_SIZE
    {
        return Err(c"the reverse dependency directory header has invalid fields".as_ptr());
    }
    let avail = u64::from(h.total_bytes - h.entries_off);
    if u64::from(h.nentries) > avail / (RdepEntry::WIRE_SIZE as u64) {
        return Err(c"the reverse dependency entry table exceeds the section".as_ptr());
    }
    let entries_end =
        u64::from(h.entries_off) + u64::from(h.nentries) * (RdepEntry::WIRE_SIZE as u64);
    if u64::from(h.key_data_off) != entries_end
        || h.post_data_off < h.key_data_off
        || h.post_data_off > h.total_bytes
    {
        return Err(c"the reverse dependency offsets are invalid".as_ptr());
    }
    Ok(h)
}

unsafe fn decode_posting_raw(
    e: &RdepEntry,
    post_base: &[u8],
    cb: Option<SiftRdepSliceCb>,
    arg: *mut c_void,
) -> bool {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if e.enc == SIFT_RDEP_ENC_SINGLETON {
            if e.post_len != 0 {
                return false;
            }
            if let Some(f) = cb {
                f(arg, e.post_off);
            }
            return true;
        }
        if !range_within(
            u64::from(e.post_off),
            u64::from(e.post_len),
            post_base.len() as u64,
        ) || e.post_len == 0
        {
            return false;
        }
        let slice = &post_base[e.post_off as usize..e.post_off as usize + e.post_len as usize];
        let mut pos = 0usize;
        match e.enc {
            SIFT_RDEP_ENC_DELTA => {
                let Some(cnt) = varint_get(slice, &mut pos).filter(|&c| c > 0) else {
                    return false;
                };
                let mut prev = 0u64;
                for i in 0..cnt {
                    let Some(d) = varint_get(slice, &mut pos) else {
                        return false;
                    };
                    prev = if i == 0 { d } else { prev + 1 + d };
                    if prev > u64::from(u32::MAX) {
                        return false;
                    }
                    if let Some(f) = cb {
                        f(arg, prev as u32);
                    }
                }
                pos == slice.len()
            }
            SIFT_RDEP_ENC_RUNS => {
                let Some(nruns) = varint_get(slice, &mut pos).filter(|&c| c > 0) else {
                    return false;
                };
                let mut prev = 0u64;
                for r in 0..nruns {
                    let (Some(gap), Some(rlen_m1)) =
                        (varint_get(slice, &mut pos), varint_get(slice, &mut pos))
                    else {
                        return false;
                    };
                    let start = if r == 0 { gap } else { prev + 1 + gap };
                    let rlen = rlen_m1 + 1;
                    if start > u64::from(u32::MAX) || rlen > u64::from(u32::MAX) - start + 1 {
                        return false;
                    }
                    if let Some(f) = cb {
                        for q in 0..rlen {
                            f(arg, (start + q) as u32);
                        }
                    }
                    prev = start + rlen;
                }
                pos == slice.len()
            }
            SIFT_RDEP_ENC_BITMAP => {
                let (Some(base), Some(nbits)) = (
                    varint_get(slice, &mut pos),
                    varint_get(slice, &mut pos).filter(|&b| b > 0),
                ) else {
                    return false;
                };
                let nbytes = nbits.div_ceil(8);
                if (slice.len() - pos) as u64 != nbytes
                    || base > u64::from(u32::MAX)
                    || nbits > u64::from(u32::MAX) - base + 1
                {
                    return false;
                }
                if let Some(f) = cb {
                    for (bi, &byte) in slice[pos..].iter().enumerate() {
                        let mut v = byte;
                        while v != 0 {
                            let bit = u64::from(v.trailing_zeros());
                            let idx = (bi as u64) * 8 + bit;
                            if idx < nbits {
                                f(arg, (base + idx) as u32);
                            }
                            v &= v - 1;
                        }
                    }
                }
                true
            }
            _ => false,
        }
    }
}

/// # Safety
/// `data` holds `len` readable bytes when non-null.
pub unsafe fn sift_rdep_validate_header(data: *const c_void, len: u64) -> *const c_char {
    if data.is_null() {
        return c"the reverse dependency directory header is truncated".as_ptr();
    }
    // SAFETY: caller guarantees `data` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), len as usize) };
    match validate_header_slice(bytes) {
        Ok(_) => ptr::null(),
        Err(msg) => msg,
    }
}

/// # Safety
/// `data` holds `len` readable bytes when non-null.
pub unsafe fn sift_rdep_validate(data: *const c_void, len: u64) -> *const c_char {
    if data.is_null() {
        return c"the reverse dependency directory header is truncated".as_ptr();
    }
    // SAFETY: caller guarantees `data` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), len as usize) };
    let h = match validate_header_slice(bytes) {
        Ok(hdr) => hdr,
        Err(msg) => return msg,
    };
    let key_base = &bytes[h.key_data_off as usize..h.post_data_off as usize];
    let post_base = &bytes[h.post_data_off as usize..h.total_bytes as usize];
    let entries_off = h.entries_off as usize;
    let mut prev: Option<RdepEntry> = None;

    for i in 0..h.nentries as usize {
        let e = entry_at(bytes, entries_off, i);
        if e.enc > SIFT_RDEP_ENC_BITMAP {
            return c"a reverse dependency entry has an unknown encoding".as_ptr();
        }
        if e.key_len > 0
            && !range_within(
                u64::from(e.key_off),
                u64::from(e.key_len),
                key_base.len() as u64,
            )
        {
            return c"a reverse dependency canonical key lies outside the directory".as_ptr();
        }
        // SAFETY: `cb` is `None`, pure validation.
        if !unsafe { decode_posting_raw(&e, post_base, None, ptr::null_mut()) } {
            return c"a reverse dependency posting is malformed".as_ptr();
        }
        if let Some(p) = prev {
            let pk = &key_base[p.key_off as usize..p.key_off as usize + usize::from(p.key_len)];
            let ek = &key_base[e.key_off as usize..e.key_off as usize + usize::from(e.key_len)];
            let ord = cmp_rdep_tuple(
                (p.domain, p.binding_id, p.key_hash, p.key_len, pk),
                (e.domain, e.binding_id, e.key_hash, e.key_len, ek),
            );
            if ord != Ordering::Less {
                return c"the reverse dependency directory is not strictly sorted".as_ptr();
            }
        }
        prev = Some(e);
    }
    ptr::null()
}

/// # Safety
/// `arg` must point to a valid `SiftRdepBmCtx` whose `bm` has at least `ceil(limit / 8)` writable bytes.
pub unsafe extern "C" fn sift_rdep_mark_bm(arg: *mut c_void, slice_id: u32) {
    if arg.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `SiftRdepBmCtx`.
    let c = unsafe { &mut *arg.cast::<SiftRdepBmCtx>() };
    if slice_id < c.limit && !c.bm.is_null() {
        let mask = 1u8 << (slice_id & 7);
        // SAFETY: `slice_id < c.limit` implies `slice_id >> 3 < ceil(c.limit / 8)`.
        let byte = unsafe { &mut *c.bm.add((slice_id >> 3) as usize) };
        if (*byte & mask) == 0 {
            *byte |= mask;
            c.nset += 1;
        }
    }
}

/// # Safety
/// `data` holds `len` readable bytes; if `canon` is non-null it holds `canon_len` bytes.
pub unsafe fn sift_rdep_lookup_hash(
    data: *const c_void,
    len: u64,
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    canon: *const c_char,
    canon_len: u32,
    cb: Option<SiftRdepSliceCb>,
    arg: *mut c_void,
) -> bool {
    if data.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `data` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(data.cast::<u8>(), len as usize) };
    let Ok(h) = validate_header_slice(bytes) else {
        return false;
    };
    let entries_off = h.entries_off as usize;
    let key_base = &bytes[h.key_data_off as usize..h.post_data_off as usize];
    let post_base = &bytes[h.post_data_off as usize..h.total_bytes as usize];
    let canon_slice = if canon.is_null() {
        None
    } else {
        // SAFETY: caller guarantees `canon` holds `canon_len` readable bytes.
        Some(unsafe { slice::from_raw_parts(canon.cast::<u8>(), canon_len as usize) })
    };

    let mut lo = 0usize;
    let mut hi = h.nentries as usize;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let e = entry_at(bytes, entries_off, mid);
        if (e.domain, e.binding_id, e.key_hash) < (domain, binding_id, key_hash) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }

    let mut hit = false;
    for i in lo..h.nentries as usize {
        let e = entry_at(bytes, entries_off, i);
        if (e.domain, e.binding_id, e.key_hash) != (domain, binding_id, key_hash) {
            break;
        }
        if e.enc > SIFT_RDEP_ENC_BITMAP {
            continue;
        }
        if e.key_len > 0
            && !range_within(
                u64::from(e.key_off),
                u64::from(e.key_len),
                key_base.len() as u64,
            )
        {
            continue;
        }
        if let Some(want) = canon_slice {
            if usize::from(e.key_len) != want.len() {
                continue;
            }
            if !want.is_empty()
                && &key_base[e.key_off as usize..e.key_off as usize + want.len()] != want
            {
                continue;
            }
        }
        note_dep_posting_decoded();
        // SAFETY: caller-provided slice callback.
        if unsafe { decode_posting_raw(&e, post_base, cb, arg) } {
            hit = true;
        }
    }
    hit
}

/// # Safety
/// `data` holds `len` readable bytes.
pub unsafe fn sift_rdep_lookup_i64(
    data: *const c_void,
    len: u64,
    domain: u8,
    binding_id: u64,
    key: i64,
    cb: Option<SiftRdepSliceCb>,
    arg: *mut c_void,
) -> bool {
    // SAFETY: delegates to `sift_rdep_lookup_hash` with order-preserving `i64` key.
    unsafe {
        sift_rdep_lookup_hash(
            data,
            len,
            domain,
            binding_id,
            rdep_i64_key(key),
            ptr::null(),
            0,
            cb,
            arg,
        )
    }
}
