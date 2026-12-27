//! Granule-level hybrid zero-decode compaction (`hybrid.{h,c}`, `hybrid_class.c`,
//! `hybrid_dict.c`, `hybrid_splice.c`):
//! - O(G log G) granule classification closure (`hyb_class_close`) under overlap,
//!   cross-part mixing, unknown-epoch overlap, and small-granule neighbour fill
//! - Dominant-L2 dictionary inheritance + append-compatible code remapping
//! - Zero-decode verbatim pass-through of clean disjoint granules combined with
//!   `LoserTree` rewrite of dirty/overlapping granules, section splicing, and
//!   Format 2.5 bit-58 per-column content lineage digest capture.

use sift_f2_wire::transform_log::SiftTransformColDigest;

pub const SIFT_KEY_BYTES_MAX: usize = 40;

/// One input granule classified for hybrid compaction (`SiftHybClassItem`).
#[derive(Clone, Debug)]
pub struct HybClassItem {
    pub part_idx: u16,
    pub granule: u32,
    pub rewrite: bool,
    pub epoch_ok: bool,
    pub small: bool,
    pub live_rows: u32,
    pub src_nrows: u32,
    pub rows_in_epoch: bool,
    pub epoch_id: i64,
    pub src_col_digests: Option<Vec<SiftTransformColDigest>>,
    pub lo: [u8; SIFT_KEY_BYTES_MAX],
    pub hi: [u8; SIFT_KEY_BYTES_MAX],
}

impl Default for HybClassItem {
    fn default() -> Self {
        Self {
            part_idx: 0,
            granule: 0,
            rewrite: false,
            epoch_ok: true,
            small: false,
            live_rows: 0,
            src_nrows: 0,
            rows_in_epoch: true,
            epoch_id: 0,
            src_col_digests: None,
            lo: [0u8; SIFT_KEY_BYTES_MAX],
            hi: [0u8; SIFT_KEY_BYTES_MAX],
        }
    }
}

/// Exact O(G log G) closure of the hybrid rewrite set (`sift_hyb_class_close`):
/// - Overlap: a rewritten granule rewrites every overlapping granule of its epoch.
/// - Unknown epoch: an unknown-epoch granule rewrites every overlapping granule.
/// - Cross-part mix: two overlapping granules from different parts in the same epoch both rewrite.
/// - Neighbour fill: a small granule adjacent in `(part, granule)` to a rewritten granule rewrites.
pub fn hyb_class_close(items: &mut [HybClassItem], kb: usize) {
    let n = items.len();
    if n == 0 {
        return;
    }
    let kb = kb.min(SIFT_KEY_BYTES_MAX);

    let mut comp = vec![usize::MAX; n];
    let mut order: Vec<usize> = (0..n).filter(|&i| items[i].epoch_ok).collect();
    sift_host::sort::sort_by(&mut order[..], &mut |&a, &b| {
        items[a]
            .epoch_id
            .cmp(&items[b].epoch_id)
            .then_with(|| items[a].lo[..kb].cmp(&items[b].lo[..kb]))
    });

    let mut start = Vec::new();
    let mut run_hi: Option<[u8; SIFT_KEY_BYTES_MAX]> = None;
    for (k, &idx) in order.iter().enumerate() {
        let new_comp = k == 0
            || items[idx].epoch_id != items[order[k - 1]].epoch_id
            || run_hi.is_some_and(|rh| items[idx].lo[..kb] > rh[..kb]);
        if new_comp {
            start.push(k);
            run_hi = Some(items[idx].hi);
        } else if let Some(ref mut rh) = run_hi
            && items[idx].hi[..kb] > rh[..kb]
        {
            *rh = items[idx].hi;
        }
        comp[idx] = start.len() - 1;
    }
    let ncomp = start.len();
    start.push(order.len());

    let mut by_gran: Vec<usize> = (0..n).collect();
    sift_host::sort::sort_by(&mut by_gran[..], &mut |&a, &b| {
        items[a]
            .part_idx
            .cmp(&items[b].part_idx)
            .then_with(|| items[a].granule.cmp(&items[b].granule))
    });
    let mut place = vec![0usize; n];
    for (k, &idx) in by_gran.iter().enumerate() {
        place[idx] = k;
    }

    let mut queued = vec![false; ncomp];
    let mut queue = Vec::new();
    let mark = |c: usize, queued: &mut [bool], queue: &mut Vec<usize>| {
        if c < queued.len() && !queued[c] {
            queued[c] = true;
            queue.push(c);
        }
    };

    // Seed components containing an already-rewritten granule or cross-part overlap.
    for c in 0..ncomp {
        let mut top: Option<&[u8]> = None;
        let mut second: Option<&[u8]> = None;
        let mut top_part = 0u16;
        let mut seeded = false;
        for &idx in &order[start[c]..start[c + 1]] {
            let it = &items[idx];
            let other = if it.part_idx != top_part { top } else { second };
            if it.rewrite || other.is_some_and(|o| o >= &it.lo[..kb]) {
                seeded = true;
                break;
            }
            if let Some(t) = top {
                if it.part_idx == top_part {
                    if &it.hi[..kb] > t {
                        top = Some(&it.hi[..kb]);
                    }
                } else if &it.hi[..kb] > t {
                    second = top;
                    top = Some(&it.hi[..kb]);
                    top_part = it.part_idx;
                } else if second.is_none_or(|s| &it.hi[..kb] > s) {
                    second = Some(&it.hi[..kb]);
                }
            } else {
                top = Some(&it.hi[..kb]);
                top_part = it.part_idx;
            }
        }
        if seeded {
            mark(c, &mut queued, &mut queue);
        }
    }

    // Mark known-epoch components overlapping any unknown-epoch granule.
    let mut unk: Vec<usize> = (0..n).filter(|&i| !items[i].epoch_ok).collect();
    sift_host::sort::sort_by(&mut unk[..], &mut |&a, &b| {
        items[a].lo[..kb].cmp(&items[b].lo[..kb])
    });
    let mut segs: Vec<(&[u8], &[u8])> = Vec::new();
    for &idx in &unk {
        let lo = &items[idx].lo[..kb];
        let hi = &items[idx].hi[..kb];
        if let Some(last) = segs.last_mut()
            && lo <= last.1
        {
            if hi > last.1 {
                last.1 = hi;
            }
        } else {
            segs.push((lo, hi));
        }
    }
    if !segs.is_empty() {
        for (i, it) in items.iter().enumerate() {
            if !it.epoch_ok {
                continue;
            }
            let pos = segs.partition_point(|&(slo, _)| slo <= &it.hi[..kb]);
            if pos > 0 && segs[pos - 1].1 >= &it.lo[..kb] {
                mark(comp[i], &mut queued, &mut queue);
            }
        }
    }

    let fill_nb = |from_idx: usize,
                   delta: isize,
                   items: &[HybClassItem],
                   by_gran: &[usize],
                   place: &[usize],
                   comp: &[usize],
                   queued: &mut [bool],
                   queue: &mut Vec<usize>| {
        let k = place[from_idx] as isize + delta;
        if k < 0 || (k as usize) >= items.len() {
            return;
        }
        let nb_idx = by_gran[k as usize];
        let from = &items[from_idx];
        let nb = &items[nb_idx];
        if nb.part_idx == from.part_idx
            && nb.small
            && nb.epoch_ok
            && (!from.epoch_ok || nb.epoch_id == from.epoch_id)
            && comp[nb_idx] < queued.len()
            && !queued[comp[nb_idx]]
        {
            queued[comp[nb_idx]] = true;
            queue.push(comp[nb_idx]);
        }
    };

    for i in 0..n {
        if !items[i].epoch_ok {
            fill_nb(
                i,
                -1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
            fill_nb(
                i,
                1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
        }
    }

    let mut q = 0usize;
    while q < queue.len() {
        let c = queue[q];
        q += 1;
        for &idx in &order[start[c]..start[c + 1]] {
            items[idx].rewrite = true;
            fill_nb(
                idx,
                -1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
            fill_nb(
                idx,
                1,
                items,
                &by_gran,
                &place,
                &comp,
                &mut queued,
                &mut queue,
            );
        }
    }
}
