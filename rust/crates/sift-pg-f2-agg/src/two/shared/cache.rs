use crate::common::{err_failed, sift_host_pg_mcxt_reset};
use crate::consts::SIFT_PART_READ_PAGE_SZ;
use crate::preagg::cells::CSiftPreaggDistRef;
use crate::preagg::elem::{SiftAggPreaggCellRangeMatchesArgs, sift_agg_preagg_cell_range_matches};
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
    SiftF2pgTwoGranReadArgs, sift_f2e_pg_read_sec_in_cx, sift_f2pg_two_chunk_cx,
    sift_f2pg_two_derived_open_query, sift_f2pg_two_dist_span_read, sift_f2pg_two_gran_read,
    sift_f2pg_two_mcxt_alloc, sift_f2pg_two_mcxt_switch, sift_f2pg_two_misc_op,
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
use sift_f2_agg::two_preagg::comp_exec::{
    TwoInitDistSlotsArgs, two_dist_span_ok, two_init_dist_slots,
};
use sift_f2_agg::two_preagg::shared_coord::{
    SharedGranKey, SharedPartKey, SharedPartVal, TwoSharedCacheState,
};
use sift_pg_agg_exec::compat::execution_kernels::group_abi::CSiftMemTracker;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::lookup::deps::SiftDerivedListPart;
use sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc;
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
    if !s.is_null() {
        unsafe { (*s).refs += 1 };
    }
}
#[inline]
pub(crate) unsafe fn two_shared_sel_unref(s: *mut TwoSharedSel) {
    if !s.is_null() {
        unsafe {
            (*s).refs -= 1;
            if (*s).refs == 0 {
                drop(Box::from_raw(s));
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_comp_ref(c: *mut TwoSharedComp) {
    if !c.is_null() {
        unsafe { (*c).refs += 1 };
    }
}
#[inline]
pub(crate) unsafe fn two_shared_comp_unref(c: *mut TwoSharedComp) {
    if !c.is_null() {
        unsafe {
            (*c).refs -= 1;
            if (*c).refs == 0 {
                let bx = Box::from_raw(c);
                preagg_span_unref(bx.gran.span);
                if !bx.ix.slots.is_null() {
                    sift_f2pg_two_pfree(bx.ix.slots.cast::<c_void>());
                }
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dim_ref(d: *mut TwoSharedDim) {
    if !d.is_null() {
        unsafe { (*d).refs += 1 };
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dim_unref(d: *mut TwoSharedDim) {
    if !d.is_null() {
        unsafe {
            (*d).refs -= 1;
            if (*d).refs == 0 {
                drop(Box::from_raw(d));
            }
        }
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dist_ref(d: *mut TwoSharedDist) {
    if !d.is_null() {
        unsafe { (*d).refs += 1 };
    }
}
#[inline]
pub(crate) unsafe fn two_shared_dist_unref(d: *mut TwoSharedDist) {
    if !d.is_null() {
        unsafe {
            (*d).refs -= 1;
            if (*d).refs == 0 {
                drop(Box::from_raw(d));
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
    pub caches: TwoSharedCacheState,
    pub mvcc_cache: *mut c_void,
    pub cache_cx: *mut HostMemCtx,
    pub span_cx: *mut HostMemCtx,
    pub part_mem: CSiftMemTracker,
    pub part_cx: *mut HostMemCtx,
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
        if (((*grp).dim_null_mask >> (d as u32)) & 1) != 0 {
            return false;
        }
        let cd = &(*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        sift_agg_preagg_cell_range_matches(SiftAggPreaggCellRangeMatchesArgs {
            dim: (*(*ctx.u).pipe).dim[ctx.range_dim as usize],
            cd,
            grp,
            range_dim: d,
            distinct_pay: true,
            rpay: ctx.rpay.as_ptr(),
            nkeys: (*ctx.outer_spec).nkeys,
            match_rows: rows,
            nmatch,
        }) && *nmatch > 0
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
        let na = (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as i32) as usize;
        let mut caps = [0u32; TWO_MAX_AGGS];
        for (j, cap) in caps.iter_mut().enumerate().take(na) {
            if f.bind.dist_mode[j] == TWO_DIST_SRC_LIST {
                *cap = two_preagg_dist_cap(&f.bind, j);
            }
        }
        let mut dims = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut bins = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
        let mut ocaps = [0u32; TWO_MAX_DIST * TWO_DIST_BINS];
        let slot_flat = core::slice::from_raw_parts_mut(
            f.set_slot.as_mut_ptr().cast::<i8>(),
            TWO_MAX_DIST * TWO_DIST_BINS,
        );
        let nsets = two_init_dist_slots(TwoInitDistSlotsArgs {
            naggs: na,
            nbins: nb,
            has_bin_meas: cd.bin_meas != 0,
            dist_mode: &f.bind.dist_mode[..na],
            dist_idx: &f.bind.dist[..na],
            bin_mask: &f.bind.bin_mask[..na],
            dist_cap: &caps[..na],
            set_slot: slot_flat,
            out_dim: &mut dims,
            out_bin: &mut bins,
            out_cap: &mut ocaps,
        });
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
    err: *mut SiftErrBuf,
) -> u64 {
    let mut lo = u64::MAX;
    let (mut hi, mut used) = (0u64, 0u64);
    unsafe {
        if f.nsets != 0 {
            for si in 0..(f.nsel as usize) {
                let c = *f.sel.add(si);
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
            return 0;
        }
        let bytes = sift_f2pg_two_dist_span_read(f.gran.rel.cast(), f.gran.pp, lo, span, &mut *err);
        return_on_error!(err, 0);
        f.dist_off = lo;
        f.dist_bytes = bytes;
        span
    }
}
pub(crate) unsafe fn two_preagg_bind_part(
    ctx: &mut CTwoPreaggCtx,
    o: *const CSiftF2GranOffer,
    err: *mut SiftErrBuf,
) {
    unsafe {
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared, err);
        } else {
            two_preagg_batch_flush_rs(ctx, err);
        }
        return_on_error!(err);
        let _ = sift_host_pg_mcxt_reset(ctx.part_cx, err);
        return_on_error!(err);
        let (offer, mut len) = (&*o, 0u64);
        ctx.exceptions = sift_f2e_pg_read_sec_in_cx(
            offer.rel,
            offer.part.cast(),
            TWO_SEC_VARIANT_EXC,
            ctx.part_cx,
            &mut len,
            err,
        );
        return_on_error!(err);
        ctx.nexceptions = if ctx.exceptions.is_null() {
            0
        } else {
            (len / 12) as i32
        };
        ctx.part_gen = (*offer.desc.cast::<CSiftPartDesc>()).part_gen;
        ctx.bound = false;
    }
}
pub(crate) struct TwoPreaggSharedOpenPartArgs<'a0, 'a1, 'a2> {
    pub(crate) shared_p: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) o: *const CSiftF2GranOffer,
    pub(crate) stored: *const CSiftPreaggStored,
    pub(crate) record: *const SiftDerivedRecord,
    pub(crate) part_out: &'a0 mut *const c_void,
    pub(crate) derived_out: &'a1 mut *mut SiftDerivedListPart,
    pub(crate) pp_out: &'a2 mut *const CPreaggPart,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn two_preagg_shared_open_part(
    TwoPreaggSharedOpenPartArgs {
        shared_p,
        rel,
        o,
        stored,
        record,
        part_out,
        derived_out,
        pp_out,
        err,
    }: TwoPreaggSharedOpenPartArgs<'_, '_, '_>,
) -> bool {
    if shared_p.is_null() || record.is_null() {
        return false;
    }
    unsafe {
        let sh = &mut *shared_p.cast::<TwoSharedScanState>();
        let relid = sift_f2pg_two_rel_id(rel);
        let derived_gen = (*record).link.derived_gen;
        let want_tag = sift_preagg_record_section(stored, record, o);
        let key = SharedPartKey {
            relid,
            derived_gen,
            sec_tag: want_tag,
        };
        if let Some(v) = sh.caches.part_get(key) {
            *part_out = v.part_ptr as *const c_void;
            *derived_out = v.derived_ptr as *mut SiftDerivedListPart;
            *pp_out = v.pp_ptr as *const CPreaggPart;
            return true;
        }
        if (crate::host().sift_mem_would_exceed)(
            (&raw mut sh.part_mem).cast(),
            (2 * TWO_PG_BLCKSZ) as usize,
        ) {
            return false;
        }
        let old = sift_f2pg_two_mcxt_switch(sh.part_cx);
        let part = sift_part_open_desc(rel, (&raw const (*record).part), TWO_DERIVED_PART_ID);
        let rp = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), SIFT_PART_READ_PAGE_SZ, 0, true, err);
        let mut dlp: *mut SiftDerivedListPart = ptr::null_mut();
        let mut pp: *const CPreaggPart = ptr::null();
        if !err_failed(err) {
            let pr = &mut *part;
            pr.read_page = rp;
            pr.read_page_mask = 0;
            dlp = sift_f2pg_two_derived_open_query(rel.cast(), part.cast::<c_void>(), &mut *err);
            if !err_failed(err)
                && !dlp.is_null()
                && !check_derived_mvcc(
                    &mut sh.mvcc_cache,
                    sh.part_cx,
                    dlp,
                    stored,
                    record,
                    (*o).snap,
                    &mut *err,
                )
            {
                if !err_failed(err) {
                    let _ = sift_f2pg_two_misc_op(2, dlp.cast::<c_void>(), ptr::null_mut(), err);
                }
                dlp = ptr::null_mut();
            }
            if !err_failed(err) {
                pp = if !dlp.is_null() {
                    dlp_preagg(dlp)
                } else {
                    sift_f2pg_two_preagg_record_open(
                        stored,
                        rel,
                        part.cast::<c_void>(),
                        record,
                        o,
                        err,
                    )
                };
            }
        }
        sift_f2pg_two_mcxt_switch(old);
        return_on_error!(err, false);
        sh.caches.part_put(
            key,
            SharedPartVal {
                part_ptr: part as usize,
                derived_ptr: dlp as usize,
                pp_ptr: pp as usize,
            },
        );
        *part_out = part.cast::<c_void>();
        *derived_out = dlp;
        *pp_out = pp;
        true
    }
}
pub(crate) struct TwoPreaggSharedReadGranArgs<'a0, 'a1> {
    pub(crate) shared_p: *mut c_void,
    pub(crate) rel: *mut HostRel,
    pub(crate) part_gen: u64,
    pub(crate) pp: *const CPreaggPart,
    pub(crate) cube: c_int,
    pub(crate) slot: u32,
    pub(crate) spec: *const CSiftPreaggReadSpec,
    pub(crate) spec_key: u64,
    pub(crate) out: &'a0 mut CPreaggGran,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn two_preagg_shared_read_gran(
    TwoPreaggSharedReadGranArgs {
        shared_p,
        rel,
        part_gen,
        pp,
        cube,
        slot,
        spec,
        spec_key,
        out,
        err,
    }: TwoPreaggSharedReadGranArgs<'_, '_>,
) {
    unsafe {
        let sh = &mut *shared_p.cast::<TwoSharedScanState>();
        let key = SharedGranKey {
            relid: sift_f2pg_two_rel_id(rel),
            part_gen,
            sec_tag: (*pp).sec_tag,
            cube,
            slot,
            spec_key,
        };
        let shared_part = sift_f2pg_two_chunk_cx((*pp).read.cast::<c_void>()) == sh.part_cx;
        if let Some(hit_p) = sh.caches.payload_get(key) {
            *out = *(hit_p as *const CPreaggGran);
            out.pp = pp;
            sift_f2pg_two_rstat_inc(10, 1);
            return;
        }
        if sh.caches.payload_has_room() {
            let old = sift_f2pg_two_mcxt_switch(sh.span_cx);
            sift_f2pg_two_gran_read(SiftF2pgTwoGranReadArgs {
                r: rel.cast(),
                pp,
                c: cube,
                s: slot,
                b: shared_part,
                sp: spec,
                o: out,
                err,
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
                if !err_failed(err) {
                    (*span).refs = 1;
                    (*span).cap = 0;
                    (*span).owned = out.cells;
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
            sift_f2pg_two_mcxt_switch(old);
            if err_failed(err) || stored_g.is_null() {
                return;
            }
            *stored_g = *out;
            if !wrapped {
                preagg_span_ref(out.span);
            }
            sh.caches.payload_put(key, stored_g as usize);
        } else if shared_part {
            sift_f2pg_two_gran_read(SiftF2pgTwoGranReadArgs {
                r: rel.cast(),
                pp,
                c: cube,
                s: slot,
                b: true,
                sp: spec,
                o: out,
                err,
            });
            out.read_key = spec_key;
        } else {
            let old = sift_f2pg_two_mcxt_switch(sh.span_cx);
            sift_f2pg_two_gran_read(SiftF2pgTwoGranReadArgs {
                r: rel.cast(),
                pp,
                c: cube,
                s: slot,
                b: false,
                sp: spec,
                o: out,
                err,
            });
            out.read_key = spec_key;
            sift_f2pg_two_mcxt_switch(old);
        }
    }
}
pub(crate) unsafe fn two_preagg_shared_reset_cache(
    sh: &mut TwoSharedScanState,
    err: *mut SiftErrBuf,
) {
    unsafe {
        sh.caches.reset_granule_caches(
            |p| preagg_span_unref((*(p as *mut CPreaggGran)).span),
            |p| two_shared_sel_unref(p as *mut TwoSharedSel),
            |p| two_shared_comp_unref(p as *mut TwoSharedComp),
            |p| two_shared_dim_unref(p as *mut TwoSharedDim),
            |p| two_shared_dist_unref(p as *mut TwoSharedDist),
        );
        let _ = sift_host_pg_mcxt_reset(sh.cache_cx, err);
    }
}
pub(crate) unsafe fn two_preagg_shared_flush_all(shared_p: *mut c_void, err: *mut SiftErrBuf) {
    if shared_p.is_null() {
        return;
    }
    unsafe {
        let sh = &*shared_p.cast::<TwoSharedScanState>();
        for i in 0..sh.narms {
            if sh.active[i] {
                two_preagg_batch_flush_rs(&mut *sh.ctxs.add(i), err);
                return_on_error!(err);
            }
        }
    }
}
pub(crate) use super::cache_gran::*;
