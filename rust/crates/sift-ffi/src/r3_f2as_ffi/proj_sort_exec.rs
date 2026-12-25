//! C-ABI FFI cutover for `src/col/f2/agg/proj/sort_exec.c` (`col/f2/agg/proj/sort_exec.h`):
//! Ordered projection execution (K-way sorted merge + work_mem-bounded Top-K drain mode,
//! IN-seek fanout, time-envelope part ordering, progressive key-mark seeking, and overlay
//! deletion/col-delta staleness handling).

use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use core::slice;

use sift_abi::HostMemCtx;
use sift_f2_agg::proj::{FirstKeyIntPred, first_key_bounds};

pub(in crate::r3_f2as_ffi) use crate::agg_exec_f2_ffi::f2_proj::{
    CSiftAggProjChoice, CSiftAggProjQuery, CSiftCell, CSiftPartDesc, CSiftProjColumns,
    CSiftProjKey, CSiftProjLink, CSiftProjPartServe, CSiftProjParts, CSiftProjPred, CSiftProjSpec,
    SIFT_CELL_INT, SRV_END, SRV_TAKE,
};
pub(in crate::r3_f2as_ffi) use crate::f2e_f2agg_ffi::proj_merge::{
    CSiftProjStream, SiftProjMerge, SiftProjTopK,
};
use crate::f2e_f2agg_ffi::{host_alloc_in, host_free_ptr};

pub(super) const SAGG_P_MAX: usize = 32;
pub(super) const SPW_COL_DELTA: u8 = 4;
pub(super) const SIFT_MEM_INIT_BLOCK: usize = 8192;
pub(super) use sift_abi::format::{SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1};

/// Callback signature matching `SiftAggSortVetFn`.
pub type SiftAggSortVetFn =
    Option<unsafe extern "C" fn(*mut c_void, *mut c_void, u64, bool) -> bool>;

/// C-ABI mirror of `SiftAggSortUse` (`src/col/f2/agg/proj/proj.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSortUse {
    pub prefix: c_int,
    pub prefix_sel: f64,
    pub order: bool,
    pub backward: bool,
    pub in_merge: bool,
    pub in_key_idx: c_int,
}

/// C-ABI mirror of `SiftAggSortStats` (`src/col/f2/agg/proj/sort_exec.h`).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CSiftAggSortStats {
    pub nparts: c_int,
    pub nseeked: c_int,
    pub nbase: c_int,
    pub nrest_rows: i64,
    pub granules_skipped: u32,
    pub granules_read: u32,
}

/// Extracted view of `SiftAggProjHost` fields needed by `proj_sort_exec`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CProjHostView {
    pub(super) derived: *mut c_void,
    pub(super) derived_has_pred: bool,
    pub(super) rel: *mut c_void,
    pub(super) store: *mut c_void,
    pub(super) heap: *mut c_void,
    pub(super) preds: *const CSiftProjPred,
    pub(super) npreds: c_int,
    pub(super) store_ncols: c_int,
    pub(super) time_cols: [i16; 2],
}

/// Extracted view of `SiftAggProjSource` fields.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CProjSrcView {
    pub(super) rel: *mut c_void,
    pub(super) name: *const c_char,
    pub(super) spec: *const CSiftProjSpec,
    pub(super) parts: *const CSiftProjParts,
    pub(super) serve: *const CSiftProjPartServe,
}

/// Extracted view of `SiftAggProjCtx` base parts.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub(super) struct CProjCtxView {
    pub(super) cols: *const CSiftProjColumns,
    pub(super) plan: *const c_void,
    pub(super) manifest_version: u64,
    pub(super) base_parts: *const CSiftPartDesc,
    pub(super) nbase: c_int,
}

/// One projection part stream (`PartStream` in `sort_exec.c`).
#[repr(C)]
#[derive(Debug)]
pub struct CPartStream {
    pub(super) dead: *mut c_void,
    pub(super) guard: *mut c_void,
    pub(super) vet_all: bool,
    pub(super) cur: *mut c_void,
    pub(super) pps: *const c_void,
    pub(super) first: *const CSiftProjKey,
    pub(super) preds: *const CSiftProjPred,
    pub(super) npreds: c_int,
    pub(super) ncols: c_int,
    pub(super) row: *mut CSiftCell,
    pub(super) vet: SiftAggSortVetFn,
    pub(super) vet_arg: *mut c_void,
    pub(super) heap_vis: bool,
    pub(super) stale: bool,
    pub(super) skipped: u32,
    pub(super) read: u32,
}

/// Opaque C struct `SiftAggSortScan` (`src/col/f2/agg/proj/sort_exec.h`).
#[repr(C)]
#[derive(Debug)]
pub struct SiftAggSortScan {
    pub(super) ctx_storage: *mut c_void,
    pub(super) h: *const c_void,
    pub(super) hv: CProjHostView,
    pub(super) cv: CProjCtxView,
    pub(super) src_ptr: *const c_void,
    pub(super) sv: CProjSrcView,
    pub(super) preds: *const CSiftProjPred,
    pub(super) npreds: c_int,
    pub(super) pps: *mut c_void,
    pub(super) order: CSiftProjSpec,
    pub(super) first: CSiftProjKey,
    pub(super) backward: bool,
    pub(super) seek_cx: *mut HostMemCtx,
    pub(super) last_child: *mut c_void,
    pub(super) child_bytes: usize,
    pub(super) streams: *mut CPartStream,
    pub(super) nstreams: c_int,
    pub(super) rest: *mut SiftProjTopK,
    pub(super) rest_over: bool,
    pub(super) merge: *mut SiftProjMerge,
    pub(super) vet: SiftAggSortVetFn,
    pub(super) vet_arg: *mut c_void,
    pub(super) vet_all: bool,
    pub(super) vet_rest: bool,
    pub(super) nparts: c_int,
    pub(super) nbase: c_int,
    pub(super) nrest_rows: i64,
    pub(super) nseeked: c_int,
    pub(super) granules_skipped: u32,
    pub(super) granules_read: u32,
    pub(super) want: *mut bool,
}

pub(super) mod ext {
    use super::*;
    pub(in crate::r3_f2as_ffi) use crate::agg_exec_f2_ffi::f2_proj::sift_agg_sort_use;
    pub(in crate::r3_f2as_ffi) use crate::agg_exec_f2_ffi::f2_proj_pred::{
        sift_agg_in_seek_order, sift_agg_in_seek_pred_index, sift_agg_in_seek_preds,
        sift_agg_in_seek_values, sift_proj_preds_decidable, sift_proj_row_verdict,
    };
    pub(in crate::r3_f2as_ffi) use crate::f2_derived_compact_ffi::derived::sift_proj_link_of;
    pub(in crate::r3_f2as_ffi) use crate::f2e_f2agg_ffi::proj_merge::{
        sift_proj_merge_free, sift_proj_merge_new, sift_proj_merge_source, sift_proj_topk_accepts,
        sift_proj_topk_add, sift_proj_topk_free, sift_proj_topk_new, sift_proj_topk_stale,
        sift_proj_topk_stream, sift_proj_topk_worst,
    };
    pub(in crate::r3_f2as_ffi) use crate::r3_f2_gp_ffi::proj_ffi::{
        sift_proj_cursor_columns, sift_proj_cursor_reverse, sift_proj_cursor_stats,
        sift_proj_cursor_window,
    };
    pub(in crate::r3_f2as_ffi) unsafe fn sift_proj_cursor_progressive(cur: *mut c_void) {
        unsafe { crate::r3_f2_gp_ffi::proj_ffi::sift_proj_cursor_progressive(cur.cast()) };
    }
    pub(in crate::r3_f2as_ffi) use crate::r3_f2as_ffi::migrated_proj_sort::{
        sift_r3_pg_phase_open_stream, sift_r3_pg_phase_open_streams, sift_r3_pg_sort_call_vet,
        sift_r3_pg_sort_ctx_alloc_open, sift_r3_pg_sort_cursor_close,
        sift_r3_pg_sort_cursor_on_seek, sift_r3_pg_sort_cursor_step, sift_r3_pg_sort_host_view,
        sift_r3_pg_sort_open_read, sift_r3_pg_sort_part_dead_new, sift_r3_pg_sort_part_spec_new,
        sift_r3_pg_sort_pps_fill_want, sift_r3_pg_sort_row_dead, sift_r3_pg_sort_scan_rest,
        sift_r3_pg_sort_served_gens,
    };
    pub(in crate::r3_f2as_ffi) use crate::r3_f2as_ffi::pg_bridge_a::{
        sift_r3_pg_count_index_scan, sift_r3_pg_mcxt_alloc_bytes, sift_r3_pg_mcxt_child_delta,
        sift_r3_pg_mcxt_create, sift_r3_pg_mcxt_switch, sift_r3_pg_mem_work_half,
    };
    pub(in crate::r3_f2as_ffi) use crate::r3_f2as_ffi::proj_ctx_key::sift_agg_proj_query_pred;
    pub(in crate::r3_f2as_ffi) use crate::r3_f2as_ffi::trampolines::sift_r3_pg_sort_part_next_cb;

    unsafe extern "C" {
        pub(in crate::r3_f2as_ffi) fn sift_proj_merge_add(
            m: *mut SiftProjMerge,
            s: CSiftProjStream,
        );
        pub(in crate::r3_f2as_ffi) fn sift_proj_merge_next(
            m: *mut SiftProjMerge,
            tid: *mut u64,
            row: *mut *const CSiftCell,
        ) -> bool;
    }
}
use ext::*;

#[inline]
unsafe fn needs_vet(
    vet_all: bool,
    preds: *const CSiftProjPred,
    npreds: c_int,
    row: *const CSiftCell,
) -> bool {
    if vet_all {
        return true;
    }
    // SAFETY: `sift_proj_preds_decidable` is pure Rust in `agg_exec_f2_ffi`.
    unsafe { !sift_proj_preds_decidable(preds, npreds, row) }
}

pub(super) unsafe fn stream_close(p: &mut CPartStream, err: *mut SiftErrBuf) {
    if p.cur.is_null() {
        return;
    }
    // SAFETY: reads cursor counters before closing.
    unsafe { sift_proj_cursor_stats(p.cur.cast(), &mut p.skipped, &mut p.read) };
    // SAFETY: guarded cursor close hook.
    unsafe { sift_r3_pg_sort_cursor_close(p.cur, err) };
    p.cur = ptr::null_mut();
}

/// Step one `PartStream` (called from C trampoline `sift_r3_pg_sort_part_next_cb` and from `drain_parts_topk`).
///
/// # Safety
/// `p_ptr`, `tid_out`, and `row_out` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_sort_part_next(
    p_ptr: *mut c_void,
    tid_out: *mut u64,
    row_out: *mut *const CSiftCell,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: bool = (|| -> bool {
        // SAFETY: `p_ptr` points to a live `CPartStream`.
        let p = unsafe { &mut *p_ptr.cast::<CPartStream>() };
        while !p.cur.is_null() {
            let mut tid = 0u64;
            // SAFETY: guarded cursor step fills `p.row` and `tid`.
            let got =
                unsafe { sift_r3_pg_sort_cursor_step(p.cur, p.pps, p.ncols, p.row, &mut tid, err) };
            if err_failed(err) || !got {
                break;
            }
            // SAFETY: `sift_proj_row_verdict` is pure Rust in `agg_exec_f2_ffi`.
            let v = unsafe { sift_proj_row_verdict(p.first, p.preds, p.npreds, p.row) };
            if v == SRV_END {
                break;
            }
            // SAFETY: guarded dead check.
            let dead = unsafe { sift_r3_pg_sort_row_dead(p.dead, tid, err) };
            if err_failed(err) {
                break;
            }
            if dead {
                continue;
            }
            if v == SRV_TAKE {
                // SAFETY: pure decidability check.
                let quals = unsafe { needs_vet(p.vet_all, p.preds, p.npreds, p.row) };
                let kept = if !(quals || p.heap_vis) {
                    true
                } else {
                    // SAFETY: guarded vet callback.
                    unsafe { sift_r3_pg_sort_call_vet(p.vet, p.vet_arg, p.guard, tid, quals, err) }
                };
                if err_failed(err) {
                    break;
                }
                if kept {
                    // SAFETY: output pointers valid.
                    unsafe {
                        *tid_out = tid;
                        *row_out = p.row;
                    }
                    return true;
                }
            }
        }
        // SAFETY: closes cursor and records stats.
        unsafe { stream_close(p, err) };
        false
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Callback for `sift_agg_host_scan_rest` feeding unserved rows into `s.rest`.
///
/// # Safety
/// `arg` must point to a live `SiftAggSortScan` and `row` to `ncols` cells.
pub unsafe extern "C" fn sift_r3_rs_sort_rest_row(
    arg: *mut c_void,
    tid: u64,
    row: *const CSiftCell,
) {
    // SAFETY: `arg` points to a live `SiftAggSortScan`.
    let s = unsafe { &mut *arg.cast::<SiftAggSortScan>() };
    // SAFETY: pure decidability check.
    let quals = unsafe { needs_vet(s.vet_rest, s.preds, s.npreds, row) };
    if quals || !s.hv.heap.is_null() {
        let mut eb = SiftErrBuf::uninit_header();
        // SAFETY: guarded vet callback.
        let ok = unsafe {
            sift_r3_pg_sort_call_vet(
                s.vet,
                s.vet_arg,
                ptr::null_mut(),
                tid,
                quals,
                eb.as_mut_ptr(),
            )
        };
        if eb.status != SiftStatus::Ok as u32 || !ok {
            if eb.status != SiftStatus::Ok as u32 {
                s.rest_over = true;
            }
            return;
        }
    }
    // SAFETY: `s.rest` is a valid `SiftProjTopK`.
    let added = unsafe { sift_proj_topk_add(s.rest, tid, row, false) };
    if !added {
        s.rest_over = true;
    }
    s.nrest_rows += 1;
}

unsafe fn query_with_preds(hv: &CProjHostView, rq: &CSiftAggProjQuery) -> CSiftAggProjQuery {
    let mut q = *rq;
    q.npred = 0;
    for k in 0..hv.npreds.max(0) as usize {
        // SAFETY: `k < hv.npreds`.
        let pred = unsafe { hv.preds.add(k) };
        // SAFETY: `sift_agg_proj_query_pred` is pure Rust.
        q.pred[q.npred as usize] = unsafe { sift_agg_proj_query_pred(pred) };
        q.npred += 1;
        // SAFETY: `pred` is valid.
        let leaf = unsafe { (*pred).leaf };
        let mut seen = false;
        for i in 0..q.nread.max(0) as usize {
            if q.read[i] == leaf {
                seen = true;
                break;
            }
        }
        if !seen && (q.nread as usize) < q.read.len() {
            q.read[q.nread as usize] = leaf;
            q.nread += 1;
        }
    }
    q
}

unsafe fn compute_first_key_bounds(
    first_kind: u32,
    spec: &CSiftProjSpec,
    preds: *const CSiftProjPred,
    npreds: c_int,
) -> Option<(i64, i64)> {
    if first_kind != SIFT_CELL_INT || npreds <= 0 || preds.is_null() {
        return None;
    }
    let mut vals_storage: Vec<Vec<i64>> = Vec::new();
    let mut meta: Vec<(i32, u32)> = Vec::new();
    let lead_leaf = i32::from(spec.key[0].leaf);
    for i in 0..npreds as usize {
        // SAFETY: `i < npreds`.
        let p = unsafe { &*preds.add(i) };
        if i32::from(p.leaf) != lead_leaf
            || p.kind != SIFT_CELL_INT
            || p.nvals < 1
            || p.vals.is_null()
        {
            continue;
        }
        // SAFETY: `p.vals` has `p.nvals` entries.
        let raw = unsafe { slice::from_raw_parts(p.vals, p.nvals as usize) };
        let mut vs = Vec::with_capacity(raw.len());
        for c in raw {
            vs.push(c.i);
        }
        vals_storage.push(vs);
        meta.push((i32::from(p.leaf), u32::from(p.op)));
    }
    let adapted: Vec<FirstKeyIntPred<'_>> = meta
        .iter()
        .zip(vals_storage.iter())
        .map(|(&(leaf, op), vs)| FirstKeyIntPred {
            leaf,
            op,
            vals: vs.as_slice(),
        })
        .collect();
    first_key_bounds(lead_leaf, &adapted)
}

#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn init_stream(
    s: &mut SiftAggSortScan,
    p: &mut CPartStream,
    read: *mut c_void,
    dead: *mut c_void,
    guard: *mut c_void,
    preds: *const CSiftProjPred,
    row: *mut CSiftCell,
    stale: bool,
    first_kind: u32,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `s.sv.spec` is valid.
    let spec = unsafe { &*s.sv.spec };
    let mut stream_preds = preds;
    let mut npreds = s.hv.npreds;
    if stale && npreds > 0 {
        // SAFETY: allocate key-only predicates in current context.
        let kp = unsafe {
            host_alloc_in(
                ptr::null_mut(),
                (npreds as usize) * size_of::<CSiftProjPred>(),
                8,
                false,
            )
        }
        .cast::<CSiftProjPred>();
        if !kp.is_null() {
            let mut nk = 0usize;
            for k in 0..npreds as usize {
                // SAFETY: `k < npreds`.
                let pr = unsafe { *preds.add(k) };
                for j in 0..spec.nkeys.max(0) as usize {
                    if pr.leaf == spec.key[j].leaf {
                        // SAFETY: `nk < npreds`.
                        unsafe { *kp.add(nk) = pr };
                        nk += 1;
                        break;
                    }
                }
            }
            stream_preds = kp;
            npreds = nk as c_int;
        }
    }
    let mut seeked = false;
    // SAFETY: guarded cursor open + seek hook.
    let cur = unsafe {
        sift_r3_pg_sort_cursor_on_seek(
            read,
            s.pps,
            s.sv.spec,
            preds,
            s.hv.npreds,
            s.seek_cx,
            &mut seeked,
            err,
        )
    };
    if err_failed(err) {
        return;
    }
    if seeked {
        s.nseeked += 1;
    }
    *p = CPartStream {
        dead,
        guard,
        vet_all: s.vet_all || (stale && s.hv.npreds > 0),
        cur,
        pps: s.pps,
        first: &s.first,
        preds: stream_preds,
        npreds,
        ncols: s.hv.store_ncols,
        row,
        vet: s.vet,
        vet_arg: s.vet_arg,
        heap_vis: !s.hv.heap.is_null(),
        stale,
        skipped: 0,
        read: 0,
    };
    if s.backward {
        // SAFETY: cursor is live.
        unsafe { sift_proj_cursor_reverse(cur.cast()) };
    }
    // SAFETY: configures cursor columns & progressive fetch.
    unsafe {
        sift_proj_cursor_columns(cur.cast(), s.want);
        sift_proj_cursor_progressive(cur);
    }
    // SAFETY: pure leading integer key bounds extraction.
    let bounds = unsafe { compute_first_key_bounds(first_kind, spec, preds, s.hv.npreds) };
    if let Some((lo, hi)) = bounds {
        // SAFETY: sets cursor key window.
        unsafe { sift_proj_cursor_window(cur.cast(), lo, hi) };
    }
}

use super::proj_sort_open::open_streams;
use crate::r3_f2as_ffi::{err_failed, err_status, finish_out, sift_host_pg_mcxt_delete};
use sift_abi::{SiftErrBuf, SiftStatus};

/// Rust worker behind `sift_agg_proj_sort_begin`.
///
/// # Safety
/// `h`, `rq`, and `cx` must be valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_sort_begin(
    h: *const c_void,
    rq: *const CSiftAggProjQuery,
    vet: SiftAggSortVetFn,
    vet_arg: *mut c_void,
    vet_all: bool,
    cx: *mut HostMemCtx,
    out: *mut *mut SiftAggSortScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let _res: *mut SiftAggSortScan = (|| -> *mut SiftAggSortScan {
        if h.is_null() || rq.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: creates scan memory context.
        let scan_cx =
            unsafe { sift_r3_pg_mcxt_create(cx, c"sift projection streams".as_ptr(), err) };
        if err_failed(err) || scan_cx.is_null() {
            return ptr::null_mut();
        }
        // SAFETY: switches into `scan_cx`.
        let old = unsafe { sift_r3_pg_mcxt_switch(scan_cx) };
        // SAFETY: allocates zeroed `SiftAggSortScan` in `scan_cx`.
        let s_ptr =
            unsafe { host_alloc_in(ptr::null_mut(), size_of::<SiftAggSortScan>(), 8, true) }
                .cast::<SiftAggSortScan>();
        if s_ptr.is_null() {
            // SAFETY: cleans up on OOM.
            unsafe {
                sift_r3_pg_mcxt_switch(old);
                sift_host_pg_mcxt_delete(scan_cx, err);
            }
            return ptr::null_mut();
        }
        // SAFETY: `s_ptr` is newly allocated and valid.
        let s = unsafe { &mut *s_ptr };
        s.h = h;
        // SAFETY: reads `SiftAggProjHost` fields.
        unsafe { sift_r3_pg_sort_host_view(h, &mut s.hv) };
        // SAFETY: `rq` is valid.
        let q = unsafe { query_with_preds(&s.hv, &*rq) };
        let mut ch = CSiftAggProjChoice::default();
        // SAFETY: opens `SiftAggProjCtx` and chooses candidate projection.
        let opened = unsafe {
            sift_r3_pg_sort_ctx_alloc_open(
                h,
                &q,
                &mut s.ctx_storage,
                &mut s.cv,
                &mut ch,
                &mut s.src_ptr,
                &mut s.sv,
                err,
            )
        };
        if err_failed(err) || !opened || ch.cand < 0 {
            // SAFETY: cleans up `scan_cx`.
            unsafe {
                sift_r3_pg_mcxt_switch(old);
                sift_host_pg_mcxt_delete(scan_cx, err);
            }
            return ptr::null_mut();
        }
        if q.norder > 0 {
            // SAFETY: pure sort-use check.
            let use_s = unsafe { sift_agg_sort_use(s.sv.spec, &q) };
            if !use_s.order {
                // SAFETY: ends scan and cleans up `scan_cx`.
                unsafe {
                    sift_r3_rs_proj_sort_end(s_ptr, err);
                    sift_r3_pg_mcxt_switch(old);
                    sift_host_pg_mcxt_delete(scan_cx, err);
                }
                return ptr::null_mut();
            }
        }
        s.preds = s.hv.preds;
        s.npreds = s.hv.npreds;
        s.vet = vet;
        s.vet_arg = vet_arg;
        s.vet_all = vet_all;
        s.vet_rest = vet_all || s.hv.derived_has_pred;
        // SAFETY: opens streams / drains Top-K.
        let ok = unsafe { open_streams(s, &q, err) };
        if ok && !err_failed(err) {
            if !s.hv.derived.is_null() {
                // SAFETY: updates pgstat index scan counter.
                unsafe { sift_r3_pg_count_index_scan(s.hv.derived) };
            }
            // SAFETY: restores caller context.
            unsafe { sift_r3_pg_mcxt_switch(old) };
            return s_ptr;
        }
        // SAFETY: cleans up on fallback or error.
        unsafe {
            sift_r3_rs_proj_sort_end(s_ptr, err);
            sift_r3_pg_mcxt_switch(old);
            sift_host_pg_mcxt_delete(scan_cx, err);
        }
        ptr::null_mut()
    })();
    // SAFETY: caller provides a valid writable `out` pointer (or null).
    unsafe { finish_out(out, err, _res) }
}

/// Fetches the next sorted row (`sift_agg_proj_sort_next`).
///
/// # Safety
/// `s`, `tid`, and `row` must be valid pointers.
pub(crate) unsafe fn sift_agg_proj_sort_next(
    s: *mut SiftAggSortScan,
    tid: *mut u64,
    row: *mut *const CSiftCell,
) -> bool {
    if s.is_null() {
        return false;
    }
    // SAFETY: delegates to `sift_proj_merge_next` (control-flow-inverted via C callback).
    unsafe { sift_proj_merge_next((*s).merge, tid, row) }
}

/// Returns the `SiftVisF2Guard *` of the base part of the last row (`sift_agg_proj_sort_guard`).
///
/// # Safety
/// `s` must be a valid `SiftAggSortScan`.
pub(crate) unsafe fn sift_agg_proj_sort_guard(s: *const SiftAggSortScan) -> *mut c_void {
    if s.is_null() {
        return ptr::null_mut();
    }
    // SAFETY: `s` is valid.
    let scan = unsafe { &*s };
    // SAFETY: pure merge source query.
    let src = unsafe { sift_proj_merge_source(scan.merge) }.cast::<CPartStream>();
    if !scan.streams.is_null() && scan.nstreams > 0 {
        let base = scan.streams.cast_const();
        // SAFETY: computes end pointer of `streams`.
        let end = unsafe { base.add(scan.nstreams as usize) };
        if src.cast_const() >= base && src.cast_const() < end {
            // SAFETY: `src` is a valid element of `scan.streams`.
            return unsafe { (*src).guard };
        }
    }
    ptr::null_mut()
}

/// Returns whether the cells of the last row are current (`sift_agg_proj_sort_cells_current`).
///
/// # Safety
/// `s` must be a valid `SiftAggSortScan`.
pub(crate) unsafe fn sift_agg_proj_sort_cells_current(s: *const SiftAggSortScan) -> bool {
    if s.is_null() {
        return true;
    }
    // SAFETY: `s` is valid.
    let scan = unsafe { &*s };
    // SAFETY: pure merge source query.
    let src = unsafe { sift_proj_merge_source(scan.merge) };
    if src == scan.rest.cast::<c_void>() {
        // SAFETY: pure Top-K stale query.
        return unsafe { !sift_proj_topk_stale(scan.rest) };
    }
    let p = src.cast::<CPartStream>();
    if scan.streams.is_null() || scan.nstreams <= 0 {
        return true;
    }
    let base = scan.streams.cast_const();
    // SAFETY: computes end pointer of `streams`.
    let end = unsafe { base.add(scan.nstreams as usize) };
    if p.cast_const() < base || p.cast_const() >= end {
        return true;
    }
    // SAFETY: `p` is within `scan.streams`.
    unsafe { !(*p).stale }
}

/// Returns the chosen projection name (`sift_agg_proj_sort_name`).
///
/// # Safety
/// `s` must be a valid `SiftAggSortScan`.
pub(crate) unsafe fn sift_agg_proj_sort_name(s: *const SiftAggSortScan) -> *const c_char {
    if s.is_null() {
        return ptr::null();
    }
    // SAFETY: `s` is valid.
    unsafe { (*s).sv.name }
}

/// Returns scan statistics for EXPLAIN (`sift_agg_proj_sort_stats`).
///
/// # Safety
/// `s` must be a valid `SiftAggSortScan`.
pub(crate) unsafe fn sift_agg_proj_sort_stats(s: *const SiftAggSortScan) -> CSiftAggSortStats {
    if s.is_null() {
        return CSiftAggSortStats::default();
    }
    // SAFETY: `s` is valid.
    let scan = unsafe { &*s };
    let mut st = CSiftAggSortStats {
        nparts: scan.nparts,
        nseeked: scan.nseeked,
        nbase: scan.nbase,
        nrest_rows: scan.nrest_rows,
        granules_skipped: scan.granules_skipped,
        granules_read: scan.granules_read,
    };
    for i in 0..scan.nstreams.max(0) as usize {
        // SAFETY: `i < scan.nstreams`.
        let p = unsafe { &*scan.streams.add(i) };
        let mut skipped = p.skipped;
        let mut read = p.read;
        if !p.cur.is_null() {
            // SAFETY: reads live cursor stats.
            unsafe { sift_proj_cursor_stats(p.cur.cast(), &mut skipped, &mut read) };
        }
        st.granules_skipped += skipped;
        st.granules_read += read;
    }
    st
}

/// Rust worker behind `sift_agg_proj_sort_end`.
///
/// # Safety
/// `s` must be null or a valid `SiftAggSortScan`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_r3_rs_proj_sort_end(
    s: *mut SiftAggSortScan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    (|| {
        if s.is_null() {
            return;
        }
        // SAFETY: `s` is valid.
        let scan = unsafe { &mut *s };
        for i in 0..scan.nstreams.max(0) as usize {
            // SAFETY: `i < scan.nstreams`.
            let p = unsafe { &mut *scan.streams.add(i) };
            // SAFETY: closes cursor safely.
            unsafe { stream_close(p, err) };
        }
        if !scan.merge.is_null() {
            // SAFETY: frees merge state.
            unsafe { sift_proj_merge_free(scan.merge) };
        }
        if !scan.rest.is_null() {
            // SAFETY: frees Top-K state.
            unsafe { sift_proj_topk_free(scan.rest) };
        }
        // SAFETY: frees `s`.
        unsafe { host_free_ptr(s.cast::<c_void>()) };
    })();
    err_status(err)
}
