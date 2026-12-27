//! CustomScan executor for Sift Batch Aggregate.

use crate::plan::host::join as join_host;
use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_COUNT_STAR, SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;
use sift_planner::join::batch_agg::BAGG_EVAL_DONE_VEC;
use sift_planner::join::batch_agg::BAGG_EVAL_USE_SRC;
use sift_planner::join::batch_agg::bagg_compile_col;
use sift_planner::join::batch_agg::bagg_extract_active_rows;
use sift_planner::join::batch_agg::bagg_fill_count_filt;
use sift_planner::join::batch_agg::bagg_mask_direct_valid;

use crate::guard::{opt_slice, opt_slice_mut};
use crate::plan::join::batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_emitter_reset,
    batch_outer_cols, batch_pull, batch_puller_free, batch_puller_init, batch_puller_reset,
    batch_put_value, batch_register, pipe_batch_eval_filters, pipe_batch_free, pipe_batch_init,
    pipe_batch_slot_cols, sift_batch_unregister,
};
use crate::plan::join::pg::CSiftBatchFilter;
use crate::plan::join::pg::cscan_end_owned;
use crate::plan::join::pg::list_append;
use crate::plan::join::pg::list_len;
use crate::plan::join::pg::list_make_ptrs;
use crate::plan::join::pg::list_nth;
use crate::plan::join::pg::list_nth_int;
use crate::plan::join::pg::mcxt_delete;
use crate::plan::join::pg::mcxt_reset;
use crate::plan::join::pg::p_u64;
use crate::plan::join::pg::pc_u64;
use crate::plan::join::pg::pg_cfi;
use crate::plan::join::pg::pg_equal;
use crate::plan::join::pg::pg_expr_type;
use crate::plan::join::pg::pg_own_box;
use crate::plan::join::pg::pump_pipe_batch;
use crate::plan::join::pg::u64_p;
use crate::plan::join::pg::u64_pm;
use sift_abi::agg::SVEC_DATUM;
use sift_pg_agg_abi::agg::{CSiftAggCall, CSiftAggSpec};
use sift_pg_agg_abi::core_expr_str::CSiftAggCol;
use sift_pg_agg_abi::f1_abi_ws::{SIFT_VEC_ALIGN, SIFT_VEC_PAD};
use sift_pg_agg_abi::vector::CSiftVec;

use super::{BAGG_MAX_AGGS, BAGG_MAX_KEYS};

#[derive(Copy, Clone)]
struct BaggColEval {
    direct_resno: i32,
    filter_idx: i32,
    typid: u32,
    typlen: i16,
    typbyval: bool,
    is_count_filt: bool,
    vtype: u32,
    expr: u64,
    expr_cols: u64,
    vec: CSiftVec,
    data: *mut c_void,
    valid: *mut u64,
}

struct BaggState {
    own_slot: *mut c_void,
    node: u64,
    child: u64,
    puller: CSiftBatchPuller,
    in_batch: CSiftPipeBatch,
    emitter: CSiftBatchEmitter,
    in_slot: u64,
    run_cx: u64,
    eval_cx: u64,
    spec: CSiftAggSpec,
    group: u64,
    nkeys: usize,
    naggs: usize,
    nfilters: usize,
    filters: [CSiftBatchFilter; BAGG_MAX_AGGS],
    filter_cols: u64,
    keys: [BaggColEval; BAGG_MAX_KEYS],
    aggs: [BaggColEval; BAGG_MAX_AGGS],
    keyvec: [*mut CSiftVec; BAGG_MAX_KEYS],
    argvec: [*mut CSiftVec; BAGG_MAX_AGGS * 2],
    row_buf: [u16; SIFT_VEC_LEN],
    ran: bool,
    rows_in: u64,
    groups_out: u64,
}

#[allow(clippy::too_many_arguments)]
fn setup_col(
    st: &mut BaggState,
    is_agg: bool,
    idx: usize,
    cx: u64,
    kind: u32,
    typid: u32,
    dres: i32,
    expr: u64,
    filt: u64,
    is_gen: bool,
) -> Result<(i16, i16), SiftError> {
    let nat = typid != 0 && join_host::ext::aggregate_class(u64::from(typid), 0)?[2] != 0;
    let nvt = if nat {
        join_host::ext::result_type(u64::from(typid), 0, 0)?[0] as u32
    } else {
        0
    };
    let pl = bagg_compile_col(
        is_agg,
        idx as i32,
        kind,
        typid,
        nat,
        nvt,
        dres,
        expr != 0,
        filt != 0,
        is_gen,
    );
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
        let ti = join_host::complex::type_info(u64::from(typid), 0, 0, &[])?;
        ce.typlen = ti[0] as i64 as i16;
        ce.typbyval = ti[1] != 0;
    }
    if dres == 0 && expr != 0 {
        ce.expr = join_host::execute_node(expr, st.node, 2, &[])?[0];
        ce.expr_cols = batch_outer_cols(expr)?;
    }
    if filt != 0 {
        for f in 0..st.nfilters {
            if pg_equal(u64_pm(st.filters[f].node), filt)? {
                ce.filter_idx = f as i32;
                break;
            }
        }
        if ce.filter_idx < 0 {
            let fi = st.nfilters;
            st.nfilters += 1;
            ce.filter_idx = fi as i32;
            st.filters[fi].node = p_u64(filt);
            st.filters[fi].state = p_u64(join_host::execute_node(filt, st.node, 2, &[])?[0]);
            st.filter_cols =
                join_host::change_bitmap(st.filter_cols, batch_outer_cols(filt)?, 5)?[0];
        }
    }
    if pl.need_buf {
        ce.data = p_u64(
            join_host::memory(
                cx,
                (SIFT_VEC_LEN * pl.cell_size + SIFT_VEC_PAD) as u64,
                4,
                &[SIFT_VEC_ALIGN as u64],
            )?[0],
        );
        ce.valid =
            p_u64(join_host::memory(cx, (SIFT_VEC_WORDS * size_of::<u64>()) as u64, 5, &[])?[0]);
        ce.vec = CSiftVec {
            data: ce.data,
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
    // SAFETY: pointer, alignment, and lifetime invariants are upheld by the surrounding bounds checks.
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
            ce.vec.data = ce.data;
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
            let per_tuple = join_host::executor_state(ecxt, 0, 2)?[0];
            for i in 0..usize::from(nrows) {
                let r = st.row_buf[i];
                let (val, isnull) = if ce.expr != 0 {
                    join_host::finish_node(ecxt, 0, 2, &[])?[0];
                    let old = join_host::memory(per_tuple, 0, 2, &[])?[0];
                    pipe_batch_slot_cols(&st.in_batch, r, ce.expr_cols, st.in_slot)?;
                    join_host::finish_node(ecxt, st.in_slot, 4, &[])?[0];
                    let ev = join_host::complex::tail::execute(ce.expr, ecxt, 1, &[])?;
                    join_host::memory(old, 0, 2, &[])?[0];
                    (ev[0], ev[1] != 0)
                } else {
                    let d = join_host::complex::tail::lookup(
                        u64_p(src_ptr),
                        u64::from(r),
                        5,
                        &[u64::from(ce.typid), 0],
                    )?;
                    (d[0], d[1] != 0)
                };
                if !isnull {
                    let ri = usize::from(r);
                    *ce.valid.add(ri >> 6) |= 1u64 << (ri & 63);
                    batch_put_value(
                        ce.vtype,
                        ce.data,
                        r,
                        val,
                        ce.typid,
                        ce.typbyval,
                        ce.typlen,
                        st.eval_cx,
                    )?;
                }
            }
        }
        Ok(&raw mut ce.vec)
    }
}

fn bagg_run(st: &mut BaggState) -> Result<(), SiftError> {
    let estate = join_host::structs::tail::plan_state(st.node)?[2];
    let qcx = join_host::structs::tail::executor(estate, 0)?[0];
    let scan_slot = join_host::structs::tail::update_state(st.node, 0, 0)?[0];
    let desc = join_host::complex::tail::execute(scan_slot, 0, 3, &[])?[2];
    let old = join_host::memory(qcx, 0, 2, &[])?[0];
    st.run_cx = join_host::memory(qcx, u64_p(c"sift batch agg run".as_ptr()), 3, &[0])?[0];
    st.eval_cx = join_host::memory(st.run_cx, u64_p(c"sift batch agg eval".as_ptr()), 3, &[0])?[0];
    st.group = join_host::ext::group(u64_p(&st.spec), st.run_cx, 0, &[0, desc, 0])?[0];
    join_host::memory(old, 0, 2, &[])?[0];
    while batch_pull(&mut st.puller, &mut st.in_batch)? {
        pg_cfi(false)?;
        // SAFETY: `st.in_batch.sel` is valid.
        let n_active = unsafe { (*st.in_batch.sel).n_active };
        if n_active == 0 {
            continue;
        }
        mcxt_reset(st.eval_cx)?;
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
            // SAFETY: `j < naggs`.
            let kind = unsafe { (*st.spec.agg.add(j)).kind };
            st.argvec[j] = if kind == SAGG_COUNT_STAR {
                ptr::null_mut()
            } else {
                eval_batch_col(st, true, j)?
            };
            st.argvec[st.naggs + j] = ptr::null_mut();
        }
        join_host::memory(st.run_cx, 0, 2, &[])?[0];
        join_host::ext::tail::result(
            st.group,
            u64_pm(st.in_batch.sel),
            1,
            &[u64_p(st.keyvec.as_ptr()), u64_p(st.argvec.as_ptr())],
        )?[0];
        join_host::memory(old, 0, 2, &[])?[0];
    }
    join_host::memory(st.run_cx, 0, 2, &[])?[0];
    join_host::ext::tail::result(st.group, 0, 2, &[])?[0];
    st.ran = true;
    join_host::memory(old, 0, 2, &[])?[0];
    Ok(())
}

fn bagg_next_group(st: &mut BaggState) -> Result<u64, SiftError> {
    let slot = join_host::structs::tail::update_state(st.node, 0, 0)?[0];
    if !st.ran {
        bagg_run(st)?;
    }
    join_host::finish_slot(slot, 0, 1, &[])?[0];
    let sl = join_host::complex::tail::execute(slot, 0, 3, &[])?;
    if join_host::ext::group(st.group, sl[0], 1, &[sl[1]])?[0] == 0 {
        return Ok(0);
    }
    st.groups_out += 1;
    join_host::slot(slot, 0, 1).map(|v| v[0])
}

pub fn cb_bagg_batch_next(ctx: *mut c_void, out_ptr: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut BaggState`, `out_ptr` is `CSiftPipeBatch*`.
    let st = unsafe { &mut *ctx.cast::<BaggState>() };
    let out = unsafe { &mut *p_u64::<CSiftPipeBatch>(out_ptr) };
    pump_pipe_batch(st.node, out, |ecxt| {
        pg_cfi(false)?;
        join_host::finish_node(ecxt, 0, 2, &[])?[0];
        bagg_next_group(st)
    })
}

pub fn cb_bagg_batch_reset(ctx: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `ctx` is a valid `*mut BaggState`.
    let st = unsafe { &mut *ctx.cast::<BaggState>() };
    if st.group != 0 {
        join_host::ext::tail::result(st.group, 0, 3, &[])?[0];
        st.group = 0;
    }
    if st.run_cx != 0 {
        mcxt_delete(st.run_cx)?;
        st.run_cx = 0;
        st.eval_cx = 0;
    }
    st.ran = false;
    batch_puller_reset(&mut st.puller)?;
    // SAFETY: `st.emitter` is valid.
    unsafe { batch_emitter_reset(&mut st.emitter) };
    Ok(())
}

pub fn bagg_cscan_exec(op: u32, node: u64, a: u64, b: u64, flags: c_int) -> Result<u64, SiftError> {
    match op {
        1 => {
            // bagg_begin
            let plan = join_host::structs::tail::plan_state(node)?[1];
            let p2 = join_host::structs::tail::scan(plan)?;
            let priv_l = p2[3];
            let keys_in = list_nth(priv_l, 0)?;
            let aggs_in = list_nth(priv_l, 1)?;
            let groups_est = (join_host::make_value(list_nth(priv_l, 2)?, 0, 3, &[])?[0] as i64
                as i32)
                .max(1) as u32;
            let child =
                join_host::execute_node(list_nth(p2[2], 0)?, a, 0, &[i64::from(flags) as u64])?[0];
            join_host::structs::tail::update_state(node, list_make_ptrs(&[child])?, 1)?[0];
            let rdesc = join_host::execute_node(child, 0, 1, &[])?[0];
            let in_slot = join_host::slot(rdesc, 0, 0)?[0];
            let qcx = join_host::structs::tail::executor(a, 0)?[0];
            let nkeys = list_len(keys_in)?;
            let naggs = list_len(aggs_in)?;
            // SAFETY: zero-initialized `BaggState` is valid.
            let (raw, own_slot) = pg_own_box(qcx, unsafe { core::mem::zeroed::<BaggState>() })?;
            // SAFETY: `raw` is freshly created by `pg_own_box`.
            let st = unsafe { &mut *raw };
            st.own_slot = own_slot;
            st.node = node;
            st.child = child;
            st.in_slot = in_slot;
            st.nkeys = nkeys;
            st.naggs = naggs;
            pipe_batch_init(&mut st.in_batch, qcx, rdesc)?;
            batch_puller_init(&mut st.puller, a, child, qcx)?;
            st.spec.nkeys = nkeys as c_int;
            st.spec.naggs = naggs as c_int;
            st.spec.groups_est = groups_est;
            st.spec.key = p_u64(
                join_host::memory(0, (nkeys.max(1) * size_of::<CSiftAggCol>()) as u64, 5, &[])?[0],
            );
            st.spec.agg = p_u64(
                join_host::memory(0, (naggs.max(1) * size_of::<CSiftAggCall>()) as u64, 5, &[])?[0],
            );
            for k in 0..nkeys {
                let item = list_nth(keys_in, k)?;
                let expr = list_nth(item, 2)?;
                let typid = pg_expr_type(expr)?;
                let dres = join_host::make_value(list_nth(item, 0)?, 0, 3, &[])?[0] as i64 as i32;
                let coll = join_host::make_value(list_nth(item, 1)?, 0, 3, &[])?[0] as u32;
                let (scale, attno) = setup_col(st, false, k, qcx, 0, typid, dres, expr, 0, false)?;
                // SAFETY: `k < nkeys`.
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
                let item = list_nth(aggs_in, j)?;
                let meta = list_nth(item, 0)?;
                let kind = list_nth_int(meta, 0)? as u32;
                let atyp = list_nth_int(meta, 1)? as u32;
                let rtyp = list_nth_int(meta, 2)? as u32;
                let is_gen = list_nth_int(meta, 3)? != 0;
                let dres = join_host::make_value(list_nth(item, 1)?, 0, 3, &[])?[0] as i64 as i32;
                let arg = list_nth(item, 2)?;
                let filt = list_nth(item, 3)?;
                let (scale, attno) =
                    setup_col(st, true, j, qcx, kind, atyp, dres, arg, filt, is_gen)?;
                // SAFETY: `j < naggs`.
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
                    st.spec.genref =
                        p_u64(list_append(u64_pm(st.spec.genref), list_nth(item, 4)?)?);
                }
            }
            let cbs = join_host::ext::tail::callback(0, 0, 2, &[])?;
            batch_register(a, node, c"SiftAgg".as_ptr(), cbs[2], cbs[3], u64_pm(raw))?;
            join_host::structs::tail::update_state(node, u64_pm(raw), 2)?[0];
            Ok(0)
        }
        2 => {
            // bagg_next
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            // SAFETY: `cs[2]` is our live `BaggState*`.
            bagg_next_group(unsafe { &mut *p_u64::<BaggState>(cs[2]) })
        }
        3 => {
            let estate = join_host::structs::tail::plan_state(node)?[2];
            sift_batch_unregister(p_u64(estate), p_u64(node));
            cscan_end_owned::<BaggState, _>(node, |_, raw| {
                cb_bagg_batch_reset(raw.cast())?;
                // SAFETY: `raw` is our live `BaggState*`.
                let st = unsafe { &mut *raw };
                // SAFETY: all owned sub-structures are valid.
                unsafe {
                    batch_puller_free(&mut st.puller);
                    pipe_batch_free(&mut st.in_batch)?;
                    batch_emitter_free(&mut st.emitter)?;
                }
                join_host::finish_slot(st.in_slot, 0, 0, &[])?[0];
                join_host::finish_node(st.child, 0, 0, &[])?[0];
                Ok(st.own_slot)
            })
        }
        4 => {
            // bagg_rescan
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            // SAFETY: `cs[2]` is our live `BaggState*`.
            let child = unsafe { (&*pc_u64::<BaggState>(cs[2])).child };
            join_host::ext::tail::result(node, child, 7, &[])?[0];
            cb_bagg_batch_reset(p_u64(cs[2]))?;
            Ok(0)
        }
        5 => {
            // bagg_explain
            let cs = join_host::structs::tail::update_state(node, 0, 0)?;
            // SAFETY: `cs[2]` is our live `BaggState*`.
            let st = unsafe { &*pc_u64::<BaggState>(cs[2]) };
            let kind_ptr = if !st.puller.prod.is_null() {
                // SAFETY: `prod` is valid.
                unsafe { (*st.puller.prod).kind }
            } else if !st.puller.arm_pullers.is_null() {
                c"SiftUnion".as_ptr()
            } else {
                c"Adapter".as_ptr()
            };
            join_host::explain(b, u64_p(c"Batch Input".as_ptr()), 0, &[u64_p(kind_ptr)])?[0];
            if join_host::open_relation(b, 0, 3)?[0] != 0 && st.ran {
                join_host::explain(b, u64_p(c"Input Rows".as_ptr()), 2, &[0, st.rows_in])?[0];
                join_host::explain(
                    b,
                    u64_p(c"Direct Batches".as_ptr()),
                    2,
                    &[0, st.puller.batches_direct],
                )?[0];
                if st.nfilters > 0 {
                    join_host::explain(
                        b,
                        u64_p(c"Shared Filters".as_ptr()),
                        2,
                        &[0, st.nfilters as u64],
                    )?[0];
                }
            }
            Ok(0)
        }
        _ => Ok(0),
    }
}
