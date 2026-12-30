use crate::preagg::core::abi::{CSiftDerivedBase, CSiftDerivedPredicate};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf;

#[inline]
fn rel_out_ptr(
    mut result: *mut u8,
    call: impl FnOnce(*mut *mut HostRel, *mut sift_abi::SiftErrBuf) -> SiftStatus,
) -> Result<*const u8, SiftError> {
    pg_try(|eb| call((&raw mut result).cast(), eb))?;
    Ok(result.cast_const())
}

#[inline]
fn flag_ok(
    call: impl FnOnce(&mut bool, *mut sift_abi::SiftErrBuf) -> SiftStatus,
) -> Result<bool, SiftError> {
    let mut matched = false;
    pg_try(|eb| call(&mut matched, eb))?;
    Ok(matched)
}

#[inline]
fn void_out_ptr(
    mut result: *mut u8,
    call: impl FnOnce(*mut *mut c_void, *mut sift_abi::SiftErrBuf) -> SiftStatus,
) -> Result<*mut u8, SiftError> {
    pg_try(|eb| call((&raw mut result).cast(), eb))?;
    Ok(result)
}

pub(crate) unsafe fn pp_pred_ctx_begin(
    heap: *mut HostRel,
    indpred: *mut c_void,
    pred: *mut CSiftDerivedPredicate,
) -> Result<(), SiftError> {
    let mut context = pred.cast();
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_predicate_begin(heap.cast(), indpred.cast(), &mut context, eb)
    })
}

pub(crate) unsafe fn pp_pred_ctx_eval(
    pred: *mut CSiftDerivedPredicate,
    base: *const CSiftDerivedBase,
    cells: *const c_void,
    atts: *const c_int,
    leaves: *const c_int,
    n: c_int,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        leaf::preaggregate::derived_scalar_datum(
            pred.cast(),
            crate::common::host_arg(base),
            cells.cast_mut(),
            crate::common::host_arg(atts),
            crate::common::host_arg(leaves),
            n,
            m,
            eb,
        )
    })
}

pub(crate) unsafe fn sift_pg_pp_collect_query_rels(
    q: *const c_void,
    state: *mut c_void,
    level: usize,
    record_covered: bool,
    mark_cov: unsafe extern "C" fn(*mut c_void, usize, c_int),
    add_rel: unsafe extern "C" fn(*mut c_void, usize, u32),
) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::LeafBPpWalkQ::new(
        level as u64,
        record_covered,
        crate::common::host_arg(q),
        state,
        ptr::with_exposed_provenance_mut(mark_cov as usize),
        ptr::with_exposed_provenance_mut(add_rel as usize),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn pp_preagg_rows_known(
    vet: *mut u8,
    vis: *mut u8,
    offer: *const u8,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::AggPreaggRowsKnown::new(
        vet.cast(),
        vis.cast(),
        crate::common::host_arg(offer),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn pp_serializable_conflict_out_needed(
    rel: *mut u8,
    snap: *mut u8,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        leaf::preaggregate::check_for_serializable_conflict_out_needed(
            rel.cast(),
            snap.cast(),
            m,
            eb,
        )
    })
}

pub(crate) fn pp_stat_add(stat_id: c_int, delta: u64) -> Result<(), SiftError> {
    let mut a = leaf::primitives::StatAdd::new(stat_id, delta);
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn pp_agg_key_bin(spec: *const u8, u0: u64) -> Result<*const u8, SiftError> {
    let mut result = spec.cast_mut();
    pg_try(|eb| unsafe {
        leaf::preaggregate::agg_key_bin_107_0((&raw mut result).cast(), u0, eb)
    })?;
    Ok(result.cast_const())
}

pub(crate) unsafe fn pp_agg_correction_view(
    offer: *const u8,
    want: *mut u8,
    mut view_out: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::agg_correction_view_107_0(
            crate::common::host_arg(offer),
            want.cast(),
            (&raw mut view_out).cast(),
            eb,
        )
    })
}

pub(crate) unsafe fn pp_preagg_part_open_section(
    rel: *mut u8,
    part: *const u8,
    u0: u64,
) -> Result<*mut u8, SiftError> {
    let mut result = rel;
    pg_try(|eb| unsafe {
        leaf::preaggregate::preagg_part_open_section(
            (&raw mut result).cast(),
            crate::common::host_arg(part),
            u0,
            eb,
        )
    })?;
    Ok(result)
}

pub(crate) unsafe fn pp_preagg_cond_open(
    rel: *mut u8,
    part: *const u8,
) -> Result<*mut u8, SiftError> {
    let mut result = rel;
    pg_try(|eb| unsafe {
        leaf::preaggregate::preagg_cond_open(
            (&raw mut result).cast(),
            crate::common::host_arg(part),
            eb,
        )
    })?;
    Ok(result)
}

pub(crate) unsafe fn pp_preagg_family_meta_read(
    rel: *mut u8,
    part: *const u8,
    out: *mut u8,
) -> Result<bool, SiftError> {
    let mut a = leaf::preaggregate::PreaggFamilyMetaRead::new(
        rel.cast(),
        crate::common::host_arg(part),
        out.cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) unsafe fn pp_preagg_cd_read(
    index: *mut u8,
    record: *const u8,
    part: *const u8,
) -> Result<*const u8, SiftError> {
    rel_out_ptr(index, |r, eb| unsafe {
        leaf::preaggregate::preagg_cd_read(
            r,
            crate::common::host_arg(record),
            crate::common::host_arg(part),
            eb,
        )
    })
}

pub(crate) unsafe fn pp_preagg_cd_granule_digest(
    patch: *const u8,
    inputs: *const u8,
    store: *mut u8,
    mut out: *mut u8,
    u0: u64,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::preagg_cd_granule_digest(
            crate::common::host_arg(patch),
            crate::common::host_arg(inputs),
            store.cast(),
            (&raw mut out).cast(),
            u0,
            eb,
        )
    })
}

pub(crate) unsafe fn pp_preagg_packed_dv(
    index: *mut u8,
    record: *const u8,
    part: *const u8,
    in_ptr: *const u8,
    u0: u64,
    u1: u64,
) -> Result<*const u8, SiftError> {
    void_out_ptr(index, |r, eb| unsafe {
        leaf::preaggregate::preagg_packed_dv(
            r,
            crate::common::host_arg(record),
            crate::common::host_arg(part),
            crate::common::host_arg(in_ptr),
            u0,
            u1,
            eb,
        )
    })
    .map(|p| p.cast_const())
}

pub(crate) unsafe fn pp_f2_store_open_owner(rel: *mut u8) -> Result<*mut u8, SiftError> {
    let mut a = leaf::primitives::F2StoreOpen223::new(rel.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}

pub(crate) unsafe fn pp_f2_deletes_heard(
    base: *mut u8,
    heap: *mut u8,
    snap: *mut u8,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        leaf::preaggregate::f2_deletes_heard(base.cast(), heap.cast(), snap.cast(), m, eb)
    })
}

pub(crate) unsafe fn pp_stage_flush(rel: *mut u8) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::preaggregate::stage_flush(rel.cast(), eb) })
}

pub(crate) fn pp_agg_note_preagg_used(u0: u64) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::preaggregate::agg_note_preagg_used(u0, eb) })
}

pub(crate) unsafe fn pp_preagg_cost_synopsis_read_meta_2(
    index: *mut u8,
    meta: *mut u8,
) -> Result<(), SiftError> {
    let mut a = leaf::custom_scan::PreaggCostSynopsisReadMeta {
        arg0: index.cast(),
        arg1: meta.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn pp_derived_cursor_open(
    index: *mut u8,
    meta: *mut u8,
    ledger: *mut u8,
) -> Result<*const u8, SiftError> {
    rel_out_ptr(index, |r, eb| unsafe {
        leaf::preaggregate::derived_cursor_open(r, meta.cast(), ledger.cast(), eb)
    })
}

pub(crate) unsafe fn pp_derived_ledger_read(
    index: *mut u8,
    meta: *mut u8,
    ledger: *mut u8,
) -> Result<(), SiftError> {
    let mut a =
        leaf::preaggregate::DerivedLedgerRead::new(index.cast(), meta.cast(), ledger.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn pp_plan_cache_get(
    rel: *mut u8,
    b0: *mut u8,
    want_plan: bool,
    want_slab: bool,
) -> Result<*const u8, SiftError> {
    let p = if want_plan {
        let mut a = leaf::preaggregate::PlanCacheGetPlan {
            arg0: rel.cast(),
            ..Default::default()
        };
        pg_try(|eb| unsafe { a.call(eb) })?;
        a.arg0
    } else {
        let mut a = leaf::preaggregate::PlanCacheGet {
            arg0: rel.cast(),
            arg1: unsafe { leaf::pg_mcxt_current() }.cast(),
            ..Default::default()
        };
        pg_try(|eb| unsafe { a.call(eb) })?;
        a.arg0
    };
    if want_slab && !p.is_null() {
        let mut sv = leaf::preaggregate::F2SlabView::new(
            rel.cast(),
            b0.cast(),
            p.cast(),
            unsafe { leaf::pg_mcxt_current() }.cast(),
        );
        pg_try(|eb| unsafe { sv.call(eb) })?;
        Ok(sv.arg0.cast())
    } else {
        Ok(p.cast())
    }
}

pub(crate) unsafe fn pp_agg_qual_plan_optional(
    a0: *const u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
) -> Result<(bool, c_int), SiftError> {
    let mut count = 0;
    let mut matched = false;
    pg_try(|eb| unsafe {
        leaf::preaggregate::agg_qual_plan_optional(
            crate::common::host_arg(a0),
            b0.cast(),
            c0.cast(),
            d0.cast(),
            &mut count,
            &mut matched,
            eb,
        )
    })?;
    Ok((matched, count))
}

pub(crate) unsafe fn pp_agg_pgexpr_vars(expr: *const u8) -> Result<(bool, *mut c_void), SiftError> {
    let mut r = leaf::preaggregate::AggPgexprVars::new(crate::common::host_arg(expr));
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok((r.flag0, r.arg1.cast()))
}

pub(crate) unsafe fn pp_preagg_cost_synopsis_read_meta(
    a0: *mut u8,
    b0: *mut u8,
    d0: *mut u8,
) -> Result<bool, SiftError> {
    let mut r = leaf::custom_scan::PreaggCostSynopsisReadMeta::new(a0.cast(), d0.cast(), b0.cast());
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.flag0)
}

pub(crate) unsafe fn pp_f2_pin_hold(
    rel: *mut u8,
    desc: *const u8,
    u0: u32,
) -> Result<(*mut u8, *const u8, *const u8), SiftError> {
    let mut a = leaf::preaggregate::F2PinHold::new(u0, rel.cast(), crate::common::host_arg(desc));
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((a.arg0.cast(), a.arg1.cast(), a.arg2.cast()))
}

pub(crate) unsafe fn pp_f2_pin_dv_granule(
    rel: *mut u8,
    pin: *mut u8,
    px: *mut u8,
    u0: u64,
    u1: u64,
) -> Result<(bool, *const u8), SiftError> {
    let mut pinned = ptr::null_mut();
    let mut matched = false;
    pg_try(|eb| unsafe {
        leaf::preaggregate::f2_pin_dv_granule(
            rel.cast(),
            pin.cast(),
            px.cast(),
            &mut pinned,
            u0,
            u1,
            &mut matched,
            eb,
        )
    })?;
    Ok((matched, pinned.cast()))
}

pub(crate) unsafe fn pp_delta_open(
    reader: *mut u8,
    rel: *mut u8,
    entry: *mut u8,
    d0: *mut u8,
    u0: u64,
    u1: u64,
) -> Result<(), SiftError> {
    let mut pinned = ptr::null_mut();
    pg_try(|eb| unsafe {
        leaf::preaggregate::open(
            reader.cast(),
            rel.cast(),
            entry.cast(),
            d0.cast(),
            &mut pinned,
            u0,
            u1,
            eb,
        )
    })
}

pub(crate) unsafe fn pp_delta_changes(reader: *mut u8, u0: u64) -> Result<*const u8, SiftError> {
    let mut result = reader;
    pg_try(|eb| unsafe { leaf::preaggregate::changes((&raw mut result).cast(), u0, eb) })?;
    Ok(result.cast_const())
}

pub(crate) unsafe fn pp_delta_close(reader: *mut u8) -> Result<(), SiftError> {
    let mut a = leaf::preaggregate::Close::new(reader.cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) unsafe fn pp_preagg_cd_prior_granule(
    rel: *mut u8,
    stored: *const u8,
    d0: *const u8,
    u0: u64,
    u1: u64,
) -> Result<*mut u8, SiftError> {
    void_out_ptr(ptr::null_mut(), |r, eb| unsafe {
        leaf::preaggregate::preagg_cd_prior_granule(
            r,
            rel.cast(),
            crate::common::host_arg(stored),
            crate::common::host_arg(d0),
            u0,
            u1,
            eb,
        )
    })
}

pub(crate) unsafe fn pp_agg_qual_scankeys(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
) -> Result<c_int, SiftError> {
    let mut pinned = ptr::null_mut();
    let mut count = 0;
    pg_try(|eb| unsafe {
        leaf::preaggregate::agg_qual_scankeys(
            a0.cast(),
            b0.cast(),
            c0.cast(),
            d0.cast(),
            &mut pinned,
            &mut count,
            &mut 0,
            eb,
        )
    })?;
    Ok(count)
}

pub(crate) unsafe fn pp_dvd_horizon_open(hz: *mut u8) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::preaggregate::dvd_horizon_open(hz.cast(), eb) })
}

pub(crate) unsafe fn pp_derived_meta_has_dir(meta: *mut u8) -> Result<bool, SiftError> {
    flag_ok(|p, eb| unsafe { leaf::preaggregate::derived_meta_has_dir(meta.cast(), p, eb) })
}

pub(crate) unsafe fn pp_preagg_v2_subtract(
    cd: *const u8,
    gran: *mut u8,
    view: *const u8,
    d0: *const u8,
    u0: u64,
    u1: u64,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        leaf::preaggregate::preagg_v2_subtract(
            crate::common::host_arg(cd),
            gran.cast(),
            crate::common::host_arg(view),
            crate::common::host_arg(d0),
            u0,
            u1,
            m,
            eb,
        )
    })
}

pub(crate) unsafe fn pp_preagg_gran_read(
    rel: *mut u8,
    pp: *const u8,
    rspec: *const u8,
    out: *mut u8,
    mode: u64,
    u1: u64,
) -> Result<(), SiftError> {
    let pp = pp.cast_mut();
    pg_try(|eb| unsafe {
        if mode == 0 {
            leaf::preaggregate::preagg_gran_read_projected(
                rel.cast(),
                pp.cast(),
                crate::common::host_arg(rspec),
                out.cast(),
                u1 as u32,
                (u1 >> 32) as c_int,
                eb,
            )
        } else if mode == 1 {
            leaf::preaggregate::preagg_gran_read_view(
                rel.cast(),
                pp.cast(),
                out.cast(),
                u1 as u32,
                (u1 >> 32) as c_int,
                eb,
            )
        } else {
            leaf::preaggregate::preagg_gran_read(rel.cast(), pp.cast(), out.cast(), u1, eb)
        }
    })
}

pub(crate) unsafe fn pp_derived_base_of(
    heap: *mut u8,
    index: *mut u8,
    base: *mut u8,
    mut b_io: *mut u8,
    store: u64,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_base_of(
            heap.cast(),
            index.cast(),
            base.cast(),
            (&raw mut b_io).cast(),
            store,
            eb,
        )
    })
}

pub(crate) unsafe fn pp_derived_bound(
    heap: *mut u8,
    index: *mut u8,
    base: *mut u8,
    mut b_io: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_bound_107_0(
            heap.cast(),
            index.cast(),
            base.cast(),
            (&raw mut b_io).cast(),
            eb,
        )
    })
}

pub(crate) unsafe fn pp_preagg_index_prepare(
    heap: *mut u8,
    index: *mut u8,
    b_io: *mut u8,
) -> Result<*const u8, SiftError> {
    rel_out_ptr(heap, |r, eb| unsafe {
        leaf::preaggregate::preagg_index_prepare(r, index.cast(), b_io.cast(), eb)
    })
}

pub(crate) unsafe fn pp_derived_identity(
    b_io: *mut u8,
    index: *mut u8,
    mut hdr_out: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_identity(
            b_io.cast(),
            index.cast(),
            (&raw mut hdr_out).cast(),
            eb,
        )
    })
}

pub(crate) unsafe fn pp_derived_plan_base_oid(
    heap: *mut u8,
    oid: u32,
) -> Result<u32, SiftError> {
    let mut a = leaf::preaggregate::DerivedPlanBaseOid::new(5, oid, heap.cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.oid0)
}

pub(crate) unsafe fn pp_preagg_index_granularity(index: *mut u8) -> Result<u32, SiftError> {
    let mut granularity = 0;
    pg_try(|eb| unsafe {
        leaf::preaggregate::preagg_index_granularity(index.cast(), &mut granularity, eb)
    })?;
    Ok(granularity)
}

pub(crate) unsafe fn pp_derived_note_unusable(
    index: *mut u8,
    b_io: *mut u8,
    hdr_out: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_note_unusable(index.cast(), b_io.cast(), hdr_out.cast(), eb)
    })
}

pub(crate) unsafe fn pp_rel_unique_bound(root: *mut u8, rel: *mut u8) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        leaf::preaggregate::rel_unique_bound(root.cast(), rel.cast(), m, eb)
    })
}

pub(crate) unsafe fn pp_derived_bind(
    heap: *mut u8,
    derived: *mut u8,
    mut binding: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        leaf::preaggregate::derived_bind(
            heap.cast(),
            derived.cast(),
            (&raw mut binding).cast(),
            eb,
        )
    })
}

pub(crate) unsafe fn pp_derived_base_close(
    derived: *mut u8,
    heap: *mut u8,
) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { leaf::preaggregate::derived_base_close(derived.cast(), heap.cast(), eb) })
}

pub(crate) unsafe fn pp_relation_get_descr(rel: *mut u8) -> Result<*const u8, SiftError> {
    let mut a = leaf::primitives::RelationGetDescr {
        arg0: rel.cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg1.cast())
}
