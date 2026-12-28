use super::{BAGG_MAX_AGGS, BAGG_MAX_KEYS};
use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe;
use crate::plan::join::batch_pipe::{
    BatchPutValueArgs, CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free,
    batch_emitter_reset, batch_outer_cols, batch_pull, batch_puller_free, batch_puller_init,
    batch_puller_reset, batch_put_value, pipe_batch_eval_filters, pipe_batch_free, pipe_batch_init,
    pipe_batch_slot_cols, sift_batch_unregister,
};
use crate::plan::join::pg::JoinScanStep;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::{
    CSiftBatchFilter, cscan_end_owned, list_append, list_len, list_make_ptrs, list_nth,
    list_nth_int, mcxt_delete, mcxt_reset, p_u64, pg_cfi, pg_equal, pg_expr_type, pg_own_box,
    pump_pipe_batch,
};
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::agg::SVEC_DATUM;
use sift_abi::agg::{SAGG_COUNT_STAR, SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f1_abi_ws::SIFT_VEC_PAD;
use sift_pg_agg_abi::vector::CSiftVec;
use sift_planner::join::batch_agg::{
    BAGG_EVAL_DONE_VEC, BAGG_EVAL_USE_SRC, bagg_compile_col, bagg_extract_active_rows,
    bagg_fill_count_filt, bagg_mask_direct_valid,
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
    expr: *mut sift_abi::PgNode,
    expr_cols: *mut sift_abi::PgNode,
    vec: CSiftVec,
    data: *mut sift_abi::PgNode,
    valid: *mut u64,
}
struct BaggState {
    own_slot: *mut sift_abi::PgNode,
    node: *mut sift_abi::PgNode,
    child: *mut sift_abi::PgNode,
    puller: CSiftBatchPuller,
    in_batch: CSiftPipeBatch,
    emitter: CSiftBatchEmitter,
    in_slot: *mut sift_abi::PgNode,
    run_cx: *mut sift_abi::PgNode,
    eval_cx: *mut sift_abi::PgNode,
    spec: CSiftAggSpec,
    group: *mut sift_abi::PgNode,
    nkeys: usize,
    naggs: usize,
    nfilters: usize,
    filters: [CSiftBatchFilter; BAGG_MAX_AGGS],
    filter_cols: *mut sift_abi::PgNode,
    keys: [BaggColEval; BAGG_MAX_KEYS],
    aggs: [BaggColEval; BAGG_MAX_AGGS],
    keyvec: [*mut CSiftVec; BAGG_MAX_KEYS],
    argvec: [*mut CSiftVec; BAGG_MAX_AGGS * 2],
    row_buf: [u16; SIFT_VEC_LEN],
    ran: bool,
    rows_in: u64,
    groups_out: u64,
}
struct SetupColArgs<'a0> {
    st: &'a0 mut BaggState,
    is_agg: bool,
    idx: usize,
    cx: *mut sift_abi::PgNode,
    kind: u32,
    typid: u32,
    dres: i32,
    expr: *mut sift_abi::PgNode,
    filt: *mut sift_abi::PgNode,
    is_gen: bool,
}
fn setup_col(
    SetupColArgs {
        st,
        is_agg,
        idx,
        cx,
        kind,
        typid,
        dres,
        expr,
        filt,
        is_gen,
    }: SetupColArgs<'_>,
) -> Result<(i16, i16), SiftError> {
    let nat = typid != 0 && join_host::ext::aggregate_class(u64::from(typid), 0)?[2] != 0;
    let nvt = if nat {
        join_host::ext::result_type(u64::from(typid), 0, ptr::null_mut())?[0] as u32
    } else {
        0
    };
    let pl = bagg_compile_col(sift_planner::join::batch_agg::BaggCompileColArgs {
        is_agg,
        idx: idx as i32,
        kind,
        typid,
        type_native: nat,
        native_vtype: nvt,
        direct_resno: dres,
        has_arg: !expr.is_null(),
        has_filt: !filt.is_null(),
        is_gen,
    });
    if is_agg && kind == SAGG_COUNT_STAR {
        return Ok((pl.scale, pl.attno));
    }
    let mut ce: BaggColEval = unsafe { core::mem::zeroed() };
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
    if dres == 0 && !expr.is_null() {
        ce.expr = join_host::init_expr(expr, st.node)?;
        ce.expr_cols = batch_outer_cols(expr)?;
    }
    if !filt.is_null() {
        for f in 0..st.nfilters {
            if pg_equal(st.filters[f].node.cast(), filt)? {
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
            st.filter_cols = join_host::add_members(st.filter_cols, batch_outer_cols(filt)?)?;
        }
    }
    if pl.need_buf {
        ce.data = join_host::aligned(cx, (SIFT_VEC_LEN * pl.cell_size + SIFT_VEC_PAD) as u64)?;
        ce.valid = join_host::context_zero(cx, (SIFT_VEC_WORDS * size_of::<u64>()) as u64)?.cast();
        ce.vec = CSiftVec {
            data: ce.data.cast(),
            valid: ce.valid,
            dense: true,
            r#type: ce.vtype,
            typid: if ce.vtype == SVEC_DATUM { typid } else { 0 },
            typlen: ce.typlen,
            typbyval: ce.typbyval,
            ..unsafe { core::mem::zeroed() }
        };
    }
    if is_agg {
        st.aggs[idx] = ce;
    } else {
        st.keys[idx] = ce;
    }
    Ok((pl.scale, pl.attno))
}
fn eval_batch_col(
    st: &mut BaggState,
    is_agg: bool,
    idx: usize,
) -> Result<*mut CSiftVec, SiftError> {
    unsafe {
        let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
        let ce = if is_agg {
            &mut st.aggs[idx]
        } else {
            &mut st.keys[idx]
        };
        let n = st.in_batch.nrows;
        let nwords = usize::from(n).div_ceil(64);
        let mask_opt: Option<&[u64]> = if ce.filter_idx >= 0 {
            Some(&st.filters[ce.filter_idx as usize].mask[..nwords])
        } else {
            let sel = &*st.in_batch.sel;
            if sel.all_active {
                None
            } else {
                Some(&sel.mask[..nwords])
            }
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
            if src.r#type == ce.vtype {
                if ce.filter_idx < 0 {
                    return Ok(src_ptr.cast_mut());
                }
                ce.vec = *src;
                ce.vec.valid = ce.valid;
                ce.vec.all_valid = false;
                {
                    let sv = if src.all_valid || src.valid.is_null() {
                        &[]
                    } else {
                        opt_slice(src.valid, nwords)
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
            ce.vec.data = ce.data.cast();
            ce.vec.valid = ce.valid;
            ce.vec.len = n;
            ce.vec.all_valid = false;
            ce.vec.dense = true;
            ce.vec.sel = ptr::null_mut();
            ce.vec.r#type = ce.vtype;
            let dv = opt_slice_mut(ce.valid, SIFT_VEC_WORDS);
            if ce.is_count_filt {
                let d64 = opt_slice_mut(ce.data.cast::<i64>(), usize::from(n));
                bagg_fill_count_filt(n, mask_opt, d64, dv);
                return Ok(&raw mut ce.vec);
            }
            nrows = bagg_extract_active_rows(n, mask_opt, dv, &mut st.row_buf[..usize::from(n)]);
            let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?;
            for i in 0..usize::from(nrows) {
                let r = st.row_buf[i];
                let (val, isnull) = if !ce.expr.is_null() {
                    join_host::reset_expr_context(ecxt)?;
                    let old = join_host::switch_context(per_tuple)?[0];
                    pipe_batch_slot_cols(&st.in_batch, r, ce.expr_cols, st.in_slot)?;
                    join_host::set_exprcontext_ecxt_outertuple(ecxt, st.in_slot)?;
                    let ev = join_host::complex::tail::eval_expr(ce.expr, ecxt)?;
                    join_host::switch_context(old)?[0];
                    (ev.0, ev.1 != 0)
                } else {
                    let d = join_host::complex::tail::vec_datum_res(
                        src_ptr.cast_mut().cast(),
                        u64::from(r),
                        u64::from(ce.typid),
                        0,
                    )?;
                    (d.0, d.1 != 0)
                };
                if !isnull {
                    let ri = usize::from(r);
                    *ce.valid.add(ri >> 6) |= 1u64 << (ri & 63);
                    batch_put_value(BatchPutValueArgs {
                        vtype: ce.vtype,
                        data: ce.data,
                        r,
                        d: val,
                        typid: ce.typid,
                        typbyval: ce.typbyval,
                        typlen: ce.typlen,
                        cx: st.eval_cx,
                    })?;
                }
            }
        }
        Ok(&raw mut ce.vec)
    }
}
fn bagg_run(st: &mut BaggState) -> Result<(), SiftError> {
    unsafe {
        let estate =
            join_host::structs::tail::plan_state(st.node)?[2] as usize as *mut sift_abi::PgNode;
        let qcx =
            join_host::structs::tail::executor(estate, 0)?[0] as usize as *mut sift_abi::PgNode;
        let scan_slot = join_host::structs::tail::update_state(st.node, ptr::null_mut(), 0)?[0];
        let desc = join_host::complex::tail::slot_values(scan_slot, 0)?.2;
        let old = join_host::switch_context(qcx)?[0];
        st.run_cx =
            join_host::create_context(qcx, c"sift batch agg run".as_ptr().cast_mut().cast())?
                .cast();
        st.eval_cx = join_host::create_context(
            st.run_cx,
            c"sift batch agg eval".as_ptr().cast_mut().cast(),
        )?
        .cast();
        st.group =
            join_host::ext::group_new((&raw const st.spec).cast_mut().cast(), st.run_cx, desc)?;
        join_host::switch_context(old)?[0];
        while batch_pull(&mut st.puller, &mut st.in_batch)? {
            pg_cfi(false)?;
            let n_active = (*st.in_batch.sel).n_active;
            if n_active == 0 {
                continue;
            }
            mcxt_reset(st.eval_cx.cast())?;
            st.rows_in += u64::from(n_active);
            if st.nfilters > 0 {
                let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
                pipe_batch_eval_filters(
                    &st.in_batch,
                    ecxt,
                    st.in_slot,
                    st.filter_cols,
                    &mut st.filters[..st.nfilters],
                )?;
            }
            for k in 0..st.nkeys {
                st.keyvec[k] = eval_batch_col(st, false, k)?;
            }
            for j in 0..st.naggs {
                let kind = (*st.spec.agg.add(j)).kind;
                st.argvec[j] = if kind == SAGG_COUNT_STAR {
                    ptr::null_mut()
                } else {
                    eval_batch_col(st, true, j)?
                };
                st.argvec[st.naggs + j] = ptr::null_mut();
            }
            join_host::switch_context(st.run_cx)?[0];
            join_host::ext::tail::group_update(
                st.group,
                st.in_batch.sel.cast(),
                st.keyvec.as_ptr().cast_mut().cast(),
                st.argvec.as_ptr().cast_mut().cast(),
            )?;
            join_host::switch_context(old)?[0];
        }
        join_host::switch_context(st.run_cx)?[0];
        join_host::ext::tail::group_finish(st.group)?;
        st.ran = true;
        join_host::switch_context(old)?[0];
        Ok(())
    }
}
fn bagg_next_group(st: &mut BaggState) -> Result<*mut sift_abi::PgNode, SiftError> {
    let slot = join_host::structs::tail::update_state(st.node, ptr::null_mut(), 0)?[0];
    if !st.ran {
        bagg_run(st)?;
    }
    join_host::clear_slot(slot)?;
    let sl = join_host::complex::tail::slot_values(slot, 0)?;
    if join_host::ext::group_next(st.group, sl.0, sl.1)?[0] == 0 {
        return Ok(ptr::null_mut());
    }
    st.groups_out += 1;
    join_host::store_virtual(slot).map(|v| v[0])
}
pub fn cb_bagg_batch_next(
    ctx: *mut sift_abi::PgNode,
    out_ptr: *mut sift_abi::PgNode,
) -> Result<u64, SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<BaggState>();
        let out = &mut *out_ptr.cast::<CSiftPipeBatch>();
        pump_pipe_batch(st.node, out, |ecxt| {
            pg_cfi(false)?;
            join_host::reset_expr_context(ecxt)?;
            bagg_next_group(st)
        })
    }
}
pub fn cb_bagg_batch_reset(ctx: *mut sift_abi::PgNode) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<BaggState>();
        if !st.group.is_null() {
            join_host::ext::tail::group_free(st.group)?;
            st.group = ptr::null_mut();
        }
        if !st.run_cx.is_null() {
            mcxt_delete(st.run_cx.cast())?;
            st.run_cx = ptr::null_mut();
            st.eval_cx = ptr::null_mut();
        }
        st.ran = false;
        batch_puller_reset(&mut st.puller)?;
        batch_emitter_reset(&mut st.emitter);
        Ok(())
    }
}
pub fn bagg_cscan_exec(
    op: JoinScanStep,
    node: *mut sift_abi::PgNode,
    a: *mut sift_abi::PgNode,
    b: *mut sift_abi::PgNode,
    flags: c_int,
) -> Result<*mut sift_abi::PgNode, SiftError> {
    match op {
        JoinScanStep::Begin => {
            let plan =
                join_host::structs::tail::plan_state(node)?[1] as usize as *mut sift_abi::PgNode;
            let p2 = join_host::structs::tail::scan(plan)?;
            let priv_l = p2[3] as usize as *mut sift_abi::PgNode;
            let keys_in = list_nth(priv_l.cast(), 0)?.cast::<c_void>();
            let aggs_in = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
            let groups_est = (join_host::integer_value(list_nth(priv_l.cast(), 2)?.cast())? as i64
                as i32)
                .max(1) as u32;
            let child = join_host::init_node(
                list_nth(p2[2] as usize as *mut sift_abi::PgList, 0)?.cast(),
                a,
                i64::from(flags) as u64,
            )?;
            join_host::structs::tail::update_state(node, list_make_ptrs(&[u64_p(child)])?, 1)?[0];
            let rdesc = join_host::result_desc(child)?;
            let in_slot = join_host::single_slot(rdesc, 0)?;
            let qcx =
                join_host::structs::tail::executor(a, 0)?[0] as usize as *mut sift_abi::HostMemCtx;
            let nkeys = list_len(keys_in.cast())?;
            let naggs = list_len(aggs_in.cast())?;
            let (raw, own_slot) = unsafe { pg_own_box(qcx, core::mem::zeroed::<BaggState>()) }?;
            let st = unsafe { &mut *raw };
            st.own_slot = own_slot.cast();
            st.node = node;
            st.child = child;
            st.in_slot = in_slot;
            st.nkeys = nkeys;
            st.naggs = naggs;
            pipe_batch_init(&mut st.in_batch, qcx.cast(), rdesc)?;
            batch_puller_init(&mut st.puller, a.cast(), child, qcx.cast())?;
            st.spec.nkeys = nkeys as c_int;
            st.spec.naggs = naggs as c_int;
            st.spec.groups_est = groups_est;
            st.spec.key = join_host::context_zero(
                ptr::null_mut(),
                (nkeys.max(1) * size_of::<CSiftAggCol>()) as u64,
            )?
            .cast();
            st.spec.agg = join_host::context_zero(
                ptr::null_mut(),
                (naggs.max(1) * size_of::<CSiftAggCall>()) as u64,
            )?
            .cast();
            for k in 0..nkeys {
                let item = list_nth(keys_in.cast(), k)?.cast::<c_void>();
                let expr = list_nth(item.cast(), 2)?.cast::<c_void>();
                let typid = pg_expr_type(expr.cast())?;
                let dres =
                    join_host::integer_value(list_nth(item.cast(), 0)?.cast())? as i64 as i32;
                let coll = join_host::integer_value(list_nth(item.cast(), 1)?.cast())? as u32;
                let (scale, attno) = setup_col(SetupColArgs {
                    st,
                    is_agg: false,
                    idx: k,
                    cx: qcx.cast(),
                    kind: 0,
                    typid,
                    dres,
                    expr: expr.cast(),
                    filt: ptr::null_mut(),
                    is_gen: false,
                })?;
                unsafe {
                    *st.spec.key.add(k) = CSiftAggCol {
                        attno: i32::from(attno),
                        typid,
                        scale: i32::from(scale),
                        collid: coll,
                        ..core::mem::zeroed()
                    };
                }
            }
            for j in 0..naggs {
                let item = list_nth(aggs_in.cast(), j)?.cast::<c_void>();
                let meta = list_nth(item.cast(), 0)?.cast::<c_void>();
                let kind = list_nth_int(meta.cast(), 0)? as u32;
                let atyp = list_nth_int(meta.cast(), 1)? as u32;
                let rtyp = list_nth_int(meta.cast(), 2)? as u32;
                let is_gen = list_nth_int(meta.cast(), 3)? != 0;
                let dres =
                    join_host::integer_value(list_nth(item.cast(), 1)?.cast())? as i64 as i32;
                let arg = list_nth(item.cast(), 2)?.cast::<c_void>();
                let filt = list_nth(item.cast(), 3)?.cast::<c_void>();
                let (scale, attno) = setup_col(SetupColArgs {
                    st,
                    is_agg: true,
                    idx: j,
                    cx: qcx.cast(),
                    kind,
                    typid: atyp,
                    dres,
                    expr: arg.cast(),
                    filt: filt.cast(),
                    is_gen,
                })?;
                unsafe {
                    *st.spec.agg.add(j) = CSiftAggCall {
                        kind,
                        arg: CSiftAggCol {
                            attno: i32::from(attno),
                            typid: atyp,
                            scale: i32::from(scale),
                            ..core::mem::zeroed()
                        },
                        restype: rtyp,
                        ..core::mem::zeroed()
                    };
                }
                if is_gen {
                    st.spec.genref = p_u64(list_append(
                        u64_p(st.spec.genref),
                        u64_p(list_nth(item.cast(), 4)?),
                    )?);
                }
            }
            batch_pipe::register_batches(a.cast(), node, c"SiftAgg", 2, raw.cast())?;
            Ok(ptr::null_mut())
        }
        JoinScanStep::Next => {
            let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
            bagg_next_group(unsafe { &mut *cs[2].cast::<BaggState>() })
        }
        JoinScanStep::End => {
            let estate = join_host::structs::tail::plan_state(node)?[2] as usize
                as *mut sift_abi::PgExecutorState;
            sift_batch_unregister(estate, node);
            cscan_end_owned::<BaggState, _>(node, |_, raw| {
                cb_bagg_batch_reset(raw.cast())?;
                let st = unsafe { &mut *raw };
                unsafe {
                    batch_puller_free(&mut st.puller);
                    pipe_batch_free(&mut st.in_batch)?;
                    batch_emitter_free(&mut st.emitter)?;
                }
                join_host::drop_slot(st.in_slot)?;
                join_host::end_node(st.child)?;
                Ok(st.own_slot)
            })
        }
        JoinScanStep::Rescan => {
            let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
            let child = unsafe { (&*cs[2].cast::<BaggState>()).child };
            join_host::ext::tail::rescan_child(node, child)?;
            cb_bagg_batch_reset(cs[2])?;
            Ok(ptr::null_mut())
        }
        JoinScanStep::Explain => {
            let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
            let st = unsafe { &*cs[2].cast::<BaggState>() };
            let kind_ptr = if !st.puller.prod.is_null() {
                unsafe { (*st.puller.prod).kind }
            } else if !st.puller.arm_pullers.is_null() {
                c"SiftUnion".as_ptr()
            } else {
                c"Adapter".as_ptr()
            };
            join_host::explain_text(b, c"Batch Input", kind_ptr)?;
            if join_host::explainstate_analyze(b)? != 0 && st.ran {
                join_host::explain_count(b, c"Input Rows", st.rows_in)?;
                join_host::explain_count(b, c"Direct Batches", st.puller.batches_direct)?;
                if st.nfilters > 0 {
                    join_host::explain_count(b, c"Shared Filters", st.nfilters as u64)?;
                }
            }
            Ok(ptr::null_mut())
        }
        _ => Ok(ptr::null_mut()),
    }
}
