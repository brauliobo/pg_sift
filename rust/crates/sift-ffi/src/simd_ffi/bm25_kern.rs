//! Shared types, lookup tables, scalar reference helpers, and exported C-ABI
//! dispatch tables for BM25 scoring kernels (`src/bm25/kernels/{avx2,avx512,neon}.c`).

use core::ffi::c_int;
use core::ptr;
pub(crate) use sift_abi::format::SIFT_OFFMASK_WORDS;

pub(crate) const SIFT_KERN_SLOTS: usize = SIFT_OFFMASK_WORDS * 64;
pub(crate) const SIFT_PAGEMASK_WORDS: usize = if cfg!(feature = "sb-shift-3") { 1 } else { 4 };

/// C-ABI mirror of `SiftBm25` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBm25 {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub c0: f32,
    pub c1: f32,
}

/// C-ABI mirror of `SiftTfPos` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTfPos {
    pub rank: u32,
    pub nib: u32,
    pub esc: u32,
}

/// C-ABI mirror of `SiftAttrCodes` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftAttrCodes {
    pub lo1: u64,
    pub hi1: u64,
    pub lo2: u64,
    pub hi2: u64,
    pub unk: u64,
    pub table: *const u8,
}

/// C-ABI mirror of `SiftKernels` in `src/bm25/kernels/kernels.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftBm25Kernels {
    pub expand: unsafe extern "C" fn(
        out: *mut u64,
        mask: *const u64,
        base: *const u64,
        rankbits: *const u64,
        pos: u32,
        nwords: c_int,
    ) -> c_int,
    pub tf_decode: unsafe extern "C" fn(
        tf: *mut u8,
        l1: *const u8,
        nib: *const u8,
        esc: *const u8,
        pos: *mut SiftTfPos,
        count: u32,
    ),
    pub knorm: unsafe extern "C" fn(
        knorm: *mut f32,
        dl: *const *const u16,
        mask: *const u64,
        npages: c_int,
        bm: *const SiftBm25,
    ),
    pub bm25_accum: unsafe extern "C" fn(
        scores: *mut f32,
        mask: *const u64,
        npages: c_int,
        tf: *const u8,
        knorm: *const f32,
        w: f32,
    ) -> c_int,
    pub bm25_sel: unsafe extern "C" fn(
        scores: *mut f32,
        mask: *const u64,
        cand: *const u64,
        npages: c_int,
        tf: *const u8,
        knorm: *const f32,
        w: f32,
    ) -> c_int,
    pub prune_gt:
        unsafe extern "C" fn(cand: *mut u64, scores: *const f32, npages: c_int, thr: f32) -> c_int,
    pub max_merge:
        unsafe extern "C" fn(scores: *mut f32, other: *const f32, mask: *const u64, npages: c_int),
    pub ub_accum: unsafe extern "C" fn(ub: *mut f32, bounds: *const u8, w: f32, n: c_int),
    pub select_gt: unsafe extern "C" fn(
        slot: *mut u16,
        vals: *mut f32,
        scores: *const f32,
        mask: *const u64,
        npages: c_int,
        theta: f32,
    ) -> c_int,
    pub vm_allvisible: unsafe extern "C" fn(pagemask: *mut u64, vmbytes: *const u8),
    pub attr_mask: unsafe extern "C" fn(
        mask: *mut u64,
        row: *const u8,
        width: c_int,
        nslots: c_int,
        c: *const SiftAttrCodes,
    ),
}

/// Row `m`: for each bit `j` in `0..8`, its rank among set bits of `m` (`0x80` if clear).
#[allow(dead_code)]
pub(crate) const LUT_EXPAND: [[u8; 8]; 256] = {
    let mut table = [[0x80u8; 8]; 256];
    let mut m = 0usize;
    while m < 256 {
        let mut rank = 0u8;
        let mut j = 0usize;
        while j < 8 {
            if ((m >> j) & 1) != 0 {
                table[m][j] = rank;
                rank += 1;
            }
            j += 1;
        }
        m += 1;
    }
    table
};

/// Row `m`: `table[m][j]` is the bit index of the `j`-th set bit of `m` (`0` past last).
#[allow(dead_code)]
pub(crate) const LUT_COMPRESS: [[u8; 8]; 256] = {
    let mut table = [[0u8; 8]; 256];
    let mut m = 0usize;
    while m < 256 {
        let mut pos = 0usize;
        let mut b = 0usize;
        while b < 8 {
            if ((m >> b) & 1) != 0 {
                table[m][pos] = b as u8;
                pos += 1;
            }
            b += 1;
        }
        m += 1;
    }
    table
};

/// PSHUFB control shifting u16 lanes down by row index.
#[allow(dead_code)]
pub(crate) const LUT_SHIFT16: [[u8; 16]; 8] = {
    let mut table = [[0x80u8; 16]; 8];
    let mut sh = 0usize;
    while sh < 8 {
        let mut j = 0usize;
        while j < 16 {
            if (j / 2) + sh < 8 {
                table[sh][j] = (j + 2 * sh) as u8;
            }
            j += 1;
        }
        sh += 1;
    }
    table
};

#[inline(always)]
pub(crate) const fn esc_tf(e: u8) -> u8 {
    if e > 255 - 17 { 255 } else { e + 17 }
}

#[inline(always)]
pub(crate) unsafe fn ld64(p: *const u8) -> u64 {
    // SAFETY: caller guarantees `p` holds 8 readable bytes.
    unsafe { ptr::read_unaligned(p.cast::<u64>()) }
}

#[allow(dead_code)]
#[inline(always)]
pub(crate) unsafe fn bits64(p: *const u8, pos: u64) -> u64 {
    // SAFETY: caller guarantees 9 readable bytes starting at `p + (pos >> 3)`.
    unsafe {
        let q = p.add((pos >> 3) as usize);
        let s = (pos & 7) as u32;
        (ld64(q) >> s) | ((u64::from(*q.add(8)) << 1) << (63 - s))
    }
}

#[inline(always)]
pub(crate) unsafe fn rank_bits(rb: *const u64, pos: u32, n: u32) -> u64 {
    if n == 0 {
        return 0;
    }
    let w = (pos >> 6) as usize;
    let s = pos & 63;
    // SAFETY: caller guarantees `rb` covers `[pos, pos + n)`.
    unsafe {
        let mut x = *rb.add(w) >> s;
        if s != 0 && s + n > 64 {
            x |= *rb.add(w + 1) << (64 - s);
        }
        x
    }
}

#[cfg(not(feature = "simd-none"))]
macro_rules! bm25_for_each_knorm_byte {
    ($knorm:expr, $dl:expr, $mask:expr, $npages:expr, $bytes_nz:expr, |$kp:ident, $row:ident, $s:ident, $k:ident, $last:ident| $body:block) => {{
        for p in 0..(($npages).max(0) as usize) {
            let pm = ($mask).add(p * SIFT_OFFMASK_WORDS);
            let pb = pm.cast::<u8>();
            let $kp = ($knorm).add(p * SIFT_KERN_SLOTS);
            let mut nz = $bytes_nz(pm);
            if nz == 0 {
                continue;
            }
            let hb = 63 - nz.leading_zeros() as usize;
            let $last = hb * 8 + 31 - u32::from(*pb.add(hb)).leading_zeros() as usize;
            let $row = *($dl).add(p);
            while nz != 0 {
                let $s = (nz.trailing_zeros() as usize) * 8;
                let $k = u32::from(*pb.add($s / 8));
                $body
                nz &= nz - 1;
            }
        }
    }};
}
#[cfg(not(feature = "simd-none"))]
pub(crate) use bm25_for_each_knorm_byte;

#[cfg(not(feature = "simd-none"))]
macro_rules! bm25_ub_accum_loop {
    ($ub:expr, $bounds:expr, $w:expr, $n:expr, $step:expr, $step_fn:expr) => {{
        let len = ($n).max(0) as usize;
        let mut i = 0usize;
        while i + $step <= len {
            $step_fn(($ub).add(i), ($bounds).add(i));
            i += $step;
        }
        ub_accum_scalar_rs(($ub).add(i), ($bounds).add(i), $w, (len - i) as c_int);
    }};
}
#[cfg(not(feature = "simd-none"))]
pub(crate) use bm25_ub_accum_loop;

#[inline(always)]
pub(crate) fn bm25_one(w: f32, tf: u8, knorm: f32) -> f32 {
    let tf_f = f32::from(tf);
    w * (tf_f / (tf_f + knorm))
}

#[inline(always)]
const fn even_bits(mut x: u64) -> u64 {
    x &= 0x5555_5555_5555_5555;
    x = (x | (x >> 1)) & 0x3333_3333_3333_3333;
    x = (x | (x >> 2)) & 0x0F0F_0F0F_0F0F_0F0F;
    x = (x | (x >> 4)) & 0x00FF_00FF_00FF_00FF;
    x = (x | (x >> 8)) & 0x0000_FFFF_0000_FFFF;
    (x | (x >> 16)) & 0x0000_0000_FFFF_FFFF
}

#[inline(always)]
const fn pc64_swar(x: u64) -> u32 {
    sift_simd::popcount_u64(x)
}

pub(crate) unsafe extern "C" fn expand_scalar_rs(
    out: *mut u64,
    mask: *const u64,
    base: *const u64,
    rankbits: *const u64,
    mut pos: u32,
    nwords: c_int,
) -> c_int {
    let mut left = 0u32;
    for i in 0..(nwords.max(0) as usize) {
        // SAFETY: caller guarantees `out`, `mask`, `base` hold `nwords` u64s.
        unsafe {
            let mut m = *base.add(i);
            let cnt = pc64_swar(m);
            let mut src = rank_bits(rankbits, pos, cnt);
            pos += cnt;
            let mut r = 0u64;
            while m != 0 {
                if (src & 1) != 0 {
                    r |= m & m.wrapping_neg();
                }
                m &= m - 1;
                src >>= 1;
            }
            let v = r & *mask.add(i);
            *out.add(i) = v;
            left += pc64_swar(v);
        }
    }
    left as c_int
}

pub(crate) unsafe extern "C" fn tf_decode_scalar_rs(
    tf: *mut u8,
    l1: *const u8,
    nib: *const u8,
    esc: *const u8,
    pos: *mut SiftTfPos,
    count: u32,
) {
    // SAFETY: caller guarantees valid `pos` and input/output buffers.
    unsafe {
        let p = &mut *pos;
        for i in 0..count {
            let r = p.rank;
            p.rank += 1;
            if ((*l1.add((r >> 3) as usize) >> (r & 7)) & 1) == 0 {
                *tf.add(i as usize) = 1;
                continue;
            }
            let nb = p.nib;
            p.nib += 1;
            let n = (*nib.add((nb >> 1) as usize) >> ((nb & 1) * 4)) & 15;
            *tf.add(i as usize) = if n < 15 {
                n + 2
            } else {
                let e = p.esc;
                p.esc += 1;
                esc_tf(*esc.add(e as usize))
            };
        }
    }
}

pub(crate) unsafe extern "C" fn knorm_scalar_rs(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
    // SAFETY: caller guarantees valid pointers for `npages` pages.
    unsafe {
        let b = &*bm;
        let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
        for w in 0..nwords {
            let mut m = *mask.add(w);
            while m != 0 {
                let s = w * 64 + m.trailing_zeros() as usize;
                let row = *dl.add(s / SIFT_KERN_SLOTS);
                let d = *row.add(s % SIFT_KERN_SLOTS);
                *knorm.add(s) = b.c0 + b.c1 * f32::from(d);
                m &= m - 1;
            }
        }
    }
}

pub(crate) unsafe extern "C" fn bm25_accum_scalar_rs(
    scores: *mut f32,
    mask: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    let mut r = 0usize;
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
    // SAFETY: caller guarantees valid pointers for `npages` pages.
    unsafe {
        for word in 0..nwords {
            let mut m = *mask.add(word);
            while m != 0 {
                let s = word * 64 + m.trailing_zeros() as usize;
                let t = if tf.is_null() { 1 } else { *tf.add(r) };
                *scores.add(s) += bm25_one(w, t, *knorm.add(s));
                r += 1;
                m &= m - 1;
            }
        }
    }
    r as c_int
}

pub(crate) unsafe extern "C" fn bm25_sel_scalar_rs(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    npages: c_int,
    tf: *const u8,
    knorm: *const f32,
    w: f32,
) -> c_int {
    let mut r = 0usize;
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
    // SAFETY: caller guarantees valid pointers for `npages` pages.
    unsafe {
        for word in 0..nwords {
            let mut m = *mask.add(word);
            let cw = *cand.add(word);
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if ((cw >> bit) & 1) != 0 {
                    let s = word * 64 + bit;
                    let t = if tf.is_null() { 1 } else { *tf.add(r) };
                    *scores.add(s) += bm25_one(w, t, *knorm.add(s));
                }
                r += 1;
                m &= m - 1;
            }
        }
    }
    r as c_int
}

pub(crate) unsafe extern "C" fn prune_gt_scalar_rs(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
    thr: f32,
) -> c_int {
    let mut n = 0i32;
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
    // SAFETY: caller guarantees valid pointers for `npages` pages.
    unsafe {
        for word in 0..nwords {
            let mut m = *cand.add(word);
            let mut keep = m;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if *scores.add(word * 64 + bit) > thr {
                    n += 1;
                } else {
                    keep &= !(1u64 << bit);
                }
                m &= m - 1;
            }
            *cand.add(word) = keep;
        }
    }
    n
}

pub(crate) unsafe extern "C" fn max_merge_scalar_rs(
    scores: *mut f32,
    other: *const f32,
    mask: *const u64,
    npages: c_int,
) {
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
    // SAFETY: caller guarantees valid pointers for `npages` pages.
    unsafe {
        for word in 0..nwords {
            let mut m = *mask.add(word);
            while m != 0 {
                let s = word * 64 + m.trailing_zeros() as usize;
                let a = *scores.add(s);
                let b = *other.add(s);
                *scores.add(s) = if a > b { a } else { b };
                m &= m - 1;
            }
        }
    }
}

pub(crate) unsafe extern "C" fn ub_accum_scalar_rs(
    ub: *mut f32,
    bounds: *const u8,
    w: f32,
    n: c_int,
) {
    let n = n.max(0) as usize;
    // SAFETY: caller guarantees `ub` and `bounds` have `n` elements.
    unsafe {
        for i in 0..n {
            *ub.add(i) += w * f32::from(*bounds.add(i));
        }
    }
}

pub(crate) unsafe extern "C" fn select_gt_scalar_rs(
    slot: *mut u16,
    vals: *mut f32,
    scores: *const f32,
    mask: *const u64,
    npages: c_int,
    theta: f32,
) -> c_int {
    let mut n = 0usize;
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
    // SAFETY: caller guarantees valid buffers for `npages` pages.
    unsafe {
        for word in 0..nwords {
            let mut m = *mask.add(word);
            while m != 0 {
                let s = word * 64 + m.trailing_zeros() as usize;
                let v = *scores.add(s);
                if v > theta {
                    *slot.add(n) = s as u16;
                    *vals.add(n) = v;
                    n += 1;
                }
                m &= m - 1;
            }
        }
    }
    n as c_int
}

pub(crate) unsafe extern "C" fn vm_scalar_rs(pagemask: *mut u64, vmbytes: *const u8) {
    // SAFETY: caller guarantees `pagemask` holds `SIFT_PAGEMASK_WORDS` u64s and `vmbytes` holds `16 * SIFT_PAGEMASK_WORDS` bytes.
    unsafe {
        for i in 0..SIFT_PAGEMASK_WORDS {
            let lo = even_bits(ld64(vmbytes.add(16 * i)));
            let hi = even_bits(ld64(vmbytes.add(16 * i + 8)));
            *pagemask.add(i) = lo | (hi << 32);
        }
    }
}

pub(crate) unsafe extern "C" fn attr_mask_scalar_rs(
    mask: *mut u64,
    row: *const u8,
    width: c_int,
    nslots: c_int,
    c: *const SiftAttrCodes,
) {
    if width <= 0 || nslots <= 0 || mask.is_null() || row.is_null() || c.is_null() {
        return;
    }
    let wbits = width as u32;
    let lim = (1u64 << wbits) - 1;
    // SAFETY: caller guarantees valid `c`, `mask`, `row` (with `SIFT_KERN_PAD` trailing bytes).
    unsafe {
        let codes = &*c;
        let len1 = codes.hi1.wrapping_sub(codes.lo1);
        let len2 = codes.hi2.wrapping_sub(codes.lo2);
        let mut w = 0usize;
        while w * 64 < nslots as usize {
            let mut pass = !0u64;
            let mut i = 0usize;
            while i < 64 && w * 64 + i < nslots as usize {
                let bit = ((w * 64 + i) as u64) * u64::from(wbits);
                let raw = ld64(row.add((bit >> 3) as usize));
                let code = (raw >> (bit & 7)) & lim;
                let ok = if !codes.table.is_null() {
                    *codes.table.add(code.min(codes.unk) as usize) != 0
                } else {
                    code.wrapping_sub(codes.lo1) <= len1 || code.wrapping_sub(codes.lo2) <= len2
                };
                if !ok && code != codes.unk {
                    pass &= !(1u64 << i);
                }
                i += 1;
            }
            *mask.add(w) &= pass;
            w += 1;
        }
    }
}

#[allow(dead_code)]
const SCALAR_TABLE: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_scalar_rs,
    knorm: knorm_scalar_rs,
    bm25_accum: bm25_accum_scalar_rs,
    bm25_sel: bm25_sel_scalar_rs,
    prune_gt: prune_gt_scalar_rs,
    max_merge: max_merge_scalar_rs,
    ub_accum: ub_accum_scalar_rs,
    select_gt: select_gt_scalar_rs,
    vm_allvisible: vm_scalar_rs,
    attr_mask: attr_mask_scalar_rs,
};

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2: SiftBm25Kernels = super::bm25_kern_avx2::TABLE_AVX2;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2_nopdep: SiftBm25Kernels = super::bm25_kern_avx2::TABLE_AVX2_NOPDEP;

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx512: SiftBm25Kernels = super::bm25_kern_avx512::TABLE_AVX512;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2: SiftBm25Kernels = SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2_nopdep: SiftBm25Kernels = SCALAR_TABLE;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx512: SiftBm25Kernels = SCALAR_TABLE;

#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_neon: SiftBm25Kernels = super::bm25_kern_neon::TABLE_NEON;

#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_neon: SiftBm25Kernels = SCALAR_TABLE;
