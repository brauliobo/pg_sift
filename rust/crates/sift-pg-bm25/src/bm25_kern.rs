pub use crate::bitmap_abi::SiftBm25;
use core::ffi::c_int;
use core::ptr;
pub(crate) use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_simd::bm25::TfPosition;
pub(crate) const SIFT_KERN_SLOTS: usize = SIFT_OFFMASK_WORDS * 64;
/// C-ABI mirror of `SiftTfPos` in `src/bm25/query/query.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftTfPos {
    pub rank: u32,
    pub nib: u32,
    pub esc: u32,
}
const _: () =
    assert!(size_of::<SiftTfPos>() == size_of::<TfPosition>() && align_of::<SiftTfPos>() == align_of::<TfPosition>());
/// A slot of the kernel table around a decoder of `sift-simd`. With the same CPU features the decoder is inlined.
macro_rules! tf_decode_slot {
    ($(#[$feature:meta])* $name:ident = $decode:path) => {
        $(#[$feature])*
        pub(crate) unsafe extern "C" fn $name(
            tf: *mut u8,
            l1: *const u8,
            nib: *const u8,
            esc: *const u8,
            pos: *mut $crate::bm25_kern::SiftTfPos,
            count: u32,
        ) {
            // SAFETY: the slot has the contract of the decoder, and `pos` is a valid position of the same layout.
            unsafe {
                $decode(sift_simd::bm25::TfRun {
                    frequencies: tf,
                    ones: l1,
                    nibbles: nib,
                    escapes: esc,
                    position: pos.cast(),
                    count,
                })
            };
        }
    };
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) use tf_decode_slot;
tf_decode_slot!(tf_decode_scalar_rs = sift_simd::bm25::tf_decode_scalar);
/// C-ABI mirror of `SiftAttrCodes` in `src/bm25/query/query.h`.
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
/// C-ABI mirror of `SiftKernels` in `src/bm25/query/query.h`.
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
    pub bm25_sel: unsafe extern "C" fn(
        scores: *mut f32,
        mask: *const u64,
        cand: *const u64,
        npages: c_int,
        tf: *const u8,
        knorm: *const f32,
        w: f32,
    ) -> c_int,
    pub prune_gt: unsafe extern "C" fn(cand: *mut u64, scores: *const f32, npages: c_int, thr: f32) -> c_int,
    pub max_merge: unsafe extern "C" fn(scores: *mut f32, other: *const f32, mask: *const u64, npages: c_int),
    pub ub_accum: unsafe extern "C" fn(ub: *mut f32, bounds: *const u8, w: f32, n: c_int),
    pub select_gt: unsafe extern "C" fn(
        slot: *mut u16,
        vals: *mut f32,
        scores: *const f32,
        mask: *const u64,
        npages: c_int,
        theta: f32,
    ) -> c_int,
    pub attr_mask:
        unsafe extern "C" fn(mask: *mut u64, row: *const u8, width: c_int, nslots: c_int, c: *const SiftAttrCodes),
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
macro_rules! const_for {
    ($i:ident in 0..$n:expr => $body:block) => {
        let mut $i = 0usize;
        loop {
            if $i == $n {
                break;
            }
            $body
            $i += 1;
        }
    };
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) use sift_simd::bm25::EXPAND as LUT_EXPAND;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) const LUT_COMPRESS: [[u8; 8]; 256] = {
    let mut table = [[0u8; 8]; 256];
    const_for!(m in 0..256 => {
        let mut pos = 0usize;
        const_for!(b in 0..8 => {
            if ((m >> b) & 1) != 0 {
                table[m][pos] = b as u8;
                pos += 1;
            }
        });
    });
    table
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
pub(crate) const LUT_SHIFT16: [[u8; 16]; 8] = {
    let mut table = [[0x80u8; 16]; 8];
    const_for!(sh in 0..8 => {
        const_for!(j in 0..16 => {
            if (j / 2) + sh < 8 {
                table[sh][j] = (j + 2 * sh) as u8;
            }
        });
    });
    table
};
#[inline(always)]
pub(crate) unsafe fn ld64(p: *const u8) -> u64 {
    unsafe { ptr::read_unaligned(p.cast::<u64>()) }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(crate) unsafe fn block_sel_slices<'a>(
    scores: *mut f32,
    mask: *const u64,
    cand: *const u64,
    knorm: *const f32,
    npages: c_int,
) -> (
    &'a mut [[f32; SIFT_KERN_SLOTS]],
    &'a [[f32; SIFT_KERN_SLOTS]],
    &'a [[u64; SIFT_OFFMASK_WORDS]],
    &'a [[u64; SIFT_OFFMASK_WORDS]],
) {
    let np = npages.max(0) as usize;
    unsafe {
        (
            sift_pg_base::guard::opt_slice_mut(scores, np * SIFT_KERN_SLOTS).as_chunks_mut::<SIFT_KERN_SLOTS>().0,
            sift_pg_base::guard::opt_slice(knorm, np * SIFT_KERN_SLOTS).as_chunks::<SIFT_KERN_SLOTS>().0,
            sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0,
            sift_pg_base::guard::opt_slice(cand, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0,
        )
    }
}
#[cfg(not(feature = "simd-none"))]
macro_rules! bm25_simd_io {
    (
        $(load $f:literal $n:ident([$t:ty; $k:literal]) -> $v:ty = $i:ident;)*
        $(store $sf:literal $sn:ident([$st:ty; $sk:literal], $sv:ty) = $si:ident;)*
        $(mstore $mf:literal $mn:ident([$mt:ty; $mk:literal], $mm:ty, $mv:ty) = $mi:ident;)*
    ) => {
        $(#[inline] #[target_feature(enable = $f)] fn $n(s: &[$t; $k]) -> $v { unsafe { $i(s.as_ptr().cast()) } })*
        $(#[inline] #[target_feature(enable = $sf)] fn $sn(d: &mut [$st; $sk], v: $sv) { unsafe { $si(d.as_mut_ptr().cast(), v) } })*
        $(#[inline] #[target_feature(enable = $mf)] fn $mn(d: &mut [$mt; $mk], m: $mm, v: $mv) { unsafe { $mi(d.as_mut_ptr().cast(), m, v) } })*
    };
}
#[cfg(not(feature = "simd-none"))]
pub(crate) use bm25_simd_io;
macro_rules! ub_accum_slot {
    ($(#[$feat:meta])* $vis:vis $name:ident = $inner:path) => {
        #[inline(never)]
        $(#[$feat])*
        $vis unsafe extern "C" fn $name(ub: *mut f32, bounds: *const u8, w: f32, n: core::ffi::c_int) {
            let len = n.max(0) as usize;
            unsafe {
                $inner(
                    sift_pg_base::guard::opt_slice_mut(ub, len),
                    sift_pg_base::guard::opt_slice(bounds, len),
                    w,
                );
            }
        }
    };
}
#[cfg(not(feature = "simd-none"))]
pub(crate) use ub_accum_slot;
#[cfg(not(feature = "simd-none"))]
#[inline(always)]
pub(crate) unsafe fn prune_gt_slices<'a>(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
) -> (&'a mut [[u64; SIFT_OFFMASK_WORDS]], &'a [[f32; SIFT_KERN_SLOTS]]) {
    let np = npages.max(0) as usize;
    unsafe {
        (
            sift_pg_base::guard::opt_slice_mut(cand, np * SIFT_OFFMASK_WORDS).as_chunks_mut::<SIFT_OFFMASK_WORDS>().0,
            sift_pg_base::guard::opt_slice(scores, np * SIFT_KERN_SLOTS).as_chunks::<SIFT_KERN_SLOTS>().0,
        )
    }
}
#[cfg(not(feature = "simd-none"))]
#[inline(always)]
pub(crate) unsafe fn max_merge_slices<'a>(
    scores: *mut f32,
    other: *const f32,
    mask: *const u64,
    npages: c_int,
) -> (&'a mut [[f32; SIFT_KERN_SLOTS]], &'a [[f32; SIFT_KERN_SLOTS]], &'a [[u64; SIFT_OFFMASK_WORDS]]) {
    let np = npages.max(0) as usize;
    unsafe {
        (
            sift_pg_base::guard::opt_slice_mut(scores, np * SIFT_KERN_SLOTS).as_chunks_mut::<SIFT_KERN_SLOTS>().0,
            sift_pg_base::guard::opt_slice(other, np * SIFT_KERN_SLOTS).as_chunks::<SIFT_KERN_SLOTS>().0,
            sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0,
        )
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(crate) unsafe fn select_gt_slices<'a>(
    slot: *mut u16,
    vals: *mut f32,
    scores: *const f32,
    mask: *const u64,
    npages: c_int,
) -> (&'a mut [u16], &'a mut [f32], &'a [[f32; SIFT_KERN_SLOTS]], &'a [[u64; SIFT_OFFMASK_WORDS]]) {
    let np = npages.max(0) as usize;
    let slots = np * SIFT_KERN_SLOTS;
    unsafe {
        (
            sift_pg_base::guard::opt_slice_mut(slot, slots),
            sift_pg_base::guard::opt_slice_mut(vals, slots),
            sift_pg_base::guard::opt_slice(scores, slots).as_chunks::<SIFT_KERN_SLOTS>().0,
            sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0,
        )
    }
}
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[inline(always)]
pub(crate) fn select_gt_tail(slot: &mut [u16], vals: &mut [f32], n: &mut usize, s: usize, sc_b: &[f32], mut m: u32) {
    while m != 0 {
        let bit = m.trailing_zeros() as usize;
        slot[*n] = (s + bit) as u16;
        vals[*n] = sc_b[bit];
        *n += 1;
        m &= m - 1;
    }
}
#[cfg(not(feature = "simd-none"))]
#[inline(always)]
pub(crate) unsafe fn for_each_knorm_byte(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
    mut bytes_nz: impl FnMut(&[u64; SIFT_OFFMASK_WORDS]) -> u64,
    mut on_byte: impl FnMut(&mut [f32; 8], &[u16], usize, u32, f32, f32),
) {
    let np = npages.max(0) as usize;
    unsafe {
        let (c0, c1) = ((*bm).c0, (*bm).c1);
        let kn_pages =
            sift_pg_base::guard::opt_slice_mut(knorm, np * SIFT_KERN_SLOTS).as_chunks_mut::<SIFT_KERN_SLOTS>().0;
        let m_pages = sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0;
        let dl_ptrs = sift_pg_base::guard::opt_slice(dl, np);
        for ((kp, pm), &row_ptr) in kn_pages.iter_mut().zip(m_pages).zip(dl_ptrs) {
            let mut nz = bytes_nz(pm);
            if nz == 0 {
                continue;
            }
            let hb = 63 - nz.leading_zeros() as usize;
            let last = hb * 8 + 31 - (((pm[hb >> 3] >> ((hb & 7) * 8)) & 0xFF) as u32).leading_zeros() as usize;
            let row = sift_pg_base::guard::opt_slice(row_ptr, last + 1);
            let kp_b = kp.as_chunks_mut::<8>().0;
            while nz != 0 {
                let b = (nz.trailing_zeros() as usize) & 63;
                let k = ((pm[b >> 3] >> ((b * 8) & 63)) & 0xFF) as u32;
                on_byte(&mut kp_b[b], row, b * 8, k, c0, c1);
                nz &= nz - 1;
            }
        }
    }
}
#[inline(always)]
pub(crate) unsafe fn call_expand(
    dst: *mut u64,
    mask: *const u64,
    base: *const u64,
    rankbits: *const u64,
    pos: u32,
    nwords: c_int,
    f: impl FnOnce(&mut [u64], &sift_simd::bm25::ExpandPdep<'_>) -> u32,
) -> c_int {
    let nw = nwords.max(0) as usize;
    if nw == 0 {
        return 0;
    }
    unsafe {
        let base_s = sift_pg_base::guard::opt_slice(base, nw);
        let total: u32 = base_s.iter().map(|b| b.count_ones()).sum();
        let rb_words = if total == 0 { 0 } else { (pos as usize + total as usize).div_ceil(64) };
        let input = sift_simd::bm25::ExpandPdep {
            mask: sift_pg_base::guard::opt_slice(mask, nw),
            base: base_s,
            rankbits: sift_pg_base::guard::opt_slice(rankbits, rb_words),
            pos,
        };
        f(sift_pg_base::guard::opt_slice_mut(dst, nw), &input) as i32
    }
}
#[inline(always)]
pub(crate) fn bm25_one(w: f32, tf: u8, knorm: f32) -> f32 {
    let tf_f = f32::from(tf);
    w * (tf_f / (tf_f + knorm))
}
pub(crate) unsafe extern "C" fn expand_scalar_rs(
    out: *mut u64,
    mask: *const u64,
    base: *const u64,
    rankbits: *const u64,
    pos: u32,
    nwords: c_int,
) -> c_int {
    unsafe { call_expand(out, mask, base, rankbits, pos, nwords, sift_simd::bm25::expand_pdep_scalar) }
}
pub(crate) unsafe extern "C" fn knorm_scalar_rs(
    knorm: *mut f32,
    dl: *const *const u16,
    mask: *const u64,
    npages: c_int,
    bm: *const SiftBm25,
) {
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
    r as i32
}
pub(crate) unsafe extern "C" fn prune_gt_scalar_rs(
    cand: *mut u64,
    scores: *const f32,
    npages: c_int,
    thr: f32,
) -> c_int {
    let mut n = 0i32;
    let nwords = (npages.max(0) as usize) * SIFT_OFFMASK_WORDS;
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
ub_accum_slot!(pub(crate) ub_accum_scalar_rs = sift_simd::bm25::ub_accum_scalar);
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
    n as i32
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
    unsafe {
        let codes = &*c;
        let len1 = codes.hi1.wrapping_sub(codes.lo1);
        let len2 = codes.hi2.wrapping_sub(codes.lo2);
        let nslots_u = nslots.max(0) as usize;
        for w in 0..nslots_u.div_ceil(64) {
            let mut pass = !0u64;
            for i in 0..64.min(nslots_u - w * 64) {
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
            }
            *mask.add(w) &= pass;
        }
    }
}
const BM25_TABLE_SCALAR: SiftBm25Kernels = SiftBm25Kernels {
    expand: expand_scalar_rs,
    tf_decode: tf_decode_scalar_rs,
    knorm: knorm_scalar_rs,
    bm25_sel: bm25_sel_scalar_rs,
    prune_gt: prune_gt_scalar_rs,
    max_merge: max_merge_scalar_rs,
    ub_accum: ub_accum_scalar_rs,
    select_gt: select_gt_scalar_rs,
    attr_mask: attr_mask_scalar_rs,
};
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2: SiftBm25Kernels = super::bm25_kern_avx2::BM25_TABLE_AVX2;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2_nopdep: SiftBm25Kernels = super::bm25_kern_avx2::BM25_TABLE_AVX2_NOPDEP;
#[cfg(all(not(feature = "simd-none"), target_arch = "x86_64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx512: SiftBm25Kernels = super::bm25_kern_avx512::BM25_TABLE_AVX512;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2: SiftBm25Kernels = BM25_TABLE_SCALAR;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx2_nopdep: SiftBm25Kernels = BM25_TABLE_SCALAR;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "x86_64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_avx512: SiftBm25Kernels = BM25_TABLE_SCALAR;
#[cfg(all(not(feature = "simd-none"), target_arch = "aarch64"))]
#[unsafe(no_mangle)]
pub static sift_kernels_neon: SiftBm25Kernels = super::bm25_kern_neon::BM25_TABLE_NEON;
#[cfg(not(all(not(feature = "simd-none"), target_arch = "aarch64")))]
#[unsafe(no_mangle)]
pub static sift_kernels_neon: SiftBm25Kernels = BM25_TABLE_SCALAR;
