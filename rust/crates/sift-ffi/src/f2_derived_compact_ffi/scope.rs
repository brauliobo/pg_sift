//! C-ABI FFI exports backed by `sift-f2-scope-store` (and `sift-f2-cube` / `sift-simd`),
//! replacing:
//! - `src/col/f2/scope/chunk_planes.c`
//! - `src/col/f2/scope/route_part.c`

use core::ffi::c_int;
use core::ptr;
use core::slice;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_cube::SIFT_SCOPE_MEAS_CAP;
use sift_f2_scope_store::chunk_planes::{ScopePlaneSpan as RsPlaneSpan, spans_valid};
use sift_simd::bits::{bits_and, bits_count, bits_to_idx};

use crate::c_host::sift_host_alloc;

// ============================================================================
// 1. scope/chunk_planes.c (`sift_scope_spans_valid`, `sift_scope_planes_move`)
// ============================================================================

/// C-ABI mirror of `ScopePlaneSpan` in `src/col/f2/scope/chunk_tree.h` (12 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct ScopePlaneSpan {
    pub off: u32,
    pub nrec: u32,
    pub width: u32,
}

const _: () = assert!(core::mem::size_of::<ScopePlaneSpan>() == 12);

/// # Safety
/// `spans` must be valid for `nspans` readable entries when `nspans > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_spans_valid(
    spans: *const ScopePlaneSpan,
    nspans: u32,
    rawlen: u64,
) -> bool {
    let n = nspans as usize;
    if n == 0 {
        return true;
    }
    if spans.is_null() {
        return false;
    }
    // SAFETY: caller guarantees `spans` holds `n` readable entries.
    let c_spans = unsafe { slice::from_raw_parts(spans, n) };
    let r_spans: Vec<RsPlaneSpan> = c_spans
        .iter()
        .map(|s| RsPlaneSpan {
            off: s.off,
            nrec: s.nrec,
            width: s.width,
        })
        .collect();
    let _ = SIFT_SCOPE_MEAS_CAP;
    spans_valid(&r_spans, rawlen)
}

// ============================================================================
// 2. scope/route_part.c (`sift_scope_router_*`)
// ============================================================================

/// C-ABI mirror of `SiftScopeReadMask` in `src/col/f2/cube/mask.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeReadMask {
    pub n: u32,
    pub want: *mut u64,
    pub kept: u64,
}

const _: () = assert!(core::mem::size_of::<SiftScopeReadMask>() == 24);

/// C-ABI mirror of `SiftScopeRoutePart` in `src/col/f2/scope/route.h` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct SiftScopeRoutePart {
    pub part_gen: u64,
    pub base: u32,
    pub phys_first: u32,
    pub ngranules: u32,
    pub wanted: bool,
}

const _: () = assert!(core::mem::size_of::<SiftScopeRoutePart>() == 24);

/// C-ABI mirror of `SiftScopeRouter` in `src/col/f2/scope/route.h` (40 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftScopeRouter {
    pub mask: SiftScopeReadMask,
    pub nparts: u32,
    pub parts_touched: u32,
    pub parts: *mut SiftScopeRoutePart,
}

const _: () = assert!(core::mem::size_of::<SiftScopeRouter>() == 40);

#[inline]
unsafe fn router_parts(r: &SiftScopeRouter) -> &[SiftScopeRoutePart] {
    {
        // SAFETY: caller guarantees `r.parts` holds `r.nparts` readable entries.
        unsafe { crate::guard::opt_slice(r.parts, r.nparts as usize) }
    }
}

#[inline]
unsafe fn mask_words(m: &SiftScopeReadMask) -> &[u64] {
    let nw = (m.n as usize).div_ceil(64);
    {
        // SAFETY: caller guarantees `m.want` holds `ceil(m.n / 64)` readable words.
        unsafe { crate::guard::opt_slice(m.want, nw) }
    }
}

fn route_part_runs(parts: &[SiftScopeRoutePart], part_gen: u64) -> &[SiftScopeRoutePart] {
    let lo = parts.partition_point(|p| p.part_gen < part_gen);
    if lo == parts.len() || parts[lo].part_gen != part_gen {
        return &[];
    }
    let mut end = lo + 1;
    while end < parts.len() && parts[end].part_gen == part_gen {
        end += 1;
    }
    &parts[lo..end]
}

fn route_runs_cover(runs: &[SiftScopeRoutePart], ngranules: u32) -> bool {
    let mut cur = 0u32;
    for p in runs {
        if cur >= ngranules {
            break;
        }
        if p.phys_first != cur {
            return false;
        }
        cur += (ngranules - cur).min(p.ngranules);
    }
    cur >= ngranules
}

#[inline]
fn rmask_want(m_n: u32, words: &[u64], g: u32) -> bool {
    g >= m_n || ((words[(g >> 6) as usize] >> (g & 63)) & 1) != 0
}

fn rmask_want_span(m_n: u32, words: &[u64], first: u32, n: u32) -> bool {
    if n == 0 {
        return false;
    }
    if first >= m_n {
        return true;
    }
    let avail = m_n - first;
    if n > avail {
        return true;
    }
    let mut g = first;
    let end = first + n;
    while g < end {
        let off = g & 63;
        let bits = (end - g).min(64 - off);
        let mask = if bits == 64 {
            u64::MAX
        } else {
            (1u64 << bits) - 1
        };
        if ((words[(g >> 6) as usize] >> off) & mask) != 0 {
            return true;
        }
        g += bits;
    }
    false
}

/// # Safety
/// `r` must point to a valid `SiftScopeRouter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_nparts(r: *const SiftScopeRouter) -> u32 {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    unsafe { r.as_ref() }.map_or(0, |rr| rr.parts_touched)
}

/// # Safety
/// `r` must point to a valid `SiftScopeRouter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_part_ngranules(
    r: *const SiftScopeRouter,
    part_gen: u64,
) -> u32 {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return 0;
    };
    // SAFETY: `rr` has valid `parts`.
    let parts = unsafe { router_parts(rr) };
    route_part_runs(parts, part_gen)
        .iter()
        .map(|p| p.ngranules)
        .sum()
}

/// # Safety
/// `a` and `b` must be null or point to valid `SiftScopeRouter` structs.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_equal(
    a: *const SiftScopeRouter,
    b: *const SiftScopeRouter,
) -> bool {
    if ptr::eq(a, b) {
        return true;
    }
    // SAFETY: caller passes valid pointers (or null).
    let (Some(ar), Some(br)) = (unsafe { a.as_ref() }, unsafe { b.as_ref() }) else {
        return false;
    };
    if ar.mask.n != br.mask.n || ar.mask.kept != br.mask.kept || ar.nparts != br.nparts {
        return false;
    }
    // SAFETY: both routers have valid `mask.want` and `parts`.
    let (wa, wb) = unsafe { (mask_words(&ar.mask), mask_words(&br.mask)) };
    if wa != wb {
        return false;
    }
    // SAFETY: both routers have valid `parts`.
    unsafe { router_parts(ar) == router_parts(br) }
}

/// # Safety
/// `r` must point to a valid `SiftScopeRouter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_wants_part(
    r: *const SiftScopeRouter,
    part_gen: u64,
) -> bool {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return true;
    };
    // SAFETY: `rr` has valid `parts`.
    let runs = route_part_runs(unsafe { router_parts(rr) }, part_gen);
    runs.is_empty() || runs.iter().any(|p| p.wanted)
}

/// # Safety
/// `r` must point to a valid `SiftScopeRouter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_wants(
    r: *const SiftScopeRouter,
    part_gen: u64,
    granule: u32,
) -> bool {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return true;
    };
    // SAFETY: `rr` has valid `parts` and `mask.want`.
    let runs = route_part_runs(unsafe { router_parts(rr) }, part_gen);
    if runs.is_empty() {
        return true;
    }
    // SAFETY: `rr.mask` is valid.
    let words = unsafe { mask_words(&rr.mask) };
    for p in runs {
        if granule < p.phys_first {
            return true;
        }
        if granule - p.phys_first < p.ngranules {
            return rmask_want(rr.mask.n, words, p.base + (granule - p.phys_first));
        }
    }
    true
}

fn router_wants_any(
    m_n: u32,
    words: &[u64],
    runs: &[SiftScopeRoutePart],
    lo: u32,
    hi: u32,
) -> bool {
    let mut cur = lo;
    for p in runs {
        if cur >= hi {
            break;
        }
        let run_end = p.phys_first + p.ngranules;
        if run_end <= cur {
            continue;
        }
        if p.phys_first > cur {
            return true;
        }
        let ov_hi = run_end.min(hi);
        if rmask_want_span(m_n, words, p.base + (cur - p.phys_first), ov_hi - cur) {
            return true;
        }
        cur = ov_hi;
    }
    cur < hi
}

/// # Safety
/// `r` must be valid; `spans` must hold `nspans` writable `[u32; 2]` pairs when `nspans > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_filter_spans(
    r: *const SiftScopeRouter,
    part_gen: u64,
    spans: *mut [u32; 2],
    nspans: c_int,
) -> c_int {
    if nspans <= 0 || spans.is_null() {
        return nspans.max(0);
    }
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return nspans;
    };
    // SAFETY: `rr` has valid `parts` and `mask`.
    let runs = route_part_runs(unsafe { router_parts(rr) }, part_gen);
    if runs.is_empty() {
        return nspans;
    }
    // SAFETY: `rr.mask` is valid.
    let words = unsafe { mask_words(&rr.mask) };
    // SAFETY: `spans` holds `nspans` writable pairs.
    let sp = unsafe { slice::from_raw_parts_mut(spans, nspans as usize) };
    let mut n = 0usize;
    for i in 0..sp.len() {
        let [lo, hi] = sp[i];
        if router_wants_any(rr.mask.n, words, runs, lo, hi) {
            sp[n] = [lo, hi];
            n += 1;
        }
    }
    n as c_int
}

fn extract_words(words: &[u64], base: u32, out: &mut [u32], n: &mut usize) -> bool {
    let add = bits_count(words) as usize;
    if add == 0 {
        return true;
    }
    if add > out.len() - *n {
        return false;
    }
    let mut tmp = vec![0u32; add + 16];
    let k = bits_to_idx(words, base, &mut tmp);
    out[*n..*n + k].copy_from_slice(&tmp[..k]);
    *n += k;
    true
}

/// # Safety
/// `r` must be valid; `out` must hold `max` writable `u32`s when `max > 0`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_part_granules(
    r: *const SiftScopeRouter,
    part_gen: u64,
    ngranules: u32,
    out: *mut u32,
    max: u32,
) -> u32 {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return u32::MAX;
    };
    // SAFETY: `rr` has valid `parts` and `mask`.
    let runs = route_part_runs(unsafe { router_parts(rr) }, part_gen);
    if runs.is_empty() || !route_runs_cover(runs, ngranules) {
        return u32::MAX;
    }
    // SAFETY: `rr.mask` is valid.
    let words = unsafe { mask_words(&rr.mask) };
    let out_s = if max == 0 || out.is_null() {
        &mut [][..]
    } else {
        // SAFETY: caller guarantees `out` holds `max` writable `u32`s.
        unsafe { slice::from_raw_parts_mut(out, max as usize) }
    };
    let mut n = 0usize;
    let mut cur = 0u32;
    for p in runs {
        if cur >= ngranules {
            break;
        }
        let take = (ngranules - cur).min(p.ngranules);
        let mut g = 0u32;
        if g < take && ((p.base + g) & 63) != 0 {
            let pos = p.base + g;
            let offset = pos & 63;
            let bits = (take - g).min(64 - offset);
            let mask = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            let word = (words[(pos >> 6) as usize] >> offset) & mask;
            if !extract_words(&[word], cur + g, out_s, &mut n) {
                return max + 1;
            }
            g += bits;
        }
        if take - g >= 64 {
            let nw = ((take - g) >> 6) as usize;
            let start = ((p.base + g) >> 6) as usize;
            if !extract_words(&words[start..start + nw], cur + g, out_s, &mut n) {
                return max + 1;
            }
            g += (nw as u32) << 6;
        }
        if g < take {
            let bits = take - g;
            let word = words[((p.base + g) >> 6) as usize] & ((1u64 << bits) - 1);
            if !extract_words(&[word], cur + g, out_s, &mut n) {
                return max + 1;
            }
        }
        cur += take;
    }
    n as u32
}

/// # Safety
/// `r` must point to a valid `SiftScopeRouter`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_sparse(
    r: *const SiftScopeRouter,
    part_gen: u64,
    ngranules: u32,
) -> bool {
    // SAFETY: caller passes a valid `SiftScopeRouter`.
    let Some(rr) = (unsafe { r.as_ref() }) else {
        return ngranules <= 8;
    };
    // SAFETY: `rr` has valid `parts` and `mask`.
    let runs = route_part_runs(unsafe { router_parts(rr) }, part_gen);
    if runs.is_empty() || !route_runs_cover(runs, ngranules) {
        return ngranules <= 8;
    }
    // SAFETY: `rr.mask` is valid.
    let words = unsafe { mask_words(&rr.mask) };
    let mut cur = 0u32;
    let mut n = 0u32;
    for p in runs {
        if cur >= ngranules || n > 8 {
            break;
        }
        let take = (ngranules - cur).min(p.ngranules);
        let mut g = p.base;
        let end = g + take;
        while g < end && n <= 8 {
            let offset = g & 63;
            let bits = (end - g).min(64 - offset);
            let w = (words[(g >> 6) as usize] >> offset) << (64 - bits);
            n += w.count_ones();
            g += bits;
        }
        cur += take;
    }
    n <= 8
}

fn wanted_named_parts(parts: &[SiftScopeRoutePart]) -> u32 {
    let mut n = 0u32;
    let mut i = 0usize;
    while i < parts.len() {
        let pgen = parts[i].part_gen;
        let mut wanted = false;
        while i < parts.len() && parts[i].part_gen == pgen {
            wanted |= parts[i].wanted;
            i += 1;
        }
        n += u32::from(wanted);
    }
    n
}

fn part_gen_end(parts: &[SiftScopeRoutePart], start: usize) -> usize {
    let pgen = parts[start].part_gen;
    let mut end = start + 1;
    while end < parts.len() && parts[end].part_gen == pgen {
        end += 1;
    }
    end
}

#[inline]
fn rmask_load_word(m: Option<(u32, &[u64])>, bit_pos: u32, nbits: u32) -> u64 {
    let Some((m_n, words)) = m else {
        return u64::MAX;
    };
    if bit_pos >= m_n {
        return u64::MAX;
    }
    let avail = nbits.min(m_n - bit_pos);
    let wi = (bit_pos >> 6) as usize;
    let sh = bit_pos & 63;
    let mut w = words[wi] >> sh;
    if sh != 0 && avail > 64 - sh {
        w |= words[wi + 1] << (64 - sh);
    }
    if avail < nbits {
        w |= !((1u64 << avail) - 1);
    }
    w
}

#[allow(clippy::too_many_arguments)]
fn intersect_seg_bits(
    dst: &mut [u64],
    dst_base: u32,
    ma: Option<(u32, &[u64])>,
    a_base: u32,
    mb: Option<(u32, &[u64])>,
    b_base: u32,
    len: u32,
) -> u64 {
    let mut kept = 0u64;
    let mut g = 0u32;
    if g < len && ((dst_base + g) & 63) != 0 {
        let pos = dst_base + g;
        let dst_off = pos & 63;
        let take = (len - g).min(64 - dst_off);
        let mask = if take == 64 {
            u64::MAX
        } else {
            (1u64 << take) - 1
        };
        let w =
            rmask_load_word(ma, a_base + g, take) & rmask_load_word(mb, b_base + g, take) & mask;
        if w != 0 {
            dst[(pos >> 6) as usize] |= w << dst_off;
            kept += u64::from(w.count_ones());
        }
        g += take;
    }
    let a_aligned = ma.is_none_or(|(n, _)| ((a_base + g) & 63) == 0 && a_base + len <= n);
    let b_aligned = mb.is_none_or(|(n, _)| ((b_base + g) & 63) == 0 && b_base + len <= n);
    if len - g >= 64 && a_aligned && b_aligned {
        let nw = ((len - g) >> 6) as usize;
        let dw_start = ((dst_base + g) >> 6) as usize;
        let dw = &mut dst[dw_start..dw_start + nw];
        match (ma, mb) {
            (Some((_, wa)), Some((_, wb))) => {
                let sa = ((a_base + g) >> 6) as usize;
                let sb = ((b_base + g) >> 6) as usize;
                bits_and(dw, &wa[sa..sa + nw], &wb[sb..sb + nw]);
                kept += bits_count(dw);
            }
            (Some((_, wa)), None) => {
                let sa = ((a_base + g) >> 6) as usize;
                dw.copy_from_slice(&wa[sa..sa + nw]);
                kept += bits_count(dw);
            }
            (None, Some((_, wb))) => {
                let sb = ((b_base + g) >> 6) as usize;
                dw.copy_from_slice(&wb[sb..sb + nw]);
                kept += bits_count(dw);
            }
            (None, None) => {
                dw.fill(u64::MAX);
                kept += (nw as u64) * 64;
            }
        }
        g += (nw as u32) << 6;
    }
    while g < len {
        let pos = dst_base + g;
        let take = (len - g).min(64);
        let mask = if take == 64 {
            u64::MAX
        } else {
            (1u64 << take) - 1
        };
        let w =
            rmask_load_word(ma, a_base + g, take) & rmask_load_word(mb, b_base + g, take) & mask;
        if w != 0 {
            dst[(pos >> 6) as usize] |= w;
            kept += u64::from(w.count_ones());
        }
        g += take;
    }
    kept
}

#[allow(clippy::too_many_arguments)]
fn intersect_part_runs(
    pgen: u64,
    ma: Option<(u32, &[u64])>,
    pa: &[SiftScopeRoutePart],
    mb: Option<(u32, &[u64])>,
    pb: &[SiftScopeRoutePart],
    mut out: Option<(&mut [u64], &mut [SiftScopeRoutePart], &mut u64)>,
    nruns: &mut usize,
    ngrans: &mut u32,
) {
    let (mut i, mut j, mut cur) = (0usize, 0usize, 0u32);
    loop {
        while i < pa.len() && pa[i].phys_first + pa[i].ngranules <= cur {
            i += 1;
        }
        while j < pb.len() && pb[j].phys_first + pb[j].ngranules <= cur {
            j += 1;
        }
        if i == pa.len() && j == pb.len() {
            break;
        }
        let in_a = i < pa.len() && pa[i].phys_first <= cur;
        let in_b = j < pb.len() && pb[j].phys_first <= cur;
        if !in_a && !in_b {
            let next_a = if i < pa.len() {
                pa[i].phys_first
            } else {
                u32::MAX
            };
            let next_b = if j < pb.len() {
                pb[j].phys_first
            } else {
                u32::MAX
            };
            cur = next_a.min(next_b);
            continue;
        }
        let seg_hi = if in_a && in_b {
            (pa[i].phys_first + pa[i].ngranules).min(pb[j].phys_first + pb[j].ngranules)
        } else if in_a {
            let mut hi = pa[i].phys_first + pa[i].ngranules;
            if j < pb.len() && pb[j].phys_first < hi {
                hi = pb[j].phys_first;
            }
            hi
        } else {
            let mut hi = pb[j].phys_first + pb[j].ngranules;
            if i < pa.len() && pa[i].phys_first < hi {
                hi = pa[i].phys_first;
            }
            hi
        };
        let len = seg_hi - cur;
        if let Some((ref mut dst_words, ref mut dst_parts, ref mut dst_kept)) = out {
            let base = *ngrans;
            let kept = intersect_seg_bits(
                dst_words,
                base,
                if in_a { ma } else { None },
                if in_a {
                    pa[i].base + (cur - pa[i].phys_first)
                } else {
                    0
                },
                if in_b { mb } else { None },
                if in_b {
                    pb[j].base + (cur - pb[j].phys_first)
                } else {
                    0
                },
                len,
            );
            dst_parts[*nruns] = SiftScopeRoutePart {
                part_gen: pgen,
                base,
                phys_first: cur,
                ngranules: len,
                wanted: kept > 0,
            };
            **dst_kept += kept;
        }
        *nruns += 1;
        *ngrans += len;
        cur = seg_hi;
    }
}

fn intersect_pass(
    ma: (u32, &[u64]),
    pa: &[SiftScopeRoutePart],
    mb: (u32, &[u64]),
    pb: &[SiftScopeRoutePart],
    mut out: Option<(&mut [u64], &mut [SiftScopeRoutePart], &mut u64)>,
) -> (usize, u32) {
    let (mut ia, mut ib, mut nruns, mut ngrans) = (0usize, 0usize, 0usize, 0u32);
    while ia < pa.len() || ib < pb.len() {
        let has_a = ia < pa.len();
        let has_b = ib < pb.len();
        let gen_a = if has_a { pa[ia].part_gen } else { u64::MAX };
        let gen_b = if has_b { pb[ib].part_gen } else { u64::MAX };
        let reborrow = out.as_mut().map(|(w, p, k)| (&mut **w, &mut **p, &mut **k));
        if has_a && (!has_b || gen_a < gen_b) {
            let ea = part_gen_end(pa, ia);
            intersect_part_runs(
                gen_a,
                Some(ma),
                &pa[ia..ea],
                None,
                &[],
                reborrow,
                &mut nruns,
                &mut ngrans,
            );
            ia = ea;
        } else if has_b && (!has_a || gen_b < gen_a) {
            let eb = part_gen_end(pb, ib);
            intersect_part_runs(
                gen_b,
                None,
                &[],
                Some(mb),
                &pb[ib..eb],
                reborrow,
                &mut nruns,
                &mut ngrans,
            );
            ib = eb;
        } else {
            let ea = part_gen_end(pa, ia);
            let eb = part_gen_end(pb, ib);
            intersect_part_runs(
                gen_a,
                Some(ma),
                &pa[ia..ea],
                Some(mb),
                &pb[ib..eb],
                reborrow,
                &mut nruns,
                &mut ngrans,
            );
            ia = ea;
            ib = eb;
        }
    }
    (nruns, ngrans)
}

/// # Safety
/// `a` and `b` must be null or valid `SiftScopeRouter` pointers; `cx` is a valid host `MemoryContext`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_scope_router_intersect(
    a: *const SiftScopeRouter,
    b: *const SiftScopeRouter,
    cx: *mut HostMemCtx,
) -> *const SiftScopeRouter {
    if a.is_null() {
        return b;
    }
    if b.is_null() || ptr::eq(a, b) {
        return a;
    }
    // SAFETY: `a` and `b` were checked non-null.
    let (ar, br) = unsafe { (&*a, &*b) };
    // SAFETY: `ar` and `br` hold valid mask words and part arrays.
    let (wa, pa) = unsafe { (mask_words(&ar.mask), router_parts(ar)) };
    // SAFETY: `br` holds valid mask words and part arrays.
    let (wb, pb) = unsafe { (mask_words(&br.mask), router_parts(br)) };
    let (nruns, ngrans) = intersect_pass((ar.mask.n, wa), pa, (br.mask.n, wb), pb, None);

    let mut eb = SiftErrBuf::zeroed();
    let nwords = ((ngrans as usize).div_ceil(64)).max(1);
    let nparts_alloc = nruns.max(1);
    // SAFETY: allocates in caller-supplied `cx` via `sift_host_alloc` (never longjmps).
    let out_ptr = unsafe {
        sift_host_alloc(
            cx,
            ptr::null_mut(),
            core::mem::size_of::<SiftScopeRouter>(),
            0,
            true,
            &mut eb,
        )
        .cast::<SiftScopeRouter>()
    };
    // SAFETY: allocates zeroed word array in `cx`.
    let want_ptr = unsafe {
        sift_host_alloc(
            cx,
            ptr::null_mut(),
            nwords * core::mem::size_of::<u64>(),
            0,
            true,
            &mut eb,
        )
        .cast::<u64>()
    };
    // SAFETY: allocates part array in `cx`.
    let parts_ptr = unsafe {
        sift_host_alloc(
            cx,
            ptr::null_mut(),
            nparts_alloc * core::mem::size_of::<SiftScopeRoutePart>(),
            0,
            false,
            &mut eb,
        )
        .cast::<SiftScopeRoutePart>()
    };
    if out_ptr.is_null() || want_ptr.is_null() || parts_ptr.is_null() {
        return ptr::null();
    }
    // SAFETY: allocated arrays have lengths `nwords` and `nruns`.
    let dst_words = unsafe { slice::from_raw_parts_mut(want_ptr, nwords) };
    // SAFETY: `parts_ptr` holds `nparts_alloc >= nruns` entries.
    let dst_parts = unsafe { slice::from_raw_parts_mut(parts_ptr, nruns) };
    let mut kept = 0u64;
    let _ = intersect_pass(
        (ar.mask.n, wa),
        pa,
        (br.mask.n, wb),
        pb,
        Some((dst_words, dst_parts, &mut kept)),
    );
    let wa_p = wanted_named_parts(pa);
    let wb_p = wanted_named_parts(pb);
    let ea = ar.parts_touched.saturating_sub(wa_p);
    let eb_p = br.parts_touched.saturating_sub(wb_p);
    let touched = wanted_named_parts(dst_parts) + ea.min(eb_p);
    // SAFETY: `out_ptr` was just allocated and is exclusively owned.
    unsafe {
        *out_ptr = SiftScopeRouter {
            mask: SiftScopeReadMask {
                n: ngrans,
                want: want_ptr,
                kept,
            },
            nparts: nruns as u32,
            parts_touched: touched,
            parts: parts_ptr,
        };
    }
    out_ptr
}
