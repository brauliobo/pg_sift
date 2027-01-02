pub use crate::bitmap_abi::SiftBm25;
#[cfg(not(feature = "simd-none"))]
use crate::seg_abi::OffsetMask;
use core::ffi::c_int;
pub(crate) use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_simd::bm25::TfPosition;
pub(crate) const SIFT_KERN_SLOTS: usize = SIFT_OFFMASK_WORDS * 64;
pub use sift_bm25::posting::tf::CTfPos as SiftTfPos;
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
pub(crate) fn ld64(p: &[u8]) -> u64 {
    u64::from_le_bytes(p.as_chunks::<8>().0[0])
}
#[cfg(not(feature = "simd-none"))]
macro_rules! kernel_pages {
    (scores $scores:expr, $np:expr) => { opt_slice($scores, $np * SIFT_KERN_SLOTS).as_chunks::<SIFT_KERN_SLOTS>().0 };
    (output $scores:expr, $np:expr) => { opt_slice_mut($scores, $np * SIFT_KERN_SLOTS).as_chunks_mut::<SIFT_KERN_SLOTS>().0 };
    (mask $mask:expr, $np:expr) => { opt_slice($mask, $np * SIFT_OFFMASK_WORDS).as_chunks::<SIFT_OFFMASK_WORDS>().0 };
    (merge $scores:expr, $other:expr, $mask:expr, $np:expr) => {
        (kernel_pages!(output $scores, $np), kernel_pages!(scores $other, $np), kernel_pages!(mask $mask, $np))
    };
    (select $scores:expr, $knorm:expr, $mask:expr, $cand:expr, $np:expr) => {
        (kernel_pages!(output $scores, $np), kernel_pages!(scores $knorm, $np), kernel_pages!(mask $mask, $np), kernel_pages!(mask $cand, $np))
    };
    (above $slot:expr, $vals:expr, $scores:expr, $mask:expr, $np:expr) => {{
        let slots = $np * SIFT_KERN_SLOTS;
        (opt_slice_mut($slot, slots), opt_slice_mut($vals, slots), kernel_pages!(scores $scores, $np), kernel_pages!(mask $mask, $np))
    }};
    (norm $knorm:expr, $mask:expr, $dl:expr, $np:expr) => {
        (kernel_pages!(output $knorm, $np), kernel_pages!(mask $mask, $np), opt_slice($dl, $np))
    };
}
#[cfg(not(feature = "simd-none"))]
pub(crate) use kernel_pages;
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
pub(crate) fn prune_gt_slices<'a>(
    cand: &'a mut [u64],
    scores: &'a [f32],
) -> (&'a mut [OffsetMask], &'a [[f32; SIFT_KERN_SLOTS]]) {
    (cand.as_chunks_mut::<SIFT_OFFMASK_WORDS>().0, scores.as_chunks::<SIFT_KERN_SLOTS>().0)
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
pub(crate) fn for_each_knorm_byte<'a>(
    kn_pages: &mut [[f32; SIFT_KERN_SLOTS]],
    m_pages: &[OffsetMask],
    bm: &SiftBm25,
    mut row_at: impl FnMut(usize, usize) -> &'a [u16],
    mut bytes_nz: impl FnMut(&OffsetMask) -> u64,
    mut on_byte: impl FnMut(&mut [f32; 8], &[u16], usize, u32, f32, f32),
) {
    let (c0, c1) = (bm.c0, bm.c1);
    for (page, (kp, pm)) in kn_pages.iter_mut().zip(m_pages).enumerate() {
        let mut nz = bytes_nz(pm);
        if nz == 0 {
            continue;
        }
        let hb = 63 - nz.leading_zeros() as usize;
        let last = hb * 8 + 31 - (((pm[hb >> 3] >> ((hb & 7) * 8)) & 0xFF) as u32).leading_zeros() as usize;
        let row = row_at(page, last + 1);
        let kp_b = kp.as_chunks_mut::<8>().0;
        while nz != 0 {
            let b = (nz.trailing_zeros() as usize) & 63;
            let k = ((pm[b >> 3] >> ((b * 8) & 63)) & 0xFF) as u32;
            on_byte(&mut kp_b[b], row, b * 8, k, c0, c1);
            nz &= nz - 1;
        }
    }
}
#[inline(always)]
pub(crate) fn call_expand(
    dst: &mut [u64],
    mask: &[u64],
    base: &[u64],
    rankbits: &[u64],
    pos: u32,
    f: impl FnOnce(&mut [u64], &sift_simd::bm25::ExpandPdep<'_>) -> u32,
) -> c_int {
    if dst.is_empty() {
        return 0;
    }
    let total: u32 = base.iter().map(|b| b.count_ones()).sum();
    let rb_words = if total == 0 { 0 } else { (pos as usize + total as usize).div_ceil(64) };
    let input = sift_simd::bm25::ExpandPdep { mask, base, rankbits: &rankbits[..rb_words.min(rankbits.len())], pos };
    f(dst, &input) as i32
}
#[inline(always)]
pub(crate) fn bm25_one(w: f32, tf: u8, knorm: f32) -> f32 {
    let tf_f = f32::from(tf);
    w * (tf_f / (tf_f + knorm))
}
crate::bm25_c_api! {
    pub(crate) unsafe extern "C" fn expand_scalar_rs(
        out: *mut u64,
        mask: *const u64,
        base: *const u64,
        rankbits: *const u64,
        pos: u32,
        nwords: c_int,
    ) -> c_int {
        let nw = nwords.max(0) as usize;
        let base_sl = sift_pg_base::guard::opt_slice(base, nw);
        let total: u32 = base_sl.iter().map(|b| b.count_ones()).sum();
        let rb = if total == 0 { 0 } else { (pos as usize + total as usize).div_ceil(64) };
        call_expand(
            sift_pg_base::guard::opt_slice_mut(out, nw),
            sift_pg_base::guard::opt_slice(mask, nw),
            base_sl,
            sift_pg_base::guard::opt_slice(rankbits, rb),
            pos,
            sift_simd::bm25::expand_pdep_scalar,
        )
    }
    pub(crate) unsafe extern "C" fn knorm_scalar_rs(
        knorm: *mut f32,
        dl: *const *const u16,
        mask: *const u64,
        npages: c_int,
        bm: *const SiftBm25,
    ) {
        let b = &*bm;
        let np = npages.max(0) as usize;
        let knorm_sl = sift_pg_base::guard::opt_slice_mut(knorm, np * SIFT_KERN_SLOTS);
        let dl_sl = sift_pg_base::guard::opt_slice(dl, np);
        for_each_mask_bit(sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS), |_, _, s| {
            let row = sift_pg_base::guard::opt_slice(dl_sl[s / SIFT_KERN_SLOTS], SIFT_KERN_SLOTS);
            knorm_sl[s] = b.c0 + b.c1 * f32::from(row[s % SIFT_KERN_SLOTS]);
        });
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
        let np = npages.max(0) as usize;
        let nwords = np * SIFT_OFFMASK_WORDS;
        let scores_sl = sift_pg_base::guard::opt_slice_mut(scores, np * SIFT_KERN_SLOTS);
        let knorm_sl = sift_pg_base::guard::opt_slice(knorm, np * SIFT_KERN_SLOTS);
        let cand_sl = sift_pg_base::guard::opt_slice(cand, nwords);
        let tf_sl = (!tf.is_null()).then(|| sift_pg_base::guard::opt_slice(tf, np * SIFT_KERN_SLOTS));
        for_each_mask_bit(sift_pg_base::guard::opt_slice(mask, nwords), |word, bit, s| {
            if ((cand_sl[word] >> bit) & 1) != 0 {
                scores_sl[s] += bm25_one(w, tf_sl.map_or(1, |s| s[r]), knorm_sl[s]);
            }
            r += 1;
        });
        r as i32
    }
    pub(crate) unsafe extern "C" fn prune_gt_scalar_rs(
        cand: *mut u64,
        scores: *const f32,
        npages: c_int,
        thr: f32,
    ) -> c_int {
        let mut n = 0i32;
        let np = npages.max(0) as usize;
        let cand_sl = sift_pg_base::guard::opt_slice_mut(cand, np * SIFT_OFFMASK_WORDS);
        let scores_sl = sift_pg_base::guard::opt_slice(scores, np * SIFT_KERN_SLOTS);
        for (word, slot) in cand_sl.iter_mut().enumerate() {
            let mut m = *slot;
            let mut keep = m;
            while m != 0 {
                let bit = m.trailing_zeros() as usize;
                if scores_sl[word * 64 + bit] > thr {
                    n += 1;
                } else {
                    keep &= !(1u64 << bit);
                }
                m &= m - 1;
            }
            *slot = keep;
        }
        n
    }
    pub(crate) unsafe extern "C" fn max_merge_scalar_rs(
        scores: *mut f32,
        other: *const f32,
        mask: *const u64,
        npages: c_int,
    ) {
        let np = npages.max(0) as usize;
        let scores_sl = sift_pg_base::guard::opt_slice_mut(scores, np * SIFT_KERN_SLOTS);
        let other_sl = sift_pg_base::guard::opt_slice(other, np * SIFT_KERN_SLOTS);
        for_each_mask_bit(sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS), |_, _, s| {
            let (a, b) = (scores_sl[s], other_sl[s]);
            scores_sl[s] = if a > b { a } else { b };
        });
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
        let np = npages.max(0) as usize;
        let nslots = np * SIFT_KERN_SLOTS;
        let slot_sl = sift_pg_base::guard::opt_slice_mut(slot, nslots);
        let vals_sl = sift_pg_base::guard::opt_slice_mut(vals, nslots);
        let scores_sl = sift_pg_base::guard::opt_slice(scores, nslots);
        for_each_mask_bit(sift_pg_base::guard::opt_slice(mask, np * SIFT_OFFMASK_WORDS), |_, _, s| {
            let v = scores_sl[s];
            if v > theta {
                slot_sl[n] = s as u16;
                vals_sl[n] = v;
                n += 1;
            }
        });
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
        let codes = &*c;
        let len1 = codes.hi1.wrapping_sub(codes.lo1);
        let len2 = codes.hi2.wrapping_sub(codes.lo2);
        let nslots_u = nslots.max(0) as usize;
        let mask_sl = sift_pg_base::guard::opt_slice_mut(mask, nslots_u.div_ceil(64));
        let table_sl =
            (!codes.table.is_null()).then(|| sift_pg_base::guard::opt_slice(codes.table, codes.unk as usize + 1));
        let row_bytes = sift_pg_base::guard::opt_slice(row, (nslots_u * width as usize).div_ceil(8) + 8);
        for (w, mslot) in mask_sl.iter_mut().enumerate() {
            let mut pass = !0u64;
            for i in 0..64.min(nslots_u - w * 64) {
                let bit = ((w * 64 + i) as u64) * u64::from(wbits);
                let raw = ld64(&row_bytes[(bit >> 3) as usize..]);
                let code = (raw >> (bit & 7)) & lim;
                let ok = if let Some(tab) = table_sl {
                    tab[code.min(codes.unk) as usize] != 0
                } else {
                    code.wrapping_sub(codes.lo1) <= len1 || code.wrapping_sub(codes.lo2) <= len2
                };
                if !ok && code != codes.unk {
                    pass &= !(1u64 << i);
                }
            }
            *mslot &= pass;
        }
    }
}
#[inline(always)]
fn for_each_mask_bit(mask: &[u64], mut f: impl FnMut(usize, usize, usize)) {
    for (word, &bits) in mask.iter().enumerate() {
        let mut m = bits;
        while m != 0 {
            let bit = m.trailing_zeros() as usize;
            f(word, bit, word * 64 + bit);
            m &= m - 1;
        }
    }
}
ub_accum_slot!(pub(crate) ub_accum_scalar_rs = sift_simd::bm25::ub_accum_scalar);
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
