//! C-ABI FFI exports for Format 1 zone calculation & unit encoding (`src/col/f1/enc/enc.h`),
//! replacing `src/col/f1/enc/enc.c`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use core::slice;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::col::SIFT_COLTAG_JNULL;
use sift_abi::col::SIFT_COLTAG_MAX;
use sift_abi::col::SIFT_COLTAG_UNSURE;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_codec::{CcKind, CcPolicy, CcScan, CcScanSum, encode_chunk, encode_strs, f8_from_key};
use sift_host::SiftError;

use crate::am_table_ffi::f1_dict::{SiftCDictC, cdict_len, sift_cdict_find};
use crate::am_table_ffi::f1_dict_ser::{
    SiftCcPolicyC, SiftCcScanSumC, load_cenc_scan_hook, policy_from_c,
};
use crate::am_table_ffi::host_helpers::{si_append, si_len, si_pad};
use crate::c_host::CAbiHost;
use crate::ffi_guard;
use crate::flip2_f1::chunk::{bitmap_count, decode_chunk_i64_inner, decode_strs_inner};
use crate::flip2_f1::{
    COLK_MAGIC, COLK_TABFIRST, COLU_MAGIC, SIFT_COL_DICT_MAX_ENTRY, SIFT_COLC_KINDS,
    SIFT_COLC_NULLS, SIFT_COLC_OVF, SIFT_COLC_TAGS, SIFT_COLENC_CC, SIFT_COLENC_CONST,
    SIFT_COLENC_FOR, SIFT_COLENC_ISTR, SIFT_COLENC_PACK, SIFT_COLENC_STRS, SIFT_COLZ_CONST,
    SIFT_COLZ_INLINE, SIFT_COLZ_JNULL, SIFT_COLZ_NAN, SIFT_COLZ_NOSUM, SIFT_COLZ_OVERFLOW,
    SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES, SIFT_SCAN_INLINE, SiftCChunkC, SiftCValsC, SiftCZoneC,
    SiftColBatchC, bit_test, codec_paylen, codec_valid, str_prefix, tags_bytes, words_of,
};

#[inline]
fn pad_vec(out: &mut Vec<u8>, align: usize) {
    let rem = out.len() % align;
    if rem != 0 {
        out.resize(out.len() + (align - rem), 0);
    }
}

#[inline]
fn zone_jnull(kmask: u32) -> u32 {
    if ((kmask >> SIFT_COLTAG_JNULL) & 1) != 0 {
        SIFT_COLZ_JNULL
    } else {
        0
    }
}

fn zone_keys_inner(
    key: &[i64],
    nulls: *const u64,
    ovf: *const u64,
    n: u32,
    store: u8,
) -> SiftCZoneC {
    let mut z = SiftCZoneC {
        nvals: n,
        ..SiftCZoneC::default()
    };
    let mut mn = i64::MAX;
    let mut mx = i64::MIN;
    let mut carry = 0i64;
    let mut sum = 0u64;
    let mut nnull = 0u32;

    for (i, &k) in key.iter().take(n as usize).enumerate() {
        // SAFETY: caller guarantees `nulls` covers `n` bits when non-null.
        if unsafe { bit_test(nulls, i as u32) } {
            nnull += 1;
            continue;
        }
        mn = mn.min(k);
        mx = mx.max(k);
        if store == SIFT_COLS_INT || store == SIFT_COLS_VAR {
            let before = sum;
            sum = sum.wrapping_add(k as u64);
            carry += i64::from(sum < before) - i64::from(k < 0);
        } else if store == SIFT_COLS_STR {
            let b = (k & 255) as usize;
            z.set[b >> 6] |= 1u64 << (k & 63);
        } else {
            let d = f8_from_key(k);
            z.sum_f += d;
            if d.is_nan() {
                z.flags |= SIFT_COLZ_NAN;
            }
        }
    }
    z.nnull = nnull;
    if nnull < n {
        z.min = mn;
        z.max = mx;
        if mn == mx {
            z.flags |= SIFT_COLZ_CONST;
        }
    }
    let nosum = !((carry == 0 && (sum as i64) >= 0) || (carry == -1 && (sum as i64) < 0));
    z.sum_i = if nosum { 0 } else { sum as i64 };
    if nosum {
        z.flags |= SIFT_COLZ_NOSUM;
    }
    if !ovf.is_null() {
        let nw = words_of(n);
        // SAFETY: caller guarantees `ovf` has `nw` readable words.
        let os = unsafe { slice::from_raw_parts(ovf, nw) };
        if os.iter().any(|&w| w != 0) {
            z.flags |= SIFT_COLZ_OVERFLOW;
        }
    }
    z
}

/// Computes the Format 1 zone map from decoded keys (`sift_cchunk_zone_keys`).
///
/// # Safety
/// `key` must hold `n` elements when `n > 0`; `nulls`/`ovf` must cover `n` bits when non-null;
/// `z` must be writable.
pub unsafe extern "C" fn sift_cchunk_zone_keys(
    key: *const i64,
    nulls: *const u64,
    ovf: *const u64,
    n: u32,
    store: u32,
    z: *mut SiftCZoneC,
) {
    if z.is_null() {
        return;
    }
    // SAFETY: caller guarantees `key` has `n` readable i64s.
    let ks = unsafe { opt_slice(key, n as usize) };
    let out = zone_keys_inner(ks, nulls, ovf, n, store as u8);
    // SAFETY: `z` is writable.
    unsafe { *z = out };
}

fn istr_zone(nulls: *const u64, ovf: *const u64, n: u32, off: &[u32], bytes: &[u8]) -> SiftCZoneC {
    let mut z = SiftCZoneC {
        nvals: n,
        flags: SIFT_COLZ_INLINE,
        set: [u64::MAX; 4],
        ..SiftCZoneC::default()
    };
    let mut mn = i64::MAX;
    let mut mx = i64::MIN;
    for i in 0..(n as usize) {
        // SAFETY: `nulls` covers `n` bits when non-null.
        if unsafe { bit_test(nulls, i as u32) } {
            z.nnull += 1;
            continue;
        }
        let s0 = off[i] as usize;
        let s1 = off[i + 1] as usize;
        let k = str_prefix(&bytes[s0..s1]);
        mn = mn.min(k);
        mx = mx.max(k);
    }
    if z.nnull < n {
        z.min = mn;
        z.max = mx;
    }
    if !ovf.is_null() {
        let nw = words_of(n);
        // SAFETY: `ovf` has `nw` readable words.
        let os = unsafe { slice::from_raw_parts(ovf, nw) };
        if os.iter().any(|&w| w != 0) {
            z.flags |= SIFT_COLZ_OVERFLOW;
        }
    }
    z
}

/// Rust backend for `sift_cchunk_zone` (zero `longjmp` through Rust frames).
///
/// # Safety
/// `c` and `z` must be valid; `err` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cchunk_zone(
    c: *const SiftCChunkC,
    store: u32,
    z: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if c.is_null() || z.is_null() {
            return Ok(());
        }
        // SAFETY: caller guarantees valid `c`.
        let cr = unsafe { &*c };
        let mut out = if cr.enc == SIFT_COLENC_ISTR {
            let (off, bytes) = decode_strs_inner(cr)?;
            istr_zone(cr.nulls, cr.ovf, cr.n, &off, &bytes)
        } else {
            if cr.enc == SIFT_COLENC_CC {
                // SAFETY: `cr.payload` holds `cr.paylen` readable bytes.
                let pl = unsafe { slice::from_raw_parts(cr.payload, cr.paylen as usize) };
                let _cc = sift_codec::CcChunk::open_rows(pl, true, cr.n, &CAbiHost)?;
            }
            let mut keys = vec![0i64; cr.n as usize];
            decode_chunk_i64_inner(cr, &mut keys)?;
            zone_keys_inner(&keys, cr.nulls, cr.ovf, cr.n, store as u8)
        };
        out.flags |= zone_jnull(u32::from(cr.kmask));
        // SAFETY: `z` is writable.
        unsafe { *z = out };
        Ok(())
    })
}

fn codec_choose(span: u64, n: u32) -> (u8, u8) {
    let w = if span == 0 {
        0u8
    } else {
        (64 - span.leading_zeros()) as u8
    };
    let fw = if w <= 8 {
        8
    } else if w <= 16 {
        16
    } else if w <= 32 {
        32
    } else {
        64
    };
    if w == 0 {
        (SIFT_COLENC_CONST, 0)
    } else if codec_valid(SIFT_COLENC_PACK, w)
        && codec_paylen(SIFT_COLENC_PACK, w, n) < codec_paylen(SIFT_COLENC_FOR, fw, n)
    {
        (SIFT_COLENC_PACK, w)
    } else {
        (SIFT_COLENC_FOR, fw)
    }
}

fn put_codec_payload(out: &mut Vec<u8>, enc: u8, bits: u8, u: &[u64], n: u32) {
    if enc == SIFT_COLENC_FOR {
        for &val in &u[..n as usize] {
            match bits {
                8 => out.push(val as u8),
                16 => out.extend_from_slice(&(val as u16).to_le_bytes()),
                32 => out.extend_from_slice(&(val as u32).to_le_bytes()),
                _ => out.extend_from_slice(&val.to_le_bytes()),
            }
        }
    } else {
        let total_slots = words_of(n) * 64;
        let b = u32::from(bits);
        let mut s = 0usize;
        while s < total_slots {
            let mut acc = 0u64;
            let mut nb = 0u32;
            for j in 0..64usize {
                let i = s + j;
                let val = if i < (n as usize) { u[i] } else { 0 };
                acc |= val << nb;
                nb += b;
                if nb >= 32 {
                    out.extend_from_slice(&(acc as u32).to_le_bytes());
                    acc >>= 32;
                    nb -= 32;
                }
            }
            s += 64;
        }
    }
}

fn put_bitmap(out: &mut Vec<u8>, bits: *const u64, n: u32) {
    let nw = words_of(n);
    for w in 0..nw {
        let mut x = if !bits.is_null() {
            // SAFETY: `bits` holds `nw` readable words when non-null.
            unsafe { *bits.add(w) }
        } else {
            0
        };
        if w == (n / 64) as usize {
            x &= (1u64 << (n % 64)) - 1;
        }
        out.extend_from_slice(&x.to_le_bytes());
    }
}

fn put_tags(out: &mut Vec<u8>, vals: &SiftCValsC) {
    // SAFETY: `vals.ovf` covers `vals.n` bits when `SIFT_COLC_TAGS` is set.
    let nov = unsafe { bitmap_count(vals.ovf, vals.n) };
    let at = out.len();
    out.resize(at + tags_bytes(nov), 0);
    if vals.otag.is_null() || vals.ovf.is_null() {
        return;
    }
    let nw = words_of(vals.n);
    // SAFETY: `vals.ovf` has `nw` readable words.
    let ovf = unsafe { slice::from_raw_parts(vals.ovf, nw) };
    let mut k = 0usize;
    for (w, &word) in ovf.iter().enumerate() {
        let mut m = word;
        while m != 0 {
            let tz = m.trailing_zeros() as usize;
            // SAFETY: `w * 64 + tz < vals.n`.
            let tag = unsafe { *vals.otag.add(w * 64 + tz) };
            out[at + k / 2] |= tag << ((k % 2) * 4);
            k += 1;
            m &= m - 1;
        }
    }
}

fn kinds_mask(vals: &SiftCValsC) -> u32 {
    if vals.otag.is_null() || vals.n == 0 {
        return 0;
    }
    // SAFETY: `vals.otag` has `vals.n` readable bytes.
    let otag = unsafe { slice::from_raw_parts(vals.otag, vals.n as usize) };
    let mut mask = 0u32;
    for (i, &t) in otag.iter().enumerate() {
        // SAFETY: `vals.ovf` covers `vals.n` bits when non-null.
        if !unsafe { bit_test(vals.ovf, i as u32) } {
            mask |= 1u32 << t;
        }
    }
    mask & !(1u32 | (1u32 << SIFT_COLTAG_UNSURE))
}

fn put_kinds(out: &mut Vec<u8>, vals: &SiftCValsC, mask: u32) {
    out.extend_from_slice(&u64::from(mask).to_le_bytes());
    let nw = words_of(vals.n);
    let mut bits = vec![0u64; nw];
    // SAFETY: `vals.otag` is non-null when `mask != 0`.
    let otag = unsafe { slice::from_raw_parts(vals.otag, vals.n as usize) };
    for tag in 1..=SIFT_COLTAG_MAX {
        if ((mask >> tag) & 1) == 0 {
            continue;
        }
        bits.fill(0);
        for (i, &t) in otag.iter().enumerate() {
            // SAFETY: `vals.ovf` covers `vals.n` bits when non-null.
            if t == tag && !unsafe { bit_test(vals.ovf, i as u32) } {
                bits[i / 64] |= 1u64 << (i % 64);
            }
        }
        for &w in &bits {
            out.extend_from_slice(&w.to_le_bytes());
        }
    }
}

fn chunk_flags(z: &SiftCZoneC, tags: bool, kmask: u32) -> u8 {
    let ovf = (z.flags & SIFT_COLZ_OVERFLOW) != 0;
    (if z.nnull > 0 { SIFT_COLC_NULLS } else { 0 })
        | (if ovf { SIFT_COLC_OVF } else { 0 })
        | (if ovf && tags { SIFT_COLC_TAGS } else { 0 })
        | (if kmask != 0 { SIFT_COLC_KINDS } else { 0 })
}

fn chunk_emit_header(
    out: &mut Vec<u8>,
    enc: u8,
    bits: u8,
    flags: u8,
    n: u32,
    base: i64,
    vals: &SiftCValsC,
    kmask: u32,
) {
    let mut head = [enc, bits, flags, 0, 0, 0, 0, 0];
    head[4..8].copy_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&head);
    out.extend_from_slice(&base.to_le_bytes());
    if (flags & SIFT_COLC_NULLS) != 0 {
        put_bitmap(out, vals.nulls, n);
    }
    if (flags & SIFT_COLC_OVF) != 0 {
        put_bitmap(out, vals.ovf, n);
    }
    if (flags & SIFT_COLC_TAGS) != 0 {
        put_tags(out, vals);
    }
    if (flags & SIFT_COLC_KINDS) != 0 {
        put_kinds(out, vals, kmask);
    }
}

fn chunk_encode_vec(
    out: &mut Vec<u8>,
    store: u8,
    vals: &SiftCValsC,
    key: &[i64],
    pol: Option<CcPolicy>,
    tags: bool,
) -> Result<SiftCZoneC, SiftError> {
    let n = vals.n;
    let kmask = if tags { kinds_mask(vals) } else { 0 };
    let mut z = zone_keys_inner(key, vals.nulls, vals.ovf, n, store);
    z.flags |= zone_jnull(kmask);
    let flags = chunk_flags(&z, tags, kmask);
    let span = (z.max as u64).wrapping_sub(z.min as u64);
    let (mut enc, mut bits) = codec_choose(span, n);
    if pol.is_some() && enc != SIFT_COLENC_CONST {
        enc = SIFT_COLENC_CC;
        bits = 0;
    }
    if store == SIFT_COLS_VAR {
        enc = SIFT_COLENC_STRS;
        bits = 0;
    }
    let base = if enc == SIFT_COLENC_CC || enc == SIFT_COLENC_STRS {
        0
    } else {
        z.min
    };
    chunk_emit_header(out, enc, bits, flags, n, base, vals, kmask);
    if enc == SIFT_COLENC_STRS {
        let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
        let (voff, vb) = if n == 0 || vals.voff.is_null() {
            (&[0u32][..], &[][..])
        } else {
            // SAFETY: `vals.voff` has `n + 1` entries.
            let vo = unsafe { slice::from_raw_parts(vals.voff, (n as usize) + 1) };
            let vlen = vo[n as usize] as usize;
            // SAFETY: `vals.vb` holds `vlen` readable bytes.
            let bytes = unsafe { opt_slice(vals.vb.cast::<u8>(), vlen) };
            (vo, bytes)
        };
        encode_strs(out, voff, vb, &eff_pol, None, &CAbiHost)?;
    } else if enc == SIFT_COLENC_CC {
        let kind = if store == SIFT_COLS_F4 {
            CcKind::F4
        } else if store == SIFT_COLS_F8 {
            CcKind::F8
        } else {
            CcKind::Int
        };
        let nulls_opt = if vals.nulls.is_null() {
            None
        } else {
            // SAFETY: `vals.nulls` has `words_of(n)` readable words.
            Some(unsafe { slice::from_raw_parts(vals.nulls, words_of(n)) })
        };
        let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
        let _ = encode_chunk(
            out,
            kind,
            &key[..n as usize],
            nulls_opt,
            &eff_pol,
            &CAbiHost,
        )?;
    } else if enc != SIFT_COLENC_CONST {
        let mut u = vec![0u64; (n as usize).max(1)];
        for i in 0..(n as usize) {
            // SAFETY: `vals.nulls` covers `n` bits when non-null.
            u[i] = if unsafe { bit_test(vals.nulls, i as u32) } {
                0
            } else {
                (key[i] as u64).wrapping_sub(z.min as u64)
            };
        }
        put_codec_payload(out, enc, bits, &u, n);
    }
    pad_vec(out, 8);
    Ok(z)
}

fn chunk_encode_istr_vec(
    out: &mut Vec<u8>,
    v: &SiftCValsC,
    bd: &SiftCDictC,
    pol: Option<CcPolicy>,
    tags: bool,
    scan: &mut CcScan,
) -> Result<SiftCZoneC, SiftError> {
    let n = v.n as usize;
    let kmask = if tags { kinds_mask(v) } else { 0 };
    let mut off = Vec::with_capacity(n + 1);
    let mut bytes = Vec::new();
    off.push(0u32);
    // SAFETY: `v.key` holds `n` keys when `n > 0`.
    let vkeys = unsafe { opt_slice(v.key, n) };
    for (i, &k) in vkeys.iter().enumerate() {
        // SAFETY: `v.nulls` covers `n` bits when non-null.
        if !unsafe { bit_test(v.nulls, i as u32) } {
            let code = k as u32;
            // SAFETY: `bd.off` has `bd.n + 1` entries.
            let s0 = unsafe { *bd.off.add(code as usize) } as usize;
            // SAFETY: `bd.off` has `bd.n + 1` entries.
            let s1 = unsafe { *bd.off.add(code as usize + 1) } as usize;
            if s1 > s0 {
                // SAFETY: `bd.bytes[s0..s1]` is readable.
                bytes
                    .extend_from_slice(unsafe { slice::from_raw_parts(bd.bytes.add(s0), s1 - s0) });
            }
        }
        off.push(bytes.len() as u32);
    }
    let mut z = istr_zone(v.nulls, v.ovf, v.n, &off, &bytes);
    z.flags |= zone_jnull(kmask);
    chunk_emit_header(
        out,
        SIFT_COLENC_ISTR,
        0,
        chunk_flags(&z, tags, kmask),
        v.n,
        0,
        v,
        kmask,
    );
    let eff_pol = pol.unwrap_or_else(CcPolicy::auto);
    let mut pre = Vec::with_capacity(n);
    for i in 0..n {
        let s0 = off[i] as usize;
        let s1 = off[i + 1] as usize;
        pre.push(str_prefix(&bytes[s0..s1]));
    }
    let nulls_opt = if v.nulls.is_null() {
        None
    } else {
        // SAFETY: `v.nulls` has `words_of(v.n)` words.
        Some(unsafe { slice::from_raw_parts(v.nulls, words_of(v.n)) })
    };
    let mut pb = Vec::new();
    let _ = encode_chunk(&mut pb, CcKind::Int, &pre, nulls_opt, &eff_pol, &CAbiHost)?;
    out.extend_from_slice(&(pb.len() as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pb);
    encode_strs(out, &off, &bytes, &eff_pol, Some(scan), &CAbiHost)?;
    pad_vec(out, 8);
    Ok(z)
}

/// Checks whether STR leaf `col` in `b` must be stored inline (`sift_cbatch_str_inline`).
///
/// # Safety
/// `b` and `seg` must be valid; `col` must be a valid STR leaf index.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cbatch_str_inline(
    b: *const SiftColBatchC,
    col: c_int,
    seg: *mut SiftCDictC,
    maxbytes: usize,
) -> bool {
    if b.is_null() || seg.is_null() || col < 0 {
        return false;
    }
    // SAFETY: caller guarantees valid `b` and `seg`.
    let br = unsafe { &*b };
    // SAFETY: `col < schema.ncols`.
    let cv = unsafe { &*br.col.add(col as usize) };
    if cv.n == 0 {
        return false;
    }
    // SAFETY: `br.dict[col]` is valid for STR leaf.
    let bd = unsafe { &**br.dict.add(col as usize) };
    for c in 0..bd.n {
        // SAFETY: `c < bd.n` within `bd.off`.
        if unsafe { cdict_len(bd, c) } > SIFT_COL_DICT_MAX_ENTRY {
            return true;
        }
    }
    // SAFETY: `seg` is valid.
    let segr = unsafe { &*seg };
    if segr.nbytes + bd.nbytes <= maxbytes {
        return false;
    }
    let mut add = 0usize;
    for c in 0..bd.n {
        // SAFETY: `c < bd.n` within `bd.off`.
        let len = unsafe { cdict_len(bd, c) };
        // SAFETY: `bd.off[c]` is within `bd.bytes`.
        let s = unsafe { bd.bytes.add(*bd.off.add(c as usize) as usize) }.cast::<c_char>();
        // SAFETY: `seg` and `s[..len]` are valid.
        if unsafe { sift_cdict_find(seg, s, len) } < 0 {
            add += len as usize;
        }
    }
    segr.nbytes + add > maxbytes
}

fn put_packed_vec(out: &mut Vec<u8>, v: &[u32], bits: u32) {
    if v.is_empty() || bits == 0 {
        return;
    }
    let total = ((v.len() as u64) * u64::from(bits)).div_ceil(8) as usize;
    out.reserve(total);
    let mut acc = 0u64;
    let mut nb = 0u32;
    for &val in v {
        acc |= u64::from(val) << nb;
        nb += bits;
        if nb >= 32 {
            out.extend_from_slice(&(acc as u32).to_le_bytes());
            acc >>= 32;
            nb -= 32;
        }
    }
    while nb > 0 {
        out.push((acc & 0xFF) as u8);
        acc >>= 8;
        nb = nb.saturating_sub(8);
    }
}

fn unit_put_directory(out: &mut Vec<u8>, keys: &[u64], sb: u32) {
    let nrows = keys.len() as u32;
    let mut pagemask = [0u64; SIFT_PAGEMASK_WORDS];
    let mut rowstart = Vec::with_capacity(SIFT_SB_PAGES + 1);
    let mut maxoff = Vec::with_capacity(SIFT_SB_PAGES);
    let mut sparse = Vec::new();
    let mut r = 0usize;
    while r < keys.len() {
        let blk = (keys[r] >> 16) as u32;
        let page = (blk - sb * (SIFT_SB_PAGES as u32)) as usize;
        let mut j = r;
        while j < keys.len() && ((keys[j] >> 16) as u32) == blk {
            j += 1;
        }
        let mo = (keys[j - 1] & 0xFFFF) as u32;
        pagemask[page / 64] |= 1u64 << (page % 64);
        rowstart.push(r as u32);
        maxoff.push(mo as u16);
        if mo != (j - r) as u32 {
            let at = sparse.len();
            sparse.resize(at + mo.div_ceil(8) as usize, 0);
            for &key in &keys[r..j] {
                let bit = ((key & 0xFFFF) as usize) - 1;
                sparse[at + bit / 8] |= 1u8 << (bit % 8);
            }
        }
        r = j;
    }
    let np = maxoff.len() as u32;
    rowstart.push(nrows);
    out.extend_from_slice(&COLU_MAGIC.to_le_bytes());
    out.extend_from_slice(&nrows.to_le_bytes());
    out.extend_from_slice(&np.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    for &w in &pagemask {
        out.extend_from_slice(&w.to_le_bytes());
    }
    for &rs in &rowstart {
        out.extend_from_slice(&rs.to_le_bytes());
    }
    for &mo in &maxoff {
        out.extend_from_slice(&mo.to_le_bytes());
    }
    out.extend_from_slice(&sparse);
    pad_vec(out, 4);
}

#[inline]
fn bits_for(v: u32) -> u32 {
    if v == 0 { 0 } else { 32 - v.leading_zeros() }
}

fn unit_put_directory_keyed(out: &mut Vec<u8>, keys: &[u64], body: Option<&mut Vec<u8>>) {
    let nrows = keys.len();
    let mut delta = Vec::new();
    let mut cnt = Vec::new();
    let mut off = Vec::with_capacity(nrows);
    let mut blk0 = 0u32;
    let mut prev = 0u32;
    let mut r = 0usize;
    while r < nrows {
        let blk = (keys[r] >> 16) as u32;
        let mut j = r;
        while j < nrows && ((keys[j] >> 16) as u32) == blk {
            off.push(((keys[j] & 0xFFFF) as u32) - 1);
            j += 1;
        }
        if cnt.is_empty() {
            blk0 = blk;
        } else {
            delta.push(blk - prev - 1);
        }
        cnt.push((j - r - 1) as u32);
        prev = blk;
        r = j;
    }
    let np = cnt.len() as u32;
    let mx0 = delta.iter().copied().fold(0u32, |a, x| a | x);
    let mx1 = cnt.iter().copied().fold(0u32, |a, x| a | x);
    let mx2 = off.iter().copied().fold(0u32, |a, x| a | x);
    let w0 = bits_for(mx0);
    let w1 = bits_for(mx1);
    let w2 = bits_for(mx2);
    let tabfirst = body.is_some();
    let widths = w0 | (w1 << 8) | (w2 << 16) | (if tabfirst { COLK_TABFIRST } else { 0 });
    out.extend_from_slice(&COLK_MAGIC.to_le_bytes());
    out.extend_from_slice(&(nrows as u32).to_le_bytes());
    out.extend_from_slice(&np.to_le_bytes());
    out.extend_from_slice(&widths.to_le_bytes());
    out.extend_from_slice(&blk0.to_le_bytes());
    out.extend_from_slice(&prev.to_le_bytes());
    let dst = match body {
        Some(b) => b,
        None => out,
    };
    put_packed_vec(dst, &delta, w0);
    put_packed_vec(dst, &cnt, w1);
    put_packed_vec(dst, &off, w2);
    pad_vec(dst, 4);
}

/// Rust backend for `sift_cunit_encode` (caller pads `SIFT_COL_PAD` trailing bytes on `out`).
///
/// # Safety
/// `b` and `out` must be valid; optional arrays must match `b.schema.ncols` when non-null;
/// `start` must be writable; `err` null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_cunit_encode(
    b: *const SiftColBatchC,
    dictmap: *const *mut u32,
    inl: *const bool,
    pol: *const SiftCcPolicyC,
    tags: bool,
    tabfirst: bool,
    absent: *const bool,
    out: *mut c_void,
    start: *mut usize,
    zones: *mut SiftCZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        if b.is_null() || out.is_null() || start.is_null() {
            return Err(SiftError::InvalidParam {
                msg: "sift_rs_cunit_encode: null pointer".to_owned(),
            });
        }
        // SAFETY: caller guarantees valid `b` and `b.schema`.
        let br = unsafe { &*b };
        // SAFETY: `br.schema` is valid.
        let sr = unsafe { &*br.schema };
        let ncols = sr.ncols.max(0) as usize;
        // SAFETY: `br.keys` holds `br.nrows` keys.
        let bkeys = unsafe { opt_slice(br.keys, br.nrows as usize) };
        let mut buf = Vec::new();
        let mut body = Vec::new();
        if br.keyed {
            unit_put_directory_keyed(
                &mut buf,
                bkeys,
                if tabfirst { Some(&mut body) } else { None },
            );
        } else {
            unit_put_directory(&mut buf, bkeys, br.sb);
        }
        let tab = buf.len();
        buf.resize(tab + 2 * ncols * size_of::<u32>(), 0);
        if br.keyed && tabfirst {
            buf.extend_from_slice(&body);
        }
        // SAFETY: `sr.cols` has `ncols` entries.
        let cols = unsafe { slice::from_raw_parts(sr.cols, ncols) };
        let mut mapped = Vec::new();
        for (col, col_def) in cols.iter().enumerate() {
            // SAFETY: `br.col` has `ncols` entries.
            let v = unsafe { &*br.col.add(col) };
            // SAFETY: `absent` has `ncols` entries when non-null.
            let is_absent = !absent.is_null() && unsafe { *absent.add(col) };
            if is_absent {
                if !zones.is_null() {
                    // SAFETY: `zones` has `ncols` writable entries.
                    unsafe {
                        *zones.add(col) = SiftCZoneC {
                            nvals: v.n,
                            nnull: v.n,
                            ..SiftCZoneC::default()
                        };
                    }
                }
                continue;
            }
            // SAFETY: `inl` has `ncols` entries when non-null.
            let inline_str = !inl.is_null() && unsafe { *inl.add(col) } && v.n > 0;
            let dmap = if !dictmap.is_null() && !inline_str {
                // SAFETY: `dictmap` has `ncols` entries when non-null.
                unsafe { *dictmap.add(col) }
            } else {
                ptr::null_mut()
            };
            // SAFETY: `v.key` holds `v.n` entries.
            let vkeys = unsafe { opt_slice(v.key, v.n as usize) };
            let key_slice: &[i64] = if !dmap.is_null() {
                mapped.clear();
                mapped.resize(v.n as usize, 0);
                for i in 0..(v.n as usize) {
                    // SAFETY: `v.nulls` covers `v.n` bits when non-null.
                    let is_null = unsafe { bit_test(v.nulls, i as u32) };
                    mapped[i] = if is_null {
                        0
                    } else {
                        // SAFETY: `dmap` covers batch dict codes for `vkeys[i]`.
                        i64::from(unsafe { *dmap.add(vkeys[i] as usize) })
                    };
                }
                &mapped
            } else {
                vkeys
            };
            pad_vec(&mut buf, 8);
            let off = buf.len() as u32;
            let col_pol = if !pol.is_null() {
                // SAFETY: `pol` has `ncols` entries.
                Some(policy_from_c(unsafe { pol.add(col) }))
            } else {
                None
            };
            let zone = if inline_str {
                // SAFETY: `br.dict[col]` is valid for STR leaf.
                let bd = unsafe { &**br.dict.add(col) };
                let mut scan = CcScan::default();
                let z = chunk_encode_istr_vec(&mut buf, v, bd, col_pol, tags, &mut scan)?;
                let hook_opt = load_cenc_scan_hook();
                if scan.seen
                    && let Some(hook) = hook_opt
                {
                    let mut chosen = CcScanSum::default();
                    let mut kept = CcScanSum::default();
                    if scan.lz4 {
                        chosen.add(&scan);
                    } else {
                        kept.add(&scan);
                    }
                    let c_chosen = SiftCcScanSumC {
                        n: chosen.n,
                        raw: chosen.raw,
                        z: chosen.z,
                        l: chosen.l,
                    };
                    let c_kept = SiftCcScanSumC {
                        n: kept.n,
                        raw: kept.raw,
                        z: kept.z,
                        l: kept.l,
                    };
                    // SAFETY: `hook` is a valid C function pointer registered by the host.
                    unsafe { hook(col as c_int, SIFT_SCAN_INLINE, &c_chosen, &c_kept) };
                }
                z
            } else {
                chunk_encode_vec(&mut buf, col_def.store, v, key_slice, col_pol, tags)?
            };
            let clen = (buf.len() as u32) - off;
            let o_pos = tab + col * size_of::<u32>();
            let l_pos = tab + (ncols + col) * size_of::<u32>();
            buf[o_pos..o_pos + 4].copy_from_slice(&off.to_le_bytes());
            buf[l_pos..l_pos + 4].copy_from_slice(&clen.to_le_bytes());
            if !zones.is_null() {
                // SAFETY: `zones` has `ncols` writable entries.
                unsafe { *zones.add(col) = zone };
            }
        }
        // SAFETY: `out` is a valid `StringInfo`.
        unsafe { si_pad(out, 0, 8) };
        // SAFETY: `out` is a valid `StringInfo`; `start` is writable.
        let s_off = unsafe { si_len(out) }.max(0) as usize;
        // SAFETY: `start` is writable.
        unsafe { *start = s_off };
        // SAFETY: `out` is a valid `StringInfo`.
        let st = unsafe { si_append(out, &buf) };
        if !st.is_ok() {
            return Err(SiftError::Oom {
                msg: "failed to append encoded unit to StringInfo".to_owned(),
                hint: String::new(),
            });
        }
        Ok(())
    })
}
