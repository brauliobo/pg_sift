//! C-ABI FFI exports for Format 1 string dictionary serialization, block/tsig/hash
//! encoding, and wire parsing (`src/col/f1/enc/enc.h`), replacing
//! `src/col/f1/dict/{serialize.c,parse.c}`. Backed by `sift-codec` and `sift-f1-store`.

use crate::guard::opt_slice;
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_CC_ALG_LZ4;
use sift_abi::format::SIFT_CC_ALG_ZSTD;

use sift_abi::SiftErrBuf;
use sift_codec::{CcAlg, CcMode, CcPolicy, CcScan, encode_strs, scan_lz4};
use sift_col_api::format::SIFT_COL_DICT_MAX_ENTRY;

use crate::c_host::{
    CAbiHost, sift_host_colz_available, sift_host_colz_bound, sift_host_hash_bytes_ext,
    sift_host_lz4_compress, sift_host_zstd_compress,
};
use crate::table_core::col::dict::{SiftCDictC, cdict_len};
use crate::table_core::col::dict_order::cdict_sort;
use crate::table_core::host_helpers::si_append;

pub(crate) const DICT_PLAIN: u32 = 0;
pub(crate) const DICT_STRS: u32 = 1;
pub(crate) const DICT_LOOKUP: u32 = 2;
pub(crate) const DICT_BLOCKS: u32 = 3;
pub(crate) const DICT_LOOKUP_COUNT: u32 = 4;
pub(crate) const DICT_HASHED: u32 = 0x10;
pub(crate) const DICT_PERM_PACKED: u32 = 0x20;
pub(crate) const DICT_FLAGS: u32 = DICT_HASHED | DICT_PERM_PACKED;
pub(crate) const DICT_HEAD: usize = 8;
pub(crate) const DICT_HEAD_LOOKUP: usize = 16;
pub(crate) const DICT_BLOCK: usize = 64;
pub(crate) const DICT_BLOCK_RAW_MAX: usize = DICT_BLOCK * (SIFT_COL_DICT_MAX_ENTRY + 1);
pub(crate) const DICT_BLOCK_HEAD: usize = 4;
pub(crate) const DICT_TSIG_MAGIC: u32 = 0x4749_5354;
pub(crate) const DICT_TSIG_LO_LG: u32 = 8;
pub(crate) const DICT_TSIG_HI_LG: u32 = 14;
const BLOCKS_SAMPLE: usize = 16;
const COMPACT_SAMPLE: usize = 1 << 20;
const SIFT_CC_MIN_WRAP: usize = 128;
const SIFT_CC_MAXROWS: u32 = 1 << 24;
const SIFT_SCAN_DICT: c_int = 1;

/// C-ABI mirror of `SiftCcPolicy` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcPolicyC {
    pub mode: u8,
    pub alg: u8,
    pub level: u8,
    pub explicit_encs: u8,
    pub encs: u16,
    pub fast_decode: u8,
}

/// C-ABI mirror of `SiftCcScanSum` in `src/col/codec/codec.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct SiftCcScanSumC {
    pub n: u64,
    pub raw: f64,
    pub z: f64,
    pub l: f64,
}

/// Scan-choice telemetry callback type (`sift_cenc_scan_hook` in `src/col/f1/enc/enc.h`).
pub type SiftCencScanHook = unsafe extern "C" fn(
    leaf: c_int,
    kind: c_int,
    chosen: *const SiftCcScanSumC,
    kept: *const SiftCcScanSumC,
);

/// Global scan-choice telemetry hook shared with `src/col/f1/enc/enc.c` & `build/publish.c`.
#[unsafe(no_mangle)]
pub static sift_cenc_scan_hook: core::sync::atomic::AtomicPtr<core::ffi::c_void> =
    core::sync::atomic::AtomicPtr::new(core::ptr::null_mut());

/// Loads `sift_cenc_scan_hook` atomically as a typed C callback.
#[inline]
pub(crate) fn load_cenc_scan_hook() -> Option<SiftCencScanHook> {
    // SAFETY: `sift_cenc_scan_hook` is written only by C `pg_build_ext.c` with NULL or a valid `SiftCencScanHook`.
    unsafe { crate::table_core::common::load_atomic_fn_ptr(&sift_cenc_scan_hook) }
}

pub(crate) fn policy_from_c(pol: *const SiftCcPolicyC) -> CcPolicy {
    if pol.is_null() {
        return CcPolicy {
            mode: CcMode::None,
            ..CcPolicy::default()
        };
    }
    // SAFETY: caller guarantees valid `pol`.
    let p = unsafe { *pol };
    let mode = match p.mode {
        1 => CcMode::None,
        2 => CcMode::Layer,
        _ => CcMode::Auto,
    };
    let alg = match p.alg {
        0 => CcAlg::None,
        1 => CcAlg::Lz4,
        2 => CcAlg::Zstd,
        _ => CcAlg::Auto,
    };
    CcPolicy {
        mode,
        alg,
        level: p.level,
        explicit_encs: p.explicit_encs != 0,
        encs: p.encs,
        fast_decode: p.fast_decode != 0,
    }
}

#[inline]
pub(crate) const fn perm_bits(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) < (n as u64) {
        b += 1;
    }
    b
}

#[inline]
pub(crate) fn perm_bytes(n: u32, bits: u32) -> u64 {
    if bits == 0 {
        u64::from(n) * 4
    } else {
        (u64::from(n) * u64::from(bits)).div_ceil(8).div_ceil(4) * 4
    }
}

#[inline]
pub(crate) fn count_nb(n: u32) -> u32 {
    n.div_ceil(DICT_BLOCK as u32)
}

#[inline]
pub(crate) fn count_head(n: u32) -> u64 {
    let nb = count_nb(n) as u64;
    8 * (nb + 1) + nb.div_ceil(4) * 4
}

#[inline]
pub(crate) fn hash_slots(n: u32) -> u32 {
    n + n / 4 + 8
}

#[inline]
fn hash_cb(n: u32) -> u32 {
    let mut b = 1u32;
    while (1u64 << b) <= (n as u64) {
        b += 1;
    }
    b
}

#[inline]
fn hash_pos(h: u64, nslots: u32) -> u32 {
    (((h >> 32) * (nslots as u64)) >> 32) as u32
}

#[inline]
fn hash_slot(h: u64, cb: u32, code: u32) -> u32 {
    (((h as u32) & (u32::MAX >> cb)) << cb) | (code + 1)
}

#[inline]
fn tsig_bit(p0: u8, p1: u8, p2: u8, lg: u32) -> u32 {
    let tri = u32::from(p0) | (u32::from(p1) << 8) | (u32::from(p2) << 16);
    tri.wrapping_mul(0x9E37_79B1) >> (32 - lg)
}

pub(crate) fn pack_u32_bits(out: &mut Vec<u8>, vals: &[u32], bits: u32) {
    let mut acc = 0u64;
    let mut have = 0u32;
    for &v in vals {
        acc |= u64::from(v) << have;
        have += bits;
        while have >= 8 {
            out.push(acc as u8);
            acc >>= 8;
            have -= 8;
        }
    }
    if have > 0 {
        out.push(acc as u8);
    }
}

pub(crate) fn unpack_u32_bit(buf: &[u8], bit_pos: u64, bits: u32) -> u32 {
    let byte_off = (bit_pos >> 3) as usize;
    let shift = (bit_pos & 7) as u32;
    let mut word = 0u64;
    let avail = buf.len().saturating_sub(byte_off).min(8);
    let mut tmp = [0u8; 8];
    tmp[..avail].copy_from_slice(&buf[byte_off..byte_off + avail]);
    word |= u64::from_le_bytes(tmp);
    let mask = if bits == 32 {
        u64::from(u32::MAX)
    } else {
        (1u64 << bits) - 1
    };
    ((word >> shift) & mask) as u32
}

/// # Safety
/// `s` must be readable for `len` bytes.
pub unsafe extern "C" fn sift_cdict_hash(s: *const c_char, len: u32) -> u64 {
    if len == 0 || s.is_null() {
        // SAFETY: empty slice hash is infallible.
        return unsafe { sift_host_hash_bytes_ext(ptr::null(), 0, 0) };
    }
    // SAFETY: caller guarantees `s` is readable for `len` bytes.
    unsafe { sift_host_hash_bytes_ext(s.cast::<u8>(), len as usize, 0) }
}

/// # Safety
/// `d` must be valid; `sig` must have `ceil(d.n / 64) * ((1 << lg) / 8)` writable bytes.
pub unsafe extern "C" fn sift_cdict_tsig_fill(d: *const SiftCDictC, lg: u32, sig: *mut u8) {
    if d.is_null() || sig.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    let nblk = (dr.n as usize).div_ceil(DICT_BLOCK);
    let bytes = (1usize << lg) / 8;
    let total = nblk * bytes;
    if total == 0 {
        return;
    }
    // SAFETY: `sig` has `total` writable bytes.
    let out = unsafe { core::slice::from_raw_parts_mut(sig, total) };
    out.fill(0);
    for c in 0..(dr.n as usize) {
        let blk_base = (c / DICT_BLOCK) * bytes;
        // SAFETY: `dr.off` has `dr.n + 1` entries into `dr.bytes`.
        let (o0, o1) = unsafe { (*dr.off.add(c) as usize, *dr.off.add(c + 1) as usize) };
        if o1 - o0 < 3 {
            continue;
        }
        // SAFETY: `dr.bytes[o0..o1]` is readable.
        let s = unsafe { core::slice::from_raw_parts(dr.bytes.add(o0), o1 - o0) };
        for w in s.windows(3) {
            let bit = tsig_bit(w[0], w[1], w[2], lg) as usize;
            out[blk_base + (bit >> 3)] |= 1u8 << (bit & 7);
        }
    }
}

unsafe fn tsig_lg(d: &SiftCDictC, nblk: usize) -> u32 {
    let ns = nblk.min(16);
    if ns == 0 {
        return DICT_TSIG_LO_LG;
    }
    let mut seen = vec![0u8; 1 << 21];
    let mut distinct = 0u64;
    for k in 0..ns {
        let lo = (k * nblk / ns) * DICT_BLOCK;
        let hi = (lo + DICT_BLOCK).min(d.n as usize);
        for pass in 0..2 {
            for c in lo..hi {
                // SAFETY: `c < d.n`.
                let (o0, o1) = unsafe { (*d.off.add(c) as usize, *d.off.add(c + 1) as usize) };
                if o1 - o0 < 3 {
                    continue;
                }
                // SAFETY: `d.bytes[o0..o1]` is readable.
                let s = unsafe { core::slice::from_raw_parts(d.bytes.add(o0), o1 - o0) };
                for w in s.windows(3) {
                    let t =
                        usize::from(w[0]) | (usize::from(w[1]) << 8) | (usize::from(w[2]) << 16);
                    if pass == 0 {
                        if ((seen[t >> 3] >> (t & 7)) & 1) == 0 {
                            distinct += 1;
                            seen[t >> 3] |= 1u8 << (t & 7);
                        }
                    } else {
                        seen[t >> 3] = 0;
                    }
                }
            }
        }
    }
    distinct /= ns as u64;
    let mut lg = DICT_TSIG_LO_LG;
    while lg < DICT_TSIG_HI_LG && (1u64 << lg) < distinct {
        lg += 1;
    }
    lg
}

unsafe fn append_counts(d: &SiftCDictC, out: &mut Vec<u8>) {
    let nb = count_nb(d.n) as usize;
    let mut rec = vec![0u32; (nb + 1) * 2];
    let mut cmin = vec![0u8; nb.div_ceil(4) * 4];
    let mut data: Vec<u8> = Vec::new();
    let mut cum = 0u32;

    for b in 0..nb {
        let lo = b * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(d.n as usize - lo);
        let mut least = u32::MAX;
        let mut most = 0u32;
        for i in 0..cnt {
            // SAFETY: `d.sorted` and `d.rows` have `d.n` entries.
            let r = unsafe { *d.rows.add(*d.sorted.add(lo + i) as usize) };
            least = least.min(r);
        }
        cmin[b] = least.min(255) as u8;
        for i in 0..cnt {
            // SAFETY: `d.sorted` and `d.rows` have `d.n` entries.
            let r = unsafe { *d.rows.add(*d.sorted.add(lo + i) as usize) };
            most = most.max(r - u32::from(cmin[b]));
        }
        let mut w = 0u32;
        while (most >> w) != 0 {
            w += 1;
        }
        rec[2 * b] = cum;
        rec[2 * b + 1] = data.len() as u32;
        let at = data.len();
        data.resize(at + DICT_BLOCK * (w as usize) / 8, 0);
        for i in 0..cnt {
            // SAFETY: `d.sorted` and `d.rows` have `d.n` entries.
            let r = unsafe { *d.rows.add(*d.sorted.add(lo + i) as usize) };
            let x = r - u32::from(cmin[b]);
            cum += r;
            for k in 0..(w as usize) {
                if ((x >> k) & 1) != 0 {
                    let bit = i * (w as usize) + k;
                    data[at + bit / 8] |= 1u8 << (bit % 8);
                }
            }
        }
    }
    rec[2 * nb] = cum;
    rec[2 * nb + 1] = data.len() as u32;
    for &v in &rec {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(&cmin);
    out.extend_from_slice(&data);
}

unsafe fn append_hash(d: &SiftCDictC, out: &mut Vec<u8>) {
    let ns = hash_slots(d.n);
    let cb = hash_cb(d.n);
    let mut slot = vec![0u32; ns as usize];
    for c in 0..d.n {
        // SAFETY: `c < d.n`.
        let (o0, slen) = unsafe { (*d.off.add(c as usize) as usize, cdict_len(d, c)) };
        // SAFETY: `d.bytes[o0..o0 + slen]` is readable.
        let h = unsafe { sift_cdict_hash(d.bytes.add(o0).cast::<c_char>(), slen) };
        let mut i = hash_pos(h, ns);
        while slot[i as usize] != 0 {
            i = if i + 1 == ns { 0 } else { i + 1 };
        }
        slot[i as usize] = hash_slot(h, cb, c);
    }
    for &s in &slot {
        out.extend_from_slice(&s.to_le_bytes());
    }
}

unsafe fn detect_fixed_len(d: &SiftCDictC) -> u32 {
    if d.n == 0 {
        return 0;
    }
    // SAFETY: `0 < d.n`.
    let mut fixed = unsafe { cdict_len(d, 0) };
    for c in 1..d.n {
        if fixed == 0 {
            break;
        }
        // SAFETY: `c < d.n`.
        if unsafe { cdict_len(d, c) } != fixed {
            fixed = 0;
        }
    }
    fixed
}

unsafe fn pack_dict_block(
    d: &SiftCDictC,
    fixed: u32,
    lo: usize,
    cnt: usize,
    raw: &mut [u8],
    zip: bool,
    zbuf: &mut [u8],
) -> (usize, usize) {
    let mut rawlen = 0usize;
    if fixed == 0 {
        for i in 0..cnt {
            // SAFETY: `lo + i < d.n`.
            raw[rawlen] = unsafe { cdict_len(d, (lo + i) as u32) } as u8;
            rawlen += 1;
        }
    }
    // SAFETY: `d.off[lo..=lo + cnt]` within `d.bytes`.
    let (b0, b1) = unsafe { (*d.off.add(lo) as usize, *d.off.add(lo + cnt) as usize) };
    let slen = b1 - b0;
    if slen > 0 {
        // SAFETY: `d.bytes[b0..b1]` is readable.
        unsafe { ptr::copy_nonoverlapping(d.bytes.add(b0), raw.as_mut_ptr().add(rawlen), slen) };
        rawlen += slen;
    }
    let mut clen = 0usize;
    if zip {
        let mut eb = SiftErrBuf::zeroed();
        // SAFETY: `raw` and `zbuf` are valid disjoint buffers.
        let st = unsafe {
            sift_host_zstd_compress(
                raw.as_ptr(),
                rawlen,
                1,
                zbuf.as_mut_ptr(),
                zbuf.len(),
                &mut clen,
                &mut eb,
            )
        };
        if !st.is_ok() {
            clen = 0;
        }
    }
    (rawlen, clen)
}

unsafe fn serialize_blocks(
    d: &mut SiftCDictC,
    pol: *const SiftCcPolicyC,
    mut form: u32,
    out: *mut c_void,
) {
    let n = d.n as usize;
    // SAFETY: `d` is valid.
    let fixed = unsafe { detect_fixed_len(d) };
    if form == DICT_LOOKUP && d.sorted.is_null() {
        // SAFETY: `d` is valid.
        unsafe { cdict_sort(d) };
    }
    let rust_pol = policy_from_c(pol);
    // SAFETY: pure availability queries.
    let zstd_ok = unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) };
    // SAFETY: pure availability queries.
    let lz4_ok = unsafe { sift_host_colz_available(SIFT_CC_ALG_LZ4) };
    let zip = !pol.is_null() && rust_pol.mode != CcMode::None && zstd_ok;
    let fast =
        zip && d.scan && rust_pol.mode == CcMode::Auto && rust_pol.alg == CcAlg::Auto && lz4_ok;

    if form == DICT_LOOKUP && !d.rows.is_null() {
        form = DICT_LOOKUP_COUNT;
    }
    if d.hashed && matches!(form, DICT_LOOKUP | DICT_LOOKUP_COUNT | DICT_BLOCKS) {
        form |= DICT_HASHED;
    }
    if d.packperm && matches!(form & !DICT_FLAGS, DICT_LOOKUP | DICT_LOOKUP_COUNT) {
        form |= DICT_PERM_PACKED;
    }

    let nblk = n.div_ceil(DICT_BLOCK);
    let mut buf = Vec::new();
    buf.extend_from_slice(&form.to_le_bytes());
    buf.extend_from_slice(&d.n.to_le_bytes());
    buf.extend_from_slice(&fixed.to_le_bytes());
    buf.extend_from_slice(&(d.nbytes as u32).to_le_bytes());
    let tab_off = buf.len();
    buf.resize(tab_off + (nblk + 1) * 4, 0);

    let mut boff = vec![0u32; nblk + 1];
    let mut raw = vec![0u8; DICT_BLOCK_RAW_MAX];
    let zcap = if zip {
        // SAFETY: pure bound calculation.
        unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, DICT_BLOCK_RAW_MAX) }
    } else {
        0
    };
    let lcap = if fast {
        // SAFETY: pure bound calculation.
        unsafe { sift_host_colz_bound(SIFT_CC_ALG_LZ4, DICT_BLOCK_RAW_MAX) }
    } else {
        0
    };
    let mut zbuf = vec![0u8; zcap];
    let mut lbuf = vec![0u8; lcap];
    let mut chosen = SiftCcScanSumC::default();
    let mut kept = SiftCcScanSumC::default();

    for b in 0..nblk {
        let lo = b * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(n - lo);
        // SAFETY: `d` is valid.
        let (rawlen, clen) =
            unsafe { pack_dict_block(d, fixed, lo, cnt, &mut raw, zip, &mut zbuf) };
        let mut hdr = [0u8, 0, rawlen as u8, (rawlen >> 8) as u8];
        let mut wrote_lz4 = false;
        if fast && clen > 0 && clen < rawlen {
            let mut llen = 0usize;
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: `raw` and `lbuf` are valid disjoint buffers.
            let st = unsafe {
                sift_host_lz4_compress(
                    raw.as_ptr(),
                    rawlen,
                    lbuf.as_mut_ptr(),
                    lcap,
                    &mut llen,
                    &mut eb,
                )
            };
            if !st.is_ok() {
                llen = 0;
            }
            if scan_lz4(clen, llen, rawlen) {
                chosen.n += 1;
                chosen.raw += rawlen as f64;
                chosen.z += clen as f64;
                chosen.l += llen as f64;
                hdr[0] = SIFT_CC_ALG_LZ4;
                buf.extend_from_slice(&hdr);
                buf.extend_from_slice(&lbuf[..llen]);
                d.lz4_blocks = true;
                wrote_lz4 = true;
            } else {
                kept.n += 1;
                kept.raw += rawlen as f64;
                kept.z += clen as f64;
                kept.l += llen as f64;
            }
        }
        if !wrote_lz4 {
            if clen > 0 && clen < rawlen {
                hdr[0] = SIFT_CC_ALG_ZSTD;
                buf.extend_from_slice(&hdr);
                buf.extend_from_slice(&zbuf[..clen]);
            } else {
                buf.extend_from_slice(&hdr);
                buf.extend_from_slice(&raw[..rawlen]);
            }
        }
        boff[b + 1] = (buf.len() - tab_off - (nblk + 1) * 4) as u32;
    }
    for (i, &o) in boff.iter().enumerate() {
        let p = tab_off + i * 4;
        buf[p..p + 4].copy_from_slice(&o.to_le_bytes());
    }

    let base_form = form & !DICT_FLAGS;
    if base_form == DICT_LOOKUP || base_form == DICT_LOOKUP_COUNT {
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        // SAFETY: `d.sorted` has `n` entries.
        let sorted = unsafe { core::slice::from_raw_parts(d.sorted, n) };
        if (form & DICT_PERM_PACKED) != 0 {
            pack_u32_bits(&mut buf, sorted, perm_bits(d.n));
            while buf.len() % 4 != 0 {
                buf.push(0);
            }
        } else {
            for &code in sorted {
                buf.extend_from_slice(&code.to_le_bytes());
            }
        }
        if base_form == DICT_LOOKUP_COUNT {
            // SAFETY: `d.rows` and `d.sorted` are valid.
            unsafe { append_counts(d, &mut buf) };
        }
        if (form & DICT_HASHED) != 0 {
            // SAFETY: `d` is valid.
            unsafe { append_hash(d, &mut buf) };
        }
    } else if form == (DICT_BLOCKS | DICT_HASHED) {
        while buf.len() % 4 != 0 {
            buf.push(0);
        }
        // SAFETY: `d` is valid.
        unsafe { append_hash(d, &mut buf) };
    }

    if fast
        && d.leaf1 > 0
        && let Some(hook) = load_cenc_scan_hook()
    {
        // SAFETY: invokes C telemetry hook.
        unsafe { hook(d.leaf1 - 1, SIFT_SCAN_DICT, &chosen, &kept) };
    }
    if d.tsig {
        // SAFETY: `d` is valid.
        let lg = unsafe { tsig_lg(d, nblk) };
        let sig_bytes = nblk * ((1usize << lg) / 8);
        let mut sig = vec![0u8; sig_bytes];
        // SAFETY: `sig` has exact size for `sift_cdict_tsig_fill`.
        unsafe { sift_cdict_tsig_fill(d, lg, sig.as_mut_ptr()) };
        while buf.len() % 8 != 0 {
            buf.push(0);
        }
        buf.extend_from_slice(&DICT_TSIG_MAGIC.to_le_bytes());
        buf.extend_from_slice(&lg.to_le_bytes());
        buf.extend_from_slice(&sig);
    }

    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &buf) };
}

/// # Safety
/// `d`, `pol` (optional), and `compact_bytes` must be valid pointers.
pub unsafe extern "C" fn sift_cdict_blocks_extra(
    d: *mut SiftCDictC,
    pol: *const SiftCcPolicyC,
    compact_bytes: *mut usize,
) -> usize {
    if d.is_null() || compact_bytes.is_null() {
        return 0;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &*d };
    let n = dr.n as usize;
    let nblk = n.div_ceil(DICT_BLOCK);
    let ns = nblk.min(BLOCKS_SAMPLE);
    // SAFETY: `dr` is valid.
    let fixed = unsafe { detect_fixed_len(dr) };
    let rust_pol = policy_from_c(pol);
    // SAFETY: pure availability check.
    let zstd_avail = unsafe { sift_host_colz_available(SIFT_CC_ALG_ZSTD) };
    let zip = !pol.is_null() && rust_pol.mode != CcMode::None && zstd_avail;
    let zcap = if zip {
        // SAFETY: pure bound calculation.
        unsafe { sift_host_colz_bound(SIFT_CC_ALG_ZSTD, DICT_BLOCK_RAW_MAX) }
    } else {
        0
    };
    let mut raw = vec![0u8; DICT_BLOCK_RAW_MAX];
    let mut zbuf = vec![0u8; zcap];
    let mut blocks = 0usize;

    for k in 0..ns {
        let lo = (k * nblk / ns) * DICT_BLOCK;
        let cnt = DICT_BLOCK.min(n - lo);
        // SAFETY: `dr` is valid.
        let (rawlen, clen) =
            unsafe { pack_dict_block(dr, fixed, lo, cnt, &mut raw, zip, &mut zbuf) };
        blocks += 4
            + DICT_BLOCK_HEAD
            + if clen > 0 && clen < rawlen {
                clen
            } else {
                rawlen
            };
    }

    let mut pn = 0usize;
    // SAFETY: `dr.off` has `n + 1` entries.
    let offs = unsafe { core::slice::from_raw_parts(dr.off, n + 1) };
    while pn < n && (offs[pn] as usize) < COMPACT_SAMPLE {
        pn += 1;
    }
    let plain = 4 * (pn + 1) + (offs[pn] as usize);
    let mut compact = plain;
    if zip && plain >= SIFT_CC_MIN_WRAP {
        // SAFETY: `dr.bytes` readable for `dr.nbytes`.
        let bytes = unsafe { opt_slice(dr.bytes, dr.nbytes) };
        let mut enc = Vec::new();
        if encode_strs(&mut enc, &offs[..=pn], bytes, &rust_pol, None, &CAbiHost).is_ok() {
            compact = compact.min(enc.len());
        }
    }
    let denom = (offs[pn] as usize).max(1) as f64;
    let compact_est = ((compact as f64) * (dr.nbytes as f64) / denom) as usize;
    let blocks_est = if ns > 0 {
        ((blocks as f64) * (nblk as f64) / (ns as f64)) as usize
    } else {
        0
    };
    // SAFETY: `compact_bytes` is valid writable.
    unsafe { *compact_bytes = compact_est };
    blocks_est.saturating_sub(compact_est)
}

/// # Safety
/// `d`, `pol` (optional), and `out` (`StringInfo`) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cdict_serialize(
    d: *mut SiftCDictC,
    pol: *const SiftCcPolicyC,
    blocks: u32,
    out: *mut c_void,
) {
    if d.is_null() || out.is_null() {
        return;
    }
    // SAFETY: caller guarantees valid `d`.
    let dr = unsafe { &mut *d };
    if blocks != 0 && dr.n > 0 {
        // SAFETY: `dr`, `pol`, `out` are valid.
        unsafe { serialize_blocks(dr, pol, blocks, out) };
        return;
    }
    let n = dr.n as usize;
    let plain = 4 * (n + 1) + dr.nbytes;
    let mut form = DICT_PLAIN;
    let mut encoded: Vec<u8> = Vec::new();
    let rust_pol = policy_from_c(pol);
    if !pol.is_null()
        && rust_pol.mode != CcMode::None
        && dr.n <= SIFT_CC_MAXROWS
        && plain >= SIFT_CC_MIN_WRAP
    {
        // SAFETY: `dr.off` has `n + 1` entries and `dr.bytes` has `dr.nbytes` bytes.
        let offs = unsafe { core::slice::from_raw_parts(dr.off, n + 1) };
        // SAFETY: `dr.bytes` readable for `dr.nbytes`.
        let bytes = unsafe { opt_slice(dr.bytes, dr.nbytes) };
        let mut scan = CcScan::default();
        let scan_opt = if dr.scan { Some(&mut scan) } else { None };
        if encode_strs(&mut encoded, offs, bytes, &rust_pol, scan_opt, &CAbiHost).is_ok() {
            if dr.scan
                && scan.seen
                && dr.leaf1 > 0
                && let Some(hook) = load_cenc_scan_hook()
            {
                let mut chosen = SiftCcScanSumC::default();
                let mut kept = SiftCcScanSumC::default();
                let target = if scan.lz4 { &mut chosen } else { &mut kept };
                target.n += 1;
                target.raw += scan.raw;
                target.z += scan.z;
                target.l += scan.l;
                // SAFETY: invokes C telemetry hook.
                unsafe { hook(dr.leaf1 - 1, SIFT_SCAN_DICT, &chosen, &kept) };
            }
            if encoded.len() < plain {
                form = DICT_STRS;
            }
        }
    }

    let mut hdr = [0u8; 8];
    hdr[0..4].copy_from_slice(&form.to_le_bytes());
    hdr[4..8].copy_from_slice(&dr.n.to_le_bytes());
    // SAFETY: `out` is a valid `StringInfo`.
    let _ = unsafe { si_append(out, &hdr) };
    if form == DICT_STRS {
        // SAFETY: `out` is a valid `StringInfo`.
        let _ = unsafe { si_append(out, &encoded) };
    } else {
        // SAFETY: `dr.off` has `n + 1` u32s and `dr.bytes` has `dr.nbytes` bytes.
        unsafe {
            let off_bytes = core::slice::from_raw_parts(dr.off.cast::<u8>(), (n + 1) * 4);
            let _ = si_append(out, off_bytes);
            if dr.nbytes > 0 && !dr.bytes.is_null() {
                let b = core::slice::from_raw_parts(dr.bytes, dr.nbytes);
                let _ = si_append(out, b);
            }
        }
    }
}
