#![forbid(unsafe_code)]

//! O(N log N) vacuum chunk ordering (`sift_vac_order_chunks`) attaching small
//! overlapping stray parts (`nbytes < 16 KiB`) to their oldest overlapping host.

use core::cmp::Reverse;
use std::collections::BinaryHeap;

/// Part byte threshold separating small stray parts from host parts.
pub const SIFT_COMPACT_STRAY_BYTES: u64 = 16_384;
/// Fixed key-bound prefix length matching `SIFT_BOUND_BYTES`.
pub const SIFT_VAC_BOUND_BYTES: usize = 40;

/// Minimal key-range & size metadata for one part entering `order_vac_chunks`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct VacPartMeta {
    pub age: usize,
    pub nbytes: u64,
    pub key_lo: [u8; SIFT_VAC_BOUND_BYTES],
    pub key_hi: [u8; SIFT_VAC_BOUND_BYTES],
}

/// Reordered age indices and per-position attachment flags.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct VacOrderOutput {
    /// Permutation of input indices `0..parts.len()`.
    pub order: Vec<usize>,
    /// `true` when `order[k]` is a stray attached to the preceding host.
    pub attached: Vec<bool>,
}

#[inline]
fn seg_min(seg: &[usize], nh: usize, mut l: usize, mut r: usize) -> usize {
    let mut ans = usize::MAX;
    l += nh;
    r += nh;
    loop {
        if l >= r {
            break;
        }
        if (l & 1) != 0 {
            ans = ans.min(seg[l]);
            l += 1;
        }
        if (r & 1) != 0 {
            r -= 1;
            ans = ans.min(seg[r]);
        }
        l >>= 1;
        r >>= 1;
    }
    ans
}

/// Orders `parts` (assumed pre-sorted by age `0..n`) so each small stray part
/// (`nbytes < SIFT_COMPACT_STRAY_BYTES`) is attached immediately after its
/// oldest overlapping host part (`key_lo <= stray.key_hi && key_hi >= stray.key_lo`).
#[must_use]
pub fn order_vac_chunks(parts: &[VacPartMeta]) -> VacOrderOutput {
    let len = parts.len();
    if len == 0 {
        return VacOrderOutput::default();
    }

    let mut hosts: Vec<usize> = Vec::new();
    let mut strays: Vec<usize> = Vec::new();
    for (age, p) in parts.iter().enumerate() {
        if p.nbytes >= SIFT_COMPACT_STRAY_BYTES {
            hosts.push(age);
        } else {
            strays.push(age);
        }
    }
    if hosts.is_empty() || strays.is_empty() {
        return VacOrderOutput {
            order: (0..len).collect(),
            attached: vec![false; len],
        };
    }

    let cmp_by_lo = |&a: &usize, &b: &usize| {
        parts[a]
            .key_lo
            .cmp(&parts[b].key_lo)
            .then_with(|| a.cmp(&b))
    };
    sift_host::sort::sort_unstable_by(&mut hosts[..], &mut |a, b| cmp_by_lo(a, b));
    sift_host::sort::sort_unstable_by(&mut strays[..], &mut |a, b| cmp_by_lo(a, b));

    let nh = hosts.len();
    let mut seg = vec![usize::MAX; 2 * nh];
    for (i, &h_age) in hosts.iter().enumerate() {
        seg[nh + i] = h_age;
    }
    for i in (1..nh).rev() {
        seg[i] = seg[2 * i].min(seg[2 * i + 1]);
    }

    let mut heap: BinaryHeap<Reverse<(usize, usize)>> = BinaryHeap::new();
    let mut hcur = 0usize;
    let mut host_of: Vec<Option<usize>> = vec![None; len];

    for &s_age in &strays {
        let sd = &parts[s_age];
        let add = hosts[hcur..nh]
            .iter()
            .take_while(|&&h| parts[h].key_lo <= sd.key_lo)
            .count();
        for idx in hcur..hcur + add {
            heap.push(Reverse((hosts[idx], idx)));
        }
        hcur += add;
        while let Some(&Reverse((_, hi_idx))) = heap.peek() {
            if parts[hosts[hi_idx]].key_hi < sd.key_lo {
                heap.pop();
            } else {
                break;
            }
        }
        let mut best = usize::MAX;
        if let Some(&Reverse((top_age, top_idx))) = heap.peek()
            && parts[hosts[top_idx]].key_lo <= sd.key_hi
        {
            best = top_age;
        }
        let up = hcur + hosts[hcur..].partition_point(|&h_age| parts[h_age].key_lo <= sd.key_hi);
        if up > hcur {
            best = best.min(seg_min(&seg, nh, hcur, up));
        }
        if best < usize::MAX {
            host_of[s_age] = Some(best);
        }
    }

    let mut children: Vec<Vec<usize>> = vec![Vec::new(); len];
    let mut is_child = vec![false; len];
    for (s, h_opt) in host_of.iter().enumerate() {
        if let Some(h) = *h_opt {
            children[h].push(s);
            is_child[s] = true;
        }
    }

    let mut order = Vec::with_capacity(len);
    let mut attached = Vec::with_capacity(len);
    for i in 0..len {
        if is_child[i] {
            continue;
        }
        order.push(i);
        attached.push(false);
        for &s in &children[i] {
            order.push(s);
            attached.push(true);
        }
    }
    VacOrderOutput { order, attached }
}
