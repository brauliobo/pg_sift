use super::{BAGG_MAX_AGGS, BAGG_MAX_KEYS};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::pg::{node_ptr, opt_abi, planner_ints, planner_node};
use crate::plan::host::client;
use crate::plan::host::join as join_host;
use crate::plan::host::pg as host_pg;
use crate::plan::join::batch_pipe;
use crate::plan::join::batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_emitter_reset, batch_outer_cols,
    batch_pull, batch_puller_free, batch_puller_init, batch_puller_reset, batch_put_value, pipe_batch_eval_filters,
    pipe_batch_free, pipe_batch_init, pipe_batch_slot_cols, sift_batch_unregister,
};
use crate::plan::join::pg::ScanOutput;
use crate::plan::join::pg::{
    CSiftBatchFilter, JoinScanStep, cscan_end_owned, list_append, mcxt_delete, mcxt_reset, p_u64, pg_own_box,
    pump_pipe_batch, u64_p,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::{SAGG_COUNT_STAR, SIFT_VEC_LEN, SIFT_VEC_WORDS, SVEC_DATUM};
use sift_abi::{PgList, PgNode};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f1_abi_ws::SIFT_VEC_PAD;
use sift_pg_agg_abi::vector::{CSiftVec, CSiftVecParts};
use sift_pg_base::pg::borrow::{PgRef, PgRefOpt};
use sift_pg_base::zero::FromZeros;
use sift_planner::join::batch_agg::{
    BAGG_EVAL_DONE_VEC, BAGG_EVAL_USE_SRC, bagg_compile_col, bagg_extract_active_rows, bagg_fill_count_filt,
    bagg_mask_direct_valid,
};
#[derive(Copy, Clone)]
struct BaggColEval {
    direct_resno: i32,
    filter_idx: i32,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    is_count_filt: bool,
    vtype: u32,
    expr: *mut PgNode,
    expr_cols: *mut PgNode,
    vec: CSiftVec,
    data: *mut PgNode,
    valid: *mut u64,
}
pub(crate) struct BaggState {
    own_slot: *mut PgNode,
    node: *mut PgNode,
    child: *mut PgNode,
    puller: CSiftBatchPuller,
    in_batch: CSiftPipeBatch,
    emitter: CSiftBatchEmitter,
    in_slot: *mut PgNode,
    run_cx: *mut PgNode,
    eval_cx: *mut PgNode,
    spec: CSiftAggSpec,
    group: *mut PgNode,
    nkeys: usize,
    naggs: usize,
    nfilters: usize,
    filters: [CSiftBatchFilter; BAGG_MAX_AGGS],
    filter_cols: *mut PgNode,
    keys: [BaggColEval; BAGG_MAX_KEYS],
    aggs: [BaggColEval; BAGG_MAX_AGGS],
    keyvec: [*mut CSiftVec; BAGG_MAX_KEYS],
    argvec: [*mut CSiftVec; BAGG_MAX_AGGS * 2],
    row_buf: [u16; SIFT_VEC_LEN],
    ran: bool,
    rows_in: u64,
    groups_out: u64,
}
sift_pg_base::from_zeros!(BaggColEval, BaggState);
#[allow(clippy::too_many_arguments)]
fn setup_col(
    st: &mut BaggState,
    is_agg: bool,
    idx: usize,
    cx_r: PgRef<'_, sift_abi::HostMemCtx>,
    kind: u32,
    typid: u32,
    dres: i32,
    expr_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    filt_r: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
    is_gen: bool,
) -> Result<(i16, i16), SiftError> {
    let cx: *mut PgNode = cx_r.as_ptr().cast();
    let nat = typid != 0 && join_host::ext::aggregate_class(u64::from(typid), 0)?[2] != 0;
    let nvt = if nat { crate::plan::node::datum::result_vec_type(typid)? } else { 0 };
    let pl =
        bagg_compile_col(is_agg, idx as i32, kind, typid, nat, nvt, dres, expr_r.is_some(), filt_r.is_some(), is_gen);
    if is_agg && kind == SAGG_COUNT_STAR {
        return Ok((pl.scale, pl.attno));
    }
    let mut ce: BaggColEval = FromZeros::new_zeroed();
    ce.direct_resno = dres;
    ce.typid = typid;
    ce.vtype = pl.vtype;
    ce.filter_idx = -1;
    ce.is_count_filt = pl.is_count_filt;
    if typid != 0 {
        let ti = join_host::complex::type_layout(u64::from(typid))?;
        ce.typlen = ti.0 as i64 as i16;
        ce.typbyval = ti.1 != 0;
    }
    if dres == 0 {
        if let Some(expr) = expr_r {
            ce.expr = join_host::init_expr(expr.as_ptr().cast(), st.node)?;
            ce.expr_cols = batch_outer_cols(Some(expr))?.as_ptr().cast();
        }
    }
    if let Some(filt_ref) = filt_r {
        let filt: *mut PgNode = filt_ref.as_ptr().cast();
        for f in 0..st.nfilters {
            if join_host::equal(st.filters[f].node.cast(), filt)? != 0 {
                ce.filter_idx = f as i32;
                break;
            }
        }
        if ce.filter_idx < 0 {
            let fi = st.nfilters;
            st.nfilters += 1;
            ce.filter_idx = fi as i32;
            st.filters[fi].node = filt.cast();
            st.filters[fi].state = join_host::init_expr(filt, st.node)?.cast();
            let fcols = batch_outer_cols(Some(filt_ref))?;
            st.filter_cols = join_host::add_members(st.filter_cols, fcols.as_ptr().cast())?;
        }
    }
    if pl.need_buf {
        ce.data = host_pg::aligned(cx, (SIFT_VEC_LEN * pl.cell_size + SIFT_VEC_PAD) as u64, 64, 4)?;
        ce.valid = join_host::context_zero(cx, (SIFT_VEC_WORDS * size_of::<u64>()) as u64)?.cast();
        // SAFETY: `ce.data` and `ce.valid` are freshly allocated in `cx`; `len = 0`.
        ce.vec = {
            CSiftVec::from_parts(CSiftVecParts {
                data: ce.data.cast(),
                valid: ce.valid,
                dense: true,
                r#type: ce.vtype,
                typid: if ce.vtype == SVEC_DATUM { typid } else { 0 },
                typlen: ce.typlen,
                typbyval: ce.typbyval,
                ..Default::default()
            })
        }?;
    }
    if is_agg {
        st.aggs[idx] = ce;
    } else {
        st.keys[idx] = ce;
    }
    Ok((pl.scale, pl.attno))
}
fn eval_batch_col(st: &mut BaggState, is_agg: bool, idx: usize) -> Result<&CSiftVec, SiftError> {
    unsafe {
        let ecxt = u64_p(join_host::structs::tail::plan_state(PgRef::from_raw(st.node.cast()))?.3.as_ptr());
        let ce = if is_agg { &mut st.aggs[idx] } else { &mut st.keys[idx] };
        let n = st.in_batch.nrows;
        let nwords = usize::from(n).div_ceil(64);
        let mask_opt: Option<&[u64]> = if ce.filter_idx >= 0 {
            Some(&st.filters[ce.filter_idx as usize].mask[..nwords])
        } else {
            let sel = &*st.in_batch.sel;
            if sel.all_active { None } else { Some(&sel.mask[..nwords]) }
        };
        let src_ptr = if ce.direct_resno > 0 {
            &st.in_batch.col[(ce.direct_resno - 1) as usize] as *const CSiftVec
        } else {
            ptr::null()
        };
        let mut rc = 2i32;
        let nrows;
        if ce.direct_resno > 0 && !ce.is_count_filt && !src_ptr.is_null() {
            let src = &*src_ptr;
            if src.ty() == ce.vtype {
                if ce.filter_idx < 0 {
                    return Ok(src);
                }
                ce.vec = CSiftVec::from_parts(CSiftVecParts { valid: ce.valid, all_valid: false, ..src.parts() })?;
                {
                    let sv = if src.all_valid || src.valid_mut_ptr().is_null() {
                        &[]
                    } else {
                        opt_slice(src.valid_mut_ptr(), nwords)
                    };
                    let dv = opt_slice_mut(ce.valid, SIFT_VEC_WORDS);
                    if let Some(am) = mask_opt {
                        bagg_mask_direct_valid(n, src.all_valid, sv, am, dv);
                    }
                }
                rc = BAGG_EVAL_DONE_VEC;
            }
        }
        if rc != BAGG_EVAL_DONE_VEC && rc != BAGG_EVAL_USE_SRC {
            ce.vec = CSiftVec::from_parts(CSiftVecParts {
                data: ce.data.cast(),
                valid: ce.valid,
                len: n,
                all_valid: false,
                dense: true,
                sel: ptr::null_mut(),
                r#type: ce.vtype,
                ..ce.vec.parts()
            })?;
            let dv = opt_slice_mut(ce.valid, SIFT_VEC_WORDS);
            if ce.is_count_filt {
                let d64 = {
                    let ptr: *mut i64 = ce.data.cast();
                    opt_slice_mut(ptr, usize::from(n))
                };
                bagg_fill_count_filt(n, mask_opt, d64, dv);
                return Ok(&ce.vec);
            }
            nrows = bagg_extract_active_rows(n, mask_opt, dv, &mut st.row_buf[..usize::from(n)]);
            let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?.as_ptr().cast::<PgNode>();
            for i in 0..usize::from(nrows) {
                let r = st.row_buf[i];
                let (val, isnull) = if !ce.expr.is_null() {
                    join_host::reset_expr_context(ecxt)?;
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast());
                    if let Some(slot_r) = PgRef::from_raw(st.in_slot.cast()) {
                        let cols = sift_pg_base::pg::borrow::PgSet::from_raw(ce.expr_cols.cast());
                        pipe_batch_slot_cols(&st.in_batch, r, cols, slot_r)?;
                    }
                    join_host::set_exprcontext_ecxt_outertuple(ecxt, PgRef::from_raw(st.in_slot.cast()))?;
                    let ev = host_pg::eval_expr(ce.expr, node_ptr(ecxt))?;
                    (ev.value, ev.is_null != 0)
                } else {
                    let d =
                        join_host::complex::tail::vec_datum_res(src_ptr.cast(), u64::from(r), u64::from(ce.typid), 0)?;
                    (d.0, d.1 != 0)
                };
                if !isnull {
                    let ri = usize::from(r);
                    crate::guard::opt_slice_mut(ce.valid, SIFT_VEC_WORDS)[ri >> 6] |= 1u64 << (ri & 63);
                    if let Some(data_r) = PgRef::from_raw(ce.data.cast::<u8>()) {
                        let cx_r = PgRef::from_raw(st.eval_cx.cast());
                        batch_put_value(ce.vtype, data_r, r, val, ce.typid, ce.typbyval, ce.typlen, cx_r)?;
                    }
                }
            }
        }
        Ok(&ce.vec)
    }
}
fn bagg_run(st: &mut BaggState) -> Result<(), SiftError> {
    unsafe {
        let estate = join_host::structs::tail::plan_state(PgRef::from_raw(st.node.cast()))?.2.as_ptr();
        let qcx = join_host::structs::tail::executor(PgRef::from_raw(estate.cast()), 0)?.0.as_ptr();
        let scan_slot = join_host::structs::tail::update_state(planner_node(&st.node.cast()), None, 0)?[0];
        let desc = host_pg::slot_info(scan_slot, 0)?.desc;
        {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(qcx.cast());
            st.run_cx = host_pg::create_context(qcx, c"sift batch agg run".as_ptr().cast())?.cast();
            st.eval_cx = host_pg::create_context(st.run_cx, c"sift batch agg eval".as_ptr().cast())?.cast();
            st.group = sift_pg_base::pg::pg_try_call(|| {
                join_host::ext::sift_agg_group_new(&raw const st.spec, st.run_cx.cast(), desc.cast())
            })?
            .cast();
        }
        while batch_pull(&mut st.puller, &mut st.in_batch)? {
            host_pg::ast_check_stack()?;
            let n_active = (*st.in_batch.sel).n_active;
            if n_active == 0 {
                continue;
            }
            mcxt_reset(PgRef::from_raw(st.eval_cx.cast()))?;
            st.rows_in += u64::from(n_active);
            if st.nfilters > 0 {
                let ecxt = u64_p(join_host::structs::tail::plan_state(PgRef::from_raw(st.node.cast()))?.3.as_ptr());
                if let Some(slot_r) = PgRef::from_raw(st.in_slot.cast()) {
                    let cols = sift_pg_base::pg::borrow::PgSet::from_raw(st.filter_cols.cast());
                    pipe_batch_eval_filters(&st.in_batch, ecxt, slot_r, cols, &mut st.filters[..st.nfilters])?;
                }
            }
            for k in 0..st.nkeys {
                st.keyvec[k] = ptr::from_ref(eval_batch_col(st, false, k)?).cast_mut();
            }
            for j in 0..st.naggs {
                let kind = st.spec.calls[j].kind;
                st.argvec[j] = if kind == SAGG_COUNT_STAR {
                    ptr::null_mut()
                } else {
                    ptr::from_ref(eval_batch_col(st, true, j)?).cast_mut()
                };
                st.argvec[st.naggs + j] = ptr::null_mut();
            }
            {
                let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.run_cx.cast());
                sift_pg_base::pg::pg_try_call(|| {
                    join_host::ext::sift_agg_group_update(
                        st.group.cast(),
                        st.in_batch.sel.cast(),
                        st.keyvec.as_ptr().cast(),
                        st.argvec.as_ptr().cast(),
                    )
                })?;
            }
        }
        {
            let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.run_cx.cast());
            sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_group_finish(st.group.cast()))?;
            st.ran = true;
        }
        Ok(())
    }
}
fn bagg_next_group<'pg>(
    st: &mut BaggState,
    node: PgRef<'pg, sift_pg_sys::pg::Node>,
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let slot = join_host::structs::tail::update_state(planner_node(&node.as_ptr().cast()), None, 0)?[0];
    if !st.ran {
        bagg_run(st)?;
    }
    host_pg::clear_tuple(slot)?;
    let sl = host_pg::slot_info(slot, 0)?;
    let got = unsafe {
        mcxt_reset(PgRef::from_raw(st.eval_cx.cast()))?;
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.eval_cx.cast());
        sift_pg_base::pg::pg_try_call(|| {
            join_host::ext::sift_agg_group_next(st.group.cast(), sl.values.cast(), sl.nulls.cast())
        })?
    };
    if !got {
        return Ok(None);
    }
    st.groups_out += 1;
    host_pg::store_virtual(slot).map(|p| unsafe { PgRef::from_raw(p) })
}
pub(crate) fn cb_bagg_batch_next(st: &mut BaggState, out: &mut CSiftPipeBatch) -> Result<u64, SiftError> {
    let Some(node_r) = (unsafe { PgRef::from_raw(st.node.cast()) }) else {
        return Ok(0);
    };
    pump_pipe_batch(node_r, out, |ecxt| {
        host_pg::ast_check_stack()?;
        join_host::reset_expr_context(ecxt)?;
        bagg_next_group(st, node_r)
    })
}
pub(crate) fn cb_bagg_batch_reset(st: &mut BaggState) -> Result<(), SiftError> {
    unsafe {
        if !st.group.is_null() {
            crate::plan::group::driver::lifecycle::group_free_run(&mut *st.group.cast())?;
            st.group = ptr::null_mut();
        }
        if !st.run_cx.is_null() {
            mcxt_delete(PgRef::from_raw(st.run_cx.cast()))?;
            st.run_cx = ptr::null_mut();
            st.eval_cx = ptr::null_mut();
        }
    }
    st.ran = false;
    batch_puller_reset(&mut st.puller)?;
    batch_emitter_reset(&mut st.emitter);
    Ok(())
}
pub fn bagg_cscan_exec<'pg>(
    op: JoinScanStep,
    node_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    a_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    b_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    flags: c_int,
) -> Result<ScanOutput<'pg>, SiftError> {
    unsafe {
        let node = node_r.as_ptr().cast::<PgNode>();
        let a = opt_abi(a_r).as_ptr();
        let b = opt_abi(b_r).as_ptr();
        match op {
            JoinScanStep::Begin => {
                let plan = join_host::structs::tail::plan_state(planner_node(&node))?.1.as_ptr();
                let p2 = join_host::structs::tail::scan(planner_node(&plan))?;
                let priv_l = p2.3.as_ptr();
                let keys_in = client::list_node(priv_l.cast(), 0).cast::<c_void>();
                let aggs_in = client::list_node(priv_l.cast(), 1).cast::<c_void>();
                let groups_est = (crate::plan::host::inspect::integer_value(planner_node(
                    &(client::list_node(priv_l.cast(), 2)).cast(),
                )) as i64 as i32)
                    .max(1) as u32;
                let child = crate::plan::join::pg::start_child(node_r, p2.2, a_r, flags)?.as_ptr();
                let rdesc = join_host::result_desc(PgRef::from_raw(child))?;
                let in_slot = host_pg::single_slot(rdesc, 0)?;
                let qcx = join_host::structs::tail::executor(planner_node(&a), 0)?.0.as_ptr().cast();
                let nkeys = client::list_length(keys_in.cast()) as usize;
                let naggs = client::list_length(aggs_in.cast()) as usize;
                let (st, qcx_r, rdesc_r, er, cr, raw_r) = {
                    let (raw, own_slot) = pg_own_box(qcx, BaggState::new_zeroed())?;
                    let st = &mut *raw;
                    st.own_slot = own_slot.cast();
                    st.node = node;
                    st.child = child;
                    st.in_slot = in_slot;
                    st.nkeys = nkeys;
                    st.naggs = naggs;
                    (
                        st,
                        PgRef::from_raw(qcx.cast()),
                        PgRef::from_raw(rdesc.cast()),
                        PgRef::from_raw(a.cast()),
                        PgRef::from_raw(child.cast()),
                        PgRef::from_raw(raw.cast()),
                    )
                };
                if let Some(qcx_r) = qcx_r {
                    pipe_batch_init(&mut st.in_batch, qcx_r, rdesc_r)?;
                }
                if let (Some(er), Some(cr)) = (er, cr) {
                    batch_puller_init(&mut st.puller, er, cr, qcx_r)?;
                }
                st.spec.groups_est = groups_est;
                for (k, item) in client::list_ptrs(keys_in.cast()).map(|p| p.cast::<PgList>()).take(nkeys).enumerate() {
                    let expr = client::list_node(item, 2);
                    let typid = crate::plan::join::pg::pg_expr_type_mod_coll(planner_node(&expr.cast()))?.0;
                    let dres =
                        crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(item, 0)).cast()))
                            as i64 as i32;
                    let coll =
                        crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(item, 1)).cast()))
                            as u32;
                    let Some(cx) = qcx_r else {
                        return Ok(ScanOutput::Done);
                    };
                    {
                        let (scale, attno) =
                            setup_col(st, false, k, cx, 0, typid, dres, PgRef::from_raw(expr.cast()), None, false)?;
                        sift_pg_base::pg::mcxt::with_current(|executor| {
                            st.spec.keys.push(
                                executor,
                                CSiftAggCol {
                                    attno: i32::from(attno),
                                    typid,
                                    scale: i32::from(scale),
                                    collid: coll,
                                    ..FromZeros::new_zeroed()
                                },
                            )
                        })?;
                    }
                }
                for (j, item) in client::list_ptrs(aggs_in.cast()).map(|p| p.cast::<PgList>()).take(naggs).enumerate() {
                    let meta = client::list_node(item, 0);
                    let kind = (client::list_int(planner_ints(&(meta as *mut PgNode)), 0) as i32) as u32;
                    let atyp = (client::list_int(planner_ints(&(meta as *mut PgNode)), 1) as i32) as u32;
                    let rtyp = (client::list_int(planner_ints(&(meta as *mut PgNode)), 2) as i32) as u32;
                    let is_gen = (client::list_int(planner_ints(&(meta as *mut PgNode)), 3) as i32) != 0;
                    let dres =
                        crate::plan::host::inspect::integer_value(planner_node(&(client::list_node(item, 1)).cast()))
                            as i64 as i32;
                    let arg = client::list_node(item, 2);
                    let filt = client::list_node(item, 3);
                    let Some(cx) = qcx_r else {
                        return Ok(ScanOutput::Done);
                    };
                    {
                        let (arg_r, filt_r) = (PgRef::from_raw(arg.cast()), PgRef::from_raw(filt.cast()));
                        let (scale, attno) = setup_col(st, true, j, cx, kind, atyp, dres, arg_r, filt_r, is_gen)?;
                        sift_pg_base::pg::mcxt::with_current(|executor| {
                            st.spec.calls.push(
                                executor,
                                CSiftAggCall {
                                    kind,
                                    arg: CSiftAggCol {
                                        attno: i32::from(attno),
                                        typid: atyp,
                                        scale: i32::from(scale),
                                        ..FromZeros::new_zeroed()
                                    },
                                    restype: rtyp,
                                    ..FromZeros::new_zeroed()
                                },
                            )
                        })?;
                    }
                    if is_gen {
                        st.spec.genref =
                            p_u64(list_append(u64_p(st.spec.genref), u64_p(client::list_node(item.cast(), 4)))?);
                    }
                }
                if let (Some(er), Some(raw_r)) = (er, raw_r) {
                    batch_pipe::register_batches(er, node_r, c"SiftAgg", batch_pipe::Producer::Aggregate, raw_r)?;
                }
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Next => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                bagg_next_group(&mut *cs[2].cast::<BaggState>(), node_r).map(ScanOutput::from)
            }
            JoinScanStep::End => {
                let estate = join_host::structs::tail::plan_state(planner_node(&node))?.2.as_ptr().cast();
                sift_batch_unregister(PgRef::from_raw(estate), Some(node_r));
                cscan_end_owned::<BaggState, _>(node_r, |_, st| {
                    cb_bagg_batch_reset(st)?;
                    batch_puller_free(&mut st.puller);
                    pipe_batch_free(&mut st.in_batch)?;
                    batch_emitter_free(&mut st.emitter)?;
                    host_pg::drop_slot(st.in_slot)?;
                    host_pg::end_node(st.child)?;
                    Ok(PgRef::from_raw(st.own_slot))
                })
            }
            JoinScanStep::Rescan => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                {
                    let st = &mut *cs[2].cast::<BaggState>();
                    let child = st.child;
                    sift_pg_base::pg::pg_try_call(|| join_host::ext::sift_agg_rescan_child(node.cast(), child.cast()))?;
                    cb_bagg_batch_reset(st)?;
                }
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Explain => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let (st, kind_r, es_r) = {
                    let st = &*cs[2].cast::<BaggState>();
                    let kind_ptr = if !st.puller.prod.is_null() {
                        (*st.puller.prod).kind
                    } else if !st.puller.arm_pullers.is_null() {
                        c"SiftUnion".as_ptr()
                    } else {
                        c"Adapter".as_ptr()
                    };
                    (st, PgRef::from_raw(kind_ptr.cast()), PgRef::from_raw(b.cast()))
                };
                join_host::explain_text(b_r, c"Batch Input", kind_r)?;
                if join_host::explainstate_analyze(es_r)? != 0 && st.ran {
                    join_host::explain_count(b_r, c"Input Rows", st.rows_in)?;
                    join_host::explain_count(b_r, c"Direct Batches", st.puller.batches_direct)?;
                    if st.nfilters > 0 {
                        join_host::explain_count(b_r, c"Shared Filters", st.nfilters as u64)?;
                    }
                }
                Ok(ScanOutput::Done)
            }
            _ => Ok(ScanOutput::Done),
        }
    }
}
