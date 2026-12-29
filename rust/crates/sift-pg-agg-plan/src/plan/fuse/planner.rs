use core::slice;
use sift_plan_ir::TimeWindow;
use sift_planner::{FuseArm, KeySpan, SIFT_FUSE_MAX_TIME_GAP_FRAC, arms_may_fuse, union_key_spans};
#[repr(C)]
#[derive(Copy, Clone, Default, Debug)]
pub struct SiftRsFuseArmDesc {
    pub arm_id: u32,
    pub index_oid: u32,
    pub is_table: bool,
    pub parallel: bool,
    pub ordered: bool,
    pub unnest: bool,
    pub param_exec: bool,
    pub cube_served: bool,
    pub dependency: bool,
    pub session_dep: bool,
    pub nparts: u32,
    pub parts_sig: u64,
    pub snap_id: u64,
    pub raise_mask: u64,
    pub route_sig: u64,
    pub jsonqual_sig: u64,
}
impl From<&SiftRsFuseArmDesc> for FuseArm {
    fn from(d: &SiftRsFuseArmDesc) -> Self {
        Self {
            arm_id: d.arm_id,
            index_oid: d.index_oid,
            is_table: d.is_table,
            nparts: d.nparts,
            parts_sig: d.parts_sig,
            snap_id: d.snap_id,
            parallel: d.parallel,
            ordered: d.ordered,
            unnest: d.unnest,
            param_exec: d.param_exec,
            cube_served: d.cube_served,
            dependency: d.dependency,
            session_dep: d.session_dep,
            raise_mask: d.raise_mask,
            route_sig: d.route_sig,
            jsonqual_sig: d.jsonqual_sig,
            key_spans: Vec::new(),
            time_windows: Vec::new(),
        }
    }
}
#[derive(Debug)]
pub struct SiftRsFuseUnionKeysArgs {
    pub a_lo: *const i64,
    pub a_hi: *const i64,
    pub na: u32,
    pub b_lo: *const i64,
    pub b_hi: *const i64,
    pub nb: u32,
    pub max_spans: u32,
    pub out_lo: *mut i64,
    pub out_hi: *mut i64,
    pub out_n: *mut u32,
}
pub unsafe fn sift_rs_fuse_union_keys(
    SiftRsFuseUnionKeysArgs {
        a_lo,
        a_hi,
        na,
        b_lo,
        b_hi,
        nb,
        max_spans,
        out_lo,
        out_hi,
        out_n,
    }: SiftRsFuseUnionKeysArgs,
) -> bool {
    unsafe {
        let Some(out_n_ref) = out_n.as_mut() else {
            return false;
        };
        *out_n_ref = 0;
        if na == 0 || nb == 0 {
            return true;
        }
        if a_lo.is_null() || a_hi.is_null() || b_lo.is_null() || b_hi.is_null() {
            return false;
        }
        let (alo, ahi, blo, bhi) = (
            slice::from_raw_parts(a_lo, na as usize),
            slice::from_raw_parts(a_hi, na as usize),
            slice::from_raw_parts(b_lo, nb as usize),
            slice::from_raw_parts(b_hi, nb as usize),
        );
        let a_spans: Vec<KeySpan> = alo
            .iter()
            .zip(ahi.iter())
            .map(|(&lo, &hi)| KeySpan { lo, hi })
            .collect();
        let b_spans: Vec<KeySpan> = blo
            .iter()
            .zip(bhi.iter())
            .map(|(&lo, &hi)| KeySpan { lo, hi })
            .collect();
        let Some(merged) = union_key_spans(&a_spans, &b_spans) else {
            return false;
        };
        if merged.len() > max_spans as usize {
            return false;
        }
        if !merged.is_empty() {
            if out_lo.is_null() || out_hi.is_null() {
                return false;
            }
            let (olo, ohi) = (
                slice::from_raw_parts_mut(out_lo, max_spans as usize),
                slice::from_raw_parts_mut(out_hi, max_spans as usize),
            );
            for (i, s) in merged.iter().enumerate() {
                olo[i] = s.lo;
                ohi[i] = s.hi;
            }
        }
        *out_n_ref = merged.len() as u32;
        true
    }
}
#[derive(Debug)]
pub struct SiftRsFuseUnionTimeArgs {
    pub a_use: *const bool,
    pub a_lo: *const i64,
    pub a_hi: *const i64,
    pub b_use: *const bool,
    pub b_lo: *const i64,
    pub b_hi: *const i64,
    pub ncols: u32,
    pub out_use: *mut bool,
    pub out_lo: *mut i64,
    pub out_hi: *mut i64,
}
pub unsafe fn sift_rs_fuse_union_time(
    SiftRsFuseUnionTimeArgs {
        a_use,
        a_lo,
        a_hi,
        b_use,
        b_lo,
        b_hi,
        ncols,
        out_use,
        out_lo,
        out_hi,
    }: SiftRsFuseUnionTimeArgs,
) -> bool {
    unsafe {
        if ncols == 0 {
            return true;
        }
        if a_use.is_null()
            || a_lo.is_null()
            || a_hi.is_null()
            || b_use.is_null()
            || b_lo.is_null()
            || b_hi.is_null()
            || out_use.is_null()
            || out_lo.is_null()
            || out_hi.is_null()
        {
            return false;
        }
        let n = ncols as usize;
        let (au, alo, ahi, bu) = (
            sift_pg_base::guard::opt_slice(a_use, n),
            sift_pg_base::guard::opt_slice(a_lo, n),
            sift_pg_base::guard::opt_slice(a_hi, n),
            sift_pg_base::guard::opt_slice(b_use, n),
        );
        let (blo, bhi, ou, olo) = (
            sift_pg_base::guard::opt_slice(b_lo, n),
            sift_pg_base::guard::opt_slice(b_hi, n),
            sift_pg_base::guard::opt_slice_mut(out_use, n),
            sift_pg_base::guard::opt_slice_mut(out_lo, n),
        );
        let ohi = sift_pg_base::guard::opt_slice_mut(out_hi, n);
        for s in 0..n {
            ou[s] = false;
            olo[s] = 0;
            ohi[s] = 0;
            if !au[s] || !bu[s] {
                continue;
            }
            let wa = TimeWindow::closed(1, (s + 1) as i16, alo[s], ahi[s]);
            let wb = TimeWindow::closed(1, (s + 1) as i16, blo[s], bhi[s]);
            let Some(merged) = wa.union_within_gap(&wb, SIFT_FUSE_MAX_TIME_GAP_FRAC) else {
                return false;
            };
            ou[s] = true;
            olo[s] = merged.lo;
            ohi[s] = merged.hi;
        }
        true
    }
}
pub fn sift_rs_fuse_arm_excluded(
    param_exec: bool,
    cube_served: bool,
    dependency: bool,
    session_dep: bool,
    cursor_exec: bool,
    raise_mask: u64,
) -> bool {
    let arm = FuseArm {
        arm_id: 0,
        index_oid: 0,
        is_table: false,
        nparts: 0,
        parts_sig: 0,
        snap_id: 0,
        parallel: false,
        ordered: false,
        unnest: false,
        param_exec,
        cube_served,
        dependency,
        session_dep,
        raise_mask,
        route_sig: 0,
        jsonqual_sig: 0,
        key_spans: Vec::new(),
        time_windows: Vec::new(),
    };
    arm.is_excluded(cursor_exec)
}
pub unsafe fn sift_rs_fuse_arms_may_fuse(
    lead: *const SiftRsFuseArmDesc,
    cand: *const SiftRsFuseArmDesc,
    cursor_exec: bool,
) -> bool {
    unsafe {
        let (Some(l), Some(c)) = (lead.as_ref(), cand.as_ref()) else {
            return false;
        };
        let lead_arm = FuseArm::from(l);
        let cand_arm = FuseArm::from(c);
        arms_may_fuse(&lead_arm, &cand_arm, cursor_exec)
    }
}
