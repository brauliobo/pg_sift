//! Operations on one cell of a wide or float accumulator (ported from `postgres/plan/join/semi.c`).
use sift_abi::acc::Acc;
use sift_abi::agg::{
    SAGG_AVG, SAGG_COUNT, SAGG_COUNT_DISTINCT, SAGG_MAX, SAGG_MIN, SAGG_SUM, SVEC_NUM128, SVEC_NUM256,
};
use sift_abi::float::NanRule;
use sift_abi::pg::NUMERICOID;
use sift_host::SiftError;
use sift_pg_agg_abi::acc::CSiftAggCall;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_pg_agg_exec::abi::inline::{fold_error, sift_agg_nan_op};
use sift_pg_agg_exec::views::VecView;

const WIDE_NAN: i64 = i64::MIN;

#[inline]
const fn agg_takes_nan(call: &CSiftAggCall) -> bool {
    matches!(call.kind, SAGG_COUNT | SAGG_SUM | SAGG_AVG | SAGG_MIN | SAGG_MAX)
        || (call.kind >= 6 && call.kind <= 12)
        || (call.kind == SAGG_COUNT_DISTINCT && call.nxcols == 0)
}

#[inline]
const fn sum_wide(call: &CSiftAggCall) -> bool {
    (call.kind == SAGG_SUM || call.kind == SAGG_AVG) && call.arg.derive > 0 && call.arg.typid == NUMERICOID
}

/// Whether the aggregate takes NaN (1), sums wide (2), and whether the row is NaN (4) and valid (8).
pub(super) fn flags(call: &CSiftAggCall, vec: Option<&CSiftVec>, row: u16) -> Result<u64, SiftError> {
    let idx = usize::from(row);
    let (is_nan, is_val) = match vec {
        Some(v) => {
            let view = VecView::new(v);
            (view.is_nan(idx), view.is_valid(idx))
        }
        None => (false, false),
    };
    Ok(u64::from(agg_takes_nan(call))
        | (u64::from(sum_wide(call)) << 1)
        | (u64::from(is_nan) << 2)
        | (u64::from(is_val) << 3))
}

pub(super) fn set_nan(acc: &mut Acc) -> Result<(), SiftError> {
    acc.aux = WIDE_NAN;
    Ok(())
}

/// Adds the float of `row`, and gives the top column that it wrote to `cols`, or a negative number.
pub(super) fn fsum_add(
    call: &CSiftAggCall,
    acc: &mut Acc,
    vec: &CSiftVec,
    row: u16,
    cols: &mut [i64; 3],
) -> Result<i64, SiftError> {
    let x = VecView::new(vec).f64s()[usize::from(row)];
    acc.add_f64(x, NanRule(sift_agg_nan_op(call) as u8));
    let top = i64::from(acc.fsum_top());
    if top >= 0 {
        *cols = [acc.v0 as i64, acc.v1, acc.aux];
    }
    Ok(top)
}

pub(super) fn fsum_set(acc: &mut Acc, cols: &[i64; 3]) -> Result<(), SiftError> {
    acc.v0 = cols[0] as u64;
    acc.v1 = cols[1];
    acc.aux = cols[2];
    Ok(())
}

pub(super) fn add_row(acc: &mut Acc, vec: &CSiftVec, row: u16) -> Result<(), SiftError> {
    let idx = usize::from(row);
    let view = VecView::new(vec);
    let res = match vec.ty() {
        SVEC_NUM256 => {
            let limbs = view.slice::<[u64; 4]>()[idx];
            acc.add_wide([limbs[0], limbs[1], limbs[2]])
        }
        SVEC_NUM128 => acc.add_wide_int(view.i128s()[idx]),
        _ => acc.add_wide_int(i128::from(view.int_at(idx))),
    };
    res.map_err(fold_error)
}

pub(super) fn combine(acc: &mut Acc, from: &Acc) -> Result<(), SiftError> {
    if from.aux == WIDE_NAN {
        acc.aux = WIDE_NAN;
        return Ok(());
    }
    acc.add_wide([from.v0, from.v1 as u64, from.aux as u64]).map_err(fold_error)
}

pub(super) fn set_i128(acc: &mut Acc, lo: u64, hi: i64) -> Result<(), SiftError> {
    acc.v0 = lo;
    acc.v1 = hi;
    Ok(())
}

pub(super) fn narrow_int(vec: &CSiftVec, row: u16) -> Result<i64, SiftError> {
    if matches!(vec.ty(), SVEC_NUM128 | SVEC_NUM256) {
        return Err(SiftError::invariant("a numeric of 128 bits summed in 128 bits"));
    }
    Ok(VecView::new(vec).int_at(usize::from(row)))
}
