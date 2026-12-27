use core::ffi::{c_int, c_void};
use core::ptr;
use sift_pg_f2_storage::storage::leaf_bridge as leaf;

use sift_abi::agg::{SIFT_VEC_LEN, SVEC_STRVIEW};
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};

use crate::f2::scope::unnest::run::abi::{CSiftParPlan, CSiftStarPush, CUHeapIter, CUnRun};
use crate::host::call_a;
use crate::host::call_c;
use crate::host::pg_mcxt_switch;
use crate::shared::A_ARRAY_OP;
use crate::shared::A_TYPE_OP;
use crate::shared::CSiftAggExt;
use crate::shared::CSiftAggPipe;
use crate::shared::CSiftAggPipeGate;
use crate::shared::CSiftAggXElem;
use crate::shared::CSiftStrView;
use crate::shared::CSiftVec;
use crate::shared::F2AggLeafArgs;
use crate::shared::SiftColPred;
use sift_pg_core::sys::root::col::abi::SiftColValue;

unsafe extern "C" {
    pub(crate) fn sift_f2agg_unnest_qual(
        run: *mut CUnRun,
        tid: u64,
        found: *mut bool,
        kept: *mut bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

pub(crate) unsafe fn u_pg_try_col_read(
    u: *mut CUnRun,
    p: c_int,
    row: u32,
    read_fn: unsafe extern "C" fn(*mut CUnRun, c_int, u32, *mut SiftErrBuf) -> SiftStatus,
    ed_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::PgCaptureError::new(
        u.cast(),
        ed_out.cast(),
        (read_fn as usize as *mut c_void).cast(),
        p,
        row,
    );
    unsafe { a.call(err) }
}

pub(crate) unsafe fn u_pg_heap_open(
    u: *mut CUnRun,
    s: c_int,
    h: *mut CUHeapIter,
    catch_err: bool,
    ferr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &*u };
    let ust = &ur.st[s as usize];
    let (d, isnull) = if !ust.arr.is_null() {
        let mut ev = leaf::custom_scan_pg::ExecEvalExprSwitchContext::new(
            ust.arr.cast(),
            ur.econtext.cast(),
        );
        crate::try_status!(unsafe { ev.call(err) });
        (ev.value0, ev.flag0)
    } else {
        let vet_slot = ur.vet.slot;
        let (st, dv, nl) =
            unsafe { crate::host::pg_slot_getattr(vet_slot, i32::from(ust.heap_att), err) };
        if st != SiftStatus::Ok {
            return st;
        }
        (dv, nl)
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
            let mut ro = leaf::custom_scan_pg::AggRecfnOpen::new(
                d,
                ust.rec.cast(),
                (unsafe { *(&raw const ur.rmt).cast::<*mut c_void>().add(1) }).cast(),
                (if catch_err { ferr } else { ptr::null_mut() }).cast(),
            );
            return unsafe { ro.call(err) };
        }
        let el = unsafe { &*ust.el };
        let mut ai = leaf::primitives_pg::ArrayCreateIterator::new(
            el.r#type,
            i32::from(ust.typlen),
            i32::from(ust.typalign),
            ust.typbyval,
            d,
        );
        crate::try_status!(unsafe { ai.call(err) });
        unsafe { (*h).it = ai.arg0 };
    }
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_heap_next(
    u: *mut CUnRun,
    h: *mut CUHeapIter,
    ev: *mut CSiftVec,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = unsafe { &*u };
    let hr = unsafe { &*h };
    let ust = unsafe { &*hr.st };
    if !ust.rec.is_null() {
        let mut rn =
            leaf::custom_scan_pg::AggRecfnNext::new(ust.rec.cast(), ur.ccx.cast(), ev.cast());
        let st = unsafe { rn.call(err) };
        if st == SiftStatus::Ok {
            *n_out = rn.oid0;
        }
        return st;
    }
    let el_type = unsafe { (*ust.el).r#type };
    let is_str = ust.etype[0] == SVEC_STRVIEW;
    let ev0 = unsafe { &mut *ev };
    let mut n = 0u32;
    while n < SIFT_VEC_LEN as u32 {
        let mut it = leaf::primitives_pg::ArrayIterate::new(hr.it.cast());
        crate::try_status!(unsafe { it.call(err) });
        if !it.flag0 {
            break;
        }
        if !it.flag1 {
            unsafe { *ev0.valid.add((n >> 6) as usize) |= 1u64 << (n & 63) };
            if is_str {
                let mut dt = leaf::primitives_pg::PgDetoastDatumPacked::new(3, it.value0);
                crate::try_status!(unsafe { dt.call(err) });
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
                unsafe { *ev0.data.cast::<i64>().add(n as usize) = v };
            }
        }
        n += 1;
    }
    *n_out = n;
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_heap_late_keep(
    u: *mut CUnRun,
    ev: *mut CSiftVec,
    nel: u32,
    keep_out: *mut *const u64,
    late_out: *mut *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggLateKeep::new(nel, u.cast(), ev.cast(), late_out.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *keep_out = a.arg0.cast() };
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_emit_late(
    u: *mut CUnRun,
    fact: *const CSiftVec,
    ev: *const CSiftVec,
    row: u32,
    read: *const *mut c_void,
    ferr: *mut c_void,
    kind: c_int,
    estg: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::UnEmitLateRow {
        index1: kind,
        index2: estg,
        oid1: row,
        arg0: u.cast(),
        arg1: fact.cast_mut().cast(),
        arg2: ev.cast_mut().cast(),
        arg3: read.cast_mut().cast(),
        arg4: ferr.cast(),
    };
    unsafe { a.call(err) }
}

pub(crate) unsafe fn u_pg_pipe_gated(
    u: *mut CUnRun,
    g: *mut CSiftAggPipeGate,
    read: *const *mut c_void,
    set_raise: bool,
    run_fn: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_arg: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggPipeGated::new(
        set_raise,
        u.cast(),
        g.cast(),
        read.cast_mut().cast(),
        (run_fn as usize as *mut c_void).cast(),
        run_arg.cast(),
    );
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_heap_val(
    es: *mut c_void,
    ec: *mut c_void,
    slot: *mut c_void,
    att: i16,
    t: u32,
    valid_out: &mut bool,
    iout: *mut i64,
    fout: *mut f64,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (d, isnull) = if !es.is_null() {
        let mut ev = leaf::custom_scan_pg::ExecEvalExprSwitchContext::new(es.cast(), ec.cast());
        crate::try_status!(unsafe { ev.call(err) });
        (ev.value0, ev.flag0)
    } else {
        let mut ga = leaf::custom_scan_pg::SlotGetattr::new(i32::from(att), slot.cast());
        crate::try_status!(unsafe { ga.call(err) });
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
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_recfn_values(
    rec: *mut c_void,
    cx: *mut c_void,
    ev: *mut CSiftVec,
    nel: u32,
    late: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggRecfnValues::new(
        nel,
        rec.cast(),
        cx.cast(),
        ev.cast(),
        late.cast(),
    );
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggRowTestOne {
        index1: k,
        oid1: nel,
        oid2: row,
        flag0: catch_err,
        arg0: tests.cast(),
        arg1: ev.cast_mut().cast(),
        arg2: outer.cast_mut().cast(),
        arg3: fv.cast_mut().cast(),
        arg4: late.cast_mut().cast(),
        arg5: ferr.cast(),
    };
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *yes_out = a.flag0 };
    }
    st
}

pub(crate) unsafe fn u_pg_eval_param(
    es: *mut c_void,
    rhs: *const c_void,
    typid: *mut u32,
    val: *mut usize,
    isnull: *mut bool,
    ok_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::ExecEvalExpr::new(2, es.cast(), rhs.cast_mut().cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *ok_out = a.flag0;
            if a.flag0 {
                *typid = a.oid0;
                *val = a.value0 as usize;
                *isnull = a.flag1;
            }
        }
    }
    st
}

pub(crate) unsafe fn u_pg_att_map(
    host: *mut c_void,
    store: *const c_void,
    varattno: c_int,
    bq: bool,
) -> i16 {
    let rm = unsafe { leaf::primitives_pg::RelationGetDescr::new(host.cast()).query() };
    let natts = if !store.is_null() {
        rm.index0
    } else {
        rm.index2
    };
    if !store.is_null() {
        if varattno < 1 || varattno > natts {
            return 0;
        }
        let at = unsafe {
            leaf::primitives_pg::TupleDescAttr::new(9, varattno, (rm.arg1).cast()).query()
        };
        return if !at.flag2 { varattno as i16 } else { 0 };
    }
    if !bq {
        return if varattno >= 1 && varattno <= natts {
            varattno as i16
        } else {
            0
        };
    }
    let indkeys: *const i16 = rm.arg3.cast();
    for i in 0..natts {
        if i32::from(unsafe { *indkeys.add(i as usize) }) == varattno {
            return (i + 1) as i16;
        }
    }
    0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_op_strategy(
    host: *mut c_void,
    store: *const c_void,
    att: i16,
    opno: u32,
    text_def: bool,
    comm_out: *mut u32,
    strat_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if !comm_out.is_null() {
        let mut cm = leaf::primitives_pg::GetCommutator::new(8, opno);
        crate::try_status!(unsafe { cm.call(err) });
        unsafe { *comm_out = cm.oid0 };
    }
    let mut a = F2AggLeafArgs::default();
    if text_def {
        a.w[0] = 10;
        a.w[1] = TEXTOID;
        a.w[2] = opno;
        a.b[0] = true;
        let st = unsafe { call_a(A_TYPE_OP, &mut a, err) };
        if st == SiftStatus::Ok {
            *strat_out = a.s[0];
        }
        return st;
    }
    a.w[0] = 13;
    a.w[1] = opno;
    a.s[0] = i32::from(att);
    a.p[0] = host;
    a.p[1] = store.cast_mut();
    crate::try_status!(unsafe { call_a(A_TYPE_OP, &mut a, err) });
    let fam = a.w[0];
    let mut strat = a.s[1];
    if strat == 0 && fam != 0 {
        let mut pr = leaf::primitives_pg::AggQualPrivateStrategy::new(10, fam, opno, true);
        crate::try_status!(unsafe { pr.call(err) });
        strat = pr.index0;
    }
    *strat_out = strat;
    SiftStatus::Ok
}

pub(crate) unsafe fn u_pg_get_opcode(opno: u32) -> u32 {
    let a = unsafe { leaf::primitives_pg::GetOpcode::new(9, opno).query() };
    a.oid0
}

pub(crate) unsafe fn u_pg_key_value_text(
    rv: usize,
    val: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::KeyValue::new(rv as u64, val.cast());
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_where_array_ops(
    mode: c_int,
    arr_in: usize,
    elemtype: u32,
    vals_in: *mut usize,
    nvals_in: c_int,
    et_out: &mut u32,
    vals_out: *mut *mut usize,
    nulls_out: *mut *mut bool,
    n_out: &mut c_int,
    arr_out: &mut usize,
    at_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = F2AggLeafArgs::default();
    match mode {
        2 => {
            a.w[0] = 3;
            a.u[0] = arr_in as u64;
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                *n_out = a.s[0];
            }
            st
        }
        0 => {
            a.u[0] = arr_in as u64;
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                unsafe {
                    *vals_out = a.p[0].cast();
                    *nulls_out = a.p[1].cast();
                    *n_out = a.s[0];
                    *et_out = a.w[0];
                }
            }
            st
        }
        _ => {
            let mut at = leaf::primitives_pg::GetArrayType::new(2, elemtype);
            crate::try_status!(unsafe { at.call(err) });
            *at_out = at.oid0;
            if at.oid0 == 0 {
                return SiftStatus::Ok;
            }
            a.w[0] = 2;
            a.w[1] = elemtype;
            a.s[0] = nvals_in;
            a.p[0] = vals_in.cast();
            let st = unsafe { call_a(A_ARRAY_OP, &mut a, err) };
            if st == SiftStatus::Ok {
                *arr_out = a.u[0] as usize;
            }
            st
        }
    }
}

pub(crate) unsafe fn u_pg_rel_meta(
    host: *mut c_void,
    store_io: *mut *const c_void,
    open_store: bool,
    td_out: *mut *mut c_void,
    hdrless_out: *mut bool,
    natts_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if open_store {
        let mut sm = leaf::primitives_pg::F2StoreOpen::new(host.cast(), true);
        crate::try_status!(unsafe { sm.call(err) });
        unsafe { *store_io = sm.arg3 };
        if !hdrless_out.is_null() {
            unsafe { *hdrless_out = sm.flag2 };
        }
    } else if !hdrless_out.is_null() {
        let st_p = unsafe { *store_io };
        if st_p.is_null() {
            unsafe { *hdrless_out = false };
        } else {
            let mut sm = leaf::primitives_pg::F2StoreOpen::new(host.cast(), true);
            unsafe { sm.call(err) };
            unsafe { *hdrless_out = sm.flag2 };
        }
    }
    let mut rm = leaf::primitives_pg::RelationGetDescr::new(host.cast());
    let st = unsafe { rm.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            if !td_out.is_null() {
                *td_out = rm.arg1;
            }
            if !natts_out.is_null() {
                *natts_out = if !(*store_io).is_null() {
                    rm.index0
                } else {
                    rm.index2
                };
            }
        }
    }
    st
}

pub(crate) unsafe fn u_pg_where_estate(u: *const CUnRun) -> *mut c_void {
    let a = unsafe { leaf::custom_scan_pg::AggMemberPath::new(true, u.cast_mut().cast()).query() };
    a.arg0
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_elem_pushes<D>(
    x: *const CSiftAggExt,
    star: *mut c_void,
    eqs_out: *mut *const c_void,
    elem: *mut c_int,
    dim: *mut *const D,
    key: *mut c_int,
    push: *mut CSiftStarPush,
    npush_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggStarElemPushes::new(
        x.cast_mut().cast(),
        star.cast(),
        elem.cast(),
        dim.cast(),
        key.cast(),
        push.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            *eqs_out = a.arg0;
            *npush_out = a.index1;
        }
    }
    st
}

pub(crate) unsafe fn u_pg_elem_leaf_pred(
    el: *const CSiftAggXElem,
    o: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggElemLeafPred::new(
        el.cast_mut().cast(),
        o.cast_mut().cast(),
        p.cast(),
        v.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *n_out = a.index1;
    }
    st
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_par_setup(
    cx: *mut c_void,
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
    un_out: *mut *mut c_void,
    sink_out: *mut *mut c_void,
    ar_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let old = unsafe { pg_mcxt_switch(cx.cast()) };
    let setup = |mut args: F2AggLeafArgs, out: *mut *mut c_void| {
        let st = unsafe { call_c(203, &mut args, err) };
        if st == SiftStatus::Ok {
            unsafe { *out = args.p[0] };
        }
        st
    };
    let mut st = SiftStatus::Ok;
    if !plan_active {
        let args = F2AggLeafArgs::default()
            .ss_arr([42, nthreads, ncols, nel])
            .ws_arr([0, eused])
            .bs_arr([left])
            .ptrs((cx, sh.cast_mut(), pipe.cast_mut()));
        st = setup(args, un_out);
    }
    if st == SiftStatus::Ok {
        let args = F2AggLeafArgs::default()
            .ss_arr([43, nthreads])
            .us_arr([sink_bytes as u64])
            .ptrs((cx, sh.cast_mut()));
        st = setup(args, sink_out);
    }
    if st == SiftStatus::Ok {
        let args = F2AggLeafArgs::default()
            .ss_arr([44, nthreads])
            .us_arr([state_bytes as u64])
            .ptrs((cx,));
        st = setup(args, ar_out);
    }
    unsafe { pg_mcxt_switch(old) };
    st
}

pub(crate) unsafe fn u_pg_gsink_finish(
    sink: *mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const c_void),
    ctx: *mut c_void,
    kept_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan_pg::AggGsinkFull::new(
        done,
        sink.cast(),
        (fold_fn as usize as *mut c_void).cast(),
        ctx.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        unsafe { *kept_out = a.flag0 };
    }
    st
}

pub(crate) unsafe fn u_pg_err_rethrow(
    rel: *mut HostRel,
    we: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives_pg::ErrRethrow::new(rel.cast(), we.cast_mut().cast());
    unsafe { a.call(err) }
}

#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn u_pg_par_plan_scan(
    heap: *mut HostRel,
    index: *mut HostRel,
    snap: *mut c_void,
    r: *const c_void,
    bytes: usize,
    emit: *const c_void,
    arg: *mut c_void,
    out: *mut CSiftParPlan,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut is = leaf::custom_scan_pg::IndexBeginscan {
        arg0: heap.cast(),
        arg1: index.cast(),
        arg2: snap.cast(),
        ..Default::default()
    };
    let st = unsafe { is.call(err) };
    if st != SiftStatus::Ok {
        return st;
    }
    let scan = is.arg0;
    let mut rs = leaf::preaggregate_pg::IndexRescan::new(scan.cast());
    let mut st = unsafe { rs.call(err) };
    if st == SiftStatus::Ok {
        let mut pp = leaf::custom_scan_pg::F2ScanSetScopeRouter {
            value0: bytes as u64,
            arg0: scan.cast(),
            arg1: r.cast_mut().cast(),
            arg2: out.cast(),
            arg3: emit.cast_mut().cast(),
            arg4: arg.cast(),
        };
        st = unsafe { pp.call(err) };
    }
    let _es = unsafe { leaf::custom_scan_pg::IndexEndscan::new(scan).query() };
    st
}
