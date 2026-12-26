//! Pure Rust `SiftWinx` streaming window engine (`src/agg/win/datebin.h`).

use crate::agg::exec::spill::set::SEEK_SET;
use crate::agg::exec::win::tseries::{
    sift_winvar_f64_add, sift_winvar_f64_final, sift_winvar_int_add, sift_winvar_int_final,
};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::{HostBufFile, SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::vec::{
    CSiftI128, CSiftVec, SVEC_F64, SVEC_I32, SVEC_NUM64, SVEC_NUM128,
};
use crate::c_host::{
    sift_host_buffile_close, sift_host_buffile_create_temp, sift_host_buffile_read_exact,
    sift_host_buffile_seek, sift_host_buffile_write,
};

use crate::agg::exec::common::{f8_takes, set_err};
use crate::agg::exec::win::datebin::{
    CSiftWinVarF64, CSiftWinVarInt, CSiftWinxBatch, CSiftWinxFunc, CSiftWinxSpec, CSiftWinxStats,
    CSiftWinxVal, SWX_AVG, SWX_COUNT, SWX_COUNT_STAR, SWX_FIRST_VALUE, SWX_LAG, SWX_LEAD, SWX_MIN,
    SWX_RANK, SWX_ROW_NUMBER, SWX_SUM, SWX_VAR_POP, sift_numavg_exact,
};

// ---- SiftWinx streaming window executor ----

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct WinxCell {
    v: [u64; 2],
    null: bool,
    nan: bool,
    _pad: [u8; 6],
}

impl WinxCell {
    #[inline]
    fn from_i128(x: i128) -> Self {
        let u = x as u128;
        Self {
            v: [u as u64, (u >> 64) as u64],
            null: false,
            nan: false,
            _pad: [0; 6],
        }
    }

    #[inline]
    fn as_i128(self) -> i128 {
        ((u128::from(self.v[1]) << 64) | u128::from(self.v[0])) as i128
    }

    #[inline]
    fn null_cell() -> Self {
        Self {
            null: true,
            ..Self::default()
        }
    }
}

#[derive(Clone, Debug, Default)]
pub(crate) struct WinxState {
    n: u64,
    nans: u64,
    sum: i128,
    ext: i128,
    i: i64,
    f: f64,
    dirty: bool,
    val: CSiftWinxVal,
    vf: CSiftWinVarF64,
    vi: CSiftWinVarInt,
    first: WinxCell,
    have_first: bool,
    pub(crate) ring: Vec<WinxCell>,
}

#[derive(Copy, Clone, Debug, Default)]
pub(crate) struct WinxKey {
    value: i64,
    null: bool,
}

#[inline]
pub(crate) const fn winx_has_cell(k: u32) -> bool {
    k == SWX_LAG || k == SWX_LEAD
}

#[inline]
const fn winx_is_state(k: u32) -> bool {
    k >= SWX_COUNT_STAR && !winx_has_cell(k)
}

#[inline]
const fn winx_is_var(k: u32) -> bool {
    k >= SWX_VAR_POP
}

fn winx_ncells(funcs: &[CSiftWinxFunc]) -> usize {
    funcs.iter().filter(|f| winx_has_cell(f.kind)).count()
}

fn winx_row_bytes(funcs: &[CSiftWinxFunc]) -> u64 {
    (2 * size_of::<u64>() + size_of::<WinxCell>() * winx_ncells(funcs).max(1)) as u64
}

/// Computes `max_pending` for `SiftWinx` (`sift_winx_max_pending`).
///
/// # Safety
/// `spec` must be valid with `spec.func` covering `spec.nfuncs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_max_pending(spec: *const CSiftWinxSpec, max_bytes: u64) -> u64 {
    // SAFETY: `spec` and `spec.func` are valid.
    let funcs = unsafe { slice::from_raw_parts((*spec).func, (*spec).nfuncs as usize) };
    max_bytes / winx_row_bytes(funcs)
}

/// Checks whether LEAD lookahead fits `max_pending` (`sift_winx_lead_fits`).
///
/// # Safety
/// `spec` must be valid with `spec.func` covering `spec.nfuncs`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_winx_lead_fits(spec: *const CSiftWinxSpec) -> bool {
    // SAFETY: `spec` is valid.
    let s = unsafe { &*spec };
    // SAFETY: `s.func` covers `s.nfuncs`.
    let funcs = unsafe { slice::from_raw_parts(s.func, s.nfuncs as usize) };
    let mut max_lead = 0u32;
    let mut any = false;
    for f in funcs {
        if f.kind == SWX_LEAD {
            any = true;
            max_lead = max_lead.max(f.offset);
        }
    }
    if !any {
        return true;
    }
    let per_slot = (size_of::<u64>()
        + size_of::<CSiftWinxVal>() * funcs.len()
        + size_of::<WinxCell>() * winx_ncells(funcs)) as u64;
    u64::from(max_lead + 1).saturating_mul(per_slot)
        <= s.max_pending.saturating_mul(winx_row_bytes(funcs))
}

/// Step outcome returned by `sift_rs_winx_step`:
/// - `0`: EOF / done
/// - `1`: emitted one row (`tag_out`, `res_out`)
/// - `2`: need next batch filled into `batch_ptr`
/// - `3`: check interrupts and resume
/// - `-1`: error written to `err` (see `err_code_out`)
pub const WINX_STEP_DONE: i32 = 0;
pub const WINX_STEP_EMIT: i32 = 1;
pub const WINX_STEP_NEED_BATCH: i32 = 2;
pub const WINX_STEP_CHECK_INT: i32 = 3;
pub const WINX_STEP_ERR: i32 = -1;

/// Pure Rust streaming `SiftWinx` engine owned behind C wrapper.
#[derive(Debug)]
pub struct RsWinx {
    pub(crate) n_part: usize,
    pub(crate) n_ord: usize,
    pub(crate) range_frame: bool,
    pub(crate) max_pending: u64,
    pub(crate) funcs: Vec<CSiftWinxFunc>,
    pub(crate) st: CSiftWinxStats,
    pub(crate) batch_part: Vec<*const CSiftVec>,
    pub(crate) batch_ord: Vec<*const CSiftVec>,
    pub(crate) batch_arg: Vec<*const CSiftVec>,
    pub(crate) batch_filter: Vec<*const u64>,
    pub(crate) batch: CSiftWinxBatch,
    pub(crate) pos: u32,
    pub(crate) eof: bool,
    pub(crate) have_prev: bool,
    pub(crate) prev_part: Vec<WinxKey>,
    pub(crate) prev_ord: Vec<WinxKey>,
    pub(crate) part_idx: u64,
    pub(crate) rank: u64,
    pub(crate) dense: u64,
    pub(crate) fs: Vec<WinxState>,
    pub(crate) ncells: usize,
    pub(crate) cell_of_func: Vec<i32>,
    pub(crate) has_lead: bool,
    pub(crate) ptag: Vec<u64>,
    pub(crate) pnum: Vec<u64>,
    pub(crate) pcells: Vec<WinxCell>,
    pub(crate) npend: usize,
    pub(crate) pnext: usize,
    pub(crate) spill_rewound: bool,
    pub(crate) pspill: *mut HostBufFile,
    pub(crate) nspilled: u64,
    pub(crate) lcap: usize,
    pub(crate) lhead: usize,
    pub(crate) lcount: usize,
    pub(crate) ltag: Vec<u64>,
    pub(crate) lres: Vec<CSiftWinxVal>,
    pub(crate) lcells: Vec<WinxCell>,
    pub(crate) cells: Vec<WinxCell>,
    pub(crate) res: Vec<CSiftWinxVal>,
    // Pending emission queue for control-flow inversion (at most 1 emitted row per step).
    pub(crate) emit_ready: bool,
    pub(crate) emit_tag: u64,
    pub(crate) emit_buf: Vec<CSiftWinxVal>,
    pub(crate) need_int_check: bool,
}

impl Drop for RsWinx {
    fn drop(&mut self) {
        if !self.pspill.is_null() {
            // SAFETY: closes owned `HostBufFile`.
            unsafe { sift_host_buffile_close(self.pspill) };
            self.pspill = ptr::null_mut();
        }
    }
}

impl RsWinx {
    #[inline]
    unsafe fn vec_i64(v_ptr: *const CSiftVec, r: usize) -> Option<i64> {
        // SAFETY: `v_ptr` is valid.
        let v = unsafe { &*v_ptr };
        // SAFETY: `v` covers row `r`.
        if !unsafe { crate::agg::exec::common::vec_is_valid(v, r) } {
            return None;
        }
        Some(if v.r#type == SVEC_I32 {
            // SAFETY: `v.data` holds `i32`s.
            i64::from(unsafe { *v.data.cast::<i32>().add(r) })
        } else {
            // SAFETY: `v.data` holds `i64`s.
            unsafe { *v.data.cast::<i64>().add(r) }
        })
    }

    #[inline]
    unsafe fn vec_nan_at(v: &CSiftVec, r: usize) -> bool {
        !v.nan.is_null()
            // SAFETY: `v.nan` covers word `r >> 6`.
            && ((unsafe { *v.nan.add(r >> 6) } >> (r & 63)) & 1) != 0
    }

    unsafe fn cell_at(arg_type: u32, v_ptr: *const CSiftVec, r: usize) -> WinxCell {
        // SAFETY: `v_ptr` is valid.
        let v = unsafe { &*v_ptr };
        // SAFETY: checks NaN and validity.
        if unsafe { Self::vec_nan_at(v, r) } {
            return WinxCell {
                nan: true,
                ..WinxCell::default()
            };
        }
        // SAFETY: checks validity.
        if !unsafe { crate::agg::exec::common::vec_is_valid(v, r) } {
            return WinxCell::null_cell();
        }
        match arg_type {
            SVEC_F64 => {
                // SAFETY: `v.data` holds `f64`s.
                let bits = unsafe { *v.data.cast::<f64>().add(r) }.to_bits();
                WinxCell::from_i128(i128::from(bits))
            }
            SVEC_NUM128 => {
                // SAFETY: `v.data` holds `CSiftI128`s.
                let p = unsafe { &*v.data.cast::<CSiftI128>().add(r) };
                let x = (((p.hi as u64 as u128) << 64) | u128::from(p.lo)) as i128;
                WinxCell::from_i128(x)
            }
            SVEC_I32 => {
                // SAFETY: `v.data` holds `i32`s.
                WinxCell::from_i128(i128::from(unsafe { *v.data.cast::<i32>().add(r) }))
            }
            _ => {
                // SAFETY: `v.data` holds `i64`s.
                WinxCell::from_i128(i128::from(unsafe { *v.data.cast::<i64>().add(r) }))
            }
        }
    }

    fn default_cell(fn_spec: &CSiftWinxFunc) -> WinxCell {
        if fn_spec.arg_type != SVEC_F64 {
            WinxCell::from_i128(i128::from(fn_spec.def_i))
        } else {
            WinxCell::from_i128(i128::from(fn_spec.def_f.to_bits()))
        }
    }

    fn val_of_cell(arg_type: u32, c: WinxCell) -> CSiftWinxVal {
        let mut v = CSiftWinxVal {
            null: c.null,
            nan: c.nan,
            ..CSiftWinxVal::default()
        };
        if c.null || c.nan {
            return v;
        }
        let raw = c.as_i128();
        if arg_type == SVEC_F64 {
            v.f = f64::from_bits(raw as u64);
        } else if arg_type == SVEC_NUM128 {
            let u = raw as u128;
            v.w = CSiftI128 {
                lo: u as u64,
                hi: (u >> 64) as i64,
            };
        } else {
            v.i = raw as i64;
        }
        v
    }

    fn fill_state(&self, f: usize, err: *mut SiftErrBuf) -> Result<CSiftWinxVal, ()> {
        let fn_spec = &self.funcs[f];
        let s = &self.fs[f];
        let mut v = CSiftWinxVal {
            n: s.n,
            ..CSiftWinxVal::default()
        };
        if fn_spec.kind == SWX_COUNT_STAR || fn_spec.kind == SWX_COUNT {
            v.n = s.n + s.nans;
            v.i = v.n as i64;
            return Ok(v);
        }
        if fn_spec.kind == SWX_FIRST_VALUE {
            v = Self::val_of_cell(fn_spec.arg_type, s.first);
            v.n = u64::from(s.have_first);
            return Ok(v);
        }
        if winx_is_var(fn_spec.kind) {
            let vk = fn_spec.kind - SWX_VAR_POP;
            if s.nans > 0 {
                let is_sample = vk == 1 || vk == 3;
                v.null = s.n + s.nans < if is_sample { 2 } else { 1 };
                v.nan = !v.null;
            } else if fn_spec.arg_type == SVEC_F64 {
                // SAFETY: pure Rust FFI in `agg_exec_f2_ffi::tseries_win`.
                v.null = !unsafe { sift_winvar_f64_final((&raw const s.vf).cast(), vk, &mut v.f) };
            } else {
                // SAFETY: pure Rust FFI in `agg_exec_f2_ffi::tseries_win`.
                let fits = unsafe {
                    sift_winvar_int_final((&raw const s.vi).cast(), vk, (&raw mut v.var).cast())
                };
                if !fits {
                    // SAFETY: `err` is valid or null.
                    set_err(
                        err,
                        SiftStatus::ErrRange,
                        "window: the variance of more rows than 256 bits hold",
                    );
                    return Err(());
                }
                v.null = v.var.null;
            }
            return Ok(v);
        }
        if s.nans > 0 && (fn_spec.kind != SWX_MIN || s.n == 0) {
            v.nan = true;
            return Ok(v);
        }
        if s.n == 0 {
            v.null = true;
            return Ok(v);
        }
        let is_float = fn_spec.arg_type == SVEC_F64;
        let is_wide = fn_spec.arg_type == SVEC_NUM128;
        let is_num = fn_spec.arg_type == SVEC_NUM64;
        match fn_spec.kind {
            SWX_SUM => {
                if is_float {
                    v.f = s.f;
                } else {
                    let u = s.sum as u128;
                    v.w = CSiftI128 {
                        lo: u as u64,
                        hi: (u >> 64) as i64,
                    };
                }
            }
            SWX_AVG => {
                if is_float {
                    v.f = s.f / (s.n as f64);
                } else {
                    let u = s.sum as u128;
                    v.w = CSiftI128 {
                        lo: u as u64,
                        hi: (u >> 64) as i64,
                    };
                    // SAFETY: writes `v.avg`.
                    unsafe {
                        sift_numavg_exact(
                            v.w,
                            s.n,
                            if is_num { fn_spec.scale } else { 0 },
                            &mut v.avg,
                        );
                    }
                }
            }
            _ => {
                if is_float {
                    v.f = s.f;
                } else if is_wide {
                    let u = s.ext as u128;
                    v.w = CSiftI128 {
                        lo: u as u64,
                        hi: (u >> 64) as i64,
                    };
                } else {
                    v.i = s.i;
                }
            }
        }
        Ok(v)
    }

    pub(crate) unsafe fn row_fold(&mut self, r: usize, err: *mut SiftErrBuf) -> Result<(), ()> {
        let nf = self.funcs.len();
        for f in 0..nf {
            let fn_spec = self.funcs[f];
            if !winx_is_state(fn_spec.kind) {
                continue;
            }
            if fn_spec.kind == SWX_FIRST_VALUE {
                if !self.fs[f].have_first {
                    // SAFETY: `batch_arg[f]` is valid.
                    self.fs[f].first =
                        unsafe { Self::cell_at(fn_spec.arg_type, self.batch_arg[f], r) };
                    self.fs[f].have_first = true;
                    self.fs[f].dirty = true;
                }
                continue;
            }
            if fn_spec.filter >= 0 {
                let fbits = self.batch_filter[fn_spec.filter as usize];
                // SAFETY: `fbits` covers word `r >> 6`.
                let word = unsafe { *fbits.add(r >> 6) };
                if ((word >> (r & 63)) & 1) == 0 {
                    continue;
                }
            }
            if fn_spec.kind == SWX_COUNT_STAR {
                self.fs[f].n += 1;
                self.fs[f].dirty = true;
                continue;
            }
            // SAFETY: `batch_arg[f]` is valid.
            let v = unsafe { &*self.batch_arg[f] };
            // SAFETY: checks NaN and validity.
            if unsafe { Self::vec_nan_at(v, r) } {
                self.fs[f].nans += 1;
                self.fs[f].dirty = true;
                continue;
            }
            // SAFETY: checks validity.
            if !unsafe { crate::agg::exec::common::vec_is_valid(v, r) } {
                continue;
            }
            if fn_spec.kind == SWX_COUNT {
                self.fs[f].n += 1;
                self.fs[f].dirty = true;
                continue;
            }
            let s = &mut self.fs[f];
            let is_sum = fn_spec.kind == SWX_SUM || fn_spec.kind == SWX_AVG;
            let is_min = fn_spec.kind == SWX_MIN;
            match fn_spec.arg_type {
                SVEC_F64 => {
                    // SAFETY: `v.data` holds `f64`s.
                    let x = unsafe { *v.data.cast::<f64>().add(r) };
                    if winx_is_var(fn_spec.kind) {
                        // SAFETY: pure Rust FFI.
                        if !unsafe { sift_winvar_f64_add((&raw mut s.vf).cast(), x) } {
                            // SAFETY: `err` is valid or null.
                            set_err(err, SiftStatus::ErrRange, "value out of range: overflow");
                            return Err(());
                        }
                    } else if is_sum && s.n == 0 {
                        s.f = x;
                    } else if is_sum {
                        let res = s.f + x;
                        if res.is_infinite() && !s.f.is_infinite() && !x.is_infinite() {
                            // SAFETY: `err` is valid or null.
                            set_err(err, SiftStatus::ErrRange, "value out of range: overflow");
                            return Err(());
                        }
                        s.f = res;
                    } else if s.n == 0 || f8_takes(x, s.f, is_min) {
                        s.f = x;
                    }
                }
                SVEC_NUM128 => {
                    // SAFETY: `v.data` holds `CSiftI128`s.
                    let p = unsafe { &*v.data.cast::<CSiftI128>().add(r) };
                    let x = (((p.hi as u64 as u128) << 64) | u128::from(p.lo)) as i128;
                    if s.n == 0 || if is_min { x < s.ext } else { x > s.ext } {
                        s.ext = x;
                    }
                }
                _ => {
                    let x = if fn_spec.arg_type == SVEC_I32 {
                        // SAFETY: `v.data` holds `i32`s.
                        i64::from(unsafe { *v.data.cast::<i32>().add(r) })
                    } else {
                        // SAFETY: `v.data` holds `i64`s.
                        unsafe { *v.data.cast::<i64>().add(r) }
                    };
                    if winx_is_var(fn_spec.kind) {
                        // SAFETY: pure Rust FFI.
                        if !unsafe { sift_winvar_int_add((&raw mut s.vi).cast(), x) } {
                            // SAFETY: `err` is valid or null.
                            set_err(
                                err,
                                SiftStatus::ErrRange,
                                "window: the sum of squares needs more than 256 bits",
                            );
                            return Err(());
                        }
                    } else if is_sum {
                        s.sum = s.sum.wrapping_add(i128::from(x));
                    } else if s.n == 0 || if is_min { x < s.i } else { x > s.i } {
                        s.i = x;
                    }
                }
            }
            s.n += 1;
            s.dirty = true;
        }
        Ok(())
    }

    pub(crate) unsafe fn row_cells(&mut self, r: usize) {
        let j = self.part_idx - 1;
        let nf = self.funcs.len();
        for f in 0..nf {
            let fn_spec = self.funcs[f];
            if !winx_has_cell(fn_spec.kind) {
                continue;
            }
            let cidx = self.cell_of_func[f].max(0) as usize;
            // SAFETY: `batch_arg[f]` is valid.
            let own = unsafe { Self::cell_at(fn_spec.arg_type, self.batch_arg[f], r) };
            if fn_spec.kind == SWX_LEAD || fn_spec.offset == 0 {
                self.cells[cidx] = own;
            } else {
                let off = u64::from(fn_spec.offset);
                let slot_idx = (j % off) as usize;
                let prev = self.fs[f].ring[slot_idx];
                self.cells[cidx] = if j >= off {
                    prev
                } else if fn_spec.has_default {
                    Self::default_cell(&fn_spec)
                } else {
                    WinxCell::null_cell()
                };
                self.fs[f].ring[slot_idx] = own;
            }
        }
    }

    fn compute_row_result(
        &mut self,
        row_number: u64,
        cells: &[WinxCell],
        out_idx: Option<usize>,
        err: *mut SiftErrBuf,
    ) -> Result<(), ()> {
        let nf = self.funcs.len();
        for f in 0..nf {
            let fn_spec = self.funcs[f];
            let val = if winx_is_state(fn_spec.kind) {
                if self.fs[f].dirty {
                    let filled = self.fill_state(f, err)?;
                    self.fs[f].val = filled;
                    self.fs[f].dirty = false;
                }
                self.fs[f].val
            } else if fn_spec.kind == SWX_LAG {
                Self::val_of_cell(fn_spec.arg_type, cells[self.cell_of_func[f] as usize])
            } else {
                CSiftWinxVal {
                    i: match fn_spec.kind {
                        SWX_ROW_NUMBER => row_number as i64,
                        SWX_RANK => self.rank as i64,
                        _ => self.dense as i64,
                    },
                    ..CSiftWinxVal::default()
                }
            };
            match out_idx {
                Some(base) => self.lres[base + f] = val,
                None => self.res[f] = val,
            }
        }
        Ok(())
    }

    pub(crate) fn lead_pop(&mut self) {
        let nf = self.funcs.len();
        let base = self.lhead * nf;
        for f in 0..nf {
            let fn_spec = self.funcs[f];
            if fn_spec.kind != SWX_LEAD {
                continue;
            }
            if (fn_spec.offset as usize) < self.lcount {
                let at = (self.lhead + fn_spec.offset as usize) % self.lcap;
                let c = self.lcells[at * self.ncells + self.cell_of_func[f] as usize];
                self.lres[base + f] = Self::val_of_cell(fn_spec.arg_type, c);
            } else if fn_spec.has_default {
                self.lres[base + f] = CSiftWinxVal {
                    i: fn_spec.def_i,
                    f: fn_spec.def_f,
                    ..CSiftWinxVal::default()
                };
            } else {
                self.lres[base + f] = CSiftWinxVal {
                    null: true,
                    ..CSiftWinxVal::default()
                };
            }
        }
        self.emit_tag = self.ltag[self.lhead];
        self.emit_buf.copy_from_slice(&self.lres[base..base + nf]);
        self.emit_ready = true;
        self.st.rows += 1;
        self.lhead = (self.lhead + 1) % self.lcap;
        self.lcount -= 1;
    }

    pub(crate) fn emit_row(
        &mut self,
        tag: u64,
        row_number: u64,
        use_scratch_cells: bool,
        pend_idx: Option<usize>,
        err: *mut SiftErrBuf,
    ) -> Result<(), ()> {
        let ncells = self.ncells;
        let tmp_cells: Vec<WinxCell> = if use_scratch_cells {
            self.cells[..ncells].to_vec()
        } else if let Some(i) = pend_idx {
            self.pcells[i * ncells..(i + 1) * ncells].to_vec()
        } else {
            Vec::new()
        };
        if !self.has_lead {
            self.compute_row_result(row_number, &tmp_cells, None, err)?;
            self.emit_tag = tag;
            self.emit_buf.copy_from_slice(&self.res);
            self.emit_ready = true;
            self.st.rows += 1;
            return Ok(());
        }
        if self.lcount == self.lcap {
            self.lead_pop();
        }
        let at = (self.lhead + self.lcount) % self.lcap;
        let nf = self.funcs.len();
        self.compute_row_result(row_number, &tmp_cells, Some(at * nf), err)?;
        self.ltag[at] = tag;
        if ncells > 0 {
            self.lcells[at * ncells..(at + 1) * ncells].copy_from_slice(&tmp_cells);
        }
        self.lcount += 1;
        Ok(())
    }

    fn spill_row(&mut self, tag: u64, row_number: u64, err: *mut SiftErrBuf) -> Result<(), ()> {
        if self.pspill.is_null() {
            let mut bf: *mut HostBufFile = ptr::null_mut();
            // SAFETY: creates temp BufFile via `SIFT_HOST_TRY`.
            let st = unsafe { sift_host_buffile_create_temp(false, &mut bf, err) };
            if !st.is_ok() {
                return Err(());
            }
            self.pspill = bf;
        }
        let head = [tag, row_number];
        self.spill_write_bytes(head.as_ptr().cast(), size_of::<[u64; 2]>(), err)?;
        let cbytes = self.ncells * size_of::<WinxCell>();
        if cbytes > 0 {
            self.spill_write_bytes(self.cells.as_ptr().cast(), cbytes, err)?;
        }
        self.nspilled += 1;
        if self.nspilled.is_multiple_of(1024) {
            self.need_int_check = true;
        }
        let total = (self.npend as u64) + self.nspilled;
        if total > self.st.max_pending {
            self.st.max_pending = total;
        }
        Ok(())
    }

    fn spill_write_bytes(
        &self,
        ptr: *const u8,
        len: usize,
        err: *mut SiftErrBuf,
    ) -> Result<(), ()> {
        // SAFETY: `self.pspill` is open and `ptr` covers `len` readable bytes.
        let st = unsafe { sift_host_buffile_write(self.pspill, ptr, len, err) };
        if st.is_ok() { Ok(()) } else { Err(()) }
    }

    fn spill_read_bytes(&self, ptr: *mut u8, len: usize, err: *mut SiftErrBuf) -> Result<(), ()> {
        // SAFETY: `self.pspill` is open and `ptr` covers `len` writable bytes.
        let st = unsafe { sift_host_buffile_read_exact(self.pspill, ptr, len, err) };
        if st.is_ok() { Ok(()) } else { Err(()) }
    }

    pub(crate) fn flush_one(&mut self, until: u64, err: *mut SiftErrBuf) -> Result<bool, ()> {
        while self.pnext < self.npend && self.st.rows < until {
            let i = self.pnext;
            self.pnext += 1;
            let tag = self.ptag[i];
            let num = self.pnum[i];
            self.emit_row(tag, num, false, Some(i), err)?;
        }
        if self.nspilled > 0 && self.st.rows < until && !self.spill_rewound {
            // SAFETY: rewinds `self.pspill`.
            let st = unsafe { sift_host_buffile_seek(self.pspill, 0, 0, SEEK_SET, err) };
            if !st.is_ok() {
                return Err(());
            }
            self.spill_rewound = true;
        }
        while self.nspilled > 0 && self.st.rows < until {
            let mut head = [0u64; 2];
            self.spill_read_bytes(head.as_mut_ptr().cast(), size_of::<[u64; 2]>(), err)?;
            let cbytes = self.ncells * size_of::<WinxCell>();
            if cbytes > 0 {
                let cells_ptr = self.cells.as_mut_ptr().cast();
                self.spill_read_bytes(cells_ptr, cbytes, err)?;
            }
            self.nspilled -= 1;
            self.emit_row(head[0], head[1], true, None, err)?;
        }
        if self.st.rows == until {
            return Ok(false);
        }
        if !self.pspill.is_null() {
            // SAFETY: closes temp BufFile.
            unsafe { sift_host_buffile_close(self.pspill) };
            self.pspill = ptr::null_mut();
        }
        self.spill_rewound = false;
        self.pnext = 0;
        self.npend = 0;
        Ok(true)
    }

    pub(crate) fn pend_row(
        &mut self,
        tag: u64,
        row_number: u64,
        err: *mut SiftErrBuf,
    ) -> Result<(), ()> {
        if (self.npend as u64) >= self.max_pending {
            return self.spill_row(tag, row_number, err);
        }
        if self.npend == self.ptag.len() {
            let new_cap = (self.ptag.len() * 2)
                .max(1024)
                .min(self.max_pending as usize);
            self.ptag.resize(new_cap, 0);
            self.pnum.resize(new_cap, 0);
            self.pcells
                .resize(new_cap * self.ncells.max(1), WinxCell::default());
        }
        let idx = self.npend;
        self.ptag[idx] = tag;
        self.pnum[idx] = row_number;
        if self.ncells > 0 {
            self.pcells[idx * self.ncells..(idx + 1) * self.ncells]
                .copy_from_slice(&self.cells[..self.ncells]);
        }
        self.npend += 1;
        if (self.npend as u64) > self.st.max_pending {
            self.st.max_pending = self.npend as u64;
        }
        Ok(())
    }

    pub(crate) fn new_partition(&mut self) {
        for s in &mut self.fs {
            let ring = core::mem::take(&mut s.ring);
            *s = WinxState {
                dirty: true,
                ring,
                ..WinxState::default()
            };
        }
        self.part_idx = 0;
        self.rank = 1;
        self.dense = 1;
        self.st.partitions += 1;
    }

    pub(crate) unsafe fn keys_match(vecs: &[*const CSiftVec], prev: &[WinxKey], r: usize) -> bool {
        for (k, &vp) in vecs.iter().enumerate() {
            // SAFETY: `vp` covers row `r`.
            match unsafe { Self::vec_i64(vp, r) } {
                None => {
                    if !prev[k].null {
                        return false;
                    }
                }
                Some(val) => {
                    if prev[k].null || val != prev[k].value {
                        return false;
                    }
                }
            }
        }
        true
    }

    pub(crate) unsafe fn read_keys(vecs: &[*const CSiftVec], dst: &mut [WinxKey], r: usize) {
        for (k, &vp) in vecs.iter().enumerate() {
            // SAFETY: `vp` covers row `r`.
            match unsafe { Self::vec_i64(vp, r) } {
                None => {
                    dst[k] = WinxKey {
                        value: 0,
                        null: true,
                    }
                }
                Some(val) => {
                    dst[k] = WinxKey {
                        value: val,
                        null: false,
                    }
                }
            }
        }
    }
}
