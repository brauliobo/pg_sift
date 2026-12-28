use crate::preagg::core::abi::{CPgPlanRelInfo, CSiftDerivedBase, CSiftDerivedPredicate};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{A_REL_META, A_STORE_META, F2AggLeafArgs, call_a, call_b};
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
    unsafe {
        let mut a = F2AggLeafArgs::ws(2, op);
        if op == 0 {
            a.p[0] = heap.cast();
            a.p[1] = indpred;
            a.p[2] = pred.cast();
            return call_b(107, &mut a, err) == SiftStatus::Ok;
        }
        a.s[1] = n;
        a.p[0] = pred.cast();
        a.p[1] = base.cast_mut().cast();
        a.p[2] = cells.cast_mut();
        a.p[3] = atts.cast_mut().cast();
        a.p[4] = leaves.cast_mut().cast();
        call_b(107, &mut a, err) == SiftStatus::Ok && a.b[0]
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
        q.cast_mut(),
        state,
        mark_cov as usize as *mut c_void,
        add_rel as usize as *mut c_void,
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
    c0: *mut c_void,
    d0: *mut c_void,
    u0: u64,
    SiftPgPpCallCArgs { u1, err }: SiftPgPpCallCArgs,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mut a = leaf::preaggregate::AggPreaggRowsKnown::new(a0, b0, c0);
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        2 => {
            let mut a = leaf::primitives::StatAdd::new(u0 as i32, u1);
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        10 => {
            let mut a = leaf::preaggregate::PreaggFamilyMetaRead::new(a0, b0, c0);
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        15 => {
            a.w[0] = 3;
            a.p[0] = a0;
            if unsafe { call_a(A_STORE_META, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<*mut c_void>() = a.p[0] };
            true
        }
        19 => {
            let mut a = leaf::custom_scan::PreaggCostSynopsisReadMeta {
                arg0: a0,
                arg1: b0,
                ..Default::default()
            };
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        21 => {
            let mut a = leaf::preaggregate::DerivedLedgerRead::new(a0, b0, c0);
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        23 => {
            let p = if u0 != 0 {
                a.w[0] = 2;
                a.s[0] = 8;
                a.p[0] = a0;
                if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            } else {
                a.w[0] = 16;
                a.p[0] = a0;
                a.p[1] = unsafe { sift_pg_f2_storage::storage::leaf::pg_mcxt_current() }.cast();
                if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            };
            let out_p = if u1 != 0 && !p.is_null() {
                let mut sv = leaf::preaggregate::F2SlabView::new(
                    a0,
                    b0,
                    p,
                    (unsafe { sift_pg_f2_storage::storage::leaf::pg_mcxt_current() }).cast(),
                );
                if unsafe { sv.call(err) } != SiftStatus::Ok {
                    return false;
                }
                sv.arg0
            } else {
                p
            };
            unsafe { *c0.cast::<*const c_void>() = out_p };
            true
        }
        25 => {
            let mut ok = false;
            let st = unsafe {
                crate::map::contract::plan::sift_rs_map_preagg_plan_match(
                    crate::map::contract::plan::SiftRsMapPreaggPlanMatchArgs {
                        spec: a0.cast(),
                        base: b0,
                        definition: c0.cast(),
                        cube_stats: d0.cast(),
                        matched_cube: u0 as usize as *mut c_int,
                        cov_out: u1 as usize as *mut _,
                        out: &mut ok,
                        err: err,
                    },
                )
            };
            st == SiftStatus::Ok && ok
        }
        26 => {
            let (st, r) = unsafe { leaf::preaggregate::AggPgexprVars::new(a0).with_status(err) };
            unsafe { super::store_expression_result(st, b0, r.arg1, r.flag0) }
        }
        28 => {
            let (st, r) = unsafe {
                leaf::custom_scan::PreaggCostSynopsisReadMeta::new(a0, d0, b0).with_status(err)
            };
            if st == SiftStatus::Ok {
                unsafe { *c0.cast::<bool>() = r.flag0 };
            }
            st == SiftStatus::Ok
        }
        29 => {
            let mut a = leaf::preaggregate::F2PinHold::new(u0 as u32, a0, b0);
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *c0.cast::<*mut c_void>() = a.arg0;
                *d0.cast::<*const c_void>() = a.arg1;
                *(u1 as usize as *mut *const c_void) = a.arg2;
            }
            true
        }
        34 => {
            let mut a = leaf::preaggregate::Close::new(a0);
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        41 => {
            let mut a = F2AggLeafArgs::ws(2, 1).ptrs((ptr::null_mut::<core::ffi::c_void>(), a0));
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        44 if u0 == 0 || u0 == 1 => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([5, u1 as u32])
                .ss_arr([if u0 == 0 { 12 } else { 11 }, (u1 >> 32) as i32])
                .ptrs((a0, b0));
            if u0 == 0 {
                a.p[2] = c0;
                a.p[3] = d0;
            } else {
                a.p[2] = d0;
            }
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok }
        }
        49 => {
            let mut a =
                leaf::preaggregate::DerivedPlanBaseOid::new(5, unsafe { *b0.cast::<u32>() }, a0);
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<u32>() = a.oid0 };
            true
        }
        55 => {
            a.p[0] = a0;
            if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<*const c_void>() = a.p[1] };
            true
        }
        _ => {
            let mut a = F2AggLeafArgs::ws(0, op)
                .ptrs((a0, b0, c0, d0))
                .us_arr([u0, u1]);
            if op == 14 {
                a.p[3] = unsafe { *d0.cast::<*mut c_void>() };
            }
            if op == 25 {
                a.p[4] = u1 as usize as *mut c_void;
            }
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            match op {
                4 => unsafe { *b0.cast::<*const c_void>() = a.p[0] },
                8 | 9 => unsafe { *c0.cast::<*mut c_void>() = a.p[0] },
                12 | 14 | 20 | 47 => unsafe { *d0.cast::<*const c_void>() = a.p[0] },
                24 | 25 => unsafe { *(u0 as usize as *mut c_int) = a.s[1] },
                31 => unsafe { *d0.cast::<*const c_void>() = a.p[4] },
                33 => unsafe { *b0.cast::<*const c_void>() = a.p[0] },
                35 => unsafe { *a0.cast::<*mut c_void>() = a.p[0] },
                36 => unsafe { *(u0 as usize as *mut c_int) = a.s[1] },
                50 => unsafe { *b0.cast::<u32>() = a.w[0] },
                _ => {}
            }
            match op {
                1 | 16 | 24 | 25 | 31 | 43 | 52 => a.b[0],
                _ => true,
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
    rel: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    SiftPgPpPlanOpArgs { d0, d1, err }: SiftPgPpPlanOpArgs,
) {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        match op {
            0 => {
                let mut a = leaf::preaggregate::AggLimitOf::new(1, root.cast(), rel);
                if a.call(err) != SiftStatus::Ok {
                    return;
                }
                *a0.cast::<CPgPlanRelInfo>() = CPgPlanRelInfo {
                    glob: a.arg0,
                    glob_cx: a.arg1.cast(),
                    parent_root: a.arg2,
                    parse: a.arg3,
                    rtable_len: a.index0,
                    heap_oid: a.oid0,
                    rows: a.cost0,
                    tuples: a.cost1,
                    all_baserels_eq: a.flag0,
                    has_pseudoconst_quals: a.flag1,
                    limit_of: a.oid1,
                    indexlist: a.arg4,
                };
            }
            1 => {
                let mut a = F2AggLeafArgs::ws(1, 1).ptrs((
                    ptr::null_mut::<core::ffi::c_void>(),
                    ptr::null_mut::<core::ffi::c_void>(),
                    a0,
                ));
                if call_b(107, &mut a, err) != SiftStatus::Ok {
                    return;
                }
                let u = b0.cast::<u32>();
                *u = a.w[0];
                *u.add(1) = a.w[1];
                *u.add(2) = a.w[2];
                if !c0.is_null() {
                    *c0.cast::<*const c_void>() = a.p[0];
                    *c0.cast::<c_int>().add(2) = a.s[0];
                }
            }
            2 => {
                let mut a =
                    leaf::preaggregate::ListAppendUniqueOid::new(*a0.cast::<u32>(), root.cast());
                a.call(err);
            }
            3 | 4 => {
                let mut a = F2AggLeafArgs::ws(1, op)
                    .ptrs((root, rel, a0, b0, c0))
                    .fs_arr([d0, d1]);
                call_b(107, &mut a, err);
            }
            5 => {
                let mut a =
                    leaf::preaggregate::AggTablePrune::new(*a0.cast::<u32>(), root.cast(), rel);
                if a.call(err) == SiftStatus::Ok {
                    *c0.cast::<f64>() = a.cost0;
                }
            }
            6 => {
                let ptrs = a0.cast::<*mut c_void>();
                a.w[0] = 6;
                a.s[0] = 8;
                a.p[0] = root.cast();
                a.p[1] = rel;
                a.p[2] = *ptrs;
                a.p[3] = *ptrs.add(1);
                a.p[4] = *ptrs.add(2);
                if call_b(103, &mut a, err) == SiftStatus::Ok {
                    *b0.cast::<bool>() = a.b[0];
                    let out = c0.cast::<f64>();
                    *out = a.f[0];
                    *out.add(1) = a.f[1];
                    *out.add(2) = a.f[2];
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
                            base: *ptrs.add(1),
                            spec: *ptrs.add(2),
                            indexes: *ptrs.add(3),
                            rows: d0,
                            veto_io: b0.cast(),
                            cover_share_out: &mut cs,
                            out: &mut oid,
                            err: err,
                        },
                    );
                    *c0.cast::<u32>() = oid;
                }
            }
        }
    }
}
