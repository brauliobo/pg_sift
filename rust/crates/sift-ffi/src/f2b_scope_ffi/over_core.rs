//! Live Rust FFI implementations replacing:
//! - `src/col/f2/scope/over_index.c`
//! - `src/col/f2/scope/over_days.c`
//! - `src/col/f2/scope/over_px.c`

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::slice;

use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_cube::shape::scope_day_of;
use sift_f2_scope_store::delta_plan::{
    SpanBounds, build_key_run_index, collect_htab_tids, sorted_granules_hit,
};

use super::scope_caches::CSiftScopeSpan;
use super::{host_palloc, host_pfree, status_to_err};
use crate::ffi_guard;

pub const SIFT_SCOPE_MEAS_CAP: usize = 128;

/// Exact C ABI layout of `SiftMeasMask` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct CSiftMeasMask {
    pub w: [u64; 2],
}

impl CSiftMeasMask {
    pub const ZERO: Self = Self { w: [0, 0] };
    pub const ALL: Self = Self {
        w: [u64::MAX, u64::MAX],
    };

    #[inline]
    pub fn bit(idx: u32) -> Self {
        let mut m = Self::ZERO;
        m.set(idx);
        m
    }

    #[inline]
    pub fn set(&mut self, idx: u32) {
        let i = idx as usize;
        if i < 64 {
            self.w[0] |= 1u64 << i;
        } else if i < 128 {
            self.w[1] |= 1u64 << (i - 64);
        }
    }

    #[inline]
    pub fn test(&self, idx: u32) -> bool {
        let i = idx as usize;
        if i < 64 {
            (self.w[0] & (1u64 << i)) != 0
        } else if i < 128 {
            (self.w[1] & (1u64 << (i - 64))) != 0
        } else {
            false
        }
    }

    #[inline]
    pub fn any(&self) -> bool {
        (self.w[0] | self.w[1]) != 0
    }

    #[inline]
    pub fn and(self, other: Self) -> Self {
        Self {
            w: [self.w[0] & other.w[0], self.w[1] & other.w[1]],
        }
    }

    #[inline]
    pub fn or(self, other: Self) -> Self {
        Self {
            w: [self.w[0] | other.w[0], self.w[1] | other.w[1]],
        }
    }

    #[inline]
    pub fn pop_next(&mut self) -> i32 {
        if self.w[0] != 0 {
            let b = self.w[0].trailing_zeros();
            self.w[0] &= self.w[0] - 1;
            return b as i32;
        }
        if self.w[1] != 0 {
            let b = self.w[1].trailing_zeros();
            self.w[1] &= self.w[1] - 1;
            return (b + 64) as i32;
        }
        -1
    }
}

/// Exact C ABI layout of `SiftScopeShape` (72 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftScopeShape {
    pub nmeas: u16,
    pub ndims: u16,
    pub pad0: u32,
    pub float_meas: CSiftMeasMask,
    pub bin_meas: CSiftMeasMask,
    pub nrollups: u8,
    pub ndsets: u8,
    pub minmax: bool,
    pub dim_bins: bool,
    pub rollup_raw: [u8; 28],
}

/// Exact C ABI layout of `SiftF2sSink` (104 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2sSink {
    pub shape: CSiftScopeShape,
    pub bin_cut: *const [f64; 2],
    pub one: *mut c_void,
    pub day: *mut *mut c_void,
    pub d_lo: i32,
    pub nd: u32,
}

/// Exact C ABI layout of `SiftScopeNewest` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeNewest {
    pub time: i64,
    pub gidx: u32,
    pub row_ord: u32,
}

/// Exact C ABI layout of `SiftF2ScopeCell` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftF2ScopeCell {
    pub i: i64,
    pub f: f64,
    pub s: *const core::ffi::c_char,
    pub len: u32,
    pub isnull: bool,
    pub tag: u8,
    pub pad: [u8; 2],
}

/// Exact C ABI layout of `SiftPendDelIndex` (64 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftPendDelIndex {
    pub tid_min: u64,
    pub tid_max: u64,
    pub blk_bloom: u64,
    pub n: u32,
    pub mask: u32,
    pub htab: *mut u64,
    pub reserved: [u64; 2],
    pub parent: *const CSiftPendDelIndex,
}

/// Exact C ABI layout of `SiftScopeOwners` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftScopeOwners {
    pub pm: *const c_void,
    pub pos: u64,
    pub end: u64,
}

const _: () = assert!(size_of::<CSiftMeasMask>() == 16);
const _: () = assert!(size_of::<CSiftScopeShape>() == 72);
const _: () = assert!(size_of::<CSiftF2sSink>() == 104);
const _: () = assert!(size_of::<CSiftScopeNewest>() == 16);
const _: () = assert!(size_of::<CSiftF2ScopeCell>() == 32);
const _: () = assert!(size_of::<CSiftPendDelIndex>() == 64);
const _: () = assert!(size_of::<CSiftScopeOwners>() == 24);

use super::query_rt::sift_f2b_hook_cfg_shape_bins;
use super::query_rt::sift_f2b_hook_keys_mask_fill;
use super::query_rt::sift_f2b_hook_keys_mask_lookup_or_slot;
use super::query_rt::sift_f2b_hook_mcxt_alloc_of;
use super::query_rt::sift_f2b_hook_pend_need_mask;
use super::query_rt::sift_f2b_hook_px_build_granules;
use super::query_rt::sift_f2b_hook_px_slot_state;
use super::query_rt::sift_f2b_hook_rowset_index_prep;
use super::query_rt::sift_f2b_hook_rowset_run_info;
use super::query_rt::sift_f2b_hook_rowset_set_index;
use super::query_rt::sift_f2b_hook_scube_add_row;
pub(crate) use super::query_rt::sift_f2b_hook_scube_free;
pub(crate) use super::query_rt::sift_f2b_hook_scube_init;
use super::query_rt::sift_f2b_hook_sink_day_invariant;
use super::query_rt::sift_f2b_hook_slot_bridge_dead;
use super::query_rt::sift_f2b_hook_spm_key_of;
use super::query_rt::sift_f2b_hook_spm_next;
use super::query_rt::sift_f2b_hook_spm_owners;
pub(crate) use super::query_rt::sift_pg_over_key_runs as sift_f2b_hook_key_runs;
use super::query_rt::sift_pg_over_pairs_array as sift_f2b_hook_pairs_array;
use super::query_rt::sift_pg_pdel_may_hit_granule as sift_f2b_hook_pdel_may_hit_granule;

#[inline]
const fn to_span_bounds(s: CSiftScopeSpan) -> SpanBounds {
    SpanBounds {
        lo: s.lo,
        hi: s.hi,
        all: s.all,
        hi_open: s.hi_open,
    }
}

#[inline]
const fn from_span_bounds(s: SpanBounds) -> CSiftScopeSpan {
    CSiftScopeSpan {
        lo: s.lo,
        hi: s.hi,
        all: s.all,
        hi_open: s.hi_open,
        pad: [0; 6],
    }
}

#[inline]
pub(crate) fn span_has(s: &CSiftScopeSpan, time: i64, time_null: bool) -> bool {
    to_span_bounds(*s).has(time, time_null)
}

#[inline]
pub(crate) fn span_empty(s: CSiftScopeSpan) -> bool {
    to_span_bounds(s).is_empty()
}

#[inline]
pub(crate) fn span_union(a: CSiftScopeSpan, b: CSiftScopeSpan) -> CSiftScopeSpan {
    from_span_bounds(to_span_bounds(a).union(to_span_bounds(b)))
}

#[inline]
pub(crate) fn span_month(month: i32) -> CSiftScopeSpan {
    from_span_bounds(SpanBounds::from_month(month))
}

/* ---- 1. over_index.c ---- */

/// Replaces `sift_f2s_rowset_index` (`src/col/f2/scope/over_index.c`).
///
/// # Safety
/// `p`, `a`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_rowset_index(
    p: *mut c_void,
    a: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let (mut nruns, mut run_first, mut member, mut pm) =
            (0u32, ptr::null(), ptr::null(), ptr::null_mut());
        super::call_eb(|eb| {
            // SAFETY: prepares rowset pointers and pair map.
            unsafe {
                sift_f2b_hook_rowset_index_prep(
                    p,
                    a,
                    &mut nruns,
                    &mut run_first,
                    &mut member,
                    &mut pm,
                    eb,
                )
            }
        })?;
        if nruns == 0 {
            return Ok(());
        }
        // SAFETY: `run_first` has `nruns + 1` elements.
        let rf = unsafe { slice::from_raw_parts(run_first, nruns as usize) };
        let mut total = 0usize;
        for &first in rf {
            // SAFETY: `first` is a valid index in `member`.
            let m = unsafe { *member.add(first as usize) };
            let mut it = CSiftScopeOwners::default();
            // SAFETY: queries owner slice.
            unsafe { sift_f2b_hook_spm_owners(pm, m, &mut it) };
            total += (it.end - it.pos) as usize;
        }
        let mut kr: Vec<(i64, u32)> = Vec::with_capacity(total);
        for (j, &first) in rf.iter().enumerate() {
            // SAFETY: `first` is valid in `member`.
            let m = unsafe { *member.add(first as usize) };
            let mut it = CSiftScopeOwners::default();
            // SAFETY: queries owner slice.
            unsafe { sift_f2b_hook_spm_owners(pm, m, &mut it) };
            let mut ord = 0u32;
            // SAFETY: advances iterator within bounds.
            while unsafe { sift_f2b_hook_spm_next(&mut it, &mut ord) } {
                // SAFETY: `ord` is valid for `pm`.
                kr.push((unsafe { sift_f2b_hook_spm_key_of(pm, ord) }, j as u32));
            }
        }
        let idx = build_key_run_index(&mut kr);
        let nkeys = idx.key_val.len() as u32;
        let n = idx.key_run.len();
        let key_val = host_palloc(nkeys.max(1) as usize * size_of::<i64>(), false)? as *mut i64;
        let key_off = host_palloc((nkeys as usize + 1) * size_of::<u32>(), false)? as *mut u32;
        let mut key_run_raw: *mut c_void = ptr::null_mut();
        super::call_eb(|eb| {
            // SAFETY: allocates huge-safe array via `sift_f2s_pairs_array`.
            unsafe { sift_f2b_hook_pairs_array(n as u64, size_of::<u32>(), &mut key_run_raw, eb) }
        })?;
        let key_run = key_run_raw as *mut u32;
        // SAFETY: copies built CSR arrays into PG allocations and attaches index to `a`.
        unsafe {
            if !idx.key_val.is_empty() {
                ptr::copy_nonoverlapping(idx.key_val.as_ptr(), key_val, idx.key_val.len());
            }
            ptr::copy_nonoverlapping(idx.key_off.as_ptr(), key_off, idx.key_off.len());
            if !idx.key_run.is_empty() {
                ptr::copy_nonoverlapping(idx.key_run.as_ptr(), key_run, idx.key_run.len());
            }
            sift_f2b_hook_rowset_set_index(a, nkeys, key_val, key_off, key_run);
        }
        Ok(())
    })
}

/* ---- 2. over_days.c ---- */

/// Replaces `sift_f2s_sink_one` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `out`, `sc`, `sink_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_sink_one(
    out: *mut c_void,
    sc: *const c_void,
    sink_out: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut shape = MaybeUninit::<CSiftScopeShape>::zeroed();
        let mut bin_cut: *const [f64; 2] = ptr::null();
        // SAFETY: reads `sc->shape` and `sc->bin_cut`.
        unsafe { sift_f2b_hook_cfg_shape_bins(sc, shape.as_mut_ptr(), &mut bin_cut) };
        // SAFETY: initialized by hook.
        let shape = unsafe { shape.assume_init() };
        crate::guard::host_try(|eb| {
            // SAFETY: initializes cube accumulator.
            unsafe { sift_f2b_hook_scube_init(out, &shape, eb) }
        })?;
        // SAFETY: writes initialized sink.
        unsafe {
            *sink_out = CSiftF2sSink {
                shape,
                bin_cut,
                one: out,
                day: ptr::null_mut(),
                d_lo: 0,
                nd: 0,
            };
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_sink_days` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `sc`, `sink_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_sink_days(
    sc: *const c_void,
    d_lo: i32,
    nd: u32,
    sink_out: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut shape = MaybeUninit::<CSiftScopeShape>::zeroed();
        let mut bin_cut: *const [f64; 2] = ptr::null();
        // SAFETY: reads `sc->shape` and `sc->bin_cut`.
        unsafe { sift_f2b_hook_cfg_shape_bins(sc, shape.as_mut_ptr(), &mut bin_cut) };
        // SAFETY: initialized by hook.
        let shape = unsafe { shape.assume_init() };
        let day = host_palloc((nd as usize) * size_of::<*mut c_void>(), true)? as *mut *mut c_void;
        // SAFETY: writes initialized sink.
        unsafe {
            *sink_out = CSiftF2sSink {
                shape,
                bin_cut,
                one: ptr::null_mut(),
                day,
                d_lo,
                nd,
            };
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_sink_add` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `k`, `r`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_sink_add(
    k: *mut CSiftF2sSink,
    r: *const c_void,
    i: u32,
    t: i64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `k` is a valid sink pointer.
        let sink = unsafe { &mut *k };
        let c = if !sink.one.is_null() {
            sink.one
        } else {
            let at = i64::from(scope_day_of(t)) - i64::from(sink.d_lo);
            if at < 0 || at >= i64::from(sink.nd) {
                return crate::guard::host_try(|eb| {
                    // SAFETY: raises `SIFT_INVARIANT`.
                    unsafe { sift_f2b_hook_sink_day_invariant(at, sink.nd, eb) }
                });
            }
            // SAFETY: `at < sink.nd`.
            let slot = unsafe { sink.day.add(at as usize) };
            // SAFETY: reads day slot.
            let mut cur = unsafe { *slot };
            if cur.is_null() {
                cur = host_palloc(664, false)?;
                crate::guard::host_try(|eb| {
                    // SAFETY: initializes cube accumulator.
                    unsafe { sift_f2b_hook_scube_init(cur, &sink.shape, eb) }
                })?;
                // SAFETY: stores initialized cube pointer.
                unsafe { *slot = cur };
            }
            cur
        };
        crate::guard::host_try(|eb| {
            // SAFETY: adds row `i` into cube `c`.
            unsafe { sift_f2b_hook_scube_add_row(c, r, i, sink.bin_cut, eb) }
        })
    })
}

/// Replaces `sift_f2s_sink_take` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `k` must be a valid `SiftF2sSink` pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_sink_take(k: *mut CSiftF2sSink, d: i32) -> *mut c_void {
    // SAFETY: `k` is valid.
    let sink = unsafe { &mut *k };
    if d < sink.d_lo || i64::from(d) - i64::from(sink.d_lo) >= i64::from(sink.nd) {
        return ptr::null_mut();
    }
    // SAFETY: index within `0..sink.nd`.
    let slot = unsafe { sink.day.add((d - sink.d_lo) as usize) };
    // SAFETY: swaps pointer out.
    let c = unsafe { *slot };
    // SAFETY: clears slot.
    unsafe { *slot = ptr::null_mut() };
    c
}

/// Replaces `sift_f2s_sink_reset` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `k` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_sink_reset(
    k: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `k` is valid.
        let sink = unsafe { &mut *k };
        if !sink.one.is_null() {
            // SAFETY: frees cube tables.
            unsafe { sift_f2b_hook_scube_free(sink.one) };
            return crate::guard::host_try(|eb| {
                // SAFETY: re-initializes cube.
                unsafe { sift_f2b_hook_scube_init(sink.one, &sink.shape, eb) }
            });
        }
        for i in 0..(sink.nd as usize) {
            // SAFETY: `i < sink.nd`.
            let slot = unsafe { sink.day.add(i) };
            // SAFETY: reads slot.
            let cur = unsafe { *slot };
            if !cur.is_null() {
                // SAFETY: frees cube and its allocation.
                unsafe {
                    sift_f2b_hook_scube_free(cur);
                    host_pfree(cur);
                    *slot = ptr::null_mut();
                }
            }
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_sink_free` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `k` and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_sink_free(
    k: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: resets sink first.
    crate::try_status!(unsafe { sift_rs_f2b_sink_reset(k, err) });
    // SAFETY: `k` is valid.
    let sink = unsafe { &mut *k };
    if !sink.one.is_null() {
        // SAFETY: frees cube tables.
        unsafe { sift_f2b_hook_scube_free(sink.one) };
    } else {
        // SAFETY: frees day array.
        unsafe { host_pfree(sink.day as *mut c_void) };
    }
    SiftStatus::Ok
}

/// Replaces `sift_f2s_rowset_run_sink` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `a`, `k`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_rowset_run_sink(
    a: *const c_void,
    run: u32,
    span: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (mut first, mut last, mut time, mut time_null, mut rows) =
        (0u32, 0u32, ptr::null(), ptr::null(), ptr::null());
    // SAFETY: reads run bounds and column pointers.
    unsafe {
        sift_f2b_hook_rowset_run_info(
            a,
            run,
            &mut first,
            &mut last,
            &mut time,
            &mut time_null,
            &mut rows,
        );
    }
    for i in first..last {
        let t = if !time.is_null() {
            // SAFETY: `i < last`.
            unsafe { *time.add(i as usize) }
        } else {
            0
        };
        let tnull = if !time_null.is_null() {
            // SAFETY: `i < last`.
            unsafe { *time_null.add(i as usize) != 0 }
        } else {
            true
        };
        if span.all || (!time.is_null() && span_has(&span, t, tnull)) {
            // SAFETY: feeds row into sink.
            crate::try_status!(unsafe { sift_rs_f2b_sink_add(k, rows, i, t, err) });
        }
    }
    SiftStatus::Ok
}

/// Replaces `sift_f2s_rowset_sink` (`src/col/f2/scope/over_days.c`).
///
/// # Safety
/// `p`, `a`, `k`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_rowset_sink(
    p: *mut c_void,
    a: *mut c_void,
    scope_key: i64,
    span: CSiftScopeSpan,
    k: *mut CSiftF2sSink,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut nruns = 0u32;
        let mut runs: *mut u32 = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: looks up runs owned by `scope_key`.
            unsafe { sift_f2b_hook_key_runs(p, a, scope_key, &mut nruns, &mut runs, eb) }
        })?;
        let mut res = Ok(());
        for r in 0..(nruns as usize) {
            let ci = crate::guard::host_try(|eb| {
                // SAFETY: checks PG interrupts.
                unsafe { crate::c_host::sift_host_check_interrupts(eb) }
            });
            if ci.is_err() {
                res = ci;
                break;
            }
            // SAFETY: `r < nruns`.
            let run_idx = unsafe { *runs.add(r) };
            let r2 = crate::guard::host_try(|eb| {
                // SAFETY: feeds run into sink.
                unsafe { sift_rs_f2b_rowset_run_sink(a, run_idx, span, k, eb) }
            });
            if r2.is_err() {
                res = r2;
                break;
            }
        }
        // SAFETY: frees `runs`.
        unsafe { host_pfree(runs as *mut c_void) };
        res
    })
}

/* ---- 3. over_px.c ---- */

/// Replaces `sift_f2s_slot_pending` (`src/col/f2/scope/over_px.c`).
///
/// # Safety
/// `p`, `s`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_slot_pending(
    p: *mut c_void,
    s: *const c_void,
    pending: *const CSiftPendDelIndex,
    out: *mut *const CSiftPendDelIndex,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: reads `s->bridge_dead`.
        let bridge = unsafe { sift_f2b_hook_slot_bridge_dead(s) };
        if bridge.is_null() {
            // SAFETY: writes output pointer.
            unsafe { *out = pending };
            return Ok(());
        }
        if pending.is_null() {
            // SAFETY: writes output pointer.
            unsafe { *out = bridge };
            return Ok(());
        }
        let mut raw: *mut c_void = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: allocates in `GetMemoryChunkContext(p)`.
            unsafe {
                sift_f2b_hook_mcxt_alloc_of(p, size_of::<CSiftPendDelIndex>(), false, &mut raw, eb)
            }
        })?;
        // SAFETY: copies and chains pending delete index.
        unsafe {
            let b = &*bridge;
            let pend = &*pending;
            let dst = &mut *(raw as *mut CSiftPendDelIndex);
            *dst = *b;
            dst.parent = pending;
            dst.tid_min = b.tid_min.min(pend.tid_min);
            dst.tid_max = b.tid_max.max(pend.tid_max);
            dst.blk_bloom |= pend.blk_bloom;
            *out = dst as *const CSiftPendDelIndex;
        }
        Ok(())
    })
}

/// Replaces `sift_f2s_px_may_hit` (`src/col/f2/scope/over_px.c`).
///
/// # Safety
/// `p`, `s`, `tix`, `hit_out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_px_may_hit(
    p: *mut c_void,
    s: *mut c_void,
    g: u32,
    tix: *const c_void,
    hit_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        struct PxSlotState {
            px: *const CSiftPendDelIndex,
            built: bool,
            is_slab: bool,
            px_gran: *const u32,
            px_ngran: u32,
        }
        let mut st = PxSlotState {
            px: ptr::null(),
            built: false,
            is_slab: false,
            px_gran: ptr::null(),
            px_ngran: 0,
        };
        // SAFETY: reads slot px fields.
        unsafe {
            sift_f2b_hook_px_slot_state(
                s,
                &mut st.px,
                &mut st.built,
                &mut st.is_slab,
                &mut st.px_gran,
                &mut st.px_ngran,
            );
        }
        let PxSlotState {
            mut px,
            mut built,
            mut is_slab,
            mut px_gran,
            mut px_ngran,
        } = st;
        // SAFETY: bloom/range check on `px` and `tix`.
        if !unsafe { sift_f2b_hook_pdel_may_hit_granule(px, tix) } {
            // SAFETY: writes output.
            unsafe { *hit_out = false };
            return Ok(());
        }
        if !built {
            let mut tids: Vec<u64> = Vec::new();
            if !is_slab {
                let mut cur = px;
                while !cur.is_null() {
                    // SAFETY: valid chain node with `mask + 1` hash table slots.
                    let (htab, parent) = unsafe {
                        let node = &*cur;
                        (
                            slice::from_raw_parts(node.htab, node.mask as usize + 1),
                            node.parent,
                        )
                    };
                    collect_htab_tids(htab, &mut tids);
                    cur = parent;
                }
            }
            let mut eb = SiftErrBuf::zeroed();
            // SAFETY: resolves granules via `sift_f2s_tid_granules`.
            let st = unsafe {
                sift_f2b_hook_px_build_granules(
                    p,
                    s,
                    if tids.is_empty() {
                        ptr::null_mut()
                    } else {
                        tids.as_mut_ptr()
                    },
                    tids.len() as u32,
                    &mut eb,
                )
            };
            status_to_err(st, &eb)?;
            // SAFETY: re-reads `px_gran` / `px_ngran`.
            unsafe {
                sift_f2b_hook_px_slot_state(
                    s,
                    &mut px,
                    &mut built,
                    &mut is_slab,
                    &mut px_gran,
                    &mut px_ngran,
                );
            }
        }
        let hit = if px_gran.is_null() {
            true
        } else {
            // SAFETY: `px_gran` is sorted ascending with `px_ngran` elements.
            let sl = unsafe { slice::from_raw_parts(px_gran, px_ngran as usize) };
            sorted_granules_hit(sl, g)
        };
        // SAFETY: writes output.
        unsafe { *hit_out = hit };
        Ok(())
    })
}

/// Replaces `sift_f2s_pend_need_mask` (`src/col/f2/scope/over_px.c`).
///
/// # Safety
/// `p` and `mr` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2s_pend_need_mask(p: *const c_void, mr: *const c_void) -> bool {
    // SAFETY: reads `p->tails` and `p->s` flags (infallible).
    unsafe { sift_f2b_hook_pend_need_mask(p, mr) }
}

/// Replaces `sift_f2s_keys_mask` (`src/col/f2/scope/over_px.c`).
///
/// # Safety
/// `p`, `span`, `out`, and `err` must be valid pointers.
pub unsafe extern "C" fn sift_rs_f2b_keys_mask(
    p: *mut c_void,
    span: *const CSiftScopeSpan,
    out: *mut *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut found: *const c_void = ptr::null();
        let mut slot_idx = 0i32;
        // SAFETY: checks 2-slot cache on `p->keys_mask`.
        unsafe { sift_f2b_hook_keys_mask_lookup_or_slot(p, span, &mut found, &mut slot_idx) };
        if !found.is_null() {
            // SAFETY: writes cached mask pointer.
            unsafe { *out = found };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: builds mask in `GetMemoryChunkContext(p)`.
            unsafe { sift_f2b_hook_keys_mask_fill(p, slot_idx, span, out, eb) }
        })
    })
}
