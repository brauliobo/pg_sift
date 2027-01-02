use sift_pg_base::pg::mem::palloc_aligned_in_checked;
pub mod plan;
pub(crate) mod plan_compile;
pub(crate) mod spec;
use crate::common::{PG_MAX_ALLOC_SIZE, call_eb};
use crate::proj::heap::HeapRows;
use crate::proj::merge::{HEAD_BYTES, Merge, Order, Source};
use crate::proj::sort_exec::ext::*;
use crate::proj::sort_exec::{
    PartStream, RestSink, SAGG_P_MAX, SIFT_MEM_INIT_BLOCK, SPW_COL_DELTA, ScanSources, SortScan, take_rest_row,
};
use crate::proj::top_rows::TopRows;
use core::ffi::{c_int, c_void};
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_f2_agg::proj::{DrainPartCandidate, rest_leaves_union, sort_drain_candidates};
use sift_host::SiftError;
use sift_pg_agg_exec::f2_proj::{
    CSiftAggProjQuery, CSiftCell, CSiftPartDesc, CSiftProjConst, CSiftProjPred, SIFT_PROJ_MAX_COLS, SPS_BASE,
};
use sift_pg_base::abi::counted::CountedArray;
use sift_pg_base::c::sift_host_check_interrupts;
use sift_pg_base::pg::error::pg_try;
use sift_pg_base::pg::mcxt::{host_mcxt_delete, host_mcxt_reset};
use sift_pg_base::pg::mem::alloc_typed;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[inline]
const fn part_has_time(d: &CSiftPartDesc, slot: i32) -> bool {
    sift_f2_manifest::wire::part_has_time(unsafe { &*ptr::from_ref(d).cast() }, slot as usize)
}
crate::scan::pg_safe_fns! {
    scan_rest_into_topk(s: &mut SortScan, heap: &mut HeapRows, skip: &[u64], leaves: &[c_int], nleaves: c_int,) -> Result<bool, SiftError> => {
    let mut sink = RestSink { scan: s, heap, err: None };
    {
        sift_r3_pg_sort_scan_rest(
            &*sink.scan.h,
            sink.scan.cv.plan.cast::<sift_pg_table::types::CSiftPlanSnapshot>().as_ref(),
            skip,
            leaves,
            nleaves,
            take_rest_row,
            (&raw mut sink).cast::<c_void>(),
        )?
    };
    match sink.err {
        Some(e) => Err(e),
        None => Ok(!sink.scan.rest_over),
    }
    };
}
fn drain_parts_topk(
    s: &mut SortScan,
    heap: &mut HeapRows,
    q: &CSiftAggProjQuery,
    preds: &[CountedArray<CSiftProjPred>],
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
        let serves = sift_pg_base::guard::opt_slice(s.sv.serve, nbase);
        let base_parts = sift_pg_base::guard::opt_slice(s.cv.base_parts, nbase);
        let mut order: Vec<i32> = Vec::with_capacity(nbase);
        if time_slot >= 0 {
            let mut cands: Vec<DrainPartCandidate> = Vec::with_capacity(nbase);
            for (i, (srv, d)) in serves.iter().zip(base_parts).enumerate() {
                if srv.serve != SPS_BASE {
                    cands.push(DrainPartCandidate {
                        base_idx: i as i32,
                        has_time: part_has_time(d, time_slot),
                        time_min: d.time_min[time_slot as usize],
                        time_max: d.time_max[time_slot as usize],
                    });
                }
            }
            sort_drain_candidates(&mut cands, q.order[0].desc);
            order.extend(cands.into_iter().map(|c| c.base_idx));
        } else {
            order.extend(serves.iter().enumerate().filter(|(_, s)| s.serve != SPS_BASE).map(|(i, _)| i as i32));
        }
        let part_cx = call_eb(|eb| sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj drain".as_ptr(), eb))?;
        if part_cx.is_null() {
            return Ok(false);
        }
        let body = (|| -> Result<bool, SiftError> {
            let row_buf: *mut CSiftCell = alloc_typed(s.hv.store_ncols.max(1) as usize, false)?;
            let parts_ref = &*s.sv.parts;
            let links = sift_pg_base::guard::opt_slice(parts_ref.links.cast(), parts_ref.nlinks.max(0) as usize);
            for &i in &order {
                pg_try(|eb| sift_host_check_interrupts(eb))?;
                let base_desc = &base_parts[i as usize];
                let src_gen = base_desc.part_gen;
                let matches = sift_proj_links(links, src_gen);
                let generations = matches.iter().map(|link| link.proj_gen).filter(|&id| id != 0);
                let nlinks = generations.clone().count() as i32;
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
                    let srv = serves[i as usize];
                    let (dead, guard) = sift_r3_pg_sort_part_dead_new(
                        &*s.ctx_storage,
                        i,
                        srv.serve,
                        matches.first().map(|link| &*ptr::from_ref(link).cast()),
                    )?;
                    for proj_gen in generations {
                        let read = sift_r3_pg_sort_open_read(&*s.src_ptr, proj_gen)?;
                        for &pr in preds {
                            let stale = srv.why == SPW_COL_DELTA;
                            let row_sl = sift_pg_base::guard::opt_slice_mut(row_buf, s.hv.store_ncols.max(1) as usize);
                            let mut ps = s.open_stream(read, &mut *dead, &mut *guard, pr, row_sl, stale, first_kind)?;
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
                host_mcxt_reset(part_cx)?;
            }
            Ok(true)
        })();
        let del = host_mcxt_delete(part_cx);
        let ok = body?;
        del?;
        Ok(ok)
    }
}
fn open_part_streams(
    s: &mut SortScan,
    heap: &mut HeapRows,
    i: i32,
    streams: &[CountedArray<CSiftProjPred>],
    first_kind: u32,
) -> Result<bool, SiftError> {
    unsafe {
        let nbase = s.cv.nbase.max(0) as usize;
        let (base_parts, serves) =
            (sift_pg_base::guard::opt_slice(s.cv.base_parts, nbase), sift_pg_base::guard::opt_slice(s.sv.serve, nbase));
        let (src_gen, parts_ref) = (base_parts[i as usize].part_gen, &*s.sv.parts);
        let links = sift_pg_base::guard::opt_slice(parts_ref.links.cast(), parts_ref.nlinks.max(0) as usize);
        let matches = sift_proj_links(links, src_gen);
        let generations = matches.iter().map(|link| link.proj_gen).filter(|&id| id != 0);
        let srv = serves[i as usize];
        let (dead, guard) = sift_r3_pg_sort_part_dead_new(
            &*s.ctx_storage,
            i,
            srv.serve,
            matches.first().map(|link| &*ptr::from_ref(link).cast()),
        )?;
        for proj_gen in generations {
            let read = sift_r3_pg_sort_open_read(&*s.src_ptr, proj_gen)?;
            s.stats.nparts += 1;
            for &pr in streams {
                sift_r3_pg_phase_open_stream();
                let row: *mut CSiftCell = alloc_typed(s.hv.store_ncols.max(1) as usize, false)?;
                let row_sl = sift_pg_base::guard::opt_slice_mut(row, s.hv.store_ncols.max(1) as usize);
                let stream =
                    s.open_stream(read, &mut *dead, &mut *guard, pr, row_sl, srv.why == SPW_COL_DELTA, first_kind)?;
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
        let held = sift_r3_pg_mcxt_alloc_bytes(children);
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

    pub(crate) fn open_streams(&mut self, q: &CSiftAggProjQuery, heap: &mut HeapRows) -> Result<bool, SiftError> {
        // SAFETY: the caller prepared the scan.
        open_streams(self, q, heap)
    }
}
fn open_streams(s: &mut SortScan, q: &CSiftAggProjQuery, heap: &mut HeapRows) -> Result<bool, SiftError> {
    unsafe {
        sift_r3_pg_phase_open_streams();
        let spec = &*s.sv.spec;
        let use_s = sift_agg_sort_use(s.sv.spec, q);
        let in_idx = sift_agg_in_seek_pred_index(spec, &use_s, &s.hv.preds);
        let mut leaves = [0i32; 2 * SIFT_PROJ_MAX_COLS + SAGG_P_MAX];
        let key_leaves: Vec<i16> = (0..spec.nkeys.max(0) as usize).map(|k| spec.key[k].leaf).collect();
        let nleaves =
            rest_leaves_union(&q.read[..q.nread.max(0) as usize], &key_leaves, q.norder.max(0) as usize, &mut leaves)
                as i32;
        let (skip, nskip) = sift_r3_pg_sort_served_gens(&*s.ctx_storage, &*s.src_ptr)?;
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
        let links = sift_pg_base::guard::opt_slice(parts_ref.links.cast(), parts_ref.nlinks.max(0) as usize);
        let nbase = s.cv.nbase.max(0) as usize;
        let serves = sift_pg_base::guard::opt_slice(s.sv.serve, nbase);
        let base_parts = sift_pg_base::guard::opt_slice(s.cv.base_parts, nbase);
        for (srv, d) in serves.iter().zip(base_parts) {
            if srv.serve != SPS_BASE {
                nproj += sift_proj_links(links, d.part_gen).len() as u64;
            }
        }
        let seek = if let Some(idx) = in_idx {
            let in_pred = &s.hv.preds[idx];
            let in_nvals = in_pred.nvals.max(0) as u64;
            let bytes = in_nvals.saturating_mul(size_of::<CSiftProjConst>() as u64);
            let in_budget = if budget > 0 { budget } else { limit_bytes } as u64;
            if bytes > (PG_MAX_ALLOC_SIZE as u64).min(in_budget) {
                return Ok(false);
            }
            budget = budget.saturating_sub(bytes as usize);
            let vals = alloc_typed::<MaybeUninit<CSiftProjConst>>(in_nvals as usize, false)?;
            let out = sift_pg_base::guard::opt_slice_mut(vals, in_nvals as usize);
            Some((idx, sift_agg_in_seek_values(in_pred, out)))
        } else {
            None
        };
        let nvals = seek.map_or(1, |(_, vals)| vals.len());
        let copies = seek.map_or(0, |(_, vals)| (s.hv.preds.len() as u64).saturating_mul(vals.len() as u64));
        let slots = nproj.max(1).saturating_mul(nvals as u64);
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
        let mut preds_vec = Vec::with_capacity(nvals);
        if let Some((idx, vals)) = seek {
            let pv = alloc_typed::<MaybeUninit<CSiftProjPred>>(copies as usize, false)?;
            let output = sift_pg_base::guard::opt_slice_mut(pv, copies as usize);
            for (val, one) in vals.iter().zip(output.chunks_exact_mut(s.hv.preds.len())) {
                let prepared = sift_agg_in_seek_preds(&s.hv.preds, idx, val, one);
                preds_vec.push(CountedArray::from_raw(prepared.as_ptr(), prepared.len())?);
            }
        } else {
            preds_vec.push(s.hv.preds);
        }
        s.seek_cx = call_eb(|eb| sift_r3_pg_mcxt_create(ptr::null_mut(), c"sift proj seek".as_ptr(), eb))?;
        if s.seek_cx.is_null() {
            return Ok(false);
        }
        let (pps, nlay, first_kind) = sift_r3_pg_sort_part_spec_new(&*s.hv.store, &*s.sv.spec, &*s.cv.cols)?;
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
        s.want = palloc_aligned_in_checked(ptr::null_mut(), nlay.max(1) as usize, 1, true)?.cast::<bool>();
        sift_r3_pg_sort_pps_fill_want(
            &*s.pps,
            &leaves[..nleaves.max(0) as usize],
            sift_pg_base::guard::opt_slice_mut(s.want, nlay.max(1) as usize),
        );
        let order = Order::new(&*order, &*s.cv.cols);
        s.rest = Some(TopRows::new(order, q.limit)?);
        s.stats.nbase = s.cv.nbase - nskip;
        if drain_topk {
            s.merge = Some(Merge::new(order, q.limit, 1));
            if !scan_rest_into_topk(
                s,
                heap,
                sift_pg_base::guard::opt_slice(skip, nskip.max(0) as usize),
                &leaves,
                nleaves,
            )? {
                return Ok(false);
            }
            if !drain_parts_topk(s, heap, q, &preds_vec, nproj, first_kind)? {
                return Ok(false);
            }
            host_mcxt_delete(s.seek_cx)?;
            s.seek_cx = ptr::null_mut();
            s.add_kept(heap)?;
            return Ok(true);
        }
        s.streams.reserve_exact(slots as usize);
        s.merge = Some(Merge::new(order, q.limit, slots as usize + 1));
        for (i, srv) in serves.iter().enumerate() {
            if srv.serve != SPS_BASE {
                pg_try(|eb| sift_host_check_interrupts(eb))?;
                if !open_part_streams(s, heap, i as i32, &preds_vec, first_kind)? {
                    return Ok(false);
                }
            }
        }
        if s.held_bytes(true) > sift_r3_pg_mem_work_half() {
            return Ok(false);
        }
        host_mcxt_delete(s.seek_cx)?;
        s.seek_cx = ptr::null_mut();
        if !scan_rest_into_topk(s, heap, sift_pg_base::guard::opt_slice(skip, nskip.max(0) as usize), &leaves, nleaves)?
        {
            return Ok(false);
        }
        s.add_kept(heap)?;
        Ok(true)
    }
}
