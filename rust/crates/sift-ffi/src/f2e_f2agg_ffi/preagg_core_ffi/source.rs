//! Complete Rust cutover of `src/col/f2/agg/preagg_source.c`.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::SiftErrBuf;
use sift_f2_agg::preagg::source_rank::{VisiblePartCand, select_and_sort_visible_parts};

use super::abi::{
    ACCESS_SHARE_LOCK, CSiftAggBaseParts, CSiftDerivedBase, CSiftPlanSnapshot,
    CSiftPreaggIndexSpec, CSiftPreaggStored, CSiftPreaggVisibleParts, SIFT_AM_PREAGG,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_PAYLOAD_SLICE,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_NONE,
    SIFT_PREAGG_UNIT_PER_GRANULE, SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART,
};
use super::host::{
    has_err, pag_cell_size, pg_alloc_cur, pg_env, pg_list_append_oid, pg_list_append_ptr,
    pg_list_free, pg_list_len, pg_list_nth_oid, pg_pred_implied, pg_rel_info, rel_base_ok,
    run_pg_ret, sift_derived_kind, sift_host_current_mcxt, sift_index_quarantined,
    sift_pg_pp_derived_op, sift_pg_pp_rel_op, sift_preagg_stored_oid_allowed, store_open_inner,
};
use crate::f2_derived_compact_ffi::SiftPartDesc;
use crate::f2_derived_compact_ffi::derived::sift_proj_part_meets_pend;
use crate::f2c_preagg_derived_ffi::derived_abi::SiftDerivedRecord;
use crate::f2c_preagg_derived_ffi::preagg_v2_join::sift_preagg_same_cube;
use crate::f2e_f2agg_ffi::host_free_ptr;
use crate::f2e_f2agg_ffi::preagg_elem_month::CSiftF2GranOffer;
use crate::f2e_f2agg_ffi::preagg_source_preds::CSiftPreaggBindLayout;
use crate::r3_ajsp_ffi::quar_orch::sift_quarantine_planned;
use crate::r3_f2as_ffi::proj_host_store::sift_r3_rs_agg_host_base;

use sift_abi::pg::INVALID_BLOCK_NUMBER;

#[inline]
pub(crate) const fn derived_is_slice(r: &SiftDerivedRecord) -> bool {
    (r.link.flags & SIFT_DERIVED_PAYLOAD_SLICE) != 0
}

#[inline]
pub(crate) const fn derived_slice_offset(r: &SiftDerivedRecord) -> u32 {
    if derived_is_slice(r) {
        r.payload_slice & 0xFFFF
    } else {
        0
    }
}

#[inline]
pub(crate) const fn derived_granule_span(r: &SiftDerivedRecord) -> u32 {
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        return 1;
    }
    if derived_is_slice(r) {
        return r.payload_slice >> 16;
    }
    r.part.ngranules
}

#[inline]
pub(crate) const fn derived_payload_base_granule(r: &SiftDerivedRecord) -> u32 {
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        r.granule
    } else if derived_is_slice(r) {
        r.granule.saturating_sub(derived_slice_offset(r))
    } else {
        0
    }
}

#[inline]
pub(crate) const fn derived_payload_slot(r: &SiftDerivedRecord, g: u32) -> u32 {
    if (r.link.flags & SIFT_DERIVED_GRANULE_PAYLOAD) != 0 {
        0
    } else if derived_is_slice(r) {
        g.wrapping_sub(derived_payload_base_granule(r))
    } else {
        g
    }
}

#[inline]
pub(crate) const fn preagg_dv_current(r: &SiftDerivedRecord, desc: &SiftPartDesc) -> bool {
    let want_dv_gen = if desc.dv_blk == INVALID_BLOCK_NUMBER {
        0
    } else {
        desc.dv_gen
    };
    (r.link.flags & SIFT_DERIVED_UNSETTLED_DV) == 0
        && r.link.src_dv_gen == want_dv_gen
        && r.link.src_ndead == (desc.ndead as u32)
}

#[inline]
pub(crate) fn preagg_record_unit(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    desc: *const SiftPartDesc,
) -> u32 {
    if stored.is_null() || record.is_null() || desc.is_null() {
        return SIFT_PREAGG_UNIT_NONE;
    }
    // SAFETY: pointers checked non-null.
    let (sr, rr, dr) = unsafe { (&*stored, &*record, &*desc) };
    if sr.granularity == SIFT_PREAGG_GRANULE || sr.has_lookup {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if sr.granularity != SIFT_PREAGG_PART {
        return SIFT_PREAGG_UNIT_NONE;
    }
    if derived_is_slice(rr) {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    if ((rr.link.flags & SIFT_DERIVED_PART_PARTIALS) != 0
        || (rr.link.flags & SIFT_DERIVED_BATCH_DV) == 0)
        && rr.granule == 0
        && derived_granule_span(rr) == dr.ngranules
    {
        return if dr.ngranules == 1 {
            SIFT_PREAGG_UNIT_SINGLE_GRAN
        } else {
            SIFT_PREAGG_UNIT_WHOLE_PART
        };
    }
    if sr.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        return if rr.part.ngranules == 1 && dr.ngranules == 1 {
            SIFT_PREAGG_UNIT_SINGLE_GRAN
        } else {
            SIFT_PREAGG_UNIT_PER_GRANULE
        };
    }
    if rr.part.ngranules == 1 && dr.ngranules == 1 {
        return SIFT_PREAGG_UNIT_SINGLE_GRAN;
    }
    if rr.part.ngranules == 1 {
        return SIFT_PREAGG_UNIT_WHOLE_PART;
    }
    if rr.part.ngranules == dr.ngranules {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    SIFT_PREAGG_UNIT_NONE
}

#[inline]
pub(crate) unsafe fn preagg_offer_reads_partials(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: pointers valid per contract.
    unsafe {
        let (sr, rr, or) = (&*stored, &*record, &*o);
        if or.gd.is_null() || sr.has_lookup || (rr.link.flags & SIFT_DERIVED_PART_PARTIALS) == 0 {
            return false;
        }
        if derived_is_slice(rr) {
            return true;
        }
        preagg_record_unit(stored, record, or.desc.cast()) == SIFT_PREAGG_UNIT_WHOLE_PART
            && (sr.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                || !preagg_dv_current(rr, &*or.desc.cast::<SiftPartDesc>())
                || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
    }
}

#[inline]
pub(super) unsafe fn preagg_record_covers_offer(
    stored: *const CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    o: *const CSiftF2GranOffer,
) -> bool {
    // SAFETY: pointers valid.
    unsafe {
        let unit = preagg_record_unit(stored, record, (*o).desc.cast());
        if (*o).gd.is_null() {
            unit == SIFT_PREAGG_UNIT_WHOLE_PART || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN
        } else {
            unit == SIFT_PREAGG_UNIT_PER_GRANULE
                || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN
                || preagg_offer_reads_partials(stored, record, o)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_bind_same_layout(
    layout: *const CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) -> bool {
    // SAFETY: `layout` is valid; `pp` is null-checked.
    unsafe {
        let lr = &*layout;
        let pn = if pp.is_null() {
            0
        } else {
            c_int::from((*pp).ncubes)
        };
        if lr.ncubes != pn {
            return false;
        }
        for k in 0..(lr.ncubes.max(0) as usize) {
            if !sift_preagg_same_cube(
                ptr::from_ref(&lr.cube[k]).cast(),
                ptr::from_ref(&(*pp).cube[k]).cast(),
            ) {
                return false;
            }
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_bind_save_layout(
    layout: *mut CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) {
    // SAFETY: `layout` is valid; `pp` is null-checked.
    unsafe {
        let lr = &mut *layout;
        lr.ncubes = if pp.is_null() {
            0
        } else {
            c_int::from((*pp).ncubes)
        };
        if !pp.is_null() && lr.ncubes > 0 {
            let n = lr.ncubes as usize;
            let src = &(*pp).cube;
            lr.cube[..n].copy_from_slice(&src[..n]);
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_preagg_visible_parts(
    heap: *mut c_void,
    base: *mut c_void,
    snap: *mut c_void,
    plan_p: *mut *const CSiftPlanSnapshot,
    att_bloom: u64,
) -> CSiftPreaggVisibleParts {
    let empty = CSiftPreaggVisibleParts {
        clean: ptr::null_mut(),
        cd_bloom: ptr::null_mut(),
        nclean: 0,
        nparts: 0,
    };
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), empty, |err| {
            let mut parts: CSiftAggBaseParts = core::mem::zeroed();
            let host_s = super::abi::CSiftAggProjHost::for_base(
                if heap != base { heap } else { ptr::null_mut() },
                base,
                snap,
                ptr::null_mut(),
                att_bloom,
                ptr::null(),
                false,
            );
            sift_r3_rs_agg_host_base(
                ptr::addr_of!(host_s).cast(),
                plan_p.cast(),
                false,
                ptr::addr_of_mut!(parts).cast(),
                err,
            );
            if has_err(err) {
                return empty;
            }
            let n = parts.n.max(0) as usize;
            let alloc_n = n.max(1);
            let clean = pg_alloc_cur(alloc_n * size_of::<*const SiftPartDesc>(), false)
                .cast::<*const SiftPartDesc>();
            let cd_bloom = pg_alloc_cur(alloc_n * size_of::<u64>(), true).cast::<u64>();
            let mut cands = Vec::with_capacity(n);
            let plan = *plan_p;
            for i in 0..n {
                let p = &*parts.part.add(i);
                let seg = *parts.part_seg.add(i) as usize;
                let pdel = *parts.seg_pdel.add(seg);
                let meets_pend = sift_proj_part_meets_pend(p, pdel.cast());
                let seg_has_pdel_and_cd =
                    !pdel.is_null() && (*(*plan).tails.add(seg)).has_col_delta;
                cands.push(VisiblePartCand {
                    part_gen: p.part_gen,
                    level: p.level,
                    vis: *parts.vis.add(i),
                    cd_bloom: *parts.cd_bloom.add(i),
                    meets_pend,
                    seg_has_pdel_and_cd,
                });
            }
            let mut kept = vec![0u32; n];
            let nkept = select_and_sort_visible_parts(&cands, att_bloom, heap != base, &mut kept);
            for (i, &idx) in kept[..nkept].iter().enumerate() {
                *clean.add(i) = parts.part.add(idx as usize);
                *cd_bloom.add(i) = *parts.cd_bloom.add(idx as usize);
            }
            CSiftPreaggVisibleParts {
                clean,
                cd_bloom,
                nclean: nkept as c_int,
                nparts: parts.n,
            }
        })
    }
}

pub(crate) unsafe fn stored_candidates_inner(
    heap: *mut c_void,
    preferred: u32,
    veto: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let am = pg_env().preagg_am;
    if am == 0 {
        return ptr::null_mut();
    }
    // SAFETY: guarded PG RelationGetIndexList + sift_relid_relam.
    unsafe {
        let indexes = sift_pg_pp_rel_op(4, preferred, heap, 0, ptr::null(), ptr::null(), err);
        if has_err(err) {
            return ptr::null_mut();
        }
        let mut out = ptr::null_mut();
        let n = pg_list_len(indexes);
        for i in 0..n {
            let oid = pg_list_nth_oid(indexes, i);
            let relam = sift_pg_pp_rel_op(5, oid, ptr::null_mut(), 0, ptr::null(), ptr::null(), err)
                as usize as u32;
            if has_err(err) {
                pg_list_free(indexes);
                return ptr::null_mut();
            }
            let allowed = sift_preagg_stored_oid_allowed(oid, veto);
            if relam == am && allowed {
                out = pg_list_append_oid(out, oid, err);
                if has_err(err) {
                    pg_list_free(indexes);
                    return ptr::null_mut();
                }
            }
        }
        pg_list_free(indexes);
        out
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_candidates(
    heap: *mut c_void,
    preferred: u32,
    veto: *const c_void,
) -> *mut c_void {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |eb| {
            stored_candidates_inner(heap, preferred, veto, eb)
        })
    }
}

pub(crate) unsafe fn stored_can_open_inner(
    heap: *mut c_void,
    base: *mut c_void,
    derived: *mut c_void,
    fact_quals: *const c_void,
    group_leaf: c_int,
    binding_out: *mut CSiftDerivedBase,
    spec_out: *mut *const CSiftPreaggIndexSpec,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: guarded PG calls.
    unsafe {
        let di = pg_rel_info(derived, false, err);
        if has_err(err) {
            return false;
        }
        let quar = sift_index_quarantined(derived);
        if !di.indisvalid
            || sift_derived_kind(di.am) != SIFT_AM_PREAGG
            || quar
            || !pg_pred_implied(di.indpred, fact_quals.cast_mut(), false, err)
            || has_err(err)
        {
            if quar && !has_err(err) {
                sift_quarantine_planned(derived);
            }
            return false;
        }
        let mut b = CSiftDerivedBase::default();
        if rel_base_ok(heap, base, err) {
            let st = store_open_inner(base, err);
            if has_err(err) {
                return false;
            }
            sift_pg_pp_derived_op(
                0,
                heap,
                derived,
                base,
                st,
                &mut b,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return false;
            }
        }
        let mut sp: *const c_void = ptr::null();
        if !b.rel.is_null() {
            sift_pg_pp_derived_op(
                2,
                heap,
                derived,
                ptr::null_mut(),
                ptr::null_mut(),
                &mut b,
                &mut sp,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            );
            if has_err(err) {
                return false;
            }
        }
        let sp = sp.cast::<CSiftPreaggIndexSpec>();
        if sp.is_null() || (group_leaf >= 0 && (*sp).group_leaf != group_leaf) {
            return false;
        }
        if !binding_out.is_null() {
            *binding_out = b;
        }
        if !spec_out.is_null() {
            *spec_out = sp;
        }
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_can_open(
    heap: *mut c_void,
    base: *mut c_void,
    derived: *mut c_void,
    fact_quals: *const c_void,
    group_leaf: c_int,
    binding: *mut CSiftDerivedBase,
    spec: *mut *const CSiftPreaggIndexSpec,
) -> bool {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            stored_can_open_inner(
                heap, base, derived, fact_quals, group_leaf, binding, spec, eb,
            )
        })
    }
}

pub(crate) unsafe fn stored_open_inner(
    stored: *mut CSiftPreaggStored,
    heap: *mut c_void,
    base: *mut c_void,
    indexoid: u32,
    fact_quals: *const c_void,
    group_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    // SAFETY: guarded PG calls.
    unsafe {
        let derived = sift_pg_pp_rel_op(
            2,
            indexoid,
            ptr::null_mut(),
            ACCESS_SHARE_LOCK,
            ptr::null(),
            ptr::null(),
            err,
        );
        if derived.is_null() || has_err(err) {
            return false;
        }
        let mut binding = CSiftDerivedBase::default();
        let mut spec: *const CSiftPreaggIndexSpec = ptr::null();
        if !stored_can_open_inner(
            heap,
            base,
            derived,
            fact_quals,
            group_leaf,
            &mut binding,
            &mut spec,
            err,
        ) || has_err(err)
        {
            let mut close_eb = SiftErrBuf::zeroed();
            sift_pg_pp_rel_op(
                3,
                0,
                derived,
                100 + ACCESS_SHARE_LOCK,
                ptr::null(),
                ptr::null(),
                &mut close_eb,
            );
            return false;
        }
        let mut gran = 0u32;
        sift_pg_pp_derived_op(
            5,
            ptr::null_mut(),
            derived,
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            &mut gran,
            err,
        );
        let ri = pg_rel_info(derived, true, err);
        if has_err(err) {
            let mut close_eb = SiftErrBuf::zeroed();
            sift_pg_pp_rel_op(
                3,
                0,
                derived,
                100 + ACCESS_SHARE_LOCK,
                ptr::null(),
                ptr::null(),
                &mut close_eb,
            );
            return false;
        }
        let sr = &mut *stored;
        let sp = &*spec;
        sr.index = derived;
        sr.heap = heap;
        sr.att_bloom = sp.att_bloom;
        sr.inputs = sp.input_leaves;
        sr.live = heap != base;
        sr.binding = binding;
        sr.granularity = gran;
        sr.has_lookup = !sp.lookup_decl.is_null();
        sr.ndims = sp.plan.cube[0].ndims;
        sr.cell_size = pag_cell_size(&sp.plan.cube[0]);
        let nc = sp.plan.ncubes.max(0) as usize;
        for k in 1..nc {
            let cs = pag_cell_size(&sp.plan.cube[k]);
            if sp.plan.cube[k].ndims < sr.ndims {
                sr.ndims = sp.plan.cube[k].ndims;
            }
            if cs < sr.cell_size {
                sr.cell_size = cs;
            }
        }
        sr.nblocks = ri.nblocks;
        sr.plan_layout.ncubes = sp.plan.ncubes;
        sr.plan_layout.cube[..nc].copy_from_slice(&sp.plan.cube[..nc]);
        sr.open_cx = sift_host_current_mcxt();
        sr.ledger_loaded = false;
        sr.ledger_ready = false;
        true
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_open(
    stored: *mut CSiftPreaggStored,
    heap: *mut c_void,
    base: *mut c_void,
    indexoid: u32,
    fact_quals: *const c_void,
    group_leaf: c_int,
) -> bool {
    // SAFETY: runs inside PG FFI frame.
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            stored_open_inner(stored, heap, base, indexoid, fact_quals, group_leaf, eb)
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_preagg_stored_open_shared(
    heap: *mut c_void,
    base: *mut c_void,
    fact_quals: *const c_void,
    group_leaf: c_int,
    vetos: *const *const c_void,
    nvetos: c_int,
) -> *mut c_void {
    if group_leaf < 0 {
        return ptr::null_mut();
    }
    // SAFETY: closes any opened stored preaggs before raising on PG error.
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |err| {
            let oids = stored_candidates_inner(heap, 0, ptr::null(), err);
            if has_err(err) {
                return ptr::null_mut();
            }
            let mut out: *mut c_void = ptr::null_mut();
            let n = pg_list_len(oids);
            for idx in 0..n {
                let oid = pg_list_nth_oid(oids, idx);
                let mut allowed = nvetos <= 0;
                for i in 0..(nvetos.max(0) as usize) {
                    if allowed {
                        break;
                    }
                    allowed = sift_preagg_stored_oid_allowed(oid, *vetos.add(i));
                }
                if allowed {
                    let stored = pg_alloc_cur(size_of::<CSiftPreaggStored>(), true)
                        .cast::<CSiftPreaggStored>();
                    let ok =
                        stored_open_inner(stored, heap, base, oid, fact_quals, group_leaf, err);
                    if has_err(err) {
                        let mut ce = SiftErrBuf::zeroed();
                        stored_close_list_inner(out, &mut ce);
                        return ptr::null_mut();
                    }
                    if ok {
                        out = pg_list_append_ptr(out, stored.cast(), err);
                        if has_err(err) {
                            let mut ce = SiftErrBuf::zeroed();
                            stored_close_inner(stored, &mut ce);
                            stored_close_list_inner(out, &mut ce);
                            return ptr::null_mut();
                        }
                    } else {
                        host_free_ptr(stored.cast());
                    }
                }
            }
            pg_list_free(oids);
            out
        })
    }
}

pub(crate) use super::source_ledger::*;
pub(crate) use super::source_live::*;
