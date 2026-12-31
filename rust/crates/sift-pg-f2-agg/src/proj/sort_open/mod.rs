pub mod plan;
pub(crate) mod plan_compile;
pub(crate) mod spec;
use crate::common::{PG_MAX_ALLOC_SIZE, call_eb, host_alloc_in, sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset};
use crate::proj::heap::HeapRows;
use crate::proj::merge::{HEAD_BYTES, Merge, Order, Source};
use crate::proj::sort_exec::ext::*;
use crate::proj::sort_exec::{
    PartStream, RestSink, SAGG_P_MAX, SIFT_MEM_INIT_BLOCK, SIFT_PART_FLAG_HAS_TIME0, SIFT_PART_FLAG_HAS_TIME1,
    SPW_COL_DELTA, ScanSources, SortScan, take_rest_row,
};
use crate::proj::top_rows::TopRows;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::HostMemCtx;
use sift_f2_agg::proj::{DrainPartCandidate, rest_leaves_union, sort_drain_candidates};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftCell, CSiftPartDesc, CSiftProjConst, CSiftProjLink, CSiftProjPred, SIFT_PROJ_MAX_COLS,
    SPS_BASE,
};
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
const fn part_has_time(d: &CSiftPartDesc, slot: i32) -> bool {
    let flag = if slot == 0 { SIFT_PART_FLAG_HAS_TIME0 as u16 } else { SIFT_PART_FLAG_HAS_TIME1 as u16 };
    (d.flags & flag) != 0 && d.time_min[slot as usize] <= d.time_max[slot as usize]
}
#[inline]
pub(crate) unsafe fn alloc_host_array<T>(cx: *mut HostMemCtx, n: usize, align: usize, zero: bool) -> *mut T {
    unsafe { host_alloc_in(cx, n * size_of::<T>(), align, zero) }.cast::<T>()
}
#[inline]
unsafe fn next_proj_gen(l: &mut *const CSiftProjLink, links_end: *const CSiftProjLink, src_gen: u64) -> Option<u64> {
    unsafe {
        while !(*l).is_null() && *l < links_end {
            let lr = &**l;
            if lr.src_gen != src_gen {
                return None;
            }
            *l = (*l).add(1);
            if lr.proj_gen != 0 {
                return Some(lr.proj_gen);
            }
        }
        None
    }
}
unsafe fn scan_rest_into_topk(
    s: &mut SortScan,
    heap: &mut HeapRows,
    skip: *const u64,
    nskip: c_int,
    leaves: &[c_int],
    nleaves: c_int,
) -> Result<bool, SiftError> {
    let mut sink = RestSink { scan: s, heap, err: None };
    let rest_ok = unsafe {
        sift_r3_pg_sort_scan_rest(
            sink.scan.h.cast(),
            sink.scan.cv.plan.cast(),
            skip,
            nskip,
            leaves.as_ptr(),
            nleaves,
            take_rest_row,
            (&raw mut sink).cast::<c_void>(),
        )?
    };
    match sink.err {
        Some(e) => Err(e),
        None => Ok(rest_ok && !sink.scan.rest_over),
    }
}
unsafe fn drain_parts_topk(
    s: &mut SortScan,
    heap: &mut HeapRows,
    q: &CSiftAggProjQuery,
    preds: &[*const CSiftProjPred],
    nproj: u64,
    first_kind: u32,
) -> Result<bool, SiftError> {
    unsafe {
        if q.limit == 0 {
            s.stats.nparts = nproj as i32;
            return Ok(true);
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
                let srv = (*s.sv.serve.add(i)).serve;
                if srv != SPS_BASE {
                    let d = &*s.cv.base_parts.add(i);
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
                if (*s.sv.serve.add(i)).serve != SPS_BASE {
                    order.push(i as i32);
                }
            }
        }
        let part_cx = call_eb(|eb| sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj drain".as_ptr(), &mut *eb))?;
        if part_cx.is_null() {
            return Ok(false);
        }
        let body = (|| -> Result<bool, SiftError> {
            let row_buf: *mut CSiftCell = alloc_host_array(ptr::null_mut(), s.hv.store_ncols.max(1) as usize, 8, false);
            if row_buf.is_null() {
                return Ok(false);
            }
            let parts_ref = &*s.sv.parts;
            let links_end = parts_ref.links.add(parts_ref.nlinks.max(0) as usize);
            for &i in &order {
                pg_try(|eb| sift_host_check_interrupts(eb))?;
                let base_desc = &*s.cv.base_parts.add(i as usize);
                let src_gen = base_desc.part_gen;
                let l0 = sift_proj_link_of(s.sv.parts.cast(), src_gen).cast::<CSiftProjLink>();
                let (mut nlinks, mut lp) = (0i32, l0);
                while !lp.is_null() && lp < links_end {
                    let lr = &*lp;
                    if lr.src_gen != src_gen {
                        break;
                    }
                    if lr.proj_gen != 0 {
                        nlinks += 1;
                    }
                    lp = lp.add(1);
                }
                if nlinks == 0 {
                    continue;
                }
                s.stats.nparts += nlinks;
                if time_slot >= 0 && part_has_time(base_desc, time_slot) {
                    if let Some(worst) = s.rest.as_ref().and_then(TopRows::worst) {
                        let wc = &worst.cells()[q.order[0].leaf as usize];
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
                let scan_cx_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(part_cx);
                let part_res = (|| -> Result<bool, SiftError> {
                    let srv = *s.sv.serve.add(i as usize);
                    let (dead, guard) = sift_r3_pg_sort_part_dead_new(s.ctx_storage, i, srv.serve, l0)?;
                    let mut l = l0;
                    while let Some(proj_gen) = next_proj_gen(&mut l, links_end, src_gen) {
                        let read = sift_r3_pg_sort_open_read(s.src_ptr.cast(), proj_gen)?;
                        for &pr in preds {
                            let stale = srv.why == SPW_COL_DELTA;
                            let mut ps = s.open_stream(read, dead, guard, pr, row_buf, stale, first_kind)?;
                            while let Some(row) = ps.next(heap)? {
                                let Some(rest) = s.rest.as_mut().filter(|rest| rest.accepts(&row)) else {
                                    break;
                                };
                                if !rest.add(row, ps.stale)? {
                                    ps.close()?;
                                    return Ok(false);
                                }
                            }
                            ps.close()?;
                            s.stats.granules_skipped += ps.skipped;
                            s.stats.granules_read += ps.read;
                        }
                    }
                    Ok(true)
                })();
                drop(scan_cx_mcxt);
                if !part_res? {
                    return Ok(false);
                }
                pg_try(|eb| sift_host_pg_mcxt_reset(part_cx, eb))?;
            }
            Ok(true)
        })();
        let del = pg_try(|eb| sift_host_pg_mcxt_delete(part_cx, eb));
        let ok = body?;
        del?;
        Ok(ok)
    }
}
unsafe fn open_part_streams(
    s: &mut SortScan,
    heap: &mut HeapRows,
    i: i32,
    streams: &[*const CSiftProjPred],
    first_kind: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let (src_gen, parts_ref) = ((*s.cv.base_parts.add(i as usize)).part_gen, &*s.sv.parts);
        let links_end = parts_ref.links.add(parts_ref.nlinks.max(0) as usize);
        let l0 = sift_proj_link_of(s.sv.parts.cast(), src_gen).cast::<CSiftProjLink>();
        let srv = *s.sv.serve.add(i as usize);
        let (dead, guard) = sift_r3_pg_sort_part_dead_new(s.ctx_storage, i, srv.serve, l0)?;
        let mut l = l0;
        while let Some(proj_gen) = next_proj_gen(&mut l, links_end, src_gen) {
            let read = sift_r3_pg_sort_open_read(s.src_ptr.cast(), proj_gen)?;
            s.stats.nparts += 1;
            for &pr in streams {
                sift_r3_pg_phase_open_stream();
                let row: *mut CSiftCell = alloc_host_array(ptr::null_mut(), s.hv.store_ncols.max(1) as usize, 8, false);
                if row.is_null() {
                    return Ok(false);
                }
                let stream = s.open_stream(read, dead, guard, pr, row, srv.why == SPW_COL_DELTA, first_kind)?;
                s.streams.push(stream);
                s.add_source(Source::Part(s.streams.len() - 1), heap)?;
                let delta = sift_r3_pg_mcxt_child_delta(&mut s.last_child);
                s.child_bytes += delta;
                let cur_bytes = s.held_bytes(false);
                let limit_bytes = sift_r3_pg_mem_work_half();
                if s.child_bytes + cur_bytes > limit_bytes {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
impl SortScan {
    /// The memory that the scan holds, with that of its cursors when `children` is set.
    fn held_bytes(&self, children: bool) -> usize {
        // SAFETY: the memory of the scan is current while it opens.
        let held = unsafe { sift_r3_pg_mcxt_alloc_bytes(children) };
        held + self.streams.capacity() * (size_of::<PartStream>() + HEAD_BYTES)
    }

    fn add_source(&mut self, source: Source, heap: &mut HeapRows) -> Result<(), SiftError> {
        let Some(merge) = &mut self.merge else {
            return Err(SiftError::invariant("a projection scan has no merge"));
        };
        merge.add(source, &mut ScanSources { streams: &mut self.streams, rest: self.rest.as_mut(), heap })
    }

    /// Adds the kept rows. All of them must be there.
    fn add_kept(&mut self, heap: &mut HeapRows) -> Result<(), SiftError> {
        if let Some(rest) = &mut self.rest {
            rest.sort();
            self.add_source(Source::Kept, heap)?;
        }
        Ok(())
    }

    pub(crate) unsafe fn open_streams(
        &mut self,
        q: &CSiftAggProjQuery,
        heap: &mut HeapRows,
    ) -> Result<bool, SiftError> {
        // SAFETY: the caller prepared the scan.
        unsafe { open_streams(self, q, heap) }
    }
}
unsafe fn open_streams(s: &mut SortScan, q: &CSiftAggProjQuery, heap: &mut HeapRows) -> Result<bool, SiftError> {
    unsafe {
        sift_r3_pg_phase_open_streams();
        let spec = &*s.sv.spec;
        let use_s = sift_agg_sort_use(s.sv.spec, q);
        let in_idx = sift_agg_in_seek_pred_index(s.sv.spec, &use_s, s.hv.preds, s.hv.npreds);
        let mut leaves = [0i32; 2 * SIFT_PROJ_MAX_COLS + SAGG_P_MAX];
        let key_leaves: Vec<i16> = (0..spec.nkeys.max(0) as usize).map(|k| spec.key[k].leaf).collect();
        let nleaves =
            rest_leaves_union(&q.read[..q.nread.max(0) as usize], &key_leaves, q.norder.max(0) as usize, &mut leaves)
                as i32;
        let (skip, nskip) = sift_r3_pg_sort_served_gens(s.ctx_storage, s.src_ptr.cast())?;
        let limit_bytes = sift_r3_pg_mem_work_half();
        let held = sift_r3_pg_mcxt_alloc_bytes(true);
        let mut budget = limit_bytes.saturating_sub(held);
        let per_stream = SIFT_MEM_INIT_BLOCK
            + size_of::<PartStream>()
            + (s.hv.store_ncols.max(0) as usize) * size_of::<CSiftCell>()
            + HEAD_BYTES;
        if budget == 0 && q.limit < 0 {
            return Ok(false);
        }
        let _ = sift_r3_pg_mcxt_child_delta(&mut s.last_child);
        let own_held = sift_r3_pg_mcxt_alloc_bytes(false);
        s.child_bytes = held.saturating_sub(own_held);
        let (mut nproj, parts_ref) = (0u64, &*s.sv.parts);
        let links_end = parts_ref.links.add(parts_ref.nlinks.max(0) as usize);
        for i in 0..s.cv.nbase.max(0) as usize {
            if (*s.sv.serve.add(i)).serve != SPS_BASE {
                let gen_id = (*s.cv.base_parts.add(i)).part_gen;
                let mut l = sift_proj_link_of(s.sv.parts.cast(), gen_id).cast::<CSiftProjLink>();
                while !l.is_null() && l < links_end {
                    if (*l).src_gen != gen_id {
                        break;
                    }
                    nproj += 1;
                    l = l.add(1);
                }
            }
        }
        let mut nvals = 1i32;
        let mut vals: *mut CSiftProjConst = ptr::null_mut();
        let mut copies = 0u64;
        if in_idx >= 0 {
            let in_pred = s.hv.preds.add(in_idx as usize);
            let in_nvals = (*in_pred).nvals.max(0) as u64;
            let bytes = in_nvals.saturating_mul(size_of::<CSiftProjConst>() as u64);
            let in_budget = if budget > 0 { budget } else { limit_bytes } as u64;
            if bytes > (PG_MAX_ALLOC_SIZE as u64).min(in_budget) {
                return Ok(false);
            }
            budget = budget.saturating_sub(bytes as usize);
            vals = host_alloc_in(ptr::null_mut(), bytes as usize, 8, false).cast::<CSiftProjConst>();
            if vals.is_null() {
                return Ok(false);
            }
            nvals = sift_agg_in_seek_values(in_pred, vals);
            copies = (s.hv.npreds.max(0) as u64).saturating_mul(nvals.max(0) as u64);
        }
        let slots = nproj.max(1).saturating_mul(nvals.max(0) as u64);
        let max_streams = (PG_MAX_ALLOC_SIZE / size_of::<PartStream>()) as u64;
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
            return Ok(false);
        }
        let mut preds_vec: Vec<*const CSiftProjPred> = Vec::with_capacity(nvals.max(1) as usize);
        if in_idx < 0 {
            preds_vec.push(s.hv.preds);
        } else {
            let pv: *mut CSiftProjPred = alloc_host_array(ptr::null_mut(), copies as usize, 8, false);
            if pv.is_null() {
                return Ok(false);
            }
            for v in 0..nvals as usize {
                let one = pv.add(v * s.hv.npreds as usize);
                sift_agg_in_seek_preds(s.hv.preds, s.hv.npreds, in_idx, vals.add(v), one);
                preds_vec.push(one);
            }
        }
        s.seek_cx = call_eb(|eb| sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj seek".as_ptr(), &mut *eb))?;
        if s.seek_cx.is_null() {
            return Ok(false);
        }
        let (pps, nlay, first_kind) = sift_r3_pg_sort_part_spec_new(s.hv.store, s.sv.spec, s.cv.cols)?;
        s.pps = pps;
        if s.pps.is_null() {
            return Ok(false);
        }
        s.backward = use_s.backward;
        let mut order = *spec;
        if use_s.backward {
            for key in &mut order.key[..spec.nkeys.max(0) as usize] {
                (key.desc, key.nulls_first) = (!key.desc, !key.nulls_first);
            }
        }
        s.first = order.key[0];
        if use_s.in_merge {
            order = sift_agg_in_seek_order(q);
        }
        let order = &*McxtRef::from_raw(s.memory).alloc(order)?;
        s.want = host_alloc_in(ptr::null_mut(), nlay.max(1) as usize, 1, true).cast::<bool>();
        if s.want.is_null() {
            return Ok(false);
        }
        sift_r3_pg_sort_pps_fill_want(s.pps, &leaves[..nleaves.max(0) as usize], s.want);
        let order = Order::new(order, s.cv.cols);
        s.rest = Some(TopRows::new(order, q.limit)?);
        s.stats.nbase = s.cv.nbase - nskip;
        if drain_topk {
            s.merge = Some(Merge::new(order, q.limit, 1));
            if !scan_rest_into_topk(s, heap, skip, nskip, &leaves, nleaves)? {
                return Ok(false);
            }
            if !drain_parts_topk(s, heap, q, &preds_vec, nproj, first_kind)? {
                return Ok(false);
            }
            pg_try(|eb| sift_host_pg_mcxt_delete(s.seek_cx, eb))?;
            s.seek_cx = ptr::null_mut();
            s.add_kept(heap)?;
            return Ok(true);
        }
        s.streams.reserve_exact(slots as usize);
        s.merge = Some(Merge::new(order, q.limit, slots as usize + 1));
        for i in 0..s.cv.nbase.max(0) as usize {
            if (*s.sv.serve.add(i)).serve != SPS_BASE {
                pg_try(|eb| sift_host_check_interrupts(eb))?;
                if !open_part_streams(s, heap, i as i32, &preds_vec, first_kind)? {
                    return Ok(false);
                }
            }
        }
        if s.held_bytes(true) > sift_r3_pg_mem_work_half() {
            return Ok(false);
        }
        pg_try(|eb| sift_host_pg_mcxt_delete(s.seek_cx, eb))?;
        s.seek_cx = ptr::null_mut();
        if !scan_rest_into_topk(s, heap, skip, nskip, &leaves, nleaves)? {
            return Ok(false);
        }
        s.add_kept(heap)?;
        Ok(true)
    }
}
