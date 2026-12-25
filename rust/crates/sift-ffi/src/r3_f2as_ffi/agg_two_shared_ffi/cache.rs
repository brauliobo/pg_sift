//! Shared part/payload/sel/comp/dim/dist caches and solo-arm helpers (`two_preagg_shared.c`).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf};
use sift_f2_agg::two_preagg::cohort::{WholeGenSet, dist_ref_capacity};
use sift_f2_agg::two_preagg::comp_exec::{two_dist_span_ok, two_init_dist_slots};
use sift_f2_agg::two_preagg::shared_coord::{
    SharedGranKey, SharedPartKey, SharedPartVal, TwoSharedCacheState,
};

use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::lookup_deps::SiftDerivedListPart;
use crate::f2d_storage_ffi::abi_structs::{CSiftPart, CSiftPartDesc};
use crate::f2e_f2agg_ffi::preagg_cells::CSiftPreaggDistRef;
use crate::f2e_f2agg_ffi::preagg_elem::sift_agg_preagg_cell_range_matches;
use crate::f2e_f2agg_ffi::preagg_elem_month::{CSiftF2GranOffer, CSiftPreaggCubeDesc};
use crate::f2e_f2agg_ffi::preagg_scope::CSiftPreaggGroupHdr;
use crate::f2e_f2agg_ffi::two_preagg_star_read::CSiftPreaggReadSpec;
use crate::r3_aex_ffi::group_abi::CSiftMemTracker;
use crate::r3_core_ffi::memtrack::sift_mem_would_exceed;
use crate::r3_f2_pc_ffi::preagg_v2_wire::{CPreaggGran, CPreaggPart, CPreaggSpan};
use crate::r3_f2as_ffi::agg_two_core_ffi::abi::{
    CSiftPreaggStored, CSiftTwoCoverage, CTwoCompIndex, CTwoKeyValue, CTwoPartBind, CTwoPreaggCtx,
    TWO_DERIVED_PART_ID, TWO_DIST_BINS, TWO_DIST_SRC_LIST, TWO_MAX_AGGS, TWO_MAX_DIST,
    TWO_PAG_DIST_LIST_MAX, TWO_PAG_DIST_PACKED_MAX, TWO_PDIST_EMPTY, TWO_PDIST_MODE_MASK,
    TWO_PG_BLCKSZ, TWO_PG_MAX_ALLOC, TWO_SEC_VARIANT_EXC, check_derived_mvcc, dlp_preagg,
    pag_dist_ref, pag_group, pg_list_ptrs, preagg_span_ref, preagg_span_unref,
};
use crate::r3_f2as_ffi::agg_two_core_ffi::pg::{
    sift_f2e_pg_read_sec_in_cx, sift_f2pg_two_chunk_cx, sift_f2pg_two_derived_open_query,
    sift_f2pg_two_dist_span_read, sift_f2pg_two_gran_read, sift_f2pg_two_mcxt_alloc,
    sift_f2pg_two_mcxt_switch, sift_f2pg_two_misc_op, sift_f2pg_two_pfree,
    sift_f2pg_two_preagg_record_open, sift_f2pg_two_rel_id, sift_f2pg_two_rstat_inc,
    sift_part_open_desc, sift_preagg_record_section,
};
use crate::r3_f2as_ffi::agg_two_fold_ffi::par::{
    TwoDistInput, TwoDistSet, TwoFoldGran, two_preagg_batch_flush_rs,
};
use crate::r3_f2as_ffi::{err_failed, sift_host_pg_mcxt_reset};

const SIFT_PART_READ_PAGE_SZ: usize = 8240;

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
        // SAFETY: `s` is a valid heap-boxed `TwoSharedSel` on the main thread.
        unsafe { (*s).refs += 1 };
    }
}

#[inline]
pub(crate) unsafe fn two_shared_sel_unref(s: *mut TwoSharedSel) {
    if !s.is_null() {
        // SAFETY: `s` was created with `Box::into_raw`.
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
        // SAFETY: `c` is a valid heap-boxed `TwoSharedComp`.
        unsafe { (*c).refs += 1 };
    }
}

#[inline]
pub(crate) unsafe fn two_shared_comp_unref(c: *mut TwoSharedComp) {
    if !c.is_null() {
        // SAFETY: `c` was created with `Box::into_raw`.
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
        // SAFETY: `d` is a valid heap-boxed `TwoSharedDim`.
        unsafe { (*d).refs += 1 };
    }
}

#[inline]
pub(crate) unsafe fn two_shared_dim_unref(d: *mut TwoSharedDim) {
    if !d.is_null() {
        // SAFETY: `d` was created with `Box::into_raw`.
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
        // SAFETY: `d` is a valid heap-boxed `TwoSharedDist`.
        unsafe { (*d).refs += 1 };
    }
}

#[inline]
pub(crate) unsafe fn two_shared_dist_unref(d: *mut TwoSharedDist) {
    if !d.is_null() {
        // SAFETY: `d` was created with `Box::into_raw`.
        unsafe {
            (*d).refs -= 1;
            if (*d).refs == 0 {
                drop(Box::from_raw(d));
            }
        }
    }
}

/// Pure Rust shared-scan coordinator replacing C `struct TwoSharedScan`.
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

/// Decodes one distinct reference `dref` from a prefetched byte span into `values_out` at `*off`.
///
/// # Safety
/// `base_bytes` must cover `[dref.off - base_off, +dref.len)` when `dref.len != 0`, and
/// `values_out` must cover `*off + cap` entries.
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
    // SAFETY: caller guarantees `base_bytes` and `values_out` cover the requested slices.
    unsafe {
        let bytes: *const u8 = if dref.len != 0 {
            base_bytes.add((u64::from(dref.off) - base_off) as usize)
        } else {
            ptr::null()
        };
        set_out.offset = *off;
        set_out.count = crate::f2c_preagg_derived_ffi::preagg_distinct::sift_preagg_dist_decode(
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
    // SAFETY: `grp`, `pb.pp`, `ctx.u->pipe` are valid.
    unsafe {
        if (((*grp).dim_null_mask >> (d as u32)) & 1) != 0 {
            return false;
        }
        let cd = &(*pb.pp).cube[pb.cube as usize] as *const _ as *const CSiftPreaggCubeDesc;
        sift_agg_preagg_cell_range_matches(
            (*(*ctx.u).pipe).dim[ctx.range_dim as usize].cast::<c_void>(),
            cd,
            grp,
            d,
            true,
            ctx.rpay.as_ptr(),
            (*ctx.outer_spec).nkeys,
            rows,
            nmatch,
        ) && *nmatch > 0
    }
}

pub(crate) unsafe fn two_preagg_has_viable_stored(ctx: &CTwoPreaggCtx) -> bool {
    if ctx.stored.is_null() {
        return false;
    }
    // SAFETY: `ctx.stored` is a PG `List *` of `CSiftPreaggStored *`.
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
    let nb = if cd.bin_meas != 0 { TWO_DIST_BINS } else { 1 };
    // SAFETY: `ctx.plan` is valid.
    let na = unsafe { (*ctx.plan).naggs.clamp(0, TWO_MAX_AGGS as c_int) as usize };
    let mut caps = [0u32; TWO_MAX_AGGS];
    for (j, cap) in caps.iter_mut().enumerate().take(na) {
        if f.bind.dist_mode[j] == TWO_DIST_SRC_LIST {
            *cap = two_preagg_dist_cap(&f.bind, j);
        }
    }
    let mut dims = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
    let mut bins = [0u8; TWO_MAX_DIST * TWO_DIST_BINS];
    let mut ocaps = [0u32; TWO_MAX_DIST * TWO_DIST_BINS];
    // SAFETY: `f.set_slot` is contiguous `[i8; 48]`.
    let slot_flat = unsafe {
        core::slice::from_raw_parts_mut(
            f.set_slot.as_mut_ptr().cast::<i8>(),
            TWO_MAX_DIST * TWO_DIST_BINS,
        )
    };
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

pub(crate) unsafe fn two_preagg_read_dist(
    f: &mut TwoFoldGran,
    cd: &CSiftPreaggCubeDesc,
    budget: u64,
    nvalues: &mut u64,
    err: *mut SiftErrBuf,
) -> u64 {
    let mut lo = u64::MAX;
    let mut hi = 0u64;
    let mut used = 0u64;
    // SAFETY: `f.sel` covers `f.nsel` valid cell indices.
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
        let bytes = sift_f2pg_two_dist_span_read(f.gran.rel, f.gran.pp, lo, span, err);
        if err_failed(err) {
            return 0;
        }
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
    // SAFETY: `ctx`, `o` are valid.
    unsafe {
        if !ctx.shared.is_null() {
            two_preagg_shared_flush_all(ctx.shared, err);
        } else {
            two_preagg_batch_flush_rs(ctx, err);
        }
        if err_failed(err) {
            return;
        }
        let _ = sift_host_pg_mcxt_reset(ctx.part_cx, err);
        if err_failed(err) {
            return;
        }
        let offer = &*o;
        let mut len = 0u64;
        ctx.exceptions = sift_f2e_pg_read_sec_in_cx(
            offer.rel,
            offer.part,
            TWO_SEC_VARIANT_EXC,
            ctx.part_cx,
            &mut len,
            err,
        );
        if err_failed(err) {
            return;
        }
        // `sizeof(SiftVariantExcSummary) == 12` (verified in f2d_storage_ffi).
        ctx.nexceptions = if ctx.exceptions.is_null() {
            0
        } else {
            (len / 12) as c_int
        };
        ctx.part_gen = (*offer.desc.cast::<CSiftPartDesc>()).part_gen;
        ctx.bound = false;
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_preagg_shared_open_part(
    shared_p: *mut c_void,
    rel: *mut c_void,
    o: *const CSiftF2GranOffer,
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    part_out: &mut *const c_void,
    derived_out: &mut *mut SiftDerivedListPart,
    pp_out: &mut *const CPreaggPart,
    err: *mut SiftErrBuf,
) -> bool {
    if shared_p.is_null() || record.is_null() {
        return false;
    }
    // SAFETY: `shared_p`, `rel`, `o`, `record` are valid.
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
        if sift_mem_would_exceed((&raw mut sh.part_mem).cast(), (2 * TWO_PG_BLCKSZ) as usize) {
            return false;
        }
        let old = sift_f2pg_two_mcxt_switch(sh.part_cx);
        let part =
            sift_part_open_desc(rel, (&raw const (*record).part).cast(), TWO_DERIVED_PART_ID);
        let rp = sift_f2pg_two_mcxt_alloc(ptr::null_mut(), SIFT_PART_READ_PAGE_SZ, 0, true, err);
        let mut dlp: *mut SiftDerivedListPart = ptr::null_mut();
        let mut pp: *const CPreaggPart = ptr::null();
        if !err_failed(err) {
            let pr = &mut *part.cast::<CSiftPart>();
            pr.read_page = rp;
            pr.read_page_mask = 0;
            dlp = sift_f2pg_two_derived_open_query(rel, part.cast::<c_void>(), err);
            if !err_failed(err)
                && !dlp.is_null()
                && !check_derived_mvcc(
                    &mut sh.mvcc_cache,
                    sh.part_cx,
                    dlp,
                    stored,
                    record,
                    (*o).snap,
                    err,
                )
            {
                if !err_failed(err) {
                    let _ = sift_f2pg_two_misc_op(2, dlp.cast::<c_void>(), ptr::null_mut(), err);
                }
                dlp = ptr::null_mut();
            }
            if !err_failed(err) {
                pp = if !dlp.is_null() {
                    dlp_preagg(dlp).cast::<CPreaggPart>()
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
        if err_failed(err) {
            return false;
        }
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn two_preagg_shared_read_gran(
    shared_p: *mut c_void,
    rel: *mut c_void,
    part_gen: u64,
    pp: *const CPreaggPart,
    cube: c_int,
    slot: u32,
    spec: *const CSiftPreaggReadSpec,
    spec_key: u64,
    out: &mut CPreaggGran,
    err: *mut SiftErrBuf,
) {
    // SAFETY: `shared_p`, `rel`, `pp` are valid.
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
            sift_f2pg_two_gran_read(rel, pp, cube, slot, shared_part, spec, out, err);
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
            sift_f2pg_two_gran_read(rel, pp, cube, slot, true, spec, out, err);
            out.read_key = spec_key;
        } else {
            let old = sift_f2pg_two_mcxt_switch(sh.span_cx);
            sift_f2pg_two_gran_read(rel, pp, cube, slot, false, spec, out, err);
            out.read_key = spec_key;
            sift_f2pg_two_mcxt_switch(old);
        }
    }
}

pub(crate) unsafe fn two_preagg_shared_reset_cache(
    sh: &mut TwoSharedScanState,
    err: *mut SiftErrBuf,
) {
    // SAFETY: cached pointers were inserted with refcount >= 1 by the helpers below.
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
    // SAFETY: `shared_p` is a live `TwoSharedScanState`.
    unsafe {
        let sh = &*shared_p.cast::<TwoSharedScanState>();
        for i in 0..sh.narms {
            if sh.active[i] {
                two_preagg_batch_flush_rs(&mut *sh.ctxs.add(i), err);
                if err_failed(err) {
                    return;
                }
            }
        }
    }
}

pub(crate) use super::cache_gran::*;
