use crate::common::host_arg;
use crate::leaf::preaggregate;
use crate::preagg::core::abi::{CSiftDerivedBase, CSiftDerivedPredicate};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::error::pg_try;
use sift_pg_f2_storage::storage::leaf::{self, custom_scan, primitives};

#[inline]
fn rel_out_ptr(
    mut result: *mut u8,
    call: impl FnOnce(*mut *mut HostRel, *mut sift_abi::SiftErrBuf) -> SiftStatus,
) -> Result<*const u8, SiftError> {
    pg_try(|eb| call((&raw mut result).cast(), eb))?;
    Ok(result.cast_const())
}

#[inline]
fn flag_ok(call: impl FnOnce(&mut bool, *mut sift_abi::SiftErrBuf) -> SiftStatus) -> Result<bool, SiftError> {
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

pub(crate) fn pp_pred_ctx_begin(
    heap: &HostRel,
    indpred: Option<&sift_abi::PgList>,
    pred: &mut CSiftDerivedPredicate,
) -> Result<(), SiftError> {
    let mut context = ptr::from_mut(pred).cast();
    let indpred_p = indpred.map_or(ptr::null_mut(), |p| ptr::from_ref(p).cast_mut()).cast();
    pg_try(|eb| unsafe { preaggregate::derived_predicate_begin(heap.as_ptr().cast(), indpred_p, &mut context, eb) })
}

pub(crate) fn pp_pred_ctx_eval<C>(
    pred: &mut CSiftDerivedPredicate,
    base: &CSiftDerivedBase,
    cells: &[C],
    atts: &mut [c_int],
    leaves: &mut [c_int],
) -> Result<bool, SiftError> {
    let n = atts.len() as c_int;
    flag_ok(|m, eb| unsafe {
        preaggregate::derived_scalar_datum(
            ptr::from_mut(pred).cast(),
            host_arg(base),
            cells.as_ptr().cast_mut().cast(),
            host_arg(atts.as_mut_ptr()),
            host_arg(leaves.as_mut_ptr()),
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
    let mut a = preaggregate::LeafBPpWalkQ::new(
        level as u64,
        record_covered,
        host_arg(q),
        state,
        ptr::with_exposed_provenance_mut(mark_cov as usize),
        ptr::with_exposed_provenance_mut(add_rel as usize),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn pp_preagg_rows_known(
    vet: Option<&mut sift_abi::handles::SiftAggVet>,
    vis: Option<&mut sift_abi::handles::AggVisMap>,
    offer: &sift_pg_f2_storage::host::GranuleOffer<'_>,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            crate::source::totals::sift_agg_preagg_rows_known(
                vet.map_or(ptr::null(), |v| ptr::from_ref(v)),
                vis.map_or(ptr::null_mut(), |v| ptr::from_mut(v)),
                ptr::from_ref(offer.record()),
            )
        })
    }
}

pub(crate) fn pp_serializable_conflict_out_needed(
    rel: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        preaggregate::check_for_serializable_conflict_out_needed(
            rel.as_ptr().cast(),
            snap.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut()).cast(),
            m,
            eb,
        )
    })
}

pub(crate) fn pp_stat_add(stat_id: c_int, delta: u64) -> Result<(), SiftError> {
    let mut a = primitives::StatAdd::new(stat_id, delta);
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn pp_agg_key_bin<S>(spec: &S, u0: u64) -> Result<*const u8, SiftError> {
    let mut result = ptr::from_ref(spec).cast_mut().cast::<u8>();
    pg_try(|eb| unsafe { preaggregate::agg_key_bin_107_0((&raw mut result).cast(), u0, eb) })?;
    Ok(result.cast_const())
}

pub(crate) fn pp_agg_correction_view(
    offer: &sift_pg_f2_storage::host::GranuleOffer<'_>,
    want: &[bool],
) -> Result<sift_pg_f2_storage::storage::abi::granule::CGranuleView, SiftError> {
    let mut view: sift_pg_f2_storage::storage::abi::granule::CGranuleView = sift_pg_base::zero::FromZeros::new_zeroed();
    let mut out = core::ptr::from_mut(&mut view).cast();
    pg_try(|eb| unsafe {
        preaggregate::agg_correction_view_107_0(host_arg(offer), want.as_ptr().cast_mut().cast(), &mut out, eb)
    })?;
    Ok(view)
}
pub(crate) fn pp_preagg_cond_open<P>(rel: &HostRel, part: &P) -> Result<*mut u8, SiftError> {
    let mut result = rel.as_ptr().cast::<u8>();
    pg_try(|eb| unsafe { preaggregate::preagg_cond_open((&raw mut result).cast(), host_arg(part), eb) })?;
    Ok(result)
}

pub(crate) fn pp_preagg_family_meta_read<P, O>(rel: &HostRel, part: &P, out: &mut O) -> Result<bool, SiftError> {
    let mut a = preaggregate::PreaggFamilyMetaRead::new(rel.as_ptr().cast(), host_arg(part), ptr::from_mut(out).cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.flag0)
}

pub(crate) fn pp_preagg_cd_read<R, P>(index: &HostRel, record: &R, part: &P) -> Result<*const u8, SiftError> {
    rel_out_ptr(index.as_ptr().cast(), |r, eb| unsafe {
        preaggregate::preagg_cd_read(r, host_arg(record), host_arg(part), eb)
    })
}

pub(crate) fn pp_preagg_packed_dv<R, P, I>(
    index: &HostRel,
    record: &R,
    part: &P,
    in_ptr: Option<&I>,
    u0: u64,
    u1: u64,
) -> Result<*const u8, SiftError> {
    void_out_ptr(index.as_ptr().cast(), |r, eb| unsafe {
        preaggregate::preagg_packed_dv(
            r,
            host_arg(record),
            host_arg(part),
            in_ptr.map_or(ptr::null_mut(), |p| host_arg(p)),
            u0,
            u1,
            eb,
        )
    })
    .map(|p| p.cast_const())
}

pub(crate) fn pp_f2_store_open_owner(rel: &HostRel) -> Result<*mut u8, SiftError> {
    let mut a = primitives::F2StoreOpen223::new(rel.as_ptr().cast());
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg0.cast())
}

pub(crate) fn pp_f2_deletes_heard(
    base: &HostRel,
    heap: &HostRel,
    snap: Option<&sift_abi::HostSnap>,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        preaggregate::f2_deletes_heard(
            base.as_ptr().cast(),
            heap.as_ptr().cast(),
            snap.map_or(ptr::null_mut(), |s| ptr::from_ref(s).cast_mut()).cast(),
            m,
            eb,
        )
    })
}

pub(crate) fn pp_stage_flush(rel: &HostRel) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { preaggregate::stage_flush(rel.as_ptr().cast(), eb) })
}

pub(crate) fn pp_agg_note_preagg_used(u0: u64) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { preaggregate::agg_note_preagg_used(u0, eb) })
}

pub(crate) fn pp_preagg_cost_synopsis_read_meta_2<M>(index: &HostRel, meta: &mut M) -> Result<(), SiftError> {
    let mut a = custom_scan::PreaggCostSynopsisReadMeta {
        arg0: index.as_ptr().cast(),
        arg1: ptr::from_mut(meta).cast(),
        ..Default::default()
    };
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn pp_derived_cursor_open<M, L>(
    index: &HostRel,
    meta: &mut M,
    ledger: &mut L,
) -> Result<*const u8, SiftError> {
    rel_out_ptr(index.as_ptr().cast(), |r, eb| unsafe {
        preaggregate::derived_cursor_open(r, ptr::from_mut(meta).cast(), ptr::from_mut(ledger).cast(), eb)
    })
}

pub(crate) fn pp_derived_ledger_read<M, L>(index: &HostRel, meta: &mut M, ledger: &mut L) -> Result<(), SiftError> {
    let mut a = preaggregate::DerivedLedgerRead::new(
        index.as_ptr().cast(),
        ptr::from_mut(meta).cast(),
        ptr::from_mut(ledger).cast(),
    );
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn pp_plan_cache_get<B>(
    rel: &HostRel,
    b0: Option<&mut B>,
    want_plan: bool,
    want_slab: bool,
) -> Result<*const u8, SiftError> {
    let rel_p = rel.as_ptr();
    let b0_p = b0.map_or(ptr::null_mut(), ptr::from_mut);
    unsafe {
        let p = if want_plan {
            let mut a = preaggregate::PlanCacheGetPlan { arg0: rel_p.cast(), ..Default::default() };
            pg_try(|eb| a.call(eb))?;
            a.arg0
        } else {
            let mut a = preaggregate::PlanCacheGet {
                arg0: rel_p.cast(),
                arg1: (leaf::pg_mcxt_current()).cast(),
                ..Default::default()
            };
            pg_try(|eb| a.call(eb))?;
            a.arg0
        };
        if want_slab && !p.is_null() {
            let mut sv =
                preaggregate::F2SlabView::new(rel_p.cast(), b0_p.cast(), p.cast(), (leaf::pg_mcxt_current()).cast());
            pg_try(|eb| sv.call(eb))?;
            Ok(sv.arg0.cast())
        } else {
            Ok(p.cast())
        }
    }
}

pub(crate) fn pp_agg_qual_plan_optional<A, B, C, D>(
    a0: &A,
    b0: &mut B,
    c0: &mut C,
    d0: &mut D,
) -> Result<(bool, c_int), SiftError> {
    let mut count = 0;
    let mut matched = false;
    pg_try(|eb| unsafe {
        preaggregate::agg_qual_plan_optional(
            host_arg(a0),
            ptr::from_mut(b0).cast(),
            ptr::from_mut(c0).cast(),
            ptr::from_mut(d0).cast(),
            &mut count,
            &mut matched,
            eb,
        )
    })?;
    Ok((matched, count))
}

pub(crate) fn pp_agg_pgexpr_vars<E>(expr: &E) -> Result<(bool, *mut c_void), SiftError> {
    let mut vars: *mut sift_abi::PgList = ptr::null_mut();
    let ok = unsafe {
        sift_pg_base::pg::pg_try_call(|| {
            sift_pg_agg_plan::plan::s1::exports::sift_agg_pgexpr_vars(ptr::from_ref(expr).cast(), 1, 0, &raw mut vars)
        })?
    };
    Ok((ok, vars.cast()))
}

pub(crate) fn pp_preagg_cost_synopsis_read_meta<B, D>(a0: &HostRel, b0: &mut B, d0: &mut D) -> Result<bool, SiftError> {
    let mut r = custom_scan::PreaggCostSynopsisReadMeta::new(
        a0.as_ptr().cast(),
        ptr::from_mut(d0).cast(),
        ptr::from_mut(b0).cast(),
    );
    pg_try(|eb| unsafe { r.call(eb) })?;
    Ok(r.flag0)
}

pub(crate) fn pp_f2_pin_hold<D>(
    rel: &HostRel,
    desc: &D,
    u0: u32,
) -> Result<(*mut u8, *const u8, *const u8), SiftError> {
    let mut a = preaggregate::F2PinHold::new(u0, rel.as_ptr().cast(), host_arg(desc));
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok((a.arg0.cast(), a.arg1.cast(), a.arg2.cast()))
}

pub(crate) fn pp_f2_pin_dv_granule<P, X>(
    rel: &HostRel,
    pin: &mut P,
    px: Option<&mut X>,
    u0: u64,
    u1: u64,
) -> Result<(bool, *const u8), SiftError> {
    let mut pinned = ptr::null_mut();
    let mut matched = false;
    pg_try(|eb| unsafe {
        preaggregate::f2_pin_dv_granule(
            rel.as_ptr().cast(),
            ptr::from_mut(pin).cast(),
            px.map_or(ptr::null_mut(), ptr::from_mut).cast(),
            &mut pinned,
            u0,
            u1,
            &mut matched,
            eb,
        )
    })?;
    Ok((matched, pinned.cast()))
}

pub(crate) fn pp_delta_open<R, E, D>(
    reader: &mut R,
    rel: &HostRel,
    entry: &mut E,
    d0: &mut D,
    u0: u64,
    u1: u64,
) -> Result<(), SiftError> {
    let mut pinned = ptr::null_mut();
    pg_try(|eb| unsafe {
        preaggregate::open(
            ptr::from_mut(reader).cast(),
            rel.as_ptr().cast(),
            ptr::from_mut(entry).cast(),
            ptr::from_mut(d0).cast(),
            &mut pinned,
            u0,
            u1,
            eb,
        )
    })
}

pub(crate) fn pp_delta_changes<R>(reader: &mut R, u0: u64) -> Result<*const u8, SiftError> {
    let mut result = ptr::from_mut(reader).cast::<u8>();
    pg_try(|eb| unsafe { preaggregate::changes((&raw mut result).cast(), u0, eb) })?;
    Ok(result.cast_const())
}

pub(crate) fn pp_delta_close<R>(reader: &mut R) -> Result<(), SiftError> {
    let mut a = preaggregate::Close::new(ptr::from_mut(reader).cast());
    pg_try(|eb| unsafe { a.call(eb) })
}

pub(crate) fn pp_preagg_cd_prior_granule<S, D>(
    rel: &HostRel,
    stored: &S,
    d0: &D,
    u0: u64,
    u1: u64,
) -> Result<*mut u8, SiftError> {
    void_out_ptr(ptr::null_mut(), |r, eb| unsafe {
        preaggregate::preagg_cd_prior_granule(r, rel.as_ptr().cast(), host_arg(stored), host_arg(d0), u0, u1, eb)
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
        preaggregate::agg_qual_scankeys(a0.cast(), b0.cast(), c0.cast(), d0.cast(), &mut pinned, &mut count, &mut 0, eb)
    })?;
    Ok(count)
}

pub(crate) fn pp_derived_meta_has_dir<M>(meta: &mut M) -> Result<bool, SiftError> {
    flag_ok(|p, eb| unsafe { preaggregate::derived_meta_has_dir(ptr::from_mut(meta).cast(), p, eb) })
}

pub(crate) fn pp_preagg_v2_subtract<C, G, V, D>(
    cd: &C,
    gran: &mut G,
    view: &V,
    d0: &D,
    u0: u64,
    u1: u64,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe {
        preaggregate::preagg_v2_subtract(
            host_arg(cd),
            ptr::from_mut(gran).cast(),
            host_arg(view),
            host_arg(d0),
            u0,
            u1,
            m,
            eb,
        )
    })
}

pub(crate) fn pp_derived_base_of<B>(
    heap: &HostRel,
    index: &HostRel,
    base: &HostRel,
    b_io: &mut B,
    store: u64,
) -> Result<(), SiftError> {
    let mut b_ptr = ptr::from_mut(b_io).cast::<u8>();
    pg_try(|eb| unsafe {
        preaggregate::derived_base_of(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            base.as_ptr().cast(),
            (&raw mut b_ptr).cast(),
            store,
            eb,
        )
    })
}

pub(crate) fn pp_derived_bound<B>(
    heap: &HostRel,
    index: &HostRel,
    base: &HostRel,
    b_io: &mut B,
) -> Result<(), SiftError> {
    let mut b_ptr = ptr::from_mut(b_io).cast::<u8>();
    pg_try(|eb| unsafe {
        preaggregate::derived_bound_107_0(
            heap.as_ptr().cast(),
            index.as_ptr().cast(),
            base.as_ptr().cast(),
            (&raw mut b_ptr).cast(),
            eb,
        )
    })
}

pub(crate) fn pp_preagg_index_prepare<B>(
    heap: &HostRel,
    index: &HostRel,
    b_io: &mut B,
) -> Result<*const u8, SiftError> {
    rel_out_ptr(heap.as_ptr().cast(), |r, eb| unsafe {
        preaggregate::preagg_index_prepare(r, index.as_ptr().cast(), ptr::from_mut(b_io).cast(), eb)
    })
}

pub(crate) fn pp_derived_identity<B, H>(b_io: &mut B, index: &HostRel, hdr_out: &mut H) -> Result<(), SiftError> {
    let mut hdr_ptr = ptr::from_mut(hdr_out).cast::<u8>();
    pg_try(|eb| unsafe {
        preaggregate::derived_identity(ptr::from_mut(b_io).cast(), index.as_ptr().cast(), (&raw mut hdr_ptr).cast(), eb)
    })
}

pub(crate) fn pp_derived_plan_base_oid(heap: &HostRel, oid: u32) -> Result<u32, SiftError> {
    sift_pg_base::pg::pg_try_call(|| sift_pg_f2_scope::preagg::pdl::derived_bind::sift_derived_plan_base_oid(heap, oid))
}

pub(crate) fn pp_preagg_index_granularity(index: &HostRel) -> Result<u32, SiftError> {
    let mut granularity = 0;
    pg_try(|eb| unsafe { preaggregate::preagg_index_granularity(index.as_ptr().cast(), &mut granularity, eb) })?;
    Ok(granularity)
}

pub(crate) fn pp_derived_note_unusable<B, H>(index: &HostRel, b_io: &mut B, hdr_out: &mut H) -> Result<(), SiftError> {
    pg_try(|eb| unsafe {
        preaggregate::derived_note_unusable(
            index.as_ptr().cast(),
            ptr::from_mut(b_io).cast(),
            ptr::from_mut(hdr_out).cast(),
            eb,
        )
    })
}

pub(crate) fn pp_rel_unique_bound(
    root: &sift_abi::HostPlannerInfo,
    rel: &sift_abi::HostRelOptInfo,
) -> Result<bool, SiftError> {
    flag_ok(|m, eb| unsafe { preaggregate::rel_unique_bound(root.as_ptr().cast(), rel.as_ptr().cast(), m, eb) })
}

pub(crate) fn pp_derived_bind<B>(heap: &HostRel, derived: &HostRel, binding: &mut B) -> Result<(), SiftError> {
    let mut b = ptr::from_mut(binding);
    pg_try(|eb| unsafe {
        preaggregate::derived_bind(heap.as_ptr().cast(), derived.as_ptr().cast(), (&raw mut b).cast(), eb)
    })
}

pub(crate) fn pp_derived_base_close<B>(derived: &mut B, heap: &HostRel) -> Result<(), SiftError> {
    pg_try(|eb| unsafe { preaggregate::derived_base_close(ptr::from_mut(derived).cast(), heap.as_ptr().cast(), eb) })
}

pub(crate) fn pp_relation_get_descr(rel: &HostRel) -> Result<*const u8, SiftError> {
    let mut a = primitives::RelationGetDescr { arg0: rel.as_ptr().cast(), ..Default::default() };
    pg_try(|eb| unsafe { a.call(eb) })?;
    Ok(a.arg1.cast())
}
