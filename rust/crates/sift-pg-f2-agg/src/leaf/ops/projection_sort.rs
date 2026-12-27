use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;
use sift_pg_f2_storage::storage::leaf_bridge::node_view;

use sift_abi::pg::{INT8OID, INVALID_BUFFER};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::proj::sort_exec::CSiftAggSortStats;
use crate::proj::sort_open::exec_node::CProjSortBody;
use sift_pg_f2_storage::storage::leaf_bridge::{
    A_LIST_OP, A_REL_META, A_TYPE_OP, F2AggLeafArgs, call_a, call_c, pg_list_len, pg_list_nth,
    pg_list_nth_int, pg_mcxt_switch,
};

pub(crate) unsafe fn sift_pg_ps_body(node: *mut c_void) -> *mut CProjSortBody {
    let a = unsafe { leaf::custom_scan_pg::CustomPrivate::new(node).query() };
    a.arg8.cast()
}

pub(crate) unsafe fn sift_pg_ps_pack_ints(
    vals: *const c_int,
    n: c_int,
    keys: *mut c_void,
    proj: *const c_char,
    lim: *mut c_void,
    off: *mut c_void,
    err: *mut SiftErrBuf,
) -> *mut c_void {
    let mut ints: *mut c_void = ptr::null_mut();
    for i in 0..n as usize {
        let mut ap = leaf::primitives_pg::LappendInt::new(unsafe { *vals.add(i) }, ints.cast());
        if unsafe { ap.call(err) } != SiftStatus::Ok {
            return ptr::null_mut();
        }
        ints = ap.arg0;
    }
    let mut ms = leaf::primitives_pg::MakeString::new(true, proj.cast_mut().cast());
    if unsafe { ms.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    let mut m5 = leaf::primitives_pg::ListMake1 {
        index0: 5,
        arg0: ints.cast(),
        arg1: keys.cast(),
        arg2: (ms.arg0).cast(),
        arg3: lim.cast(),
        arg4: off.cast(),
    };
    if unsafe { m5.call(err) } != SiftStatus::Ok {
        return ptr::null_mut();
    }
    m5.arg0
}

pub(crate) unsafe fn sift_pg_ps_key_init(
    k: *const c_void,
    econtext: *mut c_void,
    sk: *mut c_void,
    null_arg: *mut bool,
    err: *mut SiftErrBuf,
) {
    let a_list = unsafe { pg_list_nth(k, 0) };
    let arg = unsafe { pg_list_nth(k, 1) };
    let nu = unsafe { node_view(arg, false) };
    let mut is_null = false;
    let v = if nu.kind == 2 {
        nu.value
    } else if econtext.is_null() {
        let mut et = leaf::primitives_pg::ExprType::new(3, arg.cast());
        if unsafe { et.call(err) } != SiftStatus::Ok {
            return;
        }
        let mut ph_ok = false;
        let (st, val) = unsafe {
            sift_pg_f2_storage::storage::leaf_bridge::pg_placeholder_datum(
                et.oid0, false, &mut ph_ok, err,
            )
        };
        if st != SiftStatus::Ok {
            return;
        }
        val
    } else {
        let mut ie = leaf::custom_scan_pg::ExecInitExpr {
            arg0: arg.cast(),
            ..Default::default()
        };
        if unsafe { ie.call(err) } != SiftStatus::Ok {
            return;
        }
        let mut ev =
            leaf::custom_scan_pg::ExecEvalExprSwitchContext::new((ie.arg0).cast(), econtext.cast());
        if unsafe { ev.call(err) } != SiftStatus::Ok {
            return;
        }
        is_null = ev.flag0;
        ev.value0
    };
    if !null_arg.is_null() {
        unsafe { *null_arg |= is_null };
    }
    let mut ki = leaf::custom_scan_pg::ScanKeyEntryInitialize {
        oid1: unsafe { pg_list_nth_int(a_list, 2) } as u32,
        oid2: unsafe { pg_list_nth_int(a_list, 3) } as u32,
        oid3: unsafe { pg_list_nth_int(a_list, 5) } as u32,
        arg0: sk.cast(),
        index0: unsafe { pg_list_nth_int(a_list, 4) },
        index1: unsafe { pg_list_nth_int(a_list, 0) },
        index2: unsafe { pg_list_nth_int(a_list, 1) },
        value0: v,
    };
    unsafe { ki.call(err) };
}

pub(crate) unsafe fn sift_pg_ps_shape<T>(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    rte: *mut c_void,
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
    let a = unsafe { leaf::custom_scan_pg::LimitOr::new(root, rel.cast(), rte).query() };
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
            limit_count: a.arg0,
            limit_offset: a.arg1,
            query_pathkeys: a.arg2,
            baserestrictinfo: a.arg3,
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_ps_order_key(
    root: *mut c_void,
    rel: *mut sift_abi::HostRel,
    heap: *mut HostRel,
    pk: *const c_void,
    att_out: &mut i16,
    type_out: &mut u32,
    coll_out: &mut u32,
    sortop_out: &mut u32,
    desc_out: &mut bool,
    nf_out: &mut bool,
    nn_out: &mut bool,
    opf_ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a =
        leaf::custom_scan_pg::PathkeySortop::new(1, root.cast(), rel.cast(), pk.cast_mut().cast());
    if unsafe { a.call(err) } != SiftStatus::Ok || !a.flag0 {
        return false;
    }
    let (coll, sortop, opfam, relid, desc, nf) =
        (a.oid0, a.oid1, a.oid2, a.index0, a.flag1, a.flag2);
    let nu = unsafe { node_view(a.arg0, true) };
    if nu.kind != 1 || nu.varno != relid || nu.levels_up != 0 || nu.attno <= 0 {
        return false;
    }
    let vatt = nu.attno;
    let vty = nu.type_id;
    let mut rm = leaf::primitives_pg::RelationGetDescr::new(heap.cast());
    if unsafe { rm.call(err) } != SiftStatus::Ok {
        return false;
    }
    let mut at = leaf::primitives_pg::TupleDescAttr::new(9, vatt, (rm.arg1).cast());
    if unsafe { at.call(err) } != SiftStatus::Ok {
        return false;
    }
    let mut bf = leaf::primitives_pg::DefaultBtreeOpfamily::new(7, vty, true);
    if unsafe { bf.call(err) } != SiftStatus::Ok {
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

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_pg_ps_plan_op(
    op: c_int,
    a0: *mut c_void,
    b0: *mut c_void,
    c0: *mut c_void,
    d0: *mut c_void,
    f0: *mut f64,
    f1: *mut f64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            let pred = if !a0.is_null() {
                a.w[0] = 1;
                a.p[0] = a0;
                if unsafe { call_a(A_REL_META, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[1]
            } else if !b0.is_null() {
                a.w[0] = 7;
                a.b[0] = true;
                a.p[2] = b0;
                if unsafe { call_c(200, &mut a, err) } != SiftStatus::Ok {
                    return false;
                }
                a.p[0]
            } else {
                ptr::null_mut()
            };
            if pred.is_null() {
                return false;
            }
            let mut rc = leaf::custom_scan_pg::ContainVolatileFunctions::new(c0.cast());
            if unsafe { rc.call(err) } != SiftStatus::Ok {
                return false;
            }
            let mut imp =
                leaf::primitives_pg::PredicateImpliedBy::new(true, (rc.arg0).cast(), pred.cast());
            unsafe { imp.call(err) == SiftStatus::Ok && imp.flag0 }
        }
        1 => {
            let mut a =
                leaf::custom_scan_pg::ClauselistSelectivity::new(a0.cast(), b0.cast(), c0.cast());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *f0 = a.cost0 };
            true
        }
        2 => {
            let mut sh = leaf::custom_scan_pg::PlannerRtFetch::new(7, a0.cast(), b0.cast());
            if unsafe { sh.call(err) } != SiftStatus::Ok {
                return false;
            }
            let heap_oid = sh.oid0;
            let relid = sh.index0 as u32;
            let mut need: *mut c_void = ptr::null_mut();
            let mut pv =
                leaf::primitives_pg::PullVarattnos::new(relid, need.cast(), (sh.arg2).cast());
            if unsafe { pv.call(err) } != SiftStatus::Ok {
                return false;
            }
            need = pv.arg0;
            let nri = unsafe { sift_pg_f2_storage::storage::leaf_bridge::pg_list_len(sh.arg3) };
            for i in 0..nri {
                let mut rc = leaf::custom_scan_pg::ContainVolatileFunctions::new(
                    (unsafe { pg_list_nth(sh.arg3, i) }).cast(),
                );
                if unsafe { rc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                let mut pv2 =
                    leaf::primitives_pg::PullVarattnos::new(relid, need.cast(), (rc.arg0).cast());
                if unsafe { pv2.call(err) } != SiftStatus::Ok {
                    return false;
                }
                need = pv2.arg0;
            }
            unsafe {
                *c0.cast::<*mut c_void>() = need;
                *d0.cast::<u32>() = heap_oid;
            }
            true
        }
        3 => {
            let mut a = leaf::primitives_pg::MakeConst {
                oid1: INT8OID,
                index0: -1,
                index1: 8,
                flag1: true,
                ..Default::default()
            };
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *c0.cast::<*mut c_void>() = a.arg0 };
            true
        }
        4 => {
            let mut a =
                leaf::custom_scan_pg::Min::new(a0.cast(), b0.cast(), c0.cast(), unsafe { *f0 });
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *f0 = a.cost0;
                *f1 = a.cost1;
            }
            true
        }
        5 => {
            let mut a = leaf::custom_scan_pg::MakeNode::new(a0.cast(), b0.cast(), c0.cast());
            unsafe {
                let ds = d0.cast::<f64>();
                a.cost0 = *ds;
                a.cost1 = *ds.add(1);
                a.cost2 = *ds.add(2);
            }
            unsafe { a.call(err) == SiftStatus::Ok }
        }
        6 => {
            let (st, r) = unsafe {
                leaf::custom_scan_pg::ContainVolatileFunctions::new(a0.cast()).with_status(err)
            };
            if st == SiftStatus::Ok {
                unsafe { *b0.cast::<*mut c_void>() = r.arg0 };
            }
            st == SiftStatus::Ok && r.flag0
        }
        7 => {
            let (st, et) =
                unsafe { leaf::primitives_pg::ExprType::new(3, a0.cast()).with_status(err) };
            if st != SiftStatus::Ok {
                return false;
            }
            let t = et.oid0;
            let ints = c0.cast::<c_int>();
            let mut pok = true;
            if unsafe { *ints } != 0 {
                let (st, _) = unsafe {
                    sift_pg_f2_storage::storage::leaf_bridge::pg_placeholder_datum(
                        t, false, &mut pok, err,
                    )
                };
                if st != SiftStatus::Ok {
                    return false;
                }
            }
            unsafe { *ints.add(1) = t as c_int };
            pok
        }
        8 => {
            let ints = c0.cast::<c_int>();
            let opno = unsafe { *ints } as u32;
            a.w[0] = 12;
            a.w[1] = opno;
            if unsafe { call_a(A_TYPE_OP, &mut a, err) } != SiftStatus::Ok {
                return false;
            }
            let lst = a.p[0];
            let len = unsafe { pg_list_len(lst) };
            let mut strat = 0i32;
            for i in 0..len {
                let s = unsafe { pg_list_nth_int(lst, i) };
                if (1..=5).contains(&s) {
                    strat = s;
                    break;
                }
            }
            if strat == 0 {
                return false;
            }
            let mut oc = leaf::primitives_pg::GetOpcode::new(9, opno);
            if unsafe { oc.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe {
                *ints.add(1) = strat;
                *ints.add(2) = oc.oid0 as c_int;
            }
            true
        }
        9 => {
            let ints = c0.cast::<c_int>();
            let arg = if !b0.is_null() {
                b0
            } else if unsafe { *ints.add(4) } == 0 {
                let mut bc = leaf::primitives_pg::MakeBoolConst::new(true);
                if unsafe { bc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                bc.arg0
            } else {
                let mut nc =
                    leaf::primitives_pg::MakeNullConst::new(unsafe { *ints.add(2) } as u32);
                if unsafe { nc.call(err) } != SiftStatus::Ok {
                    return false;
                }
                nc.arg0
            };
            let mut m6 = F2AggLeafArgs::ws(14, 0);
            unsafe {
                m6.s[0] = *ints;
                m6.s[1] = *ints.add(1);
                m6.s[2] = *ints.add(2);
                m6.s[3] = *ints.add(3);
                m6.i[0] = i64::from(*ints.add(4));
                m6.i[1] = i64::from(*ints.add(5));
            }
            if unsafe { call_a(A_LIST_OP, &mut m6, err) } != SiftStatus::Ok {
                return false;
            }
            let mut m2 = leaf::primitives_pg::ListMake1::new(2, (m6.p[0]).cast(), arg.cast());
            if unsafe { m2.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *d0.cast::<*mut c_void>() = m2.arg0 };
            true
        }
        _ => {
            let mut a =
                leaf::primitives_pg::GetAtttype::new(7, unsafe { *a0.cast::<u32>() }, unsafe {
                    *c0.cast::<c_int>()
                });
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            unsafe { *b0.cast::<u32>() = a.oid0 };
            true
        }
    }
}

unsafe extern "C" {
    fn sift_f2agg_projection_qual(
        node: *mut c_void,
        vet: *mut c_void,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

unsafe fn ps_eval_qual(node: *mut c_void, b: *mut CProjSortBody, err: *mut SiftErrBuf) -> bool {
    let mut kept = false;
    unsafe {
        sift_f2agg_projection_qual(node, (*b).vet_slot, &mut kept, err) == SiftStatus::Ok && kept
    }
}

pub(crate) unsafe fn sift_pg_ps_exec_op(
    op: c_int,
    node: *mut c_void,
    b: *mut CProjSortBody,
    a0: *mut c_void,
    u0: u64,
    err: *mut SiftErrBuf,
) -> bool {
    let mut ni = leaf::custom_scan_pg::CustomPrivate::new(node.cast());
    unsafe { ni.call(err) };
    let (cpriv, sc_slot, snap, heap, ec, per_tup, qcx) = (
        ni.arg0, ni.arg1, ni.arg2, ni.arg3, ni.arg4, ni.arg5, ni.arg6,
    );
    let br = unsafe { &mut *b };
    let mut a = F2AggLeafArgs::default();
    match op {
        0 => {
            unsafe { *a0.cast::<*mut c_void>() = cpriv };
            true
        }
        1 => {
            let mut a = leaf::custom_scan_pg::AggVetFetchTid::new(
                br.fetch.cast(),
                snap.cast(),
                a0.cast(),
                u0,
            );
            unsafe { a.call(err) == SiftStatus::Ok && a.flag0 }
        }
        2 => {
            if sc_slot != a0 {
                a.w[0] = 9;
                a.s[0] = 17;
                a.p[0] = sc_slot;
                a.p[1] = a0;
                return unsafe { call_c(200, &mut a, err) == SiftStatus::Ok };
            }
            true
        }
        3 => unsafe { ps_eval_qual(node, b, err) },
        4 => {
            let mut a = leaf::custom_scan_pg::TableBeginscan::new(heap.cast(), snap.cast());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            let scan = a.arg0;
            let sp = unsafe { &*br.spec };
            if sp.norder == 0 {
                br.rel_scan = scan;
                return true;
            }
            let mut rm = leaf::primitives_pg::RelationGetDescr::new(heap.cast());
            if unsafe { rm.call(err) } != SiftStatus::Ok {
                return false;
            }
            let td = rm.arg1;
            let old = unsafe { pg_mcxt_switch(br.cx.cast()) };
            let mut ts = leaf::custom_scan_pg::TuplesortBeginHeap::new(
                sp.norder,
                td.cast(),
                sp.heap_att.as_ptr().cast_mut().cast(),
                sp.sortop.as_ptr().cast_mut().cast(),
                sp.collid.as_ptr().cast_mut().cast(),
                sp.nulls_first.as_ptr().cast_mut().cast(),
            );
            let st1 = unsafe { ts.call(err) };
            br.sort = ts.arg0;
            let mut sl = leaf::custom_scan_pg::MakeSingleTupleTableSlot {
                flag0: true,
                arg0: td.cast(),
            };
            let st2 = if st1 == SiftStatus::Ok {
                unsafe { sl.call(err) }
            } else {
                st1
            };
            br.sort_slot = sl.arg0;
            unsafe { pg_mcxt_switch(old) };
            if st2 != SiftStatus::Ok {
                return false;
            }
            if sp.limit > 0 {
                let mut sb = leaf::custom_scan_pg::TuplesortSetBound::new(
                    br.sort.cast(),
                    i64::from(sp.limit),
                );
                if unsafe { sb.call(err) } != SiftStatus::Ok {
                    return false;
                }
            }
            loop {
                let mut gn = leaf::custom_scan_pg::TableScanGetnextslot::new(
                    scan.cast(),
                    br.vet_slot.cast(),
                );
                if unsafe { gn.call(err) } != SiftStatus::Ok {
                    return false;
                }
                if !gn.flag0 {
                    break;
                }
                let mut cfi = leaf::primitives_pg::CheckForInterrupts::default();
                if unsafe { cfi.call(err) } != SiftStatus::Ok {
                    return false;
                }
                if unsafe { ps_eval_qual(node, b, err) } {
                    let mut pt = leaf::custom_scan_pg::TuplesortPuttupleslot::new(
                        br.sort.cast(),
                        br.vet_slot.cast(),
                    );
                    if unsafe { pt.call(err) } != SiftStatus::Ok {
                        return false;
                    }
                }
            }
            let mut es = leaf::custom_scan_pg::TableEndscan::new(scan.cast());
            let _ = unsafe { es.call(err) };
            let mut pf = leaf::custom_scan_pg::TuplesortPerformsort::new(br.sort.cast());
            unsafe { pf.call(err) == SiftStatus::Ok }
        }
        5 => {
            let mut a = leaf::custom_scan_pg::AggSourceEnter::new(
                (if !br.index.is_null() {
                    br.index.cast()
                } else {
                    heap
                })
                .cast(),
                snap.cast(),
                br.index.is_null(),
            );
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            let mut mc = leaf::primitives_pg::MemAllocsetCreate::new(
                qcx.cast(),
                (c"sift proj sort scan".as_ptr().cast_mut()).cast(),
            );
            if unsafe { mc.call(err) } != SiftStatus::Ok {
                return false;
            }
            br.cx = mc.arg0;
            unsafe { *a0.cast::<*mut c_void>() = ec };
            true
        }
        6 => {
            let mut a = leaf::custom_scan_pg::TableSlotCreate::new(heap.cast());
            if unsafe { a.call(err) } != SiftStatus::Ok {
                return false;
            }
            br.vet_slot = a.arg0;
            let mut ft = leaf::custom_scan_pg::TableIndexFetchBegin::new(heap.cast());
            if unsafe { ft.call(err) } != SiftStatus::Ok {
                return false;
            }
            br.fetch = ft.arg0;
            unsafe {
                let p = a0.cast::<*mut c_void>();
                *p = heap;
                *p.add(1) = snap;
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
                    let _ = unsafe { F2AggLeafArgs::ws(9, sub).ptrs((p,)).run_c(200, err) };
                }
            }
            if br.vmbuf != INVALID_BUFFER {
                let _ =
                    unsafe { leaf::custom_scan_pg::BufferIsValid::new(br.vmbuf).with_status(err) };
            }
            unsafe {
                let start = offset_of!(CProjSortBody, sort);
                let end = offset_of!(CProjSortBody, began);
                ptr::write_bytes(b.cast::<u8>().add(start), 0, end - start);
            }
            br.vmbuf = INVALID_BUFFER;
            true
        }
        8 => {
            if u0 != 0 {
                a.w[0] = 9;
                a.s[0] = 22;
                a.p[0] = sc_slot;
                unsafe { call_c(200, &mut a, err) };
            }
            unsafe {
                let p = a0.cast::<*mut c_void>();
                *p = sc_slot;
                *p.add(1) = snap;
                *p.add(2) = heap;
                *p.add(3) = per_tup;
            }
            true
        }
        9 | 10 => {
            let (s, p0, p1) = if op == 9 {
                (1, br.rel_scan, br.vet_slot)
            } else {
                (12, br.sort, br.sort_slot)
            };
            unsafe { F2AggLeafArgs::ws(9, s).ptrs((p0, p1)).ok_c(200, err) }
        }
        11 => unsafe { F2AggLeafArgs::ws(9, 7).ptrs((node,)).run_c(200, err).0 == SiftStatus::Ok },
        _ => {
            let es = unsafe { *a0.cast::<*mut c_void>() };
            let pname = unsafe { *a0.cast::<*const c_char>().add(1) };
            let st = unsafe { &*(u0 as usize as *const CSiftAggSortStats) };
            let mut an = leaf::custom_scan_pg::Analyze::new(es.cast());
            unsafe { an.call(err) };
            let analyze = an.flag0;
            if !br.derived.is_null() {
                let mut ex = leaf::custom_scan_pg::AggProjAmExplain::new(
                    if analyze { st.nparts } else { -1 },
                    br.derived.cast(),
                    es.cast(),
                );
                unsafe { ex.call(err) };
            }
            let mut et = F2AggLeafArgs::ws(10, 0).ptrs((
                es,
                c"Projection".as_ptr().cast_mut(),
                pname.cast_mut(),
            ));
            unsafe { call_c(200, &mut et, err) };
            let sp = unsafe { &*br.spec };
            if sp.ios {
                let mut eb = leaf::custom_scan_pg::ExplainPropertyBool::new(
                    true,
                    es.cast(),
                    (c"Index Only".as_ptr().cast_mut()).cast(),
                );
                unsafe { eb.call(err) };
            }
            if analyze && br.began {
                let src = if !br.scan.is_null() {
                    c"Ordered projection"
                } else if sp.limit == 0 {
                    c"None"
                } else {
                    c"Base relation with bounded sort"
                };
                et.p[1] = c"Source".as_ptr().cast_mut().cast();
                et.p[2] = src.as_ptr().cast_mut().cast();
                unsafe { call_c(200, &mut et, err) };
                if sp.ios && !br.scan.is_null() {
                    let mut ei = leaf::custom_scan_pg::ExplainPropertyInteger::new(
                        br.nfetch,
                        es.cast(),
                        (c"Heap Fetches".as_ptr().cast_mut()).cast(),
                    );
                    unsafe { ei.call(err) };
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
                    let mut ei = leaf::custom_scan_pg::ExplainPropertyInteger::new(
                        v,
                        es.cast(),
                        k.as_ptr().cast_mut().cast(),
                    );
                    unsafe { ei.call(err) };
                }
            }
            true
        }
    }
}
