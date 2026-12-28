use crate::guard::opt_slice;
use core::ffi::c_int;
use sift_bm25::SIFT_BLKS_PER_SB;
use sift_bm25::posting::postw_logic::CGroupScore;
use sift_bm25::posting::tf::{
    post_blob_len, post_bmw128_ub_params, post_bounds_span_plan, post_count_blkbound_rows,
    post_validate_inline,
};
use sift_bm25::walk_verify::{
    CPartStats, VerifyGroupBoundsArgs, VerifyLiveLegacyArgs, WalkFinalizePartsArgs,
    verify_group_bounds, verify_live_legacy, walk_finalize_parts,
};
/* ---- bm25/bridge/walk.c ---- */
#[derive(Debug)]
pub struct SiftRsWalkVerifyLiveLegacyArgs<'a0> {
    pub nsb: u32,
    pub live_npages: u32,
    pub ndocs: u64,
    pub lh_nsb: u32,
    pub lh_ndead: u32,
    pub dirty_bytes: &'a0 [u8],
    pub live_bytes: *const u8,
    pub live_len: usize,
    pub dirty_flag: bool,
    pub live_out: *mut u64,
}
pub unsafe fn sift_rs_walk_verify_live_legacy(
    SiftRsWalkVerifyLiveLegacyArgs {
        nsb,
        live_npages,
        ndocs,
        lh_nsb,
        lh_ndead,
        dirty_bytes,
        live_bytes,
        live_len,
        dirty_flag,
        live_out,
    }: SiftRsWalkVerifyLiveLegacyArgs<'_>,
) -> c_int {
    unsafe {
        let (db, lb) = (dirty_bytes, opt_slice(live_bytes, live_len));
        let res = verify_live_legacy(VerifyLiveLegacyArgs {
            nsb,
            live_npages,
            ndocs,
            lh_nsb,
            lh_ndead,
            dirty_bytes: db,
            live_bytes: lb,
            dirty_flag,
        });
        if live_bytes.is_null() {
            return match res {
                Err((1, _)) => 1,
                _ => 0,
            };
        }
        match res {
            Ok(()) => 0,
            Err((code, live)) => {
                sift_pg_base::guard::write_opt(live_out, live);
                code
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsWalkVerifyGroupBoundsArgs<'a0> {
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub tids: *const u64,
    pub tfs: *const u8,
    pub dls: *const u16,
    pub k: u32,
    pub max_bound: u8,
    pub grp_bound: u8,
    pub blk_bound: *const u8,
    pub bad_idx_out: &'a0 mut u32,
    pub bad_ub_out: *mut u8,
}
pub unsafe fn sift_rs_walk_verify_group_bounds(
    SiftRsWalkVerifyGroupBoundsArgs {
        k1,
        b,
        avgdl,
        tids,
        tfs,
        dls,
        k,
        max_bound,
        grp_bound,
        blk_bound,
        bad_idx_out,
        bad_ub_out,
    }: SiftRsWalkVerifyGroupBoundsArgs<'_>,
) -> bool {
    unsafe {
        let ku = k as usize;
        let mut blks = [0u8; SIFT_BLKS_PER_SB];
        let res = {
            blks.copy_from_slice(opt_slice(blk_bound, SIFT_BLKS_PER_SB));
            verify_group_bounds(VerifyGroupBoundsArgs {
                k1,
                b,
                avgdl,
                tids: opt_slice(tids, ku),
                tfs: opt_slice(tfs, ku),
                dls: opt_slice(dls, ku),
                max_bound,
                grp_bound,
                blk_bound: &blks,
            })
        };
        match res {
            Ok(()) => true,
            Err((idx, ub)) => {
                *bad_idx_out = idx as u32;
                sift_pg_base::guard::write_opt(bad_ub_out, ub);
                false
            }
        }
    }
}
#[derive(Debug)]
pub struct SiftRsWalkFinalizePartsArgs {
    pub ps: *mut CPartStats,
    pub docmap_off: u64,
    pub docmap_len: u64,
    pub dm_dir_off: u64,
    pub dm_recs_end: u64,
    pub dict_len: u64,
    pub dictidx_len: u64,
    pub dictroot_n: u64,
    pub fst_bytes: u64,
}
pub unsafe fn sift_rs_walk_finalize_parts(
    SiftRsWalkFinalizePartsArgs {
        ps,
        docmap_off,
        docmap_len,
        dm_dir_off,
        dm_recs_end,
        dict_len,
        dictidx_len,
        dictroot_n,
        fst_bytes,
    }: SiftRsWalkFinalizePartsArgs,
) {
    if let Some(p) = unsafe { ps.as_mut() } {
        walk_finalize_parts(WalkFinalizePartsArgs {
            ps: p,
            docmap_off,
            docmap_len,
            dm_dir_off,
            dm_recs_end,
            dict_len,
            dictidx_len,
            dictroot_n,
            fst_bytes,
        });
    }
}
/* ---- bm25/bridge/posting.c ---- */
pub unsafe fn sift_rs_post_blob_len(flags: u8, post_len: u64, pos_len: u64, out: &mut u64) -> bool {
    let Some(len) = post_blob_len(flags, post_len, pos_len) else {
        return false;
    };
    unsafe { sift_pg_base::guard::write_opt(out, len) };
    true
}
pub fn sift_rs_post_validate_inline(flags: u8, df: u32, inline_keys: &[u64]) -> bool {
    let keys = inline_keys;
    post_validate_inline(flags, df, keys)
}
pub fn sift_rs_post_count_blkbound(gs: &[CGroupScore]) -> u32 {
    let slice = gs;
    post_count_blkbound_rows(slice)
}
#[derive(Debug)]
pub struct SiftRsPostBmw128UbParamsArgs<'a0, 'a1, 'a2, 'a3> {
    pub rank_lo: u32,
    pub rank_hi: u32,
    pub df: u32,
    pub nbmw: u32,
    pub k1: f32,
    pub b: f32,
    pub avgdl: f32,
    pub blo_out: &'a0 mut u32,
    pub cnt_out: &'a1 mut u32,
    pub k1_1mb_out: &'a2 mut f32,
    pub k1_b_inv_out: &'a3 mut f32,
}
pub fn sift_rs_post_bmw128_ub_params(
    SiftRsPostBmw128UbParamsArgs {
        rank_lo,
        rank_hi,
        df,
        nbmw,
        k1,
        b,
        avgdl,
        blo_out,
        cnt_out,
        k1_1mb_out,
        k1_b_inv_out,
    }: SiftRsPostBmw128UbParamsArgs<'_, '_, '_, '_>,
) -> bool {
    let Some((blo, cnt, k1_1mb, k1_b_inv)) =
        post_bmw128_ub_params(rank_lo, rank_hi, df, nbmw, k1, b, avgdl)
    else {
        return false;
    };

    *blo_out = blo;
    *cnt_out = cnt;
    *k1_1mb_out = k1_1mb;
    *k1_b_inv_out = k1_b_inv;

    true
}
pub unsafe fn sift_rs_post_bounds_span_plan(
    has_blob: bool,
    df: u32,
    lo: u32,
    hi: u32,
    count_out: &mut usize,
) -> c_int {
    let (mode, cnt) = post_bounds_span_plan(has_blob, df, lo, hi);
    unsafe { sift_pg_base::guard::write_opt(count_out, cnt) };
    mode
}
