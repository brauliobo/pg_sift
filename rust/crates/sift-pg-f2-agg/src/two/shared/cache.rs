use crate::common::{call_eb, err_failed, sift_host_pg_mcxt_reset};
use crate::consts::SIFT_PART_READ_PAGE_SZ;
use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem::sift_agg_preagg_cell_range_matches;
use crate::preagg::elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::preagg::scope::CSiftPreaggGroupHdr;
use crate::two::core::abi::{
    CSiftPreaggStored, CSiftTwoCoverage, CTwoCompIndex, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx,
    TWO_DERIVED_PART_ID, TWO_DIST_BINS, TWO_DIST_SRC_LIST, TWO_MAX_AGGS, TWO_MAX_DIST,
    TWO_PAG_DIST_LIST_MAX, TWO_PAG_DIST_PACKED_MAX, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK,
    TWO_PG_BLCKSZ, TWO_PG_MAX_ALLOC, TWO_SEC_VARIANT_EXC, check_derived_mvcc, dlp_preagg,
    pag_dist_ref, pag_group, pg_list_ptrs, preagg_span_ref, preagg_span_unref,
};
use crate::two::core::pg::{
    sift_f2e_pg_read_sec_in_cx, sift_f2pg_two_chunk_cx, sift_f2pg_two_derived_open_query,
    sift_f2pg_two_dist_span_read, sift_f2pg_two_gran_read, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_pfree, sift_f2pg_two_preagg_record_open, sift_f2pg_two_rel_id,
    sift_f2pg_two_rstat_inc, sift_part_open_desc, sift_preagg_record_section,
};
use crate::two::fold::par::{TwoDistInput, TwoDistSet, TwoFoldGran, two_preagg_batch_flush_rs};
use crate::two::star_read::CSiftPreaggReadSpec;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{HostMemCtx, HostRel, SiftErrBuf};
use sift_f2_agg::two_preagg::cohort::{WholeGenSet, dist_ref_capacity};
use sift_f2_agg::two_preagg::comp_exec::{two_dist_span_ok, two_init_dist_slots};
use sift_f2_agg::two_preagg::shared_coord::{
    SharedGranKey, SharedPartKey, SharedPartVal, TwoSharedCacheState,
};
use sift_host::SiftError;
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::preagg::v2_wire::{CPreaggGran, CPreaggPart, CPreaggSpan};
pub(crate) struct TwoSharedSel {
    pub refs: u32,
    pub nsel: u32,
    pub pass: Vec<bool>,
    pub sel: Vec<u32>,
}
pub(crate) struct TwoSharedComp {
    pub refs: u32,
    pub gran: CPreaggGran,
    pub ix: CTwoCompIndex,
}
pub(crate) struct TwoSharedDim {
    pub refs: u32,
    pub ok: bool,
    pub vals: Vec<CTwoKeyValue>,
    pub valid: Vec<u8>,
}
pub(crate) struct TwoSharedDist {
    pub refs: u32,
    pub sets: Vec<TwoDistSet>,
    pub values: Vec<i64>,
}
#[inline]
pub(crate) unsafe fn two_shared_sel_ref(s: *mut TwoSharedSel) {
    if let Some(r) = unsafe { s.as_mut() } {
        r.refs += 1;
    }
}
#[inline]
pub(crate) unsafe fn two_shared_sel_unref(s: *mut TwoSharedSel) {
    if let Some(r) = unsafe { s.as_mut() } {
        r.refs -= 1;
        if r.refs == 0 {
            unsafe { sift_pg_base::guard::drop_raw_box(s) };
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_comp_ref(c: *mut TwoSharedComp) {
    if let Some(r) = unsafe { c.as_mut() } {
        r.refs += 1;
    }
}
#[inline]
pub(crate) unsafe fn two_shared_comp_unref(c: *mut TwoSharedComp) {
    if let Some(r) = unsafe { c.as_mut() } {
        r.refs -= 1;
        if r.refs == 0 {
            unsafe {
                let Some(bx) = sift_pg_base::guard::take_raw_box(c) else {
                    return;
                };
                preagg_span_unref(bx.gran.span);
                if !bx.ix.slots.is_null() {
                    sift_f2pg_two_pfree(bx.ix.slots.cast());
                }
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dim_ref(d: *mut TwoSharedDim) {
    if let Some(r) = unsafe { d.as_mut() } {
        r.refs += 1;
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dim_unref(d: *mut TwoSharedDim) {
    if let Some(r) = unsafe { d.as_mut() } {
        r.refs -= 1;
        if r.refs == 0 {
            unsafe { sift_pg_base::guard::drop_raw_box(d) };
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dist_ref(d: *mut TwoSharedDist) {
    if let Some(r) = unsafe { d.as_mut() } {
        r.refs += 1;
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dist_unref(d: *mut TwoSharedDist) {
    if let Some(r) = unsafe { d.as_mut() } {
        r.refs -= 1;
        if r.refs == 0 {
            unsafe { sift_pg_base::guard::drop_raw_box(d) };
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
    pub caches: TwoSharedCacheState,
    pub mvcc_cache: *mut sift_abi::PgList,
    pub cache_cx: *mut HostMemCtx,
    pub span_cx: *mut HostMemCtx,
    pub part_mem: CSiftMemTracker,
    pub part_cx: *mut HostMemCtx,
    pub pok_scratch: Vec<usize>,
    pub pchk_scratch: Vec<usize>,
    pub data_rej_scratch: Vec<bool>,
    pub whole_done_scratch: Vec<bool>,
}
#[inline]
pub(crate) fn two_preagg_dist_cap(pb: &CTwoPartBind, j: usize) -> u32 {
    if pb.dist_str[j] {
        pb.ddict[pb.dist[j] as usize].d.n.max(TWO_PAG_DIST_LIST_MAX)
    } else {
        TWO_PAG_DIST_PACKED_MAX
    }
}
#[inline]
pub(crate) fn two_preagg_dist_capacity(dref: &CSiftPreaggDistRef) -> u32 {
    dist_ref_capacity(dref.mode, dref.len, dref.count)
}
pub(crate) unsafe fn decode_dist_ref_set(
    dref: &CSiftPreaggDistRef,
    base_bytes: *const u8,
    base_off: u64,
    cap_limit: u32,
    values_out: *mut i64,
    set_out: &mut TwoDistSet,
    off: &mut u32,
) {
    if (dref.mode & TWO_PDIST_MODE_MASK) == TWO_PDIST_EMPTY {
        return;
    }
    let cap = cap_limit.min(two_preagg_dist_capacity(dref));
    unsafe {
        let bytes: *const u8 = if dref.len != 0 {
            base_bytes.add((u64::from(dref.off) - base_off) as usize)
        } else {
            ptr::null()
        };
        set_out.offset = *off;
        set_out.count = sift_pg_f2_scope::preagg::distinct::sift_preagg_dist_decode(
            ptr::from_ref(dref).cast(),
            bytes,
            values_out.add(*off as usize),
            cap,
        );
    }
    *off += cap;
}
pub(crate) unsafe fn two_preagg_month_matches(
    ctx: &CTwoPreaggCtx,
    pb: &CTwoPartBind,
    grp: *const CSiftPreaggGroupHdr,
    rows: *mut u32,
    nmatch: *mut u32,
) -> bool {
    let d = pb.eb.range_month_dim;
    unsafe {
        if (((&*grp).dim_null_mask >> (d as u32)) & 1) != 0 {
            return false;
        }
        let cd = &(&*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        let pipe = &*(&*ctx.u).pipe;
        sift_agg_preagg_cell_range_matches(
            pipe.dim[ctx.range_dim as usize],
            cd,
            grp,
            d,
            true,
            ctx.rpay.as_ptr(),
            (&*ctx.outer_spec).nkeys,
            rows,
            nmatch,
        ) && *nmatch > 0
    }
}
pub(crate) fn two_preagg_has_viable_stored(ctx: &CTwoPreaggCtx) -> bool {
    if ctx.stored.is_null() {
        return false;
    }
    unsafe {
        let list = pg_list_ptrs(ctx.stored);
        for (idx, &sp) in list.iter().enumerate() {
            let st = &*sp.cast::<CSiftPreaggStored>();
            if !st.rejected && (idx >= 64 || ((ctx.stored_rejected_mask >> idx) & 1) == 0) {
                return true;
            }
        }
        false
    }
}
pub(crate) fn two_preagg_init_dist(
    f: &mut TwoFoldGran,
    cd: &CSiftPreaggCubeDesc,
    ctx: &CTwoPreaggCtx,
) {
    unsafe {
        let nb = if cd.bin_meas != 0 { TWO_DIST_BINS } else { 1 };
        let na = (&*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize;
        let mut caps = [0u32; TWO_MAX_AGGS];
        for (j, cap) in caps.iter_mut().enumerate().take(na) {
            if f.bind.dist_mode[j] == TWO_DIST_SRC_LIST {
                *cap = two_preagg_dist_cap(&f.bind, j);
            }
        }
        let mut dims = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut bins = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut ocaps = [0u32; TWO_MAX_DIST * TWO_DIST_BINS];
        let slot_flat = opt_slice_mut(
            f.set_slot.as_mut_ptr().cast::<i8>(),
            TWO_MAX_DIST * TWO_DIST_BINS,
        );
        let nsets = two_init_dist_slots(
            na,
            nb,
            cd.bin_meas != 0,
            &f.bind.dist_mode[..na],
            &f.bind.dist[..na],
            &f.bind.bin_mask[..na],
            &caps[..na],
            slot_flat,
            &mut dims,
            &mut bins,
            &mut ocaps,
        );
        f.nsets = nsets as i32;
        for k in 0..nsets {
            f.input[k] = TwoDistInput {
                cap: ocaps[k],
                dim: dims[k],
                bin: bins[k],
            };
        }
    }
}
pub(crate) unsafe fn two_preagg_read_dist(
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
                let grp = pag_group(cd, f.gran.cells, c);
                for k in 0..(f.nsets as usize) {
                    if !f.shared_dist[k].is_null() {
                        continue;
                    }
                    let inp = f.input[k];
                    let dref = &*pag_dist_ref(cd, grp, c_int::from(inp.dim), c_int::from(inp.bin));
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
        let bytes = sift_f2pg_two_dist_span_read(f.gran.rel.cast(), f.gran.pp, lo, span)?;
        f.dist_off = lo;
        f.dist_bytes = bytes;
        Ok(span)
    }
}
pub(crate) unsafe fn two_preagg_bind_part(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
) -> Result<(), SiftError> {
    unsafe {
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared.cast())?;
        } else {
            two_preagg_batch_flush_rs(ctx)?;
        }
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(ctx.part_cx, eb))?;
        let (offer, mut len) = (&*o, 0u64);
        ctx.exceptions = call_eb(|eb| {
            sift_f2e_pg_read_sec_in_cx(
                offer.rel,
                offer.part.cast(),
                TWO_SEC_VARIANT_EXC,
                ctx.part_cx,
                &mut len,
                eb,
            )
        })?;
        ctx.nexceptions = if ctx.exceptions.is_null() {
            0
        } else {
            (len / 12) as c_int
        };
        ctx.part_gen = crate::views::OfferView::from_ref(offer).read_gen();
        ctx.bound = false;
        Ok(())
    }
}
pub(crate) unsafe fn two_preagg_shared_open_part(
    shared_p: *mut TwoSharedScanState,
    rel: *mut HostRel,
    o: *const CSiftF2GranOffer,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    part_out: &mut *const c_void,
    derived_out: &mut *mut SiftDerivedListPart,
    pp_out: &mut *const CPreaggPart,
) -> Result<bool, SiftError> {
    if shared_p.is_null() || record.is_null() {
        return Ok(false);
    }
    unsafe {
        let sh = &mut *shared_p;
        let rec = &*record;
        let relid = sift_f2pg_two_rel_id(rel);
        let derived_gen = rec.link.derived_gen;
        let want_tag = sift_preagg_record_section(stored, record, o);
        let key = SharedPartKey {
            relid,
            derived_gen,
            sec_tag: want_tag,
        };
        if let Some(v) = sh.caches.part_get(key) {
            *part_out = (v.part_ptr as *const u8).cast();
            *derived_out = v.derived_ptr as *mut SiftDerivedListPart;
            *pp_out = v.pp_ptr as *const CPreaggPart;
            return Ok(true);
        }
        if (crate::host().sift_mem_would_exceed)(
            (&raw mut sh.part_mem).cast(),
            (2 * TWO_PG_BLCKSZ) as usize,
        ) {
            return Ok(false);
        }
        let (part, dlp, pp) = {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.part_cx);
            let part = sift_part_open_desc(rel, &raw const rec.part, TWO_DERIVED_PART_ID);
            let rp = call_eb(|eb| {
                sift_f2pg_two_mcxt_alloc(ptr::null_mut(), SIFT_PART_READ_PAGE_SZ, 0, true, eb)
            })?;
            let pr = &mut *part;
            pr.read_page = rp.cast();
            pr.read_page_mask = 0;
            let mut dlp = sift_f2pg_two_derived_open_query(rel.cast(), part.cast::<c_void>())?;
            if !dlp.is_null()
                && !call_eb(|eb| {
                    check_derived_mvcc(
                        &mut sh.mvcc_cache,
                        sh.part_cx,
                        dlp,
                        stored,
                        record,
                        (&*o).snap,
                        &mut *eb,
                    )
                })?
            {
                sift_pg_base::pg::error::pg_try(|eb| {
                    sift_pg_f2_storage::storage::leaf::custom_scan::derived_list_close(
                        dlp.cast(),
                        eb,
                    )
                })?;
                dlp = ptr::null_mut();
            }
            let pp = if !dlp.is_null() {
                dlp_preagg(dlp)
            } else {
                sift_f2pg_two_preagg_record_open(stored, rel, part.cast(), record, o)?
            };
            (part, dlp, pp)
        };
        sh.caches.part_put(
            key,
            SharedPartVal {
                part_ptr: part as usize,
                derived_ptr: dlp as usize,
                pp_ptr: pp as usize,
            },
        );
        *part_out = part.cast();
        *derived_out = dlp;
        *pp_out = pp;
        Ok(true)
    }
}
pub(crate) unsafe fn two_preagg_shared_read_gran(
    shared_p: *mut TwoSharedScanState,
    rel: *mut HostRel,
    part_gen: u64,
    pp: *const CPreaggPart,
    cube: c_int,
    slot: u32,
    spec: *const CSiftPreaggReadSpec,
    spec_key: u64,
    out: &mut CPreaggGran,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let sh = &mut *shared_p;
        let ppr = &*pp;
        let key = SharedGranKey {
            relid: sift_f2pg_two_rel_id(rel),
            part_gen,
            sec_tag: ppr.sec_tag,
            cube,
            slot,
            spec_key,
        };
        let shared_part = sift_f2pg_two_chunk_cx(ppr.read.cast()) == sh.part_cx;
        if let Some(hit_p) = sh.caches.payload_get(key) {
            *out = *(hit_p as *const CPreaggGran);
            out.pp = pp;
            sift_f2pg_two_rstat_inc(10, 1);
            return;
        }
        if sh.caches.payload_has_room() {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.span_cx);
            let _ = crate::guard::run_ffi(err, || {
                sift_f2pg_two_gran_read(rel.cast(), pp, cube, slot, shared_part, spec, out)
            });
            out.read_key = spec_key;
            let mut wrapped = false;
            if !err_failed(err) && out.span.is_null() && !out.cells.is_null() {
                let span = sift_f2pg_two_mcxt_alloc(
                    ptr::null_mut(),
                    size_of::<CPreaggSpan>(),
                    0,
                    false,
                    err,
                )
                .cast::<CPreaggSpan>();
                if !err_failed(err)
                    && let Some(sp) = span.as_mut()
                {
                    sp.refs = 1;
                    sp.cap = 0;
                    sp.owned = out.cells;
                    out.span = span;
                    out.borrowed = true;
                    wrapped = true;
                }
            }
            let stored_g = if !err_failed(err) {
                sift_f2pg_two_mcxt_alloc(sh.cache_cx, size_of::<CPreaggGran>(), 0, false, err)
                    .cast::<CPreaggGran>()
            } else {
                ptr::null_mut()
            };
            drop(_old_mcxt);
            if err_failed(err) || stored_g.is_null() {
                return;
            }
            *stored_g = *out;
            if !wrapped {
                preagg_span_ref(out.span);
            }
            sh.caches.payload_put(key, stored_g as usize);
        } else if shared_part {
            let _ = crate::guard::run_ffi(err, || {
                sift_f2pg_two_gran_read(rel.cast(), pp, cube, slot, true, spec, out)
            });
            out.read_key = spec_key;
        } else {
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(sh.span_cx);
            let _ = crate::guard::run_ffi(err, || {
                sift_f2pg_two_gran_read(rel.cast(), pp, cube, slot, false, spec, out)
            });
            out.read_key = spec_key;
            drop(_old_mcxt);
        }
    }
}
pub(crate) unsafe fn two_preagg_shared_reset_cache(
    sh: &mut TwoSharedScanState,
) -> Result<(), SiftError> {
    unsafe {
        sh.caches.reset_granule_caches(
            |p| {
                if let Some(g) = (p as *const CPreaggGran).as_ref() {
                    preagg_span_unref(g.span);
                }
            },
            |p| two_shared_sel_unref(p as *mut TwoSharedSel),
            |p| two_shared_comp_unref(p as *mut TwoSharedComp),
            |p| two_shared_dim_unref(p as *mut TwoSharedDim),
            |p| two_shared_dist_unref(p as *mut TwoSharedDist),
        );
        sift_pg_base::pg::error::pg_try(|eb| sift_host_pg_mcxt_reset(sh.cache_cx, eb))
    }
}
pub(crate) unsafe fn two_preagg_shared_flush_all(
    shared_p: *mut TwoSharedScanState,
) -> Result<(), SiftError> {
    if shared_p.is_null() {
        return Ok(());
    }
    unsafe {
        let sh = &*shared_p;
        for (&act, ci) in sh.active.iter().zip(opt_slice_mut(sh.ctxs, sh.narms)) {
            if act {
                two_preagg_batch_flush_rs(ci)?;
            }
        }
        Ok(())
    }
}
pub(crate) use super::cache_gran::*;
