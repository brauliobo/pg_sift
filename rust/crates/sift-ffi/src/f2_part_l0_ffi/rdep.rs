//! C-ABI FFI exports for Format 2.4 shared reverse dependency postings builder & varint helpers
//! (`src/col/f2/rdep.h`), replacing the write side of `src/col/f2/rdep.c` together with `rdep_read.rs`
//! and backed by `sift_f2_part::rdep`.

use core::cmp::Ordering;
use core::ffi::{c_char, c_void};
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_part::rdep::{
    RdepDirHdr, RdepEntry, SIFT_RDEP_ENC_BITMAP, SIFT_RDEP_ENC_DELTA, SIFT_RDEP_ENC_RUNS,
    SIFT_RDEP_ENC_SINGLETON, SIFT_RDEP_MAGIC, SIFT_RDEP_VERSION, encode_composite_key,
    rdep_i64_key, varint_get, varint_put,
};

use crate::c_host::sift_host_free;
use crate::f2_part_l0_ffi::{host_alloc_raw, host_grow_copy};

const RDEP_MAX_CANON_KEY: usize = u16::MAX as usize;
const RDEP_BITMAP_MAX_BITS: u32 = 1u32 << 24;

/// C-ABI mirror of `SiftRdepRec` in `src/col/f2/rdep.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftRdepRec {
    pub binding_id: u64,
    pub key_hash: u64,
    pub key_off: u32,
    pub slice_id: u32,
    pub key_len: u16,
    pub domain: u8,
    pub pad: u8,
}

/// C-ABI mirror of `SiftRdepBuilder` in `src/col/f2/rdep.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftRdepBuilder {
    pub cx: *mut HostMemCtx,
    pub recs: *mut SiftRdepRec,
    pub nrecs: u32,
    pub rcap: u32,
    pub keys: *mut c_char,
    pub keys_len: u64,
    pub keys_cap: u64,
    pub max_bytes: u64,
    pub overflow: bool,
}

#[inline]
const fn rup8_u64(n: u64) -> u64 {
    (n + 7) & !7
}

#[inline]
const fn varint_size(mut v: u64) -> u64 {
    let mut n = 1u64;
    while v >= 0x80 {
        v >>= 7;
        n += 1;
    }
    n
}

/// # Safety
/// `dst` must hold at least 10 writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_varint_put(dst: *mut u8, v: u64) -> u32 {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(35);
    if dst.is_null() {
        return 0;
    }
    let mut tmp = Vec::with_capacity(10);
    let n = varint_put(&mut tmp, v);
    // SAFETY: caller guarantees `dst` has room for up to 10 bytes.
    unsafe { ptr::copy_nonoverlapping(tmp.as_ptr(), dst, n) };
    n as u32
}

/// # Safety
/// `p` must point to a valid pointer into `[*p .. end)`; `out` must be a valid writable `u64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_varint_get(p: *mut *const u8, end: *const u8, out: *mut u64) -> bool {
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(36);
    if p.is_null() || end.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `*p <= end` within one allocation.
    let cur = unsafe { *p };
    if cur.is_null() || cur >= end {
        return false;
    }
    // SAFETY: `cur < end` in the same allocation.
    let avail = unsafe { end.offset_from(cur) as usize };
    // SAFETY: `cur` holds `avail` readable bytes.
    let buf = unsafe { slice::from_raw_parts(cur, avail) };
    let mut pos = 0usize;
    if let Some(v) = varint_get(buf, &mut pos) {
        // SAFETY: `pos <= avail`, so `cur.add(pos) <= end`; `out` is writable.
        unsafe {
            *p = cur.add(pos);
            *out = v;
        }
        true
    } else {
        let mut adv = 0usize;
        let mut shift = 0u32;
        while adv < avail && shift < 64 {
            let b = buf[adv];
            adv += 1;
            if (shift == 63 && b > 1) || (b & 0x80) == 0 {
                break;
            }
            shift += 7;
        }
        // SAFETY: `adv <= avail`.
        unsafe { *p = cur.add(adv) };
        false
    }
}

#[inline]
pub(crate) fn cmp_rdep_tuple(
    a: (u8, u64, u64, u16, &[u8]),
    b: (u8, u64, u64, u16, &[u8]),
) -> Ordering {
    a.0.cmp(&b.0)
        .then_with(|| a.1.cmp(&b.1))
        .then_with(|| a.2.cmp(&b.2))
        .then_with(|| a.3.cmp(&b.3))
        .then_with(|| {
            if a.3 > 0 {
                a.4.cmp(b.4)
            } else {
                Ordering::Equal
            }
        })
}

#[inline]
unsafe fn opt_c_bytes<'a>(p: *const c_char, len: u32) -> Option<&'a [u8]> {
    if p.is_null() {
        None
    } else {
        // SAFETY: caller guarantees non-null `p` holds `len` readable bytes.
        Some(unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) })
    }
}

/// # Safety
/// Non-null `p0`/`p1`/`p2` must hold `len0`/`len1`/`len2` readable bytes; `dst` must hold `dst_cap` writable bytes.
pub unsafe extern "C" fn sift_rdep_encode_composite(
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
    dst: *mut c_char,
    dst_cap: u32,
) -> u32 {
    if dst.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees each non-null pointer holds its declared byte length.
    let (s0, s1, s2) = unsafe {
        (
            opt_c_bytes(p0, len0),
            opt_c_bytes(p1, len1),
            opt_c_bytes(p2, len2),
        )
    };
    let Ok(encoded) = encode_composite_key(s0, s1, s2) else {
        return 0;
    };
    if encoded.len() > dst_cap as usize || encoded.len() > RDEP_MAX_CANON_KEY {
        return 0;
    }
    // SAFETY: `dst` has at least `dst_cap >= encoded.len()` writable bytes.
    unsafe { ptr::copy_nonoverlapping(encoded.as_ptr(), dst.cast::<u8>(), encoded.len()) };
    encoded.len() as u32
}

/// # Safety
/// `b` must point to a valid writable `SiftRdepBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_builder_init(
    b: *mut SiftRdepBuilder,
    cx: *mut HostMemCtx,
    max_bytes: u64,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    unsafe {
        *b = SiftRdepBuilder {
            cx,
            recs: ptr::null_mut(),
            nrecs: 0,
            rcap: 0,
            keys: ptr::null_mut(),
            keys_len: 0,
            keys_cap: 0,
            max_bytes,
            overflow: false,
        };
    }
}

/// # Safety
/// `b` must point to an initialized `SiftRdepBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_builder_free(b: *mut SiftRdepBuilder) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let builder = unsafe { &mut *b };
    if !builder.recs.is_null() {
        // SAFETY: `builder.recs` was allocated via `sift_host_alloc`.
        unsafe { sift_host_free(builder.recs.cast()) };
    }
    if !builder.keys.is_null() {
        // SAFETY: `builder.keys` was allocated via `sift_host_alloc`.
        unsafe { sift_host_free(builder.keys.cast()) };
    }
    *builder = SiftRdepBuilder {
        cx: ptr::null_mut(),
        recs: ptr::null_mut(),
        nrecs: 0,
        rcap: 0,
        keys: ptr::null_mut(),
        keys_len: 0,
        keys_cap: 0,
        max_bytes: 0,
        overflow: false,
    };
}

unsafe fn rdep_grow_recs(b: &mut SiftRdepBuilder) -> bool {
    if b.nrecs < b.rcap {
        return true;
    }
    let next = if b.rcap == 0 {
        64u32
    } else {
        b.rcap.saturating_mul(2)
    };
    let rec_sz = core::mem::size_of::<SiftRdepRec>() as u64;
    if b.max_bytes > 0 && u64::from(next) * rec_sz + b.keys_len > b.max_bytes {
        b.overflow = true;
        return false;
    }
    let old_bytes = (b.nrecs as usize) * core::mem::size_of::<SiftRdepRec>();
    let new_bytes = (next as usize) * core::mem::size_of::<SiftRdepRec>();
    // SAFETY: grows `b.recs` inside `b.cx` without longjmp.
    let new_ptr = unsafe { host_grow_copy(b.cx, b.recs.cast(), old_bytes, new_bytes, 8) };
    if new_ptr.is_null() {
        b.overflow = true;
        return false;
    }
    b.recs = new_ptr.cast::<SiftRdepRec>();
    b.rcap = next;
    true
}

/// # Safety
/// `b` must point to an initialized `SiftRdepBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_add_hash(
    b: *mut SiftRdepBuilder,
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    slice_id: u32,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let builder = unsafe { &mut *b };
    // SAFETY: ensures capacity for one more record.
    if builder.overflow || !unsafe { rdep_grow_recs(builder) } {
        return;
    }
    let idx = builder.nrecs as usize;
    builder.nrecs += 1;
    // SAFETY: `idx < builder.rcap` after `rdep_grow_recs`.
    unsafe {
        *builder.recs.add(idx) = SiftRdepRec {
            binding_id,
            key_hash,
            key_off: 0,
            slice_id,
            key_len: 0,
            domain,
            pad: 0,
        };
    }
}

/// # Safety
/// `b` must point to an initialized `SiftRdepBuilder`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_add_i64(
    b: *mut SiftRdepBuilder,
    domain: u8,
    binding_id: u64,
    key: i64,
    slice_id: u32,
) {
    // SAFETY: delegates to `sift_rdep_add_hash` with order-preserving unsigned key.
    unsafe { sift_rdep_add_hash(b, domain, binding_id, rdep_i64_key(key), slice_id) };
}

/// # Safety
/// `b` must be initialized; non-null `p0`/`p1`/`p2` must hold `len0`/`len1`/`len2` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_add_composite(
    b: *mut SiftRdepBuilder,
    domain: u8,
    binding_id: u64,
    key_hash: u64,
    p0: *const c_char,
    len0: u32,
    p1: *const c_char,
    len1: u32,
    p2: *const c_char,
    len2: u32,
    slice_id: u32,
) {
    if b.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `b`.
    let builder = unsafe { &mut *b };
    if builder.overflow {
        return;
    }
    let mut need = 12u64;
    if !p0.is_null() {
        need += u64::from(len0);
    }
    if !p1.is_null() {
        need += u64::from(len1);
    }
    if !p2.is_null() {
        need += u64::from(len2);
    }
    let rec_sz = core::mem::size_of::<SiftRdepRec>() as u64;
    if need > RDEP_MAX_CANON_KEY as u64
        || builder.keys_len + need > u64::from(u32::MAX)
        || (builder.max_bytes > 0
            && u64::from(builder.nrecs + 1) * rec_sz + builder.keys_len + need > builder.max_bytes)
    {
        builder.overflow = true;
        return;
    }
    // SAFETY: ensures capacity for one more record.
    if !unsafe { rdep_grow_recs(builder) } {
        return;
    }
    if builder.keys_len + need > builder.keys_cap {
        let mut next = if builder.keys_cap == 0 {
            256u64
        } else {
            builder.keys_cap * 2
        };
        while next < builder.keys_len + need {
            next *= 2;
        }
        // SAFETY: grows `builder.keys` inside `builder.cx` without longjmp.
        let new_keys = unsafe {
            host_grow_copy(
                builder.cx,
                builder.keys.cast(),
                builder.keys_len as usize,
                next as usize,
                8,
            )
        };
        if new_keys.is_null() {
            builder.overflow = true;
            return;
        }
        builder.keys = new_keys.cast::<c_char>();
        builder.keys_cap = next;
    }
    let off = builder.keys_len as u32;
    // SAFETY: `builder.keys + off` has at least `need` writable bytes.
    unsafe {
        let _ = sift_rdep_encode_composite(
            p0,
            len0,
            p1,
            len1,
            p2,
            len2,
            builder.keys.add(off as usize),
            need as u32,
        );
    }
    builder.keys_len += need;
    let idx = builder.nrecs as usize;
    builder.nrecs += 1;
    // SAFETY: `idx < builder.rcap`.
    unsafe {
        *builder.recs.add(idx) = SiftRdepRec {
            binding_id,
            key_hash,
            key_off: off,
            slice_id,
            key_len: need as u16,
            domain,
            pad: 0,
        };
    }
}

fn next_run(slices: &[u32], i_io: &mut usize) -> (u32, u32) {
    let mut i = *i_io;
    let start = slices[i];
    let mut end = start + 1;
    while i + 1 < slices.len() && slices[i + 1] == end {
        end += 1;
        i += 1;
    }
    *i_io = i + 1;
    (start, end)
}

fn encode_posting(slices: &[u32], entry: &mut RdepEntry, pbuf: &mut Vec<u8>) {
    let n = slices.len();
    if n == 1 {
        entry.enc = SIFT_RDEP_ENC_SINGLETON;
        entry.post_off = slices[0];
        entry.post_len = 0;
        return;
    }
    let mut delta_sz = varint_size(n as u64) + varint_size(u64::from(slices[0]));
    for i in 1..n {
        delta_sz += varint_size(u64::from(slices[i] - slices[i - 1] - 1));
    }
    let mut nruns = 0u32;
    let mut rbody = 0u64;
    let mut prev_end = 0u32;
    let mut i = 0usize;
    while i < n {
        let (start, end) = next_run(slices, &mut i);
        let gap = if nruns == 0 {
            start
        } else {
            start - prev_end - 1
        };
        rbody += varint_size(u64::from(gap)) + varint_size(u64::from(end - start - 1));
        prev_end = end;
        nruns += 1;
    }
    let runs_sz = varint_size(u64::from(nruns)) + rbody;

    let base = slices[0];
    let nbits = (slices[n - 1] - base) + 1;
    let nbytes = nbits.div_ceil(8);
    let bm_sz = varint_size(u64::from(base)) + varint_size(u64::from(nbits)) + u64::from(nbytes);

    let start_off = pbuf.len();
    entry.post_off = start_off as u32;
    crate::f2c_preagg_derived_ffi::f2c_phase_visit(35);
    if bm_sz <= delta_sz && bm_sz <= runs_sz && nbits <= RDEP_BITMAP_MAX_BITS {
        entry.enc = SIFT_RDEP_ENC_BITMAP;
        varint_put(pbuf, u64::from(base));
        varint_put(pbuf, u64::from(nbits));
        let bm_start = pbuf.len();
        pbuf.resize(bm_start + nbytes as usize, 0);
        for &s in slices {
            let bit = (s - base) as usize;
            pbuf[bm_start + (bit >> 3)] |= 1u8 << (bit & 7);
        }
        entry.post_len = bm_sz as u32;
    } else if runs_sz <= delta_sz {
        entry.enc = SIFT_RDEP_ENC_RUNS;
        varint_put(pbuf, u64::from(nruns));
        let mut prev = 0u32;
        let mut r = 0u32;
        let mut pos = 0usize;
        while pos < n {
            let (start, end) = next_run(slices, &mut pos);
            let gap = if r == 0 { start } else { start - prev - 1 };
            varint_put(pbuf, u64::from(gap));
            varint_put(pbuf, u64::from(end - start - 1));
            prev = end;
            r += 1;
        }
        entry.post_len = runs_sz as u32;
    } else {
        entry.enc = SIFT_RDEP_ENC_DELTA;
        varint_put(pbuf, n as u64);
        varint_put(pbuf, u64::from(slices[0]));
        for j in 1..n {
            varint_put(pbuf, u64::from(slices[j] - slices[j - 1] - 1));
        }
        entry.post_len = delta_sz as u32;
    }
}

/// # Safety
/// `b` must be initialized; `len_out` must be a valid writable `u64`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rdep_builder_finish(
    b: *mut SiftRdepBuilder,
    max_slice: u32,
    len_out: *mut u64,
) -> *mut c_void {
    if !len_out.is_null() {
        // SAFETY: caller guarantees `len_out` is writable.
        unsafe { *len_out = 0 };
    }
    if b.is_null() || len_out.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: caller guarantees valid `b`.
    let builder = unsafe { &mut *b };
    if builder.overflow || builder.nrecs == 0 || builder.recs.is_null() {
        return ptr::null_mut();
    }
    let keys_slice: &[u8] = {
        // SAFETY: `builder.keys` holds `builder.keys_len` readable bytes.
        unsafe { crate::guard::opt_slice(builder.keys.cast::<u8>(), builder.keys_len as usize) }
    };
    // SAFETY: `builder.recs` holds `builder.nrecs` writable `SiftRdepRec`s.
    let recs = unsafe { slice::from_raw_parts_mut(builder.recs, builder.nrecs as usize) };
    if recs.len() > 1 {
        recs.sort_unstable_by(|x, y| {
            let kx = &keys_slice[x.key_off as usize..x.key_off as usize + usize::from(x.key_len)];
            let ky = &keys_slice[y.key_off as usize..y.key_off as usize + usize::from(y.key_len)];
            cmp_rdep_tuple(
                (x.domain, x.binding_id, x.key_hash, x.key_len, kx),
                (y.domain, y.binding_id, y.key_hash, y.key_len, ky),
            )
            .then_with(|| x.slice_id.cmp(&y.slice_id))
        });
    }

    let mut entries: Vec<RdepEntry> = Vec::with_capacity(64);
    let mut kbuf: Vec<u8> = Vec::new();
    let mut pbuf: Vec<u8> = Vec::new();
    let mut slices: Vec<u32> = Vec::with_capacity(64);

    let mut i = 0usize;
    while i < recs.len() {
        let first = recs[i];
        let first_key = if first.key_len > 0 {
            &keys_slice[first.key_off as usize..first.key_off as usize + usize::from(first.key_len)]
        } else {
            &[]
        };
        slices.clear();
        while i < recs.len() {
            let cur = recs[i];
            let same = cur.domain == first.domain
                && cur.binding_id == first.binding_id
                && cur.key_hash == first.key_hash
                && cur.key_len == first.key_len
                && (cur.key_len == 0
                    || &keys_slice
                        [cur.key_off as usize..cur.key_off as usize + usize::from(cur.key_len)]
                        == first_key);
            if !same {
                break;
            }
            if slices.last().copied() != Some(cur.slice_id) {
                slices.push(cur.slice_id);
            }
            i += 1;
        }
        let mut e = RdepEntry {
            binding_id: first.binding_id,
            key_hash: first.key_hash,
            key_off: 0,
            key_len: first.key_len,
            domain: first.domain,
            enc: 0,
            post_off: 0,
            post_len: 0,
        };
        if first.key_len > 0 {
            if (kbuf.len() as u64) + u64::from(first.key_len) > u64::from(u32::MAX) {
                return ptr::null_mut();
            }
            e.key_off = kbuf.len() as u32;
            kbuf.extend_from_slice(first_key);
        }
        if (pbuf.len() as u64) > u64::from(u32::MAX) - 64 {
            return ptr::null_mut();
        }
        encode_posting(&slices, &mut e, &mut pbuf);
        entries.push(e);
    }

    let entries_off = RdepDirHdr::WIRE_SIZE as u64;
    let key_data_off = entries_off + (entries.len() as u64) * (RdepEntry::WIRE_SIZE as u64);
    let post_data_off = rup8_u64(key_data_off + (kbuf.len() as u64));
    let total = rup8_u64(post_data_off + (pbuf.len() as u64));
    if total > u64::from(u32::MAX) {
        return ptr::null_mut();
    }

    // SAFETY: allocates `total` zeroed bytes in host `CurrentMemoryContext` (matching C `palloc0`).
    let out_ptr = unsafe { host_alloc_raw(ptr::null_mut(), total as usize, 8, true) };
    if out_ptr.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `out_ptr` points to `total` writable bytes.
    let out = unsafe { slice::from_raw_parts_mut(out_ptr.cast::<u8>(), total as usize) };
    let hdr = RdepDirHdr {
        magic: SIFT_RDEP_MAGIC,
        version: SIFT_RDEP_VERSION,
        flags: 0,
        nentries: entries.len() as u32,
        max_slice,
        entries_off: entries_off as u32,
        key_data_off: key_data_off as u32,
        post_data_off: post_data_off as u32,
        total_bytes: total as u32,
    };
    hdr.encode(&mut out[..RdepDirHdr::WIRE_SIZE]);
    for (idx, ent) in entries.iter().enumerate() {
        let off = (entries_off as usize) + idx * RdepEntry::WIRE_SIZE;
        ent.encode(&mut out[off..off + RdepEntry::WIRE_SIZE]);
    }
    if !kbuf.is_empty() {
        out[key_data_off as usize..key_data_off as usize + kbuf.len()].copy_from_slice(&kbuf);
    }
    if !pbuf.is_empty() {
        out[post_data_off as usize..post_data_off as usize + pbuf.len()].copy_from_slice(&pbuf);
    }
    // SAFETY: caller guarantees `len_out` is writable.
    unsafe { *len_out = total };
    out_ptr
}
