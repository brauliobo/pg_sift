use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
pub(crate) unsafe fn sift_pg_zones_eval_op(
    op: c_int,
    a0: *const c_void,
    b0: *const c_void,
    c0: *const c_void,
    o0: u32,
    o1: u32,
    i0: c_int,
    d0: u64,
    out0: *mut c_void,
    out1: *mut c_void,
    out2: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        match op {
            0 => {
                let a = lcall!(err, leaf::preaggregate::F2AggEvalConstOrRuntime::new(
                    a0.cast_mut().cast(),
                    b0.cast_mut().cast(),
                ), ok => false);
                {
                    *out0.cast::<usize>() = a.value0 as usize;
                    *out1.cast::<bool>() = a.flag1;
                }
                true
            }
            1 => {
                let a = lcall!(err, leaf::primitives::AggQualPrivateStrategy3011::new(11, o0, o1, i0 != 0), ok => false);
                {
                    *out0.cast::<c_int>() = a.index0;
                    *out1.cast::<u32>() = a.oid0;
                    *out2.cast::<u32>() = a.oid1;
                }
                true
            }
            2 => {
                let a = lcall!(
                    err,
                    leaf::primitives::DatumGetArrayTypeP {
                        value0: d0,
                        ..Default::default()
                    },
                    false
                );
                {
                    *out0.cast::<*mut c_void>() = a.arg0.cast();
                    *out1.cast::<*mut c_void>() = a.arg1.cast();
                    *out2.cast::<c_int>() = a.index0;
                    *c0.cast_mut().cast::<u32>() = a.oid0;
                }
                true
            }
            3 => {
                let a = lcall!(
                    err,
                    leaf::primitives::AggJsonTextUnambiguous::new(4, d0, !out2.is_null()),
                    false
                );
                {
                    *out0.cast::<*const c_char>() = a.arg0.cast();
                    *out1.cast::<u32>() = a.oid0;
                    if !out2.is_null() {
                        *out2.cast::<bool>() = a.flag1;
                    }
                }
                true
            }
            4 => {
                let mut a = leaf::primitives::TextBytesEqual {
                    oid1: o0,
                    ..Default::default()
                };
                a.call(err) == SiftStatus::Ok && a.flag0
            }
            5 => {
                let mut a = leaf::preaggregate::ColKeyPreds {
                    oid1: o0,
                    oid2: o1,
                    index1: i0,
                    index2: i32::from(*out1.cast::<i16>()),
                    index3: *out2.cast::<c_int>(),
                    value0: d0,
                    arg0: a0.cast_mut().cast(),
                    arg1: b0.cast_mut().cast(),
                    arg2: c0.cast_mut().cast(),
                    arg3: out0.cast(),
                    ..Default::default()
                };
                a.call(err) == SiftStatus::Ok && a.flag0
            }
            6 => {
                let rm = lcall!(
                    err,
                    leaf::primitives::RelationGetDescr::new(a0.cast_mut().cast()),
                    false
                );
                let tbl = rm.index1 as u8 != b'i';
                let _ii = lcall!(
                    err,
                    leaf::custom_scan::AggInputInitRel::new(
                        !tbl,
                        out0.cast(),
                        a0.cast_mut().cast(),
                    ),
                    false
                );
                let es = if !b0.is_null() {
                    let sp = &*b0
                        .cast::<sift_pg_agg_exec::compat::execution_kernels::agg_abi::CSiftAggSpec>(
                        );
                    if !sp.exec.is_null() {
                        let ps = *sp.exec.cast::<*mut c_void>();
                        if !ps.is_null() {
                            *ps.cast::<*mut c_void>().add(2)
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
                    let _ib = lcall!(
                        err,
                        leaf::preaggregate::AggInputBind::new(out0.cast(), es.cast()),
                        false
                    );
                }
                if !out1.is_null() {
                    *out1.cast::<*mut c_void>() = es;
                }
                if !out2.is_null() {
                    let pli = if !es.is_null() {
                        let ei =
                            lcall!(err, ignore => leaf::preaggregate::EsQueryCxt::new(es.cast()));
                        ei.arg2
                    } else {
                        ptr::null_mut()
                    };

                    *out2.cast::<*mut c_void>() = pli.cast();
                }
                tbl
            }
            7 => {
                let mut sm = sift_pg_base::req!(leaf::primitives::F2StoreOpen; arg0: a0.cast_mut().cast(), flag1: true);
                if sm.call(err) != SiftStatus::Ok {
                    return false;
                }
                {
                    *out0.cast::<*const c_void>() = sm.arg6.cast()
                };
                true
            }
            8 => {
                let mut a =
                    leaf::primitives::OidIsValid3013::new(13, o0, i0 + 1, a0.cast_mut().cast());
                if a.call(err) != SiftStatus::Ok {
                    return false;
                }

                *out0.cast::<c_int>() = a.index1;
                true
            }
            9 => {
                let io = lcall!(err, ignore => leaf::primitives::IsOrclause404::new(b0.cast_mut().cast()));

                *out0.cast::<bool>() = io.flag0;
                if io.flag0 {
                    *out1.cast::<*mut c_void>() = io.arg0.cast();
                    return true;
                }
                let oc = lcall!(err, leaf::preaggregate::ColOrConsts::new(2, 2, b0.cast_mut().cast()), ok => false);
                {
                    *out1.cast::<*mut c_void>() = oc.arg1.cast();
                    *out2.cast::<c_int>() = oc.index1;
                    let os = c0.cast_mut().cast::<u32>();
                    *os = oc.oid0;
                    *os.add(1) = oc.oid1;
                    *os.add(2) = oc.oid2;
                }
                true
            }
            _ => {
                let a = lcall!(
                    err,
                    leaf::preaggregate::AggStarAttrPushes::new(
                        a0.cast_mut().cast(),
                        b0.cast_mut().cast(),
                        c0.cast_mut().cast(),
                        out1.cast(),
                        out2.cast(),
                        d0 as *mut _,
                    ),
                    false
                );

                *out0.cast::<c_int>() = a.index1;
                true
            }
        }
    }
}
pub(crate) unsafe fn sift_pg_zones_or_and_ranges(
    host: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    schema: *const sift_abi::handles::SiftColSchema,
    first: *const c_int,
    estate: *mut sift_abi::PgExecutorState,
    params: *mut c_void,
    in_p: *mut c_void,
    clause: *const sift_abi::PgNode,
    z_out: *mut c_void,
    set_out: *mut c_void,
    has_or_out: &mut bool,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        *has_or_out = false;
        let io = lcall!(err, ignore => leaf::primitives::IsOrclause404::new(clause.cast_mut()));
        if io.flag0 {
            let mut has_or = false;
            let st = sift_pg_f2_scope::scope::unnest::where_eval::sift_rs_agg_or_zone_test(
                sift_pg_f2_scope::scope::unnest::where_eval::SiftRsAggOrZoneTestArgs {
                    host,
                    store,
                    schema: schema.cast(),
                    first,
                    estate,
                    or_expr: clause.cast(),
                    out: z_out.cast(),
                    ok_out: &mut has_or,
                    err,
                },
            );
            if st != SiftStatus::Ok {
                return false;
            }
            *has_or_out = has_or;
        }
        let mut ro = leaf::preaggregate::AggRangesOf::new(
            clause.cast_mut().cast(),
            params.cast(),
            in_p.cast(),
            set_out.cast(),
        );
        ro.call(err) == SiftStatus::Ok && ro.flag0
    }
}
pub(crate) unsafe fn sift_pg_card_op(
    op: c_int,
    rel: *mut HostRel,
    a0: *mut c_void,
    b0: *mut c_void,
    u0: u32,
    c0: *mut c_void,
    d0: *mut c_void,
    n: c_int,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        match op {
            0 => {
                let mut a =
                    leaf::preaggregate::F2StorePartPhys::new(rel.cast(), a0.cast(), b0.cast());
                if a.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                a.arg0.cast()
            }
            1 => {
                let mut lg =
                    leaf::preaggregate::LazyGranuleOpenDesc::new(u0, rel.cast(), a0, b0.cast());
                if lg.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let hdr = lg.arg1;
                let cols: *const u16 = c0.cast();
                let out: *mut bool = d0.cast();
                for i in 0..n as usize {
                    let mut ov =
                        leaf::preaggregate::Chunks::new(i32::from(*cols.add(i)), hdr.cast());

                    ov.call(err);

                    *out.add(i) = ov.flag0;
                }
                (1usize as *mut u8).cast()
            }
            2 => {
                if u0 != 0 {
                    let a = lcall!(
                        err,
                        leaf::preaggregate::PlanCacheGetPlan {
                            arg0: rel.cast(),
                            ..Default::default()
                        },
                        ptr::null_mut()
                    );
                    a.arg0.cast()
                } else {
                    let a = lcall!(
                        err,
                        leaf::preaggregate::PlanCacheGet {
                            arg0: rel.cast(),
                            arg1: a0.cast(),
                            ..Default::default()
                        },
                        ptr::null_mut()
                    );
                    a.arg0.cast()
                }
            }
            3 => {
                let mut a =
                    leaf::preaggregate::PlanTailStats::new(rel.cast(), a0.cast(), b0.cast());
                if a.call(err) == SiftStatus::Ok && a.flag0 {
                    (1usize as *mut u8).cast()
                } else {
                    ptr::null_mut()
                }
            }
            4 => {
                if {
                    let mut built = false;
                    leaf::preaggregate::plan_card_built(a0, u0, &mut built, err) == SiftStatus::Ok
                        && built
                } {
                    (1usize as *mut u8).cast()
                } else {
                    ptr::null_mut()
                }
            }
            5 => {
                let mut card = a0;
                if leaf::preaggregate::plan_card_get(&mut card, err).is_ok() {
                    card
                } else {
                    ptr::null_mut()
                }
            }
            6 => {
                let _a = lcall!(err, ignore => leaf::preaggregate::PlanCardPut::new(
                    u0,
                    n,
                    a0.cast(),
                    b0.cast(),
                    c0.cast(),
                    d0.cast(),
                ));
                ptr::null_mut()
            }
            7 => {
                let (st, a) =
                    sift_pg_base::req!(leaf::primitives::CacheCreateContextIn; arg1: a0.cast())
                        .with_status(err);
                if st == SiftStatus::Ok {
                    a.arg0.cast()
                } else {
                    ptr::null_mut()
                }
            }
            8 => {
                let _a = lcall!(err, ignore => leaf::preaggregate::PartSetReadPage::new(a0.cast(), c0.cast()));
                ptr::null_mut()
            }
            _ => {
                let a = lcall!(err, ignore => leaf::primitives::Catalog230::default());

                *a0.cast::<u64>() = a.value0;
                *b0.cast::<u32>() = a.oid0;
                *c0.cast::<u64>() = a.value4;

                ptr::null_mut()
            }
        }
    }
}
pub(crate) unsafe fn sift_pg_src_store_op(
    op: c_int,
    a0: *mut c_void,
    flag: bool,
    b0: *mut c_void,
    g: u32,
    n: u32,
    sink: *const c_void,
    sink_arg: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        match op {
            0..=5 => {
                let mut result = a0;
                let mut found = flag;
                let status = match op {
                    0 => leaf::preaggregate::f2_store_scan_open(&mut result, err),
                    1 => leaf::preaggregate::f2_store_scan_next_run(&mut result, flag, err),
                    2 => leaf::preaggregate::f2_store_part_next(a0, b0, &mut found, err),
                    3 => leaf::preaggregate::f2_store_scan_morsel_begin(a0, b0.cast(), err),
                    4 => leaf::preaggregate::f2_store_scan_morsel(
                        a0,
                        b0,
                        sink.cast_mut().cast(),
                        sink_arg,
                        g,
                        n,
                        err,
                    ),
                    _ => leaf::preaggregate::f2_store_scan_close(a0, err),
                };
                if !status.is_ok() {
                    return ptr::null_mut();
                }
                if op == 2 {
                    (usize::from(found) as *mut u8).cast()
                } else {
                    result
                }
            }
            6 => {
                let a = lcall!(
                    err,
                    leaf::custom_scan::TableSlotCreate::new(a0.cast()),
                    ptr::null_mut()
                );
                a.arg0.cast()
            }
            7 => {
                let _a = lcall!(err, ignore => leaf::custom_scan::ExecDropSingleTupleTableSlot::new(a0.cast()));
                ptr::null_mut()
            }
            8 => {
                let _a = lcall!(err, ignore => leaf::primitives::Ereport {
                    arg0: a0.cast(),
                    ..Default::default()
                });
                ptr::null_mut()
            }
            9 => {
                if leaf::preaggregate::struct_epoch_hold(a0.cast(), sink_arg.cast(), err)
                    != SiftStatus::Ok
                {
                    return ptr::null_mut();
                }
                let ei =
                    lcall!(err, ignore => leaf::preaggregate::EsQueryCxt::new(sink_arg.cast()));
                let mut is = sift_pg_base::req!(leaf::custom_scan::IndexBeginscan; arg0: b0.cast(), arg1: a0.cast(), arg2: (ei.arg1).cast());
                if is.call(err) != SiftStatus::Ok {
                    return ptr::null_mut();
                }
                let scan = is.arg0;
                let _rs = lcall!(err, ignore => leaf::preaggregate::IndexRescan::new(scan.cast()));
                let _pp = lcall!(err, ignore => leaf::custom_scan::F2ScanSetScopeRouter::new(
                    scan.cast(),
                    ptr::null_mut::<u8>().cast(),
                    sink.cast_mut().cast(),
                ));
                let _es = lcall!(err, ignore => leaf::custom_scan::IndexEndscan::new(scan.cast()));
                ptr::null_mut()
            }
            10 => {
                let a = lcall!(
                    err,
                    leaf::preaggregate::AggVexprFilter::new(
                        a0.cast(),
                        b0.cast(),
                        sink.cast_mut().cast(),
                        sink_arg.cast(),
                    ),
                    ptr::null_mut()
                );
                core::ptr::with_exposed_provenance_mut(a.value0 as usize)
            }
            11 => {
                let mut a = leaf::preaggregate::EsQueryCxt::new(a0.cast());
                if a.call(err) == SiftStatus::Ok {
                    *b0.cast::<*mut c_void>() = a.arg0.cast();
                    *sink_arg.cast::<*mut c_void>() = a.arg1.cast();
                }
                ptr::null_mut()
            }
            _ => {
                let mut a = leaf::preaggregate::F2TidSet::default();
                let args = sink.cast::<*const c_void>();
                a.value0 = *sink.cast::<u64>();
                a.arg0 = a0.cast();
                a.arg1 = b0.cast();
                a.arg2 = sink_arg.cast();
                if a.call(err) != SiftStatus::Ok || !a.flag0 {
                    return ptr::null_mut();
                }
                let (atts, vals, nulls) = (
                    (*args.add(1)).cast::<i16>(),
                    (*args.add(2)).cast_mut().cast::<usize>(),
                    (*args.add(3)).cast_mut().cast::<bool>(),
                );
                for i in 0..n as usize {
                    let ga = lcall!(
                        err,
                        leaf::custom_scan::SlotGetattr::new(
                            i32::from(*atts.add(i)),
                            sink_arg.cast(),
                        ),
                        ptr::null_mut()
                    );
                    {
                        *vals.add(i) = ga.value0 as usize;
                        *nulls.add(i) = ga.flag0;
                    }
                }
                (1usize as *mut u8).cast()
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
    let mut matched = false;
    let status = unsafe {
        match op {
            0 => leaf::preaggregate::tourn_run(a0, b0.cast_mut(), c0, err),
            1 => {
                leaf::preaggregate::part_has_col_delta(a0.cast(), b0.cast_mut(), &mut matched, err)
            }
            2 => leaf::preaggregate::part_tail_read(a0.cast(), b0.cast_mut(), c0, err),
            4 => leaf::preaggregate::tourn_page_frontier(a0, i0 as u32, err),
            3 => {
                let fields = a0.cast::<*mut c_void>();
                leaf::primitives::tuple_desc_attr_42_1(
                    *fields.add(2).cast(),
                    *fields.add(7).cast(),
                    i0,
                    &mut matched,
                    err,
                )
            }
            5 => {
                let values = b0.cast::<u32>();
                let keys = c0.cast::<*mut c_void>();
                leaf::preaggregate::tourn_push(
                    a0,
                    *keys,
                    *keys.add(1),
                    *values,
                    *values.add(1),
                    *values.add(2),
                    i0,
                    &mut matched,
                    err,
                )
            }
            _ => leaf::preaggregate::tourn_offer(a0, b0.cast_mut(), &mut matched, err),
        }
    };
    status.is_ok() && (matches!(op, 0 | 2 | 4) || matched)
}
pub(crate) fn sift_pg_topn_phase_and_cap(which: c_int) -> u32 {
    if which == 0 || which == 4 {
        let mut cap = 6;
        unsafe {
            if which == 0 {
                leaf::primitives::phase_inputs(&mut cap, ptr::null_mut())
            } else {
                leaf::primitives::value(&mut cap, ptr::null_mut())
            }
        };
        return cap;
    }
    if (1..=3).contains(&which) {
        let mut a = leaf::primitives::LeafAPhaseVisit::default();
        a.index0 = 64 + which; // 65..67 in unified phase_visit table
        unsafe { a.call(ptr::null_mut()) };
    }
    0
}
