use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;
use super::types::{
    CSiftChunkRef, CSiftColDeltaGranMap, CSiftDictPredCache, CSiftDynPred, CSiftDynStats,
    CSiftF2GranuleBuf, CSiftStorePart, CSiftStoreScan, PG_JSONBOID, PG_RELKIND_INDEX,
    SIFT_BIND_CF_STR, SIFT_BIND_EXT_OP, SIFT_BIND_FSST_OP, SIFT_BIND_UNDECIDED,
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN,
    SIFT_COL_CMP_PREFIX, SIFT_COL_PRUNE_BYTES, SIFT_COLS_INT, SIFT_DICT_KIND_FSST,
    SIFT_DICT_KIND_STR, SIFT_DV_MASK_WORDS, SIFT_DYN_Z_HAS_FLOAT, SIFT_PART_F21_DYN_JSONB,
    SIFT_PRED_SET_BYTES, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE, cd_att_bit, pg_alloc, pg_alloc0,
    pin_gdir,
};
use crate::f2::consts::{SIFT_DYNP_I64_EQ, SIFT_DYNP_STR_EQ};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::structs::{
    CSiftColSchema, CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry,
};
use crate::f2::storage::build::scan::types::CSiftCfiltPred;
use crate::f2::storage::codec::shred_dyn::{
    sift_dyn_skip_may_match_i64, sift_dyn_skip_may_match_str, sift_dyn_zone_may_match_i64,
};
use crate::f2::storage::col_delta::cd_anchor_of;
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::meta::lazy::{SiftConjunctInit, SiftLfOps};
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::prune::{sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::host::{
    CSiftStoreTimeWindow, sift_f2_cfilt_apply_res, sift_f2_undecided, sift_store_time_may_hold,
};
use crate::storage::store::pg::{
    pg_col_delta_granule, pg_dyn_subcol_zone, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc,
    pg_pin_zones,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_f2_part::store::filter::{
    AttShape, BoundPred, DynGranule, DynQual, DynTest, DynZoneTypes, GranuleFacts, PartFilter,
    PartShape, PruneShape, SiftPruneLeaf, SkipAnswer, StorePrune, ZoneAnswer, prepare_part,
    prune_dyn_granule, prune_granule,
};
use sift_f2_part::store::scan::dyn_granules_aligned_check;
use sift_f2_part::store::state::{PredChunkCand, plan_whole_granule_chunks};
use sift_host::SiftError;
use std::time::Instant;
#[inline]
fn colop_is_ext(op: c_int) -> bool {
    op >= 19
}
pub(crate) fn store_partition_dirty_impl(tv: &CSiftPartTailView, dirty: &mut [bool; 2]) {
    if !tv.has_col_delta {
        return;
    }
    let cd = cd_anchor_of(tv);
    dirty[0] = (cd.flags & SIFT_CDLA_DIRTY_TIME0) != 0;
    dirty[1] = (cd.flags & SIFT_CDLA_DIRTY_TIME1) != 0;
}
pub(crate) fn store_partition_in_window_impl(
    s: &CSiftStoreScan,
    tv: &CSiftPartTailView,
    e: &CSiftPartitionEntry,
    dirty: &[bool; 2],
) -> bool {
    unsafe {
        let key_sig = sift_f2_spec_key_sig((&raw const (*s.store).spec));
        let slab_ok = sift_f2_l0_bounds_wanted(
            core::ptr::from_ref(tv).cast(),
            s.ks.as_ptr().cast(),
            (&raw const s.tw),
            key_sig,
        );
        for k in 0..2 {
            let w = CSiftStoreTimeWindow {
                r#use: s.tw.ruse[k],
                lo: s.tw.lo[k],
                hi: s.tw.hi[k],
            };
            let ok = sift_store_time_may_hold(&w, true, e.time_min[k], e.time_max[k], dirty[k]);
            if !ok && !slab_ok {
                return false;
            }
        }
        sift_f2_entry_overlaps(core::ptr::from_ref(e).cast(), s.ks.as_ptr().cast())
    }
}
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
    unsafe {
        let gf = &*(ctx.cast::<StoreGranFilter>());
        let (r, rel, cs) = (
            &*(*gf.p).r,
            (*(*(*gf.p).s).o).rel,
            crate::guard::opt_slice(cols, ncols.max(0) as usize),
        );
        let mut chunks = Vec::with_capacity(cs.len());
        for &c in cs {
            let pcol = if !r.phys.is_null() {
                c_int::from(*r.phys.add(c as usize))
            } else {
                c
            };
            if pcol >= 0 {
                chunks.push(pcol + 1);
            }
        }
        pg_gbuf_ensure_chunks(rel, gf.gb, &chunks).unwrap_or(0)
    }
}
unsafe extern "C" fn store_gf_load_whole(
    ctx: *mut c_void,
    _g: u32,
    dense: bool,
    bytes: *mut u64,
) -> bool {
    sift_pg_base::ffi_catch_or!(false, {
        unsafe {
            let gf = &*(ctx.cast::<StoreGranFilter>());
            let (r, s, gb) = (&*(*gf.p).r, &*(*gf.p).s, &*gf.gb);
            let o = &*s.o;
            let np = o.npreds.max(0) as usize;
            let chunks_base = gb.view.hdr.add(1).cast::<CSiftChunkRef>();
            let phys_preds = sift_pg_base::guard::opt_slice(r.phys_preds, np);
            let decided = sift_pg_base::guard::opt_slice(r.decided, np);
            let exceptions = sift_pg_base::guard::opt_slice(r.exceptions, np);
            let cf_ok = sift_pg_base::guard::opt_slice(r.cf_ok, np);
            let cands: Vec<PredChunkCand> = (0..np)
                .map(|k| {
                    let pcol = phys_preds[k].col;
                    let c = pcol + 1;
                    let already = !gb.chunk_slices.is_null()
                        && pcol >= 0
                        && !(*gb.chunk_slices.add(c as usize)).is_null();
                    if !decided[k] && !exceptions[k] && cf_ok[k] && pcol >= 0 && !already {
                        let cref = &*chunks_base.add(c as usize);
                        PredChunkCand {
                            chunk_idx: c,
                            off: cref.off,
                            len: cref.len,
                            eligible: true,
                        }
                    } else {
                        PredChunkCand {
                            chunk_idx: 0,
                            off: 0,
                            len: 0,
                            eligible: false,
                        }
                    }
                })
                .collect();
            let Some(want) = plan_whole_granule_chunks(&cands, gb.gran_base, gb.prefix_len, dense)
            else {
                return false;
            };
            if want.is_empty() {
                return false;
            }
            let Ok(nbytes) = pg_gbuf_ensure_chunks(o.rel, gf.gb, &want) else {
                return false;
            };
            bytes.write(nbytes);
            true
        }
    })
}
unsafe extern "C" fn store_gf_runnable(ctx: *mut c_void, _g: u32, slot: c_int) -> bool {
    unsafe {
        let gf = &*(ctx.cast::<StoreGranFilter>());
        let r = &*(*gf.p).r;
        let k = slot as usize;
        !*r.decided.add(k) && !*r.exceptions.add(k) && *r.cf_ok.add(k)
    }
}
unsafe extern "C" fn store_gf_eval(
    ctx: *mut c_void,
    _g: u32,
    slot: c_int,
    nrows: u32,
    active: *mut u64,
    nactive: *mut u32,
) -> bool {
    unsafe {
        let gf = &*(ctx.cast::<StoreGranFilter>());
        let r = &mut *(*gf.p).r;
        let mut mask = [0u64; SIFT_DV_MASK_WORDS + 2];
        let mut recheck = [0u64; SIFT_DV_MASK_WORDS + 2];
        let Ok((op_status, op_recheck_needed)) = crate::storage::store::filter::filter_compressed(
            (&raw const (*gf.gb).view).cast(),
            r.cf.add(slot as usize).cast(),
            active.cast(),
            mask.as_mut_ptr().cast(),
            recheck.as_mut_ptr().cast(),
        ) else {
            return false;
        };
        sift_f2_cfilt_apply_res(
            op_status as u32,
            mask.as_mut_ptr(),
            recheck.as_ptr(),
            op_recheck_needed,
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
    unsafe {
        let gf = &*(ctx.cast::<StoreGranFilter>());
        let r = &*(*gf.p).r;
        let pcol = if !r.phys.is_null() {
            c_int::from(*r.phys.add(col as usize))
        } else {
            col
        };
        if pcol < 0 {
            return 0;
        }
        {
            let chunks_base = (*gf.gb).view.hdr.add(1).cast::<CSiftChunkRef>();
            (*chunks_base.add((pcol + 1) as usize)).len
        }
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
    unsafe {
        let (o, schema, cx) = (&*(*s).o, &*(*(*s).store).schema, (*s).cx);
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
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        for k in 0..np {
            let pr = o.preds.add(k);
            let Some(d) = sv.col((*pr).col as usize) else {
                continue;
            };
            let comp_compiled = crate::storage::store::filter::compile_filter(
                cf.add(k).cast(),
                core::ptr::from_ref(d).cast(),
                pr.cast_mut().cast(),
            )?;
            cf_ok.add(k).write(comp_compiled);
            init[k].col = (*pr).col;
            let d_store = d.store;
            (init[k].pass_prior, init[k].cpu_ns_row) = super::op_dispatch_scan::colop_prior(
                (*pr).op,
                if d_store == SIFT_COLS_INT { 0.3 } else { 2.0 },
                0.05,
            );
        }
        (*s).cf = cf;
        (*s).cf_ok = cf_ok;
        crate::storage::store::filter::init_filter(
            (&raw mut (*s).lf).cast(),
            (&raw const STORE_LF_OPS).cast_mut().cast(),
            ptr::null_mut(),
            init.as_ptr().cast_mut().cast(),
            o.npreds,
        )
    }
}
struct StorePartHost {
    p: *mut CSiftStorePart,
    part_att_bloom: u64,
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
            (*cf).pred = pp;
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
            if ok && (*cf).str {
                flags |= SIFT_BIND_CF_STR;
            }
            let sv = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema);
            if flags != 0
                && let Some(cdef) = sv.and_then(|sv| sv.col_ptr(pr.col as usize))
                && sift_f2_undecided(cdef.cast(), core::ptr::from_ref(pr).cast())
            {
                flags |= SIFT_BIND_UNDECIDED;
            }
            if pr.op == SIFT_COL_CMP_EQ as i32
                || pr.op == SIFT_COL_CMP_IN as i32
                || pr.op == SIFT_COL_CMP_PREFIX as i32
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
        let dp_cache = crate::storage::store::filter::prepare_dict(ppred.cast(), dict_p.cast())?;
        let dc = dp_cache.cast::<CSiftDictPredCache>();
        unsafe {
            (*(*(*self.p).r).cf.add(pred)).part = dc.cast();
            Ok(Some(u64::from((*dc).n_matches) + u64::from((*dc).n_maybe)))
        }
    }
    fn load_fsst(&mut self, pred: usize) -> Result<(), SiftError> {
        let (ppred, dict_p) = self.load_pred_dict(pred, SIFT_DICT_KIND_FSST as i32)?;
        if !dict_p.is_null() {
            let fp_cache =
                crate::storage::store::filter::prepare_fsst(ppred.cast(), dict_p.cast())?;
            unsafe { (*(*(*self.p).r).cf.add(pred)).fsst_part = fp_cache };
        }
        Ok(())
    }
    fn open_skip(&mut self) -> Result<bool, SiftError> {
        let (rel, part) = unsafe { ((*(*(*self.p).s).o).rel, (*(*self.p).pin).part) };
        let op_skip = crate::storage::store::filter::open_skip(rel, part)?;
        unsafe { (*(*self.p).r).skip = op_skip };
        Ok(!op_skip.is_null())
    }
    fn skip_query(&mut self, pred: usize) -> Result<(), SiftError> {
        let query = unsafe {
            let s = &*(*self.p).s;
            let r = &*(*self.p).r;
            let col = (*(*s.o).preds.add(pred)).col as usize;
            let cdef = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
                .and_then(|sv| sv.col_ptr(col))
                .unwrap_or(ptr::null());
            crate::storage::store::filter::skip_query(
                r.skip.cast(),
                cdef.cast(),
                r.phys_preds.add(pred).cast(),
                (*r.cf.add(pred)).part.cast(),
                s.psets.cast::<u8>().add(pred * SIFT_PRED_SET_BYTES).cast(),
            )
        }?;
        unsafe { (*(*self.p).r).sq.add(pred).write(query.cast()) };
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
        let pp_dir = crate::storage::store::filter::point_dir(rel, pin.cast())?;
        if !pp_dir.is_null() {
            let pc_found = crate::storage::store::filter::point_candidates(
                rel,
                unsafe { (*pin).part },
                pp_dir,
                schema.cast(),
                preds.cast_mut().cast(),
                pcx,
                npreds,
                cands_ptr.cast(),
            )?;
            if pc_found {
                unsafe { (*(*self.p).r).has_cands = true };
            }
        }
        Ok(())
    }
    fn seed_order(&mut self) -> Result<(), SiftError> {
        unsafe {
            let s = &mut *(*self.p).s;
            let o = &*s.o;
            crate::storage::store::filter::seed_filter(
                o.rel,
                (*(*self.p).pin).part,
                (*self.p).d.cast_mut().cast(),
                o.preds.cast_mut().cast(),
                (&raw mut s.lf.af).cast(),
                o.npreds,
            )
        }
    }
    fn pred_patched(&self, pred: usize) -> bool {
        if self.part_att_bloom == 0 {
            return false;
        }
        unsafe {
            let s = &*(*self.p).s;
            let col = (*(*s.o).preds.add(pred)).col as usize;
            let attno = *(*s.store).leaf_attno.add(col);
            attno <= 0 || (self.part_att_bloom & cd_att_bit(attno)) != 0
        }
    }
}
pub(crate) fn store_filter_part_init(p: *mut CSiftStorePart) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, r, pcx) = (&*(*p).s, &*(*(*p).s).o, &mut *(*p).r, (*p).cx);
        let np = o.npreds.max(0) as usize;
        r.decided = pg_alloc0(pcx, np.max(1))?.cast();
        r.exceptions = pg_alloc0(pcx, np.max(1))?.cast();
        if np == 0 {
            return Ok(true);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
        let res = (|| -> Result<bool, SiftError> {
            r.phys_preds = pg_alloc(pcx, np * size_of::<CColPred>())?.cast();
            r.cf = pg_alloc(pcx, np * size_of::<CSiftCfiltPred>())?.cast();
            r.cf_ok = pg_alloc0(pcx, np)?.cast();
            r.sq = pg_alloc0(pcx, np * size_of::<usize>())?.cast();
            r.leaves = pg_alloc(pcx, np * size_of::<SiftPruneLeaf>())?.cast();
            let (exc_p, nexc_v) = pg_pin_exc(o.rel, (*p).pin)?;
            let exc = crate::guard::opt_slice(exc_p, nexc_v.max(0) as usize);
            let part_att_bloom = if (*p).has_col_delta {
                let mut pred_bloom = 0u64;
                let mut all_mapped = true;
                for k in 0..np {
                    let col = (*o.preds.add(k)).col as usize;
                    let attno = *(*s.store).leaf_attno.add(col);
                    if attno > 0 {
                        pred_bloom |= cd_att_bit(attno);
                    } else {
                        all_mapped = false;
                    }
                }
                if all_mapped {
                    super::scan_part::store_part_att_bloom(p, pred_bloom)?
                } else {
                    u64::MAX
                }
            } else {
                0
            };
            let mut host = StorePartHost { p, part_att_bloom };
            let shape = PartShape {
                npreds: np,
                exceptions: exc,
                has_col_delta: (*p).has_col_delta,
                remapped: !(*(*p).pin).col_map.is_null(),
                replaying: s.replaying,
                unseeded: s.lf.af.granules_seen == 0,
            };
            let possible = prepare_part(&mut host, &shape)?;
            for k in 0..np {
                let col = (*o.preds.add(k)).col as usize;
                let attno = *(*s.store).leaf_attno.add(col);
                r.leaves.add(k).write(SiftPruneLeaf {
                    att_bit: cd_att_bit(attno),
                    phys_col: (*r.phys_preds.add(k)).col,
                    has_query: !(*r.sq.add(k)).is_null(),
                });
            }
            Ok(possible)
        })();
        drop(_mcxt);
        res
    }
}
struct StoreDynHost<'a> {
    rel: *mut sift_abi::HostRel,
    schema: *const CSiftColSchema,
    dp: *const c_void,
    preds: &'a [CSiftDynPred],
    patches: *const CSiftColDeltaGranMap,
    g: u32,
}
impl DynGranule for StoreDynHost<'_> {
    fn natts(&mut self) -> Result<i16, SiftError> {
        let ri_natts = unsafe { super::types::sift_store_natts(self.rel) };
        Ok(ri_natts as i16)
    }
    fn att_shape(&mut self, attno: i16) -> Result<AttShape, SiftError> {
        let ri_natts = unsafe { super::types::sift_store_natts(self.rel) };
        let natts = ri_natts.max(0) as usize;
        let mut f = vec![super::types::CStoreAttField::default(); natts.max(1)];
        unsafe { super::types::sift_store_attributes(self.rel, f.as_mut_ptr().cast()) };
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
        let ri_kind = unsafe { super::types::sift_store_kind(self.rel) };
        let bloom = if ri_kind != PG_RELKIND_INDEX || self.schema.is_null() {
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
        let op_subcol = crate::storage::store::filter::find_subcol(
            self.dp.cast_mut().cast(),
            d.key.cast_mut().cast(),
            u64::from(d.klen),
        )?;
        Ok((op_subcol >= 0).then_some(op_subcol))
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
        Ok(unsafe { sift_dyn_skip_may_match_str(zp, d.str, d.slen) })
    }
    fn range_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        let d = &self.preds[pred];
        Ok(unsafe { sift_dyn_zone_may_match_i64(zp, d.lo, d.hi) })
    }
    fn int_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let zp = pg_dyn_subcol_zone(self.dp, subcol, self.g)?;
        let d = &self.preds[pred];
        Ok(unsafe { sift_dyn_skip_may_match_i64(zp, d.lo) })
    }
}

pub(crate) fn dyn_prune_granule_impl(
    rel: *mut sift_abi::HostRel,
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
    let dpo_dynamic = crate::storage::store::filter::pin_dynamic(rel, pin.cast())?;
    if dpo_dynamic.is_null() {
        return Ok(StorePrune::Keep);
    }
    let mut st = CSiftDynStats::default();
    let sto_attno =
        crate::storage::store::filter::dynamic_stats(dpo_dynamic.cast(), (&raw mut st).cast())?;
    let part_attno = sto_attno as i16;
    let (ng, part_nrows) = unsafe { ((*(*pin).part).hdr.ngranules, (*(*pin).part).hdr.nrows) };
    let gnr: Vec<u32> = (0..ng)
        .map(|i| u32::from(unsafe { (*pin_gdir(pin, i)).nrows }))
        .collect();
    if !dyn_granules_aligned_check(ng, part_nrows, st.ngranules, u64::from(st.nrows), &gnr) {
        return Ok(StorePrune::Keep);
    }
    let pslice = unsafe { crate::guard::opt_slice(dyn_preds, ndyn_preds.max(0) as usize) };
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
        dp: dpo_dynamic,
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
        unsafe {
            let (s, o, pin, pcol) = {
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
            let pr = o.preds.add(pred);
            let cdef = crate::f2::storage::abi::ColSchemaRef::from_ptr((*s.store).schema)
                .and_then(|sv| sv.col_ptr((*pr).col as usize))
                .unwrap_or(ptr::null());
            let (pset, z) = (
                s.psets.byte_add(pred * SIFT_PRED_SET_BYTES).cast(),
                zbase.add(self.g as usize),
            );
            let zv = sift_f2_zone_verdict(cdef.cast(), pr.cast(), z, self.nrows, has_exc, pset);
            Ok(match zv {
                ZoneVerdict::ZNone => ZoneAnswer::NoRow,
                ZoneVerdict::ZAll => ZoneAnswer::EveryRow,
                ZoneVerdict::ZMaybe => ZoneAnswer::SomeRows,
            })
        }
    }
    fn zone_admits(&mut self, zone: usize) -> Result<bool, SiftError> {
        let (s, o, pin) = unsafe { (&*(*self.p).s, &*(*(*self.p).s).o, (*self.p).pin) };
        let op_admitted = crate::storage::store::filter::zone_admits(
            o.rel,
            unsafe { (*s.store).schema.cast() },
            pin.cast(),
            unsafe { o.zones.add(zone * SIFT_COL_PRUNE_BYTES).cast_mut().cast() },
            self.exc.cast_mut().cast(),
            unsafe { (*(*self.p).r).phys.cast_mut().cast() },
            self.nexc,
            u64::from(self.g),
            u64::from(self.nrows),
        )?;
        Ok(op_admitted)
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
        let (sp_status, sp_bloom) = crate::storage::store::filter::probe_skip(
            o.rel,
            unsafe { (*pin).part },
            r.skip.cast(),
            unsafe { *r.sq.add(pred).cast() },
            u64::from(self.g),
            no_nulls,
        )?;
        Ok(if sp_status == SIFT_SKIP_PRUNE {
            if sp_bloom {
                SkipAnswer::PruneBloom
            } else {
                SkipAnswer::Prune
            }
        } else if sp_status == SIFT_SKIP_ALL_MATCH {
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
        let cn_next = crate::storage::store::filter::next_candidate(
            (&raw const r.cands).cast_mut().cast(),
            u64::from(g),
        )?;
        (cn_next as u32) != g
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
        unsafe {
            match res {
                StorePrune::Zone => (*o.grans).pruned_zone += 1,
                StorePrune::Bloom => (*o.grans).pruned_bloom += 1,
                StorePrune::Skip => (*o.grans).pruned_skip += 1,
                _ => {}
            }
        }
    }
    Ok(res as i32)
}
