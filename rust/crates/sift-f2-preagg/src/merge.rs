//! Multi-way PAG2 preaggregate merge, k-way dictionary union, distinct-set &
//! HLL/KLL sketch merge, and fragmented slice coalescing (`src/col/f2/preagg/merge.c`).

use crate::wire::{
    PreaggBins, PreaggCell, PreaggCubeDesc, PreaggElemEnum, PreaggMeasure, SIFT_PAG_ENUM_SLOTS,
    SIFT_PAG_NBINS, SIFT_PCUBE_ELEM_ENUM, SIFT_PCUBE_ELEM_ENUM_NN, SIFT_PCUBE_PER_FACT,
};

fn combine_bins(dst: &mut PreaggBins, src: &PreaggBins) -> bool {
    for b in 0..SIFT_PAG_NBINS {
        let Some(v) = dst.n[b].checked_add(src.n[b]) else {
            return false;
        };
        dst.n[b] = v;
    }
    true
}

pub(crate) fn combine_enum_slots(
    cd: &PreaggCubeDesc,
    dst: &mut PreaggCell,
    src: &PreaggCell,
    is_add: bool,
) -> bool {
    let dst_ee = dst.fact_enum.get_or_insert_with(PreaggElemEnum::default);
    let src_ee = src.fact_enum.unwrap_or_default();
    let has_nn = (cd.flags & SIFT_PCUBE_ELEM_ENUM_NN) != 0;
    let dst_nn = if has_nn {
        Some(dst.fact_enum_nn.get_or_insert([0; SIFT_PAG_ENUM_SLOTS]))
    } else {
        None
    };
    let src_nn = src.fact_enum_nn.unwrap_or([0; SIFT_PAG_ENUM_SLOTS]);
    let mut dst_nn_local = dst_nn.as_ref().map(|a| **a);

    for (i, &src_nn_val) in src_nn.iter().enumerate().take(SIFT_PAG_ENUM_SLOTS) {
        if src_ee.hash[i] == 0 {
            continue;
        }
        let mut slot = 0usize;
        while slot < SIFT_PAG_ENUM_SLOTS
            && (!is_add || dst_ee.hash[slot] != 0)
            && dst_ee.hash[slot] != src_ee.hash[i]
        {
            slot += 1;
        }
        if slot == SIFT_PAG_ENUM_SLOTS {
            return false;
        }
        if is_add {
            let Some(nc) = dst_ee.cnt[slot].checked_add(src_ee.cnt[i]) else {
                return false;
            };
            dst_ee.cnt[slot] = nc;
            dst_ee.hash[slot] = src_ee.hash[i];
            if let Some(nn_arr) = dst_nn_local.as_mut() {
                let Some(new_nn) = nn_arr[slot].checked_add(src_nn_val) else {
                    return false;
                };
                nn_arr[slot] = new_nn;
            }
        } else {
            let Some(nc) = dst_ee.cnt[slot].checked_sub(src_ee.cnt[i]) else {
                return false;
            };
            dst_ee.cnt[slot] = nc;
            if let Some(nn_arr) = dst_nn_local.as_mut() {
                let Some(new_nn) = nn_arr[slot].checked_sub(src_nn_val) else {
                    return false;
                };
                nn_arr[slot] = new_nn;
            }
            if dst_ee.cnt[slot] == 0 {
                dst_ee.hash[slot] = 0;
            }
        }
    }
    if let (Some(slot), Some(val)) = (dst_nn, dst_nn_local) {
        *slot = val;
    }
    true
}

struct CombineLaneArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    cd: &'a0 PreaggCubeDesc,
    dst_cnt: &'a1 mut u64,
    src_cnt: u64,
    dst_meas: &'a2 mut [PreaggMeasure],
    src_meas: &'a3 [PreaggMeasure],
    dst_bins: &'a4 mut Option<PreaggBins>,
    src_bins: Option<PreaggBins>,
    op_cnt: fn(&mut u64, u64) -> bool,
    op_meas: fn(&mut PreaggMeasure, &PreaggMeasure) -> bool,
    op_bins: fn(&mut PreaggBins, &PreaggBins) -> bool,
}
fn combine_lane(
    CombineLaneArgs {
        cd,
        dst_cnt,
        src_cnt,
        dst_meas,
        src_meas,
        dst_bins,
        src_bins,
        op_cnt,
        op_meas,
        op_bins,
    }: CombineLaneArgs<'_, '_, '_, '_, '_>,
) -> bool {
    if !op_cnt(dst_cnt, src_cnt) {
        return false;
    }
    for m in 0..usize::from(cd.nmeasures) {
        if !op_meas(&mut dst_meas[m], &src_meas[m]) {
            return false;
        }
    }
    if cd.bin_meas != 0 {
        let db = dst_bins.get_or_insert_with(PreaggBins::default);
        let sb = src_bins.unwrap_or_default();
        if !op_bins(db, &sb) {
            return false;
        }
    }
    true
}

pub(crate) fn combine_cell_parts(
    cd: &PreaggCubeDesc,
    dst: &mut PreaggCell,
    src: &PreaggCell,
    op_cnt: fn(&mut u64, u64) -> bool,
    op_meas: fn(&mut PreaggMeasure, &PreaggMeasure) -> bool,
    op_bins: fn(&mut PreaggBins, &PreaggBins) -> bool,
    op_enum: fn(&PreaggCubeDesc, &mut PreaggCell, &PreaggCell) -> bool,
) -> bool {
    if !combine_lane(CombineLaneArgs {
        cd,
        dst_cnt: &mut dst.hdr.row_count,
        src_cnt: src.hdr.row_count,
        dst_meas: &mut dst.measures,
        src_meas: &src.measures,
        dst_bins: &mut dst.bins,
        src_bins: src.bins,
        op_cnt,
        op_meas,
        op_bins,
    }) {
        return false;
    }
    if (cd.flags & SIFT_PCUBE_PER_FACT) != 0 {
        if !combine_lane(CombineLaneArgs {
            cd,
            dst_cnt: &mut dst.fact_count,
            src_cnt: src.fact_count,
            dst_meas: &mut dst.fact_measures,
            src_meas: &src.fact_measures,
            dst_bins: &mut dst.fact_bins,
            src_bins: src.fact_bins,
            op_cnt,
            op_meas,
            op_bins,
        }) {
            return false;
        }
        if (cd.flags & SIFT_PCUBE_ELEM_ENUM) != 0 && !op_enum(cd, dst, src) {
            return false;
        }
    }
    true
}

fn combine_enum_merge(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    combine_enum_slots(cd, dst, src, true)
}

/// Folds `src` cell accumulators into `dst` (`sift_preagg_cell_merge`).
pub fn merge_cell(cd: &PreaggCubeDesc, dst: &mut PreaggCell, src: &PreaggCell) -> bool {
    let add_u64 = |a: &mut u64, b: u64| {
        let Some(v) = a.checked_add(b) else {
            return false;
        };
        *a = v;
        true
    };
    combine_cell_parts(
        cd,
        dst,
        src,
        add_u64,
        PreaggMeasure::merge,
        combine_bins,
        combine_enum_merge,
    )
}
