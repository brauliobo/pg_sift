use crate::f2::scope::unnest::run::abi::{CSiftParPlan, CSiftStarPush, CUHeapIter, CUnRun};
use crate::host::{call_a, call_c, pg_mcxt_switch};
use crate::shared::{
    A_ARRAY_OP, A_TYPE_OP, CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem,
    CSiftStrView, CSiftVec, F2AggLeafArgs, SiftColPred,
};
use core::ffi::{c_int, c_void};
use core::ptr;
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
pub(crate) unsafe fn u_pg_try_col_read(
    u: *mut CUnRun,
    p: c_int,
    row: u32,
    read_fn: unsafe extern "C" fn(*mut CUnRun, c_int, u32, *mut SiftErrBuf) -> SiftStatus,
    ed_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::PgCaptureError::new(
        u.cast(),
        ed_out.cast(),
        read_fn as usize as *mut c_void,
        p,
        row,
    );
    unsafe { a.call(err) }
}
pub(crate) unsafe fn u_pg_heap_open(
    u: &CUnRun,
    s: c_int,
    h: *mut CUHeapIter,
    catch_err: bool,
    ferr: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let ur = u;
    let ust = &ur.st[s as usize];
    let (d, isnull) = if !ust.arr.is_null() {
        let mut ev = leaf::custom_scan::ExecEvalExprSwitchContext::new(ust.arr, ur.econtext.cast());
        crate::try_status!(unsafe { ev.call(err) });
        (ev.value0, ev.flag0)
    } else {
        let vet_slot = ur.vet.slot;
        let (st, dv, nl) =
            unsafe { crate::host::pg_slot_getattr(vet_slot.cast(), i32::from(ust.heap_att), err) };
        sift_pg_base::try_status!(st);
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
            let mut ro = leaf::custom_scan::AggRecfnOpen::new(
                d,
                ust.rec,
                unsafe { *(&raw const ur.rmt).cast::<*mut c_void>().add(1) },
                (if catch_err { ferr } else { ptr::null_mut() }).cast(),
            );
            return unsafe { ro.call(err) };
        }
        let el = unsafe { &*ust.el };
        let mut ai = leaf::primitives::ArrayCreateIterator::new(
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
    u: &CUnRun,
    h: &CUHeapIter,
    ev: *mut CSiftVec,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let (ur, hr) = (u, h);
    let ust = unsafe { &*hr.st };
    if !ust.rec.is_null() {
        let mut rn = leaf::custom_scan::AggRecfnNext::new(ust.rec, ur.ccx.cast(), ev.cast());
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
        let mut it = leaf::primitives::ArrayIterate::new(hr.it);
        crate::try_status!(unsafe { it.call(err) });
        if !it.flag0 {
            break;
        }
        if !it.flag1 {
            unsafe { *ev0.valid.add((n >> 6) as usize) |= 1u64 << (n & 63) };
            if is_str {
                let mut dt = leaf::primitives::PgDetoastDatumPacked::new(3, it.value0);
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
    keep_out: &mut *const u64,
    late_out: *mut *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggLateKeep::new(nel, u.cast(), ev.cast(), late_out.cast());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *keep_out = a.arg0.cast();
    }
    st
}
pub(crate) struct UPgEmitLateArgs {
    pub(crate) u: *mut CUnRun,
    pub(crate) fact: *const CSiftVec,
    pub(crate) ev: *const CSiftVec,
    pub(crate) row: u32,
    pub(crate) read: *const *mut c_void,
    pub(crate) ferr: *mut c_void,
    pub(crate) kind: c_int,
    pub(crate) estg: c_int,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_emit_late(
    UPgEmitLateArgs {
        u,
        fact,
        ev,
        row,
        read,
        ferr,
        kind,
        estg,
        err,
    }: UPgEmitLateArgs,
) -> SiftStatus {
    let mut a = leaf::custom_scan::UnEmitLateRow {
        index1: kind,
        index2: estg,
        oid1: row,
        arg0: u.cast(),
        arg1: fact.cast_mut().cast(),
        arg2: ev.cast_mut().cast(),
        arg3: read.cast_mut().cast(),
        arg4: ferr,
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
    let mut a = leaf::custom_scan::AggPipeGated::new(
        set_raise,
        u.cast(),
        g.cast(),
        read.cast_mut().cast(),
        run_fn as usize as *mut c_void,
        run_arg,
    );
    unsafe { a.call(err) }
}
pub(crate) struct UPgHeapValArgs<'a0> {
    pub(crate) es: *mut c_void,
    pub(crate) ec: *mut c_void,
    pub(crate) slot: *mut sift_abi::HostSlot,
    pub(crate) att: i16,
    pub(crate) t: u32,
    pub(crate) valid_out: &'a0 mut bool,
    pub(crate) iout: *mut i64,
    pub(crate) fout: *mut f64,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_heap_val(
    UPgHeapValArgs {
        es,
        ec,
        slot,
        att,
        t,
        valid_out,
        iout,
        fout,
        err,
    }: UPgHeapValArgs<'_>,
) -> SiftStatus {
    let (d, isnull) = if !es.is_null() {
        let mut ev = leaf::custom_scan::ExecEvalExprSwitchContext::new(es, ec);
        crate::try_status!(unsafe { ev.call(err) });
        (ev.value0, ev.flag0)
    } else {
        let mut ga = leaf::custom_scan::SlotGetattr::new(i32::from(att), slot.cast());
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
    cx: *mut sift_abi::HostMemCtx,
    ev: *mut CSiftVec,
    nel: u32,
    late: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggRecfnValues::new(nel, rec, cx.cast(), ev.cast(), late.cast());
    unsafe { a.call(err) }
}
pub(crate) struct UPgRowTestOneArgs {
    pub(crate) tests: *mut c_void,
    pub(crate) k: c_int,
    pub(crate) ev: *const CSiftVec,
    pub(crate) nel: u32,
    pub(crate) outer: *const CSiftVec,
    pub(crate) fv: *const CSiftVec,
    pub(crate) row: u32,
    pub(crate) late: *const *mut c_void,
    pub(crate) catch_err: bool,
    pub(crate) ferr: *mut *mut c_void,
    pub(crate) yes_out: *mut bool,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_row_test_one(
    UPgRowTestOneArgs {
        tests,
        k,
        ev,
        nel,
        outer,
        fv,
        row,
        late,
        catch_err,
        ferr,
        yes_out,
        err,
    }: UPgRowTestOneArgs,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggRowTestOne {
        index1: k,
        oid1: nel,
        oid2: row,
        flag0: catch_err,
        arg0: tests,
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
    typid: &mut u32,
    val: &mut usize,
    isnull: &mut bool,
    ok_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::ExecEvalExpr::new(2, es, rhs.cast_mut());
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *ok_out = a.flag0;
        if a.flag0 {
            *typid = a.oid0;
            *val = a.value0 as usize;
            *isnull = a.flag1;
        }
    }
    st
}
pub(crate) unsafe fn u_pg_att_map(
    host: *mut c_void,
    store: *const sift_pg_table::types::CSiftF2Store,
    varattno: c_int,
    bq: bool,
) -> i16 {
    let rm = unsafe { leaf::primitives::RelationGetDescr::new(host).query() };
    let natts = if !store.is_null() {
        rm.index0
    } else {
        rm.index2
    };
    if !store.is_null() {
        if varattno < 1 || varattno > natts {
            return 0;
        }
        let at = unsafe { leaf::primitives::TupleDescAttr::new(9, varattno, rm.arg1).query() };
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
pub(crate) struct UPgOpStrategyArgs<'a0> {
    pub(crate) host: *mut c_void,
    pub(crate) store: *const sift_pg_table::types::CSiftF2Store,
    pub(crate) att: i16,
    pub(crate) opno: u32,
    pub(crate) text_def: bool,
    pub(crate) comm_out: *mut u32,
    pub(crate) strat_out: &'a0 mut c_int,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_op_strategy(
    UPgOpStrategyArgs {
        host,
        store,
        att,
        opno,
        text_def,
        comm_out,
        strat_out,
        err,
    }: UPgOpStrategyArgs<'_>,
) -> SiftStatus {
    if !comm_out.is_null() {
        let mut cm = leaf::primitives::GetCommutator::new(8, opno);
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
    a.p[1] = store.cast_mut().cast();
    crate::try_status!(unsafe { call_a(A_TYPE_OP, &mut a, err) });
    let fam = a.w[0];
    let mut strat = a.s[1];
    if strat == 0 && fam != 0 {
        let mut pr = leaf::primitives::AggQualPrivateStrategy::new(10, fam, opno, true);
        crate::try_status!(unsafe { pr.call(err) });
        strat = pr.index0;
    }
    *strat_out = strat;
    SiftStatus::Ok
}
pub(crate) fn u_pg_get_opcode(opno: u32) -> u32 {
    let a = unsafe { leaf::primitives::GetOpcode::new(9, opno).query() };
    a.oid0
}
pub(crate) unsafe fn u_pg_key_value_text(
    rv: usize,
    val: *mut SiftColValue,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::KeyValue::new(rv as u64, val.cast());
    unsafe { a.call(err) }
}
pub(crate) struct UPgWhereArrayOpsArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5> {
    pub(crate) mode: c_int,
    pub(crate) arr_in: usize,
    pub(crate) elemtype: u32,
    pub(crate) vals_in: *mut usize,
    pub(crate) nvals_in: c_int,
    pub(crate) et_out: &'a0 mut u32,
    pub(crate) vals_out: &'a1 mut *mut usize,
    pub(crate) nulls_out: &'a2 mut *mut bool,
    pub(crate) n_out: &'a3 mut c_int,
    pub(crate) arr_out: &'a4 mut usize,
    pub(crate) at_out: &'a5 mut u32,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_where_array_ops(
    UPgWhereArrayOpsArgs {
        mode,
        arr_in,
        elemtype,
        vals_in,
        nvals_in,
        et_out,
        vals_out,
        nulls_out,
        n_out,
        arr_out,
        at_out,
        err,
    }: UPgWhereArrayOpsArgs<'_, '_, '_, '_, '_, '_>,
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
                *vals_out = a.p[0].cast();
                *nulls_out = a.p[1].cast();
                *n_out = a.s[0];
                *et_out = a.w[0];
            }
            st
        }
        _ => {
            let mut at = leaf::primitives::GetArrayType::new(2, elemtype);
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
    store_io: &mut *const sift_pg_table::types::CSiftF2Store,
    open_store: bool,
    td_out: *mut *mut sift_pg_table::types::CSiftF2Store,
    hdrless_out: *mut bool,
    natts_out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if open_store {
        let mut sm = leaf::primitives::F2StoreOpen::new(host, true);
        crate::try_status!(unsafe { sm.call(err) });
        *store_io = sm.arg3.cast();
        unsafe { sift_pg_base::guard::write_opt(hdrless_out, sm.flag2) };
    } else if !hdrless_out.is_null() {
        let st_p = *store_io;
        if st_p.is_null() {
            unsafe { *hdrless_out = false };
        } else {
            let mut sm = leaf::primitives::F2StoreOpen::new(host, true);
            unsafe {
                sm.call(err);
                *hdrless_out = sm.flag2;
            }
        }
    }
    let mut rm = leaf::primitives::RelationGetDescr::new(host);
    let st = unsafe { rm.call(err) };
    if st == SiftStatus::Ok {
        unsafe {
            if !td_out.is_null() {
                *td_out = rm.arg1.cast();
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
    let a = unsafe { leaf::custom_scan::AggMemberPath::new(true, u.cast_mut().cast()).query() };
    a.arg0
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggStarElemPushes::new(
        x.cast_mut().cast(),
        star,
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
}
pub(crate) unsafe fn u_pg_elem_leaf_pred(
    el: *const CSiftAggXElem,
    o: *const c_void,
    p: *mut SiftColPred,
    v: *mut SiftColValue,
    n_out: &mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::custom_scan::AggElemLeafPred::new(
        el.cast_mut().cast(),
        o.cast_mut(),
        p.cast(),
        v.cast(),
    );
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *n_out = a.index1;
    }
    st
}
pub(crate) struct UPgParSetupArgs<'a0, 'a1, 'a2> {
    pub(crate) cx: *mut sift_abi::HostMemCtx,
    pub(crate) sh: *const c_void,
    pub(crate) pipe: *const CSiftAggPipe,
    pub(crate) plan_active: bool,
    pub(crate) nthreads: i32,
    pub(crate) ncols: i32,
    pub(crate) nel: i32,
    pub(crate) eused: u32,
    pub(crate) left: bool,
    pub(crate) state_bytes: usize,
    pub(crate) sink_bytes: usize,
    pub(crate) un_out: &'a0 mut *mut c_void,
    pub(crate) sink_out: &'a1 mut *mut c_void,
    pub(crate) ar_out: &'a2 mut *mut c_void,
    pub(crate) err: *mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_par_setup(
    UPgParSetupArgs {
        cx,
        sh,
        pipe,
        plan_active,
        nthreads,
        ncols,
        nel,
        eused,
        left,
        state_bytes,
        sink_bytes,
        un_out,
        sink_out,
        ar_out,
        err,
    }: UPgParSetupArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let old = pg_mcxt_switch(cx);
        let setup = |mut args: F2AggLeafArgs, out: *mut *mut c_void| {
            let st = call_c(203, &mut args, err);
            if st == SiftStatus::Ok {
                *out = args.p[0];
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
        pg_mcxt_switch(old);
        st
    }
}
pub(crate) unsafe fn u_pg_gsink_finish(
    sink: *mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const c_void),
    ctx: *mut c_void,
    kept_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a =
        leaf::custom_scan::AggGsinkFull::new(done, sink, fold_fn as usize as *mut c_void, ctx);
    let st = unsafe { a.call(err) };
    if st == SiftStatus::Ok {
        *kept_out = a.flag0;
    }
    st
}
pub(crate) unsafe fn u_pg_err_rethrow(
    rel: *mut HostRel,
    we: *const c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    let mut a = leaf::primitives::ErrRethrow::new(rel.cast(), we.cast_mut());
    unsafe { a.call(err) }
}
pub(crate) struct UPgParPlanScanArgs<'a0> {
    pub(crate) heap: *mut HostRel,
    pub(crate) index: *mut HostRel,
    pub(crate) snap: *mut sift_abi::HostSnap,
    pub(crate) r: *const c_void,
    pub(crate) bytes: usize,
    pub(crate) emit: *const c_void,
    pub(crate) arg: *mut c_void,
    pub(crate) out: *mut CSiftParPlan,
    pub(crate) err: &'a0 mut SiftErrBuf,
}
pub(crate) unsafe fn u_pg_par_plan_scan(
    UPgParPlanScanArgs {
        heap,
        index,
        snap,
        r,
        bytes,
        emit,
        arg,
        out,
        err,
    }: UPgParPlanScanArgs<'_>,
) -> SiftStatus {
    let mut is = leaf::custom_scan::IndexBeginscan {
        arg0: heap.cast(),
        arg1: index.cast(),
        arg2: snap.cast(),
        ..Default::default()
    };
    let st = unsafe { is.call(err) };
    sift_pg_base::try_status!(st);
    let scan = is.arg0;
    let mut rs = leaf::preaggregate::IndexRescan::new(scan);
    let mut st = unsafe { rs.call(err) };
    if st == SiftStatus::Ok {
        let mut pp = leaf::custom_scan::F2ScanSetScopeRouter {
            value0: bytes as u64,
            arg0: scan,
            arg1: r.cast_mut(),
            arg2: out.cast(),
            arg3: emit.cast_mut(),
            arg4: arg,
        };
        st = unsafe { pp.call(err) };
    }
    let _es = unsafe { leaf::custom_scan::IndexEndscan::new(scan).query() };
    st
}
