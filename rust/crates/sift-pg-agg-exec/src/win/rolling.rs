//! O(1) amortized sliding-window evaluator for bounded/custom `ROWS BETWEEN` frames
//! (`src/agg/win/rolling.h`).

use core::slice;
use sift_abi::float::f8_cmp;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::win::frame_math::{rolling_ring_bytes, rolling_ring_cap};

use crate::abi::vec::SVEC_F64;

use crate::win::stream_abi::{
    CSiftWinFuncSpec, CSiftWinVal, RollingState, SIFT_WIN_FRAME_UNBOUNDED, SWIN_AVG, SWIN_COUNT,
    SWIN_COUNT_STAR, SWIN_FIRST_VALUE, SWIN_MAX, SWIN_MIN, SWIN_SUM, win_f8_add,
};

#[inline]
pub const fn rolling_needed_cap(fn_spec: &CSiftWinFuncSpec) -> u32 {
    rolling_ring_cap(
        fn_spec.frame_start,
        fn_spec.frame_end,
        SIFT_WIN_FRAME_UNBOUNDED,
    )
}

#[inline]
pub const fn rolling_bytes(fn_spec: &CSiftWinFuncSpec) -> u64 {
    rolling_ring_bytes(
        fn_spec.kind,
        fn_spec.frame_start,
        fn_spec.frame_end,
        SIFT_WIN_FRAME_UNBOUNDED,
        size_of::<CSiftWinVal>() as u64,
    )
}

#[inline]
pub fn rolling_reset(rs: &mut RollingState) {
    rs.dq_head = 0;
    rs.dq_tail = 0;
    rs.win_lo = 0;
    rs.win_hi = 0;
    rs.count = 0;
    rs.sum_i = 0;
    rs.sum_f = 0.0;
}

#[inline]
pub unsafe fn rolling_push_input(rs: &mut RollingState, idx: u64, arg: CSiftWinVal, is_null: bool) {
    let sl = (idx & u64::from(rs.rb_cap - 1)) as usize;
    // SAFETY: `sl < rs.rb_cap`.
    unsafe {
        *rs.rb_val.add(sl) = arg;
        *rs.rb_null.add(sl) = u8::from(is_null);
    }
}

#[inline]
fn rolling_beats(fn_spec: &CSiftWinFuncSpec, prev: CSiftWinVal, cur: CSiftWinVal) -> bool {
    let mn = fn_spec.kind == SWIN_MIN;
    if fn_spec.arg_type == SVEC_F64 {
        let c = f8_cmp(prev.as_f64(), cur.as_f64());
        if mn { c >= 0 } else { c <= 0 }
    } else if mn {
        cur.as_i64() <= prev.as_i64()
    } else {
        cur.as_i64() >= prev.as_i64()
    }
}

pub unsafe fn rolling_eval(
    fn_spec: &CSiftWinFuncSpec,
    rs: &mut RollingState,
    target: u64,
    n_recv: u64,
    out: &mut CSiftWinVal,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let flt = fn_spec.arg_type == SVEC_F64;
        let mask = u64::from(rs.rb_cap - 1);
        let mut s_lo = if fn_spec.frame_start == SIFT_WIN_FRAME_UNBOUNDED {
            0i64
        } else {
            (target as i64) + i64::from(fn_spec.frame_start)
        };
        let mut s_hi = (target as i64) + i64::from(fn_spec.frame_end);
        *out = CSiftWinVal::default();
        if s_lo < 0 {
            s_lo = 0;
        }
        if s_hi >= n_recv as i64 {
            s_hi = (n_recv as i64) - 1;
        }
        if s_lo > s_hi {
            if fn_spec.kind == SWIN_COUNT_STAR || fn_spec.kind == SWIN_COUNT {
                *out = CSiftWinVal::from_i64(0);
                return Ok(true);
            }
            return Ok(false);
        }
        let lo = s_lo as u64;
        let hi = s_hi as u64;
        if fn_spec.kind == SWIN_COUNT_STAR {
            *out = CSiftWinVal::from_i64((hi - lo + 1) as i64);
            return Ok(true);
        }
        let cap = rs.rb_cap as usize;
        let (rb_val, rb_null, dq_idx) = (
            slice::from_raw_parts(rs.rb_val, cap),
            slice::from_raw_parts(rs.rb_null, cap),
            (!rs.dq_idx.is_null()).then(|| slice::from_raw_parts_mut(rs.dq_idx, cap)),
        );
        if fn_spec.kind == SWIN_FIRST_VALUE {
            let sl = (lo & mask) as usize;
            if rb_null[sl] != 0 {
                return Ok(false);
            }
            *out = rb_val[sl];
            return Ok(true);
        }
        if flt
            && (fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG)
            && fn_spec.frame_start != SIFT_WIN_FRAME_UNBOUNDED
        {
            let mut sum = 0.0f64;
            let mut cnt = 0u64;
            let span = hi - lo + 1;
            for step in 0..span {
                let sl = ((lo + step) & mask) as usize;
                if rb_null[sl] == 0 {
                    let val = rb_val[sl];
                    sum = if cnt > 0 {
                        win_f8_add(fn_spec, sum, val.as_f64(), err)?
                    } else {
                        val.as_f64()
                    };
                    cnt += 1;
                }
            }
            if cnt == 0 {
                return Ok(false);
            }
            *out = CSiftWinVal::from_f64(if fn_spec.kind == SWIN_AVG {
                sum / (cnt as f64)
            } else {
                sum
            });
            return Ok(true);
        }
        if rs.win_hi < lo {
            rolling_reset(rs);
            rs.win_lo = lo;
            rs.win_hi = lo;
        }
        let dq = dq_idx;
        let mut dq_slice = dq;
        while rs.win_hi <= hi {
            let k = rs.win_hi;
            rs.win_hi += 1;
            let sl = (k & mask) as usize;
            if rb_null[sl] != 0 {
                continue;
            }
            let cur = rb_val[sl];
            if fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG {
                if flt {
                    rs.sum_f = if rs.count > 0 {
                        win_f8_add(fn_spec, rs.sum_f, cur.as_f64(), err)?
                    } else {
                        cur.as_f64()
                    };
                } else {
                    rs.sum_i = rs.sum_i.wrapping_add(i128::from(cur.as_i64()));
                }
            } else if (fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX)
                && let Some(ref mut dq_arr) = dq_slice
            {
                while rs.dq_tail > rs.dq_head {
                    let bpos = ((rs.dq_tail - 1) as u64 & mask) as usize;
                    let prev = rb_val[(dq_arr[bpos] & mask) as usize];
                    if rolling_beats(fn_spec, prev, cur) {
                        rs.dq_tail -= 1;
                    } else {
                        break;
                    }
                }
                let tpos = (rs.dq_tail as u64 & mask) as usize;
                dq_arr[tpos] = k;
                rs.dq_tail += 1;
            }
            rs.count += 1;
        }
        while rs.win_lo < lo {
            let k = rs.win_lo;
            rs.win_lo += 1;
            let sl = (k & mask) as usize;
            if rb_null[sl] != 0 {
                continue;
            }
            let cur = rb_val[sl];
            if fn_spec.kind == SWIN_SUM || fn_spec.kind == SWIN_AVG {
                rs.sum_i = rs.sum_i.wrapping_sub(i128::from(cur.as_i64()));
            } else if (fn_spec.kind == SWIN_MIN || fn_spec.kind == SWIN_MAX)
                && rs.dq_head < rs.dq_tail
                && let Some(ref dq_arr) = dq_slice
            {
                let hpos = (rs.dq_head as u64 & mask) as usize;
                if dq_arr[hpos] == k {
                    rs.dq_head += 1;
                }
            }
            rs.count -= 1;
        }
        if fn_spec.kind == SWIN_COUNT {
            *out = CSiftWinVal::from_i64(rs.count as i64);
            return Ok(true);
        }
        if rs.count == 0 {
            return Ok(false);
        }
        if fn_spec.kind == SWIN_SUM {
            *out = if flt {
                CSiftWinVal::from_f64(rs.sum_f)
            } else {
                CSiftWinVal::from_i128(rs.sum_i)
            };
            return Ok(true);
        }
        if fn_spec.kind == SWIN_AVG {
            return crate::win::stream::win_avg_snapshot(
                flt, rs.sum_f, rs.sum_i, rs.count, out, err,
            );
        }
        if let Some(ref dq_arr) = dq_slice {
            let hpos = (rs.dq_head as u64 & mask) as usize;
            *out = rb_val[(dq_arr[hpos] & mask) as usize];
        }
        Ok(true)
    }
}
