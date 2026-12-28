//! Delete routing, L0 href-slab delete intersection, grace-period flush policy,
//! and unified MVCC deletion visibility (`src/col/f2/del/{route.c,delete.h,slab.{h,c}}`).

use crate::pend_del::PendDelRec;

/// Threshold at or above which deletes bypass the pending buffer and fold directly
/// into part deletion vectors (`SIFT_BULK_DEL_MIN`).
pub const SIFT_BULK_DEL_MIN: usize = 64;

/// Computes which deletes in `recs` hit any sorted heap-reference TID in `sorted_tids`
/// (`sift_del_slab_hits`). Returns `(hit_count, hit_flags)`.
pub fn del_slab_hits(sorted_tids: &[u64], recs: &[PendDelRec]) -> (usize, Vec<bool>) {
    let mut hits = vec![false; recs.len()];
    let mut count = 0usize;
    if sorted_tids.is_empty() {
        return (0, hits);
    }
    let lo = sorted_tids[0];
    let hi = *sorted_tids.last().unwrap_or(&0);
    for (i, &r) in recs.iter().enumerate() {
        if r.is_succ() {
            continue;
        }
        let tid = r.raw_tid();
        if tid < lo || tid > hi {
            continue;
        }
        if sorted_tids.binary_search(&tid).is_ok() {
            hits[i] = true;
            count += 1;
        }
    }
    (count, hits)
}

/// Returns `true` if any unresolved delete TID in `tids[..n]` may lie within `[tid_min, tid_max]`
/// of a part (or if `tid_max == 0`, meaning TID bounds are absent).
pub fn part_may_hold_dels(tids: &[u64], done: &[bool], tid_min: u64, tid_max: u64) -> bool {
    if tid_max == 0 {
        return true;
    }
    for (&tid, &is_done) in tids.iter().zip(done.iter()) {
        if !is_done && tid >= tid_min && tid <= tid_max {
            return true;
        }
    }
    false
}

/// Counts unresolved entries (`!done[i]`).
#[inline]
pub fn count_unresolved(done: &[bool]) -> usize {
    done.iter().filter(|&&d| !d).count()
}

#[derive(Debug)]
pub struct LfViewRacedArgs {
    pub now_manifest_blk: u32,
    pub v_manifest_blk: u32,
    pub now_manifest_gen: u64,
    pub v_manifest_gen: u64,
    pub now_tail_blk: u32,
    pub v_tail_blk: u32,
    pub now_l0_head: u32,
    pub invalid_blk: u32,
    pub check_pd: bool,
    pub now_pd_head: u32,
    pub v_pd_head: u32,
    pub now_flags: u32,
    pub v_flags: u32,
    pub is_index: bool,
    pub now_tail_seq: u64,
    pub v_tail_seq: u64,
    pub now_cd_appends: u64,
    pub v_cd_appends: u64,
}
/// Determines whether a lock-free bulk delete view raced with concurrent partition changes.
#[inline]
pub const fn lf_view_raced(
    LfViewRacedArgs {
        now_manifest_blk,
        v_manifest_blk,
        now_manifest_gen,
        v_manifest_gen,
        now_tail_blk,
        v_tail_blk,
        now_l0_head,
        invalid_blk,
        check_pd,
        now_pd_head,
        v_pd_head,
        now_flags,
        v_flags,
        is_index,
        now_tail_seq,
        v_tail_seq,
        now_cd_appends,
        v_cd_appends,
    }: LfViewRacedArgs,
) -> bool {
    now_manifest_blk != v_manifest_blk
        || now_manifest_gen != v_manifest_gen
        || now_tail_blk != v_tail_blk
        || now_l0_head != invalid_blk
        || (check_pd && now_pd_head != v_pd_head)
        || now_flags != v_flags
        || (is_index && (now_tail_seq != v_tail_seq || now_cd_appends != v_cd_appends))
}

/// Computes the new `section_flags` for a part after applying an in-place DV delta append,
/// returning `Some(new_flags)` if the part descriptor in the manifest needs an update.
#[inline]
pub const fn dv_delta_updated_section_flags(
    cur_flags: u32,
    sflags: u32,
    dv_meta_flag: u32,
) -> Option<u32> {
    if (cur_flags & sflags) != sflags || (cur_flags & dv_meta_flag) != 0 {
        Some((cur_flags & !dv_meta_flag) | sflags)
    } else {
        None
    }
}
