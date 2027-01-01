use crate::SiftCur;
use crate::bitmap_api::{sift_cur_peek_gid, sift_cur_peek_pages};
use crate::caches_api::{sift_deadkeys_apply_bounds, sift_deadkeys_has_bounds};
use crate::consts::SIFT_BLKS_PER_SB;
use crate::consts::SIFT_KERN_PAD;
use crate::dispatch::io::pg_block_tf_check_on;
use crate::dispatch::stats::{pg_post_stats_pop, pg_post_stats_push};
use crate::eval_abi::CSiftPlan;
use crate::host::{pg_mcxt_current, pg_pfree};
use crate::livebounds_api::{sift_seg_apply_live_bounds, sift_seg_has_live_bounds};
use crate::phrase_api::doc_pass;
use crate::posting_api::CSiftPostingCursor;
use crate::posting_tf_api::{sift_post_block_tf, sift_post_group_tf};
use crate::seg_abi::CSiftSegment;
use crate::seg_abi::PageMask;
use sift_pg_base::guard::opt_slice;
use sift_pg_core::bm25::simd::SiftGrp;
#[inline]
pub(crate) unsafe fn rank_post_block_tf(
    pc: &mut CSiftPostingCursor<'_>,
    rank: u32,
    cnt: u32,
    total_n: u32,
    dst: &mut [u8],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_post_block_tf(pc, rank, cnt, crate::guard::opt_slice_mut(dst.as_mut_ptr().cast(), dst.len()));
        if pg_block_tf_check_on() {
            let all = crate::host::pg_alloc_res(
                pg_mcxt_current().as_ref(),
                (total_n as usize) + SIFT_KERN_PAD,
                false,
                false,
            )?
            .as_mut_ptr()
            .cast::<u8>();
            pg_post_stats_push();
            sift_post_group_tf(pc, all);
            pg_post_stats_pop();
            let all_sl = opt_slice(all, total_n as usize);
            let eq = &all_sl[rank as usize..(rank + cnt) as usize] == &dst[..cnt as usize];
            pg_pfree(all);
            if !eq {
                let msg = format!("block tf differs from the group tf at rank {rank} of {cnt}");
                return Err(sift_host::SiftError::invariant(msg));
            }
        }
    }
    Ok(())
}
unsafe fn cur_pages_match(c: &mut SiftCur<'_>, gid: u32, mask: &PageMask) -> bool {
    if c.cur_kind != 1 {
        return true;
    }
    if unsafe { sift_cur_peek_gid(c, gid) } != gid {
        return false;
    }
    let pages = if c.state == 1 && c.g.gid == gid { Some(c.g.pages) } else { unsafe { sift_cur_peek_pages(c) } };
    pages.is_none_or(|p| p.iter().zip(mask).any(|(a, b)| a & b != 0))
}
pub(crate) unsafe fn rank_seek_eq_cand<'a>(
    c: &'a mut SiftCur<'_>,
    gid: u32,
    mask: Option<&PageMask>,
) -> Option<&'a SiftGrp> {
    unsafe {
        if let Some(mask) = mask {
            if !cur_pages_match(c, gid, mask) {
                return None;
            }
            if c.cur_kind == 2 && c.children().iter().any(|kid| !cur_pages_match(&mut *kid.0.as_ptr(), gid, mask)) {
                return None;
            }
        }
        crate::bitmap_api::cur_seek_eq(c, gid)
    }
}
#[inline]
pub(crate) unsafe fn rank_has_live_bounds(seg: &mut CSiftSegment) -> bool {
    unsafe { sift_seg_has_live_bounds(seg) || sift_deadkeys_has_bounds(seg) }
}
pub(crate) unsafe fn rank_apply_live_bounds(
    seg: &mut CSiftSegment,
    post_off: u64,
    gid: u32,
    disk: &[u8; SIFT_BLKS_PER_SB],
) -> Option<[u8; SIFT_BLKS_PER_SB]> {
    let mut bounds = *disk;
    let persisted = unsafe { sift_seg_apply_live_bounds(seg, post_off, gid, &mut bounds) };
    let cached = unsafe { sift_deadkeys_apply_bounds(seg, post_off, gid, &mut bounds) };
    (persisted || cached).then_some(bounds)
}
#[inline]
pub(crate) fn rank_doc_pass_score(plan: &CSiftPlan, doc: &sift_abi::handles::Varlena, score: &mut f32) -> bool {
    doc_pass(plan, doc, Some(score))
}
