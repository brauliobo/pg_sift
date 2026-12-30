use crate::proj::sort_exec::CSiftAggSortStats;
use crate::proj::sort_open::exec_node::CProjSortBody;
use crate::proj::sort_open::plan::CPgSortShape;
use core::ffi::{c_char, c_int, c_void};
use core::mem::offset_of;
use core::ptr;
use sift_abi::pg::INVALID_BUFFER;
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::PgMcxtGuard;
use sift_pg_base::pg::error::pg_try;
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
) -> Result<*mut c_void, SiftError> {
    let mut ints: *mut c_void = ptr::null_mut();
    for &v in vals {
        let mut ap = leaf::primitives::LappendInt::new(v, ints.cast());
        pg_try(|eb| unsafe { ap.call(eb) })?;
        ints = ap.arg0.cast();
    }
    let mut ms = leaf::primitives::MakeString::new(true, proj.cast_mut());
    pg_try(|eb| unsafe { ms.call(eb) })?;
    let mut m5 = leaf::primitives::ListMake1 {
        index0: 5,
        arg0: ints.cast(),
        arg1: keys,
        arg2: ms.arg0.cast(),
        arg3: lim,
        arg4: off,
    };
    pg_try(|eb| unsafe { m5.call(eb) })?;
    Ok(m5.arg0.cast())
}

pub(crate) unsafe fn sift_pg_ps_key_init(
    k: *const c_void,
    econtext: *mut sift_abi::PgExprContext,
    sk: *mut c_void,
    null_arg: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let a_list = pg_list_nth(k.cast(), 0);
        let arg = pg_list_nth(k.cast(), 1);
        let nu = node_view(arg.cast(), false);
        let mut is_null = false;
        let v = if nu.kind == 2 {
            nu.value
        } else if econtext.is_null() {
            let mut et = leaf::primitives::ExprType::new(3, arg.cast());
            pg_try(|eb| et.call(eb))?;
            let mut ph_ok = false;
            let mut val = 0u64;
            pg_try(|eb| {
                let (st, v) = leaf::pg_placeholder_datum(et.oid0, false, &mut ph_ok, eb);
                val = v;
                st
            })?;
            val
        } else {
            let mut ie = leaf::custom_scan::ExecInitExpr {
                arg0: arg.cast(),
                ..Default::default()
            };
            pg_try(|eb| ie.call(eb))?;
            let mut ev = leaf::custom_scan::ExecEvalExprSwitchContext::new(
                ie.arg0.cast(),
                econtext.cast(),
            );
            pg_try(|eb| ev.call(eb))?;
            is_null = ev.flag0;
            ev.value0
        };
        if !null_arg.is_null() {
            *null_arg |= is_null;
        }
        let mut init = leaf::custom_scan::ScanKeyEntryInitialize {
            oid1: pg_list_nth_int(a_list.cast(), 2) as u32,
            oid2: pg_list_nth_int(a_list.cast(), 3) as u32,
            oid3: pg_list_nth_int(a_list.cast(), 5) as u32,
            arg0: sk.cast(),
            index0: pg_list_nth_int(a_list.cast(), 4),
            index1: pg_list_nth_int(a_list.cast(), 0),
            index2: pg_list_nth_int(a_list.cast(), 1),
            value0: v,
        };
        pg_try(|eb| init.call(eb))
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
            cpu_tup_cost: ptr::read_unaligned(core::ptr::with_exposed_provenance::<f64>(
                a.value0 as usize,
            )),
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
) -> Result<Option<PsOrderKey>, SiftError> {
    unsafe {
        let mut a = leaf::custom_scan::PathkeySortop::new(
            1,
            root.cast(),
            rel.cast(),
            crate::common::host_arg(pk),
        );
        pg_try(|eb| a.call(eb))?;
        if !a.flag0 {
            return Ok(None);
        }
        let nu = node_view(a.arg0.cast(), true);
        if nu.kind != 1 || nu.varno != a.index0 || nu.levels_up != 0 || nu.attno <= 0 {
            return Ok(None);
        }
        let mut rm = leaf::primitives::RelationGetDescr::new(heap.cast());
        pg_try(|eb| rm.call(eb))?;
        let mut at = leaf::primitives::TupleDescAttr::new(9, nu.attno, rm.arg1.cast());
        pg_try(|eb| at.call(eb))?;
        let mut bf = leaf::primitives::DefaultBtreeOpfamily::new(7, nu.type_id, true);
        pg_try(|eb| bf.call(eb))?;
        Ok(Some(PsOrderKey {
            att: nu.attno as i16,
            ty: nu.type_id,
            coll: a.oid0,
            sortop: a.oid1,
            desc: a.flag1,
            nulls_first: a.flag2,
            notnull: at.flag1,
            opf_ok: a.oid2 == bf.oid0,
        }))
    }
}

pub(crate) unsafe fn ps_pred_implied_by(
    derived: *mut c_void,
    ix: *mut c_void,
    ri: *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let pred = if !derived.is_null() {
            let mut r = leaf::primitives::Catalog {
                arg0: derived.cast(),
                ..Default::default()
            };
            pg_try(|eb| r.call(eb))?;
            r.arg1.cast()
        } else if !ix.is_null() {
            let mut r = leaf::custom_scan::PlannerRtFetch {
                oid0: 7,
                flag0: true,
                arg2: ix,
                ..Default::default()
            };
            pg_try(|eb| r.call(eb))?;
            r.arg0
        } else {
            ptr::null_mut()
        };
        if pred.is_null() {
            return Ok(false);
        }
        let mut rc = leaf::custom_scan::ContainVolatileFunctions::new(ri);
        pg_try(|eb| rc.call(eb))?;
        let mut imp = leaf::primitives::PredicateImpliedBy::new(true, rc.arg0.cast(), pred.cast());
        pg_try(|eb| imp.call(eb))?;
        Ok(imp.flag0)
    }
}

pub(crate) unsafe fn ps_collect_varattnos(
    root: *mut sift_abi::HostPlannerInfo,
    rel: *mut HostRel,
) -> Result<(*mut sift_abi::PgBitmapset, u32), SiftError> {
    unsafe {
        let mut sh = leaf::custom_scan::PlannerRtFetch::new(7, root.cast(), rel.cast());
        pg_try(|eb| sh.call(eb))?;
        let relid = sh.index0 as u32;
        let mut p0 = leaf::primitives::PullVarattnos::new(relid, ptr::null_mut(), sh.arg2.cast());
        pg_try(|eb| p0.call(eb))?;
        let mut need = p0.arg0;
        for clause in sift_pg_base::pg::ast::list_iter_ptr::<c_void>(sh.arg3.cast()) {
            let mut rc = leaf::custom_scan::ContainVolatileFunctions::new(clause);
            pg_try(|eb| rc.call(eb))?;
            let mut pv = leaf::primitives::PullVarattnos::new(relid, need, rc.arg0.cast());
            pg_try(|eb| pv.call(eb))?;
            need = pv.arg0;
        }
        Ok((need.cast(), sh.oid0))
    }
}

pub(crate) unsafe fn ps_expr_type_check(
    expr: *const c_void,
    check_placeholder: bool,
) -> Result<Option<u32>, SiftError> {
    unsafe {
        let mut et = leaf::primitives::ExprType::new(3, crate::common::host_arg(expr));
        pg_try(|eb| et.call(eb))?;
        if check_placeholder {
            let mut pok = true;
            pg_try(|eb| leaf::pg_placeholder_datum(et.oid0, false, &mut pok, eb).0)?;
            if !pok {
                return Ok(None);
            }
        }
        Ok(Some(et.oid0))
    }
}

pub(crate) unsafe fn ps_op_strategy(opno: u32) -> Result<Option<(c_int, c_int)>, SiftError> {
    unsafe {
        let mut a = leaf::primitives::OpStrategies {
            oid1: opno,
            ..Default::default()
        };
        pg_try(|eb| a.call(eb))?;
        let Some(strat) = (0..pg_list_len(a.arg0.cast()))
            .map(|i| pg_list_nth_int(a.arg0.cast(), i))
            .find(|s| (1..=5).contains(s))
        else {
            return Ok(None);
        };
        let mut oc = leaf::primitives::GetOpcode::new(9, opno);
        pg_try(|eb| oc.call(eb))?;
        Ok(Some((strat, oc.oid0 as c_int)))
    }
}

pub(crate) unsafe fn ps_make_scan_key(
    ints: [c_int; 6],
    expr: *const c_void,
) -> Result<*mut c_void, SiftError> {
    let arg = if !expr.is_null() {
        expr.cast_mut()
    } else if ints[4] == 0 {
        let mut r = leaf::primitives::MakeBoolConst::new(true);
        pg_try(|eb| unsafe { r.call(eb) })?;
        r.arg0.cast()
    } else {
        let mut r = leaf::primitives::MakeNullConst::new(ints[2] as u32);
        pg_try(|eb| unsafe { r.call(eb) })?;
        r.arg0.cast()
    };
    let mut m6 = leaf::primitives::LappendInt1014 {
        index0: ints[0],
        index1: ints[1],
        index2: ints[2],
        index3: ints[3],
        number0: i64::from(ints[4]),
        number1: i64::from(ints[5]),
        ..Default::default()
    };
    pg_try(|eb| unsafe { m6.call(eb) })?;
    let mut lm = leaf::primitives::ListMake1::new(2, m6.arg0.cast(), arg.cast());
    pg_try(|eb| unsafe { lm.call(eb) })?;
    Ok(lm.arg0.cast())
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
) -> Result<bool, SiftError> {
    let mut kept = false;
    pg_try(|eb| unsafe { sift_f2agg_projection_qual(node.cast(), vet_slot.cast(), &mut kept, eb) })?;
    Ok(kept)
}

pub(crate) unsafe fn ps_fallback_scan(
    node: *mut sift_abi::PgNode,
    br: &mut CProjSortBody,
    heap: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
) -> Result<(), SiftError> {
    unsafe {
        let mut bs = leaf::custom_scan::TableBeginscan::new(heap, snap);
        pg_try(|eb| bs.call(eb))?;
        let scan = bs.arg0;
        let sp = &*br.spec;
        if sp.norder == 0 {
            br.rel_scan = scan.cast();
            return Ok(());
        }
        let mut rd = leaf::primitives::RelationGetDescr::new(heap);
        pg_try(|eb| rd.call(eb))?;
        let td = rd.arg1;
        {
            let _mcxt = PgMcxtGuard::switch(br.cx);
            let mut ts = leaf::custom_scan::TuplesortBeginHeap::new(
                sp.norder,
                td.cast(),
                sp.heap_att.as_ptr().cast_mut(),
                sp.sortop.as_ptr().cast_mut(),
                sp.collid.as_ptr().cast_mut(),
                sp.nulls_first.as_ptr().cast_mut(),
            );
            pg_try(|eb| ts.call(eb))?;
            br.sort = ts.arg0.cast();
            let mut sl = leaf::custom_scan::MakeSingleTupleTableSlot {
                flag0: true,
                arg0: td.cast(),
            };
            pg_try(|eb| sl.call(eb))?;
            br.sort_slot = sl.arg0.cast();
        }
        if sp.limit > 0 {
            let mut sb =
                leaf::custom_scan::TuplesortSetBound::new(br.sort.cast(), i64::from(sp.limit));
            pg_try(|eb| sb.call(eb))?;
        }
        loop {
            let mut gn =
                leaf::custom_scan::TableScanGetnextslot::new(scan.cast(), br.vet_slot.cast());
            pg_try(|eb| gn.call(eb))?;
            if !gn.flag0 {
                break;
            }
            let mut cfi = leaf::primitives::CheckForInterrupts::default();
            pg_try(|eb| cfi.call(eb))?;
            if ps_eval_qual(node, br.vet_slot)? {
                let mut pt = leaf::custom_scan::TuplesortPuttupleslot::new(
                    br.sort.cast(),
                    br.vet_slot.cast(),
                );
                pg_try(|eb| pt.call(eb))?;
            }
        }
        let mut es = leaf::custom_scan::TableEndscan::new(scan.cast());
        pg_try(|eb| es.call(eb))?;
        let mut ps = leaf::custom_scan::TuplesortPerformsort::new(br.sort.cast());
        pg_try(|eb| ps.call(eb))
    }
}

pub(crate) unsafe fn ps_cleanup(b: *mut CProjSortBody) -> Result<(), SiftError> {
    unsafe {
        let br = &mut *b;
        let mut res = Ok(());
        if !br.sort.is_null() {
            res = res.and(pg_try(|eb| leaf::custom_scan::tuplesort_end(br.sort.cast(), eb)));
        }
        if !br.rel_scan.is_null() {
            res = res.and(pg_try(|eb| leaf::custom_scan::table_endscan(br.rel_scan, eb)));
        }
        if !br.fetch.is_null() {
            res = res.and(pg_try(|eb| leaf::custom_scan::table_index_fetch_end(br.fetch, eb)));
        }
        for slot in [br.vet_slot, br.sort_slot] {
            if !slot.is_null() {
                res = res.and(pg_try(|eb| {
                    leaf::custom_scan::exec_drop_single_tuple_table_slot(slot.cast(), eb)
                }));
            }
        }
        if br.vmbuf != INVALID_BUFFER {
            let mut bv = leaf::custom_scan::BufferIsValid::new(br.vmbuf);
            res = res.and(pg_try(|eb| bv.call(eb)));
        }
        let start = offset_of!(CProjSortBody, sort);
        let end = offset_of!(CProjSortBody, began);
        opt_slice_mut(b.cast::<u8>().add(start), end - start).fill(0);
        br.vmbuf = INVALID_BUFFER;
        res
    }
}

pub(crate) unsafe fn ps_explain(
    br: &CProjSortBody,
    es: *mut sift_abi::PgExplainState,
    pname: *const c_char,
    st: &CSiftAggSortStats,
) -> Result<(), SiftError> {
    unsafe {
        let mut an = leaf::custom_scan::Analyze::new(es.cast());
        pg_try(|eb| an.call(eb))?;
        let analyze = an.flag0;
        if !br.derived.is_null() {
            let mut ae = leaf::custom_scan::AggProjAmExplain::new(
                if analyze { st.nparts } else { -1 },
                br.derived.cast(),
                es.cast(),
            );
            pg_try(|eb| ae.call(eb))?;
        }
        pg_try(|eb| {
            leaf::custom_scan::explain_property_text(
                es.cast(),
                c"Projection".as_ptr().cast_mut(),
                pname.cast_mut(),
                eb,
            )
        })?;
        let sp = &*br.spec;
        if sp.ios {
            let mut ep = leaf::custom_scan::ExplainPropertyBool::new(
                true,
                es.cast(),
                c"Index Only".as_ptr().cast_mut(),
            );
            pg_try(|eb| ep.call(eb))?;
        }
        if analyze && br.began {
            let src = if !br.scan.is_null() {
                c"Ordered projection"
            } else if sp.limit == 0 {
                c"None"
            } else {
                c"Base relation with bounded sort"
            };
            pg_try(|eb| {
                leaf::custom_scan::explain_property_text(
                    es.cast(),
                    c"Source".as_ptr().cast_mut(),
                    src.as_ptr().cast_mut(),
                    eb,
                )
            })?;
            if sp.ios && !br.scan.is_null() {
                let mut ep = leaf::custom_scan::ExplainPropertyInteger::new(
                    br.nfetch,
                    es.cast(),
                    c"Heap Fetches".as_ptr().cast_mut(),
                );
                pg_try(|eb| ep.call(eb))?;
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
                let mut ep = leaf::custom_scan::ExplainPropertyInteger::new(
                    v,
                    es.cast(),
                    k.as_ptr().cast_mut(),
                );
                pg_try(|eb| ep.call(eb))?;
            }
        }
        Ok(())
    }
}
