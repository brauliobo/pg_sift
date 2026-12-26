//! Projection Top-K drain and K-way merge stream opening (`src/col/f2/agg/proj/sort_exec.c`),
//! plus complete Rust cutover of `sort_plan.c` and `sort_plan_exec.c`.

pub(crate) mod exec_node;
pub(crate) mod plan;
pub(crate) mod plan_compile;

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_f2_agg::proj::{DrainPartCandidate, rest_leaves_union, sort_drain_candidates};

use crate::agg_core::exec::f2_proj::{
    CSiftAggProjQuery, CSiftCell, CSiftPartDesc, CSiftProjConst, CSiftProjLink, CSiftProjPred,
    SIFT_PROJ_MAX_COLS, SPS_BASE,
};
use crate::f2_source::proj_sort_exec::{
    CPartStream, SAGG_P_MAX, SIFT_MEM_INIT_BLOCK, SIFT_PART_FLAG_HAS_TIME0,
    SIFT_PART_FLAG_HAS_TIME1, SPW_COL_DELTA, SiftAggSortScan, init_stream,
    sift_r3_rs_sort_part_next, sift_r3_rs_sort_rest_row, stream_close,
};
use crate::f2e_f2agg_ffi::proj_merge::CSiftProjStream;
use crate::f2e_f2agg_ffi::{PG_MAX_ALLOC_SIZE, host_alloc_in};

use crate::c_host::sift_host_check_interrupts;
use crate::f2::agg::compat::f2_source::proj_sort_exec::ext::*;
use crate::f2_source::{err_failed, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use sift_abi::SiftErrBuf;

#[inline]
const fn part_has_time(d: &CSiftPartDesc, slot: i32) -> bool {
    let flag = if slot == 0 {
        SIFT_PART_FLAG_HAS_TIME0 as u16
    } else {
        SIFT_PART_FLAG_HAS_TIME1 as u16
    };
    (d.flags & flag) != 0 && d.time_min[slot as usize] <= d.time_max[slot as usize]
}

/// Allocates a typed array of `n` elements in `cx` via `host_alloc_in`.
///
/// # Safety
/// Caller must pass a valid host memory context (or null for `CurrentMemoryContext`).
#[inline]
pub(crate) unsafe fn alloc_host_array<T>(
    cx: *mut HostMemCtx,
    n: usize,
    align: usize,
    zero: bool,
) -> *mut T {
    // SAFETY: delegates to `host_alloc_in` with byte size `n * size_of::<T>()`.
    unsafe { host_alloc_in(cx, n * size_of::<T>(), align, zero) }.cast::<T>()
}

#[inline]
unsafe fn alloc_row_buf(store_ncols: c_int) -> *mut CSiftCell {
    // SAFETY: allocates row buffer in current host memory context.
    unsafe { alloc_host_array(ptr::null_mut(), store_ncols.max(1) as usize, 8, false) }
}

/// Advances `l` to the next non-zero `proj_gen` link matching `src_gen`.
///
/// # Safety
/// `l` and `links_end` must bound a valid `CSiftProjLink` array.
#[inline]
unsafe fn next_proj_gen(
    l: &mut *const CSiftProjLink,
    links_end: *const CSiftProjLink,
    src_gen: u64,
) -> Option<u64> {
    while !(*l).is_null() && *l < links_end {
        // SAFETY: `*l < links_end`.
        let lr = unsafe { &**l };
        if lr.src_gen != src_gen {
            return None;
        }
        // SAFETY: advances within `links_end`.
        *l = unsafe { (*l).add(1) };
        if lr.proj_gen != 0 {
            return Some(lr.proj_gen);
        }
    }
    None
}

/// Scans unserved base parts into `s.rest` Top-K heap.
///
/// # Safety
/// `s`, `skip`, `leaves`, and `err` must be valid for the scan.
unsafe fn scan_rest_into_topk(
    s: &mut SiftAggSortScan,
    skip: *const u64,
    nskip: c_int,
    leaves: &[c_int],
    nleaves: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: scans unserved base parts into `s.rest`.
    let rest_ok = unsafe {
        sift_r3_pg_sort_scan_rest(
            s.h,
            s.cv.plan,
            skip,
            nskip,
            leaves.as_ptr(),
            nleaves,
            sift_r3_rs_sort_rest_row,
            ptr::from_mut(s).cast::<c_void>(),
            err,
        )
    };
    !err_failed(err) && rest_ok && !s.rest_over
}

unsafe fn drain_parts_topk(
    s: &mut SiftAggSortScan,
    q: &CSiftAggProjQuery,
    preds: &[*const CSiftProjPred],
    nproj: u64,
    first_kind: u32,
    err: *mut SiftErrBuf,
) -> bool {
    if q.limit == 0 {
        s.nparts = nproj as c_int;
        return true;
    }
    let time_slot = if q.norder > 0 {
        let leaf1 = q.order[0].leaf + 1;
        if s.hv.time_cols[0] == leaf1 {
            0
        } else if s.hv.time_cols[1] == leaf1 {
            1
        } else {
            -1
        }
    } else {
        -1
    };
    let nbase = s.cv.nbase.max(0) as usize;
    let mut order: Vec<i32> = Vec::with_capacity(nbase);
    if time_slot >= 0 {
        let mut cands: Vec<DrainPartCandidate> = Vec::with_capacity(nbase);
        for i in 0..nbase {
            // SAFETY: `i < nbase`.
            let srv = unsafe { (*s.sv.serve.add(i)).serve };
            if srv != SPS_BASE {
                // SAFETY: `i < nbase`.
                let d = unsafe { &*s.cv.base_parts.add(i) };
                let ht = part_has_time(d, time_slot);
                cands.push(DrainPartCandidate {
                    base_idx: i as i32,
                    has_time: ht,
                    time_min: d.time_min[time_slot as usize],
                    time_max: d.time_max[time_slot as usize],
                });
            }
        }
        sort_drain_candidates(&mut cands, q.order[0].desc);
        for c in cands {
            order.push(c.base_idx);
        }
    } else {
        for i in 0..nbase {
            // SAFETY: `i < nbase`.
            if unsafe { (*s.sv.serve.add(i)).serve } != SPS_BASE {
                order.push(i as i32);
            }
        }
    }
    // SAFETY: gets current context by switching to null? Use create with null parent (CurrentMemoryContext).
    let part_cx =
        unsafe { sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj drain".as_ptr(), err) };
    if err_failed(err) || part_cx.is_null() {
        return false;
    }
    // SAFETY: allocates row buffer in current context.
    let row_buf = unsafe { alloc_row_buf(s.hv.store_ncols) };
    if row_buf.is_null() {
        // SAFETY: cleans up context.
        unsafe { sift_host_pg_mcxt_delete(part_cx, err) };
        return false;
    }
    // SAFETY: `s.sv.parts` is valid.
    let parts_ref = unsafe { &*s.sv.parts };
    // SAFETY: `parts_ref.links` has `parts_ref.nlinks` entries.
    let links_end = unsafe { parts_ref.links.add(parts_ref.nlinks.max(0) as usize) };

    for &i in &order {
        // SAFETY: guarded interrupt check.
        unsafe { sift_host_check_interrupts(err) };
        if err_failed(err) {
            // SAFETY: cleans up context.
            unsafe { sift_host_pg_mcxt_delete(part_cx, err) };
            return false;
        }
        // SAFETY: `i < nbase`.
        let base_desc = unsafe { &*s.cv.base_parts.add(i as usize) };
        let src_gen = base_desc.part_gen;
        // SAFETY: `sift_proj_link_of` is pure binary search over links.
        let l0 = unsafe { sift_proj_link_of(s.sv.parts.cast(), src_gen) }.cast::<CSiftProjLink>();
        let mut nlinks = 0i32;
        let mut lp = l0;
        while !lp.is_null() && lp < links_end {
            // SAFETY: `lp < links_end`.
            let lr = unsafe { &*lp };
            if lr.src_gen != src_gen {
                break;
            }
            if lr.proj_gen != 0 {
                nlinks += 1;
            }
            // SAFETY: advances within `links_end`.
            lp = unsafe { lp.add(1) };
        }
        if nlinks == 0 {
            continue;
        }
        s.nparts += nlinks;
        if time_slot >= 0 && part_has_time(base_desc, time_slot) {
            // SAFETY: reads worst Top-K cell if full.
            let worst = unsafe { sift_proj_topk_worst(s.rest) };
            if !worst.is_null() {
                // SAFETY: `q.order[0].leaf` indexes `worst`.
                let wc = unsafe { &*worst.add(q.order[0].leaf as usize) };
                if !wc.isnull && (!q.order[0].nulls_first || q.order[0].notnull) {
                    let w = wc.i;
                    let skip = if q.order[0].desc {
                        base_desc.time_max[time_slot as usize] < w
                    } else {
                        base_desc.time_min[time_slot as usize] > w
                    };
                    if skip {
                        continue;
                    }
                }
            }
        }
        // SAFETY: switches into reusable per-part context.
        let scan_cx = unsafe { sift_r3_pg_mcxt_switch(part_cx) };
        // SAFETY: `i < nbase`.
        let srv = unsafe { *s.sv.serve.add(i as usize) };
        let mut guard: *mut c_void = ptr::null_mut();
        // SAFETY: guarded PartDead construction.
        let dead = unsafe {
            sift_r3_pg_sort_part_dead_new(s.ctx_storage, i, srv.serve, l0, &mut guard, err)
        };
        if err_failed(err) {
            // SAFETY: restores context and deletes scratch context.
            unsafe {
                sift_r3_pg_mcxt_switch(scan_cx);
                sift_host_pg_mcxt_delete(part_cx, err);
            }
            return false;
        }
        let mut l = l0;
        // SAFETY: iterates projection links for `src_gen`.
        while let Some(proj_gen) = unsafe { next_proj_gen(&mut l, links_end, src_gen) } {
            // SAFETY: guarded projection part reader open.
            let read = unsafe { sift_r3_pg_sort_open_read(s.src_ptr, proj_gen, err) };
            if err_failed(err) {
                // SAFETY: restores context.
                unsafe {
                    sift_r3_pg_mcxt_switch(scan_cx);
                    sift_host_pg_mcxt_delete(part_cx, err);
                }
                return false;
            }
            for &pr in preds {
                let mut ps = CPartStream {
                    dead: ptr::null_mut(),
                    guard: ptr::null_mut(),
                    vet_all: false,
                    cur: ptr::null_mut(),
                    pps: ptr::null(),
                    first: ptr::null(),
                    preds: ptr::null(),
                    npreds: 0,
                    ncols: 0,
                    row: ptr::null_mut(),
                    vet: None,
                    vet_arg: ptr::null_mut(),
                    heap_vis: false,
                    stale: false,
                    skipped: 0,
                    read: 0,
                };
                // SAFETY: initializes stream in `part_cx`.
                unsafe {
                    init_stream(
                        s,
                        &mut ps,
                        read,
                        dead,
                        guard,
                        pr,
                        row_buf,
                        srv.why == SPW_COL_DELTA,
                        first_kind,
                        err,
                    );
                }
                if err_failed(err) {
                    // SAFETY: restores context.
                    unsafe {
                        stream_close(&mut ps, err);
                        sift_r3_pg_mcxt_switch(scan_cx);
                        sift_host_pg_mcxt_delete(part_cx, err);
                    }
                    return false;
                }
                loop {
                    let mut tid = 0u64;
                    let mut row: *const CSiftCell = ptr::null();
                    // SAFETY: advances local `PartStream`.
                    let mut got = false;
                    // SAFETY: caller guarantees valid C-ABI pointers and bounds.
                    let _ = unsafe {
                        sift_r3_rs_sort_part_next(
                            ptr::addr_of_mut!(ps).cast::<c_void>(),
                            &mut tid,
                            &mut row,
                            &mut got,
                            err,
                        )
                    };
                    if err_failed(err) {
                        // SAFETY: cleans up.
                        unsafe {
                            stream_close(&mut ps, err);
                            sift_r3_pg_mcxt_switch(scan_cx);
                            sift_host_pg_mcxt_delete(part_cx, err);
                        }
                        return false;
                    }
                    if !got {
                        break;
                    }
                    // SAFETY: checks if Top-K still accepts this sorted row.
                    if unsafe { !sift_proj_topk_accepts(s.rest, tid, row) } {
                        break;
                    }
                    // SAFETY: inserts into Top-K.
                    if unsafe { !sift_proj_topk_add(s.rest, tid, row, ps.stale) } {
                        // SAFETY: cleans up on work_mem overflow.
                        unsafe {
                            stream_close(&mut ps, err);
                            sift_r3_pg_mcxt_switch(scan_cx);
                            sift_host_pg_mcxt_delete(part_cx, err);
                        }
                        return false;
                    }
                }
                // SAFETY: ensures cursor is closed and stats recorded.
                unsafe { stream_close(&mut ps, err) };
                s.granules_skipped += ps.skipped;
                s.granules_read += ps.read;
            }
        }
        // SAFETY: restores `scan_cx` and resets `part_cx`.
        unsafe {
            sift_r3_pg_mcxt_switch(scan_cx);
            sift_host_pg_mcxt_reset(part_cx, err);
        }
        if err_failed(err) {
            // SAFETY: cleans up `part_cx`.
            unsafe { sift_host_pg_mcxt_delete(part_cx, err) };
            return false;
        }
    }
    // SAFETY: deletes reusable `part_cx`.
    unsafe { sift_host_pg_mcxt_delete(part_cx, err) };
    true
}

unsafe fn open_part_streams(
    s: &mut SiftAggSortScan,
    i: i32,
    streams: &[*const CSiftProjPred],
    first_kind: u32,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: `i < s.cv.nbase`.
    let src_gen = unsafe { (*s.cv.base_parts.add(i as usize)).part_gen };
    // SAFETY: `s.sv.parts` is valid.
    let parts_ref = unsafe { &*s.sv.parts };
    // SAFETY: `parts_ref.links` has `nlinks` entries.
    let links_end = unsafe { parts_ref.links.add(parts_ref.nlinks.max(0) as usize) };
    // SAFETY: binary search over links.
    let l0 = unsafe { sift_proj_link_of(s.sv.parts.cast(), src_gen) }.cast::<CSiftProjLink>();
    // SAFETY: `i < s.cv.nbase`.
    let srv = unsafe { *s.sv.serve.add(i as usize) };
    let mut guard: *mut c_void = ptr::null_mut();
    // SAFETY: guarded `PartDead` construction.
    let dead =
        unsafe { sift_r3_pg_sort_part_dead_new(s.ctx_storage, i, srv.serve, l0, &mut guard, err) };
    if err_failed(err) {
        return false;
    }
    let mut l = l0;
    // SAFETY: iterates projection links for `src_gen`.
    while let Some(proj_gen) = unsafe { next_proj_gen(&mut l, links_end, src_gen) } {
        // SAFETY: guarded projection part reader open.
        let read = unsafe { sift_r3_pg_sort_open_read(s.src_ptr, proj_gen, err) };
        if err_failed(err) {
            return false;
        }
        s.nparts += 1;
        for &pr in streams {
            // SAFETY: phase stat hook.
            unsafe { sift_r3_pg_phase_open_stream() };
            let idx = s.nstreams as usize;
            s.nstreams += 1;
            // SAFETY: allocates row buffer for stream.
            let row = unsafe { alloc_row_buf(s.hv.store_ncols) };
            if row.is_null() {
                return false;
            }
            // SAFETY: `idx` is within `s.streams`.
            let p_ptr = unsafe { s.streams.add(idx) };
            // SAFETY: initializes stream.
            unsafe {
                init_stream(
                    s,
                    &mut *p_ptr,
                    read,
                    dead,
                    guard,
                    pr,
                    row,
                    srv.why == SPW_COL_DELTA,
                    first_kind,
                    err,
                );
            }
            if err_failed(err) {
                return false;
            }
            // SAFETY: registers stream in K-way merge.
            unsafe {
                sift_proj_merge_add(
                    s.merge,
                    CSiftProjStream {
                        next: Some(sift_r3_pg_sort_part_next_cb),
                        arg: p_ptr.cast::<c_void>(),
                    },
                );
            }
            // SAFETY: updates memory budget tracking.
            let delta = unsafe { sift_r3_pg_mcxt_child_delta(&mut s.last_child) };
            s.child_bytes += delta;
            // SAFETY: checks work_mem / 2 ceiling.
            let cur_bytes = unsafe { sift_r3_pg_mcxt_alloc_bytes(false) };
            // SAFETY: reads `work_mem / 2`.
            let limit_bytes = unsafe { sift_r3_pg_mem_work_half() };
            if s.child_bytes + cur_bytes > limit_bytes {
                return false;
            }
        }
    }
    true
}

pub(crate) unsafe fn open_streams(
    s: &mut SiftAggSortScan,
    q: &CSiftAggProjQuery,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: phase visit counter.
    unsafe { sift_r3_pg_phase_open_streams() };
    // SAFETY: `s.sv.spec` is valid.
    let spec = unsafe { &*s.sv.spec };
    // SAFETY: pure Rust sort-use check.
    let use_s = unsafe { sift_agg_sort_use(s.sv.spec, q) };
    // SAFETY: pure Rust IN-seek predicate index check.
    let in_idx = unsafe { sift_agg_in_seek_pred_index(s.sv.spec, &use_s, s.hv.preds, s.hv.npreds) };
    let mut leaves = [0i32; 2 * SIFT_PROJ_MAX_COLS + SAGG_P_MAX];
    let key_leaves: Vec<i16> = (0..spec.nkeys.max(0) as usize)
        .map(|k| spec.key[k].leaf)
        .collect();
    let nleaves = rest_leaves_union(
        &q.read[..q.nread.max(0) as usize],
        &key_leaves,
        q.norder.max(0) as usize,
        &mut leaves,
    ) as c_int;
    let mut nskip = 0i32;
    // SAFETY: guarded served-generations list builder.
    let skip = unsafe { sift_r3_pg_sort_served_gens(s.ctx_storage, s.src_ptr, &mut nskip, err) };
    if err_failed(err) {
        return false;
    }
    // SAFETY: reads memory budget.
    let limit_bytes = unsafe { sift_r3_pg_mem_work_half() };
    // SAFETY: reads recursive allocated bytes.
    let held = unsafe { sift_r3_pg_mcxt_alloc_bytes(true) };
    let mut budget = limit_bytes.saturating_sub(held);
    let per_stream = SIFT_MEM_INIT_BLOCK
        + size_of::<CPartStream>()
        + (s.hv.store_ncols.max(0) as usize) * size_of::<CSiftCell>()
        + size_of::<CSiftProjStream>()
        + size_of::<u64>()
        + size_of::<*const CSiftCell>();
    if budget == 0 && q.limit < 0 {
        return false;
    }
    // SAFETY: snapshots child memory context list.
    let _ = unsafe { sift_r3_pg_mcxt_child_delta(&mut s.last_child) };
    // SAFETY: reads non-recursive allocated bytes.
    let own_held = unsafe { sift_r3_pg_mcxt_alloc_bytes(false) };
    s.child_bytes = held.saturating_sub(own_held);

    let mut nproj = 0u64;
    // SAFETY: `s.sv.parts` is valid.
    let parts_ref = unsafe { &*s.sv.parts };
    // SAFETY: `parts_ref.links` has `nlinks` entries.
    let links_end = unsafe { parts_ref.links.add(parts_ref.nlinks.max(0) as usize) };
    for i in 0..s.cv.nbase.max(0) as usize {
        // SAFETY: `i < nbase`.
        if unsafe { (*s.sv.serve.add(i)).serve } != SPS_BASE {
            // SAFETY: `i < nbase`.
            let gen_id = unsafe { (*s.cv.base_parts.add(i)).part_gen };
            // SAFETY: pure link lookup.
            let mut l =
                unsafe { sift_proj_link_of(s.sv.parts.cast(), gen_id) }.cast::<CSiftProjLink>();
            while !l.is_null() && l < links_end {
                // SAFETY: `l < links_end`.
                if unsafe { (*l).src_gen } != gen_id {
                    break;
                }
                nproj += 1;
                // SAFETY: advances within `links_end`.
                l = unsafe { l.add(1) };
            }
        }
    }

    let mut nvals = 1i32;
    let mut vals: *mut CSiftProjConst = ptr::null_mut();
    let mut copies = 0u64;
    if in_idx >= 0 {
        // SAFETY: `in_idx < s.hv.npreds`.
        let in_pred = unsafe { s.hv.preds.add(in_idx as usize) };
        // SAFETY: `in_pred` is valid.
        let in_nvals = unsafe { (*in_pred).nvals }.max(0) as u64;
        let bytes = in_nvals.saturating_mul(size_of::<CSiftProjConst>() as u64);
        let in_budget = if budget > 0 { budget } else { limit_bytes } as u64;
        if bytes > (PG_MAX_ALLOC_SIZE as u64).min(in_budget) {
            return false;
        }
        budget = budget.saturating_sub(bytes as usize);
        // SAFETY: allocates distinct IN values buffer.
        vals = unsafe { host_alloc_in(ptr::null_mut(), bytes as usize, 8, false) }
            .cast::<CSiftProjConst>();
        if vals.is_null() {
            return false;
        }
        // SAFETY: pure Rust distinct value extraction.
        nvals = unsafe { sift_agg_in_seek_values(in_pred, vals) };
        copies = (s.hv.npreds.max(0) as u64).saturating_mul(nvals.max(0) as u64);
    }

    let slots = nproj.max(1).saturating_mul(nvals.max(0) as u64);
    let max_streams = (PG_MAX_ALLOC_SIZE / size_of::<CPartStream>()) as u64;
    let max_pred_copies = (PG_MAX_ALLOC_SIZE / size_of::<CSiftProjPred>()) as u64;
    let copies_bytes = copies.saturating_mul(size_of::<CSiftProjPred>() as u64);
    let slots_bytes = slots.saturating_mul(per_stream as u64);
    let drain_topk = q.limit >= 0
        && (budget == 0
            || slots > max_streams
            || slots > (budget / per_stream) as u64
            || copies_bytes > (budget as u64).saturating_sub(slots_bytes));

    if copies > max_pred_copies
        || copies_bytes > (if drain_topk { limit_bytes } else { budget }) as u64
        || (!drain_topk
            && (slots > max_streams
                || slots > (budget / per_stream) as u64
                || copies_bytes > (budget as u64).saturating_sub(slots_bytes)))
    {
        return false;
    }

    let mut preds_vec: Vec<*const CSiftProjPred> = Vec::with_capacity(nvals.max(1) as usize);
    if in_idx < 0 {
        preds_vec.push(s.hv.preds);
    } else {
        // SAFETY: allocates copied predicate arrays for each IN value.
        let pv: *mut CSiftProjPred =
            unsafe { alloc_host_array(ptr::null_mut(), copies as usize, 8, false) };
        if pv.is_null() {
            return false;
        }
        for v in 0..nvals as usize {
            // SAFETY: `v * npreds < copies`.
            let one = unsafe { pv.add(v * s.hv.npreds as usize) };
            // SAFETY: pure Rust predicate rewriter.
            unsafe { sift_agg_in_seek_preds(s.hv.preds, s.hv.npreds, in_idx, vals.add(v), one) };
            preds_vec.push(one);
        }
    }

    // SAFETY: creates scratch seek context.
    s.seek_cx = unsafe { sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj seek".as_ptr(), err) };
    if err_failed(err) || s.seek_cx.is_null() {
        return false;
    }
    let mut nlay = 0i32;
    let mut first_kind = 0u32;
    // SAFETY: builds `SiftProjPartSpec`.
    s.pps = unsafe {
        sift_r3_pg_sort_part_spec_new(
            s.hv.store,
            s.sv.spec,
            s.cv.cols,
            &mut nlay,
            &mut first_kind,
            err,
        )
    };
    if err_failed(err) || s.pps.is_null() {
        return false;
    }
    s.backward = use_s.backward;
    s.order = *spec;
    if use_s.backward {
        for k in 0..s.order.nkeys.max(0) as usize {
            s.order.key[k].desc = !s.order.key[k].desc;
            s.order.key[k].nulls_first = !s.order.key[k].nulls_first;
        }
    }
    s.first = s.order.key[0];
    if use_s.in_merge {
        // SAFETY: pure Rust IN-seek merge order.
        s.order = unsafe { sift_agg_in_seek_order(q) };
    }
    // SAFETY: allocates wanted column bitmap.
    s.want =
        unsafe { host_alloc_in(ptr::null_mut(), nlay.max(1) as usize, 1, true) }.cast::<bool>();
    if s.want.is_null() {
        return false;
    }
    // SAFETY: fills `s.want` from `pps.lay`.
    unsafe { sift_r3_pg_sort_pps_fill_want(s.pps, leaves.as_ptr(), nleaves, s.want) };
    // SAFETY: creates Top-K heap for unserved rest.
    s.rest = unsafe { sift_proj_topk_new(&s.order, s.cv.cols, s.hv.store_ncols, q.limit) };
    s.nbase = s.cv.nbase - nskip;

    if drain_topk {
        // SAFETY: creates single-stream merge for Top-K output.
        s.merge = unsafe { sift_proj_merge_new(&s.order, s.cv.cols, q.limit, 1) };
        // SAFETY: scans unserved base parts into `s.rest`.
        if !unsafe { scan_rest_into_topk(s, skip, nskip, &leaves, nleaves, err) } {
            return false;
        }
        // SAFETY: drains served projection parts into `s.rest`.
        if unsafe { !drain_parts_topk(s, q, &preds_vec, nproj, first_kind, err) } || err_failed(err)
        {
            return false;
        }
        // SAFETY: deletes seek scratch context and connects Top-K stream.
        unsafe {
            sift_host_pg_mcxt_delete(s.seek_cx, err);
            s.seek_cx = ptr::null_mut();
            sift_proj_merge_add(s.merge, sift_proj_topk_stream(s.rest));
        }
        return !err_failed(err);
    }

    // SAFETY: allocates K-way merge stream array.
    s.streams = unsafe { alloc_host_array(ptr::null_mut(), slots.max(1) as usize, 8, false) };
    if s.streams.is_null() {
        return false;
    }
    // SAFETY: creates K-way merge.
    s.merge = unsafe { sift_proj_merge_new(&s.order, s.cv.cols, q.limit, (slots + 1) as c_int) };
    for i in 0..s.cv.nbase.max(0) as usize {
        // SAFETY: `i < nbase`.
        if unsafe { (*s.sv.serve.add(i)).serve } != SPS_BASE {
            // SAFETY: interrupt check.
            unsafe { sift_host_check_interrupts(err) };
            if err_failed(err) {
                return false;
            }
            // SAFETY: opens projection part streams for base part `i`.
            if unsafe { !open_part_streams(s, i as i32, &preds_vec, first_kind, err) }
                || err_failed(err)
            {
                return false;
            }
        }
    }
    // SAFETY: checks final stream memory against work_mem / 2.
    if unsafe { sift_r3_pg_mcxt_alloc_bytes(true) > sift_r3_pg_mem_work_half() } {
        return false;
    }
    // SAFETY: deletes seek context and scans unserved rest into `s.rest`.
    unsafe {
        sift_host_pg_mcxt_delete(s.seek_cx, err);
        s.seek_cx = ptr::null_mut();
    }
    if err_failed(err) {
        return false;
    }
    // SAFETY: guarded base rest scan.
    if !unsafe { scan_rest_into_topk(s, skip, nskip, &leaves, nleaves, err) } {
        return false;
    }
    // SAFETY: adds Top-K stream for rest rows into K-way merge.
    unsafe { sift_proj_merge_add(s.merge, sift_proj_topk_stream(s.rest)) };
    true
}
