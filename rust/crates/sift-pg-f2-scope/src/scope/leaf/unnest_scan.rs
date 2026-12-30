use super::unnest_plan::u_pg_node_unpack;
use crate::f2::scope::unnest::run::abi::{
    CSiftParPlan, CSiftStarPush, CUHeapIter, CUNodeInfo, CUnRun, UN_BQ_RELID, UN_NODE_CONST,
    UN_NODE_PARAM, UN_NODE_VAR,
};
use crate::scope::leaf::call_host_init;
use crate::shared::{
    CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem, CSiftStrView, CSiftVec, SiftColPred,
};
use core::ffi::{c_int, c_void};
use core::ptr;
use leaf::custom_scan as scan;
use sift_abi::agg::{SIFT_VEC_LEN, SVEC_STRVIEW};
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::leaf;
unsafe extern "C" {
    pub(crate) fn sift_f2agg_unnest_qual(
        run: *mut CUnRun,
        tid: u64,
        found: *mut bool,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
#[inline]
pub(crate) unsafe fn u_pg_try_col_read(
    u: *mut CUnRun,
    p: c_int,
    row: u32,
    read_fn: unsafe extern "C" fn(*mut CUnRun, c_int, u32, *mut SiftErrBuf) -> SiftStatus,
    ed_out: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::PgCaptureError::new(
                u.cast(),
                ed_out.cast(),
                core::ptr::with_exposed_provenance_mut(read_fn as usize),
                p,
                row,
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_heap_open(
    u: &CUnRun,
    s: c_int,
    h: *mut CUHeapIter,
    catch_err: bool,
    ferr: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let ur = u;
    let ust = &ur.st[s as usize];
    let (d, isnull) = if !ust.arr.is_null() {
        let ev = call_host_init(
            leaf::custom_scan::ExecEvalExprSwitchContext::new(ust.arr.cast(), ur.econtext.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        (ev.value0, ev.flag0)
    } else {
        let vet_slot = ur.vet.slot;
        call_host_init((0u64, false), |out, err| {
            let (st, dv, nl) = unsafe {
                crate::host::pg_slot_getattr(vet_slot.cast(), i32::from(ust.heap_att), err)
            };
            *out = (dv, nl);
            st
        })?
    };
    unsafe {
        *h = CUHeapIter {
            st: &raw const ur.st[s as usize],
            it: ptr::null_mut(),
            done: isnull,
            _pad: [0; 7],
        };
    }
    if !isnull {
        if !ust.rec.is_null() {
            return call_host_init(
                leaf::custom_scan::AggRecfnOpen::new(
                    d,
                    ust.rec.cast(),
                    unsafe { *(&raw const ur.rmt).cast::<*mut c_void>().add(1).cast() },
                    (if catch_err { ferr } else { ptr::null_mut() }).cast(),
                ),
                |r, e| unsafe { r.call(e) },
            )
            .map(drop);
        }
        let el = unsafe { &*ust.el };
        let ai = call_host_init(
            leaf::primitives::ArrayCreateIterator::new(
                el.r#type,
                i32::from(ust.typlen),
                i32::from(ust.typalign),
                ust.typbyval,
                d,
            ),
            |r, e| unsafe { r.call(e) },
        )?;
        unsafe { (*h).it = ai.arg0.cast() };
    }
    Ok(())
}
pub(crate) unsafe fn u_pg_heap_next(
    u: &CUnRun,
    h: &CUHeapIter,
    ev: *mut CSiftVec,
    n_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    let (ur, hr) = (u, h);
    let ust = unsafe { &*hr.st };
    if !ust.rec.is_null() {
        let rn = call_host_init(
            leaf::custom_scan::AggRecfnNext::new(ust.rec.cast(), ur.ccx.cast(), ev.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        *n_out = rn.oid0;
        return Ok(());
    }
    let el_type = unsafe { (*ust.el).r#type };
    let is_str = ust.etype[0] == SVEC_STRVIEW;
    let ev0 = unsafe { &mut *ev };
    let mut n = 0u32;
    while n < SIFT_VEC_LEN as u32 {
        let it = call_host_init(
            leaf::primitives::ArrayIterate::new(hr.it.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        if !it.flag0 {
            break;
        }
        if !it.flag1 {
            unsafe { *ev0.valid.add((n >> 6) as usize) |= 1u64 << (n & 63) };
            if is_str {
                let dt = call_host_init(
                    leaf::primitives::PgDetoastDatumPacked::new(3, it.value0),
                    |r, e| unsafe { r.call(e) },
                )?;
                unsafe {
                    *ev0.data.cast::<CSiftStrView>().add(n as usize) =
                        crate::host::sift_vx_strview(dt.arg0.cast(), dt.oid0);
                }
            } else {
                let v = if el_type == INT2OID {
                    i64::from(it.value0 as i16)
                } else if el_type == INT4OID {
                    i64::from(it.value0 as i32)
                } else {
                    it.value0 as i64
                };
                unsafe { ev0.data.cast::<i64>().add(n as usize).write_unaligned(v) };
            }
        }
        n += 1;
    }
    *n_out = n;
    Ok(())
}
#[inline]
pub(crate) unsafe fn u_pg_heap_late_keep(
    u: *mut CUnRun,
    ev: *mut CSiftVec,
    nel: u32,
    keep_out: &mut *const u64,
    late_out: *mut *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a =
                leaf::custom_scan::AggLateKeep::new(nel, u.cast(), ev.cast(), late_out.cast());
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *keep_out = a.arg0.cast();
            }
            st
        })
    }
}
pub(crate) unsafe fn u_pg_emit_late(
    u: *mut CUnRun,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    ferr: *mut c_void,
    kind: c_int,
    estg: c_int,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::custom_scan::UnEmitLateRow {
            index1: kind,
            index2: estg,
            oid1: row,
            arg0: u.cast(),
            arg1: fact as *mut _,
            arg2: ev as *mut _,
            arg3: read as *mut _,
            arg4: ferr.cast(),
        };
        unsafe { a.call(err) }
    })
}
#[inline]
pub(crate) unsafe fn u_pg_pipe_gated(
    u: *mut CUnRun,
    g: *mut CSiftAggPipeGate,
    read: *const *mut c_void,
    set_raise: bool,
    run_fn: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_arg: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggPipeGated::new(
                set_raise,
                u.cast(),
                g.cast(),
                read as *mut _,
                core::ptr::with_exposed_provenance_mut(run_fn as usize),
                run_arg,
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_heap_val(
    es: *mut sift_abi::PgExplainState,
    ec: *mut c_void,
    slot: *mut sift_abi::HostSlot,
    att: i16,
    t: u32,
    valid_out: &mut bool,
    iout: *mut i64,
    fout: *mut f64,
) -> Result<(), sift_host::SiftError> {
    let (d, isnull) = if !es.is_null() {
        let ev = call_host_init(
            leaf::custom_scan::ExecEvalExprSwitchContext::new(es.cast(), ec.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        (ev.value0, ev.flag0)
    } else {
        let ga = call_host_init(
            leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.cast()),
            |r, e| unsafe { r.call(e) },
        )?;
        (ga.value0, ga.flag0)
    };
    *valid_out = !isnull;
    if !isnull {
        unsafe {
            if !es.is_null() {
                *iout = i64::from((d & 0xFF) != 0);
            } else if t == FLOAT8OID {
                *fout = f64::from_bits(d);
            } else if t == INT2OID {
                *iout = i64::from(d as i16);
            } else if t == INT4OID {
                *iout = i64::from(d as i32);
            } else {
                *iout = d as i64;
            }
        }
    }
    Ok(())
}
#[inline]
pub(crate) unsafe fn u_pg_recfn_values(
    rec: *mut c_void,
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    nel: u32,
    late: *mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggRecfnValues::new(
                nel,
                rec.cast(),
                cx.cast(),
                ev.cast(),
                late.cast(),
            );
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_row_test_one(
    tests: *mut c_void,
    k: c_int,
    ev: *const CSiftVec,
    nel: u32,
    outer: *const CSiftVec,
    fv: *const CSiftVec,
    row: u32,
    late: *const *mut c_void,
    catch_err: bool,
    ferr: *mut *mut c_void,
    yes_out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::custom_scan::AggRowTestOne {
            index1: k,
            oid1: nel,
            oid2: row,
            flag0: catch_err,
            arg0: tests.cast(),
            arg1: ev as *mut _,
            arg2: outer as *mut _,
            arg3: fv as *mut _,
            arg4: late as *mut _,
            arg5: ferr.cast(),
        };
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            unsafe { *yes_out = a.flag0 };
        }
        st
    })
}
pub(crate) unsafe fn u_pg_eval_rhs(
    es: *mut sift_abi::PgExecutorState,
    rhs: *const c_void,
) -> Result<Option<(u32, usize, bool)>, sift_host::SiftError> {
    let mut ni = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(rhs, true, &mut ni) };
    if ni.kind == UN_NODE_CONST {
        return Ok(Some((ni.oid, ni.val, ni.b1)));
    }
    if ni.kind != UN_NODE_PARAM || es.is_null() {
        return Ok(None);
    }
    let req = leaf::custom_scan::ExecEvalExpr::new(2, es.cast(), rhs as *mut _);
    let a = call_host_init(req, |r, e| unsafe { r.call(e) })?;
    Ok(a.flag0.then_some((a.oid0, a.value0 as usize, a.flag1)))
}
pub(crate) unsafe fn u_pg_att_map(
    host: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    node: *const c_void,
    bq: bool,
) -> i16 {
    let mut var = CUNodeInfo::default();
    unsafe { u_pg_node_unpack(node, true, &mut var) };
    if var.kind != UN_NODE_VAR || var.i2 < 1 || (bq && (var.i1 != UN_BQ_RELID || !var.b1)) {
        return 0;
    }
    let varattno = var.i2;
    let rm = unsafe { leaf::primitives::RelationGetDescr::new(host.cast()).query() };
    let natts = if !store.is_null() {
        rm.index0
    } else {
        rm.index2
    };
    if !store.is_null() {
        if varattno > natts {
            return 0;
        }
        let at = unsafe { leaf::primitives::TupleDescAttr::new(9, varattno, rm.arg1).query() };
        return if !at.flag2 { varattno as i16 } else { 0 };
    }
    if !bq {
        return if varattno <= natts {
            varattno as i16
        } else {
            0
        };
    }
    let index_keys: *const i16 = rm.arg3.cast();
    let indkeys = unsafe { crate::guard::opt_slice(index_keys, natts.max(0) as usize) };
    indkeys
        .iter()
        .position(|&key| i32::from(key) == varattno)
        .map_or(0, |i| (i + 1) as i16)
}
pub(crate) unsafe fn u_pg_op_strategy(
    host: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    att: i16,
    opno: u32,
) -> Result<c_int, sift_host::SiftError> {
    let mut req = leaf::primitives::OidIsValid3013::new(13, opno, i32::from(att), host.cast());
    req.arg1 = store as *mut _;
    let query = call_host_init(req, |r, e| unsafe { r.call(e) })?;
    let fam = query.oid0;
    let mut strat = query.index1;
    if strat == 0 && fam != 0 {
        let pr = call_host_init(
            leaf::primitives::AggQualPrivateStrategy::new(10, fam, opno, true),
            |r, e| unsafe { r.call(e) },
        )?;
        strat = pr.index0;
    }
    Ok(strat)
}
pub(crate) fn u_pg_text_strategy(opno: u32) -> Result<c_int, sift_host::SiftError> {
    let req = leaf::primitives::AggQualPrivateStrategy {
        oid0: 10,
        oid1: TEXTOID,
        oid2: opno,
        flag0: true,
        ..Default::default()
    };
    Ok(call_host_init(req, |r, e| unsafe { r.call(e) })?.index0)
}
pub(crate) fn u_pg_commutator(opno: u32) -> Result<u32, sift_host::SiftError> {
    let req = leaf::primitives::GetCommutator::new(8, opno);
    Ok(call_host_init(req, |r, e| unsafe { r.call(e) })?.oid0)
}
pub(crate) fn u_pg_get_opcode(opno: u32) -> u32 {
    let a = unsafe { leaf::primitives::GetOpcode::new(9, opno).query() };
    a.oid0
}
#[inline]
pub(crate) unsafe fn u_pg_key_value_text(
    rv: usize,
    val: *mut SiftColValue,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::KeyValue::new(rv as u64, val.cast());
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_array_len(datum: usize) -> Result<usize, sift_host::SiftError> {
    let mut req = leaf::primitives::ArrayGetNitems::default();
    req.value0 = datum as u64;
    Ok(call_host_init(req, |r, e| unsafe { r.call(e) })?.index0 as usize)
}
pub(crate) unsafe fn u_pg_array_values(
    datum: usize,
) -> Result<(u32, Vec<usize>), sift_host::SiftError> {
    let mut req = leaf::primitives::DatumGetArrayTypeP::default();
    req.value0 = datum as u64;
    let a = call_host_init(req, |r, e| unsafe { r.call(e) })?;
    let n = a.index0.max(0) as usize;
    let datums: *const usize = a.arg0.cast();
    let is_null: *const bool = a.arg1.cast();
    let elems = unsafe { crate::guard::opt_slice(datums, n) };
    let nulls = unsafe { crate::guard::opt_slice(is_null, n) };
    let values = elems
        .iter()
        .zip(nulls)
        .filter_map(|(&v, &null)| (!null).then_some(v))
        .collect();
    Ok((a.oid0, values))
}
pub(crate) unsafe fn u_pg_make_array(
    elemtype: u32,
    vals: &mut [usize],
) -> Result<Option<(u32, usize)>, sift_host::SiftError> {
    let req = leaf::primitives::GetArrayType::new(2, elemtype);
    let at = call_host_init(req, |r, e| unsafe { r.call(e) })?.oid0;
    if at == 0 {
        return Ok(None);
    }
    let mut req = leaf::primitives::ConstructArray::default();
    req.oid1 = elemtype;
    req.index0 = vals.len() as c_int;
    req.arg0 = vals.as_mut_ptr().cast();
    let a = call_host_init(req, |r, e| unsafe { r.call(e) })?;
    Ok(Some((at, a.value0 as usize)))
}
pub(crate) unsafe fn u_pg_rel_meta(
    host: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    open_store: bool,
) -> Result<
    (
        *const sift_pg_table::types::CSiftF2Store,
        *mut sift_pg_table::types::CSiftF2Store,
        bool,
        c_int,
    ),
    sift_host::SiftError,
> {
    let (store, hdrless) = if open_store {
        let sm = call_host_init(
            leaf::primitives::F2StoreOpen::new(host.cast(), true),
            |r, e| unsafe { r.call(e) },
        )?;
        (sm.arg3.cast_const().cast(), sm.flag2)
    } else {
        let hdrless = !store.is_null()
            && unsafe {
                leaf::primitives::F2StoreOpen::new(host.cast(), true)
                    .query()
                    .flag2
            };
        (store, hdrless)
    };
    let (desc, natts) = unsafe { u_pg_rel_desc(host, !store.is_null()) }?;
    Ok((store, desc, hdrless, natts))
}
pub(crate) unsafe fn u_pg_rel_desc(
    host: *mut HostRel,
    has_store: bool,
) -> Result<(*mut sift_pg_table::types::CSiftF2Store, c_int), sift_host::SiftError> {
    let rm = call_host_init(
        leaf::primitives::RelationGetDescr::new(host.cast()),
        |r, e| unsafe { r.call(e) },
    )?;
    Ok((
        rm.arg1.cast(),
        if has_store { rm.index0 } else { rm.index2 },
    ))
}
pub(crate) unsafe fn u_pg_where_estate(u: *const CUnRun) -> *mut sift_abi::PgExecutorState {
    let a = unsafe { leaf::custom_scan::AggMemberPath::new(true, u as *mut _).query() };
    a.arg0.cast()
}
pub(crate) unsafe fn u_pg_elem_pushes<D>(
    x: *const CSiftAggExt,
    star: *mut c_void,
    eqs_out: &mut *const c_void,
    elem: *mut c_int,
    dim: *mut *const D,
    key: *mut c_int,
    push: *mut CSiftStarPush,
    npush_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| {
        let mut a = leaf::custom_scan::AggStarElemPushes::new(
            x as *mut _,
            star.cast(),
            elem.cast(),
            dim.cast(),
            key.cast(),
            push.cast(),
        );
        let st = unsafe { a.call(err) };
        if st == SiftStatus::Ok {
            *eqs_out = a.arg0;
            *npush_out = a.index1;
        }
        st
    })
}
#[inline]
pub(crate) unsafe fn u_pg_elem_leaf_pred(
    el: *const CSiftAggXElem,
    o: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
    n_out: &mut c_int,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggElemLeafPred::new(
                el as *mut _,
                o as *mut _,
                p.cast(),
                v.cast(),
            );
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *n_out = a.index1;
            }
            st
        })
    }
}
pub(crate) unsafe fn u_pg_par_setup(
    cx: *mut sift_abi::HostMemCtx,
    sh: *const c_void,
    pipe: *const CSiftAggPipe,
    plan_active: bool,
    nthreads: i32,
    ncols: i32,
    nel: i32,
    eused: u32,
    left: bool,
    state_bytes: usize,
    sink_bytes: usize,
    un_out: &mut *mut c_void,
    sink_out: &mut *mut c_void,
    ar_out: &mut *mut c_void,
) -> Result<(), sift_host::SiftError> {
    let _mcxt = unsafe { sift_pg_base::pg::PgMcxtGuard::switch(cx.cast()) };
    if !plan_active {
        let unnest = call_host_init(
            scan::NewUnnest::new(
                cx.cast(),
                sh as *mut _,
                pipe as *mut _,
                eused,
                nthreads,
                ncols,
                nel,
                left,
            ),
            |r, e| unsafe { r.call(e) },
        )?;
        *un_out = unnest.state.cast();
    }
    let sink = call_host_init(
        scan::NewGroupSink::new(cx.cast(), sh as *mut _, sink_bytes as u64, nthreads),
        |r, e| unsafe { r.call(e) },
    )?;
    *sink_out = sink.sink.cast();
    let arenas = call_host_init(
        scan::CreateArenas::new(cx.cast(), state_bytes as u64, nthreads),
        |r, e| unsafe { r.call(e) },
    )?;
    *ar_out = arenas.arenas.cast();
    Ok(())
}
#[inline]
pub(crate) unsafe fn u_pg_gsink_finish(
    sink: *mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const c_void),
    ctx: *mut c_void,
    kept_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::custom_scan::AggGsinkFull::new(
                done,
                sink.cast(),
                core::ptr::with_exposed_provenance_mut(fold_fn as usize),
                ctx,
            );
            let st = a.call(err);
            if st == SiftStatus::Ok {
                *kept_out = a.flag0;
            }
            st
        })
    }
}
#[inline]
pub(crate) unsafe fn u_pg_err_rethrow(
    rel: *mut HostRel,
    we: *const c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        crate::call_host_ptr(|err| {
            let mut a = leaf::primitives::ErrRethrow::new(rel.cast(), we.cast_mut());
            a.call(err)
        })
    }
}
pub(crate) unsafe fn u_pg_par_plan_scan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut sift_abi::HostSnap,
    r: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
) -> Result<(), sift_host::SiftError> {
    let is = call_host_init(
        leaf::custom_scan::IndexBeginscan {
            arg0: heap.cast(),
            arg1: index.cast(),
            arg2: snap.cast(),
            ..Default::default()
        },
        |req, e| unsafe { req.call(e) },
    )?;
    let scan = is.arg0;
    let res = call_host_init(
        leaf::preaggregate::IndexRescan::new(scan.cast()),
        |req, e| unsafe { req.call(e) },
    )
    .and_then(|_| {
        call_host_init(
            leaf::custom_scan::F2ScanSetScopeRouter {
                value0: bytes as u64,
                arg0: scan.cast(),
                arg1: r as *mut _,
                arg2: out.cast(),
                arg3: emit.cast_mut(),
                arg4: arg,
            },
            |req, e| unsafe { req.call(e) },
        )
        .map(drop)
    });
    let _es = unsafe { leaf::custom_scan::IndexEndscan::new(scan.cast()).query() };
    res
}
