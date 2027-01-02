use crate::common::call_eb;
use crate::consts::SIFT_PART_READ_PAGE_SZ;
use crate::preagg::cells::view::PreaggCells;
use sift_f2_agg::bound_agg::DistSource;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggDistRef;
use sift_pg_f2_storage::storage::preagg::types::SiftPreaggReadSpec;
use sift_pg_f2_storage::storage::preagg::v2_read::section::PreaggSection;

use crate::preagg::elem::range::cell_rows;
use crate::preagg::elem_month::CSiftPreaggCubeDesc;
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::core::abi::{
    CSiftPreaggStored, CSiftTwoCoverage, CTwoCompIndex, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx, TWO_DIST_BINS,
    TWO_MAX_AGGS, TWO_MAX_DIST, TWO_PAG_DIST_LIST_MAX, TWO_PAG_DIST_PACKED_MAX, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK,
    TWO_PG_BLCKSZ, TWO_PG_MAX_ALLOC, TWO_SEC_VARIANT_EXC, check_derived_mvcc, preagg_span_ref, preagg_span_unref,
};
use crate::two::core::pg::{
    sift_f2e_pg_read_sec_in_cx, sift_f2pg_two_chunk_cx, sift_f2pg_two_derived_open_query, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_pfree, sift_f2pg_two_preagg_record_open, sift_f2pg_two_rel_id, sift_f2pg_two_rstat_inc,
    sift_preagg_record_section,
};
use crate::two::fold::par::{TwoDistInput, TwoDistSet, TwoFoldGran, two_preagg_batch_flush_rs};
use sift_pg_agg_plan::plan::views::StarDimView;

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostMemCtx, HostRel};
use sift_f2_agg::two_preagg::cohort::{WholeGenSet, dist_ref_capacity};
use sift_f2_agg::two_preagg::comp_exec::{two_dist_span_ok, two_init_dist_slots};
use sift_f2_agg::two_preagg::shared_coord::{SharedGranKey, SharedPartKey, SharedPartVal, TwoSharedCacheState};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_base::pg::mcxt::host_mcxt_reset;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;

use sift_pg_f2_storage::host::GranuleOffer;
use sift_pg_f2_storage::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart, CPreaggSpan};
pub(crate) struct TwoSharedSel {
    pub nsel: u32,
    pub pass: Vec<bool>,
    pub sel: Vec<u32>,
}
pub(crate) struct TwoSharedComp {
    pub gran: CPreaggGran,
    pub ix: CTwoCompIndex,
}
pub(crate) struct TwoSharedDim {
    pub ok: bool,
    pub vals: Vec<CTwoKeyValue>,
    pub valid: Vec<u8>,
}
pub(crate) struct TwoSharedDist {
    pub sets: Vec<TwoDistSet>,
    pub values: Vec<i64>,
}
impl Drop for TwoSharedComp {
    fn drop(&mut self) {
        unsafe {
            preagg_span_unref(ptr::NonNull::new(self.gran.span));
            if !self.ix.slots.is_null() {
                sift_f2pg_two_pfree(self.ix.slots);
            }
        }
    }
}
pub(crate) struct TwoSharedScanState {
    pub ctxs: *mut CTwoPreaggCtx,
    pub narms: usize,
    pub lead_idx: i32,
    pub active: Vec<bool>,
    pub missed: Vec<bool>,
    pub arm_bailed: Vec<bool>,
    pub arm_uncovered: Vec<bool>,
    pub served: Vec<*mut c_void>,
    pub cov: *mut CSiftTwoCoverage,
    pub deferred_stream: bool,
    pub allow_bail_all: bool,
    pub bailed_all: bool,
    pub whole_sets: Vec<WholeGenSet>,
    pub caches: TwoSharedCacheState<TwoSharedSel, TwoSharedComp, TwoSharedDim, TwoSharedDist>,
    pub mvcc_cache: Option<core::ptr::NonNull<sift_abi::PgList>>,
    pub cache_cx: *mut HostMemCtx,
    pub span_cx: *mut HostMemCtx,
    pub part_mem: CSiftMemTracker,
    pub part_cx: *mut HostMemCtx,
    pub pok_scratch: Vec<usize>,
    pub pchk_scratch: Vec<usize>,
    pub data_rej_scratch: Vec<bool>,
    pub whole_done_scratch: Vec<bool>,
}
impl TwoSharedScanState {
    #[inline]
    pub(super) fn ctxs(&self) -> &[CTwoPreaggCtx] {
        // SAFETY: `ctxs` holds `narms` initialized preagg contexts.
        unsafe { opt_slice(self.ctxs, self.narms) }
    }
    #[inline]
    pub(super) fn ctxs_mut(&self) -> &mut [CTwoPreaggCtx] {
        // SAFETY: `ctxs` holds `narms` initialized preagg contexts.
        unsafe { opt_slice_mut(self.ctxs, self.narms) }
    }
    #[inline]
    pub(super) fn cov(&self) -> Option<&CSiftTwoCoverage> {
        // SAFETY: `cov` is null or valid for the lifetime of the shared scan.
        unsafe { self.cov.as_ref() }
    }
}
#[inline]
pub(crate) fn two_preagg_dist_cap(pb: &CTwoPartBind, j: usize) -> u32 {
    match pb.aggs[j].dist {
        DistSource::List(d) if pb.aggs[j].is_text() => pb.ddict[d as usize].d.n.max(TWO_PAG_DIST_LIST_MAX),
        _ => TWO_PAG_DIST_PACKED_MAX,
    }
}
#[inline]
pub(crate) fn two_preagg_dist_capacity(dref: &SiftPreaggDistRef) -> u32 {
    dist_ref_capacity(dref.mode, dref.len, dref.count)
}
crate::scan::pg_safe_fns! {
    pub(crate) decode_dist_ref_set(dref: &SiftPreaggDistRef, base_bytes: &[u8], base_off: u64, cap_limit: u32, values_out: &mut [core::mem::MaybeUninit<i64>], set_out: &mut TwoDistSet, off: &mut u32,) => {
    if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
        return;
    }
    let cap = cap_limit.min(two_preagg_dist_capacity(dref));
    {
        let bytes: *const u8 = if dref.len != 0 {
            {
                let i = (u64::from(dref.off) - base_off) as usize;
                base_bytes[i..i + dref.len as usize].as_ptr()
            }
        } else {
            ptr::null()
        };
        set_out.offset = *off;
        set_out.count = sift_pg_f2_scope::preagg::distinct::sift_preagg_dist_decode(
            ptr::from_ref(dref).cast(),
            bytes,
            values_out[*off as usize..*off as usize + cap as usize].as_mut_ptr().cast(),
            cap,
        );
    }
    *off += cap;
    };
}
/// Puts the rows of the periods that cover the month or the day of a cell into `out`; `None` when there are none.
///
/// # Safety
/// `pb` is bound to an open part.
pub(crate) fn two_preagg_month_matches(
    dim: Option<StarDimView<'_>>,
    pays: &[c_int],
    pb: &CTwoPartBind,
    cell: &CSiftPreaggGroupHdr,
    out: &mut [u32],
) -> Option<u32> {
    let date = pb.eb.range_month_dim;
    let cube = pb.cube_desc();
    let set = u32::try_from(date).is_ok_and(|d| (cell.dim_null_mask >> d) & 1 == 0);
    cell_rows(dim.filter(|_| set)?, cube, cell, date, Some(pays), out).filter(|&n| n > 0)
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_has_viable_stored(ctx: &CTwoPreaggCtx) -> bool => {
    if ctx.stored.is_null() {
        return false;
    }
    {
        for (idx, sp) in sift_pg_base::pg::ast::list_iter_ptr::<CSiftPreaggStored>(ctx.stored.cast()).enumerate() {
            let st = &*sp;
            if !st.rejected && (idx >= 64 || ((ctx.stored_rejected_mask >> idx) & 1) == 0) {
                return true;
            }
        }
        false
    }
    };
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_init_dist(f: &mut TwoFoldGran, cd: &CSiftPreaggCubeDesc, ctx: &CTwoPreaggCtx) => {
    {
        let nb = if cd.bin_meas != 0 { TWO_DIST_BINS } else { 1 };
        let na = (&*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
        let mut caps = [0u32; TWO_MAX_AGGS];
        for (j, cap) in caps.iter_mut().enumerate().take(na) {
            if matches!(f.bind.aggs[j].dist, DistSource::List(_)) {
                *cap = two_preagg_dist_cap(&f.bind, j);
            }
        }
        let mut dims = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut bins = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut ocaps = [0u32; TWO_MAX_DIST * TWO_DIST_BINS];
        let slot_flat = opt_slice_mut(f.set_slot.as_mut_ptr().cast::<i8>(), TWO_MAX_DIST * TWO_DIST_BINS);
        let nsets = two_init_dist_slots(
            nb,
            cd.bin_meas != 0,
            &f.bind.aggs[..na],
            &caps[..na],
            slot_flat,
            &mut dims,
            &mut bins,
            &mut ocaps,
        );
        f.nsets = nsets as i32;
        for k in 0..nsets {
            f.input[k] = TwoDistInput { cap: ocaps[k], dim: dims[k], bin: bins[k] };
        }
    }
    };
}
pub(crate) fn two_preagg_read_dist(
    f: &mut TwoFoldGran,
    cd: &CSiftPreaggCubeDesc,
    budget: u64,
    nvalues: &mut u64,
) -> Result<u64, SiftError> {
    let mut lo = u64::MAX;
    let (mut hi, mut used) = (0u64, 0u64);
    unsafe {
        if f.nsets != 0 {
            for &c in opt_slice(f.sel, f.nsel as usize) {
                let stored = PreaggCells::new(&f.gran, cd).get(c);
                for k in 0..(f.nsets as usize) {
                    if f.shared_dist[k].is_some() {
                        continue;
                    }
                    let inp = f.input[k];
                    let dref = stored.dist_for_dim(c_int::from(inp.dim), c_int::from(inp.bin));
                    if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
                        continue;
                    }
                    *nvalues += u64::from(inp.cap.min(two_preagg_dist_capacity(dref)));
                    if dref.len > 0 {
                        lo = lo.min(u64::from(dref.off));
                        hi = hi.max(u64::from(dref.off) + u64::from(dref.len));
                        used += u64::from(dref.len);
                    }
                }
            }
        }
        let span = two_dist_span_ok(lo, hi, used, budget, TWO_PG_BLCKSZ, TWO_PG_MAX_ALLOC);
        if span == 0 {
            return Ok(0);
        }
        let bytes = PreaggSection::new(sift_pg_base::pg::held(f.gran.rel), &*f.gran.pp).read_values(lo, span)?;
        f.dist_off = lo;
        f.dist_bytes = bytes.leak().as_mut_ptr();
        f.dist_len = span as usize;
        Ok(span)
    }
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_bind_part(ctx: &mut CTwoPreaggCtx, o: &GranuleOffer<'_>) -> Result<(), SiftError> => {
    {
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared.cast::<TwoSharedScanState>().as_ref())?;
        } else {
            two_preagg_batch_flush_rs(ctx)?;
        }
        host_mcxt_reset(ctx.part_cx)?;
        let (offer, mut len) = (o, 0u64);
        ctx.exceptions = call_eb(|eb| {
            sift_f2e_pg_read_sec_in_cx(
                offer.record().rel,
                offer.record().part.cast(),
                TWO_SEC_VARIANT_EXC,
                ctx.part_cx,
                &mut len,
                eb,
            )
        })?;
        ctx.nexceptions = if ctx.exceptions.is_null() { 0 } else { (len / 12) as c_int };
        ctx.part_gen = offer.read_gen();
        ctx.bound = false;
        Ok(())
    }
    };
}
pub(crate) fn two_preagg_shared_open_part(
    sh: &mut TwoSharedScanState,
    rel: &HostRel,
    o: &GranuleOffer<'_>,
    stored: Option<&CSiftPreaggStored>,
    rec: &SiftDerivedRecord,
) -> Result<Option<SharedPartVal>, SiftError> {
    unsafe {
        let relid = sift_f2pg_two_rel_id(Some(rel));
        let derived_gen = rec.link.derived_gen;
        let want_tag = sift_preagg_record_section(stored, Some(rec), o);
        let key = SharedPartKey { relid, derived_gen, sec_tag: want_tag };
        if let Some(v) = sh.caches.part_get(key) {
            return Ok(Some(v));
        }
        if (crate::host().sift_mem_would_exceed)((&raw mut sh.part_mem).cast(), (2 * TWO_PG_BLCKSZ) as usize) {
            return Ok(None);
        }
        let (part, dlp, pp) = {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.part_cx);
            let part = crate::preagg::core::source_ledger::open_derived_part(rel, &rec.part)?
                .ok_or_else(|| SiftError::invariant("missing shared derived part"))?
                .as_ptr()
                .cast::<sift_pg_f2_storage::storage::abi::structs::CSiftPart>();
            let rp =
                sift_f2pg_two_mcxt_alloc(None, SIFT_PART_READ_PAGE_SZ, 0, true)?.into_raw().cast::<core::ffi::c_void>();
            let pr = &mut *part;
            pr.read_page = rp.cast();
            pr.read_page_mask = 0;
            let mut dlp = sift_f2pg_two_derived_open_query(rel.as_ptr().cast(), part.cast::<c_void>())?;
            if !dlp.is_null()
                && !check_derived_mvcc(&mut sh.mvcc_cache, sh.part_cx.as_ref(), &mut *dlp, stored, Some(rec), o.snap())?
            {
                sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_close(dlp.cast(), eb)
                })?;
                dlp = ptr::null_mut();
            }
            let pp = if !dlp.is_null() {
                (*dlp).preagg.cast_const()
            } else {
                sift_f2pg_two_preagg_record_open(
                    stored.map_or(ptr::null(), ptr::from_ref),
                    rel.as_ptr(),
                    part.cast(),
                    rec,
                    o,
                )?
            };
            (part, dlp, pp)
        };
        let value = SharedPartVal { part_ptr: part as usize, derived_ptr: dlp as usize, pp_ptr: pp as usize };
        sh.caches.part_put(key, value);
        Ok(Some(value))
    }
}
pub(crate) fn two_preagg_shared_read_gran(
    sh: &mut TwoSharedScanState,
    rel: &HostRel,
    part_gen: u64,
    pp: &CPreaggPart,
    cube: c_int,
    slot: u32,
    spec: Option<&SiftPreaggReadSpec>,
    spec_key: u64,
    out: &mut CPreaggGran,
) -> Result<(), SiftError> {
    unsafe {
        let key = SharedGranKey {
            relid: sift_f2pg_two_rel_id(Some(rel)),
            part_gen,
            sec_tag: pp.sec_tag,
            cube,
            slot,
            spec_key,
        };
        let section = PreaggSection::new(rel, &*pp);
        let mut read = |borrow| -> Result<(), SiftError> {
            *out = section.granule(cube, slot, borrow, spec)?;
            out.read_key = spec_key;
            Ok(())
        };
        let shared_part = sift_f2pg_two_chunk_cx(pp.read.cast()) == sh.part_cx;
        if let Some(hit_p) = sh.caches.payload_get(key) {
            *out = *(hit_p as *const CPreaggGran);
            out.pp = pp;
            sift_f2pg_two_rstat_inc(10, 1);
            return Ok(());
        }
        if sh.caches.payload_has_room() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.span_cx);
            read(shared_part)?;
            let mut wrapped = false;
            if out.span.is_null() && !out.cells.is_null() {
                let span = sift_pg_base::pg::mem::alloc_typed::<CPreaggSpan>(1, false)?;
                span.write(CPreaggSpan { refs: 1, _pad: 0, cap: 0, owned: out.cells });
                out.span = span;
                out.borrowed = true;
                wrapped = true;
            }
            let stored_g = sift_pg_base::pg::mem::alloc_typed_in::<CPreaggGran>(sh.cache_cx, 1, false)?;
            drop(_old_mcxt);
            *stored_g = *out;
            if !wrapped {
                preagg_span_ref(out.span.as_mut());
            }
            sh.caches.payload_put(key, stored_g as usize);
        } else if shared_part {
            read(true)?;
        } else {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.span_cx);
            read(false)?;
        }
    }
    Ok(())
}
crate::scan::pg_safe_fns! {
    pub(crate) two_preagg_shared_reset_cache(sh: &mut TwoSharedScanState) -> Result<(), SiftError> => {
    {
        sh.caches.reset_granule_caches(|p| {
            if let Some(g) = (p as *const CPreaggGran).as_ref() {
                preagg_span_unref(core::ptr::NonNull::new(g.span));
            }
        });
        host_mcxt_reset(sh.cache_cx)
    }
    };
}
pub(crate) fn two_preagg_shared_flush_all(shared_p: Option<&TwoSharedScanState>) -> Result<(), SiftError> {
    let Some(sh) = shared_p else {
        return Ok(());
    };
    for (&act, ci) in sh.active.iter().zip(sh.ctxs_mut()) {
        if act {
            two_preagg_batch_flush_rs(ci)?;
        }
    }
    Ok(())
}
pub(crate) use super::cache_gran::*;
