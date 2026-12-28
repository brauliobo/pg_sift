use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    A_ARRAY_OP, A_COLL_OP, A_ENV_GLOBALS, A_ERR_OP, A_MCXT_CREATE, A_STAT_PHASE, A_SYSCACHE_OP,
    F2AggLeafArgs, call_a, call_b,
};
pub(crate) struct SiftPgZonesEvalOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) a0: *const c_void,
    pub(crate) b0: *const c_void,
    pub(crate) c0: *const c_void,
    pub(crate) o0: u32,
    pub(crate) o1: u32,
    pub(crate) i0: c_int,
    pub(crate) d0: u64,
    pub(crate) out0: *mut c_void,
    pub(crate) out1: *mut c_void,
    pub(crate) out2: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_zones_eval_op(
    SiftPgZonesEvalOpArgs {
        op,
        a0,
        b0,
        c0,
        o0,
        o1,
        i0,
        d0,
        out0,
        out1,
        out2,
        err,
    }: SiftPgZonesEvalOpArgs<'_>,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mut a =
                leaf::preaggregate::F2AggEvalConstOrRuntime::new(a0.cast_mut(), b0.cast_mut());
            if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
                return false;
            }
            unsafe {
                *out0.cast::<usize>() = a.value0 as usize;
                *out1.cast::<bool>() = a.flag1;
            }
            true
        }
        1 => {
            let mut a = leaf::primitives::AggQualPrivateStrategy3011::new(11, o0, o1, i0 != 0);
            if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
                return false;
            }
            unsafe {
                *out0.cast::<c_int>() = a.index0;
                *out1.cast::<u32>() = a.oid0;
                *out2.cast::<u32>() = a.oid1;
            }
            true
        }
        2 => {
            a.u[0] = d0;
            if unsafe { call_a(A_ARRAY_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *out0.cast::<*mut c_void>() = a.p[0];
                *out1.cast::<*mut c_void>() = a.p[1];
                *out2.cast::<c_int>() = a.s[0];
                *c0.cast_mut().cast::<u32>() = a.w[0];
            }
            true
        }
        3 => {
            let mut a = leaf::primitives::AggJsonTextUnambiguous::new(4, d0, !out2.is_null());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *out0.cast::<*const c_char>() = a.arg0.cast();
                *out1.cast::<u32>() = a.oid0;
                if !out2.is_null() {
                    *out2.cast::<bool>() = a.flag1;
                }
            }
            true
        }
        4 => {
            a.w[0] = 5;
            a.w[1] = o0;
            unsafe { call_a(A_COLL_OP, &mut a, err) == SiftStatus::Ok && a.b[0] }
        }
        5 => {
            let mut a = leaf::preaggregate::ColKeyPreds {
                oid1: o0,
                oid2: o1,
                index1: i0,
                index2: i32::from(unsafe { *out1.cast::<i16>() }),
                index3: unsafe { *out2.cast::<c_int>() },
                value0: d0,
                arg0: a0.cast_mut(),
                arg1: b0.cast_mut(),
                arg2: c0.cast_mut(),
                arg3: out0,
                ..Default::default()
            };
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        6 => {
            let mut rm = leaf::primitives::RelationGetDescr::new(a0.cast_mut());
            if unsafe { rm.call(err) } != SiftStatus::Ok {
                return false;
            }
            let tbl = rm.index1 as u8 != b'i';
            let mut ii = leaf::custom_scan::AggInputInitRel::new(!tbl, out0, a0.cast_mut());
            if unsafe { ii.call(err) } != SiftStatus::Ok {
                return false;
            }
            let es = if !b0.is_null() {
                let sp = unsafe {
                    &*b0.cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>(
                    )
                };
                if !sp.exec.is_null() {
                    let ps = unsafe { *sp.exec.cast::<*mut c_void>() };
                    if !ps.is_null() {
                        unsafe { *ps.cast::<*mut c_void>().add(2) }
                    } else {
                        ptr::null_mut()
                    }
                } else {
                    ptr::null_mut()
                }
            } else {
                ptr::null_mut()
            };
            if !es.is_null() {
                let mut ib = leaf::preaggregate::AggInputBind::new(out0, es);
                if unsafe { ib.call(err) } != SiftStatus::Ok {
                    return false;
                }
            }
            if !out1.is_null() {
                unsafe { *out1.cast::<*mut c_void>() = es };
            }
            if !out2.is_null() {
                let pli = if !es.is_null() {
                    let mut ei = leaf::preaggregate::EsQueryCxt::new(es);
                    unsafe { ei.call(err) };
                    ei.arg2
                } else {
                    ptr::null_mut()
                };
                unsafe { *out2.cast::<*mut c_void>() = pli };
            }
            tbl
        }
        7 => {
            let mut sm = leaf::primitives::F2StoreOpen {
                arg0: a0.cast_mut(),
                flag1: true,
                ..Default::default()
            };
            if unsafe { sm.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<*const c_void>() = sm.arg6 };
            true
        }
        8 => {
            let mut a = leaf::primitives::OidIsValid3013::new(13, o0, i0 + 1, a0.cast_mut());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<c_int>() = a.index1 };
            true
        }
        9 => {
            let mut io = leaf::primitives::IsOrclause404::new(b0.cast_mut());
            unsafe {
                io.call(err);
                *out0.cast::<bool>() = io.flag0;
            }
            if io.flag0 {
                unsafe { *out1.cast::<*mut c_void>() = io.arg0 };
                return true;
            }
            let mut oc = leaf::preaggregate::ColOrConsts::new(2, 2, b0.cast_mut());
            if unsafe { oc.call(err) } != SiftStatus::Ok || !oc.flag0 {
                return false;
            }
            unsafe {
                *out1.cast::<*mut c_void>() = oc.arg1;
                *out2.cast::<c_int>() = oc.index1;
                let os = c0.cast_mut().cast::<u32>();
                *os = oc.oid0;
                *os.add(1) = oc.oid1;
                *os.add(2) = oc.oid2;
            }
            true
        }
        _ => {
            let mut a = leaf::preaggregate::AggStarAttrPushes::new(
                a0.cast_mut(),
                b0.cast_mut(),
                c0.cast_mut(),
                out1,
                out2,
                d0 as *mut c_void,
            );
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *out0.cast::<c_int>() = a.index1 };
            true
        }
    }
}
pub(crate) struct SiftPgZonesOrAndRangesArgs<'a0, 'a1> {
    pub(crate) host: *mut c_void,
    pub(crate) store: *const sift_pg_table::types::CSiftF2Store,
    pub(crate) schema: *const c_void,
    pub(crate) first: *const c_int,
    pub(crate) estate: *mut sift_abi::PgExecutorState,
    pub(crate) params: *mut c_void,
    pub(crate) in_p: *mut c_void,
    pub(crate) clause: *const c_void,
    pub(crate) z_out: *mut c_void,
    pub(crate) set_out: *mut c_void,
    pub(crate) has_or_out: &'a0 mut bool,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_zones_or_and_ranges(
    SiftPgZonesOrAndRangesArgs {
        host,
        store,
        schema,
        first,
        estate,
        params,
        in_p,
        clause,
        z_out,
        set_out,
        has_or_out,
        err,
    }: SiftPgZonesOrAndRangesArgs<'_, '_>,
) -> bool {
    *has_or_out = false;
    let mut io = leaf::primitives::IsOrclause404::new(clause.cast_mut());
    unsafe { io.call(err) };
    if io.flag0 {
        let mut has_or = false;
        let st = unsafe {
            sift_pg_f2_scope::scope::unnest::where_eval::sift_rs_agg_or_zone_test(
                sift_pg_f2_scope::scope::unnest::where_eval::SiftRsAggOrZoneTestArgs {
                    host: host,
                    store: store,
                    schema: schema,
                    first: first,
                    estate: estate,
                    or_expr: clause,
                    out: z_out,
                    ok_out: &mut has_or,
                    err: err,
                },
            )
        };
        if st != SiftStatus::Ok {
            return false;
        }
        *has_or_out = has_or;
    }
    let mut ro = leaf::preaggregate::AggRangesOf::new(clause.cast_mut(), params, in_p, set_out);
    unsafe { ro.call(err) == SiftStatus::Ok && ro.flag0 }
}
pub(crate) struct SiftPgCardOpArgs<'a0> {
    pub(crate) d0: *mut c_void,
    pub(crate) n: c_int,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
impl<'a0> SiftPgCardOpArgs<'a0> {
    #[inline(always)]
    pub(crate) fn new(d0: *mut c_void, n: c_int, err: &'a0 mut SiftErrBuf) -> Self {
        Self { d0, n, err }
    }
}

pub(crate) unsafe fn sift_pg_card_op(
    op: c_int,
    rel: *mut HostRel,
    a0: *mut c_void,
    b0: *mut c_void,
    u0: u32,
    c0: *mut c_void,
    SiftPgCardOpArgs { d0, n, err }: SiftPgCardOpArgs<'_>,
) -> *mut c_void {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let mut a = leaf::preaggregate::F2StorePartPhys::new(rel.cast(), a0, b0);
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.arg0
        }
        1 => {
            let mut lg = leaf::preaggregate::LazyGranuleOpenDesc::new(u0, rel.cast(), a0, b0);
            if unsafe { lg.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            let hdr = lg.arg1;
            let cols: *const u16 = c0.cast();
            let out: *mut bool = d0.cast();
            for i in 0..n as usize {
                let mut ov =
                    leaf::preaggregate::Chunks::new(i32::from(unsafe { *cols.add(i) }), hdr);
                unsafe {
                    ov.call(err);
                    *out.add(i) = ov.flag0;
                }
            }
            1usize as *mut c_void
        }
        2 => {
            if u0 != 0 {
                a.w[0] = 2;
                a.s[0] = 8;
                a.p[0] = rel.cast();
                if unsafe { call_b(108, &mut a, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.p[0]
            } else {
                a.w[0] = 16;
                a.p[0] = rel.cast();
                a.p[1] = a0;
                if unsafe { call_b(101, &mut a, err) } != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.p[0]
            }
        }
        3 => {
            let mut a = leaf::preaggregate::PlanTailStats::new(rel.cast(), a0, b0);
            if unsafe { a.call(err) } == SiftStatus::Ok && a.flag0 {
                1usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        }
        4 => {
            if unsafe {
                F2AggLeafArgs::default()
                    .ws_arr([2, u0])
                    .ss_arr([10])
                    .ptrs((a0,))
                    .ok_b(108, err)
            } {
                1usize as *mut c_void
            } else {
                ptr::null_mut()
            }
        }
        5 => unsafe { F2AggLeafArgs::ws(2, 11).ptrs((a0,)).ptr_b(108, err) },
        6 => {
            let mut a = leaf::preaggregate::PlanCardPut::new(u0, n, a0, b0, c0, d0);
            unsafe { a.call(err) };
            ptr::null_mut()
        }
        7 => {
            a.w[0] = 4;
            a.p[1] = a0;
            if unsafe { call_a(A_MCXT_CREATE, &mut a, err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            a.p[0]
        }
        8 => {
            let mut a = leaf::preaggregate::PartSetReadPage::new(a0, c0);
            unsafe { a.call(err) };
            ptr::null_mut()
        }
        _ => {
            unsafe {
                call_a(A_ENV_GLOBALS, &mut a, err);
                *a0.cast::<u64>() = a.u[0];
                *b0.cast::<u32>() = a.w[0];
                *c0.cast::<u64>() = a.u[4];
            }
            ptr::null_mut()
        }
    }
}
pub(crate) struct SiftPgSrcStoreOpArgs<'a0> {
    pub(crate) sink: *const c_void,
    pub(crate) sink_arg: *mut c_void,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_src_store_op(
    op: c_int,
    a0: *mut c_void,
    flag: bool,
    b0: *mut c_void,
    g: u32,
    n: u32,
    SiftPgSrcStoreOpArgs {
        sink,
        sink_arg,
        err,
    }: SiftPgSrcStoreOpArgs<'_>,
) -> *mut c_void {
    unsafe {
        let mut a = F2AggLeafArgs::default();
        match op {
            0..=5 => {
                let mut a = F2AggLeafArgs::default()
                    .ws_arr([2, g, n])
                    .ss_arr([14 + op])
                    .bs_arr([flag])
                    .ptrs((a0, b0, sink.cast_mut(), sink_arg));
                if call_b(108, &mut a, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                if op == 2 {
                    usize::from(a.b[0]) as *mut c_void
                } else {
                    a.p[0]
                }
            }
            6 => {
                let mut a = leaf::custom_scan::TableSlotCreate::new(a0);
                if a.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.arg0
            }
            7 => {
                let mut a = leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0);
                a.call(err);
                ptr::null_mut()
            }
            8 => {
                a.w[0] = 4;
                a.p[0] = a0;
                call_a(A_ERR_OP, &mut a, err);
                ptr::null_mut()
            }
            9 => {
                let mut ep = F2AggLeafArgs::ws(2, 20).ptrs((
                    a0,
                    ptr::null_mut::<core::ffi::c_void>(),
                    sink_arg,
                ));
                if call_b(108, &mut ep, err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let mut ei = leaf::preaggregate::EsQueryCxt::new(sink_arg);
                ei.call(err);
                let mut is = leaf::custom_scan::IndexBeginscan {
                    arg0: b0,
                    arg1: a0,
                    arg2: (ei.arg1),
                    ..Default::default()
                };
                if is.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let scan = is.arg0;
                let mut rs = leaf::preaggregate::IndexRescan::new(scan);
                let _ = rs.call(err);
                let mut pp = leaf::custom_scan::F2ScanSetScopeRouter::new(
                    scan,
                    ptr::null_mut::<core::ffi::c_void>(),
                    sink.cast_mut(),
                );
                let _ = pp.call(err);
                let mut es = leaf::custom_scan::IndexEndscan::new(scan);
                es.call(err);
                ptr::null_mut()
            }
            10 => {
                let mut a =
                    leaf::preaggregate::AggVexprFilter::new(a0, b0, sink.cast_mut(), sink_arg);
                if a.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.value0 as usize as *mut c_void
            }
            11 => {
                let mut a = leaf::preaggregate::EsQueryCxt::new(a0);
                if a.call(err) == SiftStatus::Ok {
                    *b0.cast::<*mut c_void>() = a.arg0;
                    *sink_arg.cast::<*mut c_void>() = a.arg1;
                }
                ptr::null_mut()
            }
            _ => {
                let args = sink.cast::<*const c_void>();
                a.w[0] = 2;
                a.s[0] = 23;
                a.u[0] = *sink.cast::<u64>();
                a.p[0] = a0;
                a.p[1] = b0;
                a.p[2] = sink_arg;
                if call_b(108, &mut a, err) != SiftStatus::Ok || !a.b[0] {
                    return ptr::null_mut();
                }
                let (atts, vals, nulls) = (
                    (*args.add(1)).cast::<i16>(),
                    (*args.add(2)).cast_mut().cast::<usize>(),
                    (*args.add(3)).cast_mut().cast::<bool>(),
                );
                for i in 0..n as usize {
                    let mut ga =
                        leaf::custom_scan::SlotGetattr::new(i32::from(*atts.add(i)), sink_arg);
                    if ga.call(err) != SiftStatus::Ok {
                        return ptr::null_mut();
                    }
                    *vals.add(i) = ga.value0 as usize;
                    *nulls.add(i) = ga.flag0;
                }
                1usize as *mut c_void
            }
        }
    }
}
pub(crate) unsafe fn sift_pg_topn_op(
    op: c_int,
    a0: *mut c_void,
    b0: *const c_void,
    c0: *mut c_void,
    i0: c_int,
    err: &mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    if op == 3 {
        let ptrs = a0.cast::<*mut c_void>();
        a.w[0] = 1;
        a.s[0] = i0;
        unsafe {
            a.p[0] = *ptrs.add(2);
            a.p[1] = *ptrs.add(7);
        }
        return unsafe { call_a(A_SYSCACHE_OP, &mut a, err) == SiftStatus::Ok && a.b[0] };
    }
    a.w[0] = 2;
    a.s[0] = match op {
        0 => 24,
        1 => 25,
        2 => 26,
        4 => 27,
        5 => 28,
        _ => 29,
    };
    a.s[1] = i0;
    a.p[0] = a0;
    if op == 4 {
        a.w[1] = i0 as u32;
    } else if op == 5 {
        let u = b0.cast::<u32>();
        let kb = c0.cast::<*mut c_void>();
        unsafe {
            a.w[1] = *u;
            a.w[2] = *u.add(1);
            a.w[3] = *u.add(2);
            a.p[1] = *kb;
            a.p[2] = *kb.add(1);
        }
    } else {
        a.p[1] = b0.cast_mut();
        a.p[2] = c0;
    }
    let ok = unsafe { call_b(108, &mut a, err) == SiftStatus::Ok };
    ok && matches!(op, 0 | 2 | 4) || (ok && a.b[0])
}
pub(crate) fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    let mut a = F2AggLeafArgs::default();
    if which == 0 || which == 4 {
        a.w[0] = 6;
        a.s[0] = which;
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
        return a.w[0];
    }
    if (1..=3).contains(&which) {
        a.s[0] = 64 + which; // 65..67 in unified phase_visit table
        unsafe { call_a(A_STAT_PHASE, &mut a, ptr::null_mut()) };
    }
    0
}
