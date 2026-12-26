//! C-ABI FFI exports for vertical 32x32 bit-packed compressed filter kernels
//! (`sift_cf_for_vert`, `sift_cf_dict_vert`, `sift_cf_delta_vert`), replacing the
//! vertical half of `src/col/granule/cfilt/kern.c`.

use core::ptr;
use core::slice;

use crate::f2_store::codec::cfilt_kern::range_width_u32;
use crate::f2_store::codec::cfilt_types::{
    SiftCfBounds, SiftCfKind, SiftCfResult, SiftCfTest, active_cf_simd, bitmap_has, bounds_verdict,
    cfstat_add, collect_set_offsets, finish_live, invert_bits, is_range, offset_window,
    preflight_bits_n, prepare_out_and_live, set_bitmap, test_to_rust, width_mask, words_of,
};

const VROWS: u32 = 32;
const VBLOCK: u32 = VROWS * 32;
const VBLOCK_WORDS: usize = (VBLOCK / 64) as usize;

/// C-ABI mirror of `SiftCfForVert` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfForVert {
    pub base: i64,
    pub bits: u8,
    pub n: u32,
    pub words: *const u8,
    pub range: SiftCfBounds,
    pub live: *const u64,
}

/// C-ABI mirror of `SiftCfDeltaVert` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfDeltaVert {
    pub first: i64,
    pub step: i64,
    pub bits: u8,
    pub n: u32,
    pub check: *const u8,
    pub words: *const u8,
    pub range: SiftCfBounds,
    pub live: *const u64,
}

/// C-ABI mirror of `SiftCfDictVert` in `src/col/granule/cfilt/kern.h`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftCfDictVert {
    pub dict_n: u32,
    pub bits: u8,
    pub n: u32,
    pub words: *const u8,
    pub match_bits: *const u64,
    pub live: *const u64,
}

unsafe fn cf_unpack_rows(src: *const u8, w: u32, rows: u32, dst: &mut [u32; VBLOCK as usize]) {
    let mask = if w >= 32 { u32::MAX } else { (1u32 << w) - 1 };
    for r in 0..rows {
        let bp = r * w;
        let sh = bp & 31;
        // SAFETY: `src` holds at least `ceil(rows * w / 32) * 128` bytes.
        let a = unsafe { src.add(((bp >> 5) as usize) * 128) };
        let d = &mut dst[(r as usize) * 32..(r as usize) * 32 + 32];
        if sh + w > 32 {
            // SAFETY: crossing row reads from `a + 128`, within the block's packed words.
            let b = unsafe { a.add(128) };
            for (l, slot) in d.iter_mut().enumerate() {
                // SAFETY: `4 * l + 4 <= 128`, unaligned u32 read supported.
                let (x, y) = unsafe {
                    (
                        u32::from_le(ptr::read_unaligned(a.add(4 * l).cast::<u32>())),
                        u32::from_le(ptr::read_unaligned(b.add(4 * l).cast::<u32>())),
                    )
                };
                *slot = ((x >> sh) | (y << (32 - sh))) & mask;
            }
        } else {
            for (l, slot) in d.iter_mut().enumerate() {
                // SAFETY: `4 * l + 4 <= 128`, unaligned u32 read supported.
                let x = unsafe { u32::from_le(ptr::read_unaligned(a.add(4 * l).cast::<u32>())) };
                *slot = (x >> sh) & mask;
            }
        }
    }
}

#[inline]
fn vblock_is_live(live: Option<&[u64]>, blk: u32, n: u32) -> bool {
    let Some(lv) = live else {
        return true;
    };
    let w0 = (blk as usize) * VBLOCK_WORDS;
    let w1 = (w0 + VBLOCK_WORDS).min(words_of(n));
    lv[w0..w1].iter().any(|&w| w != 0)
}

/// # Safety
/// `c`, `t`, and `out` (with `ceil(c.n / 64)` writable `u64`s) must be valid.
pub unsafe extern "C" fn sift_cf_for_vert(
    c: *const SiftCfForVert,
    t: *const SiftCfTest,
    out: *mut u64,
) -> SiftCfResult {
    if c.is_null() || t.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees valid `c` and `t`.
    let (cf, test) = unsafe { (&*c, &*t) };
    let bits = u32::from(cf.bits);
    if !(1..=32).contains(&bits) {
        return SiftCfResult::Unsupported;
    }
    if cf.n == 0 {
        return SiftCfResult::False;
    }
    let bv = bounds_verdict(test, &cf.range);
    if bv != SiftCfResult::Bits {
        return bv;
    }
    let (a, span) = if is_range(test) {
        match offset_window(test, cf.base, width_mask(bits)) {
            Ok(w) => w,
            Err(res) => return res,
        }
    } else {
        (0, 0)
    };
    let bm = set_bitmap(test, cf.base, width_mask(bits), &cf.range);
    let mut vals = [0u32; 16];
    let mut nvals = 0u32;
    if bm.is_none()
        && (test.kind == SiftCfKind::Set || test.kind == SiftCfKind::NSet)
        && test.nset <= 16
    {
        nvals = collect_set_offsets(test, cf.base, bits, &mut vals);
        if nvals == 0 {
            return if test.kind == SiftCfKind::Set {
                SiftCfResult::False
            } else {
                SiftCfResult::True
            };
        }
    }
    if out.is_null() || cf.words.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees `out` and optional `cf.live` hold `words_of(cf.n)` words.
    let (out_slice, live) = unsafe { prepare_out_and_live(out, cf.live, cf.n) };
    let rt = test_to_rust(test);
    let mut tmp = [0u32; VBLOCK as usize];
    let nblks = cf.n.div_ceil(VBLOCK);

    for blk in 0..nblks {
        if !vblock_is_live(live, blk, cf.n) {
            cfstat_add(4, 1);
            continue;
        }
        cfstat_add(2, 1);
        cfstat_add(3, 1);
        let cnt = VBLOCK.min(cf.n - blk * VBLOCK);
        let rows = cnt.div_ceil(32);
        // SAFETY: block `blk` starts at `blk * VROWS * bits * 4` bytes inside `cf.words`.
        let bsrc = unsafe {
            cf.words
                .add((blk as usize) * (VROWS as usize) * (bits as usize) * 4)
        };
        let w0 = (blk as usize) * VBLOCK_WORDS;
        let bout_nw = words_of(cnt);
        let bout = &mut out_slice[w0..w0 + bout_nw];

        if is_range(test) {
            // SAFETY: `bsrc` holds `rows` vertical-packed rows of width `bits`.
            unsafe { cf_unpack_rows(bsrc, bits, rows, &mut tmp) };
            // SAFETY: `tmp` holds `cnt` `u32` values (`4 * cnt` LE bytes on LE hosts).
            let tmp_bytes =
                unsafe { slice::from_raw_parts(tmp.as_ptr().cast::<u8>(), (cnt as usize) * 4) };
            range_width_u32(tmp_bytes, cnt, a as u32, span as u32, bout);
        } else if bm.is_some()
            || (test.kind == SiftCfKind::Member && cf.base == 0 && test.nmember > 0)
        {
            let (mb_ptr, mlim) = match bm {
                Some((ref b, lim)) => (b.as_ptr(), lim),
                None => (test.member, u64::from(test.nmember - 1)),
            };
            cfstat_add(8, 1);
            // SAFETY: delegates to `sift_cf_simd->vblock_bitmap` with valid block pointers.
            unsafe {
                (active_cf_simd().vblock_bitmap)(bsrc, bits, rows, mb_ptr, mlim, bout.as_mut_ptr())
            };
        } else if nvals > 0 {
            cfstat_add(7, 1);
            // SAFETY: delegates to `sift_cf_simd->vblock_set` with valid block pointers.
            unsafe {
                (active_cf_simd().vblock_set)(
                    bsrc,
                    bits,
                    rows,
                    vals.as_ptr(),
                    nvals,
                    bout.as_mut_ptr(),
                )
            };
        } else {
            // SAFETY: `bsrc` holds `rows` vertical-packed rows of width `bits`.
            unsafe { cf_unpack_rows(bsrc, bits, rows, &mut tmp) };
            for (j, &off) in tmp.iter().take(cnt as usize).enumerate() {
                let v = (cf.base as u64).wrapping_add(u64::from(off)) as i64;
                bout[j >> 6] |= u64::from(rt.test_value(v)) << (j & 63);
            }
        }
    }

    if test.kind == SiftCfKind::NRange
        || ((bm.is_some() || nvals > 0) && test.kind == SiftCfKind::NSet)
    {
        invert_bits(out_slice, cf.n);
    }
    finish_live(out_slice, live, cf.n)
}

/// # Safety
/// `c`, `t`, and `out` (with `ceil(c.n / 64)` writable `u64`s) must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_cf_delta_vert(
    c: *const SiftCfDeltaVert,
    t: *const SiftCfTest,
    out: *mut u64,
) -> SiftCfResult {
    if c.is_null() || t.is_null() {
        return SiftCfResult::Unsupported;
    }
    // SAFETY: caller guarantees valid `c` and `t`.
    let (dv, test) = unsafe { (&*c, &*t) };
    let bits = u32::from(dv.bits);
    if let Some(early) = preflight_bits_n(bits, 32, dv.n) {
        return early;
    }
    let min_step = i128::from(dv.step);
    let max_step = min_step + i128::from((1u64 << bits) - 1);
    let asc = min_step >= 0;
    let desc = max_step <= 0;
    let bv = bounds_verdict(test, &dv.range);
    if bv != SiftCfResult::Bits {
        return bv;
    }
    if out.is_null() || (bits > 0 && dv.words.is_null()) {
        return SiftCfResult::Unsupported;
    }
    let nblks = dv.n.div_ceil(VBLOCK);
    let mut first = Vec::with_capacity(nblks as usize);
    first.push(dv.first);
    let mut directed = asc || desc;
    for b in 1..nblks {
        // SAFETY: caller guarantees `dv.check` holds `(nblks - 1) * 8` readable bytes.
        let v = unsafe {
            i64::from_le(ptr::read_unaligned(
                dv.check.add(((b - 1) as usize) * 8).cast::<i64>(),
            ))
        };
        let prev = first[(b - 1) as usize];
        directed = directed && if asc { v >= prev } else { v <= prev };
        first.push(v);
    }
    let bm = if dv.range.known && test.kind == SiftCfKind::Set {
        let span = (dv.range.vmax as u64).wrapping_sub(dv.range.vmin as u64);
        set_bitmap(test, dv.range.vmin, span, &dv.range)
    } else {
        None
    };

    // SAFETY: caller guarantees `out` and optional `dv.live` hold `words_of(dv.n)` words.
    let (out_slice, live) = unsafe { prepare_out_and_live(out, dv.live, dv.n) };
    let rt = test_to_rust(test);
    let fast = is_range(test) && test.lo <= test.hi;
    let span = (test.hi as u64).wrapping_sub(test.lo as u64);
    let mut tmp = [0u32; VBLOCK as usize];

    for b in 0..nblks {
        let from = b * VBLOCK;
        let cnt = VBLOCK.min(dv.n - from);
        let is_last = b + 1 == nblks;
        if !vblock_is_live(live, b, dv.n) {
            cfstat_add(4, 1);
            continue;
        }
        let fb = first[b as usize];
        let steps = if is_last { cnt - 1 } else { cnt };
        let end = i128::from(fb) + i128::from(steps) * if asc { max_step } else { min_step };
        let bounded = directed && end >= i128::from(i64::MIN) && end <= i128::from(i64::MAX);
        if bounded {
            let (lo_end, hi_end) = if asc {
                (
                    fb,
                    if is_last {
                        end as i64
                    } else {
                        first[(b + 1) as usize]
                    },
                )
            } else {
                (
                    if is_last {
                        end as i64
                    } else {
                        first[(b + 1) as usize]
                    },
                    fb,
                )
            };
            let blk_bounds = SiftCfBounds {
                known: true,
                vmin: lo_end,
                vmax: hi_end,
            };
            match bounds_verdict(test, &blk_bounds) {
                SiftCfResult::False => continue,
                SiftCfResult::True => {
                    for j in 0..cnt {
                        let idx = (from + j) as usize;
                        out_slice[idx >> 6] |= 1u64 << (idx & 63);
                    }
                    continue;
                }
                _ => {}
            }
        }
        cfstat_add(2, 1);
        cfstat_add(3, 1);
        if bits > 0 {
            let rows = cnt.div_ceil(32);
            // SAFETY: block `b` lies within `dv.words`.
            let bsrc = unsafe {
                dv.words
                    .add((b as usize) * (VROWS as usize) * (bits as usize) * 4)
            };
            // SAFETY: `bsrc` holds `rows` packed rows of width `bits`.
            unsafe { cf_unpack_rows(bsrc, bits, rows, &mut tmp) };
        } else {
            tmp[..cnt as usize].fill(0);
        }
        let mut run = fb as u64;
        for (j, &delta) in tmp.iter().take(cnt as usize).enumerate() {
            if j > 0 {
                run = run
                    .wrapping_add(dv.step as u64)
                    .wrapping_add(u64::from(delta));
            }
            let hit = if fast {
                (run.wrapping_sub(test.lo as u64) <= span) == (test.kind == SiftCfKind::Range)
            } else if let Some((ref bm_words, lim)) = bm {
                bitmap_has(bm_words, lim, run.wrapping_sub(dv.range.vmin as u64))
            } else {
                rt.test_value(run as i64)
            };
            let idx = (from as usize) + j;
            out_slice[idx >> 6] |= u64::from(hit) << (idx & 63);
        }
    }
    finish_live(out_slice, live, dv.n)
}
