use crate::f2::storage::codec::cfilt::types::{
    SiftCfBounds, SiftCfResult, SiftCfTest, bitmap_has, bounds_verdict, cfstat_add, finish_live, is_range, set_bitmap,
    test_to_rust, words_of,
};
use sift_codec::kernels::{cc_words, pack_stride, unpack32_bytes_u32};
use sift_granule::cfilt::{CfKind, CfTest};
const VROWS: u32 = 32;
const VBLOCK: u32 = VROWS * 32;
const VBLOCK_WORDS: usize = (VBLOCK / 64) as usize;
/// C-ABI mirror of `SiftCfDeltaVert` in `src/col/f2/portable.h`.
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
#[inline]
fn vblock_is_live(live: Option<&[u64]>, blk: u32, n: u32) -> bool {
    let Some(lv) = live else {
        return true;
    };
    let w0 = (blk as usize) * VBLOCK_WORDS;
    let w1 = (w0 + VBLOCK_WORDS).min(words_of(n));
    lv[w0..w1].iter().any(|&w| w != 0)
}
pub unsafe extern "C" fn sift_cf_delta_vert(
    c: *const SiftCfDeltaVert,
    t: *const SiftCfTest,
    out: *mut u64,
) -> SiftCfResult {
    unsafe {
        let (dv, test, bits) = match super::kern::preflight_cf_header(c.as_ref(), t.as_ref(), 32, |v| (v.bits, v.n)) {
            Ok(v) => v,
            Err(r) => return r,
        };
        let test = &test_to_rust(test);
        let bv = bounds_verdict(test, &dv.range);
        if bv != SiftCfResult::Bits {
            return bv;
        }
        if out.is_null() || (bits > 0 && dv.words.is_null()) {
            return SiftCfResult::Unsupported;
        }
        let checks = crate::guard::opt_slice(dv.check, (dv.n.div_ceil(VBLOCK) as usize - 1) * 8);
        let words = crate::guard::opt_slice(dv.words, cc_words(dv.n, bits) * 4);
        let nw = words_of(dv.n);
        cfstat_add(0, 1);
        let out = crate::guard::opt_slice_mut(out, nw);
        out.fill(0);
        let live = (!dv.live.is_null()).then(|| crate::guard::opt_slice(dv.live, nw));
        filter_delta(dv.first, dv.step, bits, dv.n, &dv.range, checks, words, test, live, out)
    }
}

fn filter_delta(
    initial: i64,
    step: i64,
    bits: u32,
    n: u32,
    range: &SiftCfBounds,
    checks: &[u8],
    words: &[u8],
    test: &CfTest<'_>,
    live: Option<&[u64]>,
    out_slice: &mut [u64],
) -> SiftCfResult {
    let min_step = i128::from(step);
    let max_step = min_step + i128::from((1u64 << bits) - 1);
    let asc = min_step >= 0;
    let desc = max_step <= 0;
    let nblks = n.div_ceil(VBLOCK);
    let checkpoints = checks.as_chunks::<8>().0;
    let first = |b: u32| {
        if b == 0 { initial } else { i64::from_le_bytes(checkpoints[b as usize - 1]) }
    };
    let directed =
        (asc || desc) && (1..nblks).all(|b| if asc { first(b) >= first(b - 1) } else { first(b) <= first(b - 1) });
    let bm = if range.known && test.kind == CfKind::Set {
        let span = (range.vmax as u64).wrapping_sub(range.vmin as u64);
        set_bitmap(test, range.vmin, span, range)
    } else {
        None
    };
    let fast = is_range(test) && test.lo <= test.hi;
    let span = (test.hi as u64).wrapping_sub(test.lo as u64);
    let mut tmp = [0u32; VBLOCK as usize];
    for b in 0..nblks {
        let from = b * VBLOCK;
        let cnt = VBLOCK.min(n - from);
        let is_last = b + 1 == nblks;
        if !vblock_is_live(live, b, n) {
            cfstat_add(4, 1);
            continue;
        }
        let fb = first(b);
        let steps = if is_last { cnt - 1 } else { cnt };
        let end = i128::from(fb) + i128::from(steps) * if asc { max_step } else { min_step };
        let bounded = directed && end >= i128::from(i64::MIN) && end <= i128::from(i64::MAX);
        if bounded {
            let (lo_end, hi_end) = if asc {
                (fb, if is_last { end as i64 } else { first(b + 1) })
            } else {
                (if is_last { end as i64 } else { first(b + 1) }, fb)
            };
            let blk_bounds = SiftCfBounds { known: true, vmin: lo_end, vmax: hi_end };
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
        let offset = b as usize * pack_stride(VROWS, bits) * 4;
        unpack32_bytes_u32(&words[offset..], bits, 0, &mut tmp[..cnt as usize]);
        let mut run = fb as u64;
        for (j, &delta) in tmp.iter().take(cnt as usize).enumerate() {
            if j > 0 {
                run = run.wrapping_add(step as u64).wrapping_add(u64::from(delta));
            }
            let hit = if fast {
                (run.wrapping_sub(test.lo as u64) <= span) == (test.kind == CfKind::Range)
            } else if let Some((ref bm_words, lim)) = bm {
                bitmap_has(bm_words, lim, run.wrapping_sub(range.vmin as u64))
            } else {
                test.test_value(run as i64)
            };
            let idx = (from as usize) + j;
            out_slice[idx >> 6] |= u64::from(hit) << (idx & 63);
        }
    }
    finish_live(out_slice, live, n)
}
