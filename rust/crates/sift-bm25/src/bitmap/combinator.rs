//! Safe composable bitmap cursor combinators (`AND`, `OR`, `ANDNOT`, `seek_eq`,
//! `peek_gid`, `count`, `tids`) for `sift_cur`.
//!
//! All control flow, alignment, heap maintenance, and short-circuit logic lives
//! here in `#![forbid(unsafe_code)]` Rust; the host adapter (`CurHost`) handles
//! raw cursor storage, SIMD group kernels, and fallible I/O callbacks.

/// Runtime kind of a posting cursor node.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum CurKind {
    Grouped,
    List,
    And,
    Or,
    AndNot,
    Other,
}

/// Minimum OR fan-in above which heap-based seeking is used (matches `SIFT_OR_HEAP_MIN`).
pub(crate) const OR_HEAP_MIN: usize = 8;

/// Host operations over opaque cursor handles (`usize`).
pub trait CurHost {
    type Err;

    fn kind(&self, id: usize) -> CurKind;
    fn state(&self, id: usize) -> i32;
    fn set_state(&mut self, id: usize, st: i32);
    fn cur_gid(&self, id: usize) -> u32;
    fn cur_pages(&self, id: usize) -> [u64; 4];

    fn kids_len(&self, id: usize) -> usize;
    fn kid(&self, id: usize, idx: usize) -> usize;

    fn gr_locate_and_decode(&mut self, id: usize, target: u32) -> Result<bool, Self::Err>;
    fn gr_peek_gid(&mut self, id: usize, target: u32) -> Result<u32, Self::Err>;
    fn gr_peek_pages(&mut self, id: usize) -> Result<Option<[u64; 4]>, Self::Err>;
    fn leaf_seek(&mut self, id: usize, target: u32) -> Result<bool, Self::Err>;

    fn or_has_heap(&self, id: usize) -> bool;
    fn or_heapified(&self, id: usize) -> bool;
    fn set_or_heapified(&mut self, id: usize, v: bool);
    fn or_hlen(&self, id: usize) -> usize;
    fn set_or_hlen(&mut self, id: usize, n: usize);
    fn or_heap_build(&mut self, id: usize) -> usize;
    fn or_heap_top(&self, id: usize) -> usize;
    fn or_heap_sift_down(&mut self, id: usize, hlen: usize, i: usize);
    fn or_heap_park_top(&mut self, id: usize, hlen: usize);
    fn or_merge_at(&mut self, id: usize, mg: u32, hlen: usize);

    fn and2_into(&mut self, dst: usize, a: usize, b: usize, mask: [u64; 4]);
    fn and2_self(&mut self, dst: usize, b: usize);
    fn or2_into(&mut self, dst: usize, acc_is_dst: bool, acc_id: usize, b: usize, buf_slot: usize);
    fn andnot_into(&mut self, dst: usize, a: usize, b: usize);
    fn copy_grp(&mut self, dst: usize, src: usize);

    fn and_count2(&self, a: usize, b: usize) -> u64;
    fn grp_count(&self, id: usize) -> u64;
    fn cur_total(&self, id: usize) -> Option<u64>;
    fn grp_tids_append(&mut self, id: usize, out_pos: usize) -> usize;

    fn gr_total(&self, id: usize) -> u64;
    fn ls_total(&self, id: usize) -> u64;
    fn op_est(&self, id: usize) -> u64;
}

#[inline]
pub const fn pages_empty(p: [u64; 4]) -> bool {
    (p[0] | p[1] | p[2] | p[3]) == 0
}

#[inline]
fn or_cur_gid<H: CurHost>(h: &H, id: usize) -> i64 {
    match h.state(id) {
        1 => i64::from(h.cur_gid(id)),
        0 => -1,
        _ => i64::MAX,
    }
}

/// Estimates the upper bound of postings a cursor can yield (`cur_est`).
pub fn cur_est<H: CurHost>(h: &H, id: usize) -> u64 {
    match h.kind(id) {
        CurKind::Grouped => h.gr_total(id),
        CurKind::List => h.ls_total(id),
        CurKind::And | CurKind::Or | CurKind::AndNot | CurKind::Other => {
            let est = h.op_est(id);
            if est != 0 || h.kids_len(id) != 1 {
                est
            } else {
                cur_est(h, h.kid(id, 0))
            }
        }
    }
}

/// Seeks cursor `id` to the first group with `gid >= target`, stopping early past `limit`.
pub(crate) fn cur_seek_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    target: u32,
    limit: u32,
) -> Result<bool, H::Err> {
    match h.kind(id) {
        CurKind::And => and_seek_lim(h, id, target, limit),
        CurKind::Or => or_seek_lim(h, id, target, limit),
        CurKind::AndNot => andnot_seek_lim(h, id, target, limit),
        CurKind::Grouped => h.gr_locate_and_decode(id, target),
        CurKind::List | CurKind::Other => h.leaf_seek(id, target),
    }
}

/// Peeks the first `gid >= target` without decoding a GROUPED group's offsets.
pub fn peek_gid_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    target: u32,
    limit: u32,
) -> Result<u32, H::Err> {
    if h.kind(id) != CurKind::Grouped {
        return Ok(if cur_seek_lim(h, id, target, limit)? {
            h.cur_gid(id)
        } else {
            u32::MAX
        });
    }
    if h.state(id) == 2 {
        return Ok(u32::MAX);
    }
    if h.state(id) == 1 && h.cur_gid(id) >= target {
        return h.gr_peek_gid(id, target);
    }
    h.gr_peek_gid(id, target)
}

fn kid_pages<H: CurHost>(h: &mut H, kid: usize, gid: u32, limit: u32) -> Result<[u64; 4], H::Err> {
    if h.state(kid) == 1 && h.cur_gid(kid) == gid {
        return Ok(h.cur_pages(kid));
    }
    if let Some(pages) = h.gr_peek_pages(kid)? {
        return Ok(pages);
    }
    let _ = cur_seek_lim(h, kid, gid, limit)?;
    Ok(h.cur_pages(kid))
}

/// Aligns `kids[..]` on a common `gid` in `[*target, limit]` whose page masks intersect.
/// Returns `1` on match, `0` when exhausted, or `-1` when stopped at `limit`.
pub(crate) fn and_align_lim<H: CurHost>(
    h: &mut H,
    kids: &[usize],
    target: &mut u32,
    mask_dst: &mut [u64; 4],
    limit: u32,
) -> Result<i32, H::Err> {
    let k = kids.len();
    loop {
        if *target > limit {
            return Ok(-1);
        }
        let mut gid = peek_gid_lim(h, kids[0], *target, limit)?;
        if gid == u32::MAX {
            return Ok(if h.state(kids[0]) == 2 { 0 } else { -1 });
        }
        if gid > limit {
            return Ok(-1);
        }
        *target = gid;
        *mask_dst = kid_pages(h, kids[0], gid, limit)?;
        let mut i = 1usize;
        for idx in 1..k {
            gid = peek_gid_lim(h, kids[idx], *target, limit)?;
            if gid == u32::MAX {
                return Ok(if h.state(kids[idx]) == 2 { 0 } else { -1 });
            }
            if gid > limit {
                return Ok(-1);
            }
            if gid != *target {
                break;
            }
            let pg = kid_pages(h, kids[idx], gid, limit)?;
            for j in 0..4 {
                mask_dst[j] &= pg[j];
            }
            if pages_empty(*mask_dst) {
                break;
            }
            i = idx + 1;
        }
        if i == k {
            for &kid in kids {
                let _ = cur_seek_lim(h, kid, *target, limit)?;
            }
            return Ok(1);
        }
        *target = if gid > *target { gid } else { *target + 1 };
    }
}

/// Seeks an `AND` cursor to the first non-empty group with `gid >= target` (stopping past `limit`).
pub fn and_seek_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    mut target: u32,
    limit: u32,
) -> Result<bool, H::Err> {
    if h.state(id) == 2 {
        return Ok(false);
    }
    if h.state(id) == 1 && h.cur_gid(id) >= target {
        return Ok(true);
    }
    let k = h.kids_len(id);
    let mut kids_stack = [0usize; 32];
    let mut kids_vec = Vec::new();
    let kids: &[usize] = if k <= kids_stack.len() {
        for (idx, slot) in kids_stack.iter_mut().take(k).enumerate() {
            *slot = h.kid(id, idx);
        }
        &kids_stack[..k]
    } else {
        kids_vec.reserve(k);
        for idx in 0..k {
            kids_vec.push(h.kid(id, idx));
        }
        &kids_vec
    };
    let mut m = [0u64; 4];
    loop {
        let found = and_align_lim(h, kids, &mut target, &mut m, limit)?;
        if found <= 0 {
            h.set_state(id, if found < 0 { 0 } else { 2 });
            return Ok(false);
        }
        h.and2_into(id, kids[0], kids[1], m);
        for &kid in &kids[2..] {
            if pages_empty(h.cur_pages(id)) {
                break;
            }
            h.and2_self(id, kid);
        }
        if !pages_empty(h.cur_pages(id)) {
            h.set_state(id, 1);
            return Ok(true);
        }
        target = target.saturating_add(1);
    }
}

fn or_seek_heap_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    target: u32,
    limit: u32,
) -> Result<bool, H::Err> {
    if !h.or_heapified(id) || h.state(id) == 0 {
        let built = h.or_heap_build(id);
        h.set_or_hlen(id, built);
    }
    let mut hlen = h.or_hlen(id);
    let mut parked = 0usize;
    while hlen > 0 && or_cur_gid(h, h.or_heap_top(id)) < i64::from(target) {
        let top = h.or_heap_top(id);
        if cur_seek_lim(h, top, target, limit)? {
            h.or_heap_sift_down(id, hlen, 0);
            continue;
        }
        if h.state(top) != 2 {
            parked += 1;
        }
        hlen -= 1;
        h.or_heap_park_top(id, hlen);
        h.or_heap_sift_down(id, hlen, 0);
    }
    h.set_or_hlen(id, hlen);
    h.set_or_heapified(id, parked == 0);
    if hlen == 0 {
        if limit == u32::MAX {
            h.set_state(id, 2);
        }
        return Ok(false);
    }
    let mg = h.cur_gid(h.or_heap_top(id));
    if mg > limit {
        return Ok(false);
    }
    h.or_merge_at(id, mg, hlen);
    Ok(true)
}

/// Seeks an `OR` cursor to the first group with `gid >= target` (stopping past `limit`).
pub fn or_seek_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    target: u32,
    limit: u32,
) -> Result<bool, H::Err> {
    if h.state(id) == 2 {
        return Ok(false);
    }
    if h.state(id) == 1 && h.cur_gid(id) >= target {
        return Ok(true);
    }
    let k = h.kids_len(id);
    if h.or_has_heap(id) && k > OR_HEAP_MIN {
        return or_seek_heap_lim(h, id, target, limit);
    }
    let mut mg = u32::MAX;
    for i in 0..k {
        let kid = h.kid(id, i);
        if cur_seek_lim(h, kid, target, limit)? {
            let gid = h.cur_gid(kid);
            if gid < mg {
                mg = gid;
            }
        }
    }
    if mg == u32::MAX {
        if limit == u32::MAX {
            h.set_state(id, 2);
        }
        return Ok(false);
    }
    if mg > limit {
        return Ok(false);
    }
    let mut acc: Option<usize> = None;
    let mut acc_is_dst = false;
    let mut nb = 0usize;
    for i in 0..k {
        let kid = h.kid(id, i);
        if h.state(kid) != 1 || h.cur_gid(kid) != mg {
            continue;
        }
        match acc {
            None => acc = Some(kid),
            Some(prev) => {
                h.or2_into(id, acc_is_dst, prev, kid, nb & 1);
                nb += 1;
                acc = Some(id);
                acc_is_dst = true;
            }
        }
    }
    if let Some(src) = acc
        && !acc_is_dst
    {
        h.copy_grp(id, src);
    }
    h.set_state(id, 1);
    Ok(true)
}

/// Seeks an `ANDNOT` cursor (`kid[0] AND NOT kid[1]`) to `gid >= target` (stopping past `limit`).
pub fn andnot_seek_lim<H: CurHost>(
    h: &mut H,
    id: usize,
    mut target: u32,
    limit: u32,
) -> Result<bool, H::Err> {
    if h.state(id) == 2 {
        return Ok(false);
    }
    if h.state(id) == 1 && h.cur_gid(id) >= target {
        return Ok(true);
    }
    let k0 = h.kid(id, 0);
    let k1 = h.kid(id, 1);
    while cur_seek_lim(h, k0, target, limit)? {
        let agid = h.cur_gid(k0);
        if agid > limit {
            h.set_state(id, 0);
            return Ok(false);
        }
        let has_b = cur_seek_lim(h, k1, agid, limit)?;
        if !has_b || h.cur_gid(k1) != agid {
            h.copy_grp(id, k0);
            h.set_state(id, 1);
            return Ok(true);
        }
        h.andnot_into(id, k0, k1);
        if !pages_empty(h.cur_pages(id)) {
            h.set_state(id, 1);
            return Ok(true);
        }
        target = agid.saturating_add(1);
    }
    h.set_state(id, if limit == u32::MAX { 2 } else { 0 });
    Ok(false)
}

/// Seeks cursor `id` to exact `gid` without looking past `gid`.
pub fn seek_eq<H: CurHost>(h: &mut H, id: usize, gid: u32) -> Result<bool, H::Err> {
    Ok(cur_seek_lim(h, id, gid, gid)? && h.cur_gid(id) == gid)
}

fn and_count2<H: CurHost>(h: &mut H, k0: usize, k1: usize) -> Result<u64, H::Err> {
    let kids = [k0, k1];
    let mut total = 0u64;
    let mut t = 0u32;
    let mut m = [0u64; 4];
    while and_align_lim(h, &kids, &mut t, &mut m, u32::MAX)? > 0 {
        total += h.and_count2(k0, k1);
        t = t.saturating_add(1);
    }
    Ok(total)
}

fn cur_next_group<H: CurHost>(h: &mut H, id: usize) -> Result<bool, H::Err> {
    let target = if h.state(id) != 0 {
        h.cur_gid(id).saturating_add(1)
    } else {
        0
    };
    cur_seek_lim(h, id, target, u32::MAX)
}

/// Counts all postings yielded by cursor `id`, using fast 2-way `and_count` when applicable.
pub fn cur_count<H: CurHost>(h: &mut H, id: usize) -> Result<u64, H::Err> {
    let kind = h.kind(id);
    if matches!(kind, CurKind::And | CurKind::Or | CurKind::AndNot) && h.kids_len(id) == 2 {
        let k0 = h.kid(id, 0);
        let k1 = h.kid(id, 1);
        if kind == CurKind::And {
            return and_count2(h, k0, k1);
        }
        if let (Some(na), Some(nb)) = (h.cur_total(k0), h.cur_total(k1)) {
            let base = if kind == CurKind::Or { na + nb } else { na };
            return Ok(base - and_count2(h, k0, k1)?);
        }
    }
    let mut total = 0u64;
    while cur_next_group(h, id)? {
        total += h.grp_count(id);
    }
    Ok(total)
}

/// Decodes all TIDs yielded by cursor `id`, returning the total number written.
pub fn cur_tids<H: CurHost>(h: &mut H, id: usize) -> Result<usize, H::Err> {
    let mut n = 0usize;
    while cur_next_group(h, id)? {
        n += h.grp_tids_append(id, n);
    }
    Ok(n)
}
