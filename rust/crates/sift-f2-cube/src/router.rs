//! Pure-Rust scope granule router bitmask operations, span filtering,
//! sparsity detection, and multi-router intersection.

use sift_simd::bits::{bits_and, bits_count, bits_to_idx};

/// C-ABI compatible mirror of `SiftScopeRoutePart` in `src/col/f2/cube/int.h` (24 bytes).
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

pub fn route_part_runs(parts: &[SiftScopeRoutePart], part_gen: u64) -> &[SiftScopeRoutePart] {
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

pub fn route_runs_cover(runs: &[SiftScopeRoutePart], ngranules: u32) -> bool {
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
pub fn rmask_want(m_n: u32, words: &[u64], g: u32) -> bool {
    g >= m_n || ((words[(g >> 6) as usize] >> (g & 63)) & 1) != 0
}

pub fn rmask_want_span(m_n: u32, words: &[u64], first: u32, n: u32) -> bool {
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
    let (mut g, end) = (first, first + n);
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

pub fn router_part_ngranules(parts: &[SiftScopeRoutePart], part_gen: u64) -> u32 {
    route_part_runs(parts, part_gen)
        .iter()
        .map(|p| p.ngranules)
        .sum()
}

pub fn router_wants_part(parts: &[SiftScopeRoutePart], part_gen: u64) -> bool {
    let runs = route_part_runs(parts, part_gen);
    runs.is_empty() || runs.iter().any(|p| p.wanted)
}

pub fn router_wants_granule(
    m_n: u32,
    words: &[u64],
    parts: &[SiftScopeRoutePart],
    part_gen: u64,
    granule: u32,
) -> bool {
    let runs = route_part_runs(parts, part_gen);
    if runs.is_empty() {
        return true;
    }
    for p in runs {
        if granule < p.phys_first {
            return true;
        }
        if granule - p.phys_first < p.ngranules {
            return rmask_want(m_n, words, p.base + (granule - p.phys_first));
        }
    }
    true
}

pub fn router_wants_any(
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

pub fn router_filter_spans(
    m_n: u32,
    words: &[u64],
    parts: &[SiftScopeRoutePart],
    part_gen: u64,
    sp: &mut [[u32; 2]],
) -> usize {
    let runs = route_part_runs(parts, part_gen);
    if runs.is_empty() {
        return sp.len();
    }
    let mut n = 0usize;
    for i in 0..sp.len() {
        let [lo, hi] = sp[i];
        if router_wants_any(m_n, words, runs, lo, hi) {
            sp[n] = [lo, hi];
            n += 1;
        }
    }
    n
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

pub fn router_part_granules(
    words: &[u64],
    parts: &[SiftScopeRoutePart],
    part_gen: u64,
    ngranules: u32,
    out_s: &mut [u32],
    max: u32,
) -> u32 {
    let runs = route_part_runs(parts, part_gen);
    if runs.is_empty() || !route_runs_cover(runs, ngranules) {
        return u32::MAX;
    }
    let (mut n, mut cur) = (0usize, 0u32);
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

pub fn router_sparse(
    words: &[u64],
    parts: &[SiftScopeRoutePart],
    part_gen: u64,
    ngranules: u32,
) -> bool {
    let runs = route_part_runs(parts, part_gen);
    if runs.is_empty() || !route_runs_cover(runs, ngranules) {
        return ngranules <= 8;
    }
    let (mut cur, mut n) = (0u32, 0u32);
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

pub fn wanted_named_parts(parts: &[SiftScopeRoutePart]) -> u32 {
    let (mut n, mut i) = (0u32, 0usize);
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

fn intersect_seg_bits(
    dst: &mut [u64],
    dst_base: u32,
    ma: Option<(u32, &[u64])>,
    a_base: u32,
    mb: Option<(u32, &[u64])>,
    b_base: u32,
    len: u32,
) -> u64 {
    let (mut kept, mut g) = (0u64, 0u32);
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

pub fn intersect_pass(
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
