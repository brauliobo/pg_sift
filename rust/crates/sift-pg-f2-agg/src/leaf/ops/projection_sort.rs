use crate::proj::sort_exec::CSiftAggSortStats;
use crate::proj::sort_open::exec_node::CProjSortBody;
use crate::proj::sort_open::plan::CPgSortShape;
use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_f2_storage::storage::leaf;
use sift_pg_f2_storage::storage::leaf::{node_view, pg_list_len, pg_list_nth, pg_list_nth_int};

pub(crate) struct PsOrderKey {
    pub att: i16,
    pub ty: u32,
    pub coll: u32,
    pub sortop: u32,
    pub desc: bool,
    pub nulls_first: bool,
    pub notnull: bool,
    pub opf_ok: bool,
}

#[inline]
pub(crate) unsafe fn sift_pg_ps_body(node: *mut sift_abi::PgNode) -> *mut CProjSortBody {
    unsafe {
        leaf::custom_scan::CustomPrivate::new(node.cast())
            .query()
            .arg8
            .cast()
    }
}

pub(crate) unsafe fn sift_pg_ps_pack_ints(
    vals: &[c_int],
    keys: *mut c_void,
    proj: *const c_char,
    lim: *mut c_void,
    off: *mut c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let mut ints: *mut c_void = ptr::null_mut();
    for &v in vals {
        #[allow(unused_unsafe)]
        let Some(ap) = super::ok_opt(unsafe {
            (leaf::primitives::LappendInt::new(v, ints.cast())).with_status(err)
        }) else {
            return ptr::null_mut();
        };
        ints = ap.arg0.cast();
    }
    #[allow(unused_unsafe)]
    let Some(ms) = super::ok_opt(unsafe {
        (leaf::primitives::MakeString::new(true, proj.cast_mut().cast())).with_status(err)
    }) else {
        return ptr::null_mut();
    };
    #[allow(unused_unsafe)]
    let Some(m5) = super::ok_opt(unsafe {
        (leaf::primitives::ListMake1 {
            index0: 5,
            arg0: ints.cast(),
            arg1: keys,
            arg2: ms.arg0.cast(),
            arg3: lim,
            arg4: off,
        })
        .with_status(err)
    }) else {
        return ptr::null_mut();
    };
    m5.arg0.cast()
}

pub(crate) unsafe fn sift_pg_ps_key_init(
    k: *const c_void,
    econtext: *mut sift_abi::PgExprContext,
    sk: *mut c_void,
    null_arg: *mut bool,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let a_list = pg_list_nth(k.cast(), 0);
        let arg = pg_list_nth(k.cast(), 1);
        let nu = node_view(arg.cast(), false);
        let mut is_null = false;
        let v = if nu.kind == 2 {
            nu.value
        } else if econtext.is_null() {
            #[allow(unused_unsafe)]
            let Some(et) = super::ok_opt(unsafe {
                (leaf::primitives::ExprType::new(3, arg.cast())).with_status(err)
            }) else {
                return;
            };
            let mut ph_ok = false;
            let (st, val) = leaf::pg_placeholder_datum(et.oid0, false, &mut ph_ok, err);
            if st != SiftStatus::Ok {
                return;
            }
            val
        } else {
            #[allow(unused_unsafe)]
            let Some(ie) = super::ok_opt(unsafe {
                (leaf::custom_scan::ExecInitExpr {
                    arg0: arg.cast(),
                    ..Default::default()
                })
                .with_status(err)
            }) else {
                return;
            };
            #[allow(unused_unsafe)]
            let Some(ev) = super::ok_opt(unsafe {
                (leaf::custom_scan::ExecEvalExprSwitchContext::new(ie.arg0.cast(), econtext.cast()))
                    .with_status(err)
            }) else {
                return;
            };
            is_null = ev.flag0;
            ev.value0
        };
        if !null_arg.is_null() {
            *null_arg |= is_null;
        }
        #[allow(unused_unsafe)]
        let (_, _) = unsafe {
            (leaf::custom_scan::ScanKeyEntryInitialize {
                oid1: pg_list_nth_int(a_list.cast(), 2) as u32,
                oid2: pg_list_nth_int(a_list.cast(), 3) as u32,
                oid3: pg_list_nth_int(a_list.cast(), 5) as u32,
                arg0: sk.cast(),
                index0: pg_list_nth_int(a_list.cast(), 4),
                index1: pg_list_nth_int(a_list.cast(), 0),
                index2: pg_list_nth_int(a_list.cast(), 1),
                value0: v,
            })
            .with_status(err)
        };
    }
}

pub(crate) unsafe fn sift_pg_ps_shape(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    rte: *mut sift_abi::PgNode,
) -> CPgSortShape {
    unsafe {
        let a = leaf::custom_scan::LimitOr::new(root.cast(), rel.cast(), rte.cast()).query();
        CPgSortShape {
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
            cpu_tup_cost: ptr::read_unaligned(a.value0 as usize as *const f64),
            pages: a.oid1,
            proj_max_cols: a.oid2,
            tablespace: a.oid3,
            relid: a.index0,
        }
    }
}

pub(crate) unsafe fn sift_pg_ps_order_key(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    heap: *mut HostRel,
    pk: *const c_void,
    err: &mut SiftErrBuf,
) -> Option<PsOrderKey> {
    unsafe {
        #[allow(unused_unsafe)]
        let Some(a) = super::ok_opt(unsafe {
            (leaf::custom_scan::PathkeySortop::new(
                1,
                root.cast(),
                rel.cast(),
                pk.cast_mut().cast(),
            ))
            .with_status(err)
        })
        .filter(|r| r.flag0) else {
            return None;
        };
        let nu = node_view(a.arg0.cast(), true);
        if nu.kind != 1 || nu.varno != a.index0 || nu.levels_up != 0 || nu.attno <= 0 {
            return None;
        }
        #[allow(unused_unsafe)]
        let Some(rm) = super::ok_opt(unsafe {
            (leaf::primitives::RelationGetDescr::new(heap.cast())).with_status(err)
        }) else {
            return None;
        };
        #[allow(unused_unsafe)]
        let Some(at) = super::ok_opt(unsafe {
            (leaf::primitives::TupleDescAttr::new(9, nu.attno, rm.arg1.cast())).with_status(err)
        }) else {
            return None;
        };
        #[allow(unused_unsafe)]
        let Some(bf) = super::ok_opt(unsafe {
            (leaf::primitives::DefaultBtreeOpfamily::new(7, nu.type_id, true)).with_status(err)
        }) else {
            return None;
        };
        Some(PsOrderKey {
            att: nu.attno as i16,
            ty: nu.type_id,
            coll: a.oid0,
            sortop: a.oid1,
            desc: a.flag1,
            nulls_first: a.flag2,
            notnull: at.flag1,
            opf_ok: a.oid2 == bf.oid0,
        })
    }
}

pub(crate) unsafe fn ps_pred_implied_by(
    derived: *mut c_void,
    ix: *mut c_void,
    ri: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    unsafe {
        let pred = if !derived.is_null() {
            {
                #[allow(unused_unsafe)]
                let Some(__r) = super::ok_opt(unsafe {
                    (leaf::primitives::Catalog {
                        arg0: derived.cast(),
                        ..Default::default()
                    })
                    .with_status(err)
                }) else {
                    return false;
                };
                __r
            }
            .arg1
            .cast()
        } else if !ix.is_null() {
            {
                #[allow(unused_unsafe)]
                let Some(__r) = super::ok_opt(unsafe {
                    (leaf::custom_scan::PlannerRtFetch {
                        oid0: 7,
                        flag0: true,
                        arg2: ix,
                        ..Default::default()
                    })
                    .with_status(err)
                }) else {
                    return false;
                };
                __r
            }
            .arg0
        } else {
            ptr::null_mut()
        };
        if pred.is_null() {
            return false;
        }
        #[allow(unused_unsafe)]
        let Some(rc) = super::ok_opt(unsafe {
            (leaf::custom_scan::ContainVolatileFunctions::new(ri)).with_status(err)
        }) else {
            return false;
        };
        let mut imp = leaf::primitives::PredicateImpliedBy::new(true, rc.arg0.cast(), pred.cast());
        imp.call(err) == SiftStatus::Ok && imp.flag0
    }
}

pub(crate) unsafe fn ps_collect_varattnos(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
    err: &mut SiftErrBuf,
) -> Option<(*mut sift_abi::PgBitmapset, u32)> {
    unsafe {
        #[allow(unused_unsafe)]
        let Some(sh) = super::ok_opt(unsafe {
            (leaf::custom_scan::PlannerRtFetch::new(7, root.cast(), rel.cast())).with_status(err)
        }) else {
            return None;
        };
        let relid = sh.index0 as u32;
        let mut need = {
            #[allow(unused_unsafe)]
            let Some(__r) = super::ok_opt(unsafe {
                (leaf::primitives::PullVarattnos::new(relid, ptr::null_mut(), sh.arg2.cast()))
                    .with_status(err)
            }) else {
                return None;
            };
            __r
        }
        .arg0;
        for i in 0..pg_list_len(sh.arg3.cast()) {
            #[allow(unused_unsafe)]
            let Some(rc) = super::ok_opt(unsafe {
                (leaf::custom_scan::ContainVolatileFunctions::new(pg_list_nth(sh.arg3.cast(), i)))
                    .with_status(err)
            }) else {
                return None;
            };
            need = {
                #[allow(unused_unsafe)]
                let Some(__r) = super::ok_opt(unsafe {
                    (leaf::primitives::PullVarattnos::new(relid, need, rc.arg0.cast()))
                        .with_status(err)
                }) else {
                    return None;
                };
                __r
            }
            .arg0;
        }
        Some((need.cast(), sh.oid0))
    }
}

pub(crate) unsafe fn ps_expr_type_check(
    expr: *const c_void,
    check_placeholder: bool,
    err: &mut SiftErrBuf,
) -> Option<u32> {
    unsafe {
        #[allow(unused_unsafe)]
        let Some(et) = super::ok_opt(unsafe {
            (leaf::primitives::ExprType::new(3, expr.cast_mut().cast())).with_status(err)
        }) else {
            return None;
        };
        if check_placeholder {
            let mut pok = true;
            let (st, _) = leaf::pg_placeholder_datum(et.oid0, false, &mut pok, err);
            if st != SiftStatus::Ok || !pok {
                return None;
            }
        }
        Some(et.oid0)
    }
}

pub(crate) unsafe fn ps_op_strategy(opno: u32, err: &mut SiftErrBuf) -> Option<(c_int, c_int)> {
    unsafe {
        #[allow(unused_unsafe)]
        let Some(a) = super::ok_opt(unsafe {
            (leaf::primitives::OpStrategies {
                oid1: opno,
                ..Default::default()
            })
            .with_status(err)
        }) else {
            return None;
        };
        let strat = (0..pg_list_len(a.arg0.cast()))
            .map(|i| pg_list_nth_int(a.arg0.cast(), i))
            .find(|s| (1..=5).contains(s))?;
        #[allow(unused_unsafe)]
        let Some(oc) =
            super::ok_opt(unsafe { (leaf::primitives::GetOpcode::new(9, opno)).with_status(err) })
        else {
            return None;
        };
        Some((strat, oc.oid0 as c_int))
    }
}

pub(crate) unsafe fn ps_make_scan_key(
    ints: [c_int; 6],
    expr: *const c_void,
    err: &mut SiftErrBuf,
) -> *mut c_void {
    let arg = if !expr.is_null() {
        expr.cast_mut()
    } else if ints[4] == 0 {
        {
            #[allow(unused_unsafe)]
            let Some(__r) = super::ok_opt(unsafe {
                (leaf::primitives::MakeBoolConst::new(true)).with_status(err)
            }) else {
                return ptr::null_mut();
            };
            __r
        }
        .arg0
        .cast()
    } else {
        {
            #[allow(unused_unsafe)]
            let Some(__r) = super::ok_opt(unsafe {
                (leaf::primitives::MakeNullConst::new(ints[2] as u32)).with_status(err)
            }) else {
                return ptr::null_mut();
            };
            __r
        }
        .arg0
        .cast()
    };
    #[allow(unused_unsafe)]
    let Some(m6) = super::ok_opt(unsafe {
        (leaf::primitives::LappendInt1014 {
            index0: ints[0],
            index1: ints[1],
            index2: ints[2],
            index3: ints[3],
            number0: i64::from(ints[4]),
            number1: i64::from(ints[5]),
            ..Default::default()
        })
        .with_status(err)
    }) else {
        return ptr::null_mut();
    };
    {
        #[allow(unused_unsafe)]
        let Some(__r) = super::ok_opt(unsafe {
            (leaf::primitives::ListMake1::new(2, m6.arg0.cast(), arg.cast())).with_status(err)
        }) else {
            return ptr::null_mut();
        };
        __r
    }
    .arg0
    .cast()
}

unsafe extern "C" {
    fn sift_f2agg_projection_qual(
        node: *mut sift_abi::PgCustomScanState,
        vet: *mut sift_abi::HostSlot,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) unsafe fn ps_eval_qual(
    node: *mut sift_abi::PgNode,
    vet_slot: *mut c_void,
    err: &mut SiftErrBuf,
) -> bool {
    let mut kept = false;
    unsafe {
        sift_f2agg_projection_qual(node.cast(), vet_slot.cast(), &mut kept, err) == SiftStatus::Ok
            && kept
    }
}

pub(crate) unsafe fn ps_fallback_scan(
    node: *mut sift_abi::PgNode,
    br: &mut CProjSortBody,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let scan = {
            #[allow(unused_unsafe)]
            let Some(__r) = super::ok_opt(unsafe {
                (leaf::custom_scan::TableBeginscan::new(heap, snap)).with_status(err)
            }) else {
                return;
            };
            __r
        }
        .arg0;
        let sp = &*br.spec;
        if sp.norder == 0 {
            br.rel_scan = scan.cast();
            return;
        }
        let td = {
            #[allow(unused_unsafe)]
            let Some(__r) = super::ok_opt(unsafe {
                (leaf::primitives::RelationGetDescr::new(heap)).with_status(err)
            }) else {
                return;
            };
            __r
        }
        .arg1;
        {
            let _mcxt = PgMcxtGuard::switch(br.cx);
            #[allow(unused_unsafe)]
            let Some(ts) = super::ok_opt(unsafe {
                (leaf::custom_scan::TuplesortBeginHeap::new(
                    sp.norder,
                    td.cast(),
                    sp.heap_att.as_ptr().cast_mut().cast(),
                    sp.sortop.as_ptr().cast_mut().cast(),
                    sp.collid.as_ptr().cast_mut().cast(),
                    sp.nulls_first.as_ptr().cast_mut().cast(),
                ))
                .with_status(err)
            }) else {
                return;
            };
            br.sort = ts.arg0.cast();
            #[allow(unused_unsafe)]
            let Some(sl) = super::ok_opt(unsafe {
                (leaf::custom_scan::MakeSingleTupleTableSlot {
                    flag0: true,
                    arg0: td.cast(),
                })
                .with_status(err)
            }) else {
                return;
            };
            br.sort_slot = sl.arg0.cast();
        }
        if sp.limit > 0 {
            #[allow(unused_unsafe)]
            let Some(_) = super::ok_opt(unsafe {
                (leaf::custom_scan::TuplesortSetBound::new(br.sort.cast(), i64::from(sp.limit)))
                    .with_status(err)
            }) else {
                return;
            };
        }
        loop {
            #[allow(unused_unsafe)]
            let Some(gn) = super::ok_opt(unsafe {
                (leaf::custom_scan::TableScanGetnextslot::new(scan.cast(), br.vet_slot.cast()))
                    .with_status(err)
            }) else {
                return;
            };
            if !gn.flag0 {
                break;
            }
            #[allow(unused_unsafe)]
            let Some(_) = super::ok_opt(unsafe {
                (leaf::primitives::CheckForInterrupts::default()).with_status(err)
            }) else {
                return;
            };
            if ps_eval_qual(node, br.vet_slot, err) {
                #[allow(unused_unsafe)]
                let Some(_) = super::ok_opt(unsafe {
                    (leaf::custom_scan::TuplesortPuttupleslot::new(
                        br.sort.cast(),
                        br.vet_slot.cast(),
                    ))
                    .with_status(err)
                }) else {
                    return;
                };
            }
        }
        #[allow(unused_unsafe)]
        let (_, _) =
            unsafe { (leaf::custom_scan::TableEndscan::new(scan.cast())).with_status(err) };
        let _ = leaf::custom_scan::TuplesortPerformsort::new(br.sort.cast()).call(err);
    }
}

pub(crate) unsafe fn ps_cleanup(b: *mut CProjSortBody, err: &mut SiftErrBuf) {
    unsafe {
        let br = &mut *b;
        if !br.sort.is_null() {
            leaf::custom_scan::tuplesort_end(br.sort.cast(), err);
        }
        if !br.rel_scan.is_null() {
            leaf::custom_scan::table_endscan(br.rel_scan, err);
        }
        if !br.fetch.is_null() {
            leaf::custom_scan::table_index_fetch_end(br.fetch, err);
        }
        for slot in [br.vet_slot, br.sort_slot] {
            if !slot.is_null() {
                leaf::custom_scan::exec_drop_single_tuple_table_slot(slot.cast(), err);
            }
        }
        if br.vmbuf != INVALID_BUFFER {
            let _ = leaf::custom_scan::BufferIsValid::new(br.vmbuf).with_status(err);
        }
        let start = offset_of!(CProjSortBody, sort);
        let end = offset_of!(CProjSortBody, began);
        sift_pg_base::guard::opt_slice_mut(b.cast::<u8>().add(start), end - start).fill(0);
        br.vmbuf = INVALID_BUFFER;
    }
}

pub(crate) unsafe fn ps_explain(
    br: &CProjSortBody,
    es: *mut sift_abi::PgExplainState,
    pname: *const c_char,
    st: &CSiftAggSortStats,
    err: &mut SiftErrBuf,
) {
    unsafe {
        let analyze = {
            #[allow(unused_unsafe)]
            let (_, __r) = unsafe { (leaf::custom_scan::Analyze::new(es.cast())).with_status(err) };
            __r
        }
        .flag0;
        if !br.derived.is_null() {
            #[allow(unused_unsafe)]
            let (_, _) = unsafe {
                (leaf::custom_scan::AggProjAmExplain::new(
                    if analyze { st.nparts } else { -1 },
                    br.derived.cast(),
                    es.cast(),
                ))
                .with_status(err)
            };
        }
        leaf::custom_scan::explain_property_text(
            es.cast(),
            c"Projection".as_ptr().cast_mut().cast(),
            pname.cast_mut().cast(),
            err,
        );
        let sp = &*br.spec;
        if sp.ios {
            #[allow(unused_unsafe)]
            let (_, _) = unsafe {
                (leaf::custom_scan::ExplainPropertyBool::new(
                    true,
                    es.cast(),
                    c"Index Only".as_ptr().cast_mut().cast(),
                ))
                .with_status(err)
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
            leaf::custom_scan::explain_property_text(
                es.cast(),
                c"Source".as_ptr().cast_mut().cast(),
                src.as_ptr().cast_mut().cast(),
                err,
            );
            if sp.ios && !br.scan.is_null() {
                #[allow(unused_unsafe)]
                let (_, _) = unsafe {
                    (leaf::custom_scan::ExplainPropertyInteger::new(
                        br.nfetch,
                        es.cast(),
                        c"Heap Fetches".as_ptr().cast_mut().cast(),
                    ))
                    .with_status(err)
                };
            }
            for (k, v) in [
                (c"Projection Parts Sought", i64::from(st.nseeked)),
                (
                    c"Projection Granules Skipped",
                    i64::from(st.granules_skipped),
                ),
                (c"Projection Granules Read", i64::from(st.granules_read)),
                (c"Base Parts Read", i64::from(st.nbase)),
                (c"Base Rows Read", st.nrest_rows),
            ] {
                #[allow(unused_unsafe)]
                let (_, _) = unsafe {
                    (leaf::custom_scan::ExplainPropertyInteger::new(
                        v,
                        es.cast(),
                        k.as_ptr().cast_mut().cast(),
                    ))
                    .with_status(err)
                };
            }
        }
    }
}
