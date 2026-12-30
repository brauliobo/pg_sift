use crate::preagg::core::abi::{CSiftDerivedBase, CSiftDerivedPredicate};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn pp_pred_ctx_begin(
    heap: *mut HostRel,
    indpred: *mut c_void,
    pred: *mut CSiftDerivedPredicate,
    err: *mut SiftErrBuf,
) -> bool {
    let mut context = pred.cast();
    unsafe {
        leaf::preaggregate::derived_predicate_begin(heap.cast(), indpred.cast(), &mut context, err)
            == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_pred_ctx_eval(
    pred: *mut CSiftDerivedPredicate,
    base: *const CSiftDerivedBase,
    cells: *const c_void,
    atts: *const c_int,
    leaves: *const c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut matched = false;
    unsafe {
        leaf::preaggregate::derived_scalar_datum(
            pred.cast(),
            base.cast_mut().cast(),
            cells.cast_mut(),
            atts.cast_mut().cast(),
            leaves.cast_mut().cast(),
            n,
            &mut matched,
            err,
        ) == SiftStatus::Ok
            && matched
    }
}
pub(crate) unsafe fn sift_pg_pp_collect_query_rels(
    q: *const c_void,
    state: *mut c_void,
    level: usize,
    record_covered: bool,
    mark_cov: unsafe extern "C" fn(*mut c_void, usize, c_int),
    add_rel: unsafe extern "C" fn(*mut c_void, usize, u32),
    err: &mut SiftErrBuf,
) {
    let _a = {
        #[allow(unused_unsafe)]
        let (_, __r) = unsafe {
            (leaf::preaggregate::LeafBPpWalkQ::new(
                level as u64,
                record_covered,
                q.cast_mut().cast(),
                state,
                core::ptr::with_exposed_provenance_mut(mark_cov as usize),
                core::ptr::with_exposed_provenance_mut(add_rel as usize),
            ))
            .with_status(err)
        };
        __r
    };
}
pub(crate) unsafe fn pp_preagg_rows_known(
    vet: *mut u8,
    vis: *mut u8,
    offer: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::AggPreaggRowsKnown::new(vet.cast(), vis.cast(), offer.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

pub(crate) unsafe fn pp_serializable_conflict_out_needed(
    rel: *mut u8,
    snap: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut matched = false;
    unsafe {
        leaf::preaggregate::check_for_serializable_conflict_out_needed(
            rel.cast(),
            snap.cast(),
            &mut matched,
            err,
        ) == SiftStatus::Ok
            && matched
    }
}

pub(crate) unsafe fn pp_stat_add(stat_id: c_int, delta: u64, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::primitives::StatAdd::new(stat_id, delta);
    unsafe { a.call(err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_agg_key_bin(
    spec: *mut u8,
    u0: u64,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    let mut result = spec;
    (unsafe { leaf::preaggregate::agg_key_bin_107_0((&raw mut result).cast(), u0, err) }
        == SiftStatus::Ok
        && !result.is_null())
        .then_some(result.cast_const())
}

pub(crate) unsafe fn pp_agg_correction_view(
    offer: *mut u8,
    want: *mut u8,
    mut view_out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::agg_correction_view_107_0(
            offer.cast(),
            want.cast(),
            (&raw mut view_out).cast(),
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_preagg_part_open_section(
    rel: *mut u8,
    part: *mut u8,
    u0: u64,
    err: *mut SiftErrBuf,
) -> Option<*mut u8> {
    let mut result = rel;
    (unsafe {
        leaf::preaggregate::preagg_part_open_section((&raw mut result).cast(), part.cast(), u0, err)
    } == SiftStatus::Ok
        && !result.is_null())
        .then_some(result)
}

pub(crate) unsafe fn pp_preagg_cond_open(
    rel: *mut u8,
    part: *mut u8,
    err: *mut SiftErrBuf,
) -> Option<*mut u8> {
    let mut result = rel;
    (unsafe { leaf::preaggregate::preagg_cond_open((&raw mut result).cast(), part.cast(), err) }
        == SiftStatus::Ok
        && !result.is_null())
        .then_some(result)
}

pub(crate) unsafe fn pp_preagg_family_meta_read(
    rel: *mut u8,
    part: *mut u8,
    out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::PreaggFamilyMetaRead::new(rel.cast(), part.cast(), out.cast());
    unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
}

#[inline]
fn rel_out_ptr(
    mut result: *mut u8,
    call: impl FnOnce(*mut *mut HostRel) -> SiftStatus,
) -> Option<*const u8> {
    (call((&raw mut result).cast()) == SiftStatus::Ok && !result.is_null())
        .then_some(result.cast_const())
}

#[inline]
fn flag_ok(call: impl FnOnce(&mut bool) -> SiftStatus) -> bool {
    let mut matched = false;
    call(&mut matched) == SiftStatus::Ok && matched
}

pub(crate) unsafe fn pp_preagg_cd_read(
    index: *mut u8,
    record: *mut u8,
    part: *mut u8,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    rel_out_ptr(index, |r| unsafe {
        leaf::preaggregate::preagg_cd_read(r, record.cast(), part.cast(), err)
    })
}

pub(crate) unsafe fn pp_preagg_cd_granule_digest(
    patch: *mut u8,
    inputs: *mut u8,
    store: *mut u8,
    mut out: *mut u8,
    u0: u64,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::preagg_cd_granule_digest(
            patch.cast(),
            inputs.cast(),
            store.cast(),
            (&raw mut out).cast(),
            u0,
            err,
        ) == SiftStatus::Ok
    }
}

#[inline]
fn void_out_ptr(
    mut result: *mut u8,
    call: impl FnOnce(*mut *mut c_void) -> SiftStatus,
) -> Option<*mut u8> {
    (call((&raw mut result).cast()) == SiftStatus::Ok && !result.is_null()).then_some(result)
}

pub(crate) unsafe fn pp_preagg_packed_dv(
    index: *mut u8,
    record: *mut u8,
    part: *mut u8,
    in_ptr: *mut u8,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    void_out_ptr(index, |r| unsafe {
        leaf::preaggregate::preagg_packed_dv(
            r,
            record.cast(),
            part.cast(),
            in_ptr.cast(),
            u0,
            u1,
            err,
        )
    })
    .map(|p| p.cast_const())
}

pub(crate) unsafe fn pp_f2_store_open_owner(rel: *mut u8, err: *mut SiftErrBuf) -> Option<*mut u8> {
    let (st, a) = unsafe { leaf::primitives::F2StoreOpen223::new(rel.cast()).with_status(err) };
    (st == SiftStatus::Ok && !a.arg0.is_null()).then_some(a.arg0.cast())
}

pub(crate) unsafe fn pp_f2_deletes_heard(
    base: *mut u8,
    heap: *mut u8,
    snap: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    flag_ok(|m| unsafe {
        leaf::preaggregate::f2_deletes_heard(base.cast(), heap.cast(), snap.cast(), m, err)
    })
}

pub(crate) unsafe fn pp_stage_flush(rel: *mut u8, err: *mut SiftErrBuf) -> bool {
    unsafe { leaf::preaggregate::stage_flush(rel.cast(), err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_agg_note_preagg_used(u0: u64, err: *mut SiftErrBuf) -> bool {
    unsafe { leaf::preaggregate::agg_note_preagg_used(u0, err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_preagg_cost_synopsis_read_meta_2(
    index: *mut u8,
    meta: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::custom_scan::PreaggCostSynopsisReadMeta {
        arg0: index.cast(),
        arg1: meta.cast(),
        ..Default::default()
    };
    unsafe { a.call(err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_derived_cursor_open(
    index: *mut u8,
    meta: *mut u8,
    ledger: *mut u8,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    rel_out_ptr(index, |r| unsafe {
        leaf::preaggregate::derived_cursor_open(r, meta.cast(), ledger.cast(), err)
    })
}

pub(crate) unsafe fn pp_derived_ledger_read(
    index: *mut u8,
    meta: *mut u8,
    ledger: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::preaggregate::DerivedLedgerRead::new(index.cast(), meta.cast(), ledger.cast());
    unsafe { a.call(err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_plan_cache_get(
    rel: *mut u8,
    b0: *mut u8,
    want_plan: bool,
    want_slab: bool,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    let p = if want_plan {
        let (st, a) = unsafe {
            leaf::preaggregate::PlanCacheGetPlan {
                arg0: rel.cast(),
                ..Default::default()
            }
            .with_status(err)
        };
        if st != SiftStatus::Ok {
            return None;
        }
        a.arg0
    } else {
        let (st, a) = unsafe {
            leaf::preaggregate::PlanCacheGet {
                arg0: rel.cast(),
                arg1: sift_pg_f2_storage::storage::leaf::pg_mcxt_current().cast(),
                ..Default::default()
            }
            .with_status(err)
        };
        if st != SiftStatus::Ok {
            return None;
        }
        a.arg0
    };
    let out_p = if want_slab && !p.is_null() {
        let (st, sv) = unsafe {
            leaf::preaggregate::F2SlabView::new(
                rel.cast(),
                b0.cast(),
                p.cast(),
                sift_pg_f2_storage::storage::leaf::pg_mcxt_current().cast(),
            )
            .with_status(err)
        };
        if st != SiftStatus::Ok {
            return None;
        }
        sv.arg0
    } else {
        p
    };
    (!out_p.is_null()).then_some(out_p.cast())
}

pub(crate) unsafe fn pp_agg_qual_plan_optional(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    count_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut count = 0;
    let mut matched = false;
    let st = unsafe {
        leaf::preaggregate::agg_qual_plan_optional(
            a0.cast(),
            b0.cast(),
            c0.cast(),
            d0.cast(),
            &mut count,
            &mut matched,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return false;
    }
    unsafe { *count_out = count };
    matched
}

pub(crate) unsafe fn pp_agg_pgexpr_vars(
    expr: *mut u8,
    vars_out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let (st, r) = unsafe { leaf::preaggregate::AggPgexprVars::new(expr.cast()).with_status(err) };
    unsafe { super::store_expression_result(st, vars_out.cast(), r.arg1.cast(), r.flag0) }
}

pub(crate) unsafe fn pp_preagg_cost_synopsis_read_meta(
    a0: *mut u8,
    b0: *mut u8,
    d0: *mut u8,
    flag_out: *mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let (st, r) = unsafe {
        leaf::custom_scan::PreaggCostSynopsisReadMeta::new(a0.cast(), d0.cast(), b0.cast())
            .with_status(err)
    };
    if st == SiftStatus::Ok {
        unsafe { *flag_out = r.flag0 };
    }
    st == SiftStatus::Ok
}

pub(crate) unsafe fn pp_f2_pin_hold(
    rel: *mut u8,
    desc: *mut u8,
    u0: u32,
    pin_out: *mut *mut u8,
    a1_out: *mut *const u8,
    a2_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> bool {
    let (st, a) =
        unsafe { leaf::preaggregate::F2PinHold::new(u0, rel.cast(), desc.cast()).with_status(err) };
    if st != SiftStatus::Ok {
        return false;
    }
    unsafe {
        *pin_out = a.arg0.cast();
        *a1_out = a.arg1.cast();
        *a2_out = a.arg2.cast();
    }
    true
}

pub(crate) unsafe fn pp_f2_pin_dv_granule(
    rel: *mut u8,
    pin: *mut u8,
    px: *mut u8,
    u0: u64,
    u1: u64,
    pinned_out: *mut *const u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut pinned = ptr::null_mut();
    let mut matched = false;
    let st = unsafe {
        leaf::preaggregate::f2_pin_dv_granule(
            rel.cast(),
            pin.cast(),
            px.cast(),
            &mut pinned,
            u0,
            u1,
            &mut matched,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return false;
    }
    unsafe { *pinned_out = pinned.cast() };
    matched
}

pub(crate) unsafe fn pp_delta_open(
    reader: *mut u8,
    rel: *mut u8,
    entry: *mut u8,
    d0: *mut u8,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut pinned = ptr::null_mut();
    unsafe {
        leaf::preaggregate::open(
            reader.cast(),
            rel.cast(),
            entry.cast(),
            d0.cast(),
            &mut pinned,
            u0,
            u1,
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_delta_changes(
    reader: *mut u8,
    u0: u64,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    let mut result = reader;
    (unsafe { leaf::preaggregate::changes((&raw mut result).cast(), u0, err) } == SiftStatus::Ok
        && !result.is_null())
        .then_some(result.cast_const())
}

pub(crate) unsafe fn pp_delta_close(reader: *mut u8, err: *mut SiftErrBuf) -> bool {
    let mut a = leaf::preaggregate::Close::new(reader.cast());
    unsafe { a.call(err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_preagg_cd_prior_granule(
    rel: *mut u8,
    stored: *mut u8,
    d0: *mut u8,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> Option<*mut u8> {
    void_out_ptr(ptr::null_mut(), |r| unsafe {
        leaf::preaggregate::preagg_cd_prior_granule(
            r,
            rel.cast(),
            stored.cast(),
            d0.cast(),
            u0,
            u1,
            err,
        )
    })
}

pub(crate) unsafe fn pp_agg_qual_scankeys(
    a0: *mut u8,
    b0: *mut u8,
    c0: *mut u8,
    d0: *mut u8,
    count_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut pinned = ptr::null_mut();
    let mut count = 0;
    let st = unsafe {
        leaf::preaggregate::agg_qual_scankeys(
            a0.cast(),
            b0.cast(),
            c0.cast(),
            d0.cast(),
            &mut pinned,
            &mut count,
            &mut 0,
            err,
        )
    };
    if st != SiftStatus::Ok {
        return false;
    }
    unsafe { *count_out = count };
    true
}

pub(crate) unsafe fn pp_dvd_horizon_open(hz: *mut u8, err: *mut SiftErrBuf) -> bool {
    unsafe { leaf::preaggregate::dvd_horizon_open(hz.cast(), err) == SiftStatus::Ok }
}

pub(crate) unsafe fn pp_derived_meta_has_dir(meta: *mut u8, err: *mut SiftErrBuf) -> bool {
    let mut present = false;
    unsafe {
        leaf::preaggregate::derived_meta_has_dir(meta.cast(), &mut present, err) == SiftStatus::Ok
            && present
    }
}

pub(crate) unsafe fn pp_preagg_v2_subtract(
    cd: *mut u8,
    gran: *mut u8,
    view: *mut u8,
    d0: *mut u8,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> bool {
    flag_ok(|m| unsafe {
        leaf::preaggregate::preagg_v2_subtract(
            cd.cast(),
            gran.cast(),
            view.cast(),
            d0.cast(),
            u0,
            u1,
            m,
            err,
        )
    })
}

pub(crate) unsafe fn pp_preagg_gran_read(
    rel: *mut u8,
    pp: *mut u8,
    rspec: *mut u8,
    out: *mut u8,
    mode: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let status = unsafe {
        if mode == 0 {
            leaf::preaggregate::preagg_gran_read_projected(
                rel.cast(),
                pp.cast(),
                rspec.cast(),
                out.cast(),
                u1 as u32,
                (u1 >> 32) as c_int,
                err,
            )
        } else if mode == 1 {
            leaf::preaggregate::preagg_gran_read_view(
                rel.cast(),
                pp.cast(),
                out.cast(),
                u1 as u32,
                (u1 >> 32) as c_int,
                err,
            )
        } else {
            leaf::preaggregate::preagg_gran_read(rel.cast(), pp.cast(), out.cast(), u1, err)
        }
    };
    status == SiftStatus::Ok
}

pub(crate) unsafe fn pp_derived_base_of(
    heap: *mut u8,
    index: *mut u8,
    base: *mut u8,
    mut b_io: *mut u8,
    store: u64,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_base_of(
            heap.cast(),
            index.cast(),
            base.cast(),
            (&raw mut b_io).cast(),
            store,
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_derived_bound(
    heap: *mut u8,
    index: *mut u8,
    base: *mut u8,
    mut b_io: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_bound_107_0(
            heap.cast(),
            index.cast(),
            base.cast(),
            (&raw mut b_io).cast(),
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_preagg_index_prepare(
    heap: *mut u8,
    index: *mut u8,
    b_io: *mut u8,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    rel_out_ptr(heap, |r| unsafe {
        leaf::preaggregate::preagg_index_prepare(r, index.cast(), b_io.cast(), err)
    })
}

pub(crate) unsafe fn pp_derived_identity(
    b_io: *mut u8,
    index: *mut u8,
    mut hdr_out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_identity(
            b_io.cast(),
            index.cast(),
            (&raw mut hdr_out).cast(),
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_derived_plan_base_oid(
    heap: *mut u8,
    oid_io: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = leaf::preaggregate::DerivedPlanBaseOid::new(
        5,
        unsafe { ptr::read_unaligned(oid_io) },
        heap.cast(),
    );
    if unsafe { a.call(err) } != SiftStatus::Ok {
        return false;
    }
    unsafe { ptr::write_unaligned(oid_io, a.oid0) };
    true
}

pub(crate) unsafe fn pp_preagg_index_granularity(
    index: *mut u8,
    gran_out: *mut u32,
    err: *mut SiftErrBuf,
) -> bool {
    let mut granularity = 0;
    if unsafe { leaf::preaggregate::preagg_index_granularity(index.cast(), &mut granularity, err) }
        != SiftStatus::Ok
    {
        return false;
    }
    unsafe { ptr::write_unaligned(gran_out, granularity) };
    true
}

pub(crate) unsafe fn pp_derived_note_unusable(
    index: *mut u8,
    b_io: *mut u8,
    hdr_out: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_note_unusable(index.cast(), b_io.cast(), hdr_out.cast(), err)
            == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_rel_unique_bound(
    root: *mut u8,
    rel: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    let mut matched = false;
    unsafe {
        leaf::preaggregate::rel_unique_bound(root.cast(), rel.cast(), &mut matched, err)
            == SiftStatus::Ok
            && matched
    }
}

pub(crate) unsafe fn pp_derived_bind(
    heap: *mut u8,
    derived: *mut u8,
    mut binding: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_bind(
            heap.cast(),
            derived.cast(),
            (&raw mut binding).cast(),
            err,
        ) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_derived_base_close(
    derived: *mut u8,
    heap: *mut u8,
    err: *mut SiftErrBuf,
) -> bool {
    unsafe {
        leaf::preaggregate::derived_base_close(derived.cast(), heap.cast(), err) == SiftStatus::Ok
    }
}

pub(crate) unsafe fn pp_relation_get_descr(
    rel: *mut u8,
    err: *mut SiftErrBuf,
) -> Option<*const u8> {
    let (st, a) = unsafe {
        leaf::primitives::RelationGetDescr {
            arg0: rel.cast(),
            ..Default::default()
        }
        .with_status(err)
    };
    (st == SiftStatus::Ok && !a.arg1.is_null()).then_some(a.arg1.cast())
}
