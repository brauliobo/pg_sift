//! Pure Format 1 super-leaf pre-aggregation rollup math (`#![forbid(unsafe_code)]`).

pub const SUPER_LEAF_COLZ_CONST: u32 = 0x04;
pub const SUPER_LEAF_COLZ_OVERFLOW: u32 = 0x08;
pub const SUPER_LEAF_COLZ_INLINE: u32 = 0x10;
pub const SUPER_LEAF_SUMSQ_OVF: u32 = 1;
pub const SUPER_LEAF_OK: u32 = 0x02;

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct UnitAggSample {
    pub min: i64,
    pub max: i64,
    pub nvals: u32,
    pub nnull: u32,
    pub sum: i128,
    pub sumsq: i128,
    pub flags: u32,
    pub zflags: u32,
    pub has_sums: bool,
}

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SuperLeafSummary {
    pub min: i64,
    pub max: i64,
    pub nvals: u32,
    pub nnull: u32,
    pub sum_lo: u64,
    pub sum_hi: u64,
    pub sumsq_lo: u64,
    pub sumsq_hi: u64,
    pub flags: u32,
    pub zflags: u32,
}

/// Rolls up per-unit aggregate samples into a single super-leaf summary.
/// Returns `None` if any unit is ineligible (missing sums, overflow/inline, or row count overflow).
pub fn rollup_super_leaf(units: &[UnitAggSample], sums: bool) -> Option<SuperLeafSummary> {
    let (mut sum, mut sumsq, mut nvals, mut nnull) = (0i128, 0i128, 0u64, 0u64);
    let (mut mn, mut mx, mut any, mut cst) = (0i64, 0i64, false, true);
    let mut sq_ovf = false;
    for a in units {
        if (sums && !a.has_sums)
            || (a.zflags & (SUPER_LEAF_COLZ_OVERFLOW | SUPER_LEAF_COLZ_INLINE)) != 0
        {
            return None;
        }
        nvals += u64::from(a.nvals);
        nnull += u64::from(a.nnull);
        if sums {
            sum = sum.wrapping_add(a.sum);
            if (a.flags & SUPER_LEAF_SUMSQ_OVF) != 0 {
                sq_ovf = true;
            } else {
                match sumsq.checked_add(a.sumsq) {
                    Some(v) => sumsq = v,
                    None => sq_ovf = true,
                }
            }
        }
        if a.nnull == a.nvals {
            continue;
        }
        if !any {
            mn = a.min;
            mx = a.max;
            cst = (a.zflags & SUPER_LEAF_COLZ_CONST) != 0;
            any = true;
        } else {
            cst = cst && (a.zflags & SUPER_LEAF_COLZ_CONST) != 0 && a.min == mn && a.max == mx;
            mn = mn.min(a.min);
            mx = mx.max(a.max);
        }
    }
    if nvals > u64::from(u32::MAX) {
        return None;
    }
    let (sumsq_lo, sumsq_hi) = if sq_ovf {
        (0, 0)
    } else {
        (sumsq as u64, (sumsq >> 64) as u64)
    };
    Some(SuperLeafSummary {
        min: mn,
        max: mx,
        nvals: nvals as u32,
        nnull: nnull as u32,
        sum_lo: sum as u64,
        sum_hi: (sum >> 64) as u64,
        sumsq_lo,
        sumsq_hi,
        flags: SUPER_LEAF_OK | if sq_ovf { SUPER_LEAF_SUMSQ_OVF } else { 0 },
        zflags: if any && cst { SUPER_LEAF_COLZ_CONST } else { 0 },
    })
}
