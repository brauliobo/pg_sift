use crate::preagg::core::abi::{CPgPlanRelInfo, CSiftDerivedBase, CSiftDerivedPredicate};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
pub(crate) struct SiftPgPpPredCtxOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) heap: *mut HostRel,
    pub(crate) indpred: *mut c_void,
    pub(crate) pred: *mut CSiftDerivedPredicate,
    pub(crate) base: *const CSiftDerivedBase,
    pub(crate) cells: *const c_void,
    pub(crate) atts: *const c_int,
    pub(crate) leaves: *const c_int,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_pp_pred_ctx_op(
    SiftPgPpPredCtxOpArgs {
        op,
        heap,
        indpred,
        pred,
        base,
        cells,
        atts,
        leaves,
        n,
        err,
    }: SiftPgPpPredCtxOpArgs<'_>,
) -> bool {
    if op == 0 {
        let mut context = pred.cast();
        return unsafe {
            leaf::preaggregate::derived_predicate_begin(
                heap.cast(),
                indpred.cast(),
                &mut context,
                err,
            ) == SiftStatus::Ok
        };
    }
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
    let mut a = leaf::preaggregate::LeafBPpWalkQ::new(
        level as u64,
        record_covered,
        q.cast_mut().cast(),
        state,
        core::ptr::with_exposed_provenance_mut(mark_cov as usize),
        core::ptr::with_exposed_provenance_mut(add_rel as usize),
    );
    unsafe { a.call(err) };
}
pub(crate) struct SiftPgPpCallCArgs {
    pub(crate) u1: u64,
    pub(crate) err: *mut SiftErrBuf,
}
impl SiftPgPpCallCArgs {
    #[inline(always)]
    pub(crate) fn new(u1: u64, err: *mut SiftErrBuf) -> Self {
        Self { u1, err }
    }
}

pub(crate) unsafe fn sift_pg_pp_call_c(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    mut c0: *mut c_void,
    mut d0: *mut c_void,
    u0: u64,
    SiftPgPpCallCArgs { u1, err }: SiftPgPpCallCArgs,
) -> bool {
    unsafe {
        match op {
            0 => {
                let mut a =
                    leaf::preaggregate::AggPreaggRowsKnown::new(a0.cast(), b0.cast(), c0.cast());
                a.call(err) == SiftStatus::Ok && a.flag0
            }
            2 => {
                let mut a = leaf::primitives::StatAdd::new(u0 as c_int, u1);
                a.call(err) == SiftStatus::Ok
            }
            10 => {
                let mut a =
                    leaf::preaggregate::PreaggFamilyMetaRead::new(a0.cast(), b0.cast(), c0.cast());
                a.call(err) == SiftStatus::Ok && a.flag0
            }
            15 => {
                let mut a = leaf::primitives::F2StoreOpen223::new(a0.cast());
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *b0.cast::<*mut c_void>() = a.arg0.cast()
                };
                true
            }
            19 => {
                let mut a = sift_pg_base::req!(leaf::custom_scan::PreaggCostSynopsisReadMeta; arg0: a0.cast(), arg1: b0.cast());
                a.call(err) == SiftStatus::Ok
            }
            21 => {
                let mut a =
                    leaf::preaggregate::DerivedLedgerRead::new(a0.cast(), b0.cast(), c0.cast());
                a.call(err) == SiftStatus::Ok
            }
            23 => {
                let p = if u0 != 0 {
                    let mut a = leaf::preaggregate::PlanCacheGetPlan::default();
                    a.arg0 = a0.cast();
                    if { a.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    a.arg0
                } else {
                    let mut a = leaf::preaggregate::PlanCacheGet::default();
                    a.arg0 = a0.cast();
                    a.arg1 = { sift_pg_f2_storage::storage::leaf::pg_mcxt_current() }.cast();
                    if { a.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    a.arg0
                };
                let out_p = if u1 != 0 && !p.is_null() {
                    let mut sv = leaf::preaggregate::F2SlabView::new(
                        a0.cast(),
                        b0.cast(),
                        p.cast(),
                        ({ sift_pg_f2_storage::storage::leaf::pg_mcxt_current() }).cast(),
                    );
                    if { sv.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    sv.arg0
                } else {
                    p
                };
                {
                    *c0.cast::<*const c_void>() = out_p.cast()
                };
                true
            }
            25 => {
                let mut ok = false;
                let st = {
                    crate::map::contract::plan::sift_rs_map_preagg_plan_match(
                        crate::map::contract::plan::SiftRsMapPreaggPlanMatchArgs {
                            spec: a0.cast(),
                            base: b0.cast(),
                            definition: c0.cast(),
                            cube_stats: d0.cast(),
                            matched_cube: u0 as usize as *mut c_int,
                            cov_out: u1 as usize as *mut _,
                            out: &mut ok,
                            err,
                        },
                    )
                };
                st == SiftStatus::Ok && ok
            }
            26 => {
                let (st, r) =
                    { leaf::preaggregate::AggPgexprVars::new(a0.cast()).with_status(err) };
                super::store_expression_result(st, b0, r.arg1.cast(), r.flag0)
            }
            28 => {
                let (st, r) = {
                    leaf::custom_scan::PreaggCostSynopsisReadMeta::new(
                        a0.cast(),
                        d0.cast(),
                        b0.cast(),
                    )
                    .with_status(err)
                };
                if st == SiftStatus::Ok {
                    {
                        *c0.cast::<bool>() = r.flag0
                    };
                }
                st == SiftStatus::Ok
            }
            29 => {
                let mut a = leaf::preaggregate::F2PinHold::new(u0 as u32, a0.cast(), b0);
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *c0.cast::<*mut c_void>() = a.arg0.cast();
                    *d0.cast::<*const c_void>() = a.arg1;
                    *(u1 as usize as *mut *const c_void) = a.arg2.cast();
                }
                true
            }
            34 => {
                let mut a = leaf::preaggregate::Close::new(a0.cast());
                a.call(err) == SiftStatus::Ok
            }
            41 => {
                let mut present = false;
                {
                    leaf::preaggregate::derived_meta_has_dir(a0, &mut present, err)
                        == SiftStatus::Ok
                        && present
                }
            }
            44 if u0 == 0 || u0 == 1 => {
                let status = {
                    if u0 == 0 {
                        leaf::preaggregate::preagg_gran_read_projected(
                            a0.cast(),
                            b0,
                            c0,
                            d0,
                            u1 as u32,
                            (u1 >> 32) as c_int,
                            err,
                        )
                    } else {
                        leaf::preaggregate::preagg_gran_read_view(
                            a0.cast(),
                            b0,
                            d0,
                            u1 as u32,
                            (u1 >> 32) as c_int,
                            err,
                        )
                    }
                };
                status == SiftStatus::Ok
            }
            49 => {
                let mut a = leaf::preaggregate::DerivedPlanBaseOid::new(
                    5,
                    { *b0.cast::<u32>() },
                    a0.cast(),
                );
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *b0.cast::<u32>() = a.oid0
                };
                true
            }
            55 => {
                let mut a = leaf::primitives::RelationGetDescr::default();
                a.arg0 = a0.cast();
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *b0.cast::<*const c_void>() = a.arg1.cast()
                };
                true
            }
            _ => {
                let mut result = a0;
                let mut pinned = ptr::null_mut();
                let mut matched = false;
                let mut granularity = 0;
                let mut count = 0;
                let status = {
                    match op {
                        1 => leaf::preaggregate::check_for_serializable_conflict_out_needed(
                            a0.cast(),
                            b0.cast(),
                            &mut matched,
                            err,
                        ),
                        4 => leaf::preaggregate::agg_key_bin_107_0(&mut result, u0, err),
                        6 => leaf::preaggregate::agg_correction_view_107_0(
                            a0,
                            b0.cast(),
                            &mut c0,
                            err,
                        ),
                        8 => leaf::preaggregate::preagg_part_open_section(
                            (&raw mut result).cast(),
                            b0,
                            u0,
                            err,
                        ),
                        9 => {
                            leaf::preaggregate::preagg_cond_open((&raw mut result).cast(), b0, err)
                        }
                        12 => leaf::preaggregate::preagg_cd_read(
                            (&raw mut result).cast(),
                            b0,
                            c0,
                            err,
                        ),
                        13 => leaf::preaggregate::preagg_cd_granule_digest(
                            a0, b0, c0, &mut d0, u0, err,
                        ),
                        14 => leaf::preaggregate::preagg_packed_dv(
                            &mut result,
                            b0,
                            c0,
                            *d0.cast::<*mut c_void>(),
                            u0,
                            u1,
                            err,
                        ),
                        16 => leaf::preaggregate::f2_deletes_heard(
                            a0.cast(),
                            b0.cast(),
                            c0.cast(),
                            &mut matched,
                            err,
                        ),
                        17 => leaf::preaggregate::stage_flush(a0.cast(), err),
                        18 => leaf::preaggregate::agg_note_preagg_used(u0, err),
                        20 => leaf::preaggregate::derived_cursor_open(
                            (&raw mut result).cast(),
                            b0,
                            c0,
                            err,
                        ),
                        24 => leaf::preaggregate::agg_qual_plan_optional(
                            a0,
                            b0.cast(),
                            c0.cast(),
                            d0.cast(),
                            &mut count,
                            &mut matched,
                            err,
                        ),
                        31 => leaf::preaggregate::f2_pin_dv_granule(
                            a0.cast(),
                            b0,
                            c0,
                            &mut pinned,
                            u0,
                            u1,
                            &mut matched,
                            err,
                        ),
                        32 => leaf::preaggregate::open(
                            a0,
                            b0.cast(),
                            c0,
                            d0,
                            &mut pinned,
                            u0,
                            u1,
                            err,
                        ),
                        33 => leaf::preaggregate::changes(&mut result, u0, err),
                        35 => leaf::preaggregate::preagg_cd_prior_granule(
                            &mut result,
                            b0.cast(),
                            c0,
                            d0.cast(),
                            u0,
                            u1,
                            err,
                        ),
                        36 => leaf::preaggregate::agg_qual_scankeys(
                            a0.cast(),
                            b0.cast(),
                            c0.cast(),
                            d0,
                            &mut pinned,
                            &mut count,
                            &mut 0,
                            err,
                        ),
                        40 => leaf::preaggregate::dvd_horizon_open(a0, err),
                        43 => leaf::preaggregate::preagg_v2_subtract(
                            a0,
                            b0,
                            c0,
                            d0,
                            u0,
                            u1,
                            &mut matched,
                            err,
                        ),
                        44 => leaf::preaggregate::preagg_gran_read(a0.cast(), b0, d0, u1, err),
                        45 => leaf::preaggregate::derived_base_of(
                            a0.cast(),
                            b0.cast(),
                            c0.cast(),
                            &mut d0,
                            u0,
                            err,
                        ),
                        46 => leaf::preaggregate::derived_bound_107_0(
                            a0.cast(),
                            b0.cast(),
                            c0.cast(),
                            &mut d0,
                            err,
                        ),
                        47 => leaf::preaggregate::preagg_index_prepare(
                            (&raw mut result).cast(),
                            b0.cast(),
                            c0,
                            err,
                        ),
                        48 => leaf::preaggregate::derived_identity(a0, b0.cast(), &mut d0, err),
                        50 => leaf::preaggregate::preagg_index_granularity(
                            a0.cast(),
                            &mut granularity,
                            err,
                        ),
                        51 => leaf::preaggregate::derived_note_unusable(a0.cast(), b0, c0, err),
                        52 => {
                            leaf::preaggregate::rel_unique_bound(a0.cast(), b0, &mut matched, err)
                        }
                        53 => leaf::preaggregate::derived_bind(a0.cast(), b0.cast(), &mut c0, err),
                        54 => leaf::preaggregate::derived_base_close(a0, b0.cast(), err),
                        55 => leaf::preaggregate::preagg_veto_append(
                            (&raw mut result).cast(),
                            b0.cast(),
                            0,
                            err,
                        ),
                        56 => leaf::preaggregate::preagg_stored_oid_allowed(
                            a0.cast(),
                            0,
                            &mut matched,
                            err,
                        ),
                        57 => {
                            leaf::preaggregate::agg_index_advice((&raw mut result).cast(), b0, err)
                        }
                        58 => leaf::preaggregate::agg_cells_vqual_dict_var(
                            (&raw mut result).cast(),
                            err,
                        ),
                        _ => leaf::preaggregate::agg_cells_vqual_absent_leaf(
                            a0.cast(),
                            &mut count,
                            err,
                        ),
                    }
                };
                if status != SiftStatus::Ok {
                    return false;
                }
                match op {
                    4 => *b0.cast::<*const c_void>() = result,
                    8 | 9 => *c0.cast::<*mut c_void>() = result,
                    12 | 14 | 20 | 47 => *d0.cast::<*const c_void>() = result,
                    24 | 25 => *(u0 as usize as *mut c_int) = count,
                    31 => *d0.cast::<*const c_void>() = pinned,
                    33 => *b0.cast::<*const c_void>() = result,
                    35 => *a0.cast::<*mut c_void>() = result,
                    36 => *(u0 as usize as *mut c_int) = count,
                    50 => *b0.cast::<u32>() = granularity,
                    _ => {}
                }
                match op {
                    1 | 16 | 24 | 25 | 31 | 43 | 52 => matched,
                    _ => true,
                }
            }
        }
    }
}
pub(crate) struct SiftPgPpPlanOpArgs {
    pub(crate) d0: f64,
    pub(crate) d1: f64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_pp_plan_op(
    op: c_int,
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut sift_abi::HostRel,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    SiftPgPpPlanOpArgs { d0, d1, err }: SiftPgPpPlanOpArgs,
) {
    unsafe {
        let mut a = leaf::preaggregate::AggSpecRangeDays::default();
        match op {
            0 => {
                let mut a = leaf::preaggregate::AggLimitOf::new(1, root.cast(), rel.cast());
                if { a.call(err) } != SiftStatus::Ok {
                    return;
                }
                {
                    *a0.cast::<CPgPlanRelInfo>() = CPgPlanRelInfo {
                        glob: a.arg0.cast(),
                        glob_cx: a.arg1.cast(),
                        parent_root: a.arg2.cast(),
                        parse: a.arg3.cast(),
                        rtable_len: a.index0,
                        heap_oid: a.oid0,
                        rows: a.cost0,
                        tuples: a.cost1,
                        all_baserels_eq: a.flag0,
                        has_pseudoconst_quals: a.flag1,
                        limit_of: a.oid1,
                        indexlist: a.arg4.cast(),
                    };
                }
            }
            1 => {
                let mut keys = ptr::null_mut();
                let mut index = a0;
                let (mut first, mut second, mut third, mut count) = (1, 0, 0, 1);
                if {
                    leaf::preaggregate::indexkeys(
                        &mut keys,
                        &mut index,
                        &mut first,
                        &mut second,
                        &mut third,
                        &mut count,
                        err,
                    )
                } != SiftStatus::Ok
                {
                    return;
                }
                {
                    let u = b0.cast::<u32>();
                    *u = first;
                    *u.add(1) = second;
                    *u.add(2) = third;
                    if !c0.is_null() {
                        *c0.cast::<*const c_void>() = keys;
                        *c0.cast::<c_int>().add(2) = count;
                    }
                }
            }
            2 => {
                let mut a = leaf::preaggregate::ListAppendUniqueOid::new(
                    { *a0.cast::<u32>() },
                    root.cast(),
                );
                {
                    a.call(err)
                };
            }
            3 | 4 => {
                {
                    if op == 3 {
                        leaf::preaggregate::agg_arm_candidate_priced(rel.cast(), a0, d0, d1, err)
                    } else {
                        leaf::preaggregate::agg_arm_candidate_refused(
                            rel.cast(),
                            a0,
                            b0,
                            c0.cast(),
                            d0,
                            err,
                        )
                    }
                };
            }
            5 => {
                let mut a = leaf::preaggregate::AggTablePrune::new(
                    { *a0.cast::<u32>() },
                    root.cast(),
                    rel.cast(),
                );
                if { a.call(err) } == SiftStatus::Ok {
                    {
                        *c0.cast::<f64>() = a.cost0
                    };
                }
            }
            6 => {
                let ptrs = a0.cast::<*mut c_void>();
                a.arg0 = root.cast();
                a.arg1 = rel.cast();
                {
                    a.arg2 = (*ptrs).cast();
                    a.arg3 = *ptrs.add(1).cast();
                    a.arg4 = (*ptrs.add(2)).cast();
                }
                if { a.call(err) } == SiftStatus::Ok {
                    {
                        *b0.cast::<bool>() = a.flag0;
                        let out = c0.cast::<f64>();
                        *out = a.cost0;
                        *out.add(1) = a.cost1;
                        *out.add(2) = a.cost2;
                    }
                }
            }
            _ => {
                let ptrs = a0.cast::<*mut c_void>();
                let mut cs = 0.0f64;
                let mut oid = 0u32;
                {
                    let _ = crate::leaf::ops::granule_filter::sift_rs_map_month_day_pair(
                        crate::leaf::ops::granule_filter::SiftRsMapMonthDayPairArgs {
                            root: root.cast(),
                            rel: rel.cast(),
                            heap: (*ptrs).cast(),
                            base: (*ptrs.add(1)).cast(),
                            spec: (*ptrs.add(2)).cast(),
                            indexes: (*ptrs.add(3)).cast(),
                            rows: d0,
                            veto_io: b0.cast(),
                            cover_share_out: &mut cs,
                            out: &mut oid,
                            err,
                        },
                    );
                    *c0.cast::<u32>() = oid;
                }
            }
        }
    }
}
