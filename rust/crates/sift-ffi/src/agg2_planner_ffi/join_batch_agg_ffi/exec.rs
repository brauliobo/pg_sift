//! CustomScan executor for Sift Batch Aggregate.

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::agg::{SAGG_COUNT_STAR, SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_host::SiftError;
use sift_planner::join_batch_agg::{
    BAGG_EVAL_DONE_VEC, BAGG_EVAL_USE_SRC, bagg_compile_col, bagg_extract_active_rows,
    bagg_fill_count_filt, bagg_mask_direct_valid,
};

use crate::agg_exec_f2_ffi::CSiftVec;
use crate::agg_exec_f2_ffi::expr_str::CSiftAggCol;
use crate::guard::{opt_slice, opt_slice_mut};
use crate::r3_aex_ffi::agg_abi::{CSiftAggCall, CSiftAggSpec};
use crate::r3_ajsp_ffi::join_batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_emitter_reset,
    batch_outer_cols, batch_pull, batch_puller_free, batch_puller_init, batch_puller_reset,
    batch_put_value, batch_register, pipe_batch_eval_filters, pipe_batch_free, pipe_batch_init,
    pipe_batch_slot_cols, sift_batch_unregister,
};
use crate::r3_ajsp_ffi::join_pg_leaf::{
    CSiftBatchFilter, cscan_end_owned, jpg, jpg_in, jpg4, list_append, list_len, list_make_ptrs,
    list_nth, list_nth_int, mcxt_delete, mcxt_reset, p_u64, pc_u64, pg_cfi, pg_equal, pg_expr_type,
    pg_own_box, pump_pipe_batch, u64_p, u64_pm,
};
use crate::r3_f1_ws_ffi::abi::{SIFT_VEC_ALIGN, SIFT_VEC_PAD, SVEC_DATUM};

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
    let nat = typid != 0 && jpg4(124, u64::from(typid), 0, 0, &[])?[2] != 0;
    let nvt = if nat {
        jpg4(125, u64::from(typid), 0, 0, &[])?[0] as u32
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
        let ti = jpg4(503, u64::from(typid), 0, 0, &[])?;
        ce.typlen = ti[0] as i64 as i16;
        ce.typbyval = ti[1] != 0;
    }
    if dres == 0 && expr != 0 {
        ce.expr = jpg(100, expr, st.node, 2)?;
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
            st.filters[fi].state = p_u64(jpg(100, filt, st.node, 2)?);
            st.filter_cols = jpg(5, st.filter_cols, batch_outer_cols(filt)?, 5)?;
        }
    }
    if pl.need_buf {
        ce.data = p_u64(jpg_in(
            103,
            cx,
            (SIFT_VEC_LEN * pl.cell_size + SIFT_VEC_PAD) as u64,
            4,
            &[SIFT_VEC_ALIGN as u64],
        )?);
        ce.valid = p_u64(jpg(103, cx, (SIFT_VEC_WORDS * size_of::<u64>()) as u64, 5)?);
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
    let ecxt = jpg4(82, st.node, 0, 0, &[])?[3];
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
        // SAFETY: `st.in_batch.sel` is valid.
        let sel = unsafe { &*st.in_batch.sel };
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
        // SAFETY: `src_ptr` points into `st.in_batch.col`.
        let src = unsafe { &*src_ptr };
        if src.r#type == ce.vtype {
            if ce.filter_idx < 0 {
                return Ok(src_ptr.cast_mut());
            }
            ce.vec = *src;
            ce.vec.valid = ce.valid;
            ce.vec.all_valid = false;
            // SAFETY: `src.valid` and `ce.valid` cover `nwords` / `SIFT_VEC_WORDS`.
            unsafe {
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
        // SAFETY: `ce.valid` covers `SIFT_VEC_WORDS`.
        let dv = unsafe { opt_slice_mut(ce.valid, SIFT_VEC_WORDS) };
        if ce.is_count_filt {
            // SAFETY: `ce.data` covers `n` i64s.
            let d64 = unsafe { opt_slice_mut(ce.data.cast::<i64>(), usize::from(n)) };
            bagg_fill_count_filt(n, mask_opt, d64, dv);
            return Ok(&raw mut ce.vec);
        }
        nrows = bagg_extract_active_rows(n, mask_opt, dv, &mut st.row_buf[..usize::from(n)]);
        let per_tuple = jpg(101, ecxt, 0, 2)?;
        for i in 0..usize::from(nrows) {
            let r = st.row_buf[i];
            let (val, isnull) = if ce.expr != 0 {
                jpg(106, ecxt, 0, 2)?;
                let old = jpg(103, per_tuple, 0, 2)?;
                pipe_batch_slot_cols(&st.in_batch, r, ce.expr_cols, st.in_slot)?;
                jpg(106, ecxt, st.in_slot, 4)?;
                let ev = jpg4(506, ce.expr, ecxt, 1, &[])?;
                jpg(103, old, 0, 2)?;
                (ev[0], ev[1] != 0)
            } else {
                let d = jpg4(
                    507,
                    u64_p(src_ptr),
                    u64::from(r),
                    5,
                    &[u64::from(ce.typid), 0],
                )?;
                (d[0], d[1] != 0)
            };
            if !isnull {
                let ri = usize::from(r);
                // SAFETY: `ri >> 6 < SIFT_VEC_WORDS`.
                unsafe { *ce.valid.add(ri >> 6) |= 1u64 << (ri & 63) };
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

fn bagg_run(st: &mut BaggState) -> Result<(), SiftError> {
    let estate = jpg4(82, st.node, 0, 0, &[])?[2];
    let qcx = jpg4(86, estate, 0, 0, &[])?[0];
    let scan_slot = jpg4(94, st.node, 0, 0, &[])?[0];
    let desc = jpg4(506, scan_slot, 0, 3, &[])?[2];
    let old = jpg(103, qcx, 0, 2)?;
    st.run_cx = jpg_in(103, qcx, u64_p(c"sift batch agg run".as_ptr()), 3, &[0])?;
    st.eval_cx = jpg_in(
        103,
        st.run_cx,
        u64_p(c"sift batch agg eval".as_ptr()),
        3,
        &[0],
    )?;
    st.group = jpg_in(141, u64_p(&st.spec), st.run_cx, 0, &[0, desc, 0])?;
    jpg(103, old, 0, 2)?;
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
            let ecxt = jpg4(82, st.node, 0, 0, &[])?[3];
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
        jpg(103, st.run_cx, 0, 2)?;
        jpg_in(
            148,
            st.group,
            u64_pm(st.in_batch.sel),
            1,
            &[u64_p(st.keyvec.as_ptr()), u64_p(st.argvec.as_ptr())],
        )?;
        jpg(103, old, 0, 2)?;
    }
    jpg(103, st.run_cx, 0, 2)?;
    jpg(148, st.group, 0, 2)?;
    st.ran = true;
    jpg(103, old, 0, 2)?;
    Ok(())
}

fn bagg_next_group(st: &mut BaggState) -> Result<u64, SiftError> {
    let slot = jpg4(94, st.node, 0, 0, &[])?[0];
    if !st.ran {
        bagg_run(st)?;
    }
    jpg(107, slot, 0, 1)?;
    let sl = jpg4(506, slot, 0, 3, &[])?;
    if jpg_in(141, st.group, sl[0], 1, &[sl[1]])? == 0 {
        return Ok(0);
    }
    st.groups_out += 1;
    jpg(102, slot, 0, 1)
}

pub(crate) fn cb_bagg_batch_next(ctx: *mut c_void, out_ptr: u64) -> Result<u64, SiftError> {
    // SAFETY: `ctx` is a valid `*mut BaggState`, `out_ptr` is `CSiftPipeBatch*`.
    let st = unsafe { &mut *ctx.cast::<BaggState>() };
    let out = unsafe { &mut *p_u64::<CSiftPipeBatch>(out_ptr) };
    pump_pipe_batch(st.node, out, |ecxt| {
        pg_cfi(false)?;
        jpg(106, ecxt, 0, 2)?;
        bagg_next_group(st)
    })
}

pub(crate) fn cb_bagg_batch_reset(ctx: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: `ctx` is a valid `*mut BaggState`.
    let st = unsafe { &mut *ctx.cast::<BaggState>() };
    if st.group != 0 {
        jpg(148, st.group, 0, 3)?;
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

pub(crate) fn bagg_cscan_exec(
    op: u32,
    node: u64,
    a: u64,
    b: u64,
    flags: c_int,
) -> Result<u64, SiftError> {
    match op {
        1 => {
            // bagg_begin
            let plan = jpg4(82, node, 0, 0, &[])?[1];
            let p2 = jpg4(80, plan, 0, 0, &[])?;
            let priv_l = p2[3];
            let keys_in = list_nth(priv_l, 0)?;
            let aggs_in = list_nth(priv_l, 1)?;
            let groups_est = (jpg(14, list_nth(priv_l, 2)?, 0, 3)? as i64 as i32).max(1) as u32;
            let child = jpg_in(100, list_nth(p2[2], 0)?, a, 0, &[i64::from(flags) as u64])?;
            jpg(94, node, list_make_ptrs(&[child])?, 1)?;
            let rdesc = jpg(100, child, 0, 1)?;
            let in_slot = jpg(102, rdesc, 0, 0)?;
            let qcx = jpg4(86, a, 0, 0, &[])?[0];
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
            st.spec.key = p_u64(jpg(
                103,
                0,
                (nkeys.max(1) * size_of::<CSiftAggCol>()) as u64,
                5,
            )?);
            st.spec.agg = p_u64(jpg(
                103,
                0,
                (naggs.max(1) * size_of::<CSiftAggCall>()) as u64,
                5,
            )?);
            for k in 0..nkeys {
                let item = list_nth(keys_in, k)?;
                let expr = list_nth(item, 2)?;
                let typid = pg_expr_type(expr)?;
                let dres = jpg(14, list_nth(item, 0)?, 0, 3)? as i64 as i32;
                let coll = jpg(14, list_nth(item, 1)?, 0, 3)? as u32;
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
                let dres = jpg(14, list_nth(item, 1)?, 0, 3)? as i64 as i32;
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
            let cbs = jpg4(145, 0, 0, 2, &[])?;
            batch_register(a, node, c"SiftAgg".as_ptr(), cbs[2], cbs[3], u64_pm(raw))?;
            jpg(94, node, u64_pm(raw), 2)?;
            Ok(0)
        }
        2 => {
            // bagg_next
            let cs = jpg4(94, node, 0, 0, &[])?;
            // SAFETY: `cs[2]` is our live `BaggState*`.
            bagg_next_group(unsafe { &mut *p_u64::<BaggState>(cs[2]) })
        }
        3 => {
            let estate = jpg4(82, node, 0, 0, &[])?[2];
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
                jpg(107, st.in_slot, 0, 0)?;
                jpg(106, st.child, 0, 0)?;
                Ok(st.own_slot)
            })
        }
        4 => {
            // bagg_rescan
            let cs = jpg4(94, node, 0, 0, &[])?;
            // SAFETY: `cs[2]` is our live `BaggState*`.
            let child = unsafe { (&*pc_u64::<BaggState>(cs[2])).child };
            jpg(148, node, child, 7)?;
            cb_bagg_batch_reset(p_u64(cs[2]))?;
            Ok(0)
        }
        5 => {
            // bagg_explain
            let cs = jpg4(94, node, 0, 0, &[])?;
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
            jpg_in(
                109,
                b,
                u64_p(c"Batch Input".as_ptr()),
                0,
                &[u64_p(kind_ptr)],
            )?;
            if jpg(104, b, 0, 3)? != 0 && st.ran {
                jpg_in(109, b, u64_p(c"Input Rows".as_ptr()), 2, &[0, st.rows_in])?;
                jpg_in(
                    109,
                    b,
                    u64_p(c"Direct Batches".as_ptr()),
                    2,
                    &[0, st.puller.batches_direct],
                )?;
                if st.nfilters > 0 {
                    jpg_in(
                        109,
                        b,
                        u64_p(c"Shared Filters".as_ptr()),
                        2,
                        &[0, st.nfilters as u64],
                    )?;
                }
            }
            Ok(0)
        }
        _ => Ok(0),
    }
}
