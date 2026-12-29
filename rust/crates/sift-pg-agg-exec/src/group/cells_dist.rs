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

fn dist_cell_arms(g: &CSiftAggGroup, f: i32, aggs: &[i32], i: usize) -> u64 {
    // SAFETY: reads `dslot`, `dfused`, `dfused_arm` from `SiftAggGroup`.
    unsafe {
        let mut arms = 0u64;
        for (k, &agg) in aggs.iter().enumerate() {
            let slot = *g.dslot.add(agg as usize) as usize;
            if *g.dfused.add(slot) != f {
                continue;
            }
            if k < i {
                return 0;
            }
            arms |= 1u64 << (*g.dfused_arm.add(slot) as u32);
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
        let tiers = group_dist_tiers(g_ref);
        for (i, &agg) in aggs.iter().enumerate() {
            let f = if tiers {
                *g_ref.dfused.add(*g_ref.dslot.add(agg as usize) as usize)
            } else {
                -1
            };
            if f >= 0 {
                let arms = dist_cell_arms(g_ref, f, aggs, i);
                if arms != 0 {
                    crate::guard::call_host(|__eb| {
                        sift_r3_cells_dist_fused_group_arms(
                            g,
                            set,
                            f,
                            *argvec.add(agg as usize),
                            arms,
                            chunk,
                            __eb,
                        )
                    })?;
                }
            } else {
                dist_nan(
                    g,
                    set,
                    agg,
                    *argvec.add(agg as usize),
                    ptr::null(),
                    0,
                    chunk,
                )?;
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
        let spec = &*(*g).spec;
        let spec_aggs = spec.agg;
        let tiers = group_dist_tiers(&*g);
        let dslot = (*g).dslot;
        let dfused = (*g).dfused;
        let fused_plan = (*g).fused_plan;
        let fmasks = (*g).fmasks;
        for (i, &agg) in aggs.iter().enumerate() {
            let f = if tiers {
                *dfused.add(*dslot.add(agg as usize) as usize)
            } else {
                -1
            };
            let mut taken = bs.n_active;
            let take = if filters {
                group_filter_take_c(g, spec_aggs.add(agg as usize), bs, &mut taken)
            } else {
                bs.mask.as_ptr()
            };
            if taken != 0 {
                crate::try_status!(crate::common::status(
                    dist_nan(g, set, agg, *argvec.add(agg as usize), take, bs.n_raw, 0),
                    err,
                ));
            }
            if f >= 0 {
                let arms = dist_cell_arms(&*g, f, aggs, i);
                if arms != 0 {
                    let fclause_mask = (*fused_plan.add(f as usize)).fclause_mask;
                    let frows = if (*g).filters_active && fclause_mask != 0 {
                        sift_r3_fmasks_rows(fmasks.cast())
                    } else {
                        ptr::null()
                    };
                    crate::try_status!(crate::common::status(
                        sift_r3_cells_dist_fused_plain_arms(
                            g,
                            set,
                            f,
                            *argvec.add(agg as usize),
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
