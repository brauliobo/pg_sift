//! Format 2.0 store scan row-level point/undecided/pending-delete filtering
//! and public C-ABI filter entrypoints.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::time::Instant;

use sift_f2_part::store_rows::{
    PendingDeletes, PointRows, RowAnswer, RowEval, RowPred, RowShape, all_rows,
    drop_pending_deletes, eval_undecided, point_candidates,
};
use sift_f2_part::store_scan::{order_granules_by_bound, pred_ops_likely_selective};
use sift_host::SiftError;

use crate::f2_part_l0_ffi::zone_verdict::SiftZone;
use crate::f2_storage::lazy::sift_lf_count;
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::r3_f2_gp_ffi::scan_ffi::sift_f2_scan_active_rows;
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftF2Batch;

use super::pg_ops::{pg_gbuf_ensure_chunks, pg_gbuf_tids, pg_pin_tidx, pg_pin_zones_for_phys};
use super::scan_filter::{
    StoreGranFilter, dyn_prune_granule_impl, store_granule_prune_impl, store_partition_dirty_impl,
    store_partition_in_window_impl,
};
use super::scan_part::{is_table_scan, snap_is_mvcc};
use super::scan_views::{
    store_deferred_leaf_zone, store_deferred_load_elems, store_deferred_load_leaves,
    store_ensure_want_chunks, store_scan_load_views, store_scan_refuse_unsure,
};
use super::types::{
    CSiftColDeltaGranMap, CSiftDynPred, CSiftStorePart, CSiftStoreScan, CStorePgOp, SIFT_COLOP_IIN,
    SIFT_DV_MASK_WORDS, SIFT_GRANULE_ROWS, SIFT_POINT_ROWS_MAX, SIFT_PRED_SET_BYTES,
    SIFT_SEL_SLACK, SIFT_TID_INDEX_ENTRY_BYTES, SIFT_TIDPROBE_NO, pg_alloc, pg_alloc0, run_store,
    scan_mask_empty, scan_mask_intersect, store_op,
};

use super::op_dispatch::{
    pdel_has as sift_pdel_idx_has, pred_nleaves as sift_f2_pred_nleaves,
    zone_ordered_range as sift_f2_zone_ordered_range,
};

#[inline]
unsafe fn sift_pdel_idx_may_hit_granule(idx: *const c_void, tidx: *const c_void) -> bool {
    // SAFETY: forwards to pure-Rust `pdel_may_hit`.
    unsafe { super::op_dispatch::pdel_may_hit(idx, tidx.cast()) }
}

pub(crate) fn store_filter_chunks(
    p: *mut CSiftStorePart,
    g: u32,
    active: *mut u64,
) -> Result<u32, SiftError> {
    let mut gf = StoreGranFilter {
        p,
        gb: unsafe { (*(*p).r).gb },
        t0: Instant::now(),
    };
    unsafe { (*(*p).s).lf.ctx = (&raw mut gf).cast() };
    let mut op = CStorePgOp {
        n0: 3,
        p0: unsafe { (&raw mut (*(*p).s).lf).cast() },
        p1: active.cast(),
        u0: u64::from(g),
        u1: u64::from(unsafe { (*gf.gb).nrows }),
        ..Default::default()
    };
    store_op(32, &mut op)?;
    Ok(op.u0 as u32)
}

pub(crate) fn store_extract_sparse_rows(
    mask: &[u64; SIFT_DV_MASK_WORDS],
    live: u32,
    n: c_int,
    rows: &mut [u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK],
) -> c_int {
    unsafe { sift_f2_scan_active_rows(mask.as_ptr(), live, n, rows.as_mut_ptr()) }
}

// ---- `PointRows`, `RowEval`, `PendingDeletes` direct Rust implementations ----

struct StoreRowHost {
    p: *mut CSiftStorePart,
    n: c_int,
    is_table: bool,
    npoint: usize,
    point: [u16; SIFT_POINT_ROWS_MAX],
    cand: [u64; SIFT_DV_MASK_WORDS],
}

impl PointRows for StoreRowHost {
    fn point_rows(&mut self) -> Result<Option<usize>, SiftError> {
        let mut op = CStorePgOp {
            n0: 14,
            p0: unsafe { (&raw mut (*(*self.p).r).cands).cast() },
            p1: self.point.as_mut_ptr().cast(),
            u0: u64::from(unsafe { (*(*(*self.p).r).gb).granule_id }),
            n1: SIFT_POINT_ROWS_MAX as c_int,
            ..Default::default()
        };
        store_op(32, &mut op)?;
        if op.n2 < 0 {
            return Ok(None);
        }
        self.npoint = op.n2 as usize;
        Ok(Some(self.npoint))
    }

    fn verify(&mut self) -> Result<usize, SiftError> {
        let (s, o, r) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, &mut *(*self.p).r) };
        let chunk = unsafe { (*r.cands.pred.cast::<CColPred>()).col + 1 };
        let _ = pg_gbuf_ensure_chunks(o.rel, r.gb, &[chunk])?;
        let mut vf = CStorePgOp {
            n0: 15,
            p0: (&raw mut r.cands).cast(),
            p1: unsafe { (&raw const (*r.gb).view).cast_mut().cast() },
            p2: self.point.as_mut_ptr().cast(),
            n1: self.npoint as c_int,
            ..Default::default()
        };
        store_op(32, &mut vf)?;
        self.npoint = vf.n2.max(0) as usize;
        unsafe { r.decided.add(r.cands.pred_idx as usize).write(true) };
        if !o.grans.is_null() && !s.replaying {
            unsafe { (*o.grans).point_rows += self.npoint as u64 };
        }
        Ok(self.npoint)
    }

    fn row(&mut self, i: usize) -> Result<u16, SiftError> {
        Ok(self.point[i])
    }
}

impl RowEval for StoreRowHost {
    fn candidates(&mut self, word: usize) -> Result<u64, SiftError> {
        Ok(self.cand[word])
    }

    fn load_undecided(&mut self) -> Result<(), SiftError> {
        let (s, o, r) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, &*(*self.p).r) };
        let ncols = unsafe { (*s.store).ncols.max(0) as usize };
        let mut want = vec![false; ncols.max(1)];
        let cols_ptr = unsafe { (*(*s.store).schema).cols.cast() };
        for k in 0..o.npreds.max(0) as usize {
            if !unsafe { *r.decided.add(k) } {
                let pr = unsafe { o.preds.add(k) };
                let nl = unsafe { sift_f2_pred_nleaves(cols_ptr, pr).max(0) as usize };
                let base = unsafe { (*pr).col as usize };
                for item in &mut want[base..(base + nl).min(ncols)] {
                    *item = true;
                }
            }
        }
        let nw = (self.n.max(0) as usize).div_ceil(64);
        let live: u32 = self.cand[..nw].iter().map(|w| w.count_ones()).sum();
        store_ensure_want_chunks(self.p, want.as_ptr(), false)?;
        let mut sparse = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
        let nsparse = store_extract_sparse_rows(&self.cand, live, self.n, &mut sparse);
        let sp_ptr = if nsparse > 0 {
            sparse.as_ptr()
        } else {
            ptr::null()
        };
        store_scan_load_views(self.p, want.as_ptr(), self.cand.as_ptr(), sp_ptr, nsparse)
    }

    fn refine(&mut self, pred: usize) -> Result<bool, SiftError> {
        let (s, o, r) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, &*(*self.p).r) };
        let pr = unsafe { o.preds.add(pred) };
        let col = unsafe { (*pr).col as usize };
        let mut op = CStorePgOp {
            n0: 24,
            p0: unsafe { (*(*s.store).schema).cols.add(col).cast() },
            p1: pr.cast_mut().cast(),
            p2: unsafe { r.views.add(col).cast() },
            p3: self.cand.as_mut_ptr().cast(),
            n1: self.n,
            ..Default::default()
        };
        store_op(32, &mut op)?;
        Ok(op.b0)
    }

    fn eval(&mut self, pred: usize, word: usize, rows: u64) -> Result<RowAnswer, SiftError> {
        let (s, o, r) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, &*(*self.p).r) };
        let pr = unsafe { o.preds.add(pred) };
        let col = unsafe { (*pr).col as usize };
        let cdef = unsafe { (*(*s.store).schema).cols.add(col).cast() };
        let pset = unsafe { s.psets.cast::<u8>().add(pred * SIFT_PRED_SET_BYTES).cast() };
        let view = unsafe { r.views.add(col).cast() };
        let mut no = 0u64;
        let mut maybe = 0u64;
        let mut bits = rows;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let mut op = CStorePgOp {
                n0: 23,
                p0: cdef,
                p1: pr.cast_mut().cast(),
                p2: pset,
                p3: view,
                n1: (word * 64 + bit as usize) as c_int,
                ..Default::default()
            };
            store_op(32, &mut op)?;
            // `Verdict`: V_NO = 0, V_YES = 1, V_MAYBE = 2
            if op.n2 == 0 {
                no |= 1u64 << bit;
            } else if op.n2 == 2 {
                maybe |= 1u64 << bit;
            }
        }
        Ok(RowAnswer { no, maybe })
    }
}

impl PendingDeletes for StoreRowHost {
    fn may_hit(&mut self) -> Result<bool, SiftError> {
        let (s, o, r, px, pin) = unsafe {
            (
                &*(*self.p).s,
                &*(*(*self.p).s).o,
                &*(*self.p).r,
                (*self.p).px,
                (*self.p).pin,
            )
        };
        if !self.is_table {
            return Ok(r.pend_hit);
        }
        if px.is_null() && s.staged_px.is_null() {
            return Ok(false);
        }
        let tidx_p = pg_pin_tidx(o.rel, pin)?;
        let g = unsafe { (*r.gb).granule_id as usize };
        let te = unsafe { tidx_p.add(g * SIFT_TID_INDEX_ENTRY_BYTES) };
        Ok(
            (!px.is_null() && unsafe { sift_pdel_idx_may_hit_granule(px, te.cast()) })
                || (!s.staged_px.is_null()
                    && unsafe { sift_pdel_idx_may_hit_granule(s.staged_px, te.cast()) }),
        )
    }

    fn load_tids(&mut self) -> Result<(), SiftError> {
        store_ensure_want_chunks(self.p, ptr::null(), true)?;
        let tids_p = pg_gbuf_tids(unsafe { (*(*self.p).r).gb })?;
        unsafe { (*(*self.p).r).tids = tids_p };
        Ok(())
    }

    fn deleted(&mut self, word: usize, rows: u64) -> Result<u64, SiftError> {
        let (s, r, px) = unsafe { (&*(*self.p).s, &*(*self.p).r, (*self.p).px) };
        let mut gone = 0u64;
        let mut bits = rows;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let tid = unsafe { *r.tids.add(word * 64 + bit as usize) };
            let hit = (!px.is_null() && unsafe { sift_pdel_idx_has(px, tid) })
                || (self.is_table && unsafe { sift_pdel_idx_has(s.staged_px, tid) });
            if hit {
                gone |= 1u64 << bit;
            }
        }
        Ok(gone)
    }
}

pub(crate) fn store_init_point_cands(
    p: *mut CSiftStorePart,
    n: c_int,
    candidates: &mut [u64; SIFT_DV_MASK_WORDS],
) -> Result<bool, SiftError> {
    if !unsafe { (*(*p).r).has_cands } {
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

pub(crate) fn store_filter_deferred_pdel(
    p: *mut CSiftStorePart,
    n: c_int,
    is_table: bool,
) -> Result<(), SiftError> {
    let mut host = StoreRowHost {
        p,
        n,
        is_table,
        npoint: 0,
        point: [0; SIFT_POINT_ROWS_MAX],
        cand: [0; SIFT_DV_MASK_WORDS],
    };
    // SAFETY: `p.r` live/maybe are separate arrays not touched by `host` callbacks.
    let (live, maybe) = unsafe {
        let r = &mut *(*p).r;
        (&mut r.live[..], &mut r.maybe[..])
    };
    drop_pending_deletes(&mut host, n.max(0) as usize, live, maybe)
}

pub(crate) fn store_eval_undecided(
    p: *mut CSiftStorePart,
    n: c_int,
    _live: u32,
    candidates: &[u64; SIFT_DV_MASK_WORDS],
) -> Result<(), SiftError> {
    let (s, o, r) = unsafe { (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r) };
    let np = o.npreds.max(0) as usize;
    let mut preds = Vec::with_capacity(np);
    for k in 0..np {
        let pr = unsafe { &*o.preds.add(k) };
        preds.push(RowPred {
            decided: unsafe { *r.decided.add(k) },
            relaxed: o.ext_recheck && (pr.op == SIFT_COLOP_IIN as c_int || pr.exc_pass),
        });
    }
    let mut mvcc = CStorePgOp {
        n0: 8,
        p0: o.snap,
        ..Default::default()
    };
    store_op(13, &mut mvcc)?;
    let shape = RowShape {
        nrows: n.max(0) as usize,
        may_refine: mvcc.b0 && !s.tvis.serializable,
        emit_maybe: o.emit_maybe,
    };
    let mut host = StoreRowHost {
        p,
        n,
        is_table: false,
        npoint: 0,
        point: [0; SIFT_POINT_ROWS_MAX],
        cand: *candidates,
    };
    let ok = eval_undecided(&mut host, shape, &preds, &mut r.live, &mut r.maybe)?;
    if !ok {
        let mut err = CStorePgOp {
            n0: 33,
            n1: 2,
            ..Default::default()
        };
        store_op(32, &mut err)?;
    }
    Ok(())
}

// ---- Public C-ABI exports ----

/// # Safety
/// `tv` and `dirty[0..2]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_partition_dirty(
    tv: *const CSiftPartTailView,
    dirty: *mut bool,
) {
    let mut d = [false; 2];
    // SAFETY: `tv` and `dirty[0..2]` are valid.
    store_partition_dirty_impl(unsafe { &*tv }, &mut d);
    unsafe {
        dirty.write(d[0]);
        dirty.add(1).write(d[1]);
    }
}

/// # Safety
/// `s`, `tv`, `e`, `dirty[0..2]` must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_partition_in_window(
    s: *const CSiftStoreScan,
    tv: *const CSiftPartTailView,
    e: *const CSiftPartitionEntry,
    dirty: *const bool,
) -> bool {
    // SAFETY: pointers are valid per caller contract.
    let d = unsafe { [*dirty, *dirty.add(1)] };
    store_partition_in_window_impl(unsafe { &*s }, unsafe { &*tv }, unsafe { &*e }, &d)
}

/// # Safety
/// `rel`, `schema`, `pin`, `dyn_preds` must be valid.
#[allow(clippy::too_many_arguments)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_f2_dyn_prune_granule(
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    dyn_preds: *const CSiftDynPred,
    ndyn_preds: c_int,
    g: u32,
    patches: *const CSiftColDeltaGranMap,
    all_patched: bool,
) -> c_int {
    run_store(rel, 0, || {
        Ok(dyn_prune_granule_impl(
            rel,
            schema,
            pin,
            dyn_preds,
            ndyn_preds,
            g,
            patches,
            all_patched,
        )? as c_int)
    })
}

/// # Safety
/// `p` must be a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_granule_prune(
    p: *mut CSiftStorePart,
    g: u32,
    count_stats: bool,
    out_decided: *mut bool,
    out_exceptions: *mut bool,
) -> c_int {
    run_store(ptr::null_mut(), 0, || {
        store_granule_prune_impl(p, g, count_stats, out_decided, out_exceptions)
    })
}

/// # Safety
/// `p` must be a valid `SiftStorePart`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_store_pred_likely_selective(p: *const CSiftStorePart) -> bool {
    // SAFETY: `p`, `p.s`, `p.s.o`, `p.r` are valid.
    unsafe {
        let o = &*(*(*p).s).o;
        let has_out_only = (*(*p).r).has_out_only;
        let preds = crate::guard::opt_slice(o.preds, o.npreds.max(0) as usize);
        let ops: Vec<c_int> = preds.iter().map(|pr| pr.op).collect();
        pred_ops_likely_selective(has_out_only, &ops)
    }
}

fn write_batch(
    b: *mut CSiftF2Batch,
    p: *mut CSiftStorePart,
    r: &super::types::CSiftPartRead,
    bscores: *mut f32,
    n: usize,
    deferred: bool,
) {
    let tail = if deferred {
        [
            store_deferred_load_leaves as *const () as usize as u64,
            store_deferred_load_elems as *const () as usize as u64,
            store_deferred_leaf_zone as *const () as usize as u64,
            p as usize as u64,
        ]
    } else {
        [0; 4]
    };
    // SAFETY: `b` is writable.
    unsafe {
        b.write(CSiftF2Batch {
            views: r.views.cast(),
            tid: r.tids,
            live: r.live.as_ptr(),
            scores: bscores.cast_const(),
            maybe: r.maybe.as_ptr(),
            part: (*p).d.cast(),
            n: n as c_int,
            _pad0: 0,
            _tail: tail,
        });
    }
}

pub(crate) fn granule_batch(
    p: *mut CSiftStorePart,
    b: *mut CSiftF2Batch,
) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.r`, `p.r.gb` are valid.
    let (s, o, r) = unsafe { (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r) };
    let n = unsafe { (*r.gb).nrows as usize };
    let nw = n.div_ceil(64);
    r.live.fill(0);
    r.maybe.fill(0);
    let mut candidates = [0u64; SIFT_DV_MASK_WORDS];
    if !store_init_point_cands(p, n as c_int, &mut candidates)? {
        return Ok(false);
    }
    scan_mask_intersect(r.row_mask, &mut candidates, n);
    if scan_mask_empty(&candidates, n) {
        return Ok(false);
    }
    let table = is_table_scan(s);
    let need_tids_early =
        !o.bridge.is_null() || (table && (s.tvis.serializable || !snap_is_mvcc(o.snap)?));
    let mut pdel_checked = false;
    let mut bscores: *mut f32 = ptr::null_mut();
    if table && !need_tids_early {
        let mut vis = [0u64; SIFT_DV_MASK_WORDS];
        let mut vo = CStorePgOp {
            n0: 1,
            p0: (&raw const s.tvis).cast_mut().cast(),
            p1: r.gb.cast(),
            p2: vis.as_mut_ptr().cast(),
            ..Default::default()
        };
        store_op(30, &mut vo)?;
        for w in 0..nw {
            candidates[w] &= vis[w];
        }
    } else {
        // SAFETY: `s.vis` is valid.
        if let Some(gf) = unsafe { (*s.vis).granule } {
            unsafe { gf(p) };
        }
        if !table && !need_tids_early {
            if r.any_dead {
                for w in 0..nw {
                    candidates[w] &= !r.dead[w];
                }
            }
        } else {
            store_ensure_want_chunks(p, ptr::null(), true)?;
            let tids_p = pg_gbuf_tids(r.gb)?;
            r.tids = tids_p;
            if !o.bridge.is_null() && !unsafe { (*o.bridge).scores.is_null() } {
                bscores = pg_alloc0(r.gcx, SIFT_GRANULE_ROWS * size_of::<f32>())?.cast();
            }
            let row_fn = unsafe { (*s.vis).row };
            for w in 0..nw {
                let mut bits = candidates[w];
                while bits != 0 {
                    let tz = bits.trailing_zeros() as usize;
                    bits &= bits - 1;
                    let row = w * 64 + tz;
                    let mut keep_row = row_fn.is_none_or(|f| unsafe { f(p, row as u16) });
                    let mut score = 0.0f32;
                    if keep_row && !o.bridge.is_null() {
                        let mut prb = CStorePgOp {
                            n0: 8,
                            p0: o.bridge.cast_mut().cast(),
                            u0: unsafe { *r.tids.add(row) },
                            ..Default::default()
                        };
                        store_op(30, &mut prb)?;
                        if prb.n1 == SIFT_TIDPROBE_NO {
                            keep_row = false;
                        } else {
                            score = prb.d0 as f32;
                        }
                    }
                    if !keep_row {
                        candidates[w] &= !(1u64 << tz);
                    } else if !bscores.is_null() {
                        // SAFETY: `row < SIFT_GRANULE_ROWS`.
                        unsafe { bscores.add(row).write(score) };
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
        let l = store_filter_chunks(p, unsafe { (*r.gb).granule_id }, candidates.as_mut_ptr())?;
        if l == 0 {
            return Ok(false);
        }
        for k in 0..o.npreds as usize {
            if !unsafe { *r.decided.add(k) } {
                any_undecided = true;
            }
        }
        l
    } else {
        unsafe { sift_lf_count(candidates.as_ptr(), n as u32) }
    };
    r.live[..nw].copy_from_slice(&candidates[..nw]);
    if !pdel_checked {
        store_filter_deferred_pdel(p, n as c_int, table)?;
    }
    if any_undecided {
        let live_copy = r.live;
        store_eval_undecided(p, n as c_int, live, &live_copy)?;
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
            store_ensure_want_chunks(p, ptr::null(), true)?;
        }
        r.tids = if o.tids_unneeded {
            ptr::null()
        } else {
            pg_gbuf_tids(r.gb)?
        };
        write_batch(b, p, r, bscores, n, true);
        return Ok(true);
    }
    store_ensure_want_chunks(p, s.out_want, !o.tids_unneeded)?;
    r.tids = if o.tids_unneeded {
        ptr::null()
    } else {
        pg_gbuf_tids(r.gb)?
    };
    let mut sparse = [0u16; SIFT_POINT_ROWS_MAX + SIFT_SEL_SLACK];
    let nsparse = store_extract_sparse_rows(&keep, any, n as c_int, &mut sparse);
    let sp_ptr = if nsparse > 0 {
        sparse.as_ptr()
    } else {
        ptr::null()
    };
    store_scan_load_views(p, s.out_want, keep.as_ptr(), sp_ptr, nsparse)?;
    store_scan_refuse_unsure(p)?;
    write_batch(b, p, r, bscores, n, false);
    Ok(true)
}

pub(crate) fn part_order_granules(p: *mut CSiftStorePart) -> Result<(), SiftError> {
    // SAFETY: `p`, `p.s`, `p.r`, `p.pin` are valid.
    let (rel, pin, bleaf, phys, ng, bound, pcx, spans_ptr, nspans) = unsafe {
        let pr = &*(*p).r;
        let s = &*(*p).s;
        let o = &*s.o;
        (
            o.rel,
            (*p).pin,
            o.bound_leaf,
            pr.phys,
            (*(*(*p).pin).part).hdr.ngranules,
            &*o.bound,
            (*p).cx,
            pr.spans.items,
            pr.nspans.max(0) as usize,
        )
    };
    let (_, zones) = pg_pin_zones_for_phys(rel, pin, phys, bleaf)?;
    let mut ranks = vec![i64::MIN; ng as usize];
    for g in 0..ng {
        let z = if zones.is_null() {
            ptr::null()
        } else {
            unsafe { zones.add(g as usize) }
        };
        let mut lo = 0i64;
        let mut hi = 0i64;
        // SAFETY: `sift_f2_zone_ordered_range` is pure.
        let ordered = unsafe { sift_f2_zone_ordered_range(z, &mut lo, &mut hi) };
        let null_first = !z.is_null() && bound.nulls_first && unsafe { (*z).nnull > 0 };
        ranks[g as usize] = if !ordered || null_first {
            i64::MIN
        } else if bound.desc {
            !hi
        } else {
            lo
        };
    }
    // SAFETY: `spans_ptr` holds `nspans` pairs.
    let sp = unsafe { crate::guard::opt_slice(spans_ptr, nspans) };
    let pairs: Vec<(u32, u32)> = sp.iter().map(|s| (s[0], s[1])).collect();
    let (order, best) = order_granules_by_bound(&pairs, |g| {
        ranks.get(g as usize).copied().unwrap_or(i64::MIN)
    });
    let raw = pg_alloc(pcx, size_of::<u32>() * order.len().max(1))?.cast::<u32>();
    if !order.is_empty() {
        // SAFETY: `raw` holds `order.len()` writable `u32`s.
        unsafe { ptr::copy_nonoverlapping(order.as_ptr(), raw, order.len()) };
    }
    // SAFETY: `p` and `(*p).r` are valid.
    unsafe {
        (*(*p).r).order = raw;
        (*(*p).r).norder = order.len() as u32;
        (*p).rank = best;
    }
    Ok(())
}
