//! C-ABI FFI exports for FSST static symbol table string compression (`src/col/fsst.h`),
//! replacing `src/col/fsst.c` and backed by `sift_codec::fsst::FsstTable`.

use core::ffi::c_char;
use core::ptr;
use core::slice;

use sift_codec::fsst::{
    FSST_BUCKETS, FSST_ESCAPE, FSST_MAX_SYMBOLS, FSST_SLACK, FSST_SYMBOL_BYTES, FsstTable,
};

const BUCKET_BITS: u32 = 9;

/// C-ABI mirror of `SiftFsstBucket` in `src/col/fsst.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftFsstBucket {
    pub prefix: u16,
    pub at: u8,
    pub n: u8,
}

/// C-ABI mirror of `SiftFsst` in `src/col/fsst.h`.
#[repr(C)]
#[derive(Clone, Debug)]
pub struct SiftFsst {
    pub nsym: u32,
    pub len: [u8; 256],
    pub sym: [[u8; FSST_SYMBOL_BYTES]; 256],
    pub mask: [u64; 256],
    pub single: [u8; 256],
    pub maxlen: [u8; 256],
    pub bucket: [SiftFsstBucket; FSST_BUCKETS],
    pub order: [u8; FSST_MAX_SYMBOLS],
}

#[inline]
fn bucket_hash(prefix: u32) -> usize {
    (prefix.wrapping_mul(0x9E37_79B1) >> (32 - BUCKET_BITS)) as usize
}

#[inline]
fn sym_prefix(t: &SiftFsst, code: usize) -> u32 {
    u32::from(t.sym[code][0]) | (u32::from(t.sym[code][1]) << 8)
}

fn set_symbol(t: &mut SiftFsst, code: usize, bytes: &[u8]) {
    t.sym[code] = [0u8; FSST_SYMBOL_BYTES];
    let l = bytes.len();
    t.sym[code][..l].copy_from_slice(bytes);
    t.len[code] = l as u8;
    t.mask[code] = if l == 8 {
        u64::MAX
    } else {
        (1u64 << (8 * l)) - 1
    };
}

fn bucket_idx_of(t: &mut SiftFsst, prefix: u32) -> usize {
    let mut h = bucket_hash(prefix);
    while t.bucket[h].n != 0 && u32::from(t.bucket[h].prefix) != prefix {
        h = (h + 1) & (FSST_BUCKETS - 1);
    }
    t.bucket[h].prefix = prefix as u16;
    h
}

fn index_table(t: &mut SiftFsst) {
    let mut fill = [0u8; FSST_BUCKETS];
    set_symbol(t, usize::from(FSST_ESCAPE), &[]);
    t.len[usize::from(FSST_ESCAPE)] = 1;
    t.single.fill(FSST_ESCAPE);
    t.maxlen.fill(1);
    t.bucket.fill(SiftFsstBucket::default());
    t.order.fill(0);

    let nsym = (t.nsym as usize).min(FSST_MAX_SYMBOLS);
    for c in 0..nsym {
        let b = usize::from(t.sym[c][0]);
        t.maxlen[b] = t.maxlen[b].max(t.len[c]);
        if t.len[c] > 1 {
            let prefix = sym_prefix(t, c);
            let bi = bucket_idx_of(t, prefix);
            t.bucket[bi].n += 1;
        } else if t.single[b] == FSST_ESCAPE {
            t.single[b] = c as u8;
        }
    }
    let mut at = 0u32;
    for bk in &mut t.bucket {
        bk.at = at as u8;
        at += u32::from(bk.n);
    }
    for c in 0..nsym {
        if t.len[c] == 1 {
            continue;
        }
        let prefix = sym_prefix(t, c);
        let bi = bucket_idx_of(t, prefix);
        let bk_at = usize::from(t.bucket[bi].at);
        let mut i = bk_at + usize::from(fill[bi]);
        fill[bi] += 1;
        while i > bk_at && t.len[usize::from(t.order[i - 1])] < t.len[c] {
            t.order[i] = t.order[i - 1];
            i -= 1;
        }
        t.order[i] = c as u8;
    }
}

fn write_rust_table_to_c(src: &FsstTable, dst: &mut SiftFsst) {
    dst.nsym = src.nsym() as u32;
    dst.len.fill(0);
    dst.sym.fill([0u8; FSST_SYMBOL_BYTES]);
    dst.mask.fill(0);
    for c in 0..src.nsym() {
        if let Some(bytes) = src.symbol(c as u8) {
            set_symbol(dst, c, bytes);
        }
    }
    index_table(dst);
}

#[inline]
fn load_le_bytes(s: &[u8]) -> u64 {
    if s.len() >= 8 {
        u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]])
    } else {
        let mut buf = [0u8; 8];
        buf[..s.len()].copy_from_slice(s);
        u64::from_le_bytes(buf)
    }
}

#[inline]
fn longest_code(t: &SiftFsst, w: u64, n: usize) -> u8 {
    if n < 2 {
        return t.single[(w & 0xFF) as usize];
    }
    let prefix = (w & 0xFFFF) as u32;
    let mut h = bucket_hash(prefix);
    while t.bucket[h].n != 0 {
        let bk = t.bucket[h];
        if u32::from(bk.prefix) == prefix {
            let start = usize::from(bk.at);
            let end = start + usize::from(bk.n);
            for &code in &t.order[start..end] {
                let ci = usize::from(code);
                if usize::from(t.len[ci]) <= n {
                    let sym_w = u64::from_le_bytes(t.sym[ci]);
                    if ((w ^ sym_w) & t.mask[ci]) == 0 {
                        return code;
                    }
                }
            }
            break;
        }
        h = (h + 1) & (FSST_BUCKETS - 1);
    }
    t.single[(w & 0xFF) as usize]
}

/// # Safety
/// `t` must point to writable `SiftFsst`; `p` and `len` must hold `n` valid entries when `n > 0`;
/// `permille` is either null or valid writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_train(
    t: *mut SiftFsst,
    p: *const *const c_char,
    len: *const u32,
    n: u32,
    permille: *mut u32,
) {
    if t.is_null() {
        return;
    }
    let mut strings: Vec<&[u8]> = Vec::with_capacity(n as usize);
    if n > 0 && !p.is_null() && !len.is_null() {
        // SAFETY: caller guarantees `p` and `len` hold `n` entries.
        let ptrs = unsafe { slice::from_raw_parts(p, n as usize) };
        // SAFETY: caller guarantees `len` holds `n` entries.
        let lens = unsafe { slice::from_raw_parts(len, n as usize) };
        for (&sp, &sl) in ptrs.iter().zip(lens.iter()) {
            if sl == 0 || sp.is_null() {
                strings.push(&[]);
            } else {
                // SAFETY: caller guarantees `sp` is valid for `sl` readable bytes.
                strings.push(unsafe { slice::from_raw_parts(sp.cast::<u8>(), sl as usize) });
            }
        }
    }
    let (table, pm) = FsstTable::train(&strings);
    // SAFETY: `t` is valid writable `SiftFsst` storage.
    unsafe { write_rust_table_to_c(&table, &mut *t) };
    if !permille.is_null() {
        // SAFETY: `permille` is valid writable `u32`.
        unsafe { *permille = pm };
    }
}

#[inline]
unsafe fn put_code(tbl: &SiftFsst, bytes: &[u8], i: usize, out: *mut u8, o: &mut usize) -> usize {
    let code = longest_code(tbl, load_le_bytes(&bytes[i..]), bytes.len() - i);
    // SAFETY: caller guarantees `out` has room for `2 * bytes.len()` bytes.
    unsafe {
        *out.add(*o) = code;
        if code == FSST_ESCAPE {
            *out.add(*o + 1) = bytes[i];
            *o += 2;
        } else {
            *o += 1;
        }
    }
    usize::from(tbl.len[usize::from(code)])
}

/// # Safety
/// `t` must be initialized; `s` must be valid for `len` bytes; `out` must hold `2 * len` bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode(
    t: *const SiftFsst,
    s: *const c_char,
    len: u32,
    out: *mut u8,
) -> u32 {
    if t.is_null() || out.is_null() || len == 0 || s.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `t` is initialized and `s` has `len` readable bytes.
    let tbl = unsafe { &*t };
    // SAFETY: caller guarantees `s` has `len` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(s.cast::<u8>(), len as usize) };
    let (mut i, mut o) = (0usize, 0usize);
    while i < bytes.len() {
        // SAFETY: `out` has room for `2 * len` bytes.
        i += unsafe { put_code(tbl, bytes, i, out, &mut o) };
    }
    o as u32
}

/// # Safety
/// `t` must be initialized; `prefix` valid for `plen` bytes; `out` holds `2 * plen` bytes;
/// `raw_len` must be valid writable `u32`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode_safe_prefix(
    t: *const SiftFsst,
    prefix: *const c_char,
    plen: u32,
    out: *mut u8,
    raw_len: *mut u32,
) -> u32 {
    if !raw_len.is_null() {
        // SAFETY: `raw_len` is valid writable u32.
        unsafe { *raw_len = 0 };
    }
    if t.is_null() || out.is_null() || plen == 0 || prefix.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees `t` is initialized.
    let tbl = unsafe { &*t };
    // SAFETY: caller guarantees `prefix` holds `plen` readable bytes.
    let bytes = unsafe { slice::from_raw_parts(prefix.cast::<u8>(), plen as usize) };
    let n = bytes.len();
    let (mut i, mut o) = (0usize, 0usize);
    while i < n && i + usize::from(tbl.maxlen[usize::from(bytes[i])]) <= n {
        // SAFETY: `out` has room for `2 * plen` bytes.
        i += unsafe { put_code(tbl, bytes, i, out, &mut o) };
    }
    if !raw_len.is_null() {
        // SAFETY: `raw_len` is valid writable u32.
        unsafe { *raw_len = i as u32 };
    }
    o as u32
}

/// Serializes `t` to its 8-byte-padded wire form into `out[..cap]`, returning bytes written
/// (0 if `cap` is too small). Used by the inline `sift_fsst_put_table` wrapper in `src/col/fsst.h`.
///
/// # Safety
/// `t` must be initialized; `out` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_encode_table(t: *const SiftFsst, out: *mut u8, cap: u32) -> u32 {
    if t.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid initialized `t`.
    let tbl = unsafe { &*t };
    let nsym = (tbl.nsym as usize).min(FSST_MAX_SYMBOLS);
    let mut raw_len = 4 + nsym;
    for c in 0..nsym {
        raw_len += usize::from(tbl.len[c]);
    }
    let padded = (raw_len + 7) & !7;
    if (cap as usize) < padded {
        return 0;
    }
    // SAFETY: `out` holds `cap >= padded` writable bytes.
    let buf = unsafe { slice::from_raw_parts_mut(out, padded) };
    buf[0..4].copy_from_slice(&(nsym as u32).to_le_bytes());
    buf[4..4 + nsym].copy_from_slice(&tbl.len[..nsym]);
    let mut at = 4 + nsym;
    for c in 0..nsym {
        let l = usize::from(tbl.len[c]);
        buf[at..at + l].copy_from_slice(&tbl.sym[c][..l]);
        at += l;
    }
    buf[at..padded].fill(0);
    padded as u32
}

/// # Safety
/// `t` must point to writable `SiftFsst`; `p` must hold `avail` readable bytes when `avail > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_read_table(t: *mut SiftFsst, p: *const u8, avail: u32) -> u32 {
    if t.is_null() || p.is_null() || avail < 4 {
        return 0;
    }
    // SAFETY: caller guarantees `p` holds `avail` readable bytes.
    let src = unsafe { slice::from_raw_parts(p, avail as usize) };
    let Ok((table, consumed)) = FsstTable::read_table(src) else {
        return 0;
    };
    // SAFETY: `t` is valid writable `SiftFsst` storage.
    unsafe { write_rust_table_to_c(&table, &mut *t) };
    consumed as u32
}

#[inline]
unsafe fn decode_run(t: &SiftFsst, mut inp: *const u8, end: *const u8, outp: &mut *mut u8) -> bool {
    let mut out = *outp;
    // SAFETY: caller guarantees `inp..end` is readable and `out` has room for
    // `8 * (end - inp) + FSST_SLACK` bytes.
    unsafe {
        while inp < end {
            let code = usize::from(*inp);
            if inp.add(1) < end && code != usize::from(FSST_ESCAPE) && *inp.add(1) != FSST_ESCAPE {
                let next = usize::from(*inp.add(1));
                let first = usize::from(t.len[code]);
                ptr::copy_nonoverlapping(t.sym[code].as_ptr(), out, FSST_SYMBOL_BYTES);
                ptr::copy_nonoverlapping(t.sym[next].as_ptr(), out.add(first), FSST_SYMBOL_BYTES);
                out = out.add(first + usize::from(t.len[next]));
                inp = inp.add(2);
                continue;
            }
            ptr::copy_nonoverlapping(t.sym[code].as_ptr(), out, FSST_SYMBOL_BYTES);
            if code == usize::from(FSST_ESCAPE) {
                if inp.add(1) >= end {
                    return false;
                }
                *out |= *inp.add(1);
                inp = inp.add(2);
            } else {
                inp = inp.add(1);
            }
            out = out.add(usize::from(t.len[code]));
        }
    }
    *outp = out;
    true
}

#[inline]
unsafe fn decode_checked(
    t: &SiftFsst,
    mut inp: *const u8,
    end: *const u8,
    out_base: *mut u8,
    cap: u64,
    outp: &mut *mut u8,
) -> bool {
    let mut o = *outp;
    // SAFETY: caller guarantees `inp..end` is readable and `out_base..out_base+cap` is writable.
    unsafe {
        while inp < end {
            let code = usize::from(*inp);
            let l = usize::from(t.len[code]);
            let esc = code == usize::from(FSST_ESCAPE);
            let pos = o.offset_from(out_base) as u64;
            if pos + (l as u64) + (FSST_SLACK as u64) > cap || (esc && inp.add(1) >= end) {
                return false;
            }
            ptr::copy_nonoverlapping(t.sym[code].as_ptr(), o, FSST_SYMBOL_BYTES);
            if esc {
                *o |= *inp.add(1);
                inp = inp.add(2);
            } else {
                inp = inp.add(1);
            }
            o = o.add(l);
        }
    }
    *outp = o;
    true
}

/// # Safety
/// `t` must be initialized; `inp` valid for `inlen` bytes; `out` must hold
/// `8 * inlen + SIFT_FSST_SLACK` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_decode(
    t: *const SiftFsst,
    inp: *const u8,
    inlen: u32,
    out: *mut u8,
) -> u32 {
    if t.is_null() || (inlen > 0 && (inp.is_null() || out.is_null())) {
        return u32::MAX;
    }
    if inlen == 0 {
        return 0;
    }
    let mut o = out;
    // SAFETY: caller guarantees `t` is valid, `inp` has `inlen` bytes, and `out` has sufficient slack.
    let ok = unsafe { decode_run(&*t, inp, inp.add(inlen as usize), &mut o) };
    if !ok {
        return u32::MAX;
    }
    // SAFETY: `o >= out` within the same output allocation.
    unsafe { o.offset_from(out) as u32 }
}

/// # Safety
/// `t` must be initialized; `off` and `outoff` must hold `n + 1` entries;
/// `enc` must cover `off[0..=n]`; `out` must hold `cap` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fsst_decode_strs(
    t: *const SiftFsst,
    enc: *const u8,
    off: *const u32,
    n: u32,
    out: *mut u8,
    cap: u64,
    outoff: *mut u32,
) -> bool {
    if t.is_null() || off.is_null() || outoff.is_null() {
        return false;
    }
    // SAFETY: `outoff` has at least `n + 1 >= 1` writable entries.
    unsafe { *outoff = 0 };
    if n == 0 {
        return true;
    }
    if enc.is_null() || out.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `t` is initialized and `off` has `n + 1` readable entries.
    let tbl = unsafe { &*t };
    // SAFETY: caller guarantees `off` has `n + 1` readable entries.
    let offs = unsafe { slice::from_raw_parts(off, n as usize + 1) };
    let mut o = out;
    for i in 0..n as usize {
        let s = offs[i];
        let e = offs[i + 1];
        if e < s {
            return false;
        }
        // SAFETY: `enc` covers `[s, e)`; `o` lies within `out..out+cap`.
        let (inp, end, pos) = unsafe {
            (
                enc.add(s as usize),
                enc.add(e as usize),
                o.offset_from(out) as u64,
            )
        };
        let room = pos + 8u64 * u64::from(e - s) + (FSST_SLACK as u64) <= cap;
        // SAFETY: when `room`, `decode_run` stays within `cap`; otherwise `decode_checked` checks each code.
        let ok = unsafe {
            if room {
                decode_run(tbl, inp, end, &mut o)
            } else {
                decode_checked(tbl, inp, end, out, cap, &mut o)
            }
        };
        if !ok {
            return false;
        }
        // SAFETY: `outoff` has `n + 1` writable entries; `o >= out`.
        unsafe { *outoff.add(i + 1) = o.offset_from(out) as u32 };
    }
    true
}
