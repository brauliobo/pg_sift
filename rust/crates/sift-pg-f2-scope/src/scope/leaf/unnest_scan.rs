use super::unnest_plan::u_pg_node_unpack;
use super::{host_call, host_run, mut_raw, opt_mut_raw, opt_raw, opt_slice_raw, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::{
    CSiftParPlan, CSiftStarPush, CUHeapIter, CUNodeInfo, CUnRun, UN_BQ_RELID, UN_NODE_CONST, UN_NODE_PARAM, UN_NODE_VAR,
};
use crate::shared::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem, CSiftStrView, CSiftVec, SiftColPred};
use core::ffi::{c_int, c_void};
use core::ptr;
use leaf::custom_scan as scan;
use sift_abi::agg::{SIFT_VEC_LEN, SVEC_STRVIEW};
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::leaf;
unsafe extern "C" {
    pub(crate) fn sift_f2agg_unnest_qual(
        run: *mut sift_abi::handles::UnRun,
        tid: u64,
        found: *mut bool,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}
pub(crate) fn u_pg_try_col_read(
    u: &mut CUnRun,
    p: c_int,
    row: u32,
    read_fn: unsafe extern "C" fn(*mut CUnRun, c_int, u32, *mut SiftErrBuf) -> SiftStatus,
    ed_out: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        host_run!(leaf::custom_scan::PgCaptureError::new(
            mut_raw(u),
            mut_raw(ed_out),
            core::ptr::with_exposed_provenance_mut(read_fn as usize),
            p,
            row,
        ))
    }
}
pub(crate) fn u_pg_heap_open(
    u: &CUnRun,
    s: c_int,
    h: &mut CUHeapIter,
    catch_err: bool,
    ferr: Option<&mut *mut c_void>,
) -> Result<(), SiftError> {
    let ust = &u.st[s as usize];
    let ferr_p: *mut c_void = opt_mut_raw(ferr);
    unsafe {
        let (d, isnull) = if !ust.arr.is_null() {
            let ev = host_call!(leaf::custom_scan::ExecEvalExprSwitchContext::new(ust.arr.cast(), u.econtext.cast()))?;
            (ev.value0, ev.flag0)
        } else {
            let vet_slot = u.vet.slot;
            let mut out = (0u64, false);
            sift_pg_base::guard::call_host(|err| {
                let (st, dv, nl) =
                    crate::host::pg_slot_getattr(&*vet_slot.cast::<sift_abi::HostSlot>(), i32::from(ust.heap_att), err);
                out = (dv, nl);
                st
            })?;
            out
        };
        *h = CUHeapIter { st: &raw const u.st[s as usize], it: ptr::null_mut(), done: isnull, _pad: [0; 7] };
        if !isnull {
            if !ust.rec.is_null() {
                return host_run!(leaf::custom_scan::AggRecfnOpen::new(
                    d,
                    ust.rec.cast(),
                    *(&raw const u.rmt).cast::<*mut c_void>().add(1).cast(),
                    (if catch_err { ferr_p } else { ptr::null_mut() }).cast(),
                ));
            }
            let el = &*ust.el;
            let ai = host_call!(leaf::primitives::ArrayCreateIterator::new(
                el.r#type,
                i32::from(ust.typlen),
                i32::from(ust.typalign),
                ust.typbyval,
                d,
            ))?;
            h.it = ai.arg0.cast();
        }
    }
    Ok(())
}
pub(crate) fn u_pg_heap_next(u: &CUnRun, h: &CUHeapIter, ev0: &mut CSiftVec, n_out: &mut u32) -> Result<(), SiftError> {
    unsafe {
        let ust = &*h.st;
        if !ust.rec.is_null() {
            let rn = host_call!(leaf::custom_scan::AggRecfnNext::new(ust.rec.cast(), u.ccx.cast(), mut_raw(ev0),))?;
            *n_out = rn.oid0;
            return Ok(());
        }
        let el_type = (*ust.el).r#type;
        let is_str = ust.etype[0] == SVEC_STRVIEW;
        let mut n = 0u32;
        while n < SIFT_VEC_LEN as u32 {
            let it = host_call!(leaf::primitives::ArrayIterate::new(h.it.cast()))?;
            if !it.flag0 {
                break;
            }
            if !it.flag1 {
                *ev0.valid_mut_ptr().add((n >> 6) as usize) |= 1u64 << (n & 63);
                if is_str {
                    let dt = host_call!(leaf::primitives::PgDetoastDatumPacked::new(3, it.value0))?;
                    *ev0.data_mut_ptr().cast::<CSiftStrView>().add(n as usize) =
                        crate::host::sift_vx_strview(dt.arg0.cast(), dt.oid0);
                } else {
                    let v = if el_type == INT2OID {
                        i64::from(it.value0 as i16)
                    } else if el_type == INT4OID {
                        i64::from(it.value0 as i32)
                    } else {
                        it.value0 as i64
                    };
                    ev0.data_mut_ptr().cast::<i64>().add(n as usize).write_unaligned(v);
                }
            }
            n += 1;
        }
        *n_out = n;
    }
    Ok(())
}
pub(crate) fn u_pg_heap_late_keep(
    u: &mut CUnRun,
    ev: &mut [CSiftVec],
    nel: u32,
    keep_out: &mut *const u64,
    late_out: &mut *mut *mut c_void,
) -> Result<(), SiftError> {
    *keep_out = unsafe {
        host_call!(leaf::custom_scan::AggLateKeep::new(nel, mut_raw(u), ev.as_mut_ptr().cast(), mut_raw(late_out),))
    }?
    .arg0
    .cast();
    Ok(())
}
pub(crate) fn u_pg_emit_late(
    u: &mut CUnRun,
    fact: &[CSiftVec],
    ev: Option<&[CSiftVec]>,
    row: u32,
    read: Option<&[*mut c_void]>,
    ferr: Option<&c_void>,
    kind: c_int,
    estg: c_int,
) -> Result<(), SiftError> {
    unsafe {
        host_run!(leaf::custom_scan::UnEmitLateRow {
            index1: kind,
            index2: estg,
            oid1: row,
            arg0: mut_raw(u),
            arg1: slice_raw(fact),
            arg2: opt_slice_raw(ev),
            arg3: opt_slice_raw(read),
            arg4: ferr.map_or(ptr::null_mut(), |p| ref_raw(p)),
        })
    }
}
pub(crate) fn u_pg_pipe_gated<T>(
    u: &mut CUnRun,
    g: &mut CSiftAggPipeGate,
    read: Option<&[*mut c_void]>,
    set_raise: bool,
    run_fn: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_arg: &mut T,
) -> Result<(), SiftError> {
    unsafe {
        host_run!(leaf::custom_scan::AggPipeGated::new(
            set_raise,
            mut_raw(u),
            mut_raw(g),
            opt_slice_raw(read),
            core::ptr::with_exposed_provenance_mut(run_fn as usize),
            mut_raw(run_arg),
        ))
    }
}
pub(crate) fn u_pg_heap_val(
    es: Option<&sift_abi::PgExplainState>,
    ec: Option<&c_void>,
    slot: Option<&sift_abi::HostSlot>,
    att: i16,
    t: u32,
    valid_out: &mut bool,
    iout: &mut i64,
    fout: &mut f64,
) -> Result<(), SiftError> {
    let (d, isnull) = unsafe {
        if let Some(es) = es {
            let ev = host_call!(leaf::custom_scan::ExecEvalExprSwitchContext::new(es.as_ptr().cast(), opt_raw(ec)))?;
            (ev.value0, ev.flag0)
        } else {
            let ga = host_call!(leaf::custom_scan::SlotGetattr::new(i32::from(att), opt_raw(slot)))?;
            (ga.value0, ga.flag0)
        }
    };
    *valid_out = !isnull;
    if !isnull {
        if es.is_some() {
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
    Ok(())
}
pub(crate) fn u_pg_recfn_values(
    rec: &mut c_void,
    cx: &sift_abi::HostMemCtx,
    ev: &mut [CSiftVec],
    nel: u32,
    late: &mut *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        host_run!(leaf::custom_scan::AggRecfnValues::new(
            nel,
            mut_raw(rec),
            cx.as_ptr().cast(),
            ev.as_mut_ptr().cast(),
            mut_raw(late),
        ))
    }
}
pub(crate) fn u_pg_row_test_one(
    tests: &mut c_void,
    k: c_int,
    ev: &[CSiftVec],
    nel: u32,
    outer: &[CSiftVec],
    fv: &[CSiftVec],
    row: u32,
    late: Option<&*mut c_void>,
    catch_err: bool,
    ferr: Option<&mut *mut c_void>,
    yes_out: &mut bool,
) -> Result<(), SiftError> {
    *yes_out = unsafe {
        host_call!(leaf::custom_scan::AggRowTestOne {
            index1: k,
            oid1: nel,
            oid2: row,
            flag0: catch_err,
            arg0: mut_raw(tests),
            arg1: slice_raw(ev),
            arg2: slice_raw(outer),
            arg3: slice_raw(fv),
            arg4: late.map_or(ptr::null_mut(), |p| ref_raw(p)),
            arg5: ferr.map_or(ptr::null_mut(), |p| mut_raw(p)),
        })
    }?
    .flag0;
    Ok(())
}
pub(crate) fn u_pg_eval_rhs(
    es: Option<&sift_abi::PgExecutorState>,
    rhs: Option<&c_void>,
) -> Result<Option<(u32, usize, bool)>, SiftError> {
    let rhs_p = rhs.map_or(ptr::null(), ptr::from_ref);
    let mut ni = CUNodeInfo::default();
    u_pg_node_unpack(unsafe { rhs_p.cast::<sift_abi::PgNode>().as_ref() }, true, &mut ni);
    if ni.kind == UN_NODE_CONST {
        return Ok(Some((ni.oid, ni.val, ni.b1)));
    }
    let Some(es) = es.filter(|_| ni.kind == UN_NODE_PARAM) else { return Ok(None) };
    let a = unsafe { host_call!(leaf::custom_scan::ExecEvalExpr::new(2, es.as_ptr().cast(), rhs_p as *mut _)) }?;
    Ok(a.flag0.then_some((a.oid0, a.value0 as usize, a.flag1)))
}
pub(crate) fn u_pg_att_map(
    host: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    node: Option<&c_void>,
    bq: bool,
) -> i16 {
    let node_p = node.map_or(ptr::null(), ptr::from_ref);
    let mut var = CUNodeInfo::default();
    unsafe {
        u_pg_node_unpack(node_p.cast::<sift_abi::PgNode>().as_ref(), true, &mut var);
        if var.kind != UN_NODE_VAR || var.i2 < 1 || (bq && (var.i1 != UN_BQ_RELID || !var.b1)) {
            return 0;
        }
        let varattno = var.i2;
        let rm = leaf::primitives::RelationGetDescr::new(host.as_ptr().cast()).query();
        let natts = if store.is_some() { rm.index0 } else { rm.index2 };
        if store.is_some() {
            if varattno > natts {
                return 0;
            }
            let at = leaf::primitives::TupleDescAttr::new(9, varattno, rm.arg1).query();
            return if !at.flag2 { varattno as i16 } else { 0 };
        }
        if !bq {
            return if varattno <= natts { varattno as i16 } else { 0 };
        }
        let index_keys: *const i16 = rm.arg3.cast();
        let indkeys = crate::guard::opt_slice(index_keys, natts.max(0) as usize);
        indkeys.iter().position(|&key| i32::from(key) == varattno).map_or(0, |i| (i + 1) as i16)
    }
}
pub(crate) fn u_pg_op_strategy(
    host: *mut HostRel,
    store: *const sift_pg_table::types::CSiftF2Store,
    att: i16,
    opno: u32,
) -> Result<c_int, SiftError> {
    let mut req = leaf::primitives::OidIsValid3013::new(13, opno, i32::from(att), host.cast());
    req.arg1 = store as *mut _;
    unsafe {
        let query = host_call!(req)?;
        let fam = query.oid0;
        let mut strat = query.index1;
        if strat == 0 && fam != 0 {
            strat = host_call!(leaf::primitives::AggQualPrivateStrategy::new(10, fam, opno, true))?.index0;
        }
        Ok(strat)
    }
}
pub(crate) fn u_pg_text_strategy(opno: u32) -> Result<c_int, SiftError> {
    let req = leaf::primitives::AggQualPrivateStrategy {
        oid0: 10,
        oid1: TEXTOID,
        oid2: opno,
        flag0: true,
        ..Default::default()
    };
    Ok(unsafe { host_call!(req) }?.index0)
}
pub(crate) fn u_pg_commutator(opno: u32) -> Result<u32, SiftError> {
    Ok(unsafe { host_call!(leaf::primitives::GetCommutator::new(8, opno)) }?.oid0)
}
pub(crate) fn u_pg_get_opcode(opno: u32) -> u32 {
    unsafe { leaf::primitives::GetOpcode::new(9, opno).query() }.oid0
}
pub(crate) fn u_pg_key_value_text(rv: usize, val: &mut SiftColValue) -> Result<(), SiftError> {
    unsafe { host_run!(leaf::custom_scan::KeyValue::new(rv as u64, mut_raw(val))) }
}
pub(crate) fn u_pg_array_len(datum: usize) -> Result<usize, SiftError> {
    let mut req = leaf::primitives::ArrayGetNitems::default();
    req.value0 = datum as u64;
    Ok(unsafe { host_call!(req) }?.index0 as usize)
}
pub(crate) fn u_pg_array_values(datum: usize) -> Result<(u32, Vec<usize>), SiftError> {
    let mut req = leaf::primitives::DatumGetArrayTypeP::default();
    req.value0 = datum as u64;
    let (oid, values) = unsafe {
        let a = host_call!(req)?;
        let n = a.index0.max(0) as usize;
        let datums: *const usize = a.arg0.cast();
        let is_null: *const bool = a.arg1.cast();
        let elems = crate::guard::opt_slice(datums, n);
        let nulls = crate::guard::opt_slice(is_null, n);
        (a.oid0, elems.iter().zip(nulls).filter_map(|(&v, &null)| (!null).then_some(v)).collect())
    };
    Ok((oid, values))
}
pub(crate) fn u_pg_make_array(elemtype: u32, vals: &mut [usize]) -> Result<Option<(u32, usize)>, SiftError> {
    unsafe {
        let at = host_call!(leaf::primitives::GetArrayType::new(2, elemtype))?.oid0;
        if at == 0 {
            return Ok(None);
        }
        let mut req = leaf::primitives::ConstructArray::default();
        req.oid1 = elemtype;
        req.index0 = vals.len() as c_int;
        req.arg0 = vals.as_mut_ptr().cast();
        let a = host_call!(req)?;
        Ok(Some((at, a.value0 as usize)))
    }
}
pub(crate) fn u_pg_rel_meta(
    host: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    open_store: bool,
) -> Result<(*const sift_pg_table::types::CSiftF2Store, *mut sift_pg_table::types::CSiftF2Store, bool, c_int), SiftError>
{
    let store_p = store.map_or(ptr::null(), ptr::from_ref);
    let (store, hdrless, desc, natts) = unsafe {
        let (store, hdrless) = if open_store {
            let sm = host_call!(leaf::primitives::F2StoreOpen::new(host.as_ptr().cast(), true))?;
            (sm.arg3.cast_const().cast(), sm.flag2)
        } else {
            let hdrless =
                !store_p.is_null() && leaf::primitives::F2StoreOpen::new(host.as_ptr().cast(), true).query().flag2;
            (store_p, hdrless)
        };
        let (desc, natts) = u_pg_rel_desc(host, !store.is_null())?;
        (store, hdrless, desc, natts)
    };
    Ok((store, desc, hdrless, natts))
}
pub(crate) fn u_pg_rel_desc(
    host: &HostRel,
    has_store: bool,
) -> Result<(*mut sift_pg_table::types::CSiftF2Store, c_int), SiftError> {
    let rm = unsafe { host_call!(leaf::primitives::RelationGetDescr::new(host.as_ptr().cast())) }?;
    Ok((rm.arg1.cast(), if has_store { rm.index0 } else { rm.index2 }))
}
pub(crate) fn u_pg_where_estate(u: &CUnRun) -> *mut sift_abi::PgExecutorState {
    let a = unsafe { leaf::custom_scan::AggMemberPath::new(true, ref_raw(u)).query() };
    a.arg0.cast()
}
pub(crate) fn u_pg_elem_pushes<D>(
    x: &CSiftAggExt,
    star: &mut c_void,
    eqs_out: &mut *const c_void,
    elem: &mut [c_int],
    dim: &mut [*const D],
    key: &mut [c_int],
    push: &mut [CSiftStarPush],
    npush_out: &mut c_int,
) -> Result<(), SiftError> {
    let a = unsafe {
        host_call!(leaf::custom_scan::AggStarElemPushes::new(
            ref_raw(x),
            mut_raw(star),
            elem.as_mut_ptr().cast(),
            dim.as_mut_ptr().cast(),
            key.as_mut_ptr().cast(),
            push.as_mut_ptr().cast(),
        ))
    }?;
    *eqs_out = a.arg0;
    *npush_out = a.index1;
    Ok(())
}
pub(crate) fn u_pg_elem_leaf_pred(
    el: &CSiftAggXElem,
    o: &c_void,
    p: &mut SiftColPred,
    v: &mut SiftColValue,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    *n_out = unsafe {
        host_call!(leaf::custom_scan::AggElemLeafPred::new(ref_raw(el), ref_raw(o), mut_raw(p), mut_raw(v),))
    }?
    .index1;
    Ok(())
}
pub(crate) fn u_pg_par_setup<S>(
    cx: &sift_abi::HostMemCtx,
    sh: &S,
    pipe: &CSiftAggPipe,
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
) -> Result<(), SiftError> {
    let cx_p = cx.as_ptr();
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast());
        if !plan_active {
            let unnest = host_call!(scan::NewUnnest::new(
                cx_p.cast(),
                ref_raw(sh),
                ref_raw(pipe),
                eused,
                nthreads,
                ncols,
                nel,
                left
            ))?;
            *un_out = unnest.state.cast();
        }
        let sink = host_call!(scan::NewGroupSink::new(cx_p.cast(), ref_raw(sh), sink_bytes as u64, nthreads))?;
        *sink_out = sink.sink.cast();
        let arenas = host_call!(scan::CreateArenas::new(cx_p.cast(), state_bytes as u64, nthreads))?;
        *ar_out = arenas.arenas.cast();
    }
    Ok(())
}
pub(crate) fn u_pg_gsink_finish<T>(
    sink: &mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const c_void),
    ctx: &mut T,
    kept_out: &mut bool,
) -> Result<(), SiftError> {
    *kept_out = unsafe {
        host_call!(leaf::custom_scan::AggGsinkFull::new(
            done,
            mut_raw(sink),
            core::ptr::with_exposed_provenance_mut(fold_fn as usize),
            mut_raw(ctx),
        ))
    }?
    .flag0;
    Ok(())
}
pub(crate) fn u_pg_err_rethrow(rel: &HostRel, we: &c_void) -> Result<(), SiftError> {
    unsafe { host_run!(leaf::primitives::ErrRethrow::new(rel.as_ptr().cast(), ref_raw(we))) }
}
pub(crate) fn u_pg_par_plan_scan(
    heap: &HostRel,
    index: &HostRel,
    snap: &sift_abi::HostSnap,
    r: Option<&c_void>,
    bytes: usize,
    emit: Option<&c_void>,
    arg: Option<&mut c_void>,
    out: Option<&mut CSiftParPlan>,
) -> Result<(), SiftError> {
    unsafe {
        let scan = host_call!(leaf::custom_scan::IndexBeginscan {
            arg0: heap.as_ptr().cast(),
            arg1: index.as_ptr().cast(),
            arg2: snap.as_ptr().cast(),
            ..Default::default()
        })?
        .arg0;
        let res = host_run!(leaf::preaggregate::IndexRescan::new(scan.cast())).and_then(|()| {
            host_run!(leaf::custom_scan::F2ScanSetScopeRouter {
                value0: bytes as u64,
                arg0: scan.cast(),
                arg1: r.map_or(ptr::null_mut(), |p| ref_raw(p)),
                arg2: out.map_or(ptr::null_mut(), |p| mut_raw(p)),
                arg3: emit.map_or(ptr::null_mut(), |p| ref_raw(p)),
                arg4: opt_mut_raw(arg),
            })
        });
        let _es = leaf::custom_scan::IndexEndscan::new(scan.cast()).query();
        res
    }
}
