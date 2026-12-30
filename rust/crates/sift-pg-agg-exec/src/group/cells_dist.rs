use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::abi::vec::CSiftBatchSel;
use crate::group::abi::{CAggSet, CSiftAggGroup, group_dist_tiers};
use crate::group::cells::dist_nan;
use crate::group::dist::sift_rs_group_dist_plain as sift_r3_cells_dist_plain;
use crate::group::dist_fused::{
    sift_rs_group_dist_fused_group_arms as sift_r3_cells_dist_fused_group_arms,
    sift_rs_group_dist_fused_plain_arms as sift_r3_cells_dist_fused_plain_arms,
};
use crate::group::dist_ops::sift_rs_group_dist_group_rows as sift_r3_cells_dist_group_rows;
use crate::leaf::{group_filter_take_c, sift_r3_fmasks_rows};
use crate::shared::exec_abi_vec::CSiftVec;

use sift_pg_base::guard::opt_slice;

fn dist_cell_arms(g: &CSiftAggGroup, f: i32, aggs: &[i32], i: usize) -> u64 {
    // SAFETY: reads `dslot`, `dfused`, `dfused_arm` from `SiftAggGroup`.
    unsafe {
        let naggs = (*g.spec).naggs.max(0) as usize;
        let dslot = opt_slice(g.dslot, naggs);
        let ndist = g.ndist.max(0) as usize;
        let dfused = opt_slice(g.dfused, ndist);
        let dfused_arm = opt_slice(g.dfused_arm, ndist);
        let mut arms = 0u64;
        for (k, &agg) in aggs.iter().enumerate() {
            let slot = dslot[agg as usize] as usize;
            if dfused[slot] != f {
                continue;
            }
            if k < i {
                return 0;
            }
            arms |= 1u64 << (dfused_arm[slot] as u32);
        }
        arms
    }
}

pub(super) unsafe fn cells_dist_grouped(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    aggs: &[i32],
    argvec: *const *mut CSiftVec,
    chunk: u16,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let g_ref = &*g;
        let naggs = (*g_ref.spec).naggs.max(0) as usize;
        let dslot = opt_slice(g_ref.dslot, naggs);
        let dfused = opt_slice(g_ref.dfused, g_ref.ndist.max(0) as usize);
        let argvecs = opt_slice(argvec, naggs);
        let tiers = group_dist_tiers(g_ref);
        for (i, &agg) in aggs.iter().enumerate() {
            let agg_u = agg as usize;
            let f = if tiers {
                dfused[dslot[agg_u] as usize]
            } else {
                -1
            };
            if f >= 0 {
                let arms = dist_cell_arms(g_ref, f, aggs, i);
                if arms != 0 {
                    sift_r3_cells_dist_fused_group_arms(g, set, f, argvecs[agg_u], arms, chunk)?;
                }
            } else {
                dist_nan(g, set, agg, argvecs[agg_u], ptr::null(), 0, chunk)?;
                crate::guard::call_host(|__eb| {
                    sift_r3_cells_dist_group_rows(g, set, agg, argvec, chunk, __eb)
                })?;
            }
        }
    }
    Ok(())
}

pub(super) unsafe fn cells_dist_plain(
    g: *mut CSiftAggGroup,
    set: *mut CAggSet,
    aggs: &[i32],
    argvec: *const *mut CSiftVec,
    bs: &CSiftBatchSel,
    filters: bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let g_ref = &*g;
        let spec = &*g_ref.spec;
        let naggs = spec.naggs.max(0) as usize;
        let spec_aggs = opt_slice(spec.agg, naggs);
        let argvecs = opt_slice(argvec, naggs);
        let tiers = group_dist_tiers(g_ref);
        let dslot = opt_slice(g_ref.dslot, naggs);
        let dfused = opt_slice(g_ref.dfused, g_ref.ndist.max(0) as usize);
        let fused_plan = opt_slice(g_ref.fused_plan, g_ref.nfused.max(0) as usize);
        let fmasks = g_ref.fmasks;
        for (i, &agg) in aggs.iter().enumerate() {
            let agg_u = agg as usize;
            let f = if tiers {
                dfused[dslot[agg_u] as usize]
            } else {
                -1
            };
            let mut taken = bs.n_active;
            let take = if filters {
                group_filter_take_c(g, &spec_aggs[agg_u], bs, &mut taken)
            } else {
                bs.mask.as_ptr()
            };
            if taken != 0 {
                crate::try_status!(crate::common::status(
                    dist_nan(g, set, agg, argvecs[agg_u], take, bs.n_raw, 0),
                    err,
                ));
            }
            if f >= 0 {
                let arms = dist_cell_arms(g_ref, f, aggs, i);
                if arms != 0 {
                    let fclause_mask = fused_plan[f as usize].fclause_mask;
                    let frows = if g_ref.filters_active && fclause_mask != 0 {
                        sift_r3_fmasks_rows(fmasks.cast())
                    } else {
                        ptr::null()
                    };
                    crate::try_status!(crate::common::status(
                        sift_r3_cells_dist_fused_plain_arms(
                            g,
                            set,
                            f,
                            argvecs[agg_u],
                            arms,
                            bs,
                            frows,
                        ),
                        err,
                    ));
                }
            } else if taken != 0 {
                crate::try_status!(sift_r3_cells_dist_plain(
                    g, set, agg, bs.n_raw, take, argvec, err
                ));
            }
        }
    }
    SiftStatus::Ok
}
