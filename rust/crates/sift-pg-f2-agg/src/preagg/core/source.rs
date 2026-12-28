use super::abi::{
    ACCESS_SHARE_LOCK, CSiftAggBaseParts, CSiftDerivedBase, CSiftPlanSnapshot,
    CSiftPreaggIndexSpec, CSiftPreaggStored, CSiftPreaggVisibleParts, SIFT_AM_PREAGG,
    SIFT_DERIVED_BATCH_CD, SIFT_DERIVED_BATCH_DV, SIFT_DERIVED_GRANULE_LINKS,
    SIFT_DERIVED_GRANULE_PAYLOAD, SIFT_DERIVED_PART_PARTIALS, SIFT_DERIVED_PAYLOAD_SLICE,
    SIFT_DERIVED_UNSETTLED_DV, SIFT_PREAGG_GRANULE, SIFT_PREAGG_PART, SIFT_PREAGG_UNIT_NONE,
    SIFT_PREAGG_UNIT_PER_GRANULE, SIFT_PREAGG_UNIT_SINGLE_GRAN, SIFT_PREAGG_UNIT_WHOLE_PART,
};
use super::host::{
    has_err, pg_alloc_cur, pg_env, pg_list_append_oid, pg_list_append_ptr, pg_list_free,
    pg_list_len, pg_list_nth_oid, pg_pred_implied, pg_rel_info, rel_base_ok, run_pg_ret,
    sift_derived_kind, sift_host_current_mcxt, sift_index_quarantined, sift_pg_pp_derived_op,
    sift_pg_pp_rel_op, sift_preagg_stored_oid_allowed, store_open_inner,
};
use crate::common::host_free_ptr;
use crate::preagg::elem_month::CSiftF2GranOffer;
use crate::preagg::source_preds::CSiftPreaggBindLayout;
use crate::proj::host_store::sift_r3_rs_agg_host_base;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::pg::INVALID_BLOCK_NUMBER;
use sift_abi::{HostRel, SiftErrBuf};
use sift_f2_agg::preagg::source_rank::{VisiblePartCand, select_and_sort_visible_parts};
use sift_pg_agg_plan_cold::plan::quarantine::orch::sift_quarantine_planned;
use sift_pg_f2_scope::preagg::derived::abi::SiftDerivedRecord;
use sift_pg_f2_scope::preagg::v2_join::sift_preagg_same_cube;
use sift_pg_f2_storage::storage::abi::SiftPartDesc;
use sift_pg_f2_storage::storage::derived::core::sift_proj_part_meets_pend;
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
    r.granule.wrapping_sub(derived_slice_offset(r))
}
#[inline]
pub(crate) const fn derived_payload_slot(r: &SiftDerivedRecord, g: u32) -> u32 {
    derived_slice_offset(r).wrapping_add(g.wrapping_sub(r.granule))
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
pub(crate) fn preagg_record_unit(
    stored: &CSiftPreaggStored,
    record: *const SiftDerivedRecord,
    desc: *const SiftPartDesc,
) -> u32 {
    if record.is_null() || desc.is_null() {
        return SIFT_PREAGG_UNIT_NONE;
    }
    let (sr, rr, dr) = unsafe { (stored, &*record, &*desc) };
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
            SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
        } else {
            SIFT_PREAGG_UNIT_WHOLE_PART as u32
        };
    }
    if sr.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS {
        return if rr.part.ngranules == 1 && dr.ngranules == 1 {
            SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
        } else {
            SIFT_PREAGG_UNIT_PER_GRANULE
        };
    }
    if rr.part.ngranules == 1 && dr.ngranules == 1 {
        return SIFT_PREAGG_UNIT_SINGLE_GRAN as u32;
    }
    if rr.part.ngranules == 1 {
        return SIFT_PREAGG_UNIT_WHOLE_PART as u32;
    }
    if rr.part.ngranules == dr.ngranules {
        return SIFT_PREAGG_UNIT_PER_GRANULE;
    }
    SIFT_PREAGG_UNIT_NONE
}
#[inline]
pub(crate) unsafe fn preagg_offer_reads_partials(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    o: &CSiftF2GranOffer,
) -> bool {
    unsafe {
        let (sr, rr, or) = (stored, record, o);
        if or.gd.is_null() || sr.has_lookup || (rr.link.flags & SIFT_DERIVED_PART_PARTIALS) == 0 {
            return false;
        }
        if derived_is_slice(rr) {
            return true;
        }
        preagg_record_unit(stored, record, or.desc.cast()) == SIFT_PREAGG_UNIT_WHOLE_PART as u32
            && (sr.ledger.header.link_mode == SIFT_DERIVED_GRANULE_LINKS
                || !preagg_dv_current(rr, &*or.desc.cast::<SiftPartDesc>())
                || (rr.link.flags & SIFT_DERIVED_BATCH_CD) != 0)
    }
}
#[inline]
pub(super) unsafe fn preagg_record_covers_offer(
    stored: &CSiftPreaggStored,
    record: &SiftDerivedRecord,
    o: &CSiftF2GranOffer,
) -> bool {
    unsafe {
        let unit = preagg_record_unit(stored, record, o.desc.cast());
        if o.gd.is_null() {
            unit == SIFT_PREAGG_UNIT_WHOLE_PART as u32
                || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
        } else {
            unit == SIFT_PREAGG_UNIT_PER_GRANULE
                || unit == SIFT_PREAGG_UNIT_SINGLE_GRAN as u32
                || preagg_offer_reads_partials(stored, record, o)
        }
    }
}
pub unsafe fn sift_preagg_bind_same_layout(
    layout: *const CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) -> bool {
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
            if !sift_preagg_same_cube(ptr::from_ref(&lr.cube[k]), ptr::from_ref(&(*pp).cube[k])) {
                return false;
            }
        }
        true
    }
}
pub unsafe fn sift_preagg_bind_save_layout(
    layout: *mut CSiftPreaggBindLayout,
    pp: *const super::abi::CSiftPreaggPart,
) {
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
pub unsafe extern "C" fn sift_agg_preagg_visible_parts(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    snap: *mut sift_abi::HostSnap,
    plan_p: *mut *const CSiftPlanSnapshot,
    att_bloom: u64,
) -> CSiftPreaggVisibleParts {
    let empty = CSiftPreaggVisibleParts {
        clean: ptr::null_mut(),
        cd_bloom: ptr::null_mut(),
        nclean: 0,
        nparts: 0,
    };
    unsafe {
        run_pg_ret(ptr::null_mut(), empty, |err| {
            let mut parts = CSiftAggBaseParts::default();
            let host_s = super::abi::CSiftAggProjHost::for_base(
                if heap != base.cast() {
                    heap
                } else {
                    ptr::null_mut()
                },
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
            return_on_error!(err, empty);
            let n = parts.n.max(0) as usize;
            let alloc_n = n.max(1);
            let clean = pg_alloc_cur(alloc_n * size_of::<*const SiftPartDesc>(), false)
                .cast::<*const SiftPartDesc>();
            let cd_bloom = pg_alloc_cur(alloc_n * size_of::<u64>(), true).cast::<u64>();
            let mut cands = Vec::with_capacity(n);
            let plan = *plan_p;
            for (i, p) in sift_pg_base::guard::opt_slice(parts.part, n)
                .iter()
                .enumerate()
            {
                let seg = *parts.part_seg.add(i) as usize;
                let pdel = *parts.seg_pdel.add(seg);
                let meets_pend = sift_proj_part_meets_pend(
                    (p as *const sift_pg_f2_storage::storage::abi::structs::CSiftPartDesc).cast(),
                    pdel.cast(),
                );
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
            let nkept =
                select_and_sort_visible_parts(&cands, att_bloom, heap != base.cast(), &mut kept);
            for (i, &idx) in kept[..nkept].iter().enumerate() {
                *clean.add(i) = parts.part.add(idx as usize).cast();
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
    heap: *mut HostRel,
    preferred: u32,
    veto: *const c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let am = pg_env().preagg_am;
    if am == 0 {
        return ptr::null_mut();
    }
    unsafe {
        let indexes = sift_pg_pp_rel_op(4, preferred, heap, 0, ptr::null(), ptr::null(), err);
        return_on_error!(err, ptr::null_mut());
        let mut out = ptr::null_mut();
        let n = pg_list_len(indexes.cast());
        for i in 0..n {
            let oid = pg_list_nth_oid(indexes.cast(), i);
            let relam = sift_pg_pp_rel_op(5, oid, ptr::null_mut(), 0, ptr::null(), ptr::null(), err)
                as usize as u32;
            if has_err(err) {
                pg_list_free(indexes.cast());
                return ptr::null_mut();
            }
            let allowed = sift_preagg_stored_oid_allowed(oid, veto.cast());
            if relam == am && allowed {
                out = pg_list_append_oid(out, oid, &mut *err);
                if has_err(err) {
                    pg_list_free(indexes.cast());
                    return ptr::null_mut();
                }
            }
        }
        pg_list_free(indexes.cast());
        out.cast()
    }
}
pub unsafe extern "C" fn sift_preagg_stored_candidates(
    heap: *mut HostRel,
    preferred: u32,
    veto: *const sift_abi::PgList,
) -> *mut sift_abi::PgList {
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |eb| {
            stored_candidates_inner(heap, preferred, veto.cast(), eb).cast()
        })
    }
}
pub(crate) struct StoredCanOpenInnerArgs {
    pub(crate) heap: *mut HostRel,
    pub(crate) base: *mut u8,
    pub(crate) derived: *mut c_void,
    pub(crate) fact_quals: *const c_void,
    pub(crate) group_leaf: c_int,
    pub(crate) binding_out: *mut CSiftDerivedBase,
    pub(crate) spec_out: *mut *const CSiftPreaggIndexSpec,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn stored_can_open_inner(
    StoredCanOpenInnerArgs {
        heap,
        base,
        derived,
        fact_quals,
        group_leaf,
        binding_out,
        spec_out,
        err,
    }: StoredCanOpenInnerArgs,
) -> bool {
    unsafe {
        let di = pg_rel_info(derived.cast(), false, err);
        return_on_error!(err, false);
        let quar = sift_index_quarantined(derived.cast());
        if !di.indisvalid
            || sift_derived_kind(di.am) != SIFT_AM_PREAGG as u32
            || quar
            || !pg_pred_implied(di.indpred, fact_quals.cast_mut().cast(), false, &mut *err)
            || has_err(err)
        {
            if quar && !has_err(err) {
                sift_quarantine_planned(derived.cast());
            }
            return false;
        }
        let mut b = CSiftDerivedBase::default();
        if rel_base_ok(heap, base.cast(), err) {
            let st = store_open_inner(base.cast(), &mut *err);
            return_on_error!(err, false);
            sift_pg_pp_derived_op(
                0,
                heap,
                derived.cast(),
                base.cast(),
                st,
                &mut b,
                crate::preagg::core::host::SiftPgPpDerivedOpArgs {
                    spec_out: ptr::null_mut(),
                    hdr_out: ptr::null_mut(),
                    oid_out: ptr::null_mut(),
                    gran_out: ptr::null_mut(),
                    err: &mut *err,
                },
            );
            return_on_error!(err, false);
        }
        let mut sp = ptr::null();
        if !b.rel.is_null() {
            sift_pg_pp_derived_op(
                2,
                heap,
                derived.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut b,
                crate::preagg::core::host::SiftPgPpDerivedOpArgs {
                    spec_out: &mut sp,
                    hdr_out: ptr::null_mut(),
                    oid_out: ptr::null_mut(),
                    gran_out: ptr::null_mut(),
                    err: &mut *err,
                },
            );
            return_on_error!(err, false);
        }
        let sp = sp.cast::<CSiftPreaggIndexSpec>();
        if sp.is_null() || (group_leaf >= 0 && (*sp).group_leaf != group_leaf) {
            return false;
        }
        sift_pg_base::guard::write_opt(binding_out, b);
        sift_pg_base::guard::write_opt(spec_out, sp);
        true
    }
}
pub unsafe extern "C" fn sift_preagg_stored_can_open(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    derived: *mut sift_abi::HostRel,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
    binding: *mut CSiftDerivedBase,
    spec: *mut *const CSiftPreaggIndexSpec,
) -> bool {
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            stored_can_open_inner(StoredCanOpenInnerArgs {
                heap,
                base: base.cast(),
                derived: derived.cast(),
                fact_quals: fact_quals.cast(),
                group_leaf,
                binding_out: binding,
                spec_out: spec,
                err: eb,
            })
        })
    }
}
pub(crate) unsafe fn stored_open_inner(
    stored: *mut CSiftPreaggStored,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    indexoid: u32,
    fact_quals: *const c_void,
    group_leaf: c_int,
    err: *mut SiftErrBuf,
) -> bool {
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
        let (mut binding, mut spec) = (CSiftDerivedBase::default(), ptr::null());
        if !stored_can_open_inner(StoredCanOpenInnerArgs {
            heap,
            base: base.cast(),
            derived,
            fact_quals,
            group_leaf,
            binding_out: &mut binding,
            spec_out: &mut spec,
            err,
        }) || has_err(err)
        {
            let mut close_eb = SiftErrBuf::default();
            sift_pg_pp_rel_op(
                3,
                0,
                derived.cast(),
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
            derived.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            crate::preagg::core::host::SiftPgPpDerivedOpArgs {
                spec_out: ptr::null_mut(),
                hdr_out: ptr::null_mut(),
                oid_out: ptr::null_mut(),
                gran_out: &mut gran,
                err: &mut *err,
            },
        );
        let ri = pg_rel_info(derived.cast(), true, err);
        if has_err(err) {
            let mut close_eb = SiftErrBuf::default();
            sift_pg_pp_rel_op(
                3,
                0,
                derived.cast(),
                100 + ACCESS_SHARE_LOCK,
                ptr::null(),
                ptr::null(),
                &mut close_eb,
            );
            return false;
        }
        let sr = &mut *stored;
        let sp = &*spec;
        sr.index = derived.cast();
        sr.heap = heap;
        sr.att_bloom = sp.att_bloom;
        sr.inputs = sp.input_leaves;
        sr.live = heap != base.cast();
        sr.binding = binding;
        sr.granularity = gran;
        sr.has_lookup = !sp.lookup_decl.is_null();
        sr.ndims = sp.plan.cube[0].ndims;
        sr.cell_size = sp.plan.cube[0].cell_size() as u32;
        let nc = sp.plan.ncubes.max(0) as usize;
        for k in 1..nc {
            let cs = sp.plan.cube[k].cell_size() as u32;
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
pub unsafe extern "C" fn sift_preagg_stored_open(
    stored: *mut CSiftPreaggStored,
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    indexoid: u32,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
) -> bool {
    unsafe {
        run_pg_ret(ptr::null_mut(), false, |eb| {
            stored_open_inner(
                stored,
                heap,
                base,
                indexoid,
                fact_quals.cast(),
                group_leaf,
                eb,
            )
        })
    }
}
pub unsafe extern "C" fn sift_preagg_stored_open_shared(
    heap: *mut HostRel,
    base: *mut sift_abi::HostRel,
    fact_quals: *const sift_abi::PgList,
    group_leaf: c_int,
    vetos: *const *const sift_abi::PgList,
    nvetos: c_int,
) -> *mut sift_abi::PgList {
    if group_leaf < 0 {
        return ptr::null_mut();
    }
    unsafe {
        run_pg_ret(ptr::null_mut(), ptr::null_mut(), |err| {
            let oids = stored_candidates_inner(heap, 0, ptr::null(), err);
            return_on_error!(err, ptr::null_mut());
            let mut out: *mut c_void = ptr::null_mut();
            let n = pg_list_len(oids.cast());
            for idx in 0..n {
                let oid = pg_list_nth_oid(oids.cast(), idx);
                let mut allowed = nvetos <= 0;
                for i in 0..(nvetos.max(0) as usize) {
                    if allowed {
                        break;
                    }
                    allowed = sift_preagg_stored_oid_allowed(oid, (*vetos.add(i)).cast());
                }
                if allowed {
                    let stored = pg_alloc_cur(size_of::<CSiftPreaggStored>(), true)
                        .cast::<CSiftPreaggStored>();
                    let ok = stored_open_inner(
                        stored,
                        heap,
                        base,
                        oid,
                        fact_quals.cast(),
                        group_leaf,
                        err,
                    );
                    if has_err(err) {
                        let mut ce = SiftErrBuf::default();
                        stored_close_list_inner(out.cast(), &mut ce);
                        return ptr::null_mut();
                    }
                    if ok {
                        out = pg_list_append_ptr(out.cast(), stored.cast(), err).cast();
                        if has_err(err) {
                            let mut ce = SiftErrBuf::default();
                            stored_close_inner(stored, &mut ce);
                            stored_close_list_inner(out.cast(), &mut ce);
                            return ptr::null_mut();
                        }
                    } else {
                        host_free_ptr(stored);
                    }
                }
            }
            pg_list_free(oids.cast());
            out.cast()
        })
    }
}
pub(crate) use super::source_ledger::*;
pub(crate) use super::source_live::*;
