use super::unnest_plan::u_pg_node_unpack;
use super::{host_call, host_run, mut_raw, opt_mut_raw, opt_raw, opt_slice_raw, pg_safe_fns, ref_raw, slice_raw};
use crate::f2::scope::unnest::run::abi::{
    CSiftParPlan, CSiftStarPush, CUHeapIter, CUNodeInfo, CUnRun, UN_BQ_RELID, UN_NODE_CONST, UN_NODE_PARAM, UN_NODE_VAR,
};
use crate::shared::{CSiftAggExt, CSiftAggPipe, CSiftAggPipeGate, CSiftAggXElem, CSiftStrView, CSiftVec, SiftColPred};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SVEC_STRVIEW};
use sift_abi::pg::{FLOAT8OID, INT2OID, INT4OID, TEXTOID};
use sift_abi::{HostRel, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::pg::borrow::PgRef;
use sift_pg_base::pg::pg_try_call;
use sift_pg_core::sys::root::col::abi::SiftColValue;
use sift_pg_f2_storage::storage::leaf;
unsafe extern "C" {
    fn sift_par_arenas_create(
        cx: &sift_abi::HostMemCtx,
        nthreads: u32,
        scratch_bytes: usize,
        state_bytes: usize,
        work_bytes: usize,
    ) -> *mut u8;
    fn sift_f2_scan_set_scope_router(
        scan: &sift_abi::HostIndexScan,
        router: Option<&sift_abi::handles::SiftScopeRouter>,
    );
}
struct ULateCtx {
    u: *mut CUnRun,
    read: *const *mut c_void,
}

struct UGateRun {
    f: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    arg: *mut c_void,
}

unsafe extern "C" {
    static ErrorContext: sift_pg_sys::pg::MemoryContext;
    fn ThrowErrorData(edata: *mut sift_pg_sys::pg::ErrorData) -> !;
    fn sift_agg_pipe_gated(
        p: *mut sift_pg_agg_exec::abi::spec::CSiftAggPipe,
        g: *const CSiftAggPipeGate,
        run: unsafe extern "C" fn(*mut c_void),
        arg: *mut c_void,
    );
}

unsafe fn keep_err_str(s: *const core::ffi::c_char) -> *const core::ffi::c_char {
    unsafe { if s.is_null() { ptr::null() } else { sift_pg_sys::pg::MemoryContextStrdup(ErrorContext, s) } }
}

unsafe extern "C" fn raise_read_cb(arg: *const c_void, col: c_int) {
    unsafe {
        let lj = &*arg.cast::<ULateCtx>();
        let e = *(*lj.read.add(col as usize)).cast::<sift_pg_sys::pg::ErrorData>();
        let mut r = e;
        r.filename = keep_err_str(e.filename);
        r.funcname = keep_err_str(e.funcname);
        r.domain = keep_err_str(e.domain);
        r.context_domain = keep_err_str(e.context_domain);
        r.message_id = keep_err_str(e.message_id);
        ThrowErrorData(&raw mut r);
    }
}

unsafe extern "C-unwind" fn late_je_mut_cb(
    n: *mut sift_pg_sys::pg::Node,
    ctx: *mut c_void,
) -> *mut sift_pg_sys::pg::Node {
    unsafe {
        use sift_pg_sys::pg;
        if n.is_null() {
            return ptr::null_mut();
        }
        let lj = &*ctx.cast::<ULateCtx>();
        if (*n).type_ == pg::NodeTag::T_Var {
            let attno = i32::from((*n.cast::<pg::Var>()).varattno);
            let u = &*lj.u;
            let pipe = &*u.pipe;
            let sl = if attno > 0 && attno <= sift_pg_agg_exec::abi::spec::SIFT_AGG_RESID_COLS as i32 {
                pipe.rslot[(attno - 1) as usize]
            } else {
                -1
            };
            if sl >= 0 && sl < u.ncols {
                let c = &*u.cols.add(sl as usize);
                if c.member && c.length && !(*lj.read.add(sl as usize)).is_null() {
                    let mut isnull = false;
                    let doc = pg::slot_getattr(u.vet.slot.cast(), i32::from(c.heap_att), &mut isnull);
                    if !isnull {
                        let jb = pg::pg_detoast_datum(core::ptr::with_exposed_provenance_mut(doc as usize));
                        let sz = pg::VARSIZE_ANY(jb.cast());
                        let mut pay: *const core::ffi::c_char = ptr::null();
                        let mut len = 0u32;
                        if sift_pg_agg_plan::plan::qual::exports::sift_agg_json_payload_member(
                            jb.cast(),
                            sz as u32,
                            c.path.cast(),
                            pg::CurrentMemoryContext.cast(),
                            &raw mut pay,
                            &raw mut len,
                        ) {
                            let arg_const =
                                pg::makeConst(pg::JSONBOID, -1, 0, -1, pay as usize as pg::Datum, false, false);
                            let args = pg::lappend(ptr::null_mut(), arg_const.cast());
                            return pg::makeFuncExpr(
                                pg::F_JSONB_ARRAY_LENGTH,
                                pg::INT4OID,
                                args,
                                0,
                                0,
                                pg::CoercionForm::COERCE_EXPLICIT_CALL,
                            )
                            .cast();
                        }
                    }
                }
            }
            return pg::copyObjectImpl(n.cast()).cast();
        }
        pg::expression_tree_mutator_impl(n, Some(late_je_mut_cb), ctx)
    }
}

unsafe extern "C" fn raise_jexpr_cb(
    arg: *const c_void,
    p: *mut sift_pg_agg_exec::abi::spec::CSiftAggPipe,
    b: *mut sift_pg_agg_exec::abi::spec::CSiftAggPipeBatch,
) {
    unsafe {
        use sift_pg_sys::pg;
        let lj = &*arg.cast::<ULateCtx>();
        let u = &*lj.u;
        let pipe = &*p;
        let ext = &*(*pipe.spec).ext;
        for je in sift_pg_base::pg::ast::list_iter_ptr::<pg::Expr>(ext.jexpr.cast()) {
            let mut has = false;
            let vars = pg::pull_var_clause(je.cast(), pg::PVC_RECURSE_PLACEHOLDERS);
            for v in sift_pg_base::pg::ast::list_iter_ptr::<pg::Var>(vars.cast()) {
                let attno = i32::from((*v).varattno);
                if attno > 0 && attno <= sift_pg_agg_exec::abi::spec::SIFT_AGG_RESID_COLS as i32 {
                    let sl = pipe.rslot[(attno - 1) as usize];
                    if sl >= 0 && sl < u.ncols {
                        let c = &*u.cols.add(sl as usize);
                        has |= c.member && c.length && !(*lj.read.add(sl as usize)).is_null();
                    }
                }
            }
            if has {
                let root_cx = *u.rmt.as_ptr().cast::<*mut sift_abi::HostMemCtx>();
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(root_cx);
                let rw = late_je_mut_cb(je.cast(), arg.cast_mut()).cast::<pg::Expr>();
                drop(_mcxt);
                sift_pg_agg_exec::pipe::exec::sift_agg_pipe_eval_expr(
                    p.as_ref(),
                    b.as_ref(),
                    sift_pg_base::pg::borrow::PgRef::from_raw(rw.cast()),
                );
            }
        }
    }
}

unsafe extern "C" fn gate_tramp_cb(arg: *mut c_void) {
    unsafe {
        let gr = &*arg.cast::<UGateRun>();
        sift_pg_base::pg::frame::pg_rs_call(ptr::null_mut(), |eb| (gr.f)(gr.arg, eb));
    }
}

pg_safe_fns! {
pub(crate) fn u_pg_capture_data_exception(
    err: SiftError,
) -> Result<Option<PgRef<'static, sift_abi::PgErrorData>>, SiftError> {
    const DATA_EXCEPTION_CAT: i32 = sift_host::SqlState::new(b"22000").0;
    if (err.sqlstate().0 & 0xfff) != DATA_EXCEPTION_CAT {
        return Err(err);
    }
    let err: SiftError = sift_pg_base::pg::PgError::from(err).in_current_context().into();
    let mut eb = SiftErrBuf::zero();
    let _ = sift_pg_base::guard::write_to(&mut eb, &err);
    Ok(eb.take_report().and_then(|p| PgRef::from_raw(p.as_ptr())))
}
pub(crate) fn u_pg_unnest_qual(run: &mut CUnRun, tid: u64) -> Result<(bool, bool), SiftError> {
    pg_try_call(|| {
        let mut ip = sift_pg_sys::pg::ItemPointerData {
            ip_blkid: sift_pg_sys::pg::BlockIdData { bi_hi: (tid >> 32) as u16, bi_lo: (tid >> 16) as u16 },
            ip_posid: tid as u16,
        };
        let (mut again, mut dead) = (false, false);
        let found = sift_pg_sys::pg::table_index_fetch_tuple(
            run.vet.fetch.cast(),
            &raw mut ip,
            run.vet.snap.cast(),
            run.vet.slot.cast(),
            &raw mut again,
            &raw mut dead,
        );
        if !found {
            return (false, false);
        }
        if !run.econtext.is_null() {
            let ec = run.econtext.cast::<sift_pg_sys::pg::ExprContext>();
            let hrow = run.hrow.cast::<sift_pg_sys::pg::TupleTableSlot>();
            let vslot = run.vet.slot.cast::<sift_pg_sys::pg::TupleTableSlot>();
            (*ec).ecxt_scantuple = sift_pg_sys::pg::ExecCopySlot(hrow, vslot);
            (*hrow).tts_tid = (*vslot).tts_tid;
            sift_pg_base::pg::externs::MemoryContextReset((*ec).ecxt_per_tuple_memory.cast());
        }
        let kept = run.hqual.is_null()
            || sift_pg_sys::pg::ExecQual(run.hqual, run.econtext.cast::<sift_pg_sys::pg::ExprContext>());
        (true, kept)
    })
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
    {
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
                let cx_ptr = *(&raw const u.rmt).cast::<*mut c_void>().add(1);
                return pg_try_call(|| {
                    sift_pg_agg_plan::plan::unnest::recordset::sift_agg_recfn_open(
                        PgRef::from_raw(ust.rec.cast()),
                        d,
                        PgRef::from_raw(cx_ptr.cast()),
                        PgRef::from_raw((if catch_err { ferr_p } else { ptr::null_mut() }).cast()),
                    );
                });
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
    {
        let ust = &*h.st;
        if !ust.rec.is_null() {
            *n_out = pg_try_call(|| {
                sift_pg_agg_plan::plan::unnest::recordset::sift_agg_recfn_next(
                    PgRef::from_raw(ust.rec.cast()),
                    PgRef::from_raw(u.ccx.cast()),
                    PgRef::from_raw(mut_raw(ev0)),
                    SIFT_VEC_LEN as u32,
                )
            })?;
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
    *keep_out = pg_try_call(|| {
        sift_pg_agg_plan::plan::unnest::late::sift_agg_late_keep(
            PgRef::from_raw(u.probe.cast()),
            PgRef::from_raw(u.eev.cast()),
            PgRef::from_raw(u.st[0].rec.cast()),
            PgRef::from_raw(u.econtext.cast()),
            PgRef::from_raw(u.ccx.cast()),
            PgRef::from_raw(ev.as_mut_ptr().cast()),
            nel,
            Some(late_out),
        )
        .map_or(ptr::null(), |p| p.as_ptr().cast_const().cast())
    })?;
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
    let em = (&raw const u.em).cast::<sift_pg_agg_exec::unnest::plan::CSiftUnEmit>().as_ref();
    let fact_r = PgRef::from_raw(slice_raw(fact));
    let ev_r = PgRef::from_raw(opt_slice_raw(ev));
    let read_r = PgRef::from_raw(opt_slice_raw(read));
    let ferr_r = PgRef::from_raw(ferr.map_or(ptr::null_mut(), |p| ref_raw(p)));
    pg_try_call(|| {
        if estg == -2 {
            sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_late_row(
                em, fact_r, ev_r, row, read_r, ferr_r, kind as u32,
            );
        } else {
            sift_pg_agg_plan::plan::unnest::pairs_emit::sift_un_emit_late_row_stage(
                em, fact_r, ev_r, row, read_r, ferr_r, kind as u32, estg,
            );
        }
    })
}
pub(crate) fn u_pg_pipe_gated<T>(
    u: &mut CUnRun,
    g: &mut CSiftAggPipeGate,
    read: Option<&[*mut c_void]>,
    set_raise: bool,
    run_fn: unsafe extern "C" fn(*mut c_void, *mut SiftErrBuf) -> SiftStatus,
    run_arg: &mut T,
) -> Result<(), SiftError> {
    let mut lj = ULateCtx { u: ptr::from_mut(u), read: opt_slice_raw(read) };
    let mut gr = UGateRun { f: run_fn, arg: mut_raw(run_arg) };
    if set_raise {
        g.raise = raise_read_cb as *const c_void;
        g.raise_jexpr = raise_jexpr_cb as *const c_void;
        g.raise_arg = (&raw mut lj).cast();
    }
    sift_pg_base::pg::pg_try_call(|| {
        sift_agg_pipe_gated(u.pipe, g, gate_tramp_cb, (&raw mut gr).cast());
    })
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
    let (d, isnull) = {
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
    pg_try_call(|| {
        sift_pg_agg_plan::plan::unnest::recordset::sift_agg_recfn_values(
            PgRef::from_raw(mut_raw(rec)),
            None,
            PgRef::from_raw(cx.as_ptr()),
            PgRef::from_raw(ev.as_mut_ptr().cast()),
            nel,
            PgRef::from_raw(mut_raw(late)),
        );
    })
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
    let mut err_slot: *mut sift_abi::PgErrorData = ptr::null_mut();
    let has_err = catch_err && ferr.is_some();
    *yes_out = pg_try_call(|| {
        sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_row_test_one(
            PgRef::from_raw(mut_raw(tests)),
            k,
            PgRef::from_raw(slice_raw(ev)),
            nel,
            PgRef::from_raw(slice_raw(outer)),
            PgRef::from_raw(slice_raw(fv)),
            row,
            PgRef::from_raw(late.map_or(ptr::null_mut(), |p| ref_raw(p))),
            has_err.then_some(&mut err_slot),
        )
    })?;
    if has_err && let Some(out) = ferr {
        *out = err_slot.cast();
    }
    Ok(())
}
pub(crate) fn u_pg_eval_rhs(
    es: Option<&sift_abi::PgExecutorState>,
    rhs: Option<&c_void>,
) -> Result<Option<(u32, usize, bool)>, SiftError> {
    let rhs_p = rhs.map_or(ptr::null(), ptr::from_ref);
    let mut ni = CUNodeInfo::default();
    u_pg_node_unpack({ rhs_p.cast::<sift_abi::PgNode>().as_ref() }, true, &mut ni);
    if ni.kind == UN_NODE_CONST {
        return Ok(Some((ni.oid, ni.val, ni.b1)));
    }
    let Some(es) = es.filter(|_| ni.kind == UN_NODE_PARAM) else { return Ok(None) };
    let es_p = es.as_ptr().cast::<sift_pg_sys::pg::EState>();
    let p = rhs_p.cast::<sift_pg_sys::pg::Param>();
    let p_ref = PgRef::from_raw(rhs_p.cast_mut().cast()).ok_or_else(|| SiftError::invariant("missing param"))?;
    let (found, isnull, val) = sift_pg_agg_plan::plan::expr::lower::vx_param_eval(
        p_ref,
        PgRef::from_raw((*es_p).es_param_list_info.cast()),
        PgRef::from_raw(es.as_ptr().cast()),
    )?;
    Ok(found.then_some(((*p).paramtype, val as usize, isnull)))
}
pub(crate) fn u_pg_att_map(
    host: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    node: Option<&c_void>,
    bq: bool,
) -> i16 {
    let node_p = node.map_or(ptr::null(), ptr::from_ref);
    let mut var = CUNodeInfo::default();
    {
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
    {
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
    Ok({ host_call!(req) }?.index0)
}
pub(crate) fn u_pg_commutator(opno: u32) -> Result<u32, SiftError> {
    Ok({ host_call!(leaf::primitives::GetCommutator::new(8, opno)) }?.oid0)
}
pub(crate) fn u_pg_get_opcode(opno: u32) -> u32 {
    { leaf::primitives::GetOpcode::new(9, opno).query() }.oid0
}
pub(crate) fn u_pg_key_value_text(rv: usize, val: &mut SiftColValue) -> Result<(), SiftError> {
    pg_try_call(|| sift_pg_col::am::index_api::key_value(TEXTOID, -1, rv, ptr::from_mut(val).cast()))
}
pub(crate) fn u_pg_array_len(datum: usize) -> Result<usize, SiftError> {
    let mut req = leaf::primitives::ArrayGetNitems::default();
    req.value0 = datum as u64;
    Ok({ host_call!(req) }?.index0 as usize)
}
pub(crate) fn u_pg_array_values(datum: usize) -> Result<(u32, Vec<usize>), SiftError> {
    let mut req = leaf::primitives::DatumGetArrayTypeP::default();
    req.value0 = datum as u64;
    let (oid, values) = {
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
pub(crate) fn u_pg_rel_meta(
    host: &HostRel,
    store: Option<&sift_pg_table::types::CSiftF2Store>,
    open_store: bool,
) -> Result<(*const sift_pg_table::types::CSiftF2Store, *mut sift_pg_table::types::CSiftF2Store, bool, c_int), SiftError>
{
    let store_p = store.map_or(ptr::null(), ptr::from_ref);
    let (store, hdrless, desc, natts) = {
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
    let rm = { host_call!(leaf::primitives::RelationGetDescr::new(host.as_ptr().cast())) }?;
    Ok((rm.arg1.cast(), if has_store { rm.index0 } else { rm.index2 }))
}
pub(crate) fn u_pg_where_estate(u: &CUnRun) -> *mut sift_abi::PgExecutorState {
    if !u.econtext.is_null() {
        (*u.econtext.cast::<sift_pg_sys::pg::ExprContext>()).ecxt_estate.cast()
    } else if !(*u.spec).exec.is_null() {
        let ex = (*u.spec).exec.cast::<sift_pg_agg_exec::shared::plan::node_exec::CSiftAggExec>();
        if !(*ex).ps.is_null() { (*(*ex).ps.cast::<sift_pg_sys::pg::PlanState>()).state.cast() } else { ptr::null_mut() }
    } else {
        ptr::null_mut()
    }
}
pub(crate) fn u_pg_elem_pushes<D>(
    x: &CSiftAggExt,
    star: Option<&mut c_void>,
    eqs_out: &mut *const c_void,
    elem: &mut [c_int],
    dim: &mut [*const D],
    key: &mut [c_int],
    push: &mut [CSiftStarPush],
    npush_out: &mut c_int,
) -> Result<(), SiftError> {
    let (npush, eqs) = pg_try_call(|| {
        let npush = if let Some(star) = star
            && !x.elem.left
        {
            sift_pg_agg_plan::plan::star::run_exports::sift_agg_star_elem_pushes(
                ptr::from_mut(star).cast::<sift_pg_agg_plan::plan::star::run::CSiftAggStarRun>().as_ref(),
                PgRef::from_raw(elem.as_mut_ptr().cast()),
                PgRef::from_raw(dim.as_mut_ptr().cast()),
                PgRef::from_raw(key.as_mut_ptr().cast()),
                PgRef::from_raw(push.as_mut_ptr().cast()),
            )
        } else {
            0
        };
        let mut has_calls = false;
        let eqs = sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_ext_required_elems(
            ptr::from_ref(x).cast(),
            0,
            &raw mut has_calls,
        );
        (npush, eqs.cast_const().cast())
    })?;
    *eqs_out = eqs;
    *npush_out = npush;
    Ok(())
}
pub(crate) fn u_pg_elem_leaf_pred(
    el: &CSiftAggXElem,
    o: &c_void,
    p: &mut SiftColPred,
    v: &mut SiftColValue,
    n_out: &mut c_int,
) -> Result<(), SiftError> {
    *n_out = pg_try_call(|| {
        i32::from(sift_pg_agg_plan::plan::unnest::test_eval::sift_agg_elem_leaf_pred(
            ptr::from_ref(el).cast(),
            ptr::from_ref(o).cast(),
            ptr::from_mut(p).cast(),
            ptr::from_mut(v).cast(),
        ))
    })?;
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
    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(cx_p.cast());
    if !plan_active {
        *un_out = pg_try_call(|| {
            sift_pg_agg_exec::par::pin::sift_par_unnest_new(
                cx_p,
                ref_raw(sh),
                ref_raw(pipe),
                left,
                nthreads,
                ncols,
                nel,
                eused,
            )
        })?
        .cast();
    }
    *sink_out = pg_try_call(|| {
        let ws = &*ptr::from_ref(sh).cast::<sift_pg_agg_exec::par::wordsink::CSiftParWordShape>();
        sift_pg_agg_exec::abi::handles::sift_agg_gsink_new(cx_p, &raw const ws.gs, nthreads, sink_bytes)
    })?
    .cast();
    *ar_out = pg_try_call(|| sift_par_arenas_create(cx, nthreads as u32, 64 << 10, state_bytes, 1 << 20))?.cast();
    Ok(())
}
pub(crate) fn u_pg_gsink_finish<T>(
    sink: &mut c_void,
    done: bool,
    fold_fn: unsafe extern "C" fn(*mut c_void, *const sift_pg_agg_exec::par::group_key::CSiftParGroupRow),
    ctx: &mut T,
    kept_out: &mut bool,
) -> Result<(), SiftError> {
    *kept_out = pg_try_call(|| {
        let gsink: *mut sift_pg_agg_exec::abi::handles::CSiftAggGSink = mut_raw(sink);
        let kept = done && !sift_pg_agg_exec::abi::handles::sift_agg_gsink_full(gsink);
        if kept {
            sift_pg_agg_exec::abi::handles::sift_agg_gsink_drain(gsink, Some(fold_fn), mut_raw(ctx));
        }
        kept
    })?;
    Ok(())
}
pub(crate) fn u_pg_err_rethrow(rel: &HostRel, we: &c_void) -> Result<(), SiftError> {
    { host_run!(leaf::primitives::ErrRethrow::new(rel.as_ptr().cast(), ref_raw(we))) }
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
    let scan = host_call!(leaf::custom_scan::IndexBeginscan {
        arg0: heap.as_ptr().cast(),
        arg1: index.as_ptr().cast(),
        arg2: snap.as_ptr().cast(),
        ..Default::default()
    })?
    .arg0;
    let res = host_run!(leaf::preaggregate::IndexRescan::new(scan.cast())).and_then(|()| {
        pg_try_call(|| {
            sift_f2_scan_set_scope_router(
                &*scan.cast::<sift_abi::HostIndexScan>(),
                r.and_then(|p| ptr::from_ref(p).cast::<sift_abi::handles::SiftScopeRouter>().as_ref()),
            );
            if let Some(out_p) = out {
                sift_pg_f2_storage::storage::root::scan::par::sift_f2_par_plan_build(
                    scan.cast(),
                    ptr::from_mut(out_p).cast(),
                );
            } else {
                sift_pg_f2_storage::storage::root::scan::par::sift_f2_par_plan_stream(
                    scan.cast(),
                    bytes,
                    emit.map_or(ptr::null(), ptr::from_ref),
                    opt_mut_raw(arg),
                );
            }
        })
    });
    let _es = leaf::custom_scan::IndexEndscan::new(scan.cast()).query();
    res
}
}
