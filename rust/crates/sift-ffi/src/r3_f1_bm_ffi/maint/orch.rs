//! Rust maintenance orchestration for `MergeWindow`, `maint_seg_spans`,
//! `r3_scope_chained`, `r3_clean_apart`, `maint_wbuf_read_due`, and `r3_adopt_scan`.

use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use core::sync::atomic::Ordering;

use sift_abi::format::SIFT_SEG_IMMUTABLE;
use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::host_helpers::host_alloc;
use crate::ffi_guard;
use crate::flip1_bm25::SiftSegEntry;
use crate::flip2_f1::SiftColBatchC;
use crate::flip2_f1::batch::{
    sift_cbatch_bytes, sift_cbatch_create, sift_cbatch_release, sift_cbatch_reset,
};
use crate::flip2_f1::batch_copy::sift_rs_cbatch_merge;
use crate::flip2_f1::batch_unit::sift_cbatch_reserve;
use crate::flip7_core_root::range::{SiftBound, SiftRange, sift_range_apart};
use crate::guard::host_try;
use crate::r3_col_ffi::pg_prim::sift_host_pg_mcxt_reset;
use crate::r3_f1_bm_ffi::maint::pick::{SbSpansC, SiftCSbSpanC, sift_rs_maint_spans_apart};
use crate::r3_f1_bm_ffi::maint::pick_orch::{RewriteViewC, sift_rs_maint_seg_key_range};
use crate::r3_f1_bm_ffi::maint::{maint_part_kb, sift_rs_maint_is_partition};
use crate::r3_f1_bm_ffi::root::verify_orch::SiftDirPartC;
use crate::r3_f1_bm_ffi::seg::SiftColSegmentC;
use crate::r3_f1_bm_ffi::seg::net_ffi::sift_rs_cseg_net_uncovered;
use crate::r3_f1_bm_ffi::seg::seg_core_ffi::{sift_rs_cseg_close, sift_rs_cseg_open};
use crate::r3_f1_ws_ffi::wbuf::lookup::sift_rs_cwbuf_summary;

const SIFT_SEG_UNIT: u16 = 0x8000;
const SIFT_SEG_WBUF_OPEN: u8 = 2;
const SIFT_SEG_DIRTY: u16 = 0x0001;
const SIFT_SEG_SCOPE: u16 = 0x0008;
const SIFT_SEG_BYKEY: u16 = 0x0020;
const SIFT_SEG_VERS: u16 = 0x0400;
const MAINT_HALF: f64 = 0.5;

/// Rust-managed `MergeWindow` (replaces `merge_window.c`).
#[derive(Debug)]
pub struct MergeWindowRs {
    cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    budget: usize,
    peak: usize,
    used: Vec<*mut SiftColBatchC>,
    idle: Vec<*mut SiftColBatchC>,
}

impl MergeWindowRs {
    fn take(&mut self) -> Result<*mut SiftColBatchC, SiftError> {
        if let Some(b) = self.idle.pop() {
            return Ok(b);
        }
        Ok(unsafe { sift_cbatch_create(self.cx, self.schema) })
    }

    fn give(&mut self, b: *mut SiftColBatchC) {
        unsafe { sift_cbatch_release(b) };
        self.idle.push(b);
    }

    fn bytes(&self) -> usize {
        self.used
            .iter()
            .map(|&b| unsafe { sift_cbatch_bytes(b) })
            .sum()
    }

    fn fold(&mut self, sb: u32) -> Result<(), SiftError> {
        let done = self.take()?;
        let rows: u32 = self.used.iter().map(|&b| unsafe { (*b).nrows }).sum();
        unsafe {
            sift_cbatch_reset(done, sb);
            sift_cbatch_reserve(done, rows);
        }
        let n = self.used.len() as c_int;
        host_try(|eb| unsafe { sift_rs_cbatch_merge(done, self.used.as_ptr().cast(), n, eb) })?;
        let now = self.bytes() + unsafe { sift_cbatch_bytes(done) };
        if now > self.peak {
            self.peak = now;
        }
        let old = core::mem::take(&mut self.used);
        for b in old {
            self.give(b);
        }
        self.used.push(done);
        Ok(())
    }
}

/// Allocates a `MergeWindowRs` backed by PG context `win_cx`.
///
/// # Safety
/// `win_cx` and `schema` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_begin(
    win_cx: *mut HostMemCtx,
    schema: *const SiftColSchema,
    inputs: c_int,
    budget: usize,
) -> *mut c_void {
    let cap = (inputs.max(0) as usize) + 1;
    let w = Box::new(MergeWindowRs {
        cx: win_cx,
        schema,
        budget,
        peak: 0,
        used: Vec::with_capacity(cap),
        idle: Vec::with_capacity(cap * 2),
    });
    Box::into_raw(w).cast()
}

/// Drops a `MergeWindowRs`.
///
/// # Safety
/// `w` must come from `sift_rs_mw_begin` (or be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_free(w: *mut c_void) {
    if !w.is_null() {
        drop(unsafe { Box::from_raw(w.cast::<MergeWindowRs>()) });
    }
}

/// # Safety
/// `w`, `out`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_take(
    w: *mut c_void,
    out: *mut *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
        let b = wr.take()?;
        unsafe { *out = b };
        Ok(())
    })
}

/// # Safety
/// `w`, `b`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_add(
    w: *mut c_void,
    b: *mut SiftColBatchC,
    sb: u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
        if wr.used.len() >= 2 && wr.bytes() + unsafe { sift_cbatch_bytes(b) } > wr.budget {
            wr.fold(sb)?;
        }
        wr.used.push(b);
        Ok(())
    })
}

/// # Safety
/// `w`, `out`, `err` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_rows(
    w: *mut c_void,
    sb: u32,
    out: *mut *mut SiftColBatchC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
        if wr.used.len() > 1 {
            wr.fold(sb)?;
        }
        unsafe {
            *out = if wr.used.len() == 1 {
                wr.used[0]
            } else {
                ptr::null_mut()
            }
        };
        Ok(())
    })
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_written(w: *mut c_void) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.peak = wr.peak.max(wr.bytes());
    let old = core::mem::take(&mut wr.used);
    for b in old {
        wr.give(b);
    }
}

/// # Safety
/// `w` and `b` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_discard(w: *mut c_void, b: *mut SiftColBatchC) {
    let wr = unsafe { &mut *w.cast::<MergeWindowRs>() };
    wr.give(b);
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_peak(w: *const c_void) -> usize {
    unsafe { (*w.cast::<MergeWindowRs>()).peak }
}

/// # Safety
/// `w` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_mw_context(w: *const c_void) -> *mut HostMemCtx {
    unsafe { (*w.cast::<MergeWindowRs>()).cx }
}

/// Rust implementation of `maint_seg_spans` for key-cut segments.
///
/// # Safety
/// `seg` and `mcxt` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_keycut_spans(
    seg: *const SiftColSegmentC,
    mcxt: *mut HostMemCtx,
    out: *mut SbSpansC,
) {
    let nsb = unsafe { (*seg).nsb as usize };
    let r = unsafe { host_alloc(mcxt, nsb.max(1) * size_of::<SiftCSbSpanC>(), 8, false) }
        .cast::<SiftCSbSpanC>();
    let mut n = 0usize;
    for u in 0..nsb {
        let id = unsafe { (*(*seg).sbdir.add(u)).id };
        if n > 0 && id <= unsafe { (*r.add(n - 1)).hi }.saturating_add(1) {
            let cur = unsafe { &mut *r.add(n - 1) };
            cur.hi = cur.hi.max(id);
        } else {
            unsafe { *r.add(n) = SiftCSbSpanC { lo: id, hi: id } };
            n += 1;
        }
    }
    unsafe {
        *out = SbSpansC {
            n: n as u32,
            _pad0: 0,
            r,
            by_tid: false,
            _pad1: [0; 7],
        };
    }
}

/// Rust implementation of `r3_scope_chained` (segment scan + key chain check).
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_scope_chained(
    index: *mut c_void,
    scx: *mut HostMemCtx,
    sel: *const SiftSegEntry,
    n: c_int,
    leaf: c_int,
    bytes_out: *mut u64,
    rows_out: *mut u64,
    runs_out: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        let mut lo = vec![0i64; nu.max(1)];
        let mut hi = vec![0i64; nu.max(1)];
        let (mut bytes, mut rows) = (0u64, 0u64);
        let mut ch = true;
        for i in 0..nu {
            let e = unsafe { &*sel.add(i) };
            if (e.flags & SIFT_SEG_DIRTY) != 0 {
                ch = false;
                break;
            }
            bytes += e.bytes;
            rows += e.ndocs;
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, e, scx, &mut seg, eb) })?;
            let r = host_try(|eb| unsafe {
                sift_rs_maint_seg_key_range(seg, leaf, &mut lo[i], &mut hi[i], eb)
            });
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            r?;
            cl?;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(scx, eb) })?;
        }
        let mut runs = false;
        if ch {
            ch = unsafe {
                crate::r3_f1_bm_ffi::maint::merge::sift_rs_col_key_chain(
                    lo.as_ptr(),
                    hi.as_ptr(),
                    n,
                    &mut runs,
                )
            };
        }
        unsafe {
            *bytes_out = bytes;
            *rows_out = rows;
            *runs_out = runs;
            *ok_out = ch;
        }
        Ok(())
    })
}

/// Rust implementation of `maint_wbuf_read_due` loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_wbuf_read_due(
    index: *mut c_void,
    meta: *const c_void,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    least: f64,
    decoded_cb: unsafe extern "C" fn(index: *mut c_void, meta: *const c_void, seg_gen: u64) -> u64,
    due_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let mut due = false;
        for i in 0..(nsegs.max(0) as usize) {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_WBUF_OPEN {
                continue;
            }
            let paid = (unsafe { decoded_cb(index, meta, e.seg_gen) } as f64) * 5900.0;
            if paid < MAINT_HALF * 18600.0 * least {
                continue;
            }
            let (mut nr, mut np) = (0u64, 0u64);
            host_try(|eb| unsafe {
                sift_rs_cwbuf_summary(index, e as *const _ as *const _, &mut nr, &mut np, eb)
            })?;
            if (nr as f64) >= least && paid >= MAINT_HALF * 18600.0 * (nr as f64) {
                due = true;
                break;
            }
        }
        unsafe { *due_out = due };
        Ok(())
    })
}

/// Rust implementation of `r3_clean_apart` check.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_clean_apart(
    index: *mut c_void,
    scx: *mut HostMemCtx,
    sel: *const SiftSegEntry,
    n: c_int,
    vac_cap: u64,
    spans_cb: unsafe extern "C" fn(seg: *mut SiftColSegmentC, out: *mut SbSpansC),
    out_apart: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = n.max(0) as usize;
        let mut bytes = 0u64;
        for i in 0..nu {
            let e = unsafe { &*sel.add(i) };
            if (e.flags & (SIFT_SEG_DIRTY | SIFT_SEG_VERS)) != 0 {
                unsafe { *out_apart = false };
                return Ok(());
            }
            bytes += e.bytes;
        }
        if bytes <= vac_cap {
            unsafe { *out_apart = false };
            return Ok(());
        }
        let mut segs: Vec<*mut SiftColSegmentC> = Vec::with_capacity(nu);
        let mut sps: Vec<SbSpansC> = Vec::with_capacity(nu);
        let step = (|| -> Result<bool, SiftError> {
            for i in 0..nu {
                let mut seg: *mut SiftColSegmentC = ptr::null_mut();
                host_try(|eb| unsafe { sift_rs_cseg_open(index, sel.add(i), scx, &mut seg, eb) })?;
                segs.push(seg);
                let mut sp = SbSpansC {
                    n: 0,
                    _pad0: 0,
                    r: ptr::null(),
                    by_tid: false,
                    _pad1: [0; 7],
                };
                unsafe { spans_cb(seg, &mut sp) };
                sps.push(sp);
            }
            Ok(unsafe { sift_rs_maint_spans_apart(sps.as_ptr(), n, 1) })
        })();
        for seg in segs {
            let _ = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
        }
        let apart = step?;
        unsafe { *out_apart = apart };
        Ok(())
    })
}

/// Rust implementation of `sift_r3_mnt_adopt_partitions` candidate scan & selection.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_adopt_scan(
    index: *mut c_void,
    scx: *mut HostMemCtx,
    segs: *const SiftSegEntry,
    nsegs: c_int,
    bound_cb: unsafe extern "C" fn(
        seg: *mut SiftColSegmentC,
        hi: bool,
        b: *mut SiftBound,
        ok: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus,
    idx_out: *mut c_int,
    lo_out: *mut SiftBound,
    np_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let nu = nsegs.max(0) as usize;
        let _ = maint_part_kb.load(Ordering::Relaxed);
        let mut ranges: Vec<SiftRange> = Vec::with_capacity(nu);
        let mut bytes: Vec<u64> = Vec::with_capacity(nu);
        let mut idx: Vec<c_int> = Vec::with_capacity(nu);
        for i in 0..nu {
            let e = unsafe { &*segs.add(i) };
            if e.kind != SIFT_SEG_IMMUTABLE
                || (e.flags & SIFT_SEG_SCOPE) != 0
                || (e.flags & SIFT_SEG_BYKEY) == 0
                || !unsafe { sift_rs_maint_is_partition(e) }
            {
                continue;
            }
            let mut seg: *mut SiftColSegmentC = ptr::null_mut();
            host_try(|eb| unsafe { sift_rs_cseg_open(index, e, scx, &mut seg, eb) })?;
            let mut rg: SiftRange = unsafe { MaybeUninit::zeroed().assume_init() };
            let mut ok1 = false;
            let mut ok2 = false;
            let step = (|| -> Result<bool, SiftError> {
                host_try(|eb| unsafe { bound_cb(seg, false, &mut rg.lo, &mut ok1, eb) })?;
                if !ok1 {
                    return Ok(false);
                }
                host_try(|eb| unsafe { bound_cb(seg, true, &mut rg.hi, &mut ok2, eb) })?;
                Ok(ok2)
            })();
            let cl = host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) });
            let ok = step?;
            cl?;
            host_try(|eb| unsafe { sift_host_pg_mcxt_reset(scx, eb) })?;
            if ok {
                ranges.push(rg);
                bytes.push(e.bytes);
                idx.push(i as c_int);
            }
        }
        let nc = ranges.len();
        let mut pick = vec![0u32; nc.max(1)];
        let np = if nc > 0 {
            unsafe {
                sift_range_apart(
                    ranges.as_ptr(),
                    bytes.as_ptr(),
                    nc as u32,
                    pick.as_mut_ptr(),
                )
            }
        } else {
            0
        };
        for k in 0..(np as usize) {
            let p = pick[k] as usize;
            unsafe {
                *idx_out.add(k) = idx[p];
                *lo_out.add(k) = ranges[p].lo;
            }
        }
        unsafe { *np_out = np as c_int };
        Ok(())
    })
}

/// Rust implementation of `maint_view_open` partition-to-segment matching loop.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_view_match_parts(
    v: *mut RewriteViewC,
    entries: *const SiftSegEntry,
    parts: *const SiftDirPartC,
    nrec: c_int,
    bad_lineage_out: *mut u64,
) -> bool {
    let vr = unsafe { &mut *v };
    let n = vr.n.max(0) as usize;
    for k in 0..(nrec.max(0) as usize) {
        let pk = unsafe { &*parts.add(k) };
        let mut sized = false;
        for e in pk.first..(pk.first + pk.n) {
            sized |= unsafe { sift_rs_maint_is_partition(entries.add(e as usize)) };
        }
        if !sized {
            continue;
        }
        let dst = unsafe { vr.lo.add(vr.np as usize) };
        if !unsafe { crate::flip7_core_root::range::sift_bound_unpack(pk.lo.as_ptr(), dst) } {
            if !bad_lineage_out.is_null() {
                unsafe { *bad_lineage_out = pk.lineage };
            }
            return false;
        }
        for e in pk.first..(pk.first + pk.n) {
            let egen = unsafe { (*entries.add(e as usize)).seg_gen };
            for i in 0..n {
                if unsafe { (*vr.imm.add(i)).seg_gen } == egen {
                    unsafe { *vr.part.add(i) = vr.np };
                }
            }
        }
        vr.np += 1;
    }
    true
}

/// Rust implementation of `maint_keep_overlays`: filters out partition immutable segments in place.
///
/// # Safety
/// `segs` must have `*nsegs_io` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_keep_overlays(
    segs: *mut SiftSegEntry,
    nsegs_io: *mut c_int,
) {
    let n = unsafe { *nsegs_io }.max(0) as usize;
    let mut k = 0usize;
    for i in 0..n {
        let e = unsafe { &*segs.add(i) };
        if e.kind != 1 || !unsafe { sift_rs_maint_is_partition(e) } {
            unsafe { *segs.add(k) = *e };
            k += 1;
        }
    }
    unsafe { *nsegs_io = k as c_int };
}

/// Counts immutable non-scope segments and filters `segs` for `maint_merge_next`.
///
/// # Safety
/// `segs` must have `*nsegs_io` elements.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_maint_merge_filter_snap(
    segs: *mut SiftSegEntry,
    nsegs_io: *mut c_int,
    force: bool,
) -> c_int {
    let total = unsafe { *nsegs_io }.max(0) as usize;
    let mut nimm = 0;
    let mut keep = 0usize;
    for i in 0..total {
        let e = unsafe { *segs.add(i) };
        if e.kind == 1 && (e.flags & 0x0008) == 0 {
            nimm += 1;
        }
        if (e.flags & 0x0008) == 0 && (force || (e.flags & SIFT_SEG_UNIT) == 0) {
            unsafe { *segs.add(keep) = e };
            keep += 1;
        }
    }
    unsafe { *nsegs_io = keep as c_int };
    nimm
}

/// Computes parallel merge slice count & worker cap for `maint_merge_next`.
///
/// # Safety
/// `sel` must have `n` elements; output pointers must be non-null.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_merge_par_plan(
    sel: *const SiftSegEntry,
    n: c_int,
    cut: bool,
    wk_in: c_int,
    after_build: bool,
    part_kb: u64,
    par_bytes: u64,
    dir_wide_max: u64,
    cpoint_build_rows: u64,
    wk_out: *mut c_int,
    ns_out: *mut c_int,
) -> bool {
    let mut b = 0u64;
    let mut rw = 0u64;
    for i in 0..(n.max(0) as usize) {
        let e = unsafe { &*sel.add(i) };
        b += e.bytes;
        rw += e.ndocs;
    }
    let sh = (part_kb * 1024 / 4 * 3).max(1);
    let mut ns = if cut {
        ((b + sh - 1) / sh).clamp(1, dir_wide_max) as c_int
    } else {
        wk_in.min(2) + 1
    };
    let ok = if cut {
        ns >= if after_build { 3 } else { 2 }
    } else {
        b >= par_bytes
    };
    if !ok {
        return false;
    }
    let wk = if cut && !after_build {
        wk_in.min(ns - 1)
    } else if !cut {
        wk_in.min(2)
    } else {
        wk_in
    };
    let row_ns = ((rw + cpoint_build_rows - 1) / cpoint_build_rows).min(dir_wide_max) as c_int;
    ns = ns.max(row_ns);
    unsafe {
        *wk_out = wk;
        *ns_out = ns;
    }
    true
}

/// Scans `RewriteView` segments in `maint_rewrite_due`, closing every segment and returning tallies.
///
/// # Safety
/// All pointers must be valid.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_maint_rewrite_due_tally(
    v: *const RewriteViewC,
    part: bool,
    key_cut: bool,
    rows_out: *mut u64,
    listed_out: *mut u64,
    dirty_out: *mut u64,
    over_listed_out: *mut u64,
    stale_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        let vr = unsafe { &*v };
        let (mut rows, mut listed, mut dirty, mut over_listed) = (0u64, 0u64, 0u64, 0u64);
        let mut stale = false;
        for i in 0..(vr.n.max(0) as usize) {
            let e = unsafe { &*vr.imm.add(i) };
            let seg = unsafe { *vr.seg.add(i) };
            rows += e.ndocs;
            let nsb = u64::from(unsafe { (*seg).nsb });
            if (e.flags & SIFT_SEG_UNIT) == 0 {
                listed += nsb;
                stale |= unsafe { *vr.stale.add(i) };
                if (e.flags & SIFT_SEG_DIRTY) != 0 {
                    let mut unc = 0u32;
                    host_try(|eb| unsafe { sift_rs_cseg_net_uncovered(seg, &mut unc, eb) })?;
                    dirty += u64::from(unc);
                }
                let ok_part = if part && key_cut {
                    unsafe { sift_rs_maint_is_partition(e) }
                } else {
                    !unsafe { *vr.over.add(i) } && !unsafe { *vr.kover.add(i) }
                };
                if !ok_part {
                    over_listed += nsb;
                }
            }
            host_try(|eb| unsafe { sift_rs_cseg_close(seg, eb) })?;
        }
        unsafe {
            *rows_out = rows;
            *listed_out = listed;
            *dirty_out = dirty;
            *over_listed_out = over_listed;
            *stale_out = stale;
        }
        Ok(())
    })
}
