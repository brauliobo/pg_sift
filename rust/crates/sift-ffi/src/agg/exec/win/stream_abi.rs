//! Live C-ABI replacement for `src/agg/window.c` (981 LOC) + `src/agg/win/rolling.h`.
//!
//! Streaming partition-frontier window executor (`SiftWindowExec`, opaque in `agg/window.h`).
//! Handles `ROW_NUMBER`, `RANK`, `DENSE_RANK`, `LAG`, `LEAD`, `FIRST_VALUE`, `COUNT(*)`,
//! `COUNT`, `SUM`, `AVG`, `MIN`, `MAX`, bounded/custom `ROWS BETWEEN` sliding windows,
//! `RANGE` peer groups with `BufFile` spill, partition Top-K skip, `DISTINCT ON` first/last,
//! and delegates general/whole-partition frames to `SiftWinFrameBuf`.

pub(crate) use crate::agg::exec::win::frame::{
    sift_win_frame_dict_stats, sift_win_frame_draining, sift_win_frame_free, sift_win_frame_reset,
    sift_win_needs_frame_buf,
};
use core::ffi::c_void;
use core::mem::size_of;

use sift_abi::{HostBufFile, HostMemCtx, SiftErrBuf, SiftStatus};
use sift_agg_exec::numavg_exact_pg;
use sift_vec::VEC_WORDS;

use crate::agg::exec::abi::vec::CSiftVec;
use crate::agg::exec::consts::FLOAT4OID;

pub(crate) const SIFT_WIN_MAX_OFFSET: i64 = 4096;
pub(crate) use crate::agg::exec::consts::SIFT_WIN_NO_LIMIT;
pub(crate) const SIFT_WIN_FRAME_UNBOUNDED: i32 = i32::MIN;

pub(crate) use crate::agg::exec::consts::SWIN_DENSE_RANK;
pub(crate) use crate::agg::exec::consts::SWIN_FIRST_VALUE;
pub(crate) use crate::agg::exec::consts::SWIN_LAG;
pub(crate) use crate::agg::exec::consts::SWIN_LEAD;
pub(crate) use crate::agg::exec::consts::SWIN_RANK;
pub(crate) use crate::agg::exec::consts::SWIN_ROW_NUMBER;
pub(crate) const SWIN_LAST_VALUE: u32 = 6;
pub(crate) const SWIN_NTH_VALUE: u32 = 7;
pub(crate) const SWIN_NTILE: u32 = 8;
pub(crate) const SWIN_PERCENT_RANK: u32 = 9;
pub(crate) const SWIN_CUME_DIST: u32 = 10;
pub(crate) use crate::agg::exec::consts::SWIN_AVG;
pub(crate) use crate::agg::exec::consts::SWIN_COUNT;
pub(crate) use crate::agg::exec::consts::SWIN_COUNT_STAR;
pub(crate) use crate::agg::exec::consts::SWIN_MAX;
pub(crate) use crate::agg::exec::consts::SWIN_MIN;
pub(crate) use crate::agg::exec::consts::SWIN_SUM;

pub(crate) const SWIN_MODE_WINDOW: u32 = 0;
pub(crate) const SWIN_MODE_DISTINCT_FIRST: u32 = 1;
pub(crate) const SWIN_MODE_DISTINCT_LAST: u32 = 2;

pub use sift_abi::ffi::CSiftI128 as CWinI128;

/// C-ABI mirror of `SiftWinNum` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinNum {
    pub coef_lo: u64,
    pub coef_hi: i32,
    pub scale: i32,
}

/// C-ABI mirror of `SiftWinVal` union (size 16, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVal {
    pub raw: [u64; 2],
}

impl CSiftWinVal {
    #[inline]
    pub(crate) fn from_i64(x: i64) -> Self {
        Self { raw: [x as u64, 0] }
    }
    #[inline]
    pub(crate) fn as_i64(self) -> i64 {
        self.raw[0] as i64
    }
    #[inline]
    pub(crate) fn from_f64(x: f64) -> Self {
        Self {
            raw: [x.to_bits(), 0],
        }
    }
    #[inline]
    pub(crate) fn as_f64(self) -> f64 {
        f64::from_bits(self.raw[0])
    }
    #[inline]
    pub(crate) fn from_i128(x: i128) -> Self {
        Self {
            raw: [x as u64, (x >> 64) as u64],
        }
    }
    #[inline]
    pub(crate) fn from_num(n: CSiftWinNum) -> Self {
        let hi_word = ((n.scale as u32 as u64) << 32) | (n.coef_hi as u32 as u64);
        Self {
            raw: [n.coef_lo, hi_word],
        }
    }
}

/// C-ABI mirror of `SiftWinFuncSpec` (size 80, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinFuncSpec {
    pub kind: u32,
    pub arg_type: u32,
    pub range_frame: bool,
    pub rows_frame: bool,
    pub _pad0: [u8; 2],
    pub frame_start: i32,
    pub frame_end: i32,
    pub offset: u32,
    pub has_default: bool,
    pub _pad1: [u8; 7],
    pub default_val: CSiftWinVal,
    pub nth_const: bool,
    pub nth_null: bool,
    pub _pad2: [u8; 6],
    pub nth_val: i64,
    pub arg_typid: u32,
    pub arg_scale: i16,
    pub _pad3: [u8; 10],
}

/// C-ABI mirror of `SiftWinTopK` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinTopK {
    pub active: bool,
    pub _pad: [u8; 3],
    pub func: i32,
    pub k: i64,
}

/// C-ABI mirror of `SiftWinFrame` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinFrame {
    pub mode: u32,
    pub start_kind: u32,
    pub end_kind: u32,
    pub exclude: u32,
    pub start_off: i64,
    pub end_off: i64,
}

/// C-ABI mirror of `SiftWindowSpec` (size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWindowSpec {
    pub mode: u32,
    pub n_part: i32,
    pub n_ord: i32,
    pub n_funcs: i32,
    pub funcs: *mut CSiftWinFuncSpec,
    pub topk: CSiftWinTopK,
    pub has_frame: bool,
    pub _pad: [u8; 7],
    pub frame: CSiftWinFrame,
    pub offset: u64,
    pub limit: u64,
}

/// C-ABI mirror of `SiftWinBatch` (size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftWinBatch {
    pub n: u16,
    pub part: *mut *const CSiftVec,
    pub ord: *mut *const CSiftVec,
    pub arg: *mut *const CSiftVec,
    pub arg2: *mut *const CSiftVec,
    pub tag: *const u64,
    pub mask: *const u64,
}

/// C-ABI mirror of `SiftWinStats` (size 56).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinStats {
    pub rows_in: u64,
    pub rows_looked: u64,
    pub rows_out: u64,
    pub skips: u64,
    pub max_pending: u64,
    pub dict_hits: u64,
    pub dict_entries: u64,
}

pub(crate) type WinNextFn = unsafe extern "C" fn(*mut c_void, *mut CSiftWinBatch) -> bool;
pub(crate) type WinSkipFn = unsafe extern "C" fn(*mut c_void, *const i64, *const bool);
pub(crate) type WinEmitFn = unsafe extern "C" fn(*mut c_void, *const u8);

#[repr(C)]
pub(crate) struct RollingState {
    pub(crate) rb_val: *mut CSiftWinVal,
    pub(crate) rb_null: *mut u8,
    pub(crate) dq_idx: *mut u64,
    pub(crate) rb_cap: u32,
    pub(crate) dq_head: u32,
    pub(crate) dq_tail: u32,
    pub(crate) win_lo: u64,
    pub(crate) win_hi: u64,
    pub(crate) count: u64,
    pub(crate) sum_i: i128,
    pub(crate) sum_f: f64,
}

#[repr(C)]
pub(crate) struct FuncState {
    pub(crate) count: u64,
    pub(crate) sum_i: i128,
    pub(crate) sum_f: f64,
    pub(crate) mm: CSiftWinVal,
    pub(crate) has_first: bool,
    pub(crate) first_null: bool,
    pub(crate) first: CSiftWinVal,
    pub(crate) rank: i64,
    pub(crate) dense: i64,
    pub(crate) hist: *mut CSiftWinVal,
    pub(crate) hist_null: *mut u8,
    pub(crate) roll: RollingState,
}

/// Opaque PG-context-allocated `SiftWindowExec`.
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWindowExec {
    pub(crate) spec: CSiftWindowSpec,
    pub(crate) cxt: *mut HostMemCtx,
    pub(crate) max_bytes: u64,
    pub(crate) fixed_bytes: u64,
    pub(crate) next: Option<WinNextFn>,
    pub(crate) skip: Option<WinSkipFn>,
    pub(crate) src: *mut c_void,
    pub(crate) emit: Option<WinEmitFn>,
    pub(crate) emit_arg: *mut c_void,

    pub(crate) has_cur: bool,
    pub(crate) cur_part: *mut i64,
    pub(crate) cur_ord: *mut i64,
    pub(crate) cur_pnull: *mut bool,
    pub(crate) cur_onull: *mut bool,
    pub(crate) n_recv: u64,
    pub(crate) pend_first: u64,
    pub(crate) group_first: u64,
    pub(crate) spill: *mut HostBufFile,
    pub(crate) n_spilled: u64,
    pub(crate) spill_rewound: bool,
    pub(crate) range_val: *mut CSiftWinVal,
    pub(crate) range_nulls: *mut bool,
    pub(crate) skipping: bool,
    pub(crate) max_lead: u32,
    pub(crate) has_range: bool,
    pub(crate) has_rows_frame: bool,
    pub(crate) part_finalized: bool,
    pub(crate) ring: *mut u8,
    pub(crate) replay: *mut u8,
    pub(crate) row_size: usize,
    pub(crate) cap: u32,
    pub(crate) fs: *mut FuncState,
    pub(crate) distinct_row: *mut u8,
    pub(crate) fb: *mut c_void,
    pub(crate) frame_row: *mut u8,
    pub(crate) frame_draining: bool,
    pub(crate) has_cand: bool,
    pub(crate) yield_at: u64,
    pub(crate) seen: u64,
    pub(crate) done: bool,
    pub(crate) st: CSiftWinStats,

    pub(crate) col: *mut i64,
    pub(crate) colv: *mut u64,
    pub(crate) sel: *mut u16,
    pub(crate) pchg: [u64; VEC_WORDS],
    pub(crate) ochg: [u64; VEC_WORDS],
    pub(crate) tmp: [u64; VEC_WORDS],
    pub(crate) cn: u16,
    pub(crate) batch: CSiftWinBatch,
    pub(crate) pos: u16,
    pub(crate) eof: bool,
}

pub(crate) use crate::agg::exec::leaf::{
    sift_r3_win_call_emit, sift_r3_win_call_next, sift_r3_win_call_skip, sift_r3_win_f8_add_slow,
    sift_r3_win_frame_create, sift_r3_win_frame_finish, sift_r3_win_frame_next,
    sift_r3_win_frame_push,
};

#[inline]
pub(crate) const fn is_range_func(f: &CSiftWinFuncSpec) -> bool {
    f.kind >= SWIN_COUNT_STAR && f.range_frame
}

#[inline]
pub(crate) const fn win_row_size(nfuncs: i32) -> usize {
    let raw = 16 + (nfuncs as usize) * (size_of::<CSiftWinVal>() + 2);
    (raw + 15) & !15
}

#[inline]
pub(crate) unsafe fn win_f8_add(
    fn_spec: &CSiftWinFuncSpec,
    a: f64,
    b: f64,
    err: *mut SiftErrBuf,
) -> Result<f64, SiftStatus> {
    if !a.is_nan() && !b.is_nan() {
        let sum = a + b;
        if !(sum.is_infinite() && !a.is_infinite() && !b.is_infinite()) {
            return Ok(sum);
        }
    }
    let mut out = 0.0f64;
    // SAFETY: trampoline wraps PG `sift_f8_add` in `SIFT_HOST_TRY`.
    let st = unsafe {
        sift_r3_win_f8_add_slow(
            fn_spec.kind == SWIN_AVG,
            fn_spec.arg_typid == FLOAT4OID,
            a,
            b,
            &mut out,
            err,
        )
    };
    if st.is_ok() { Ok(out) } else { Err(st) }
}

/// Computes PG-exact integer `AVG` scaled coefficient (`sift_win_avg_integer`).
///
/// # Safety
/// `out` must be a valid writable pointer.
pub unsafe extern "C" fn sift_win_avg_integer(
    sum: CWinI128,
    count: u64,
    out: *mut CSiftWinNum,
) -> bool {
    let s = ((sum.hi as i128) << 64) | i128::from(sum.lo);
    let (_, avg_opt) = numavg_exact_pg(s, count, 0);
    let Some(a) = avg_opt else {
        return false;
    };
    if (a.mag >> 95) != 0 {
        return false;
    }
    let coef = if a.neg { a.mag.wrapping_neg() } else { a.mag };
    // SAFETY: `out` is a valid writable `CSiftWinNum`.
    unsafe {
        *out = CSiftWinNum {
            coef_lo: coef as u64,
            coef_hi: (coef >> 64) as i32,
            scale: a.scale,
        };
    }
    true
}
