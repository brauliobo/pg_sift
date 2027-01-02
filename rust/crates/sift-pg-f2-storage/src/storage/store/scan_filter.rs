use super::op_dispatch::cmap_direct_col as sift_cmap_direct_col;
use super::types::{
    CSiftChunkRef, CSiftColDeltaGranMap, CSiftDynPred, CSiftF2GranuleBuf, CSiftStorePart, CSiftStoreScan, PG_JSONBOID,
    PG_RELKIND_INDEX, SIFT_BIND_CF_STR, SIFT_BIND_EXT_OP, SIFT_BIND_FSST_OP, SIFT_BIND_UNDECIDED,
    SIFT_CDLA_DIRTY_TIME0, SIFT_CDLA_DIRTY_TIME1, SIFT_COL_CMP_EQ, SIFT_COL_CMP_IN, SIFT_COL_CMP_PREFIX, SIFT_COLS_INT,
    SIFT_DICT_KIND_FSST, SIFT_DICT_KIND_STR, SIFT_PART_F21_DYN_JSONB, SIFT_SKIP_ALL_MATCH, SIFT_SKIP_PRUNE, cd_att_bit,
    pin_gdir,
};
use crate::f2::consts::{SIFT_DYNP_I64_EQ, SIFT_DYNP_STR_EQ};
use crate::f2::storage::abi::base::CColPred;
use crate::f2::storage::abi::granule_gp::CCfiltPred;
use crate::f2::storage::abi::structs::{CSiftF2PartPin, CSiftPartTailView, CSiftPartitionEntry};
use crate::f2::storage::build::scan::types::CSiftCfiltPred;
use crate::f2::storage::col_delta::cd_anchor_of;
use crate::f2::storage::l0::zone_verdict::{ZoneVerdict, sift_f2_zone_verdict};
use crate::f2::storage::meta::adaptive::SiftAdaptiveFilter;
use crate::f2::storage::meta::lazy::{GranuleConjuncts, filter_granule};
use crate::f2::storage::part::pin_scan::pin_dyn_part;
use crate::f2::storage::part::pin_scan::sift_f2_exc_has;
use crate::f2::storage::part::prune::{sift_f2_entry_overlaps, sift_f2_l0_bounds_wanted};
use crate::f2::storage::root::entry::sift_f2_spec_key_sig;
use crate::host::{CSiftStoreTimeWindow, SiftConjunctInit};
use crate::storage::store::pg::{
    pg_col_delta_granule, pg_gbuf_ensure_chunks, pg_part_dict_load, pg_pin_exc, pg_pin_zones,
};
use core::ffi::c_int;

use core::ptr;
use sift_f2_part::prune::SiftVariantExcSummary;
use sift_f2_part::store::filter::{
    AttShape, BoundPred, DynGranule, DynQual, DynTest, DynZoneTypes, GranuleFacts, PartFilter, PartShape, PruneShape,
    SiftPruneLeaf, SkipAnswer, StorePrune, ZoneAnswer, prepare_part, prune_dyn_granule, prune_granule,
};
use sift_f2_part::store::scan::dyn_granules_aligned_check;
use sift_f2_part::store::state::PredChunk;
use sift_host::SiftError;
use sift_shred::dyn_jsonb::{DynPart, DynZone};
#[inline]
fn colop_is_ext(op: c_int) -> bool {
    op >= 19
}
pub fn store_partition_dirty_impl(tv: &CSiftPartTailView, dirty: &mut [bool; 2]) {
    if !tv.has_col_delta {
        return;
    }
    let cd = cd_anchor_of(tv);
    dirty[0] = (cd.flags & SIFT_CDLA_DIRTY_TIME0) != 0;
    dirty[1] = (cd.flags & SIFT_CDLA_DIRTY_TIME1) != 0;
}
pub fn store_partition_in_window_impl(
    s: &CSiftStoreScan,
    tv: &CSiftPartTailView,
    e: &CSiftPartitionEntry,
    dirty: &[bool; 2],
) -> bool {
    unsafe {
        let sv = s.view();
        let key_sig = sift_f2_spec_key_sig(&raw const sv.store.spec);
        let slab_ok = sift_f2_l0_bounds_wanted(
            core::ptr::from_ref(tv).cast(),
            core::ptr::from_ref(&s.ks).cast(),
            &raw const s.tw,
            key_sig,
        );
        for k in 0..2 {
            let w = CSiftStoreTimeWindow { r#use: s.tw.ruse[k], lo: s.tw.lo[k], hi: s.tw.hi[k] };
            let ok = (crate::host::bindings().agg.sift_store_time_may_hold)(
                &w,
                true,
                e.time_min[k],
                e.time_max[k],
                dirty[k],
            );
            if !ok && !slab_ok {
                return false;
            }
        }
        sift_f2_entry_overlaps(e, &*core::ptr::from_ref(&s.ks).cast())
    }
}
/// The predicates of a store scan on the granule that the part has open.
struct StoreConjuncts<'a> {
    rel: &'a sift_abi::HostRel,
    gb: &'a mut CSiftF2GranuleBuf,
    preds: &'a [CColPred],
    compiled: &'a [CSiftCfiltPred],
    usable: &'a [bool],
    exceptions: &'a [bool],
    decided: &'a mut [bool],
}
impl GranuleConjuncts for StoreConjuncts<'_> {
    fn runnable(&self, slot: usize) -> bool {
        !self.decided[slot] && !self.exceptions[slot] && self.usable[slot]
    }
    fn missing_chunk(&self, slot: usize) -> Option<PredChunk> {
        let chunk_idx = self.preds[slot].col + 1;
        // SAFETY: the buffer has a slice and a chunk reference for each column of the part and for the row addresses.
        unsafe {
            let at = usize::try_from(chunk_idx).ok().filter(|&at| at > 0)?;
            let slices = self.gb.chunk_slices.get();
            if !slices.is_null() && !(*slices.add(at)).is_null() {
                return None;
            }
            let chunk = &*self.gb.view.hdr.add(1).cast::<CSiftChunkRef>().add(at);
            Some(PredChunk { chunk_idx, off: chunk.off, len: chunk.len })
        }
    }
    fn placement(&self) -> (u64, u32) {
        (self.gb.gran_base.get(), self.gb.prefix_len.get())
    }
    fn load(&mut self, chunks: &[c_int]) -> Result<u64, SiftError> {
        pg_gbuf_ensure_chunks(self.rel, self.gb, chunks)
    }
    fn view(&self) -> &sift_pg_col::host::types::CGranuleView {
        &self.gb.view
    }
    fn compiled(&self, slot: usize) -> &CCfiltPred {
        self.compiled[slot].kernel()
    }
    fn ran(&mut self, slot: usize, decided: bool) {
        self.decided[slot] = decided;
    }
}
pub(crate) fn store_filter_chunks(p: &CSiftStorePart, active: &mut [u64]) -> Result<u32, SiftError> {
    // SAFETY: the part has a granule open, and arrays with an entry for each predicate of its scan.
    unsafe {
        let pv = p.view();
        let np = pv.sv.preds.len();
        let rm = p.read_mut().view_mut(np, 0);
        let Some(gb) = rm.gb else {
            return Err(SiftError::invariant("missing granule buffer"));
        };
        let nrows = gb.nrows as u32;
        let mut granule = StoreConjuncts {
            rel: pv.sv.rel,
            gb,
            preds: rm.phys_preds,
            compiled: rm.cf,
            usable: rm.cf_ok,
            exceptions: rm.exceptions,
            decided: rm.decided,
        };
        filter_granule(&mut p.scan_mut().order, &mut granule, nrows, active)
    }
}
pub(crate) fn store_filter_compile(s: &mut CSiftStoreScan) -> Result<(), SiftError> {
    unsafe {
        let (o, schema, cx) = (&*s.o, &*(*s.store).schema, s.cx);
        let np = o.npreds.max(0) as usize;
        let cf = sift_pg_base::pg::mem::alloc_typed_in::<CSiftCfiltPred>(cx, np.max(1), true)?;
        let cf_ok = sift_pg_base::pg::mem::alloc_typed_in::<bool>(cx, np.max(1), true)?;
        let mut init =
            vec![
                SiftConjunctInit { col: 0, barrier_group: 0, pass_prior: 0.0, io_bytes_row: 0.0, cpu_ns_row: 0.0 };
                np
            ];
        let sv = crate::f2::storage::abi::ColSchemaRef::from_ref(schema);
        for k in 0..np {
            let pr = o.preds.add(k);
            let Some(d) = sv.col((*pr).col as usize) else {
                continue;
            };
            let comp_compiled = crate::storage::store::filter::compile_filter(&mut *cf.add(k), d, &*pr)?;
            cf_ok.add(k).write(comp_compiled);
            init[k].col = (*pr).col;
            let d_store = d.store;
            (init[k].pass_prior, init[k].cpu_ns_row) =
                super::op_dispatch_scan::colop_prior((*pr).op, if d_store == SIFT_COLS_INT { 0.3 } else { 2.0 }, 0.05);
        }
        s.cf = cf;
        s.cf_ok = cf_ok;
        s.order = SiftAdaptiveFilter::new(cx.as_ref(), &init)?;
        Ok(())
    }
}
struct StorePartHost<'a> {
    p: &'a CSiftStorePart,
    part_att_bloom: u64,
}
impl StorePartHost<'_> {
    fn load_pred_dict(
        &self,
        pred: usize,
        kind: c_int,
    ) -> Result<(&CColPred, Option<&super::types::CSiftPartDict>), SiftError> {
        unsafe {
            let pv = self.p.view();
            let pp = &pv.read.view(pv.sv.preds.len(), 0, 0).phys_preds[pred];
            let dict = pg_part_dict_load(pv.sv.rel, pv.part()?, pp.col, kind)?;
            Ok((pp, dict))
        }
    }
}
impl PartFilter for StorePartHost<'_> {
    fn bind(&mut self, pred: usize) -> Result<Option<BoundPred>, SiftError> {
        unsafe {
            let pv = self.p.view();
            let np = pv.sv.preds.len();
            let pr = &pv.sv.preds[pred];
            let pcol = sift_cmap_direct_col(pv.col_map.map(|m| m), pr.col);
            let rm = self.p.read_mut().view_mut(np, 0);
            rm.phys_preds[pred] = *pr;
            rm.phys_preds[pred].col = pcol;
            let cf = &mut rm.cf[pred];
            *cf = pv.sv.cf[pred];
            cf.pred = &raw mut rm.phys_preds[pred];
            cf.part = ptr::null_mut();
            cf.fsst_part = ptr::null_mut();
            let ok = pv.sv.cf_ok[pred] && pcol >= 0;
            rm.cf_ok[pred] = ok;
            if pcol < 0 {
                return Ok(None);
            }
            let mut flags = if colop_is_ext(pr.op) { SIFT_BIND_EXT_OP } else { 0 };
            if ok && cf.str {
                flags |= SIFT_BIND_CF_STR;
            }
            if flags != 0
                && let Some(cdef) = pv.sv.schema.and_then(|sv| sv.col(pr.col as usize))
                && (crate::host::bindings().agg.sift_f2_undecided)(
                    ptr::from_ref(cdef).cast(),
                    core::ptr::from_ref(pr).cast(),
                )
            {
                flags |= SIFT_BIND_UNDECIDED;
            }
            if pr.op == SIFT_COL_CMP_EQ as i32 || pr.op == SIFT_COL_CMP_IN as i32 || pr.op == SIFT_COL_CMP_PREFIX as i32
            {
                flags |= SIFT_BIND_FSST_OP;
            }
            Ok(Some(BoundPred { phys_col: pcol as u32, flags }))
        }
    }
    fn load_dict(&mut self, pred: usize) -> Result<Option<u64>, SiftError> {
        let (ppred, Some(dict)) = self.load_pred_dict(pred, c_int::from(SIFT_DICT_KIND_STR))? else {
            return Ok(None);
        };
        // SAFETY: `ppred` and `dict` are live for this part's filter context.
        unsafe {
            let np = self.p.view().sv.preds.len();
            let dc = crate::storage::store::filter::prepare_dict(ppred, dict)?;
            self.p.read_mut().view_mut(np, 0).cf[pred].part = ptr::from_ref(dc).cast_mut().cast();
            Ok(Some(u64::from(dc.n_matches) + u64::from(dc.n_maybe)))
        }
    }
    fn load_fsst(&mut self, pred: usize) -> Result<(), SiftError> {
        if let (ppred, Some(dict)) = self.load_pred_dict(pred, SIFT_DICT_KIND_FSST as i32)? {
            // SAFETY: `ppred` and `dict` are live for this part's filter context.
            unsafe {
                let np = self.p.view().sv.preds.len();
                let fp_cache = crate::storage::store::filter::prepare_fsst(ppred, dict)?;
                self.p.read_mut().view_mut(np, 0).cf[pred].fsst_part = fp_cache.as_ptr().cast();
            }
        }
        Ok(())
    }
    fn open_skip(&mut self) -> Result<bool, SiftError> {
        // SAFETY: `o.rel` is open and `pin.part` is live for this part scan.
        let op_skip = unsafe {
            let pv = self.p.view();
            let skip = crate::storage::part::skip_probe::open_skip_reader(pv.sv.rel, pv.part()?)?
                .map_or(ptr::null_mut(), |skip| skip.into_raw().cast());
            self.p.read_mut().skip = skip;
            skip
        };
        Ok(!op_skip.is_null())
    }
    fn skip_query(&mut self, pred: usize) -> Result<(), SiftError> {
        let query = unsafe {
            let pv = self.p.view();
            let np = pv.sv.preds.len();
            let rv = pv.read.view(np, 0, 0);
            let col = pv.sv.preds[pred].col as usize;
            let cdef = pv.sv.schema.and_then(|sv| sv.col(col));
            let cache = rv.cf[pred].part.cast::<crate::f2::storage::abi::base::CDictPredCache>().as_ref();
            let set = pv.scan.pset_mut(pred);
            crate::storage::store::filter::skip_query(
                &mut *pv.read.skip.cast(),
                cdef.map(|d| d),
                &rv.phys_preds[pred],
                cache.map(|c| c),
                set,
            )
        }?;
        unsafe { self.p.read_mut().sq.add(pred).write(sift_pg_base::pg::borrow::PgRefOpt::as_ptr(query).cast()) };
        Ok(())
    }
    fn point_candidates(&mut self) -> Result<(), SiftError> {
        // SAFETY: `o.rel` is open and scan/pin pointers remain live during part init.
        unsafe {
            let pv = self.p.view();
            let pp_dir = crate::storage::store::filter::point_dir(pv.sv.rel, self.p.pin_mut()?)?;
            if let Some(pp_dir) = pp_dir {
                if crate::storage::store::filter::point_candidates(
                    pv.sv.rel,
                    pv.part()?,
                    pp_dir,
                    &*pv.sv.store.schema,
                    pv.sv.preds,
                    pv.cx,
                    &mut self.p.read_mut().cands,
                )? {
                    self.p.read_mut().has_cands = true;
                }
            }
        }
        Ok(())
    }
    fn seed_order(&mut self) -> Result<(), SiftError> {
        unsafe {
            let pv = self.p.view();
            crate::storage::store::filter::seed_filter(
                pv.sv.rel,
                pv.part()?,
                pv.desc,
                pv.sv.preds,
                &mut self.p.scan_mut().order,
            )
        }
    }
    fn pred_patched(&self, pred: usize) -> bool {
        if self.part_att_bloom == 0 {
            return false;
        }
        let sv = self.p.view().sv;
        let attno = sv.leaf_attno[sv.preds[pred].col as usize];
        attno <= 0 || (self.part_att_bloom & cd_att_bit(attno)) != 0
    }
}
pub(crate) fn store_filter_part_init(p: &mut CSiftStorePart) -> Result<bool, SiftError> {
    unsafe {
        let (s, o, r, pcx) = (&*p.s, &*(*p.s).o, &mut *p.r, p.cx);
        let np = o.npreds.max(0) as usize;
        r.decided = sift_pg_base::pg::mem::alloc_typed_in::<u8>(pcx, np.max(1), true)?.cast();
        r.exceptions = sift_pg_base::pg::mem::alloc_typed_in::<u8>(pcx, np.max(1), true)?.cast();
        if np == 0 {
            return Ok(true);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(pcx);
        let res = (|| -> Result<bool, SiftError> {
            r.phys_preds = sift_pg_base::pg::mem::alloc_typed_in::<CColPred>(pcx, np, false)?.cast();
            r.cf = sift_pg_base::pg::mem::alloc_typed_in::<CSiftCfiltPred>(pcx, np, false)?.cast();
            r.cf_ok = sift_pg_base::pg::mem::alloc_typed_in::<u8>(pcx, np, true)?.cast();
            r.sq = sift_pg_base::pg::mem::alloc_typed_in::<usize>(pcx, np, true)?.cast();
            r.leaves = sift_pg_base::pg::mem::alloc_typed_in::<SiftPruneLeaf>(pcx, np, false)?.cast();
            let exc = pg_pin_exc(&*o.rel, &mut *p.pin)?;
            let part_att_bloom = if p.has_col_delta {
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
                if all_mapped { super::scan_part::store_part_att_bloom(p, pred_bloom)? } else { u64::MAX }
            } else {
                0
            };
            let mut host = StorePartHost { p, part_att_bloom };
            let shape = PartShape {
                npreds: np,
                exceptions: exc,
                has_col_delta: p.has_col_delta,
                remapped: !(*p.pin).col_map.is_null(),
                replaying: s.replaying,
                unseeded: s.order.granules_seen() == 0,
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
    rel: &'a sift_abi::HostRel,
    schema: Option<crate::storage::abi::ColSchemaRef<'a>>,
    part: &'a DynPart,
    preds: &'a [CSiftDynPred],
    patches: Option<u64>,
    g: u32,
}
impl StoreDynHost<'_> {
    fn zone_of(&self, subcol: i32) -> Option<&DynZone> {
        self.part.subcol_zone(usize::try_from(subcol).ok()?, self.g)
    }
}
impl DynGranule for StoreDynHost<'_> {
    fn natts(&mut self) -> Result<i16, SiftError> {
        let ri_natts = super::types::sift_store_natts(self.rel);
        Ok(ri_natts as i16)
    }
    fn att_shape(&mut self, attno: i16) -> Result<AttShape, SiftError> {
        let ri_natts = super::types::sift_store_natts(self.rel);
        let natts = ri_natts.max(0) as usize;
        let mut f = vec![super::types::CStoreAttField::default(); natts.max(1)];
        // SAFETY: `self.rel` is open for the duration of the scan.
        super::types::sift_store_attributes(self.rel, &mut f);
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
        let Some(patches) = self.patches else { return Ok(false) };
        let bloom = match self.schema {
            Some(schema) if super::types::sift_store_kind(self.rel) == PG_RELKIND_INDEX => {
                schema.attr_delta_bits(attno)
            }
            _ => cd_att_bit(attno),
        };
        Ok(patches & bloom != 0)
    }
    fn subcol(&mut self, pred: usize) -> Result<Option<i32>, SiftError> {
        let d = &self.preds[pred];
        let key = unsafe { crate::guard::opt_slice(d.key.cast(), d.klen as usize) };
        Ok(self.part.find_subcol(key).map(|subcol| subcol as i32))
    }
    fn zone(&mut self, subcol: i32) -> Result<Option<DynZoneTypes>, SiftError> {
        let types = |zone: &DynZone| DynZoneTypes { type_mask: zone.type_mask, has_float: zone.has_float() };
        Ok(self.zone_of(subcol).map(types))
    }
    fn str_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let d = &self.preds[pred];
        let value = unsafe { crate::guard::opt_slice(d.str.cast(), d.slen as usize) };
        Ok(self.zone_of(subcol).is_some_and(|zone| zone.may_hold_str(value)))
    }
    fn range_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let d = &self.preds[pred];
        Ok(self.zone_of(subcol).is_some_and(|zone| zone.may_hold_range(d.lo, d.hi)))
    }
    fn int_may_match(&mut self, pred: usize, subcol: i32) -> Result<bool, SiftError> {
        let d = &self.preds[pred];
        Ok(self.zone_of(subcol).is_some_and(|zone| zone.may_hold_i64(d.lo)))
    }
}

pub(crate) fn dyn_prune_granule_impl(
    rel: &sift_abi::HostRel,
    schema: Option<crate::storage::abi::ColSchemaRef<'_>>,
    pin: &mut CSiftF2PartPin,
    dyn_preds: &[CSiftDynPred],
    g: u32,
    patches: Option<&CSiftColDeltaGranMap>,
    all_patched: bool,
) -> Result<StorePrune, SiftError> {
    let (pin, patches) = (pin, patches);
    let Some(header) = pin.header() else { return Ok(StorePrune::Keep) };
    if dyn_preds.is_empty() || header.fmt21_flags & SIFT_PART_F21_DYN_JSONB == 0 {
        return Ok(StorePrune::Keep);
    }
    let (ng, part_nrows) = (header.ngranules, header.nrows);
    let gnr: Vec<u32> = pin.granules().iter().map(|gd| u32::from(gd.nrows)).collect();
    let Some(part) = (unsafe { pin_dyn_part(rel, pin)? }) else {
        return Ok(StorePrune::Keep);
    };
    let st = part.stats();
    if !dyn_granules_aligned_check(ng, part_nrows, st.ngranules, u64::from(st.nrows), &gnr) {
        return Ok(StorePrune::Keep);
    }
    let quals: Vec<DynQual> = dyn_preds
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
    let patches = patches.map(|map| map.attnum_bloom);
    let mut host = StoreDynHost { rel, schema, part, preds: dyn_preds, patches, g };
    prune_dyn_granule(
        &mut host,
        &quals,
        part.attno(),
        st.n_subcols == st.n_distinct_keys && st.residual_bytes == 0,
        all_patched,
    )
}
struct StorePruneHost<'a> {
    p: &'a CSiftStorePart,
    g: u32,
    nrows: u32,
    all_patched: bool,
    patches: Option<&'a CSiftColDeltaGranMap>,
    exc: &'a [SiftVariantExcSummary],
}
impl GranuleFacts for StorePruneHost<'_> {
    fn patch_bloom(&mut self) -> Result<Option<u64>, SiftError> {
        unsafe {
            let pv = self.p.view();
            self.patches = pg_col_delta_granule(pv.sv.delta, pv.entry, self.p.pin_mut()?, self.g)?;
            self.exc = pg_pin_exc(pv.sv.rel, self.p.pin_mut()?)?;
            Ok(self.patches.map(|m| m.attnum_bloom))
        }
    }
    fn has_exception(&mut self, pred: usize) -> Result<bool, SiftError> {
        let pv = self.p.view();
        let pcol = unsafe { pv.read.view(pv.sv.preds.len(), 0, 0) }.phys_preds[pred].col;
        Ok(unsafe {
            sift_f2_exc_has(
                if self.exc.is_empty() { ptr::null() } else { self.exc.as_ptr().cast() },
                self.exc.len() as c_int,
                self.g,
                pcol,
            )
        })
    }
    fn zone_verdict(&mut self, pred: usize, has_exc: bool) -> Result<ZoneAnswer, SiftError> {
        unsafe {
            let pv = self.p.view();
            let np = pv.sv.preds.len();
            let pcol = pv.read.view(np, 0, 0).phys_preds[pred].col;
            let zbase = pg_pin_zones(pv.sv.rel, self.p.pin_mut()?, pcol)?;
            if zbase.is_empty() {
                return Ok(ZoneAnswer::NoZones);
            }
            let pr = &pv.sv.preds[pred];
            let cdef = pv.sv.schema.and_then(|sv| sv.col(pr.col as usize)).map_or(ptr::null(), ptr::from_ref);
            let (pset, z) = (pv.scan.pset_mut(pred).as_mut_ptr().cast(), zbase.as_ptr().add(self.g as usize));
            let zv = sift_f2_zone_verdict(cdef.cast(), ptr::from_ref(pr).cast(), z, self.nrows, has_exc, pset);
            Ok(match zv {
                ZoneVerdict::ZNone => ZoneAnswer::NoRow,
                ZoneVerdict::ZAll => ZoneAnswer::EveryRow,
                ZoneVerdict::ZMaybe => ZoneAnswer::SomeRows,
            })
        }
    }
    fn zone_admits(&mut self, zone: usize) -> Result<bool, SiftError> {
        // SAFETY: `o.rel` is open and `s.store`, `pin`, `o.zones`, `self.exc`, `r.phys` are live.
        unsafe {
            let pv = self.p.view();
            let nc = pv.sv.store.ncols.max(0) as usize;
            let test = &*pv.sv.opts.zones.cast::<crate::storage::part::pull_prune::abi::CSiftColPrune>().add(zone);
            let phys_s = pv.read.view(0, nc, 0).phys;
            crate::storage::store::filter::zone_admits(
                pv.sv.rel,
                &*pv.sv.store.schema,
                self.p.pin_mut()?,
                test,
                self.exc,
                phys_s,
                self.g,
                self.nrows,
            )
        }
    }
    fn skip_probe(&mut self, pred: usize) -> Result<SkipAnswer, SiftError> {
        let (sp_status, kind) = unsafe {
            let pv = self.p.view();
            let np = pv.sv.preds.len();
            let pcol = pv.read.view(np, 0, 0).phys_preds[pred].col;
            let zbase = pg_pin_zones(pv.sv.rel, self.p.pin_mut()?, pcol)?;
            let no_nulls = !zbase.is_empty() && (*zbase.as_ptr().add(self.g as usize)).nnull == 0;
            crate::storage::part::skip_probe::probe_kind(
                pv.sv.rel,
                pv.part()?,
                &mut *pv.read.skip.cast(),
                &*(*pv.read.sq.add(pred)).cast(),
                self.g,
                no_nulls,
            )?
        };
        Ok(if sp_status == SIFT_SKIP_PRUNE {
            if crate::storage::store::op_dispatch_scan::skip_kind_is_bloom(kind) {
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
        unsafe {
            let pv = self.p.view();
            dyn_prune_granule_impl(
                pv.sv.rel,
                pv.sv.schema,
                self.p.pin_mut()?,
                pv.sv.dyn_preds,
                self.g,
                self.patches.map(|x| x),
                self.all_patched,
            )
        }
    }
}
pub(crate) fn store_granule_prune_impl(
    p: &mut CSiftStorePart,
    g: u32,
    count_stats: bool,
    out_decided: Option<&mut [bool]>,
    out_exceptions: Option<&mut [bool]>,
) -> Result<c_int, SiftError> {
    let (pv, nrows) = {
        let pv = p.view();
        let nrows = pin_gdir(pv.pin()?, g).nrows;
        (pv, u32::from(nrows))
    };
    let np = pv.sv.preds.len();
    let mut local_dec = vec![false; np];
    let mut local_exc = vec![false; np];
    let dec_slice = out_decided.unwrap_or(&mut local_dec[..]);
    let exc_slice = out_exceptions.unwrap_or(&mut local_exc[..]);
    let point_excluded = if pv.read.has_cands {
        // SAFETY: `r.cands` is initialized when `r.has_cands` is true.
        let cn_next = crate::storage::store::filter::next_candidate(&pv.read.cands, g)?;
        (cn_next as u32) != g
    } else {
        false
    };
    let all_patched = pv.sv.delta.is_none() && p.has_col_delta;
    let mut host = StorePruneHost { p, g, nrows, all_patched, patches: None, exc: &[] };
    let shape = PruneShape {
        leaves: unsafe { pv.read.view(np, 0, 0) }.leaves,
        nzones: pv.sv.opts.nzones.max(0) as usize,
        ndyn: pv.sv.dyn_preds.len(),
        all_patched,
        point_excluded,
    };
    let res = prune_granule(&mut host, &shape, dec_slice, exc_slice)?;
    if count_stats && !pv.sv.opts.grans.is_null() && !pv.scan.replaying {
        unsafe {
            match res {
                StorePrune::Zone => (*pv.sv.opts.grans).pruned_zone += 1,
                StorePrune::Bloom => (*pv.sv.opts.grans).pruned_bloom += 1,
                StorePrune::Skip => (*pv.sv.opts.grans).pruned_skip += 1,
                _ => {}
            }
        }
    }
    Ok(res as i32)
}
