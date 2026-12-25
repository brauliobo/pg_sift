//! C-ABI FFI exports for horizontal/vertical bitpacked column filter SIMD kernels
//! (`src/col/granule/cfilt/{simd_x86,simd_neon}.c`).

use core::ptr;
use core::slice;

#[allow(dead_code)]
#[inline(always)]
unsafe fn vblock_row_store(out: *mut u64, r: u32, rmask: u32) {
    // SAFETY: caller guarantees `out` holds `(rows + 1) / 2` u64s.
    unsafe {
        let slot = out.add((r >> 1) as usize);
        if (r & 1) == 0 {
            *slot = u64::from(rmask);
        } else {
            *slot |= u64::from(rmask) << 32;
        }
    }
}

#[allow(dead_code)]
unsafe fn range_w8_sc(p: *const u8, n: u32, a: u8, span: u8, out: *mut u64) {
    let nw = (n as usize).div_ceil(64);
    for w in 0..nw {
        let mut m = 0u64;
        let cnt = 64usize.min((n as usize) - w * 64);
        for j in 0..cnt {
            // SAFETY: `w * 64 + j < n`.
            let v = unsafe { *p.add(w * 64 + j) };
            m |= u64::from(v.wrapping_sub(a) <= span) << j;
        }
        // SAFETY: `w < nw`.
        unsafe { *out.add(w) = m };
    }
}

#[allow(dead_code)]
unsafe fn vblock_scan_sc(
    src: *const u8,
    w: u32,
    rows: u32,
    vals: *const u32,
    nset: u32,
    bm: *const u64,
    lim: u64,
    out: *mut u64,
) {
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    for r in 0..rows {
        let bp = r * w;
        let sh = bp & 31;
        // SAFETY: `a` lies inside the vertical block buffer.
        let a = unsafe { src.add(((bp >> 5) as usize) * 128) };
        let cross = sh + w > 32;
        let mut rmask = 0u32;
        for l in 0..32u32 {
            // SAFETY: each row block has 32 u32 words (128 bytes).
            let x = unsafe { ptr::read_unaligned(a.add((4 * l) as usize).cast::<u32>()) };
            let v = if cross {
                // SAFETY: cross-word row read stays in block.
                let y = unsafe { ptr::read_unaligned(a.add(128 + (4 * l) as usize).cast::<u32>()) };
                ((x >> sh) | (y << (32 - sh))) & mask
            } else {
                (x >> sh) & mask
            };
            let hit = if !vals.is_null() {
                // SAFETY: `vals` holds `nset` u32s.
                unsafe { slice::from_raw_parts(vals, nset as usize) }.contains(&v)
            } else {
                u64::from(v) <= lim && {
                    // SAFETY: `v <= lim` is within `bm`.
                    let bw = unsafe { *bm.add((v >> 6) as usize) };
                    ((bw >> (v & 63)) & 1) != 0
                }
            };
            if hit {
                rmask |= 1u32 << l;
            }
        }
        // SAFETY: `r < rows`.
        unsafe { vblock_row_store(out, r, rmask) };
    }
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
mod x86 {
    use core::arch::x86_64::*;

    use super::vblock_row_store;

    #[inline(always)]
    const fn hpack_guard_bytes(bits: u32) -> u32 {
        if bits == 32 {
            32
        } else if bits <= 25 {
            7 * bits + ((4 * bits) >> 3) + 16
        } else {
            7 * bits + ((6 * bits) >> 3) + 16
        }
    }

    struct HpackLoad {
        sh0: __m256i,
        vsh0: __m256i,
        sh1: __m256i,
        vsh1: __m256i,
        vmask: __m256i,
        bits: u32,
        b2: u32,
        b4: u32,
        b6: u32,
        guard: u32,
        total: usize,
    }

    impl HpackLoad {
        #[inline(always)]
        unsafe fn init(bits: u32, n: u32) -> Self {
            // SAFETY: called inside AVX2 target feature.
            unsafe {
                let z = _mm256_setzero_si256();
                let mut l = Self {
                    sh0: z,
                    vsh0: z,
                    sh1: z,
                    vsh1: z,
                    vmask: z,
                    bits,
                    b2: 0,
                    b4: 0,
                    b6: 0,
                    guard: hpack_guard_bytes(bits),
                    total: ((n as usize) * (bits as usize)).div_ceil(8),
                };
                if bits <= 25 {
                    let b4 = (4 * bits) >> 3;
                    let mut s = [0u8; 32];
                    let mut sh = [0u32; 8];
                    for k in 0..8u32 {
                        let bp = k * bits;
                        let bo = (bp >> 3) - if k >= 4 { b4 } else { 0 };
                        sh[k as usize] = bp & 7;
                        s[(k * 4) as usize] = bo as u8;
                        s[(k * 4 + 1) as usize] = (bo + 1) as u8;
                        s[(k * 4 + 2) as usize] = (bo + 2) as u8;
                        s[(k * 4 + 3) as usize] = (bo + 3) as u8;
                    }
                    l.sh0 = _mm256_loadu_si256(s.as_ptr().cast());
                    l.vsh0 = _mm256_loadu_si256(sh.as_ptr().cast());
                    l.vmask = _mm256_set1_epi32(((1u64 << bits) - 1) as i32);
                    l.b4 = b4;
                } else if bits != 32 {
                    let b2 = (2 * bits) >> 3;
                    let b4 = (4 * bits) >> 3;
                    let b6 = (6 * bits) >> 3;
                    let mut s0 = [0u8; 32];
                    let mut s1 = [0u8; 32];
                    let mut sh0 = [0u64; 4];
                    let mut sh1 = [0u64; 4];
                    for k in 0..4u32 {
                        let bp0 = k * bits;
                        let bo0 = (bp0 >> 3) - if k >= 2 { b2 } else { 0 };
                        let bp1 = (k + 4) * bits;
                        let bo1 = (bp1 >> 3) - if k >= 2 { b6 } else { b4 };
                        sh0[k as usize] = u64::from(bp0 & 7);
                        sh1[k as usize] = u64::from(bp1 & 7);
                        for j in 0..8u32 {
                            s0[(k * 8 + j) as usize] = (bo0 + j) as u8;
                            s1[(k * 8 + j) as usize] = (bo1 + j) as u8;
                        }
                    }
                    l.sh0 = _mm256_loadu_si256(s0.as_ptr().cast());
                    l.vsh0 = _mm256_loadu_si256(sh0.as_ptr().cast());
                    l.sh1 = _mm256_loadu_si256(s1.as_ptr().cast());
                    l.vsh1 = _mm256_loadu_si256(sh1.as_ptr().cast());
                    l.vmask = _mm256_set1_epi64x(((1u64 << bits) - 1) as i64);
                    l.b2 = b2;
                    l.b4 = b4;
                    l.b6 = b6;
                }
                l
            }
        }

        #[inline(always)]
        fn word_fits(&self, w: u32) -> bool {
            let off = (w as usize) * (self.bits as usize) * 8;
            off + 7 * (self.bits as usize) + (self.guard as usize) <= self.total
                || (self.bits == 32 && off + 256 <= self.total)
        }

        #[inline(always)]
        unsafe fn load8(&self, packed: *const u8, w: u32, g: u32) -> __m256i {
            // SAFETY: `word_fits(w)` guarantees all loads stay inside `packed[..total]`.
            unsafe {
                let p = packed.add(
                    (w as usize) * (self.bits as usize) * 8 + (g as usize) * (self.bits as usize),
                );
                if self.bits == 32 {
                    return _mm256_loadu_si256(p.cast());
                }
                if self.bits <= 25 {
                    let lo = _mm_loadu_si128(p.cast());
                    let hi = _mm_loadu_si128(p.add(self.b4 as usize).cast());
                    let v = _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(lo), hi);
                    let v = _mm256_srlv_epi32(_mm256_shuffle_epi8(v, self.sh0), self.vsh0);
                    return _mm256_and_si256(v, self.vmask);
                }
                let a0 = _mm_loadu_si128(p.cast());
                let a1 = _mm_loadu_si128(p.add(self.b2 as usize).cast());
                let va = _mm256_and_si256(
                    _mm256_srlv_epi64(
                        _mm256_shuffle_epi8(
                            _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(a0), a1),
                            self.sh0,
                        ),
                        self.vsh0,
                    ),
                    self.vmask,
                );
                let c0 = _mm_loadu_si128(p.add(self.b4 as usize).cast());
                let c1 = _mm_loadu_si128(p.add(self.b6 as usize).cast());
                let vc = _mm256_and_si256(
                    _mm256_srlv_epi64(
                        _mm256_shuffle_epi8(
                            _mm256_inserti128_si256::<1>(_mm256_castsi128_si256(c0), c1),
                            self.sh1,
                        ),
                        self.vsh1,
                    ),
                    self.vmask,
                );
                let perm = _mm256_setr_epi32(0, 2, 4, 6, 0, 2, 4, 6);
                let a = _mm256_permutevar8x32_epi32(va, perm);
                let b = _mm256_permutevar8x32_epi32(vc, perm);
                _mm256_blend_epi32::<0xF0>(a, b)
            }
        }
    }

    #[inline(always)]
    unsafe fn vblock_load8_avx2(
        a: *const u8,
        b: *const u8,
        g: usize,
        cross: bool,
        vsh: __m128i,
        vrsh: __m128i,
        vmask: __m256i,
    ) -> __m256i {
        // SAFETY: called inside AVX2 target feature; `a`/`b` hold 128-byte rows.
        unsafe {
            let mut x = _mm256_srl_epi32(_mm256_loadu_si256(a.add(g * 32).cast()), vsh);
            if cross {
                let y = _mm256_loadu_si256(b.add(g * 32).cast());
                x = _mm256_or_si256(x, _mm256_sll_epi32(y, vrsh));
            }
            _mm256_and_si256(x, vmask)
        }
    }

    #[inline(always)]
    unsafe fn vblock_load16_avx512(
        a: *const u8,
        b: *const u8,
        half: usize,
        cross: bool,
        vsh: __m128i,
        vrsh: __m128i,
        vmask: __m512i,
    ) -> __m512i {
        // SAFETY: called inside AVX-512 target feature; `a`/`b` hold 128-byte rows.
        unsafe {
            let mut x = _mm512_srl_epi32(_mm512_loadu_si512(a.add(half * 64).cast()), vsh);
            if cross {
                let y = _mm512_loadu_si512(b.add(half * 64).cast());
                x = _mm512_or_si512(x, _mm512_sll_epi32(y, vrsh));
            }
            _mm512_and_si512(x, vmask)
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and `p[..n]` / `out[..ceil(n/64)]` are valid.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_range_w8_avx2(
        p: *const u8,
        n: u32,
        a: u8,
        span: u8,
        out: *mut u64,
    ) {
        // SAFETY: AVX2 enabled; caller guarantees `p[..n]` and `out[..ceil(n/64)]`.
        unsafe {
            let va = _mm256_set1_epi8(a as i8);
            let vs = _mm256_set1_epi8(span as i8);
            let full = (n / 64) as usize;
            for w in 0..full {
                let base = p.add(w * 64);
                let d0 = _mm256_sub_epi8(_mm256_loadu_si256(base.cast()), va);
                let d1 = _mm256_sub_epi8(_mm256_loadu_si256(base.add(32).cast()), va);
                let m0 = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(
                    _mm256_min_epu8(d0, vs),
                    d0,
                )) as u32);
                let m1 = u64::from(_mm256_movemask_epi8(_mm256_cmpeq_epi8(
                    _mm256_min_epu8(d1, vs),
                    d1,
                )) as u32);
                *out.add(w) = m0 | (m1 << 32);
            }
            let rem = (n % 64) as usize;
            if rem != 0 {
                let mut m = 0u64;
                for j in 0..rem {
                    let v = *p.add(full * 64 + j);
                    m |= u64::from(v.wrapping_sub(a) <= span) << j;
                }
                *out.add(full) = m;
            }
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and `packed` / `out` buffers cover `n` values.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_range_hpack_avx2(
        packed: *const u8,
        bits: u32,
        n: u32,
        a: u32,
        span: u32,
        out: *mut u64,
    ) -> u32 {
        if !(1..=32).contains(&bits) {
            return 0;
        }
        // SAFETY: AVX2 enabled; `l.word_fits(w)` prevents reading past `packed`.
        unsafe {
            let l = HpackLoad::init(bits, n);
            let va = _mm256_set1_epi32(a as i32);
            let vs = _mm256_set1_epi32(span as i32);
            let mut w = 0u32;
            while (w + 1) * 64 <= n && l.word_fits(w) {
                let mut m = 0u64;
                for g in 0..8u32 {
                    let u = l.load8(packed, w, g);
                    let d = _mm256_sub_epi32(u, va);
                    let cmp = _mm256_cmpeq_epi32(_mm256_min_epu32(d, vs), d);
                    let m8 = _mm256_movemask_ps(_mm256_castsi256_ps(cmp)) as u32;
                    m |= u64::from(m8) << (g * 8);
                }
                *out.add(w as usize) = m;
                w += 1;
            }
            w * 64
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and `packed`, `bm`, and `out` buffers are valid.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_bitmap_hpack_avx2(
        packed: *const u8,
        bits: u32,
        n: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) -> u32 {
        if !(1..=32).contains(&bits) {
            return 0;
        }
        let lim32 = lim.min(u64::from(u32::MAX)) as u32;
        // SAFETY: AVX2 enabled; masked gather only reads within `bm[..=lim32]`.
        unsafe {
            let l = HpackLoad::init(bits, n);
            let vlim = _mm256_set1_epi32(lim32 as i32);
            let v31 = _mm256_set1_epi32(31);
            let v1 = _mm256_set1_epi32(1);
            let vzero = _mm256_setzero_si256();
            let bm32 = bm.cast::<i32>();
            let mut w = 0u32;
            while (w + 1) * 64 <= n && l.word_fits(w) {
                let mut m = 0u64;
                for g in 0..8u32 {
                    let u = l.load8(packed, w, g);
                    let in_rng = _mm256_cmpeq_epi32(_mm256_min_epu32(u, vlim), u);
                    let safe_u = _mm256_and_si256(u, in_rng);
                    let widx = _mm256_srli_epi32::<5>(safe_u);
                    let words = _mm256_mask_i32gather_epi32::<4>(vzero, bm32, widx, in_rng);
                    let bit = _mm256_and_si256(
                        _mm256_srlv_epi32(words, _mm256_and_si256(safe_u, v31)),
                        v1,
                    );
                    let hit = _mm256_and_si256(in_rng, _mm256_cmpeq_epi32(bit, v1));
                    let m8 = _mm256_movemask_ps(_mm256_castsi256_ps(hit)) as u32;
                    m |= u64::from(m8) << (g * 8);
                }
                *out.add(w as usize) = m;
                w += 1;
            }
            w * 64
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and `packed`, `vals[..nset]`, and `out` are valid.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_set_hpack_avx2(
        packed: *const u8,
        bits: u32,
        n: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) -> u32 {
        if !(1..=32).contains(&bits) || nset == 0 || nset > 16 {
            return 0;
        }
        // SAFETY: AVX2 enabled; `nset` in `1..=16`.
        unsafe {
            let mut vkeys = [_mm256_setzero_si256(); 16];
            for (k, slot) in vkeys.iter_mut().enumerate().take(nset as usize) {
                *slot = _mm256_set1_epi32(*vals.add(k) as i32);
            }
            let l = HpackLoad::init(bits, n);
            let mut w = 0u32;
            while (w + 1) * 64 <= n && l.word_fits(w) {
                let mut m = 0u64;
                for g in 0..8u32 {
                    let u = l.load8(packed, w, g);
                    let mut acc = _mm256_cmpeq_epi32(u, vkeys[0]);
                    for &vk in vkeys.iter().take(nset as usize).skip(1) {
                        acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vk));
                    }
                    let m8 = _mm256_movemask_ps(_mm256_castsi256_ps(acc)) as u32;
                    m |= u64::from(m8) << (g * 8);
                }
                *out.add(w as usize) = m;
                w += 1;
            }
            w * 64
        }
    }

    #[inline(always)]
    unsafe fn vblock_row_params(
        src: *const u8,
        w: u32,
        r: u32,
    ) -> (*const u8, *const u8, bool, __m128i, __m128i) {
        let bp = r * w;
        let sh = bp & 31;
        // SAFETY: `a` and `b` lie within the vertical block buffer.
        unsafe {
            let a = src.add(((bp >> 5) as usize) * 128);
            (
                a,
                a.add(128),
                sh + w > 32,
                _mm_cvtsi32_si128(sh as i32),
                _mm_cvtsi32_si128((32 - sh) as i32),
            )
        }
    }

    #[inline(always)]
    const fn width_mask32(w: u32) -> i32 {
        (if w >= 32 { u32::MAX } else { (1u32 << w) - 1 }) as i32
    }

    #[inline(always)]
    unsafe fn vblock_set_run<V: Copy>(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
        zero: V,
        set1: impl Fn(i32) -> V,
        mut row_mask: impl FnMut(*const u8, *const u8, bool, __m128i, __m128i, V, &[V]) -> u32,
    ) {
        if nset == 0 || nset > 16 {
            return;
        }
        let mut vkeys = [zero; 16];
        let vmask = set1(width_mask32(w));
        for (k, slot) in vkeys.iter_mut().enumerate().take(nset as usize) {
            // SAFETY: `k < nset`.
            *slot = set1(unsafe { *vals.add(k) as i32 });
        }
        let keys = &vkeys[..nset as usize];
        for r in 0..rows {
            // SAFETY: `r < rows`.
            let (a, b, cross, vsh, vrsh) = unsafe { vblock_row_params(src, w, r) };
            let rmask = row_mask(a, b, cross, vsh, vrsh, vmask, keys);
            // SAFETY: `r < rows`.
            unsafe { vblock_row_store(out, r, rmask) };
        }
    }

    struct VbRow<V: Copy> {
        a: *const u8,
        b: *const u8,
        cross: bool,
        vsh: __m128i,
        vrsh: __m128i,
        vmask: V,
        vlim: V,
        v31: V,
        v1: V,
        vzero: V,
        small: bool,
        vbm0: V,
        bm32: *const i32,
    }

    #[inline(always)]
    unsafe fn vblock_bitmap_run<V: Copy>(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
        set1: impl Fn(i32) -> V,
        vzero: V,
        mut row_mask: impl FnMut(&VbRow<V>) -> u32,
    ) {
        let lim32 = lim.min(u64::from(u32::MAX)) as u32;
        let bm32 = bm.cast::<i32>();
        let small = lim32 < 32;
        // SAFETY: `bm32` holds at least 1 word when `small`.
        let vbm0 = if small { set1(unsafe { *bm32 }) } else { vzero };
        let (vmask, vlim, v31, v1) = (set1(width_mask32(w)), set1(lim32 as i32), set1(31), set1(1));
        for r in 0..rows {
            // SAFETY: `r < rows`.
            let (a, b, cross, vsh, vrsh) = unsafe { vblock_row_params(src, w, r) };
            let ctx = VbRow {
                a,
                b,
                cross,
                vsh,
                vrsh,
                vmask,
                vlim,
                v31,
                v1,
                vzero,
                small,
                vbm0,
                bm32,
            };
            // SAFETY: `r < rows`.
            unsafe { vblock_row_store(out, r, row_mask(&ctx)) };
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and vertical block pointers are valid.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_set_avx2(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) {
        // SAFETY: AVX2 enabled.
        unsafe {
            vblock_set_run(
                src,
                w,
                rows,
                vals,
                nset,
                out,
                _mm256_setzero_si256(),
                |x| _mm256_set1_epi32(x),
                |a, b, cross, vsh, vrsh, vmask, keys| {
                    let mut rmask = 0u32;
                    for g in 0..4usize {
                        let u = vblock_load8_avx2(a, b, g, cross, vsh, vrsh, vmask);
                        let mut acc = _mm256_cmpeq_epi32(u, keys[0]);
                        for &vk in &keys[1..] {
                            acc = _mm256_or_si256(acc, _mm256_cmpeq_epi32(u, vk));
                        }
                        rmask |= (_mm256_movemask_ps(_mm256_castsi256_ps(acc)) as u32) << (g * 8);
                    }
                    rmask
                },
            );
        }
    }

    /// # Safety
    /// Caller ensures AVX2 is supported and vertical block pointers are valid.
    #[inline(never)]
    #[target_feature(enable = "avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_bitmap_avx2(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) {
        // SAFETY: AVX2 enabled.
        unsafe {
            vblock_bitmap_run(
                src,
                w,
                rows,
                bm,
                lim,
                out,
                |x| _mm256_set1_epi32(x),
                _mm256_setzero_si256(),
                |c| {
                    let mut rmask = 0u32;
                    for g in 0..4usize {
                        let u = vblock_load8_avx2(c.a, c.b, g, c.cross, c.vsh, c.vrsh, c.vmask);
                        let in_rng = _mm256_cmpeq_epi32(_mm256_min_epu32(u, c.vlim), u);
                        let safe_u = _mm256_and_si256(u, in_rng);
                        let words = if c.small {
                            c.vbm0
                        } else {
                            _mm256_mask_i32gather_epi32::<4>(
                                c.vzero,
                                c.bm32,
                                _mm256_srli_epi32::<5>(safe_u),
                                in_rng,
                            )
                        };
                        let bit = _mm256_and_si256(
                            _mm256_srlv_epi32(words, _mm256_and_si256(safe_u, c.v31)),
                            c.v1,
                        );
                        let hit = _mm256_and_si256(in_rng, _mm256_cmpeq_epi32(bit, c.v1));
                        rmask |= (_mm256_movemask_ps(_mm256_castsi256_ps(hit)) as u32) << (g * 8);
                    }
                    rmask
                },
            );
        }
    }

    /// # Safety
    /// Caller ensures AVX-512 is supported and vertical block pointers are valid.
    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_set_avx512(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) {
        // SAFETY: AVX-512 enabled.
        unsafe {
            vblock_set_run(
                src,
                w,
                rows,
                vals,
                nset,
                out,
                _mm512_setzero_si512(),
                |x| _mm512_set1_epi32(x),
                |a, b, cross, vsh, vrsh, vmask, keys| {
                    let u0 = vblock_load16_avx512(a, b, 0, cross, vsh, vrsh, vmask);
                    let u1 = vblock_load16_avx512(a, b, 1, cross, vsh, vrsh, vmask);
                    let mut m0 = _mm512_cmpeq_epi32_mask(u0, keys[0]);
                    let mut m1 = _mm512_cmpeq_epi32_mask(u1, keys[0]);
                    for &vk in &keys[1..] {
                        m0 |= _mm512_cmpeq_epi32_mask(u0, vk);
                        m1 |= _mm512_cmpeq_epi32_mask(u1, vk);
                    }
                    u32::from(m0) | (u32::from(m1) << 16)
                },
            );
        }
    }

    /// # Safety
    /// Caller ensures AVX-512 is supported and vertical block pointers are valid.
    #[inline(never)]
    #[target_feature(enable = "avx512f,avx512bw,avx512vl,avx512dq,avx512cd,avx2,bmi1,bmi2,popcnt")]
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_bitmap_avx512(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) {
        // SAFETY: AVX-512 enabled.
        unsafe {
            vblock_bitmap_run(
                src,
                w,
                rows,
                bm,
                lim,
                out,
                |x| _mm512_set1_epi32(x),
                _mm512_setzero_si512(),
                |c| {
                    let u0 = vblock_load16_avx512(c.a, c.b, 0, c.cross, c.vsh, c.vrsh, c.vmask);
                    let u1 = vblock_load16_avx512(c.a, c.b, 1, c.cross, c.vsh, c.vrsh, c.vmask);
                    let (in0, in1) = (
                        _mm512_cmple_epu32_mask(u0, c.vlim),
                        _mm512_cmple_epu32_mask(u1, c.vlim),
                    );
                    let gather = |in_m, u| {
                        if c.small {
                            c.vbm0
                        } else {
                            _mm512_mask_i32gather_epi32::<4>(
                                c.vzero,
                                in_m,
                                _mm512_srli_epi32::<5>(u),
                                c.bm32.cast(),
                            )
                        }
                    };
                    let (w0, w1) = (gather(in0, u0), gather(in1, u1));
                    let m0 = _mm512_mask_test_epi32_mask(
                        in0,
                        _mm512_srlv_epi32(w0, _mm512_and_si512(u0, c.v31)),
                        c.v1,
                    );
                    let m1 = _mm512_mask_test_epi32_mask(
                        in1,
                        _mm512_srlv_epi32(w1, _mm512_and_si512(u1, c.v31)),
                        c.v1,
                    );
                    u32::from(m0) | (u32::from(m1) << 16)
                },
            );
        }
    }
}

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
mod x86_fallback {
    use core::ptr;

    use super::{range_w8_sc, vblock_scan_sc};

    /// # Safety
    /// Caller guarantees valid `p[..n]` and `out[..ceil(n/64)]`.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_range_w8_avx2(
        p: *const u8,
        n: u32,
        a: u8,
        span: u8,
        out: *mut u64,
    ) {
        // SAFETY: forwards validated pointers.
        unsafe { range_w8_sc(p, n, a, span, out) };
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn sift_cf_range_hpack_avx2(
        _packed: *const u8,
        _bits: u32,
        _n: u32,
        _a: u32,
        _span: u32,
        _out: *mut u64,
    ) -> u32 {
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn sift_cf_bitmap_hpack_avx2(
        _packed: *const u8,
        _bits: u32,
        _n: u32,
        _bm: *const u64,
        _lim: u64,
        _out: *mut u64,
    ) -> u32 {
        0
    }

    #[unsafe(no_mangle)]
    pub extern "C" fn sift_cf_set_hpack_avx2(
        _packed: *const u8,
        _bits: u32,
        _n: u32,
        _vals: *const u32,
        _nset: u32,
        _out: *mut u64,
    ) -> u32 {
        0
    }

    /// # Safety
    /// Caller guarantees valid vertical block pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_set_avx2(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) {
        // SAFETY: forwards validated pointers.
        unsafe { vblock_scan_sc(src, w, rows, vals, nset, ptr::null(), 0, out) };
    }

    /// # Safety
    /// Caller guarantees valid vertical block pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_set_avx512(
        src: *const u8,
        w: u32,
        rows: u32,
        vals: *const u32,
        nset: u32,
        out: *mut u64,
    ) {
        // SAFETY: forwards validated pointers.
        unsafe { vblock_scan_sc(src, w, rows, vals, nset, ptr::null(), 0, out) };
    }

    /// # Safety
    /// Caller guarantees valid vertical block pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_bitmap_avx2(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) {
        // SAFETY: forwards validated pointers.
        unsafe { vblock_scan_sc(src, w, rows, ptr::null(), 0, bm, lim, out) };
    }

    /// # Safety
    /// Caller guarantees valid vertical block pointers.
    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn sift_cf_vblock_bitmap_avx512(
        src: *const u8,
        w: u32,
        rows: u32,
        bm: *const u64,
        lim: u64,
        out: *mut u64,
    ) {
        // SAFETY: forwards validated pointers.
        unsafe { vblock_scan_sc(src, w, rows, ptr::null(), 0, bm, lim, out) };
    }
}

#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub use x86::{
    sift_cf_bitmap_hpack_avx2, sift_cf_range_hpack_avx2, sift_cf_range_w8_avx2,
    sift_cf_set_hpack_avx2, sift_cf_vblock_bitmap_avx2, sift_cf_vblock_bitmap_avx512,
    sift_cf_vblock_set_avx2, sift_cf_vblock_set_avx512,
};

#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
pub use x86_fallback::{
    sift_cf_bitmap_hpack_avx2, sift_cf_range_hpack_avx2, sift_cf_range_w8_avx2,
    sift_cf_set_hpack_avx2, sift_cf_vblock_bitmap_avx2, sift_cf_vblock_bitmap_avx512,
    sift_cf_vblock_set_avx2, sift_cf_vblock_set_avx512,
};

/// # Safety
/// Caller guarantees valid `p[..n]` and `out[..ceil(n/64)]`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_range_w8_neon(
    p: *const u8,
    n: u32,
    a: u8,
    span: u8,
    out: *mut u64,
) {
    // SAFETY: forwards validated pointers.
    unsafe { range_w8_sc(p, n, a, span, out) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_range_hpack_neon(
    _packed: *const u8,
    _bits: u32,
    _n: u32,
    _a: u32,
    _span: u32,
    _out: *mut u64,
) -> u32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_bitmap_hpack_neon(
    _packed: *const u8,
    _bits: u32,
    _n: u32,
    _bm: *const u64,
    _lim: u64,
    _out: *mut u64,
) -> u32 {
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_cf_set_hpack_neon(
    _packed: *const u8,
    _bits: u32,
    _n: u32,
    _vals: *const u32,
    _nset: u32,
    _out: *mut u64,
) -> u32 {
    0
}

/// # Safety
/// Caller guarantees valid vertical block pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_vblock_set_neon(
    src: *const u8,
    w: u32,
    rows: u32,
    vals: *const u32,
    nset: u32,
    out: *mut u64,
) {
    // SAFETY: forwards validated pointers.
    unsafe { vblock_scan_sc(src, w, rows, vals, nset, ptr::null(), 0, out) };
}

/// # Safety
/// Caller guarantees valid vertical block pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_vblock_bitmap_neon(
    src: *const u8,
    w: u32,
    rows: u32,
    bm: *const u64,
    lim: u64,
    out: *mut u64,
) {
    // SAFETY: forwards validated pointers.
    unsafe { vblock_scan_sc(src, w, rows, ptr::null(), 0, bm, lim, out) };
}
