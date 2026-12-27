//! C-ABI bridge into `sift-agg-two` cohort partitioning & spine-uniqueness verification.

use core::ffi::c_int;
use core::slice;

use sift_agg_exec::ChildId;
use sift_agg_group::{AggCallSpec, GroupSpec};
use sift_agg_two::{ArmExecMode, CohortArmMeta, partition_cohorts};
use sift_vec::VecTag;

/// Compact C-ABI arm descriptor for cohort partitioning (`sift_rs_two_partition_cohorts`).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTwoArmMeta {
    pub arm_idx: u32,
    pub source_rel_id: u64,
    pub eligible_preagg: bool,
    pub stored_preagg: bool,
    pub disjoint: bool,
    pub has_id_col: bool,
    pub has_inner_distinct: bool,
    pub key_mask: u64,
}

/// Compact C-ABI cohort assignment emitted per arm.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CTwoCohortAssign {
    pub cohort_id: u32,
    pub mode: u8,
    pub paired_partner: i32,
}

fn mask_to_sig(mask: u64) -> Vec<usize> {
    let mut sig = Vec::new();
    let mut m = mask;
    while m != 0 {
        sig.push(m.trailing_zeros() as usize);
        m &= m - 1;
    }
    sig
}

/// Partitions `arms[0..narms]` into execution cohorts using `sift_agg_two::partition_cohorts`.
/// Writes one [`CTwoCohortAssign`] per arm into `out[0..narms]` and returns total cohorts.
///
/// # Safety
/// `arms` and `out` must be valid for `narms` entries when `narms > 0`.
pub unsafe extern "C" fn sift_rs_two_partition_cohorts(
    arms: *const CTwoArmMeta,
    narms: c_int,
    all_rollable: bool,
    enable_paired_rollup: bool,
    out: *mut CTwoCohortAssign,
) -> c_int {
    if narms <= 0 || arms.is_null() || out.is_null() {
        return 0;
    }
    let n = narms as usize;
    // SAFETY: caller guarantees `arms` holds `n` readable entries.
    // SAFETY: caller guarantees `out` holds `n` writable entries.
    let (src, dst) = unsafe {
        (
            slice::from_raw_parts(arms, n),
            slice::from_raw_parts_mut(out, n),
        )
    };

    let mut metas = Vec::with_capacity(n);
    for (idx, a) in src.iter().enumerate() {
        let mut meta = CohortArmMeta::new(idx, idx as ChildId, "");
        meta.source_rel_id = a.source_rel_id;
        meta.eligible_preagg = a.eligible_preagg;
        meta.stored_preagg = a.stored_preagg;
        meta.disjoint = a.disjoint;
        meta.id_col = a.has_id_col.then_some(0);
        meta.has_inner_distinct = a.has_inner_distinct;
        meta.key_signature = mask_to_sig(a.key_mask);
        metas.push(meta);
    }

    let mut spec = GroupSpec::new(Vec::new(), Vec::new());
    spec.aggs.push(if all_rollable {
        AggCallSpec::count_star()
    } else {
        AggCallSpec::count_distinct(0, VecTag::I64)
    });

    let cohorts = partition_cohorts(&metas, &spec, enable_paired_rollup);
    for slot in dst.iter_mut() {
        *slot = CTwoCohortAssign {
            cohort_id: 0,
            mode: ArmExecMode::Raw as u8,
            paired_partner: -1,
        };
    }
    for c in &cohorts {
        for &arm_idx in &c.arm_indices {
            if arm_idx < n {
                let partner = match c.paired_rollup {
                    Some((p, ch)) if arm_idx == p => ch as i32,
                    Some((p, ch)) if arm_idx == ch => p as i32,
                    _ => -1,
                };
                dst[arm_idx] = CTwoCohortAssign {
                    cohort_id: c.cohort_id as u32,
                    mode: c.mode as u8,
                    paired_partner: partner,
                };
            }
        }
    }
    cohorts.len() as c_int
}
