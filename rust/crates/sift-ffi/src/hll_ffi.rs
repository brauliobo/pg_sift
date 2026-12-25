//! C-ABI FFI exports for HyperLogLog (`src/col/hll.h`), replacing `src/col/hll.c`.
//!
//! Backed by `sift_sketches::hll` (wire format, validation, hashing, cardinality)
//! and `sift_simd::hll` (AVX2/AVX-512/NEON/scalar register merge, zero count,
//! and 6-bit packing).

use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLD_DERIVED;
use sift_abi::col::SIFT_COLK_SCALAR;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLT_DATE;
use sift_abi::col::SIFT_COLT_INT2;
use sift_abi::col::SIFT_COLT_INT4;
use sift_abi::col::SIFT_COLT_INT8;
use sift_abi::col::SIFT_COLT_TEXT;
use sift_abi::col::SIFT_COLT_TIMESTAMP;
use sift_abi::col::SIFT_COLT_TIMESTAMPTZ;
use sift_abi::col::SIFT_COLT_UUID;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_simd::hll::{hll_count_zeros, hll_merge_max, hll_merge_packed6, hll_pack_6bit};
use sift_sketches::hll::{
    HLL_DENSE_BLOB_LEN, HLL_DENSE_PAYLOAD_LEN, HLL_FORM_DENSE, HLL_FORM_LIST, HLL_HDR_LEN, HLL_M,
    HLL_P, HLL_SPARSE_LIMIT, HLL_TOP_RANK, Hll, estimate_from_rank_counts, hash_bytes, hash_i32,
    hash_i64,
};

use crate::c_host::{CAbiHost, sift_host_alloc, sift_host_free};

const LINEAR_CUTOVER: f64 = 3.5;

/// C-ABI mirror of `SiftHll` in `src/col/hll.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftHll {
    pub cxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub e: *mut u32,
    pub r: *mut u8,
}

/// C-ABI mirror of `SiftColDef` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftColDef {
    pub id: i16,
    pub parent: i16,
    pub kind: u8,
    pub store: u8,
    pub flags: u16,
    pub attno: i16,
    pub col_type: u8,
    pub path: *const c_char,
    pub scale: u8,
    pub lanes: u8,
    pub lane: u8,
    pub name: *const c_char,
}

/// C-ABI mirror of `SiftCPaggCol` in `src/col/api/leaf.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftCPaggCol {
    pub key: *const i64,
    pub nulls: *const u64,
    pub ovf: *const u64,
    pub n: u32,
    pub ready: bool,
    pub ranged: bool,
    pub lo: i64,
    pub hi: i64,
}

/// Leading C-ABI fields of `SiftCDict` in `src/col/api/predicate.h`.
#[repr(C)]
#[derive(Debug)]
pub struct SiftCDictHead {
    pub mcxt: *mut HostMemCtx,
    pub n: u32,
    pub cap: u32,
    pub off: *const u32,
    pub bytes: *const u8,
}

#[inline]
const fn pack_ent(reg: u32, rank: u32) -> u32 {
    (reg << 6) | rank
}

#[inline]
unsafe fn hll_alloc_in(
    cxt: *mut HostMemCtx,
    bytes: usize,
    align: usize,
    zero: bool,
) -> *mut c_void {
    let mut eb = SiftErrBuf::zeroed();
    // SAFETY: `sift_host_alloc` allocates in the caller's MemoryContext without longjmping.
    unsafe { sift_host_alloc(cxt, ptr::null_mut(), bytes, align, zero, &mut eb) }
}

unsafe fn compact(h: &mut SiftHll) {
    if h.n <= 1 || h.e.is_null() {
        return;
    }
    let len = h.n as usize;
    // SAFETY: `h.e` holds `h.n` initialized entries.
    let entries = unsafe { slice::from_raw_parts_mut(h.e, len) };
    entries.sort_unstable();
    let mut d = 0usize;
    for i in 0..len {
        if i + 1 < len && (entries[i + 1] >> 6) == (entries[i] >> 6) {
            continue;
        }
        entries[d] = entries[i];
        d += 1;
    }
    h.n = d as u32;
}

unsafe fn densify(h: &mut SiftHll) {
    if !h.r.is_null() {
        return;
    }
    // SAFETY: allocates `HLL_M` zeroed bytes in `h.cxt`.
    let r = unsafe { hll_alloc_in(h.cxt, HLL_M, 16, true).cast::<u8>() };
    if r.is_null() {
        return;
    }
    // SAFETY: `r` was just allocated for `HLL_M` zeroed bytes.
    let regs = unsafe { slice::from_raw_parts_mut(r, HLL_M) };
    if !h.e.is_null() && h.n > 0 {
        // SAFETY: `h.e` holds `h.n` initialized entries.
        let entries = unsafe { slice::from_raw_parts(h.e, h.n as usize) };
        for &ent in entries {
            let reg = (ent >> 6) as usize;
            let rank = (ent & 63) as u8;
            if reg < HLL_M && rank > regs[reg] {
                regs[reg] = rank;
            }
        }
    }
    if !h.e.is_null() {
        // SAFETY: `h.e` was allocated via `sift_host_alloc`.
        unsafe { sift_host_free(h.e.cast()) };
    }
    h.r = r;
    h.e = ptr::null_mut();
    h.n = 0;
    h.cap = 0;
}

unsafe fn put(h: &mut SiftHll, reg: u32, rank: u32) {
    if !h.r.is_null() {
        if (reg as usize) < HLL_M {
            // SAFETY: `h.r` points to `HLL_M` writable bytes and `reg < HLL_M`.
            let slot = unsafe { &mut *h.r.add(reg as usize) };
            let r8 = rank as u8;
            if r8 > *slot {
                *slot = r8;
            }
        }
        return;
    }
    if h.n == h.cap {
        if h.cap > 0 {
            // SAFETY: `h.e` holds `h.n` entries.
            unsafe { compact(h) };
        }
        if (h.n as usize) > HLL_SPARSE_LIMIT {
            // SAFETY: transitions `h` to dense representation.
            unsafe { densify(h) };
            if !h.r.is_null() && (reg as usize) < HLL_M {
                // SAFETY: `h.r` points to `HLL_M` writable bytes.
                let slot = unsafe { &mut *h.r.add(reg as usize) };
                let r8 = rank as u8;
                if r8 > *slot {
                    *slot = r8;
                }
            }
            return;
        }
        if h.n >= h.cap / 2 {
            let new_cap = if h.cap != 0 {
                (h.cap * 2).min((2 * HLL_SPARSE_LIMIT) as u32)
            } else {
                32
            };
            let bytes = (new_cap as usize) * core::mem::size_of::<u32>();
            // SAFETY: allocates `new_cap` u32 entries in `h.cxt`.
            let new_e = unsafe { hll_alloc_in(h.cxt, bytes, 8, false).cast::<u32>() };
            if new_e.is_null() {
                return;
            }
            if !h.e.is_null() && h.n > 0 {
                // SAFETY: `h.e` has `h.n <= new_cap` initialized u32s; `new_e` is disjoint.
                unsafe { ptr::copy_nonoverlapping(h.e, new_e, h.n as usize) };
            }
            if !h.e.is_null() {
                // SAFETY: `h.e` was allocated via `sift_host_alloc`.
                unsafe { sift_host_free(h.e.cast()) };
            }
            h.e = new_e;
            h.cap = new_cap;
        }
    }
    if !h.e.is_null() && h.n < h.cap {
        // SAFETY: `h.n < h.cap` so `h.e.add(h.n)` is within allocation.
        unsafe { *h.e.add(h.n as usize) = pack_ent(reg, rank) };
        h.n += 1;
    }
}

/// No-op: `sift_simd::hll` dispatches directly off `sift_simd::cpu_state()`.
#[unsafe(no_mangle)]
pub extern "C" fn sift_hll_simd_init() {}

/// Initializes an empty `SiftHll` bound to `cxt`.
///
/// # Safety
/// `h` must point to writable `SiftHll` storage.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_init(h: *mut SiftHll, cxt: *mut HostMemCtx) {
    if h.is_null() {
        return;
    }
    // SAFETY: caller guarantees `h` points to writable `SiftHll`.
    unsafe {
        ptr::write(
            h,
            SiftHll {
                cxt,
                n: 0,
                cap: 0,
                e: ptr::null_mut(),
                r: ptr::null_mut(),
            },
        );
    }
}

/// Inserts a 64-bit hash into `h`.
///
/// # Safety
/// `h` must be an initialized `SiftHll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_add(h: *mut SiftHll, hash: u64) {
    if h.is_null() {
        return;
    }
    let reg = (hash >> (64 - u32::from(HLL_P))) as u32;
    let w = hash << HLL_P;
    let rank = if w != 0 {
        w.leading_zeros() + 1
    } else {
        u32::from(HLL_TOP_RANK)
    };
    // SAFETY: caller guarantees `h` is initialized.
    unsafe { put(&mut *h, reg, rank) };
}

/// Merges `o` into `h`.
///
/// # Safety
/// `h` and `o` must be initialized `SiftHll` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_merge(h: *mut SiftHll, o: *const SiftHll) {
    if h.is_null() || o.is_null() {
        return;
    }
    // SAFETY: caller guarantees `h` and `o` are initialized.
    let dst = unsafe { &mut *h };
    // SAFETY: caller guarantees `o` is initialized.
    let src = unsafe { &*o };
    if !src.r.is_null() {
        // SAFETY: transitions `dst` to dense representation.
        unsafe { densify(dst) };
        if !dst.r.is_null() {
            // SAFETY: both dense buffers hold `HLL_M` bytes.
            let dst_regs = unsafe { slice::from_raw_parts_mut(dst.r, HLL_M) };
            // SAFETY: `src.r` holds `HLL_M` readable bytes.
            let src_regs = unsafe { slice::from_raw_parts(src.r, HLL_M) };
            hll_merge_max(dst_regs, src_regs);
        }
    } else if !src.e.is_null() && src.n > 0 {
        // SAFETY: `src.e` holds `src.n` initialized entries.
        let entries = unsafe { slice::from_raw_parts(src.e, src.n as usize) };
        for &ent in entries {
            // SAFETY: `dst` is valid.
            unsafe { put(dst, ent >> 6, ent & 63) };
        }
    }
}

/// Merges a validated wire-format HLL blob into `h`.
///
/// # Safety
/// `h` must be initialized and `blob` must have passed `sift_hll_check`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_merge_blob(h: *mut SiftHll, blob: *const u8) {
    if h.is_null() || blob.is_null() {
        return;
    }
    // SAFETY: caller guarantees `h` is initialized.
    let dst = unsafe { &mut *h };
    // SAFETY: valid HLL blob has at least `HLL_HDR_LEN` (8) readable bytes.
    let hdr = unsafe { slice::from_raw_parts(blob, HLL_HDR_LEN) };
    let n = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as usize;
    if hdr[0] == HLL_FORM_LIST {
        // SAFETY: checked list blob holds `n * 3` payload bytes after header.
        let payload = unsafe { slice::from_raw_parts(blob.add(HLL_HDR_LEN), n * 3) };
        for i in 0..n {
            let off = 3 * i;
            let ent = u32::from(payload[off])
                | (u32::from(payload[off + 1]) << 8)
                | (u32::from(payload[off + 2]) << 16);
            // SAFETY: `dst` is valid.
            unsafe { put(dst, ent >> 6, ent & 63) };
        }
        return;
    }
    // SAFETY: transitions `dst` to dense representation.
    unsafe { densify(dst) };
    if !dst.r.is_null() {
        // SAFETY: `dst.r` holds `HLL_M` writable bytes.
        let dst_regs = unsafe { slice::from_raw_parts_mut(dst.r, HLL_M) };
        // SAFETY: checked dense blob holds `HLL_DENSE_PAYLOAD_LEN` bytes after header.
        let payload =
            unsafe { slice::from_raw_parts(blob.add(HLL_HDR_LEN), HLL_DENSE_PAYLOAD_LEN) };
        hll_merge_packed6(dst_regs, payload);
    }
}

/// Estimates distinct cardinality, rounded (`0` for an empty sketch).
///
/// # Safety
/// `h` must be an initialized `SiftHll`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_estimate(h: *mut SiftHll) -> i64 {
    if h.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `h` is initialized.
    let h = unsafe { &mut *h };
    let m_f = HLL_M as f64;
    let mut cnt = [0u32; HLL_TOP_RANK as usize + 1];

    if !h.r.is_null() {
        // SAFETY: `h.r` holds `HLL_M` readable bytes.
        let regs = unsafe { slice::from_raw_parts(h.r, HLL_M) };
        let zeros = hll_count_zeros(regs);
        if zeros as usize == HLL_M {
            return 0;
        }
        if zeros > 0 {
            let lc = m_f * (m_f / f64::from(zeros)).ln();
            if lc <= LINEAR_CUTOVER * m_f {
                return lc.round() as i64;
            }
        }
        for &r in regs {
            let idx = (r as usize).min(HLL_TOP_RANK as usize);
            cnt[idx] += 1;
        }
    } else {
        if h.n > 1 {
            // SAFETY: `h.e` holds `h.n` entries.
            unsafe { compact(h) };
        }
        cnt[0] = (HLL_M as u32).saturating_sub(h.n);
        if !h.e.is_null() && h.n > 0 {
            // SAFETY: `h.e` holds `h.n` entries.
            let entries = unsafe { slice::from_raw_parts(h.e, h.n as usize) };
            for &ent in entries {
                let rank = ((ent & 63) as usize).min(HLL_TOP_RANK as usize);
                cnt[rank] += 1;
            }
        }
    }

    estimate_from_rank_counts(&cnt) as i64
}

/// Encodes `h` in canonical wire format into `out[..cap]`.
/// Returns bytes written (`0` if empty or `cap` insufficient).
///
/// # Safety
/// `h` must be initialized; `out` must point to `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_encode_buf(h: *mut SiftHll, out: *mut u8, cap: u32) -> u32 {
    if h.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `h` is initialized.
    let h = unsafe { &mut *h };
    if h.r.is_null() {
        if h.n > 1 {
            // SAFETY: `h.e` holds `h.n` entries.
            unsafe { compact(h) };
        }
        if (h.n as usize) > HLL_SPARSE_LIMIT {
            // SAFETY: transitions `h` to dense representation.
            unsafe { densify(h) };
        }
    }
    let n = if !h.r.is_null() {
        // SAFETY: `h.r` holds `HLL_M` readable bytes.
        let regs = unsafe { slice::from_raw_parts(h.r, HLL_M) };
        (HLL_M as u32) - hll_count_zeros(regs)
    } else {
        h.n
    };
    if n == 0 {
        return 0;
    }
    let is_list = (n as usize) <= HLL_SPARSE_LIMIT;
    let total = if is_list {
        HLL_HDR_LEN + 3 * (n as usize)
    } else {
        HLL_DENSE_BLOB_LEN
    };
    if (cap as usize) < total {
        return 0;
    }
    // SAFETY: caller guarantees `out` has `cap >= total` writable bytes.
    let dst = unsafe { slice::from_raw_parts_mut(out, total) };
    dst[0] = if is_list {
        HLL_FORM_LIST
    } else {
        HLL_FORM_DENSE
    };
    dst[1] = HLL_P;
    dst[2] = 0;
    dst[3] = 0;
    dst[4..8].copy_from_slice(&n.to_le_bytes());

    if is_list {
        let mut pos = HLL_HDR_LEN;
        if !h.r.is_null() {
            // SAFETY: `h.r` holds `HLL_M` readable bytes.
            let regs = unsafe { slice::from_raw_parts(h.r, HLL_M) };
            for (reg, &rank) in regs.iter().enumerate() {
                if rank != 0 {
                    let ent = pack_ent(reg as u32, u32::from(rank));
                    dst[pos] = ent as u8;
                    dst[pos + 1] = (ent >> 8) as u8;
                    dst[pos + 2] = (ent >> 16) as u8;
                    pos += 3;
                }
            }
        } else if !h.e.is_null() {
            // SAFETY: `h.e` holds `n` sorted unique entries.
            let entries = unsafe { slice::from_raw_parts(h.e, n as usize) };
            for &ent in entries {
                dst[pos] = ent as u8;
                dst[pos + 1] = (ent >> 8) as u8;
                dst[pos + 2] = (ent >> 16) as u8;
                pos += 3;
            }
        }
        return total as u32;
    }
    // SAFETY: `h.r` holds `HLL_M` readable bytes (ensured by `densify` above).
    let regs = unsafe { slice::from_raw_parts(h.r, HLL_M) };
    hll_pack_6bit(&mut dst[HLL_HDR_LEN..], regs);
    total as u32
}

/// Validates a wire-format HLL blob.
///
/// # Safety
/// When `len > 0`, `blob` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_check(blob: *const u8, len: u32) -> bool {
    if blob.is_null() || (len as usize) < HLL_HDR_LEN {
        return false;
    }
    // SAFETY: caller guarantees `blob` has `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(blob, len as usize) };
    Hll::check_blob(bytes).is_ok()
}

/// Hashes a 32-bit integer using the host's extended hash (seed 0).
#[unsafe(no_mangle)]
pub extern "C" fn sift_hll_hash_i32(v: i32) -> u64 {
    hash_i32(&CAbiHost, v)
}

/// Hashes a 64-bit integer with PG cross-type folding (seed 0).
#[unsafe(no_mangle)]
pub extern "C" fn sift_hll_hash_i64(v: i64) -> u64 {
    hash_i64(&CAbiHost, v)
}

/// Hashes `len` bytes at `p` using the host's extended hash (seed 0).
///
/// # Safety
/// When `len > 0`, `p` must point to `len` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_hash_bytes(p: *const c_void, len: c_int) -> u64 {
    if len <= 0 || p.is_null() {
        return hash_bytes(&CAbiHost, &[]);
    }
    // SAFETY: caller guarantees `p` holds `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(p.cast::<u8>(), len as usize) };
    hash_bytes(&CAbiHost, bytes)
}

/// Returns whether leaf `d` is eligible for an HLL sketch.
///
/// # Safety
/// `d` must point to a valid `SiftColDef` (and `d.path` must be a valid C string if non-null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_leaf_ok(_s: *const c_void, d: *const SiftColDef) -> bool {
    if d.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `d` is a valid `SiftColDef`.
    let def = unsafe { &*d };
    if def.kind != SIFT_COLK_SCALAR || def.parent >= 0 {
        return false;
    }
    let has_path = !def.path.is_null() && {
        // SAFETY: `def.path` is a NUL-terminated C string.
        unsafe { *def.path != 0 }
    };
    let has_kinds = def.store != SIFT_COLS_VAR
        && has_path
        && def.lane == 0
        && (def.flags & SIFT_COLD_DERIVED) == 0;
    match def.col_type {
        SIFT_COLT_INT2
        | SIFT_COLT_INT4
        | SIFT_COLT_INT8
        | SIFT_COLT_DATE
        | SIFT_COLT_TIMESTAMP
        | SIFT_COLT_TIMESTAMPTZ => def.store == SIFT_COLS_INT && !has_kinds,
        SIFT_COLT_TEXT | SIFT_COLT_UUID => def.store == SIFT_COLS_STR,
        _ => false,
    }
}

#[inline]
unsafe fn bits_any(bits: *const u64, n: u32) -> bool {
    if bits.is_null() || n == 0 {
        return false;
    }
    let nwords = (n as usize).div_ceil(64);
    // SAFETY: caller guarantees `bits` has at least `nwords` readable u64s.
    let words = unsafe { slice::from_raw_parts(bits, nwords) };
    words.iter().any(|&w| w != 0)
}

#[inline]
unsafe fn bit_test(bits: *const u64, i: u32) -> bool {
    if bits.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `bits` covers bit index `i`.
    let word = unsafe { *bits.add((i >> 6) as usize) };
    ((word >> (i & 63)) & 1) != 0
}

/// Builds and encodes the canonical wire HLL sketch for one unit column into `out[..cap]`.
/// Returns bytes written (`0` if not ready, overflowed, empty, or `cap` too small).
///
/// # Safety
/// `def`, `c`, and (for STR store) `dict` must point to valid C structs; `out` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_hll_build_buf(
    def: *const SiftColDef,
    c: *const SiftCPaggCol,
    dict: *const SiftCDictHead,
    out: *mut u8,
    cap: u32,
) -> u32 {
    if def.is_null() || c.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `def` and `c`.
    let def_ref = unsafe { &*def };
    // SAFETY: caller guarantees valid `c`.
    let col = unsafe { &*c };
    if !col.ready {
        return 0;
    }
    // SAFETY: `col.ovf` covers `col.n` bits when non-null.
    if unsafe { bits_any(col.ovf, col.n) } {
        return 0;
    }
    let wide = matches!(
        def_ref.col_type,
        SIFT_COLT_INT8 | SIFT_COLT_TIMESTAMP | SIFT_COLT_TIMESTAMPTZ
    );
    let mut hll = Hll::new();
    let n = col.n as usize;
    if n > 0 && !col.key.is_null() {
        // SAFETY: `col.key` holds `col.n` i64 keys.
        let keys = unsafe { slice::from_raw_parts(col.key, n) };
        if def_ref.store == SIFT_COLS_STR {
            if dict.is_null() {
                return 0;
            }
            // SAFETY: caller guarantees valid `dict` for STR column.
            let d = unsafe { &*dict };
            if d.off.is_null() || d.bytes.is_null() {
                return 0;
            }
            for (i, &k) in keys.iter().enumerate() {
                // SAFETY: `col.nulls` covers index `i` when non-null.
                if unsafe { bit_test(col.nulls, i as u32) } {
                    continue;
                }
                let code = k as usize;
                // SAFETY: `code < d.n`, so `d.off[code]` and `d.off[code + 1]` are valid.
                let (start, end) =
                    unsafe { (*d.off.add(code) as usize, *d.off.add(code + 1) as usize) };
                let slen = end.saturating_sub(start);
                // SAFETY: `d.bytes[start..start + slen]` is within dictionary buffer.
                let s = unsafe { slice::from_raw_parts(d.bytes.add(start), slen) };
                hll.add_hash(hash_bytes(&CAbiHost, s));
            }
        } else {
            for (i, &k) in keys.iter().enumerate() {
                // SAFETY: `col.nulls` covers index `i` when non-null.
                if unsafe { bit_test(col.nulls, i as u32) } {
                    continue;
                }
                let hash = if wide {
                    hash_i64(&CAbiHost, k)
                } else {
                    hash_i32(&CAbiHost, k as i32)
                };
                hll.add_hash(hash);
            }
        }
    }
    let Some(encoded) = hll.encode() else {
        return 0;
    };
    if encoded.len() > cap as usize {
        return 0;
    }
    // SAFETY: `out` has `cap >= encoded.len()` writable bytes.
    unsafe { ptr::copy_nonoverlapping(encoded.as_ptr(), out, encoded.len()) };
    encoded.len() as u32
}
