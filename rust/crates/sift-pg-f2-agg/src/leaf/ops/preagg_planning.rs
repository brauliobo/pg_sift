use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::preagg::core::abi::{CPgPlanRelInfo, CSiftDerivedBase, CSiftDerivedPredicate};
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_REL_META, A_STORE_META, F2AggLeafArgs, call_a, call_b,
};

pub(crate) unsafe fn sift_pg_pp_pred_ctx_op(
    op: c_int,
    heap: *mut HostRel,
    indpred: *mut c_void,
    pred: *mut CSiftDerivedPredicate,
    base: *const CSiftDerivedBase,
    cells: *const c_void,
    atts: *const c_int,
    leaves: *const c_int,
    n: c_int,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::ws(2, op);
    if op == 0 {
        a.p[0] = heap.cast();
        a.p[1] = indpred;
        a.p[2] = pred.cast();
        return unsafe { call_b(107, &mut a, err) == SiftStatus::Ok };
    }
    a.s[1] = n;
    a.p[0] = pred.cast();
    a.p[1] = base.cast_mut().cast();
    a.p[2] = cells.cast_mut();
    a.p[3] = atts.cast_mut().cast();
    a.p[4] = leaves.cast_mut().cast();
    unsafe { call_b(107, &mut a, err) == SiftStatus::Ok && a.b[0] }
}

pub(crate) unsafe fn sift_pg_pp_collect_query_rels(
    q: *const c_void,
    state: *mut c_void,
    level: usize,
    record_covered: bool,
    mark_cov: unsafe extern "C" fn(*mut c_void, usize, c_int),
    add_rel: unsafe extern "C" fn(*mut c_void, usize, u32),
    err: *mut SiftErrBuf,
) {
    let mut a = leaf::preaggregate_pg::LeafBPpWalkQ::new(
        level as u64,
        record_covered,
        q.cast_mut().cast(),
        state.cast(),
        (mark_cov as usize as *mut c_void).cast(),
        (add_rel as usize as *mut c_void).cast(),
    );
    unsafe { a.call(err) };
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_call_c(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    u0: u64,
    u1: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mut a =
                leaf::preaggregate_pg::AggPreaggRowsKnown::new(a0.cast(), b0.cast(), c0.cast());
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        2 => {
            let mut a = leaf::primitives_pg::StatAdd::new(u0 as c_int, u1);
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        10 => {
            let mut a =
                leaf::preaggregate_pg::PreaggFamilyMetaRead::new(a0.cast(), b0.cast(), c0.cast());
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
            let mut a = leaf::custom_scan_pg::PreaggCostSynopsisReadMeta {
                arg0: a0.cast(),
                arg1: b0.cast(),
                ..Default::default()
            };
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        21 => {
            let mut a =
                leaf::preaggregate_pg::DerivedLedgerRead::new(a0.cast(), b0.cast(), c0.cast());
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
                a.p[1] =
                    unsafe { sift_pg_f2_storage::storage::leaf_bridge::pg_mcxt_current() }.cast();
                if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            };
            let out_p = if u1 != 0 && !p.is_null() {
                let mut sv = leaf::preaggregate_pg::F2SlabView::new(
                    a0.cast(),
                    b0.cast(),
                    p.cast(),
                    (unsafe { sift_pg_f2_storage::storage::leaf_bridge::pg_mcxt_current() }).cast(),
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
                    a0.cast(),
                    b0,
                    c0.cast(),
                    d0.cast(),
                    u0 as usize as *mut c_int,
                    u1 as usize as *mut _,
                    &mut ok,
                    err,
                )
            };
            st == SiftStatus::Ok && ok
        }
        26 => {
            let (st, r) = unsafe { leaf::preaggregate_pg::AggPgexprVars::new(a0).with_status(err) };
            if st == SiftStatus::Ok {
                unsafe { *b0.cast::<*mut c_void>() = r.arg1 };
            }
            st == SiftStatus::Ok && r.flag0
        }
        28 => {
            let (st, r) = unsafe {
                leaf::custom_scan_pg::PreaggCostSynopsisReadMeta::new(a0, d0, b0).with_status(err)
            };
            if st == SiftStatus::Ok {
                unsafe { *c0.cast::<bool>() = r.flag0 };
            }
            st == SiftStatus::Ok
        }
        29 => {
            let mut a = leaf::preaggregate_pg::F2PinHold::new(u0 as u32, a0.cast(), b0.cast());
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
            let mut a = leaf::preaggregate_pg::Close::new(a0.cast());
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        41 => {
            let mut a = F2AggLeafArgs::ws(2, 1).ptrs((ptr::null_mut::<core::ffi::c_void>(), a0));
            unsafe { call_b(103, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        44 if u0 == 0 || u0 == 1 => {
            let mut a = F2AggLeafArgs::default()
                .ws_arr([5, u1 as u32])
                .ss_arr([if u0 == 0 { 12 } else { 11 }, (u1 >> 32) as c_int])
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
            let mut a = leaf::preaggregate_pg::DerivedPlanBaseOid::new(
                5,
                unsafe { *b0.cast::<u32>() },
                a0.cast(),
            );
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_pp_plan_op(
    op: c_int,
    root: *mut c_void,
    rel: *mut c_void,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: f64,
    d1: f64,
    err: *mut SiftErrBuf,
) {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mut a = leaf::preaggregate_pg::AggLimitOf::new(1, root.cast(), rel.cast());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return;
            }
            unsafe {
                *a0.cast::<CPgPlanRelInfo>() = CPgPlanRelInfo {
                    glob: a.arg0,
                    glob_cx: a.arg1,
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
        }
        1 => {
            let mut a = F2AggLeafArgs::ws(1, 1).ptrs((
                ptr::null_mut::<core::ffi::c_void>(),
                ptr::null_mut::<core::ffi::c_void>(),
                a0,
            ));
            if unsafe { call_b(107, &mut a, err) } != SiftStatus::Ok {
                return;
            }
            unsafe {
                let u = b0.cast::<u32>();
                *u = a.w[0];
                *u.add(1) = a.w[1];
                *u.add(2) = a.w[2];
                if !c0.is_null() {
                    *c0.cast::<*const c_void>() = a.p[0];
                    *c0.cast::<c_int>().add(2) = a.s[0];
                }
            }
        }
        2 => {
            let mut a = leaf::preaggregate_pg::ListAppendUniqueOid::new(
                unsafe { *a0.cast::<u32>() },
                root.cast(),
            );
            unsafe { a.call(err) };
        }
        3 | 4 => {
            let mut a = F2AggLeafArgs::ws(1, op)
                .ptrs((root, rel, a0, b0, c0))
                .fs_arr([d0, d1]);
            unsafe { call_b(107, &mut a, err) };
        }
        5 => {
            let mut a = leaf::preaggregate_pg::AggTablePrune::new(
                unsafe { *a0.cast::<u32>() },
                root.cast(),
                rel.cast(),
            );
            if unsafe { a.call(err) } == SiftStatus::Ok {
                unsafe { *c0.cast::<f64>() = a.cost0 };
            }
        }
        6 => {
            let ptrs = a0.cast::<*mut c_void>();
            a.w[0] = 6;
            a.s[0] = 8;
            a.p[0] = root;
            a.p[1] = rel;
            unsafe {
                a.p[2] = *ptrs;
                a.p[3] = *ptrs.add(1);
                a.p[4] = *ptrs.add(2);
            }
            if unsafe { call_b(103, &mut a, err) } == SiftStatus::Ok {
                unsafe {
                    *b0.cast::<bool>() = a.b[0];
                    let out = c0.cast::<f64>();
                    *out = a.f[0];
                    *out.add(1) = a.f[1];
                    *out.add(2) = a.f[2];
                }
            }
        }
        _ => {
            let ptrs = a0.cast::<*mut c_void>();
            let mut cs = 0.0f64;
            let mut oid = 0u32;
            unsafe {
                let _ = crate::leaf::ops::granule_filter::sift_rs_map_month_day_pair(
                    root,
                    rel.cast(),
                    (*ptrs).cast(),
                    *ptrs.add(1),
                    *ptrs.add(2),
                    *ptrs.add(3),
                    d0,
                    b0.cast(),
                    &mut cs,
                    &mut oid,
                    err,
                );
                *c0.cast::<u32>() = oid;
            }
        }
    }
}
