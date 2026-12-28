use crate::proj::sort_exec::CSiftAggSortStats;
use crate::proj::sort_open::exec_node::CProjSortBody;
use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_abi::pg::{INT8OID, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{
    node_view, pg_list_len, pg_list_nth, pg_list_nth_int, pg_mcxt_switch,
};
pub(crate) unsafe fn sift_pg_ps_body(node: *mut sift_abi::PgNode) -> *mut CProjSortBody {
    let a = unsafe { leaf::custom_scan::CustomPrivate::new(node.cast()).query() };
    a.arg8.cast()
}
pub(crate) unsafe fn sift_pg_ps_pack_ints(
    vals: *const c_int,
    n: c_int,
    keys: *mut c_void,
    proj: *const c_char,
    lim: *mut c_void,
    off: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    unsafe {
        let mut ints: *mut c_void = ptr::null_mut();
        for i in 0..n as usize {
            let mut ap = leaf::primitives::LappendInt::new({ *vals.add(i) }, ints.cast());
            if { ap.call(err) } != SiftStatus::Ok {
                return ptr::null_mut();
            }
            ints = ap.arg0.cast();
        }
        let mut ms = leaf::primitives::MakeString::new(true, proj.cast_mut().cast());
        if { ms.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        let mut m5 = leaf::primitives::ListMake1 {
            index0: 5,
            arg0: ints.cast(),
            arg1: keys,
            arg2: (ms.arg0).cast(),
            arg3: lim,
            arg4: off,
        };
        if { m5.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        m5.arg0.cast()
    }
}
pub(crate) unsafe fn sift_pg_ps_key_init(
    k: *const c_void,
    econtext: *mut sift_abi::PgExprContext,
    sk: *mut c_void,
    null_arg: *mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let a_list = { pg_list_nth(k.cast(), 0) };
        let arg = { pg_list_nth(k.cast(), 1) };
        let nu = { node_view(arg.cast(), false) };
        let mut is_null = false;
        let v = if nu.kind == 2 {
            nu.value
        } else if econtext.is_null() {
            let mut et = leaf::primitives::ExprType::new(3, arg.cast());
            if { et.call(err) } != SiftStatus::Ok {
                return;
            }
            let mut ph_ok = false;
            let (st, val) = {
                sift_pg_f2_storage::storage::leaf::pg_placeholder_datum(
                    et.oid0, false, &mut ph_ok, err,
                )
            };
            if st != SiftStatus::Ok {
                return;
            }
            val
        } else {
            let mut ie = sift_pg_base::req!(leaf::custom_scan::ExecInitExpr; arg0: arg.cast());
            if { ie.call(err) } != SiftStatus::Ok {
                return;
            }
            let mut ev =
                leaf::custom_scan::ExecEvalExprSwitchContext::new(ie.arg0.cast(), econtext.cast());
            if { ev.call(err) } != SiftStatus::Ok {
                return;
            }
            is_null = ev.flag0;
            ev.value0
        };
        if !null_arg.is_null() {
            {
                *null_arg |= is_null
            };
        }
        let mut ki = leaf::custom_scan::ScanKeyEntryInitialize {
            oid1: { pg_list_nth_int(a_list.cast(), 2) } as u32,
            oid2: { pg_list_nth_int(a_list.cast(), 3) } as u32,
            oid3: { pg_list_nth_int(a_list.cast(), 5) } as u32,
            arg0: sk.cast(),
            index0: { pg_list_nth_int(a_list.cast(), 4) },
            index1: { pg_list_nth_int(a_list.cast(), 0) },
            index2: { pg_list_nth_int(a_list.cast(), 1) },
            value0: v,
        };
        {
            ki.call(err)
        };
    }
}
pub(crate) unsafe fn sift_pg_ps_shape<T>(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    rte: *mut sift_abi::PgNode,
    o: *mut T,
) {
    #[repr(C)]
    struct ShapeOut {
        base_ok: bool,
        has_pkeys: bool,
        pkeys_eq_sort: bool,
        has_limit: bool,
        has_offset: bool,
        limit_opt_count: bool,
        _pad0: [u8; 2],
        limit_count: *mut c_void,
        limit_offset: *mut c_void,
        query_pathkeys: *mut c_void,
        baserestrictinfo: *mut c_void,
        rte_relid: u32,
        _pad1: u32,
        rows: f64,
        tuples: f64,
        allvisfrac: f64,
        cpu_op_cost: f64,
        cpu_tup_cost: f64,
        pages: u32,
        proj_max_cols: u32,
        tablespace: u32,
        relid: c_int,
    }
    let a = unsafe { leaf::custom_scan::LimitOr::new(root.cast(), rel.cast(), rte.cast()).query() };
    let cpu_tup = unsafe { *(a.value0 as usize as *const f64) };
    unsafe {
        *o.cast::<ShapeOut>() = ShapeOut {
            base_ok: a.oid4 != 0,
            has_pkeys: a.flag0,
            pkeys_eq_sort: a.flag1,
            has_limit: a.flag2,
            has_offset: a.flag3,
            limit_opt_count: a.flag4,
            _pad0: [0; 2],
            limit_count: a.arg0.cast(),
            limit_offset: a.arg1,
            query_pathkeys: a.arg2,
            baserestrictinfo: a.arg3.cast(),
            rte_relid: a.oid0,
            _pad1: 0,
            rows: a.cost0,
            tuples: a.cost1,
            allvisfrac: a.cost2,
            cpu_op_cost: a.cost3,
            cpu_tup_cost: cpu_tup,
            pages: a.oid1,
            proj_max_cols: a.oid2,
            tablespace: a.oid3,
            relid: a.index0,
        };
    }
}
pub(crate) struct SiftPgPsOrderKeyArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8> {
    pub(crate) root: *mut sift_abi::HostPlannerInfo,
    pub(crate) rel: *mut HostRel,
    pub(crate) heap: *mut HostRel,
    pub(crate) pk: *const c_void,
    pub(crate) att_out: &'a0 mut i16,
    pub(crate) type_out: &'a1 mut u32,
    pub(crate) coll_out: &'a2 mut u32,
    pub(crate) sortop_out: &'a3 mut u32,
    pub(crate) desc_out: &'a4 mut bool,
    pub(crate) nf_out: &'a5 mut bool,
    pub(crate) nn_out: &'a6 mut bool,
    pub(crate) opf_ok_out: &'a7 mut bool,
    pub(crate) err: &'a8 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_ps_order_key(
    SiftPgPsOrderKeyArgs {
        root,
        rel,
        heap,
        pk,
        att_out,
        type_out,
        coll_out,
        sortop_out,
        desc_out,
        nf_out,
        nn_out,
        opf_ok_out,
        err,
    }: SiftPgPsOrderKeyArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> bool {
    unsafe {
        let mut a =
            leaf::custom_scan::PathkeySortop::new(1, root.cast(), rel.cast(), pk.cast_mut().cast());
        if { a.call(err) } != SiftStatus::Ok || !a.flag0 {
            return false;
        }
        let (coll, sortop, opfam, relid, desc, nf) =
            (a.oid0, a.oid1, a.oid2, a.index0, a.flag1, a.flag2);
        let nu = { node_view(a.arg0.cast(), true) };
        if nu.kind != 1 || nu.varno != relid || nu.levels_up != 0 || nu.attno <= 0 {
            return false;
        }
        let vatt = nu.attno;
        let vty = nu.type_id;
        let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
        if { rm.call(err) } != SiftStatus::Ok {
            return false;
        }
        let mut at = leaf::primitives::TupleDescAttr::new(9, vatt, rm.arg1.cast());
        if { at.call(err) } != SiftStatus::Ok {
            return false;
        }
        let mut bf = leaf::primitives::DefaultBtreeOpfamily::new(7, vty, true);
        if { bf.call(err) } != SiftStatus::Ok {
            return false;
        }
        *att_out = vatt as i16;
        *type_out = vty;
        *coll_out = coll;
        *sortop_out = sortop;
        *desc_out = desc;
        *nf_out = nf;
        *nn_out = at.flag1;
        *opf_ok_out = opfam == bf.oid0;
        true
    }
}
pub(crate) struct SiftPgPsPlanOpArgs<'a0> {
    pub(crate) op: c_int,
    pub(crate) a0: *mut c_void,
    pub(crate) b0: *mut c_void,
    pub(crate) c0: *mut c_void,
    pub(crate) d0: *mut c_void,
    pub(crate) f0: *mut f64,
    pub(crate) f1: *mut f64,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_pg_ps_plan_op(
    SiftPgPsPlanOpArgs {
        op,
        a0,
        b0,
        c0,
        d0,
        f0,
        f1,
        err,
    }: SiftPgPsPlanOpArgs<'_>,
) -> bool {
    unsafe {
        match op {
            0 => {
                let pred = if !a0.is_null() {
                    let mut a = leaf::primitives::Catalog::default();
                    a.arg0 = a0.cast();
                    if { a.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    a.arg1.cast()
                } else if !b0.is_null() {
                    let mut a = leaf::custom_scan::PlannerRtFetch::default();
                    a.oid0 = 7;
                    a.flag0 = true;
                    a.arg2 = b0;
                    if { a.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    a.arg0
                } else {
                    ptr::null_mut()
                };
                if pred.is_null() {
                    return false;
                }
                let mut rc = leaf::custom_scan::ContainVolatileFunctions::new(c0);
                if { rc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let mut imp =
                    leaf::primitives::PredicateImpliedBy::new(true, rc.arg0.cast(), pred.cast());
                imp.call(err) == SiftStatus::Ok && imp.flag0
            }
            1 => {
                let mut a =
                    leaf::custom_scan::ClauselistSelectivity::new(a0.cast(), b0.cast(), c0.cast());
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *f0 = a.cost0
                };
                true
            }
            2 => {
                let mut sh = leaf::custom_scan::PlannerRtFetch::new(7, a0, b0.cast());
                if { sh.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let heap_oid = sh.oid0;
                let relid = sh.index0 as u32;
                let mut need: *mut c_void = ptr::null_mut();
                let mut pv =
                    leaf::primitives::PullVarattnos::new(relid, need.cast(), sh.arg2.cast());
                if { pv.call(err) } != SiftStatus::Ok {
                    return false;
                }
                need = pv.arg0.cast();
                let nri = { sift_pg_f2_storage::storage::leaf::pg_list_len(sh.arg3.cast()) };
                for i in 0..nri {
                    let mut rc = leaf::custom_scan::ContainVolatileFunctions::new({
                        pg_list_nth(sh.arg3.cast(), i)
                    });
                    if { rc.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    let mut pv2 =
                        leaf::primitives::PullVarattnos::new(relid, need.cast(), rc.arg0.cast());
                    if { pv2.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    need = pv2.arg0.cast();
                }
                {
                    *c0.cast::<*mut c_void>() = need;
                    *d0.cast::<u32>() = heap_oid;
                }
                true
            }
            3 => {
                let mut a = sift_pg_base::req!(leaf::primitives::MakeConst; oid1: INT8OID, index0: -1, index1: 8, flag1: true);
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *c0.cast::<*mut c_void>() = a.arg0.cast()
                };
                true
            }
            4 => {
                let mut a = leaf::custom_scan::Min::new(a0.cast(), b0.cast(), c0.cast(), *f0);
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *f0 = a.cost0;
                    *f1 = a.cost1;
                }
                true
            }
            5 => {
                let mut a = leaf::custom_scan::MakeNode::new(a0.cast(), b0.cast(), c0.cast());
                {
                    let ds = d0.cast::<f64>();
                    a.cost0 = *ds;
                    a.cost1 = *ds.add(1);
                    a.cost2 = *ds.add(2);
                }
                a.call(err) == SiftStatus::Ok
            }
            6 => {
                let (st, r) =
                    { leaf::custom_scan::ContainVolatileFunctions::new(a0).with_status(err) };
                super::store_expression_result(st, b0, r.arg0, r.flag0)
            }
            7 => {
                let (st, et) = { leaf::primitives::ExprType::new(3, a0.cast()).with_status(err) };
                if st != SiftStatus::Ok {
                    return false;
                }
                let t = et.oid0;
                let ints = c0.cast::<c_int>();
                let mut pok = true;
                if { *ints } != 0 {
                    let (st, _) = {
                        sift_pg_f2_storage::storage::leaf::pg_placeholder_datum(
                            t, false, &mut pok, err,
                        )
                    };
                    if st != SiftStatus::Ok {
                        return false;
                    }
                }
                {
                    *ints.add(1) = t as c_int
                };
                pok
            }
            8 => {
                let mut a = leaf::primitives::OpStrategies::default();
                let ints = c0.cast::<c_int>();
                let opno = { *ints } as u32;
                a.oid1 = opno;
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let lst = a.arg0;
                let len = { pg_list_len(lst.cast()) };
                let mut strat = 0i32;
                for i in 0..len {
                    let s = { pg_list_nth_int(lst.cast(), i) };
                    if (1..=5).contains(&s) {
                        strat = s;
                        break;
                    }
                }
                if strat == 0 {
                    return false;
                }
                let mut oc = leaf::primitives::GetOpcode::new(9, opno);
                if { oc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *ints.add(1) = strat;
                    *ints.add(2) = oc.oid0 as c_int;
                }
                true
            }
            9 => {
                let ints = c0.cast::<c_int>();
                let arg = if !b0.is_null() {
                    b0.cast()
                } else if { *ints.add(4) } == 0 {
                    let mut bc = leaf::primitives::MakeBoolConst::new(true);
                    if { bc.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    bc.arg0
                } else {
                    let mut nc = leaf::primitives::MakeNullConst::new({ *ints.add(2) } as u32);
                    if { nc.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    nc.arg0.cast()
                };
                let mut m6 = sift_pg_base::req!(leaf::primitives::LappendInt1014; index0: 0);
                {
                    m6.index0 = *ints;
                    m6.index1 = *ints.add(1);
                    m6.index2 = *ints.add(2);
                    m6.index3 = *ints.add(3);
                    m6.number0 = i64::from(*ints.add(4));
                    m6.number1 = i64::from(*ints.add(5));
                }
                if { m6.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let mut m2 = leaf::primitives::ListMake1::new(2, (m6.arg0).cast(), arg.cast());
                if { m2.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *d0.cast::<*mut c_void>() = m2.arg0.cast()
                };
                true
            }
            _ => {
                let mut a = leaf::primitives::GetAtttype::new(7, { *a0.cast::<u32>() }, {
                    *c0.cast::<c_int>()
                });
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                {
                    *b0.cast::<u32>() = a.oid0
                };
                true
            }
        }
    }
}
unsafe extern "C" {
    fn sift_f2agg_projection_qual(
        node: *mut sift_abi::PgCustomScanState,
        vet: *mut sift_abi::HostSlot,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
unsafe fn ps_eval_qual(
    node: *mut sift_abi::PgNode,
    b: *mut CProjSortBody,
    err: &mut SiftErrBuf,
) -> bool {
    let mut kept = false;
    unsafe {
        sift_f2agg_projection_qual(node.cast(), (*b).vet_slot.cast(), &mut kept, err)
            == SiftStatus::Ok
            && kept
    }
}
pub(crate) unsafe fn sift_pg_ps_exec_op(
    op: c_int,
    node: *mut sift_abi::PgNode,
    b: *mut CProjSortBody,
    a0: *mut c_void,
    u0: u64,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let mut ni = leaf::custom_scan::CustomPrivate::new(node.cast());
        {
            ni.call(err)
        };
        let (cpriv, sc_slot, snap, heap, ec, per_tup, qcx) = (
            ni.arg0, ni.arg1, ni.arg2, ni.arg3, ni.arg4, ni.arg5, ni.arg6,
        );
        let br = { &mut *b };
        match op {
            0 => {
                {
                    *a0.cast::<*mut c_void>() = cpriv
                };
                true
            }
            1 => {
                let mut a = leaf::custom_scan::AggVetFetchTid::new(
                    br.fetch.cast(),
                    snap.cast(),
                    a0.cast(),
                    u0,
                );
                a.call(err) == SiftStatus::Ok && a.flag0
            }
            2 => {
                if sc_slot != a0.cast() {
                    let mut a = leaf::custom_scan::ExecCopySlot::default();
                    a.arg0 = sc_slot.cast();
                    a.arg1 = a0.cast();
                    return a.call(err) == SiftStatus::Ok;
                }
                true
            }
            3 => ps_eval_qual(node, b, err),
            4 => {
                let mut a = leaf::custom_scan::TableBeginscan::new(heap.cast(), snap.cast());
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let scan = a.arg0;
                let sp = { &*br.spec };
                if sp.norder == 0 {
                    br.rel_scan = scan.cast();
                    return true;
                }
                let mut rm = leaf::primitives::RelationGetDescr::new(heap);
                if { rm.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let td = rm.arg1;
                let old = { pg_mcxt_switch(br.cx) };
                let mut ts = leaf::custom_scan::TuplesortBeginHeap::new(
                    sp.norder,
                    td.cast(),
                    sp.heap_att.as_ptr().cast_mut().cast(),
                    sp.sortop.as_ptr().cast_mut().cast(),
                    sp.collid.as_ptr().cast_mut().cast(),
                    sp.nulls_first.as_ptr().cast_mut().cast(),
                );
                let st1 = { ts.call(err) };
                br.sort = ts.arg0.cast();
                let mut sl = leaf::custom_scan::MakeSingleTupleTableSlot {
                    flag0: true,
                    arg0: td.cast(),
                };
                let st2 = if st1 == SiftStatus::Ok {
                    sl.call(err)
                } else {
                    st1
                };
                br.sort_slot = sl.arg0.cast();
                {
                    pg_mcxt_switch(old)
                };
                if st2 != SiftStatus::Ok {
                    return false;
                }
                if sp.limit > 0 {
                    let mut sb = leaf::custom_scan::TuplesortSetBound::new(
                        br.sort.cast(),
                        i64::from(sp.limit),
                    );
                    if { sb.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                }
                loop {
                    let mut gn = leaf::custom_scan::TableScanGetnextslot::new(
                        scan.cast(),
                        br.vet_slot.cast(),
                    );
                    if { gn.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    if !gn.flag0 {
                        break;
                    }
                    let mut cfi = leaf::primitives::CheckForInterrupts::default();
                    if { cfi.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                    if ps_eval_qual(node, b, err) {
                        let mut pt = leaf::custom_scan::TuplesortPuttupleslot::new(
                            br.sort.cast(),
                            br.vet_slot.cast(),
                        );
                        if { pt.call(err) } != SiftStatus::Ok {
                            return false;
                        }
                    }
                }
                let mut es = leaf::custom_scan::TableEndscan::new(scan.cast());
                let _ = { es.call(err) };
                let mut pf = leaf::custom_scan::TuplesortPerformsort::new(br.sort.cast());
                pf.call(err) == SiftStatus::Ok
            }
            5 => {
                let mut a = leaf::custom_scan::AggSourceEnter::new(
                    if !br.index.is_null() {
                        br.index.cast()
                    } else {
                        heap.cast()
                    },
                    snap.cast(),
                    br.index.is_null(),
                );
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let mut mc = leaf::primitives::MemAllocsetCreate::new(
                    qcx.cast(),
                    (c"sift proj sort scan".as_ptr().cast_mut()).cast(),
                );
                if { mc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                br.cx = mc.arg0.cast();
                {
                    *a0.cast::<*mut c_void>() = ec.cast()
                };
                true
            }
            6 => {
                let mut a = leaf::custom_scan::TableSlotCreate::new(heap.cast());
                if { a.call(err) } != SiftStatus::Ok {
                    return false;
                }
                br.vet_slot = a.arg0.cast();
                let mut ft = leaf::custom_scan::TableIndexFetchBegin::new(heap.cast());
                if { ft.call(err) } != SiftStatus::Ok {
                    return false;
                }
                br.fetch = ft.arg0.cast();
                {
                    let p = a0.cast::<*mut c_void>();
                    *p = heap.cast();
                    *p.add(1) = snap.cast();
                }
                true
            }
            7 => {
                for (sub, p) in [
                    (13, br.sort),
                    (2, br.rel_scan),
                    (4, br.fetch),
                    (16, br.vet_slot),
                    (16, br.sort_slot),
                ] {
                    if !p.is_null() {
                        {
                            match sub {
                                2 => leaf::custom_scan::table_endscan(p, err),
                                4 => leaf::custom_scan::table_index_fetch_end(p, err),
                                13 => leaf::custom_scan::tuplesort_end(p.cast(), err),
                                _ => leaf::custom_scan::exec_drop_single_tuple_table_slot(
                                    p.cast(),
                                    err,
                                ),
                            }
                        };
                    }
                }
                if br.vmbuf != INVALID_BUFFER {
                    let _ = { leaf::custom_scan::BufferIsValid::new(br.vmbuf).with_status(err) };
                }
                {
                    let start = offset_of!(CProjSortBody, sort);
                    let end = offset_of!(CProjSortBody, began);
                    ptr::write_bytes(b.cast::<u8>().add(start), 0, end - start);
                }
                br.vmbuf = INVALID_BUFFER;
                true
            }
            8 => {
                if u0 != 0 {
                    let mut a = leaf::custom_scan::ExecClearTuple::default();
                    a.arg0 = sc_slot;
                    {
                        a.call(err)
                    };
                }
                {
                    let p = a0.cast::<*mut c_void>();
                    *p = sc_slot.cast();
                    *p.add(1) = snap.cast();
                    *p.add(2) = heap.cast();
                    *p.add(3) = per_tup.cast();
                }
                true
            }
            9 | 10 => {
                let mut found = false;
                let status = {
                    if op == 9 {
                        leaf::custom_scan::table_scan_getnextslot(
                            br.rel_scan,
                            br.vet_slot.cast(),
                            &mut found,
                            err,
                        )
                    } else {
                        leaf::custom_scan::tuplesort_gettupleslot(
                            br.sort.cast(),
                            br.sort_slot.cast(),
                            &mut found,
                            err,
                        )
                    }
                };
                status.is_ok() && found
            }
            11 => leaf::custom_scan::cscan_rescan(node.cast(), err).is_ok(),
            _ => {
                let (es, pname, st) = {
                    (
                        *a0.cast::<*mut c_void>(),
                        *a0.cast::<*const c_char>().add(1),
                        &*(u0 as usize as *const CSiftAggSortStats),
                    )
                };
                let mut an = leaf::custom_scan::Analyze::new(es.cast());
                {
                    an.call(err)
                };
                let analyze = an.flag0;
                if !br.derived.is_null() {
                    let mut ex = leaf::custom_scan::AggProjAmExplain::new(
                        if analyze { st.nparts } else { -1 },
                        br.derived.cast(),
                        es.cast(),
                    );
                    {
                        ex.call(err)
                    };
                }
                {
                    leaf::custom_scan::explain_property_text(
                        es,
                        c"Projection".as_ptr().cast_mut().cast(),
                        pname.cast_mut().cast(),
                        err,
                    )
                };
                let sp = { &*br.spec };
                if sp.ios {
                    let mut eb = leaf::custom_scan::ExplainPropertyBool::new(
                        true,
                        es.cast(),
                        (c"Index Only".as_ptr().cast_mut()).cast(),
                    );
                    {
                        eb.call(err)
                    };
                }
                if analyze && br.began {
                    let src = if !br.scan.is_null() {
                        c"Ordered projection"
                    } else if sp.limit == 0 {
                        c"None"
                    } else {
                        c"Base relation with bounded sort"
                    };
                    {
                        leaf::custom_scan::explain_property_text(
                            es,
                            c"Source".as_ptr().cast_mut().cast(),
                            src.as_ptr().cast_mut().cast(),
                            err,
                        )
                    };
                    if sp.ios && !br.scan.is_null() {
                        let mut ei = leaf::custom_scan::ExplainPropertyInteger::new(
                            br.nfetch,
                            es.cast(),
                            (c"Heap Fetches".as_ptr().cast_mut()).cast(),
                        );
                        {
                            ei.call(err)
                        };
                    }
                    let rows = [
                        (c"Projection Parts Sought", i64::from(st.nseeked)),
                        (
                            c"Projection Granules Skipped",
                            i64::from(st.granules_skipped),
                        ),
                        (c"Projection Granules Read", i64::from(st.granules_read)),
                        (c"Base Parts Read", i64::from(st.nbase)),
                        (c"Base Rows Read", st.nrest_rows),
                    ];
                    for (k, v) in rows {
                        let mut ei = leaf::custom_scan::ExplainPropertyInteger::new(
                            v,
                            es.cast(),
                            k.as_ptr().cast_mut().cast(),
                        );
                        {
                            ei.call(err)
                        };
                    }
                }
                true
            }
        }
    }
}
