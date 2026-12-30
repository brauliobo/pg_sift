use crate::abi::vec::{CSiftBatchSel, CSiftI128, CSiftInterval16, SVEC_I32};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::sweep::state::SDB_OK;
use crate::win::tseries::{CSiftDateBin, sift_datebin_batch_run, sift_datebin_row};
use core::ffi::{c_char, c_int};
use sift_agg_exec::numavg_exact_pg;
use sift_agg_exec::win_datebin_calc::{
    SDB_INTERVAL_RANGE, SDB_ORIGIN_RANGE, SDB_STRIDE_MONTHS, SDB_STRIDE_NOT_POSITIVE, SDB_TS_RANGE,
    calendar_date_timestamp, timestamp_to_calendar_date, ts_finite, validate_datebin_stride,
};
pub use sift_agg_exec::win_datebin_wire_types::{CSiftNumAvg, CSiftWinxStats, SWX_RANK, SWX_ROW_NUMBER};
pub use crate::consts::{
    SWX_AVG, SWX_COUNT, SWX_COUNT_STAR, SWX_FIRST_VALUE, SWX_LAG, SWX_LEAD, SWX_MIN, SWX_SUM,
    SWX_VAR_POP,
};
pub use crate::win::tseries::{CSiftWinVarExact, CSiftWinVarF64, CSiftWinVarInt};
/// C-ABI mirror of `SiftWinxVal` (`src/agg/engine.h`, size 144, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinxVal {
    pub null: bool,
    pub nan: bool,
    pub _pad0: [u8; 6],
    pub n: u64,
    pub i: i64,
    pub f: f64,
    pub w: CSiftI128,
    pub avg: CSiftNumAvg,
    pub var: CSiftWinVarExact,
}
/// C-ABI mirror of `SiftWinxFunc` (`src/agg/engine.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxFunc {
    pub kind: u32,
    pub arg_type: u32,
    pub scale: c_int,
    pub filter: c_int,
    pub offset: u32,
    pub has_default: bool,
    pub _pad: [u8; 3],
    pub def_i: i64,
    pub def_f: f64,
}
sift_pg_base::from_zeros!(CSiftWinxFunc);
/// C-ABI mirror of `SiftWinxSpec` (`src/agg/engine.h`, size 40).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxSpec {
    pub n_part: c_int,
    pub n_ord: c_int,
    pub nfuncs: c_int,
    pub nfilters: c_int,
    pub range_frame: bool,
    pub _pad: [u8; 7],
    pub func: *const CSiftWinxFunc,
    pub max_pending: u64,
}
/// C-ABI mirror of `SiftWinxBatch` (`src/agg/engine.h`, size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinxBatch {
    pub n: u32,
    pub part: *mut *const CSiftVec,
    pub ord: *mut *const CSiftVec,
    pub arg: *mut *const CSiftVec,
    pub filter: *mut *const u64,
    pub tag: *const u64,
    pub mask: *const u64,
}
pub fn sift_datebin_init(b: &mut CSiftDateBin, stride: &CSiftInterval16, origin: i64) {
    let (db, iv) = (&mut *b, stride);
    db.origin = origin;
    db.date_source = false;
    db.out_date = false;
    let (st, stride_us) = validate_datebin_stride(origin, iv.month, iv.day, iv.time);
    db.stride_status = st;
    db.stride_us = stride_us;
}
pub unsafe extern "C" fn sift_datebin_one(
    b: *const CSiftDateBin,
    mut ts: i64,
    out: *mut i64,
) -> u32 {
    unsafe {
        let db = &*b;
        if db.date_source {
            match calendar_date_timestamp(ts) {
                Some(t) => ts = t,
                None => return SDB_TS_RANGE,
            }
        }
        if !ts_finite(ts) {
            let res = if db.out_date {
                if ts > 0 {
                    i64::from(i32::MAX)
                } else {
                    i64::from(i32::MIN)
                }
            } else {
                ts
            };
            *out = res;
            return SDB_OK;
        }
        if db.stride_status != SDB_OK {
            return db.stride_status;
        }
        let mut res = 0i64;
        let st = sift_datebin_row(ts, db.origin, db.stride_us, &mut res);
        if st == SDB_OK && db.out_date {
            res = timestamp_to_calendar_date(res);
        }
        *out = res;
        st
    }
}
pub unsafe extern "C" fn sift_datebin_batch(
    b: *const CSiftDateBin,
    bs: *const CSiftBatchSel,
    in_v: *const CSiftVec,
    out: *mut i64,
    err_row: *mut u32,
) -> u32 {
    unsafe {
        let db = &*b;
        let (sel, v) = (&*bs, &*in_v);
        if db.stride_status == SDB_OK && !db.date_source && !db.out_date && v.r#type != SVEC_I32 {
            return sift_datebin_batch_run(b, bs, in_v, out, err_row);
        }
        let n_words = usize::from(sel.n_raw).div_ceil(64);
        for w in 0..n_words {
            let mut bits = sel.mask[w];
            if w + 1 == n_words && (sel.n_raw & 63) != 0 {
                bits &= (1u64 << (sel.n_raw & 63)) - 1;
            }
            while bits != 0 {
                let r = (w << 6) + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if crate::common::vec_is_valid(v, r) {
                    let st = sift_datebin_one(b, v.int_at(r), out.add(r));
                    if st != SDB_OK {
                        *err_row = r as u32;
                        return st;
                    }
                }
            }
        }
        SDB_OK
    }
}
pub extern "C" fn sift_datebin_message(s: u32) -> *const c_char {
    match s {
        SDB_ORIGIN_RANGE => c"origin out of range".as_ptr(),
        SDB_STRIDE_MONTHS => {
            c"timestamps cannot be binned into intervals containing months or years".as_ptr()
        }
        SDB_INTERVAL_RANGE => c"interval out of range".as_ptr(),
        SDB_STRIDE_NOT_POSITIVE => c"stride must be greater than zero".as_ptr(),
        SDB_TS_RANGE => c"timestamp out of range".as_ptr(),
        _ => c"".as_ptr(),
    }
}
pub fn sift_numavg_exact(
    sum: CSiftI128,
    count: u64,
    sum_scale: c_int,
    out: &mut CSiftNumAvg,
) -> bool {
    let s = (((sum.hi as u64 as u128) << 64) | u128::from(sum.lo)) as i128;
    let (rscale, res) = numavg_exact_pg(s, count, sum_scale);
    match res {
        Some(avg) => {
            *out = CSiftNumAvg {
                ok: true,
                neg: avg.neg,
                _pad0: [0; 6],
                mag: [avg.mag as u64, (avg.mag >> 64) as u64],
                scale: avg.scale,
                _pad1: 0,
            };
            true
        }
        None => {
            *out = CSiftNumAvg {
                ok: false,
                neg: false,
                _pad0: [0; 6],
                mag: [0, 0],
                scale: rscale,
                _pad1: 0,
            };
            false
        }
    }
}
