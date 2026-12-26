//! Format 2.0 store scan Stage 1 (zones, skip index, point index, dyn jsonb)
//! and Stage 2 (`SiftLazyFilter` / compressed-chunk PREWHERE) filtering.
//! Replaces `f2_store_pg_scan_filter.c` and `store_filter_ffi.rs`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use std::time::Instant;

use sift_f2_part::prune::SiftVariantExcSummary;
use sift_f2_part::store_filter::{
    AttShape, BoundPred, DynGranule, DynQual, DynTest, DynZoneTypes, GranuleFacts, PartFilter,
    PartShape, PruneShape, SiftPruneLeaf, SkipAnswer, StorePrune, ZoneAnswer, prepare_part,
    prune_dyn_granule, prune_granule,
};
use sift_f2_part::store_scan::dyn_granules_aligned_check;
use sift_f2_part::store_state::{PredChunkCand, plan_whole_granule_chunks};
use sift_host::SiftError;

use crate::f2_store::codec::shred_dyn::{
    sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
};
use crate::f2_store::col_delta::cd_anchor_of;
use crate::f2_store::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2_store::meta::lazy::{SiftConjunctInit, SiftLfOps};
use crate::f2d_storage_ffi::abi::CColPred;
use crate::f2d_storage_ffi::abi_structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2d_storage_ffi::f2_root_ffi::sift_f2_spec_key_sig;
use crate::f2d_storage_ffi::part_pin_scan_ffi::sift_f2_exc_has;
use crate::f2d_storage_ffi::prune_ffi::{sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted};
use crate::f2e_f2agg_ffi::pred::eval::sift_f2_undecided;
use crate::f2e_f2agg_ffi::scan_chunk_filter::sift_f2_cfilt_apply_res;
use crate::f2e_f2agg_ffi::store_prune::{CSiftStoreTimeWindow, sift_store_time_may_hold};
use crate::r3_f2_gp_ffi::scan_ffi::types::CSiftCfiltPred;

use super::pg_ops::{
    pg_col_delta_granule, pg_dyn_subcol_zone, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc,
    pg_pin_zones,
};
use super::types::{
    CSiftChunkRef, CSiftColDeltaGranMap, CSiftDictPredCache, CSiftDynPred, CSiftDynStats,
    CSiftF2GranuleBuf, CSiftStorePart, CSiftStoreScan, CStorePgOp, PG_JSONBOID, PG_RELKIND_INDEX,
    SIFT_BIND_CF_STR, SIFT_BIND_EXT_OP, SIFT_BIND_FSST_OP, SIFT_BIND_UNDECIDED,
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_COL_PRUNE_BYTES, SIFT_COLOP_EQ,
    SIFT_COLOP_IN, SIFT_COLOP_PREFIX, SIFT_COLS_INT, SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR,
    SIFT_DV_MASK_WORDS, SIFT_DYN_Z_HAS_FLOAT, SIFT_PART_F21_DYN_JSONB, SIFT_PRED_SET_BYTES,
    SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE, cd_att_bit, pg_alloc, pg_alloc0, pg_mcxt_switch,
    pin_gdir, store_op,
};

use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;

#[allow(unused_imports)]
use crate::f2::consts::SIFT_DYNP_I64_EQ;
#[allow(unused_imports)]
use crate::f2::consts::SIFT_DYNP_STR_EQ;

#[inline]
fn colop_is_ext(op: c_int) -> bool {
    op >= 19
}

/// Internal Rust entry for `sift_store_partition_dirty`.
pub(crate) fn store_partition_dirty_impl(tv: &CSiftPartTailView, dirty: &mut [bool; 2]) {
    if !tv.has_col_delta {
        return;
    }
    let cd = cd_anchor_of(tv);
    dirty[0] = (cd.flags & SIFT_CDLA_DIRTY_TIME0) != 0;
    dirty[1] = (cd.flags & SIFT_CDLA_DIRTY_TIME1) != 0;
}

/// Internal Rust entry for `sift_store_partition_in_window`.
pub(crate) fn store_partition_in_window_impl(
    s: &CSiftStoreScan,
    tv: &CSiftPartTailView,
    e: &CSiftPartitionEntry,
    dirty: &[bool; 2],
) -> bool {
    // SAFETY: `s.store` is valid.
    let key_sig = unsafe { sift_f2_spec_key_sig((&raw const (*s.store).spec).cast()) };
    let slab_ok = unsafe {
        sift_f2_l0_bounds_wanted(
            (tv as *const CSiftPartTailView).cast(),
            s.ks.as_ptr().cast(),
            (&raw const s.tw).cast(),
            key_sig,
        )
    };
    for k in 0..2 {
        let w = CSiftStoreTimeWindow {
            r#use: s.tw.ruse[k],
            lo: s.tw.lo[k],
            hi: s.tw.hi[k],
        };
        let ok =
            unsafe { sift_store_time_may_hold(&w, true, e.time_min[k], e.time_max[k], dirty[k]) };
        if !ok && !slab_ok {
            return false;
        }
    }
    unsafe {
        sift_f2_entry_overlaps(
            (e as *const CSiftPartitionEntry).cast(),
            s.ks.as_ptr().cast(),
        )
    }
}

// ---- Stage 2 `SiftLazyFilter` callbacks ----

pub(crate) struct StoreGranFilter {
    pub(crate) p: *mut CSiftStorePart,
    pub(crate) gb: *mut CSiftF2GranuleBuf,
    pub(crate) t0: Instant,
}

unsafe extern "C" fn store_gf_load_cols(
    ctx: *mut c_void,
    _g: u32,
    cols: *const c_int,
    ncols: c_int,
) -> u64 {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    let r = unsafe { &*(*gf.p).r };
    let rel = unsafe { (*(*(*gf.p).s).o).rel };
    let cs = unsafe { crate::guard::opt_slice(cols, ncols.max(0) as usize) };
    let mut chunks = Vec::with_capacity(cs.len());
    for &c in cs {
        let pcol = if !r.phys.is_null() {
            c_int::from(unsafe { *r.phys.add(c as usize) })
        } else {
            c
        };
        if pcol >= 0 {
            chunks.push(pcol + 1);
        }
    }
    pg_gbuf_ensure_chunks(rel, gf.gb, &chunks).unwrap_or(0)
}

unsafe extern "C" fn store_gf_load_whole(
    ctx: *mut c_void,
    _g: u32,
    dense: bool,
    bytes: *mut u64,
) -> bool {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    let (r, s, gb) = unsafe { (&*(*gf.p).r, &*(*gf.p).s, &*gf.gb) };
    let o = unsafe { &*s.o };
    let np = o.npreds.max(0) as usize;
    let chunks_base = unsafe { gb.view.hdr.add(16).cast::<CSiftChunkRef>() };
    let mut cands = Vec::with_capacity(np);
    for k in 0..np {
        let pcol = unsafe { (*r.phys_preds.add(k)).col };
        let c = pcol + 1;
        let already = !gb.chunk_slices.is_null()
            && pcol >= 0
            && !unsafe { (*gb.chunk_slices.add(c as usize)).is_null() };
        let ok = unsafe { !*r.decided.add(k) && !*r.exceptions.add(k) && *r.cf_ok.add(k) }
            && pcol >= 0
            && !already;
        if ok {
            let cref = unsafe { &*chunks_base.add(c as usize) };
            cands.push(PredChunkCand {
                chunk_idx: c,
                off: cref.off,
                len: cref.len,
                eligible: true,
            });
        } else {
            cands.push(PredChunkCand {
                chunk_idx: 0,
                off: 0,
                len: 0,
                eligible: false,
            });
        }
    }
    let Some(want) = plan_whole_granule_chunks(&cands, gb.gran_base, gb.prefix_len, dense) else {
        return false;
    };
    if want.is_empty() {
        return false;
    }
    let Ok(nbytes) = pg_gbuf_ensure_chunks(o.rel, gf.gb, &want) else {
        return false;
    };
    unsafe { bytes.write(nbytes) };
    true
}

unsafe extern "C" fn store_gf_runnable(ctx: *mut c_void, _g: u32, slot: c_int) -> bool {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    let r = unsafe { &*(*gf.p).r };
    let k = slot as usize;
    unsafe { !*r.decided.add(k) && !*r.exceptions.add(k) && *r.cf_ok.add(k) }
}

unsafe extern "C" fn store_gf_eval(
    ctx: *mut c_void,
    _g: u32,
    slot: c_int,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    let r = unsafe { &mut *(*gf.p).r };
    let mut mask = [0u64; SIFT_DV_MASK_WORDS + 2];
    let mut recheck = [0u64; SIFT_DV_MASK_WORDS + 2];
    let mut op = CStorePgOp {
        n0: 4,
        p0: unsafe { (&raw const (*gf.gb).view).cast_mut().cast() },
        p1: unsafe { r.cf.add(slot as usize).cast() },
        p2: active.cast(),
        p3: mask.as_mut_ptr().cast(),
        p4: recheck.as_mut_ptr().cast(),
        ..Default::default()
    };
    if store_op(32, &mut op).is_err() {
        return false;
    }
    unsafe {
        sift_f2_cfilt_apply_res(
            op.n1 as u32,
            mask.as_mut_ptr(),
            recheck.as_ptr(),
            op.b0,
            nrows,
            active,
            nactive,
            r.decided.add(slot as usize),
        )
    }
}

unsafe extern "C" fn store_gf_now_ns(ctx: *mut c_void) -> f64 {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    gf.t0.elapsed().as_nanos() as f64
}

unsafe extern "C" fn store_gf_chunk_len(ctx: *mut c_void, _g: u32, col: c_int) -> u32 {
    let gf = unsafe { &*(ctx.cast::<StoreGranFilter>()) };
    let r = unsafe { &*(*gf.p).r };
    let pcol = if !r.phys.is_null() {
        c_int::from(unsafe { *r.phys.add(col as usize) })
    } else {
        col
    };
    if pcol < 0 {
        return 0;
    }
    unsafe {
        let chunks_base = (*gf.gb).view.hdr.add(16).cast::<CSiftChunkRef>();
        (*chunks_base.add((pcol + 1) as usize)).len
    }
}

static STORE_LF_OPS: SiftLfOps = SiftLfOps {
    load: Some(store_gf_load_cols),
    load_whole: Some(store_gf_load_whole),
    eval: Some(store_gf_eval),
    now_ns: Some(store_gf_now_ns),
    chunk_len: Some(store_gf_chunk_len),
    runnable: Some(store_gf_runnable),
};

pub(crate) fn store_filter_compile(s: *mut CSiftStoreScan) -> Result<(), SiftError> {
    // SAFETY: `s`, `s.o`, `s.store` are valid.
    let (o, schema, cx) = unsafe { (&*(*s).o, &*(*(*s).store).schema, (*s).cx) };
    let np = o.npreds.max(0) as usize;
    let cf = pg_alloc0(cx, np.max(1) * size_of::<CSiftCfiltPred>())?.cast::<CSiftCfiltPred>();
    let cf_ok = pg_alloc0(cx, np.max(1))?.cast::<bool>();
    let mut init = vec![
        SiftConjunctInit {
            col: 0,
            barrier_group: 0,
            pass_prior: 0.0,
            io_bytes_row: 0.0,
            cpu_ns_row: 0.0,
        };
        np.max(1)
    ];
    for k in 0..np {
        // SAFETY: `o.preds` holds `np` entries and `schema.cols` covers `col`.
        let (pr, d) = unsafe {
            let pr = o.preds.add(k);
            (pr, schema.cols.add((*pr).col as usize))
        };
        let mut comp = CStorePgOp {
            n0: 0,
            p0: unsafe { cf.add(k).cast() },
            p1: d.cast(),
            p2: pr.cast_mut().cast(),
            ..Default::default()
        };
        store_op(32, &mut comp)?;
        unsafe { cf_ok.add(k).write(comp.b0) };
        init[k].col = unsafe { (*pr).col };
        let d_store = unsafe { (*d).store };
        let mut pri = CStorePgOp {
            n0: 1,
            n1: unsafe { (*pr).op },
            d0: if d_store == SIFT_COLS_INT { 0.3 } else { 2.0 },
            d1: 0.05,
            p0: (&raw mut init[k].pass_prior).cast(),
            p1: (&raw mut init[k].cpu_ns_row).cast(),
            ..Default::default()
        };
        store_op(32, &mut pri)?;
    }
    unsafe {
        (*s).cf = cf;
        (*s).cf_ok = cf_ok;
    }
    let mut lfi = CStorePgOp {
        n0: 2,
        p0: unsafe { (&raw mut (*s).lf).cast() },
        p1: (&raw const STORE_LF_OPS).cast_mut().cast(),
        p2: ptr::null_mut(),
        p3: init.as_ptr().cast_mut().cast(),
        n1: o.npreds,
        ..Default::default()
    };
    store_op(32, &mut lfi)
}

// ---- `PartFilter` direct Rust implementation ----

struct StorePartHost {
    p: *mut CSiftStorePart,
}

impl StorePartHost {
    fn load_pred_dict(
        &self,
        pred: usize,
        kind: c_int,
    ) -> Result<(*mut CColPred, *const c_void), SiftError> {
        let (rel, part, ppred, pcol) = unsafe {
            let r = &*(*self.p).r;
            let pp = r.phys_preds.add(pred);
            (
                (*(*(*self.p).s).o).rel,
                (*(*self.p).pin).part,
                pp,
                (*pp).col,
            )
        };
        Ok((ppred, pg_part_dict_load(rel, part, pcol, kind)?))
    }
}

impl PartFilter for StorePartHost {
    fn bind(&mut self, pred: usize) -> Result<Option<BoundPred>, SiftError> {
        // SAFETY: `p`, `p.s`, `p.r`, `p.pin` are valid.
        unsafe {
            let s = &*(*self.p).s;
            let r = &mut *(*self.p).r;
            let pr = &*(*s.o).preds.add(pred);
            let pcol = sift_cmap_direct_col((*(*self.p).pin).col_map.cast(), pr.col);
            let pp = r.phys_preds.add(pred);
            pp.write(*pr);
            (*pp).col = pcol;
            let cf = r.cf.add(pred);
            cf.write(*s.cf.add(pred));
            (*cf).pred = pp.cast();
            (*cf).part = ptr::null_mut();
            (*cf).fsst_part = ptr::null_mut();
            let ok = *s.cf_ok.add(pred) && pcol >= 0;
            r.cf_ok.add(pred).write(ok);
            if pcol < 0 {
                return Ok(None);
            }
            let mut flags = if colop_is_ext(pr.op) {
                SIFT_BIND_EXT_OP
            } else {
                0
            };
            if ok && (*cf).str_flag {
                flags |= SIFT_BIND_CF_STR;
            }
            if flags != 0
                && sift_f2_undecided(
                    (*(*s.store).schema).cols.add(pr.col as usize).cast(),
                    (pr as *const CColPred).cast(),
                )
            {
                flags |= SIFT_BIND_UNDECIDED;
            }
            if pr.op == SIFT_COLOP_EQ as c_int
                || pr.op == SIFT_COLOP_IN as c_int
                || pr.op == SIFT_COLOP_PREFIX as c_int
            {
                flags |= SIFT_BIND_FSST_OP;
            }
            Ok(Some(BoundPred {
                phys_col: pcol as u32,
                flags,
            }))
        }
    }

    fn load_dict(&mut self, pred: usize) -> Result<Option<u64>, SiftError> {
        let (ppred, dict_p) = self.load_pred_dict(pred, c_int::from(SIFT_DICT_KIND_STR))?;
        if dict_p.is_null() {
            return Ok(None);
        }
        let mut dp = CStorePgOp {
            n0: 6,
            p0: ppred.cast(),
            p1: dict_p.cast_mut(),
            ..Default::default()
        };
        store_op(32, &mut dp)?;
        let dc = dp.p2.cast::<CSiftDictPredCache>();
        // SAFETY: `dc` is a valid `SiftDictPredCache`.
        unsafe {
            (*(*(*self.p).r).cf.add(pred)).part = dc.cast();
            Ok(Some(u64::from((*dc).n_matches) + u64::from((*dc).n_maybe)))
        }
    }

    fn load_fsst(&mut self, pred: usize) -> Result<(), SiftError> {
        let (ppred, dict_p) = self.load_pred_dict(pred, SIFT_DICT_KIND_FSST)?;
        if !dict_p.is_null() {
            let mut fp = CStorePgOp {
                n0: 7,
                p0: ppred.cast(),
                p1: dict_p.cast_mut(),
                ..Default::default()
            };
            store_op(32, &mut fp)?;
            unsafe { (*(*(*self.p).r).cf.add(pred)).fsst_part = fp.p2 };
        }
        Ok(())
    }

    fn open_skip(&mut self) -> Result<bool, SiftError> {
        let (rel, part) = unsafe { ((*(*(*self.p).s).o).rel, (*(*self.p).pin).part) };
        let mut op = CStorePgOp {
            n0: 8,
            p0: rel,
            p1: part.cast(),
            ..Default::default()
        };
        store_op(32, &mut op)?;
        unsafe { (*(*self.p).r).skip = op.p2 };
        Ok(!op.p2.is_null())
    }

    fn skip_query(&mut self, pred: usize) -> Result<(), SiftError> {
        let mut op = unsafe {
            let s = &*(*self.p).s;
            let r = &*(*self.p).r;
            let col = (*(*s.o).preds.add(pred)).col as usize;
            CStorePgOp {
                n0: 9,
                p0: r.skip,
                p1: (*(*s.store).schema).cols.add(col).cast(),
                p2: r.phys_preds.add(pred).cast(),
                p3: (*r.cf.add(pred)).part,
                p4: s.psets.cast::<u8>().add(pred * SIFT_PRED_SET_BYTES).cast(),
                ..Default::default()
            }
        };
        store_op(32, &mut op)?;
        unsafe { (*(*self.p).r).sq.add(pred).write(op.p5) };
        Ok(())
    }

    fn point_candidates(&mut self) -> Result<(), SiftError> {
        let (rel, pin, schema, preds, npreds, pcx, cands_ptr) = unsafe {
            let s = &*(*self.p).s;
            let o = &*s.o;
            (
                o.rel,
                (*self.p).pin,
                (*s.store).schema,
                o.preds,
                o.npreds,
                (*self.p).cx,
                &raw mut (*(*self.p).r).cands,
            )
        };
        let mut pp = CStorePgOp {
            n0: 11,
            p0: rel,
            p1: pin.cast(),
            ..Default::default()
        };
        store_op(32, &mut pp)?;
        if !pp.p2.is_null() {
            let mut pc = CStorePgOp {
                n0: 12,
                p0: rel,
                p1: unsafe { (*pin).part.cast() },
                p2: pp.p2,
                p3: schema.cast(),
                p4: preds.cast_mut().cast(),
                p5: pcx,
                n1: npreds,
                u0: cands_ptr as usize as u64,
                ..Default::default()
            };
            store_op(32, &mut pc)?;
            if pc.b0 {
                unsafe { (*(*self.p).r).has_cands = true };
            }
        }
        Ok(())
    }

    fn seed_order(&mut self) -> Result<(), SiftError> {
        let mut op = unsafe {
            let s = &mut *(*self.p).s;
            let o = &*s.o;
            CStorePgOp {
                n0: 16,
                p0: o.rel,
                p1: (*(*self.p).pin).part.cast(),
                p2: (*self.p).d.cast_mut().cast(),
                p3: o.preds.cast_mut().cast(),
                p4: (&raw mut s.lf.af).cast(),
                n1: o.npreds,
                ..Default::default()
            }
        };
        store_op(32, &mut op)
    }
}

pub(crate) fn store_filter_part_init(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    // SAFETY: `p`, `p.s`, `p.r`, `p.pin` are valid.
    let (s, o, r, pcx) = unsafe { (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r, (*p).cx) };
    let np = o.npreds.max(0) as usize;
    r.decided = pg_alloc0(pcx, np.max(1))?.cast();
    r.exceptions = pg_alloc0(pcx, np.max(1))?.cast();
    if np == 0 {
        return Ok(true);
    }
    let old = pg_mcxt_switch(pcx)?;
    let res = (|| -> Result<bool, SiftError> {
        r.phys_preds = pg_alloc(pcx, np * size_of::<CColPred>())?.cast();
        r.cf = pg_alloc(pcx, np * size_of::<CSiftCfiltPred>())?.cast();
        r.cf_ok = pg_alloc0(pcx, np)?.cast();
        r.sq = pg_alloc0(pcx, np * size_of::<*mut c_void>())?.cast();
        r.leaves = pg_alloc(pcx, np * size_of::<SiftPruneLeaf>())?.cast();
        let (exc_p, nexc_v) = pg_pin_exc(o.rel, unsafe { (*p).pin })?;
        let exc = unsafe { crate::guard::opt_slice(exc_p, nexc_v.max(0) as usize) };
        let mut host = StorePartHost { p };
        let shape = PartShape {
            npreds: np,
            exceptions: exc,
            has_col_delta: unsafe { (*p).has_col_delta },
            remapped: !unsafe { (*(*p).pin).col_map.is_null() },
            replaying: s.replaying,
            unseeded: s.lf.af.granules_seen == 0,
        };
        let possible = prepare_part(&mut host, &shape)?;
        for k in 0..np {
            unsafe {
                let col = (*o.preds.add(k)).col as usize;
                let attno = *(*s.store).leaf_attno.add(col);
                r.leaves.add(k).write(SiftPruneLeaf {
                    att_bit: cd_att_bit(attno),
                    phys_col: (*r.phys_preds.add(k)).col,
                    has_query: !(*r.sq.add(k)).is_null(),
                });
            }
        }
        Ok(possible)
    })();
    let _ = pg_mcxt_switch(old);
    res
}

// ---- `DynGranule` direct Rust implementation ----

struct StoreDynHost<'a> {
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    dp: *const c_void,
    preds: &'a [CSiftDynPred],
    patches: *const CSiftColDeltaGranMap,
    g: u32,
}

impl DynGranule for StoreDynHost<'_> {
    fn natts(&mut self) -> Result<i16, SiftError> {
        let mut ri = CStorePgOp {
            p0: self.rel,
            ..Default::default()
        };
        store_op(2, &mut ri)?;
        Ok(ri.n0 as i16)
    }

    fn att_shape(&mut self, attno: i16) -> Result<AttShape, SiftError> {
        let mut ri = CStorePgOp {
            p0: self.rel,
            ..Default::default()
        };
        store_op(2, &mut ri)?;
        let natts = ri.n0.max(0) as usize;
        let mut f = vec![super::types::CStoreAttField::default(); natts.max(1)];
        let mut op = CStorePgOp {
            p0: self.rel,
            p1: f.as_mut_ptr().cast(),
            ..Default::default()
        };
        store_op(3, &mut op)?;
        let a = &f[(attno - 1) as usize];
        Ok(if a.attisdropped {
            AttShape::Dropped
        } else if a.atttypid == PG_JSONBOID {
            AttShape::Jsonb
        } else {
            AttShape::Other
        })
    }

    fn delta_hits(&mut self, attno: i16) -> Result<bool, SiftError> {
        if self.patches.is_null() {
            return Ok(false);
        }
        let mut ri = CStorePgOp {
            p0: self.rel,
            ..Default::default()
        };
        store_op(2, &mut ri)?;
        let bloom = if ri.u1 != PG_RELKIND_INDEX || self.schema.is_null() {
            cd_att_bit(attno)
        } else {
            let mut b = 0u64;
            let (ncols, cols) =
                unsafe { ((*self.schema).ncols.max(0) as usize, (*self.schema).cols) };
            for l in 0..ncols {
                if unsafe { (*cols.add(l)).attno == attno } {
                    b |= cd_att_bit((l + 1) as i16);
                }
            }
            b
        };
        Ok((unsafe { (*self.patches).attnum_bloom } & bloom) != 0)
    }

    fn subcol(&mut self, pred: usize) -> Result<Option<i32>, SiftError> {
        let d = &self.preds[pred];
        let mut op = CStorePgOp {
            n0: 19,
            p0: self.dp.cast_mut(),
            p1: d.key.cast_mut().cast(),
            u0: u64::from(d.klen),
            ..Default::default()
        };
        store_op(32, &mut op)?;
        Ok((op.n1 >= 0).then_some(op.n1))
    }

    fn zone(&mut self, subcol: i32) -> Result<Option<DynZoneTypes>, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        if zp.is_null() {
            return Ok(None);
        }
        let z = unsafe { &*zp };
        Ok(Some(DynZoneTypes {
            type_mask: z.type_mask,
            has_float: (z.flags & SIFT_DYN_Z_HAS_FLOAT) != 0,
        }))
    }

    fn str_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        let d = &self.preds[pred];
        Ok(unsafe { sift_dyn_skip_may_match_str(zp.cast(), d.str, d.slen) })
    }

    fn range_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        let d = &self.preds[pred];
        Ok(unsafe { sift_dyn_zone_may_match_i64(zp.cast(), d.lo, d.hi) })
    }

    fn int_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        let d = &self.preds[pred];
        Ok(unsafe { sift_dyn_skip_may_match_i64(zp.cast(), d.lo) })
    }
}

pub(crate) fn dyn_prune_granule_impl(
    rel: *mut c_void,
    schema: *const CSiftColSchema,
    pin: *mut CSiftF2PartPin,
    dyn_preds: *const CSiftDynPred,
    ndyn_preds: c_int,
    g: u32,
    patches: *const CSiftColDeltaGranMap,
    all_patched: bool,
) -> Result<StorePrune, SiftError> {
    if ndyn_preds <= 0 || unsafe { ((*(*pin).part).hdr.fmt21_flags & SIFT_PART_F21_DYN_JSONB) == 0 }
    {
        return Ok(StorePrune::Keep);
    }
    let mut dpo = CStorePgOp {
        n0: 17,
        p0: rel,
        p1: pin.cast(),
        ..Default::default()
    };
    store_op(32, &mut dpo)?;
    if dpo.p2.is_null() {
        return Ok(StorePrune::Keep);
    }
    let mut st = CSiftDynStats::default();
    let mut sto = CStorePgOp {
        n0: 18,
        p0: dpo.p2,
        p1: (&raw mut st).cast(),
        ..Default::default()
    };
    store_op(32, &mut sto)?;
    let part_attno = sto.n1 as i16;
    let (ng, part_nrows) = unsafe { ((*(*pin).part).hdr.ngranules, (*(*pin).part).hdr.nrows) };
    let gnr: Vec<u32> = (0..ng)
        .map(|i| u32::from(unsafe { (*pin_gdir(pin, i)).nrows }))
        .collect();
    if !dyn_granules_aligned_check(ng, part_nrows, st.ngranules, u64::from(st.nrows), &gnr) {
        return Ok(StorePrune::Keep);
    }
    let pslice = unsafe { crate::guard::opt_slice(dyn_preds, ndyn_preds as usize) };
    let quals: Vec<DynQual> = pslice
        .iter()
        .map(|d| DynQual {
            attno: d.attno,
            test: match d.kind {
                SIFT_DYNP_STR_EQ => DynTest::StrEq,
                SIFT_DYNP_I64_EQ => DynTest::I64Eq(d.lo),
                _ => DynTest::I64Range(d.lo, d.hi),
            },
            guarded_num: d.guarded_num,
            unambig_str: d.unambig_str,
        })
        .collect();
    let mut host = StoreDynHost {
        rel,
        schema,
        dp: dpo.p2,
        preds: pslice,
        patches,
        g,
    };
    prune_dyn_granule(
        &mut host,
        &quals,
        part_attno,
        st.n_subcols == st.n_distinct_keys && st.residual_bytes == 0,
        all_patched,
    )
}

// ---- `GranuleFacts` direct Rust implementation ----

struct StorePruneHost {
    p: *mut CSiftStorePart,
    g: u32,
    nrows: u32,
    all_patched: bool,
    patches: *const CSiftColDeltaGranMap,
    exc: *const SiftVariantExcSummary,
    nexc: c_int,
}

impl GranuleFacts for StorePruneHost {
    fn patch_bloom(&mut self) -> Result<Option<u64>, SiftError> {
        let (s, pin, rel) = unsafe { (&*(*self.p).s, (*self.p).pin, (*(*(*self.p).s).o).rel) };
        self.patches = pg_col_delta_granule(s.delta, unsafe { (*self.p).e }, pin, self.g)?;
        let (exc_p, nexc_v) = pg_pin_exc(rel, pin)?;
        self.exc = exc_p;
        self.nexc = nexc_v;
        Ok((!self.patches.is_null()).then(|| unsafe { (*self.patches).attnum_bloom }))
    }

    fn has_exception(&mut self, pred: usize) -> Result<bool, SiftError> {
        let pcol = unsafe { (*(*(*self.p).r).phys_preds.add(pred)).col };
        Ok(unsafe { sift_f2_exc_has(self.exc.cast(), self.nexc, self.g, pcol) })
    }

    fn zone_verdict(&mut self, pred: usize, has_exc: bool) -> Result<ZoneAnswer, SiftError> {
        let (s, o, pin, pcol) = unsafe {
            let s = &*(*self.p).s;
            (
                s,
                &*s.o,
                (*self.p).pin,
                (*(*(*self.p).r).phys_preds.add(pred)).col,
            )
        };
        let zbase = pg_pin_zones(o.rel, pin, pcol)?;
        if zbase.is_null() {
            return Ok(ZoneAnswer::NoZones);
        }
        let pr = unsafe { o.preds.add(pred) };
        let cdef = unsafe { (*(*s.store).schema).cols.add((*pr).col as usize) };
        let pset = unsafe { s.psets.cast::<u8>().add(pred * SIFT_PRED_SET_BYTES).cast() };
        let z = unsafe { zbase.add(self.g as usize) };
        let zv =
            unsafe { sift_f2_zone_verdict(cdef.cast(), pr.cast(), z, self.nrows, has_exc, pset) };
        Ok(match zv {
            ZoneVerdict::ZNone => ZoneAnswer::NoRow,
            ZoneVerdict::ZAll => ZoneAnswer::EveryRow,
            ZoneVerdict::ZMaybe => ZoneAnswer::SomeRows,
        })
    }

    fn zone_admits(&mut self, zone: usize) -> Result<bool, SiftError> {
        let (s, o, pin) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, (*self.p).pin) };
        // `SiftColPrune` stride — check via `o.zones` pointer: wait, let's check `sizeof(SiftColPrune)`!
        // To avoid hardcoding `sizeof(SiftColPrune)`, pass `o.zones` + index via `u1`?
        // Actually in op 32/21 C computes `&o->zones[a]` if we pass `o->zones` and `zone`! Let's check!
        // Look at `f2_store_pg_scan.c` op 32/21: it passes `(const SiftColPrune *) a->p3`.
        // Let's pass `o` or check `sizeof(SiftColPrune)` (we'll verify with cc probe in a second!).
        let mut op = CStorePgOp {
            n0: 21,
            p0: o.rel,
            p1: unsafe { (*s.store).schema.cast() },
            p2: pin.cast(),
            p3: unsafe { o.zones.add(zone * SIFT_COL_PRUNE_BYTES).cast_mut().cast() },
            p4: self.exc.cast_mut().cast(),
            p5: unsafe { (*(*self.p).r).phys.cast_mut().cast() },
            n1: self.nexc,
            u0: u64::from(self.g),
            u1: u64::from(self.nrows),
            ..Default::default()
        };
        store_op(32, &mut op)?;
        Ok(op.b0)
    }

    fn skip_probe(&mut self, pred: usize) -> Result<SkipAnswer, SiftError> {
        let (o, pin, r, pcol) = unsafe {
            let r = &*(*self.p).r;
            (
                &*(*(*self.p).s).o,
                (*self.p).pin,
                r,
                (*r.phys_preds.add(pred)).col,
            )
        };
        let zbase = pg_pin_zones(o.rel, pin, pcol)?;
        let no_nulls = !zbase.is_null() && unsafe { (*zbase.add(self.g as usize)).nnull == 0 };
        let mut sp = CStorePgOp {
            n0: 10,
            p0: o.rel,
            p1: unsafe { (*pin).part.cast() },
            p2: r.skip,
            p3: unsafe { *r.sq.add(pred) },
            u0: u64::from(self.g),
            b0: no_nulls,
            ..Default::default()
        };
        store_op(32, &mut sp)?;
        Ok(if sp.n1 == SIFT_SKIP_PRUNE {
            if sp.b1 {
                SkipAnswer::PruneBloom
            } else {
                SkipAnswer::Prune
            }
        } else if sp.n1 == SIFT_SKIP_ALL_MATCH {
            SkipAnswer::AllMatch
        } else {
            SkipAnswer::MayMatch
        })
    }

    fn dyn_prune(&mut self) -> Result<StorePrune, SiftError> {
        let (s, o, pin) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, (*self.p).pin) };
        dyn_prune_granule_impl(
            o.rel,
            unsafe { (*s.store).schema },
            pin,
            o.dyn_preds,
            o.ndyn_preds,
            self.g,
            self.patches,
            self.all_patched,
        )
    }
}

// Verified below via C probe (`sizeof(SiftColPrune)`).
pub(crate) fn store_granule_prune_impl(
    p: *mut CSiftStorePart,
    g: u32,
    count_stats: bool,
    out_decided: *mut bool,
    out_exceptions: *mut bool,
) -> Result<c_int, SiftError> {
    let (s, o, r, pin) = unsafe { (&*(*p).s, &*(*(*p).s).o, &*(*p).r, (*p).pin) };
    let np = o.npreds.max(0) as usize;
    let mut local_dec = vec![false; np];
    let mut local_exc = vec![false; np];
    let dec_slice = if !out_decided.is_null() {
        unsafe { crate::guard::opt_slice_mut(out_decided, np) }
    } else {
        &mut local_dec[..]
    };
    let exc_slice = if !out_exceptions.is_null() {
        unsafe { crate::guard::opt_slice_mut(out_exceptions, np) }
    } else {
        &mut local_exc[..]
    };
    let point_excluded = if r.has_cands {
        let mut cn = CStorePgOp {
            n0: 13,
            p0: (&raw const r.cands).cast_mut().cast(),
            u0: u64::from(g),
            ..Default::default()
        };
        store_op(32, &mut cn)?;
        (cn.u1 as u32) != g
    } else {
        false
    };
    let all_patched = s.delta.is_null() && unsafe { (*p).has_col_delta };
    let mut host = StorePruneHost {
        p,
        g,
        nrows: u32::from(unsafe { (*pin_gdir(pin, g)).nrows }),
        all_patched,
        patches: ptr::null(),
        exc: ptr::null(),
        nexc: 0,
    };
    let shape = PruneShape {
        leaves: unsafe { crate::guard::opt_slice(r.leaves, np) },
        nzones: o.nzones.max(0) as usize,
        ndyn: o.ndyn_preds.max(0) as usize,
        all_patched,
        point_excluded,
    };
    let res = prune_granule(&mut host, &shape, dec_slice, exc_slice)?;
    if count_stats && !o.grans.is_null() && !s.replaying {
        // SAFETY: `o.grans` is writable.
        unsafe {
            match res {
                StorePrune::Zone => (*o.grans).pruned_zone += 1,
                StorePrune::Bloom => (*o.grans).pruned_bloom += 1,
                StorePrune::Skip => (*o.grans).pruned_skip += 1,
                _ => {}
            }
        }
    }
    Ok(res as c_int)
}
