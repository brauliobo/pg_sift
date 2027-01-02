use crate::abi::vec::PG_MAX_ALLOC_SIZE;
use crate::common::{pg_alloc_bytes, pg_realloc_bytes};
use crate::consts::FLOAT4OID;
pub use crate::consts::SIFT_WIN_NO_LIMIT;
use crate::group::abi::SIFT_SEL_SLACK;
use crate::shared::exec_abi_vec::CSiftVec;
pub use crate::win::frame::{
    sift_win_frame_dict_stats, sift_win_frame_draining, sift_win_frame_free, sift_win_frame_reset,
    sift_win_needs_frame_buf,
};
use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core::ops::{Deref, DerefMut};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_agg_exec::numavg_exact_pg;
pub use sift_agg_exec::win_stream_wire_types::{
    CSiftWinNum, CSiftWinStats, SIFT_WIN_MAX_OFFSET, SWIN_CUME_DIST, SWIN_LAST_VALUE, SWIN_MODE_DISTINCT_FIRST,
    SWIN_MODE_DISTINCT_LAST, SWIN_MODE_WINDOW, SWIN_NTH_VALUE, SWIN_NTILE, SWIN_PERCENT_RANK,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::{McxtOps, McxtRef, SpillFile, checked_array_bytes};
use sift_vec::{VEC_LEN, VEC_WORDS};
pub const SIFT_WIN_FRAME_UNBOUNDED: i32 = i32::MIN;
pub use crate::consts::{SWIN_AVG, SWIN_COUNT, SWIN_COUNT_STAR, SWIN_MAX, SWIN_MIN, SWIN_SUM};
pub use crate::consts::{SWIN_DENSE_RANK, SWIN_FIRST_VALUE, SWIN_LAG, SWIN_LEAD, SWIN_RANK, SWIN_ROW_NUMBER};
pub use sift_abi::ffi::CSiftI128 as CWinI128;
/// Owned slice allocated in a PostgreSQL `MemoryContext` (freed on context reset or `free`).
#[repr(C)]
#[derive(Debug)]
pub(super) struct PgSlice<T> {
    ptr: *mut T,
    len: usize,
}
sift_pg_base::from_zeros!(PgSlice<i64>, CSiftWinVal, FuncState);
impl<T: sift_pg_base::zero::FromZeros> PgSlice<T> {
    pub(super) fn alloc(cxt: McxtRef<'_>, len: usize, pad_bytes: usize, align: usize) -> Result<Self, SiftError> {
        let bytes = checked_array_bytes::<T>(len)?
            .checked_add(pad_bytes)
            .ok_or_else(|| SiftError::oom("window buffer size overflow", ""))?;
        let ptr = unsafe { pg_alloc_bytes(cxt.as_ptr(), bytes, align.max(align_of::<T>()), true)? };
        Ok(Self { ptr: ptr.cast(), len })
    }
    pub(super) fn realloc(&mut self, cxt: McxtRef<'_>, new_len: usize, align: usize) -> Result<(), SiftError> {
        if self.ptr.is_null() {
            *self = Self::alloc(cxt, new_len, 0, align)?;
        } else {
            let bytes = checked_array_bytes::<T>(new_len)?;
            // SAFETY: realloc preserves the prefix. Initialize the rest before exposing the longer slice.
            unsafe {
                self.ptr = pg_realloc_bytes(self.ptr.cast(), bytes)?.cast();
                if new_len > self.len {
                    sift_pg_base::zero::zero_slice(self.ptr.add(self.len), new_len - self.len);
                }
            }
            self.len = new_len;
        }
        Ok(())
    }
    pub(super) fn free(&mut self) {
        // SAFETY: `self.ptr` was allocated in PG memory context or is null; `&mut self` guarantees exclusivity.
        unsafe { sift_pg_base::guard::free_opt(self.ptr.cast::<u8>()) };
        (self.ptr, self.len) = (ptr::null_mut(), 0);
    }
}
impl<T> Deref for PgSlice<T> {
    type Target = [T];
    #[inline]
    fn deref(&self) -> &[T] {
        // SAFETY: `ptr` holds `len` elements of `T` from `alloc`/`realloc`.
        unsafe { opt_slice(self.ptr, self.len) }
    }
}
impl<T> DerefMut for PgSlice<T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut [T] {
        // SAFETY: `ptr` holds `len` elements of `T` and `&mut self` is exclusive.
        unsafe { opt_slice_mut(self.ptr, self.len) }
    }
}
/// C-ABI mirror of `SiftWinVal` union (size 16, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinVal {
    pub raw: [u64; 2],
}
impl CSiftWinVal {
    #[inline]
    pub fn from_i64(x: i64) -> Self {
        Self { raw: [x as u64, 0] }
    }
    #[inline]
    pub fn as_i64(self) -> i64 {
        self.raw[0] as i64
    }
    #[inline]
    pub fn from_f64(x: f64) -> Self {
        Self { raw: [x.to_bits(), 0] }
    }
    #[inline]
    pub fn as_f64(self) -> f64 {
        f64::from_bits(self.raw[0])
    }
    #[inline]
    pub fn from_i128(x: i128) -> Self {
        Self { raw: [x as u64, (x >> 64) as u64] }
    }
    #[inline]
    pub fn from_num(n: CSiftWinNum) -> Self {
        let hi_word = ((n.scale as u32 as u64) << 32) | (n.coef_hi as u32 as u64);
        Self { raw: [n.coef_lo, hi_word] }
    }
}
/// C-ABI mirror of `SiftWinFuncSpec` (size 80, align 16).
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default)]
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
sift_pg_base::from_zeros!(CSiftWinFuncSpec);
/// C-ABI mirror of `SiftWinTopK` (size 16).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinTopK {
    pub active: bool,
    pub _pad: [u8; 3],
    pub func: i32,
    pub k: i64,
}
sift_pg_base::from_zeros!(CSiftWinTopK);
/// C-ABI mirror of `SiftWinFrame` (size 32).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftWinFrame {
    pub mode: u32,
    pub start_kind: u32,
    pub end_kind: u32,
    pub exclude: u32,
    pub start_off: i64,
    pub end_off: i64,
}
sift_pg_base::from_zeros!(CSiftWinFrame);
/// C-ABI mirror of `SiftWindowSpec` (size 96).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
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
pub type WinNextFn = unsafe extern "C" fn(*mut c_void, *mut CSiftWinBatch) -> bool;
pub type WinSkipFn = unsafe extern "C" fn(*mut c_void, *const i64, *const bool);
pub type WinEmitFn = unsafe extern "C" fn(*mut c_void, *const u8);
#[repr(C)]
#[derive(Debug)]
pub struct RollingState {
    pub rb_val: *mut CSiftWinVal,
    pub rb_null: *mut u8,
    pub dq_idx: *mut u64,
    pub rb_cap: u32,
    pub dq_head: u32,
    pub dq_tail: u32,
    pub win_lo: u64,
    pub win_hi: u64,
    pub count: u64,
    pub sum_i: i128,
    pub sum_f: f64,
}
#[repr(C)]
#[derive(Debug)]
pub struct FuncState {
    pub count: u64,
    pub sum_i: i128,
    pub sum_f: f64,
    pub mm: CSiftWinVal,
    pub has_first: bool,
    pub first_null: bool,
    pub first: CSiftWinVal,
    pub rank: i64,
    pub dense: i64,
    pub hist: *mut CSiftWinVal,
    pub hist_null: *mut u8,
    pub roll: RollingState,
}
#[repr(C)]
#[derive(Debug)]
pub struct CSiftWindowExec {
    pub spec: CSiftWindowSpec,
    pub cxt: *mut HostMemCtx,
    pub max_bytes: u64,
    pub fixed_bytes: u64,
    pub next: Option<WinNextFn>,
    pub skip: Option<WinSkipFn>,
    pub src: *mut u8,
    pub emit: Option<WinEmitFn>,
    pub emit_arg: *mut c_void,
    pub has_cur: bool,
    pub(super) cur_part: PgSlice<i64>,
    pub(super) cur_ord: PgSlice<i64>,
    pub(super) cur_pnull: PgSlice<bool>,
    pub(super) cur_onull: PgSlice<bool>,
    pub n_recv: u64,
    pub pend_first: u64,
    pub group_first: u64,
    pub spill: Option<SpillFile>,
    pub n_spilled: u64,
    pub spill_rewound: bool,
    pub(super) range_val: PgSlice<CSiftWinVal>,
    pub(super) range_nulls: PgSlice<bool>,
    pub skipping: bool,
    pub max_lead: u32,
    pub has_range: bool,
    pub has_rows_frame: bool,
    pub part_finalized: bool,
    pub(super) ring: PgSlice<u8>,
    pub(super) replay: PgSlice<u8>,
    pub row_size: usize,
    pub cap: u32,
    pub(super) fs: PgSlice<FuncState>,
    pub(super) distinct_row: PgSlice<u8>,
    pub(super) fb: *mut crate::win::frame::CSiftWinFrameBuf,
    pub(super) frame_row: PgSlice<u8>,
    pub frame_draining: bool,
    pub has_cand: bool,
    pub yield_at: u64,
    pub seen: u64,
    pub done: bool,
    pub st: CSiftWinStats,
    pub(super) col: PgSlice<i64>,
    pub(super) colv: PgSlice<u64>,
    pub(super) sel: PgSlice<u16>,
    pub pchg: [u64; VEC_WORDS],
    pub ochg: [u64; VEC_WORDS],
    pub tmp: [u64; VEC_WORDS],
    pub cn: u16,
    pub(super) batch: CSiftWinBatch,
    pub pos: u16,
    pub eof: bool,
}
#[inline]
pub fn slice_bit(m: &[u64], i: usize) -> bool {
    ((m[i >> 6] >> (i & 63)) & 1) != 0
}
#[inline]
pub(super) fn row_set_res(nfuncs: usize, row: &mut [u8], f: usize, v: CSiftWinVal, is_null: bool) {
    let v_off = 16 + f * size_of::<CSiftWinVal>();
    row[v_off..v_off + 8].copy_from_slice(&v.raw[0].to_ne_bytes());
    row[v_off + 8..v_off + 16].copy_from_slice(&v.raw[1].to_ne_bytes());
    row[16 + nfuncs * size_of::<CSiftWinVal>() + f] = u8::from(is_null);
}
#[inline]
pub(super) fn row_get_res(nfuncs: usize, row: &[u8], f: usize) -> (CSiftWinVal, bool) {
    let v_off = 16 + f * size_of::<CSiftWinVal>();
    let (mut b0, mut b1) = ([0u8; 8], [0u8; 8]);
    b0.copy_from_slice(&row[v_off..v_off + 8]);
    b1.copy_from_slice(&row[v_off + 8..v_off + 16]);
    (
        CSiftWinVal { raw: [u64::from_ne_bytes(b0), u64::from_ne_bytes(b1)] },
        row[16 + nfuncs * size_of::<CSiftWinVal>() + f] != 0,
    )
}
sift_pg_base::from_zeros!(CSiftWindowExec);
impl CSiftWindowSpec {
    #[inline]
    pub(crate) fn funcs(&self) -> &[CSiftWinFuncSpec] {
        unsafe { opt_slice(self.funcs, self.n_funcs.max(0) as usize) }
    }
}
impl CSiftWindowExec {
    #[inline]
    pub(super) fn col(&self, c: usize) -> &[i64] {
        &self.col[c * VEC_LEN..c * VEC_LEN + usize::from(self.cn)]
    }
    #[inline]
    pub(super) fn colv(&self, c: usize) -> &[u64] {
        &self.colv[c * VEC_WORDS..(c + 1) * VEC_WORDS]
    }
    #[inline]
    pub(super) fn col_bit(&self, c: usize, i: usize) -> bool {
        slice_bit(self.colv(c), i)
    }
    #[inline]
    pub(super) fn slot(&self, idx: u64) -> &[u8] {
        let off = ((idx & u64::from(self.cap - 1)) as usize) * self.row_size;
        &self.ring[off..off + self.row_size]
    }
    #[inline]
    pub(super) fn slot_mut(&mut self, idx: u64) -> &mut [u8] {
        let off = ((idx & u64::from(self.cap - 1)) as usize) * self.row_size;
        let len = self.row_size;
        &mut self.ring[off..off + len]
    }
    #[inline]
    pub(super) fn funcs(&self) -> &[CSiftWinFuncSpec] {
        self.spec.funcs()
    }
    pub(super) fn save_cur(&mut self, ord: bool, i: usize) {
        let (base, n) = if ord {
            (self.spec.n_part.max(0) as usize, self.spec.n_ord.max(0) as usize)
        } else {
            (0, self.spec.n_part.max(0) as usize)
        };
        let (dst, dnull) =
            if ord { (&mut *self.cur_ord, &mut *self.cur_onull) } else { (&mut *self.cur_part, &mut *self.cur_pnull) };
        for k in 0..n {
            let c = base + k;
            (dst[k], dnull[k]) = (self.col[c * VEC_LEN + i], !slice_bit(&self.colv[c * VEC_WORDS..], i));
        }
    }
    #[inline]
    pub(super) fn set_res(&mut self, idx: u64, f: usize, v: CSiftWinVal, is_null: bool) {
        row_set_res(self.spec.n_funcs as usize, self.slot_mut(idx), f, v, is_null);
    }
    #[inline]
    pub(super) fn default_of(&mut self, idx: u64, f: usize) {
        let fn_spec = self.funcs()[f];
        let v = if fn_spec.has_default { fn_spec.default_val } else { CSiftWinVal::default() };
        self.set_res(idx, f, v, !fn_spec.has_default);
    }
    pub(super) fn resolve_lead(&mut self, idx: u64) {
        let nf = self.spec.n_funcs as usize;
        for f in 0..nf {
            let fn_spec = self.funcs()[f];
            if fn_spec.kind != SWIN_LEAD {
                continue;
            }
            let target = idx + u64::from(fn_spec.offset);
            if target < self.n_recv {
                let (v, n) = row_get_res(nf, self.slot(target), f);
                self.set_res(idx, f, v, n);
            } else {
                self.default_of(idx, f);
            }
        }
    }
    #[inline]
    pub(super) fn row_orig_and_tag(&self, i: usize) -> (u32, u64) {
        let r = if !self.batch.mask.is_null() { usize::from(self.sel[i]) } else { i };
        let tag = if !self.batch.tag.is_null() { unsafe { *self.batch.tag.add(r) } } else { 0 };
        (r as u32, tag)
    }
    pub(super) fn fill_row(&mut self, distinct: bool, idx: u64, i: usize) {
        let (_, tag) = self.row_orig_and_tag(i);
        let (n_recv, nf) = (self.n_recv, self.spec.n_funcs as usize);
        let row = if distinct { &mut *self.distinct_row } else { self.slot_mut(idx) };
        if !distinct {
            row.fill(0);
        }
        row[0..8].copy_from_slice(&tag.to_ne_bytes());
        row[8..16].copy_from_slice(&n_recv.to_ne_bytes());
        let flag_off = 16 + nf * size_of::<CSiftWinVal>();
        row[flag_off..flag_off + nf].fill(u8::from(distinct));
        row[flag_off + nf..flag_off + 2 * nf].fill(0);
    }
    pub(super) fn ensure_replay(&mut self) -> Result<(), SiftError> {
        if self.replay.is_empty() {
            let cx = unsafe { McxtRef::from_raw(self.cxt) };
            self.replay = PgSlice::alloc(cx, self.row_size, 0, 16)?;
        }
        Ok(())
    }
    pub(super) fn try_grow_ring(&mut self) -> Result<bool, SiftError> {
        let ncap = u64::from(self.cap) * 2;
        let nbytes = ncap * (self.row_size as u64);
        if self.fixed_bytes + nbytes > self.max_bytes || nbytes > PG_MAX_ALLOC_SIZE as u64 {
            return Ok(false);
        }
        let cx = unsafe { McxtRef::from_raw(self.cxt) };
        let mut nr = PgSlice::alloc(cx, nbytes as usize, 0, 16)?;
        for i in self.pend_first..self.n_recv {
            let dst = ((i & (ncap - 1)) as usize) * self.row_size;
            nr[dst..dst + self.row_size].copy_from_slice(self.slot(i));
        }
        self.ring.free();
        (self.ring, self.cap) = (nr, ncap as u32);
        Ok(true)
    }
    pub(super) fn alloc_core_bufs(
        &mut self,
        cxt: McxtRef<'_>,
        np: usize,
        no: usize,
        nf: usize,
    ) -> Result<(), SiftError> {
        let ncols = np + no + nf;
        let cx_p = cxt.as_ptr();
        self.cur_part = PgSlice::alloc(cxt, np, 0, 8)?;
        self.cur_ord = PgSlice::alloc(cxt, no, 0, 8)?;
        self.cur_pnull = PgSlice::alloc(cxt, np, 0, 1)?;
        self.cur_onull = PgSlice::alloc(cxt, no, 0, 1)?;
        self.range_val = PgSlice::alloc(cxt, nf, 0, 16)?;
        self.range_nulls = PgSlice::alloc(cxt, nf, 0, 1)?;
        self.fs = PgSlice::alloc(cxt, nf, 0, 16)?;
        unsafe {
            self.batch.part = pg_alloc_bytes(cx_p, np * size_of::<*const CSiftVec>(), 8, false)?.cast();
            self.batch.ord = pg_alloc_bytes(cx_p, no * size_of::<*const CSiftVec>(), 8, false)?.cast();
            self.batch.arg = pg_alloc_bytes(cx_p, nf * size_of::<*const CSiftVec>(), 8, true)?.cast();
            self.batch.arg2 = pg_alloc_bytes(cx_p, nf * size_of::<*const CSiftVec>(), 8, true)?.cast();
        }
        self.col = PgSlice::alloc(cxt, ncols * VEC_LEN, SIFT_VEC_PAD, SIFT_VEC_ALIGN)?;
        self.colv = PgSlice::alloc(cxt, ncols * VEC_WORDS, SIFT_VEC_PAD, SIFT_VEC_ALIGN)?;
        self.sel = PgSlice::alloc(cxt, VEC_LEN, SIFT_SEL_SLACK * 2, SIFT_VEC_ALIGN)?;
        Ok(())
    }
    pub(super) fn free_buffers(&mut self) {
        unsafe {
            for s in &*self.fs {
                for p in [s.hist.cast::<u8>(), s.hist_null, s.roll.rb_val.cast(), s.roll.rb_null, s.roll.dq_idx.cast()]
                {
                    sift_pg_base::guard::free_opt(p);
                }
            }
            self.spill = None;
            for p in [self.batch.part, self.batch.ord, self.batch.arg, self.batch.arg2] {
                sift_pg_base::guard::free_opt(p.cast::<u8>());
            }
        }
        for b in [&mut self.frame_row, &mut self.replay, &mut self.distinct_row, &mut self.ring] {
            b.free();
        }
        for b in [&mut self.cur_part, &mut self.cur_ord, &mut self.col] {
            b.free();
        }
        for b in [&mut self.cur_pnull, &mut self.cur_onull, &mut self.range_nulls] {
            b.free();
        }
        self.range_val.free();
        self.fs.free();
        self.colv.free();
        self.sel.free();
    }
}
pub use crate::leaf::sift_r3_win_f8_add_slow;
#[inline]
pub const fn is_range_func(f: &CSiftWinFuncSpec) -> bool {
    f.kind >= SWIN_COUNT_STAR && f.range_frame
}
#[inline]
pub const fn win_row_size(nfuncs: i32) -> usize {
    let raw = 16 + (nfuncs as usize) * (size_of::<CSiftWinVal>() + 2);
    (raw + 15) & !15
}
#[inline]
pub fn win_f8_add(fn_spec: &CSiftWinFuncSpec, a: f64, b: f64) -> Result<f64, sift_host::SiftError> {
    if !a.is_nan() && !b.is_nan() {
        let sum = a + b;
        if !(sum.is_infinite() && !a.is_infinite() && !b.is_infinite()) {
            return Ok(sum);
        }
    }
    sift_r3_win_f8_add_slow(fn_spec.kind == SWIN_AVG, fn_spec.arg_typid == FLOAT4OID, a, b)
}
pub fn sift_win_avg_integer(sum: i128, count: u64, out: &mut CSiftWinVal) -> bool {
    let (_, avg_opt) = numavg_exact_pg(sum, count, 0);
    let Some(a) = avg_opt else {
        return false;
    };
    if (a.mag >> 95) != 0 {
        return false;
    }
    let coef = if a.neg { a.mag.wrapping_neg() } else { a.mag };
    *out = CSiftWinVal::from_num(CSiftWinNum { coef_lo: coef as u64, coef_hi: (coef >> 64) as i32, scale: a.scale });
    true
}
