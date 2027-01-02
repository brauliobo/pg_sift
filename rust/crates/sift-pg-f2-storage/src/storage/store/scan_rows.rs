use super::op_dispatch::pdel_may_hit as sift_pdel_idx_may_hit_granule;
use super::op_dispatch::{
    pdel_has as sift_pdel_idx_has, pred_nleaves as sift_f2_pred_nleaves,
    zone_ordered_range as sift_f2_zone_ordered_range,
};
use super::scan_filter::{dyn_prune_granule_impl, store_filter_chunks, store_granule_prune_impl};
pub use super::scan_filter::{
    store_partition_dirty_impl as sift_store_partition_dirty,
    store_partition_in_window_impl as sift_store_partition_in_window,
};
use super::scan_part::is_table_scan;
use super::scan_views::{
    store_deferred_leaf_zone, store_deferred_load_elems, store_deferred_load_leaves, store_ensure_want_chunks,
    store_scan_load_views, store_scan_refuse_unsure,
};
use super::types::{
    CSiftColDeltaGranMap, CSiftDynPred, CSiftStorePart, SIFT_COL_CMP_IIN, SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS,
    SIFT_POINT_ROWS_MAX, SIFT_TIDPROBE_NO, run_store, scan_mask_empty, scan_mask_intersect,
};
use crate::f2::storage::abi::structs::CSiftF2PartPin;
use crate::f2::storage::build::scan::types::CScanBatchView;
use crate::f2::storage::meta::lazy::count_rows;
use crate::storage::store::pg::{
    pg_gbuf_ensure_chunks, pg_gbuf_tids, pg_pin_tidx, pg_pin_zones_for_phys, sift_store_mvcc,
};
use core::ffi::c_int;

use core::ptr;
use sift_f2_part::store::rows::{
    PendingDeletes, PointRows, RowAnswer, RowEval, RowPred, RowShape, all_rows, drop_pending_deletes, eval_undecided,
    point_candidates,
};
use sift_f2_part::store::scan::{order_granules_by_bound, pred_ops_likely_selective};
use sift_host::SiftError;
struct StoreRowHost<'a> {
    p: &'a mut CSiftStorePart,
    n: c_int,
    is_table: bool,
    npoint: usize,
    point: [u16; SIFT_POINT_ROWS_MAX],
    cand: [u64; SIFT_DV_MASK_WORDS],
}
impl PointRows for StoreRowHost<'_> {
    fn point_rows(&mut self) -> Result<Option<usize>, SiftError> {
        // SAFETY: `self.p` holds live point candidates and granule buffer.
        let op_count = unsafe {
            let pv = self.p.view();
            let gb = pv.read.buffer()?;
            crate::storage::store::filter::candidate_rows(&pv.read.cands, &mut self.point, gb.granule_id)?
        };
        if op_count < 0 {
            return Ok(None);
        }
        self.npoint = op_count as usize;
        Ok(Some(self.npoint))
    }
    fn verify(&mut self) -> Result<usize, SiftError> {
        unsafe {
            let rel = self.p.rel();
            let (np, cands, chunk, grans, replaying) = {
                let pv = self.p.view();
                let cands = pv.read.cands;
                (pv.sv.preds.len(), cands, (*cands.pred).col + 1, pv.sv.opts.grans, pv.scan.replaying)
            };
            let rm = self.p.read_mut().view_mut(np, 0);
            let gb = rm.gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
            let _ = pg_gbuf_ensure_chunks(rel, gb, &[chunk])?;
            let vf_verified =
                crate::storage::store::filter::verify_rows(&cands, &gb.view, &mut self.point[..self.npoint])?;
            self.npoint = vf_verified.max(0) as usize;
            rm.decided[cands.pred_idx as usize] = true;
            if !grans.is_null() && !replaying {
                (*grans).point_rows += self.npoint as u64;
            }
            Ok(self.npoint)
        }
    }
    fn row(&mut self, i: usize) -> Result<u16, SiftError> {
        Ok(self.point[i])
    }
}
impl RowEval for StoreRowHost<'_> {
    fn candidates(&mut self, word: usize) -> Result<u64, SiftError> {
        Ok(self.cand[word])
    }
    fn load_undecided(&mut self) -> Result<(), SiftError> {
        unsafe {
            let (ncols, want) = {
                let pv = self.p.view();
                let ncols = pv.sv.store.ncols.max(0) as usize;
                let np = pv.sv.preds.len();
                let rv = pv.read.view(np, 0, 0);
                let mut want = vec![false; ncols.max(1)];
                let cols = (*pv.sv.store.schema).cols();
                for (k, pr) in pv.sv.preds.iter().enumerate() {
                    if !rv.decided[k] {
                        let nl = sift_f2_pred_nleaves(cols, pr).max(0) as usize;
                        let base = pr.col as usize;
                        for item in &mut want[base..(base + nl).min(ncols)] {
                            *item = true;
                        }
                    }
                }
                (ncols, want)
            };
            let nw = (self.n.max(0) as usize).div_ceil(64);
            let live: u32 = self.cand[..nw].iter().map(|w| w.count_ones()).sum();
            store_ensure_want_chunks(self.p, Some(&want[..ncols]), false)?;
            store_scan_load_views(self.p, &want[..ncols], &self.cand, live)
        }
    }
    fn refine(&mut self, pred: usize) -> Result<bool, SiftError> {
        unsafe {
            let pv = self.p.view();
            let pr = &pv.sv.preds[pred];
            let col = pr.col as usize;
            let cdef = pv.sv.schema.and_then(|sv| sv.col(col));
            let views = pv.read.view(0, pv.sv.store.ncols.max(0) as usize, 0).views;
            crate::storage::store::filter::refuse_int(cdef.map(|d| d), pr, &views[col], &mut self.cand, self.n)
        }
    }
    fn eval(&mut self, pred: usize, word: usize, rows: u64) -> Result<RowAnswer, SiftError> {
        unsafe {
            let pv = self.p.view();
            let pr = &pv.sv.preds[pred];
            let col = pr.col as usize;
            let cdef = pv.sv.schema.and_then(|sv| sv.col(col));
            let pset = pv.scan.pset(pred);
            let views = pv.read.view(0, pv.sv.store.ncols.max(0) as usize, 0).views;
            let view = &views[col];
            let mut no = 0u64;
            let mut maybe = 0u64;
            let mut bits = rows;
            while bits != 0 {
                let bit = bits.trailing_zeros();
                bits &= bits - 1;
                let op_verdict = crate::storage::store::filter::pred_row(
                    cdef.map(|d| d),
                    pr,
                    pset,
                    view,
                    (word * 64 + bit as usize) as i32,
                )?;
                if op_verdict == 0 {
                    no |= 1u64 << bit;
                } else if op_verdict == 2 {
                    maybe |= 1u64 << bit;
                }
            }
            Ok(RowAnswer { no, maybe })
        }
    }
}
impl PendingDeletes for StoreRowHost<'_> {
    fn may_hit(&mut self) -> Result<bool, SiftError> {
        unsafe {
            let pv = self.p.view();
            if !self.is_table {
                return Ok(pv.read.pend_hit);
            }
            if pv.px.is_none() && pv.sv.staged_px.is_none() {
                return Ok(false);
            }
            let pin_mut = self.p.pin.as_mut().ok_or_else(|| SiftError::invariant("missing store part pin"))?;
            let tidx_p = pg_pin_tidx(pv.sv.rel, pin_mut)?;
            let g = pv.read.buffer()?.granule_id as usize;
            let te = &tidx_p[g];
            Ok(pv.px.is_some_and(|p| sift_pdel_idx_may_hit_granule(p, te))
                || pv.sv.staged_px.is_some_and(|p| sift_pdel_idx_may_hit_granule(p, te)))
        }
    }
    fn load_tids(&mut self) -> Result<(), SiftError> {
        unsafe {
            store_ensure_want_chunks(self.p, None, true)?;
            let gb =
                self.p.read_mut().view_mut(0, 0).gb.ok_or_else(|| SiftError::invariant("missing granule buffer"))?;
            let tids = pg_gbuf_tids(gb)?.as_ptr();
            self.p.read_mut().tids = tids;
        }
        Ok(())
    }
    fn deleted(&mut self, word: usize, rows: u64) -> Result<u64, SiftError> {
        let pv = self.p.view();
        let tids = unsafe { pv.read.view(0, 0, self.n.max(0) as usize) }.tids;
        let mut gone = 0u64;
        let mut bits = rows;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let tid = tids[word * 64 + bit as usize];
            let hit = sift_pdel_idx_has(pv.px, tid) || (self.is_table && sift_pdel_idx_has(pv.sv.staged_px, tid));
            if hit {
                gone |= 1u64 << bit;
            }
        }
        Ok(gone)
    }
}
pub(crate) fn store_init_point_cands(
    p: &mut CSiftStorePart,
    n: c_int,
    candidates: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<bool, SiftError> {
    if !p.view().read.has_cands {
        candidates.fill(0);
        all_rows(n.max(0) as usize, candidates);
        return Ok(true);
    }
    let mut host = StoreRowHost {
        p,
        n,
        is_table: false,
        npoint: 0,
        point: [0; SIFT_POINT_ROWS_MAX],
        cand: [0; SIFT_DV_MASK_WORDS],
    };
    point_candidates(&mut host, n.max(0) as usize, candidates)
}
pub(crate) fn store_filter_deferred_pdel(p: &mut CSiftStorePart, n: c_int, is_table: bool) -> Result<(), SiftError> {
    let (mut live, mut maybe) = {
        let r = p.view().read;
        (r.live, r.maybe)
    };
    let mut host =
        StoreRowHost { p, n, is_table, npoint: 0, point: [0; SIFT_POINT_ROWS_MAX], cand: [0; SIFT_DV_MASK_WORDS] };
    let res = drop_pending_deletes(&mut host, n.max(0) as usize, &mut live[..], &mut maybe[..]);
    let r = host.p.read_mut();
    r.live = live;
    r.maybe = maybe;
    res
}
pub(crate) fn store_eval_undecided(
    p: &mut CSiftStorePart,
    n: c_int,
    _live: u32,
    candidates: &[u64; SIFT_DV_MASK_WORDS],
) -> Result<(), SiftError> {
    let (preds, shape, mut live, mut maybe) = {
        let pv = p.view();
        let np = pv.sv.preds.len();
        let rv = p.read_view(np, 0, 0);
        let mut preds = Vec::with_capacity(np);
        for (k, pr) in pv.sv.preds.iter().enumerate() {
            preds.push(RowPred {
                decided: rv.decided[k],
                relaxed: pv.sv.opts.ext_recheck && (pr.op == SIFT_COL_CMP_IIN as i32 || pr.exc_pass),
            });
        }
        let mvcc_mvcc = super::types::sift_store_mvcc(pv.sv.snap);
        let shape = RowShape {
            nrows: n.max(0) as usize,
            may_refine: mvcc_mvcc && !pv.scan.tvis.serializable,
            emit_maybe: pv.sv.opts.emit_maybe,
        };
        (preds, shape, pv.read.live, pv.read.maybe)
    };
    let mut host =
        StoreRowHost { p, n, is_table: false, npoint: 0, point: [0; SIFT_POINT_ROWS_MAX], cand: *candidates };
    let res = eval_undecided(&mut host, shape, &preds, &mut live, &mut maybe);
    let r = host.p.read_mut();
    r.live = live;
    r.maybe = maybe;
    if !res? {
        crate::storage::store::filter::undecidable_qual()?;
    }
    Ok(())
}
pub(crate) fn sift_f2_dyn_prune_granule(
    rel: &sift_abi::HostRel,
    schema: Option<crate::storage::abi::ColSchemaRef<'_>>,
    pin: &mut CSiftF2PartPin,
    dyn_preds: &[CSiftDynPred],
    g: u32,
    patches: Option<&CSiftColDeltaGranMap>,
    all_patched: bool,
) -> c_int {
    run_store(Some(rel), 0, || {
        Ok(dyn_prune_granule_impl(rel, schema, pin, dyn_preds, g, patches.map(|x| x), all_patched)? as i32)
    })
}
pub unsafe extern "C" fn sift_store_granule_prune(
    p: *mut CSiftStorePart,
    g: u32,
    count_stats: bool,
    out_decided: *mut bool,
    out_exceptions: *mut bool,
) -> c_int {
    run_store(None, 0, || unsafe {
        let pr = &*p;
        let np = (*(*pr.s).o).npreds.max(0) as usize;
        let dec = (!out_decided.is_null()).then(|| crate::guard::opt_slice_mut(out_decided, np));
        let exc = (!out_exceptions.is_null()).then(|| crate::guard::opt_slice_mut(out_exceptions, np));
        store_granule_prune_impl(&mut *p, g, count_stats, dec, exc)
    })
}
pub fn sift_store_pred_likely_selective(p: &CSiftStorePart) -> bool {
    let pv = p.view();
    let ops: Vec<c_int> = pv.sv.preds.iter().map(|pr| pr.op).collect();
    pred_ops_likely_selective(pv.read.has_out_only, &ops)
}
fn write_batch(
    b: &mut CScanBatchView,
    p: &CSiftStorePart,
    r: &super::types::CSiftPartRead,
    bscores: Option<&[f32]>,
    n: usize,
    deferred: bool,
) {
    let pv = p.view();
    let rv = unsafe { r.view(0, pv.sv.store.ncols.max(0) as usize, n) };
    *b = CScanBatchView {
        views: if rv.views.is_empty() { ptr::null_mut() } else { rv.views.as_ptr().cast_mut() },
        tid: if rv.tids.is_empty() { ptr::null() } else { rv.tids.as_ptr() },
        live: r.live.as_ptr(),
        scores: bscores.map_or(ptr::null(), <[f32]>::as_ptr),
        maybe: r.maybe.as_ptr(),
        part: ptr::from_ref(pv.desc),
        n: n as i32,
        batch_flags: 0,
        deferred: if deferred {
            crate::f2::storage::build::scan::types::DeferredLoadTail {
                load_leaves: Some(|ctx, leaves, count, mask, rows| unsafe {
                    let leaves = crate::guard::opt_slice(leaves, count.max(0) as usize);
                    let mask = sift_pg_base::guard::some_slice(mask, (rows.max(0) as usize).div_ceil(64));
                    store_deferred_load_leaves(&mut *ctx.cast(), leaves, mask, rows)
                }),
                load_elems: Some(|ctx, leaf, elems, count| unsafe {
                    store_deferred_load_elems(
                        &mut *ctx.cast(),
                        leaf,
                        crate::guard::opt_slice(elems, count.max(0) as usize),
                    )
                }),
                leaf_zone: Some(|ctx, leaf, zone, nrows| unsafe {
                    let Some((value, n)) = store_deferred_leaf_zone(&mut *ctx.cast(), leaf) else { return false };
                    zone.write(value);
                    nrows.write(n);
                    true
                }),
                load_ctx: ptr::from_ref(p).cast_mut().cast(),
            }
        } else {
            crate::f2::storage::build::scan::types::DeferredLoadTail::default()
        },
    };
}
pub(crate) fn granule_batch(p: &mut CSiftStorePart, b: &mut CScanBatchView) -> Result<bool, SiftError> {
    unsafe {
        let raw_p = p as *const CSiftStorePart;
        let (s, o, r) = (&*(*raw_p).s, &*(*(*raw_p).s).o, &mut *(*raw_p).r);
        let n = (*r.gb).nrows as usize;
        let nw = n.div_ceil(64);
        r.live.fill(0);
        r.maybe.fill(0);
        let mut candidates = [0u64; SIFT_DV_MASK_WORDS];
        if !store_init_point_cands(p, n as i32, &mut candidates)? {
            return Ok(false);
        }
        let row_mask = sift_pg_base::guard::some_slice(r.row_mask, nw);
        scan_mask_intersect(row_mask, &mut candidates, n);
        if scan_mask_empty(&candidates, n) {
            return Ok(false);
        }
        let table = is_table_scan(s);
        let need_tids_early = !o.bridge.is_null() || (table && (s.tvis.serializable || !sift_store_mvcc(&*o.snap)));
        let mut pdel_checked = false;
        let mut bscores: *mut f32 = ptr::null_mut();
        if table && !need_tids_early {
            let mut vis = [0u64; SIFT_DV_MASK_WORDS];
            super::op_dispatch_scan::visible_granule(&mut (*(*raw_p).s).tvis, &*r.gb, &mut vis)?;
            for w in 0..nw {
                candidates[w] &= vis[w];
            }
        } else {
            if let Some(gf) = (*s.vis).granule {
                gf(&*raw_p);
            }
            if !table && !need_tids_early {
                if r.any_dead {
                    for w in 0..nw {
                        candidates[w] &= !r.dead[w];
                    }
                }
            } else {
                store_ensure_want_chunks(p, None, true)?;
                let tids_p = pg_gbuf_tids(&mut *r.gb)?.as_ptr();
                r.tids = tids_p;
                if !o.bridge.is_null() && !(*o.bridge).scores.is_null() {
                    bscores = sift_pg_base::pg::mem::alloc_typed_in::<f32>(r.gcx, SIFT_GRANULE_ROWS, true)?.cast();
                }
                let row_fn = (*s.vis).row;
                for w in 0..nw {
                    let mut bits = candidates[w];
                    while bits != 0 {
                        let tz = bits.trailing_zeros() as usize;
                        bits &= bits - 1;
                        let row = w * 64 + tz;
                        let mut keep_row = row_fn(&*raw_p, row as u16)?;
                        let mut score = 0.0f32;
                        if keep_row && !o.bridge.is_null() {
                            let (prb_status, prb_score) =
                                super::op_dispatch_scan::probe_tid(&mut *o.bridge.cast_mut(), *r.tids.add(row))?;
                            if prb_status == SIFT_TIDPROBE_NO {
                                keep_row = false;
                            } else {
                                score = prb_score as f32;
                            }
                        }
                        if !keep_row {
                            candidates[w] &= !(1u64 << tz);
                        } else if !bscores.is_null() {
                            bscores.add(row).write(score);
                        }
                    }
                }
                pdel_checked = true;
            }
        }
        if scan_mask_empty(&candidates, n) {
            return Ok(false);
        }
        let mut any_undecided = false;
        let live = if o.npreds > 0 {
            let l = store_filter_chunks(&*raw_p, &mut candidates)?;
            if l == 0 {
                return Ok(false);
            }
            for k in 0..o.npreds as usize {
                if !*r.decided.add(k) {
                    any_undecided = true;
                }
            }
            l
        } else {
            count_rows(&candidates[..nw])
        };
        r.live[..nw].copy_from_slice(&candidates[..nw]);
        if !pdel_checked {
            store_filter_deferred_pdel(p, n as i32, table)?;
        }
        if any_undecided {
            let live_copy = r.live;
            store_eval_undecided(p, n as i32, live, &live_copy)?;
        }
        let mut keep = [0u64; SIFT_DV_MASK_WORDS];
        let mut any = 0u32;
        for w in 0..nw {
            keep[w] = r.live[w] | r.maybe[w];
            any += keep[w].count_ones();
        }
        if any == 0 {
            return Ok(false);
        }
        if o.deferred_leaves {
            if !o.tids_unneeded {
                store_ensure_want_chunks(p, None, true)?;
            }
            r.tids = if o.tids_unneeded { ptr::null() } else { pg_gbuf_tids(&mut *r.gb)?.as_ptr() };
            let scores_s = sift_pg_base::guard::some_slice(bscores, n);
            write_batch(b, &*raw_p, r, scores_s, n, true);
            return Ok(true);
        }
        let s = &*(*raw_p).s;
        let want = crate::guard::opt_slice(s.out_want, (*s.store).ncols.max(0) as usize);
        store_ensure_want_chunks(p, (!s.out_want.is_null()).then_some(want), !o.tids_unneeded)?;
        r.tids = if o.tids_unneeded { ptr::null() } else { pg_gbuf_tids(&mut *r.gb)?.as_ptr() };
        store_scan_load_views(p, want, &keep, any)?;
        store_scan_refuse_unsure(p)?;
        let scores_s = sift_pg_base::guard::some_slice(bscores, n);
        write_batch(b, &*raw_p, r, scores_s, n, false);
        Ok(true)
    }
}
pub(crate) fn part_order_granules(p: &mut CSiftStorePart) -> Result<(), SiftError> {
    unsafe {
        let (rel, pin, bleaf, phys, ncols, ng, bound, pcx, spans_ptr, nspans) = {
            let pr = &*p.r;
            let s = &*p.s;
            let o = &*s.o;
            (
                o.rel,
                p.pin,
                o.bound_leaf,
                pr.phys,
                (*s.store).ncols.max(0) as usize,
                (*p.pin).granules().len() as u32,
                &*o.bound,
                p.cx,
                pr.spans.items,
                pr.nspans.max(0) as usize,
            )
        };
        let phys_s = sift_pg_base::guard::some_slice(phys, ncols);
        let (_, zones) = pg_pin_zones_for_phys(&*rel, &mut *pin, phys_s, bleaf)?;
        let mut ranks = vec![i64::MIN; ng as usize];
        for g in 0..ng {
            let z = if zones.is_empty() { ptr::null() } else { zones.as_ptr().add(g as usize) };
            let (mut lo, mut hi) = (0i64, 0i64);
            let ordered = sift_f2_zone_ordered_range(z.as_ref(), &mut lo, &mut hi);
            let null_first = !z.is_null() && bound.nulls_first && (*z).nnull > 0;
            ranks[g as usize] = if !ordered || null_first {
                i64::MIN
            } else if bound.desc {
                !hi
            } else {
                lo
            };
        }
        let sp = crate::guard::opt_slice(spans_ptr, nspans);
        let pairs: Vec<(u32, u32)> = sp.iter().map(|s| (s[0], s[1])).collect();
        let (order, best) = order_granules_by_bound(&pairs, |g| ranks.get(g as usize).copied().unwrap_or(i64::MIN));
        let raw = sift_pg_base::pg::mem::alloc_typed_in::<u32>(pcx, order.len().max(1), false)?;
        sift_pg_base::guard::write_slice(raw, order.as_ref());
        (*p.r).order = raw;
        (*p.r).norder = order.len() as u32;
        p.rank = best;
        Ok(())
    }
}
