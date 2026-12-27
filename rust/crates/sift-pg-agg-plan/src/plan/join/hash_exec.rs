use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::hooks::child_resno;
use crate::hooks::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::plan::bridge::shells::CSiftGraceJoin;
use crate::plan::consts::{INNER_VAR, OUTER_VAR};
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_pull,
    batch_puller_free, batch_puller_init, batch_puller_reset, batch_register, pipe_batch_free,
    pipe_batch_init, pipe_batch_slot_at, sift_batch_unregister,
};
use crate::plan::join::grace::{
    CSiftGraceStats, CSiftJoinPair, sift_rs_gjoin_build, sift_rs_gjoin_probe,
};
use crate::plan::join::grace_spill::{
    sift_rs_gjoin_next_step, sift_rs_gjoin_probe_confirm, sift_rs_gjoin_probe_step,
};
use crate::plan::join::pg::{
    ExprCbHeader, cscan_end_owned, list_append, list_append_int, list_concat, list_len,
    list_make_ints, list_make_ptrs, list_nth, list_nth_int, mcxt_delete, mcxt_reset, p_u64, pc_u64,
    pg_cfi, pg_copy_object, pg_expr_type, pg_node_tag, pg_own_box, pg_var_info, pump_pipe_batch,
    u64_p, u64_pm,
};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_agg_exec::join_exec_driver::{
    JoinExecDriver, decode_join_plan_ints, grow_side_buf_cap, join_type_label, next_active_row,
};
use sift_host::SiftError;
use sift_pg_agg_abi::vector::CSiftBytes;
use sift_pg_agg_exec::vexpr::dkey::{sift_distinct_row_key_res, sift_dkey_null_res};
use sift_pg_base::guard::err_from_buf;
#[repr(C)]
struct JoinRemap {
    hdr: ExprCbHeader,
    otlist: u64,
    itlist: u64,
    only_inner: bool,
}
pub fn cb_mutate_remap_join_vars(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let rm = unsafe { &*ctx.cast::<JoinRemap>() };
    if pg_node_tag(n)? == 1 {
        let (_, _, ty, _, tm, co, _) = pg_var_info(n)?;
        if !rm.only_inner && rm.otlist != 0 {
            let r = child_resno(rm.otlist, n)?;
            if r > 0 {
                return join_host::complex::ast(
                    u64::from(OUTER_VAR),
                    r as u64,
                    2,
                    &[u64::from(ty), tm as u32 as u64, u64::from(co), 0],
                )
                .map(|v| v[0]);
            }
        }
        if rm.itlist != 0 {
            let r = child_resno(rm.itlist, n)?;
            if r > 0 {
                return join_host::complex::ast(
                    u64::from(INNER_VAR),
                    r as u64,
                    2,
                    &[u64::from(ty), tm as u32 as u64, u64::from(co), 0],
                )
                .map(|v| v[0]);
            }
        }
    }
    join_host::mutate(n, ctx as usize as u64, 0, &[]).map(|v| v[0])
}
pub fn join_plan_path(
    _root: u64,
    _rel: u64,
    best: u64,
    tlist: u64,
    _clauses: u64,
    custom_plans: u64,
) -> Result<u64, SiftError> {
    let cp = join_host::ext::tail::custom_path(best)?;
    let priv_l = cp[2];
    let op = list_nth(custom_plans, 0)?;
    let ip = list_nth(custom_plans, 1)?;
    let otl = join_host::structs::tail::plan(op)?[1];
    let itl = join_host::structs::tail::plan(ip)?[1];
    let head = list_nth(priv_l, 0)?;
    let okeys = list_nth(priv_l, 1)?;
    let ikeys = list_nth(priv_l, 2)?;
    let resid_in = list_nth(priv_l, 3)?;
    let post_in = list_nth(priv_l, 4)?;
    let nkeys = list_len(okeys)?;
    let mut ints = list_make_ints(&[
        list_nth_int(head, 0)?,
        list_nth_int(head, 1)?,
        list_nth_int(head, 2)?,
        nkeys as i32,
    ])?;
    let (mut oexprs, mut iexprs, mut resid_out, mut post_out) = (0u64, 0u64, 0u64, 0u64);
    for i in 0..nkeys {
        let ok = list_nth(okeys, i)?;
        let ik = list_nth(ikeys, i)?;
        let ores = if pg_node_tag(ok)? == 1 {
            child_resno(otl, ok)?
        } else {
            0
        };
        let ires = if pg_node_tag(ik)? == 1 {
            child_resno(itl, ik)?
        } else {
            0
        };
        let quad = list_make_ints(&[
            ores,
            ires,
            pg_expr_type(ok)? as i32,
            pg_expr_type(ik)? as i32,
        ])?;
        ints = list_concat(ints, quad)?;
        let mut orm = JoinRemap {
            hdr: ExprCbHeader { kind: 7 },
            otlist: otl,
            itlist: 0,
            only_inner: false,
        };
        let mut irm = JoinRemap {
            hdr: ExprCbHeader { kind: 7 },
            otlist: 0,
            itlist: itl,
            only_inner: true,
        };
        let oe = if ores == 0 {
            cb_mutate_remap_join_vars((&raw mut orm).cast::<c_void>(), pg_copy_object(ok)?)?
        } else {
            0
        };
        let ie = if ires == 0 {
            cb_mutate_remap_join_vars((&raw mut irm).cast::<c_void>(), pg_copy_object(ik)?)?
        } else {
            0
        };
        oexprs = list_append(oexprs, oe)?;
        iexprs = list_append(iexprs, ie)?;
    }
    let ntl = list_len(tlist)?;
    ints = list_append_int(ints, ntl as i32)?;
    for i in 0..ntl {
        let v = join_host::structs::target(list_nth(tlist, i)?)?[0];
        let o = child_resno(otl, v)?;
        let pair = if o > 0 {
            list_make_ints(&[0, o])?
        } else {
            list_make_ints(&[1, child_resno(itl, v)?])?
        };
        ints = list_concat(ints, pair)?;
    }
    if resid_in != 0 || post_in != 0 {
        let mut rm = JoinRemap {
            hdr: ExprCbHeader { kind: 7 },
            otlist: otl,
            itlist: itl,
            only_inner: false,
        };
        let rmp = (&raw mut rm).cast::<c_void>();
        for i in 0..list_len(resid_in)? {
            let q = pg_copy_object(list_nth(resid_in, i)?)?;
            resid_out = list_append(resid_out, cb_mutate_remap_join_vars(rmp, q)?)?;
        }
        for i in 0..list_len(post_in)? {
            let q = pg_copy_object(list_nth(post_in, i)?)?;
            post_out = list_append(post_out, cb_mutate_remap_join_vars(rmp, q)?)?;
        }
    }
    let cpriv = list_make_ptrs(&[ints, oexprs, iexprs, resid_out, post_out])?;
    join_host::complex::tail::cost(0, 0, 6, &[tlist, 0, cp[3], custom_plans, tlist, cpriv, 0])
        .map(|v| v[0])
}
struct AggJoinState {
    own_slot: *mut c_void,
    node: u64,
    jtype: u32,
    est_build_bytes: u64,
    nkeys: usize,
    key: [Vec<i16>; 2],
    ktyp: [Vec<u32>; 2],
    key_values: Vec<u64>,
    key_nulls: Vec<bool>,
    kexpr: [Vec<u64>; 2],
    resid_qual: u64,
    post_qual: u64,
    nout: usize,
    inner: Vec<bool>,
    resno: Vec<i16>,
    ops: u64,
    ips: u64,
    opuller: CSiftBatchPuller,
    ipuller: CSiftBatchPuller,
    obatch: CSiftPipeBatch,
    ibatch: CSiftPipeBatch,
    drv: JoinExecDriver,
    emitter: CSiftBatchEmitter,
    oslot: u64,
    islot: u64,
    vslot: [u64; 2],
    cx: u64,
    probe_cx: u64,
    ecxt: u64,
    per_tuple: u64,
    has_kexpr: [bool; 2],
    probe_reset_n: u16,
    err: SiftErrBuf,
    is_builder: bool,
    pbuf: u64,
    bbuf: u64,
    pcap: usize,
    bcap: usize,
    kb: CSiftBytes,
    gj: u64,
    stats: CSiftGraceStats,
    par_dsm: u64,
    par_stats_saved: bool,
}
fn load_side(
    cx: u64,
    slot: u64,
    buf: &mut u64,
    cap: &mut usize,
    bytes: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    let l = len as usize;
    if l > *cap {
        *cap = grow_side_buf_cap(*cap, l, MAX_ALLOC_SIZE);
        *buf = join_host::memory(*buf, *cap as u64, 6, &[cx])?[0];
    }
    if l > 0 {
        unsafe { ptr::copy_nonoverlapping(bytes, p_u64::<u8>(*buf), l) };
    }
    join_host::finish_slot(*buf, slot, 3, &[])?[0];
    Ok(())
}
fn join_eval_pair_qual(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    qual: u64,
) -> Result<bool, SiftError> {
    let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    join_host::finish_node(ecxt, 0, 2, &[])?[0];
    let outer = if pair.probe.is_null() {
        join_host::slot(st.vslot[0], 0, 2)?[0]
    } else if st.drv.probe_live {
        st.vslot[0]
    } else {
        load_side(
            st.cx,
            st.oslot,
            &mut st.pbuf,
            &mut st.pcap,
            pair.probe,
            pair.plen,
        )?;
        st.oslot
    };
    let inner = if pair.build.is_null() {
        join_host::slot(st.vslot[1], 0, 2)?[0]
    } else {
        load_side(
            st.cx,
            st.islot,
            &mut st.bbuf,
            &mut st.bcap,
            pair.build,
            pair.blen,
        )?;
        st.islot
    };
    let per_tuple = join_host::executor_state(ecxt, 0, 2)?[0];
    let old = join_host::memory(per_tuple, 0, 2, &[])?[0];
    join_host::finish_node(ecxt, outer, 4, &[])?[0];
    join_host::finish_node(ecxt, inner, 5, &[])?[0];
    let ok = join_host::execute_node(qual, ecxt, 5, &[])?[0] != 0;
    join_host::memory(old, 0, 2, &[])?[0];
    Ok(ok)
}
pub fn cb_gjoin_filter(ctx: *mut c_void, pair_ptr: u64) -> Result<u64, SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let pair = &*pc_u64::<CSiftJoinPair>(pair_ptr);
        let rq = st.resid_qual;
        Ok(u64::from(join_eval_pair_qual(st, pair, rq)?))
    }
}
fn project_pair_to_slot(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    out_slot: u64,
) -> Result<(), SiftError> {
    let outer = if !pair.probe.is_null() {
        if st.drv.probe_live {
            st.vslot[0]
        } else {
            load_side(
                st.cx,
                st.oslot,
                &mut st.pbuf,
                &mut st.pcap,
                pair.probe,
                pair.plen,
            )?;
            st.oslot
        }
    } else {
        0
    };
    if !pair.build.is_null() {
        load_side(
            st.cx,
            st.islot,
            &mut st.bbuf,
            &mut st.bcap,
            pair.build,
            pair.blen,
        )?;
    }
    join_host::finish_slot(out_slot, 0, 1, &[])?[0];
    let osl = join_host::complex::tail::execute(out_slot, 0, 3, &[])?;
    let vals = p_u64::<usize>(osl[0]);
    let nulls = p_u64::<bool>(osl[1]);
    for i in 0..st.nout {
        let (v, n) = if st.inner[i] {
            if pair.build.is_null() {
                (0usize, true)
            } else {
                let g = join_host::complex::tail::execute(
                    st.islot,
                    i64::from(st.resno[i]) as u64,
                    2,
                    &[],
                )?;
                (g[0] as usize, g[1] != 0)
            }
        } else if outer == 0 {
            (0usize, true)
        } else {
            let g =
                join_host::complex::tail::execute(outer, i64::from(st.resno[i]) as u64, 2, &[])?;
            (g[0] as usize, g[1] != 0)
        };
        unsafe {
            *vals.add(i) = v;
            *nulls.add(i) = n;
        }
    }
    join_host::slot(out_slot, 0, 1)?[0];
    Ok(())
}
fn check_status(st: SiftStatus, err: &mut SiftErrBuf) -> Result<(), SiftError> {
    if st.is_ok() {
        return Ok(());
    }
    let e = err_from_buf(st, err);
    err.clear_header();
    Err(e)
}
fn gjoin_feed_rs(
    st: &mut AggJoinState,
    is_probe: bool,
    key_null: bool,
    mt: [u64; 4],
) -> Result<(), SiftError> {
    // SAFETY: `st.gj` is a live `CSiftGraceJoin`; `st.kb.buf` and `mt[0]` are valid.
    let rs = unsafe { (*p_u64::<CSiftGraceJoin>(st.gj)).rs };
    // SAFETY: `rs`, `st.kb.buf`, and `mt[0]` are valid for the duration of the call.
    let rc = unsafe {
        if is_probe {
            sift_rs_gjoin_probe(
                rs,
                st.kb.buf.cast_const(),
                st.kb.len,
                key_null,
                pc_u64::<u8>(mt[0]),
                mt[1] as u32,
                &mut st.err,
            )
        } else {
            sift_rs_gjoin_build(
                rs,
                st.kb.buf.cast_const(),
                st.kb.len,
                key_null,
                pc_u64::<u8>(mt[0]),
                mt[1] as u32,
                &mut st.err,
            )
        }
    };
    check_status(rc, &mut st.err)
}
fn gjoin_drive_rs(
    st: &mut AggJoinState,
    is_next: bool,
    pair: &mut CSiftJoinPair,
) -> Result<bool, SiftError> {
    // SAFETY: `st.gj` is a live `CSiftGraceJoin` created in `join_start` whose `rs` handle is valid.
    let rs = unsafe { (*p_u64::<CSiftGraceJoin>(st.gj)).rs };
    loop {
        // SAFETY: `rs` and `pair` are valid pointers; `st.err` is exclusively borrowed.
        let act = unsafe {
            if is_next {
                sift_rs_gjoin_next_step(rs, pair, &mut st.err)
            } else {
                sift_rs_gjoin_probe_step(rs, pair, &mut st.err)
            }
        };
        if act == -1 {
            let code = SiftStatus::from_u32(st.err.status);
            let e = err_from_buf(code, &st.err);
            st.err.clear_header();
            return Err(e);
        }
        if act == 0 {
            return Ok(false);
        }
        if act == 1 {
            return Ok(true);
        }
        let matched = join_eval_pair_qual(st, pair, st.resid_qual)?;
        // SAFETY: `rs` and `pair` are valid pointers; `st.err` is exclusively borrowed.
        let act2 = unsafe { sift_rs_gjoin_probe_confirm(rs, matched, pair, &mut st.err) };
        if act2 == -1 {
            let code = SiftStatus::from_u32(st.err.status);
            let e = err_from_buf(code, &st.err);
            st.err.clear_header();
            return Err(e);
        }
        if act2 == 1 {
            return Ok(true);
        }
    }
}
fn key_of_batch_row(
    st: &mut AggJoinState,
    r: u16,
    side: usize,
    slot: u64,
) -> Result<bool, SiftError> {
    let ecxt = st.ecxt;
    let mut any_null = false;
    for k in 0..st.nkeys {
        let (val, isnull) = if st.key[side][k] > 0 {
            let b = if side == 0 { &st.obatch } else { &st.ibatch };
            let col = &b.col[(st.key[side][k] - 1) as usize];
            join_host::ext::vec_datum_res(col, r, st.ktyp[side][k], 0)?
        } else {
            join_host::finish_node(ecxt, slot, if side == 0 { 4 } else { 5 }, &[])?[0];
            let ev = join_host::complex::tail::execute(st.kexpr[side][k], ecxt, 1, &[])?;
            (ev[0], ev[1] != 0)
        };
        st.key_values[k] = val;
        st.key_nulls[k] = isnull;
        any_null |= isnull;
    }
    if any_null {
        sift_dkey_reset(&mut st.kb);
        // SAFETY: `st.kb` is initialized in `join_start`.
        unsafe { sift_dkey_null_res(&mut st.kb)? };
    } else {
        // SAFETY: `st.kb` is initialized and slices have length >= `st.nkeys`.
        unsafe {
            sift_distinct_row_key_res(
                &mut st.kb,
                st.nkeys as c_int,
                st.ktyp[side].as_ptr(),
                st.key_values.as_ptr(),
                st.key_nulls.as_ptr(),
            )?;
        }
    }
    Ok(any_null)
}
fn build_from_puller(
    st: &mut AggJoinState,
    to_dsm: bool,
    dsm_ok: &mut bool,
) -> Result<(), SiftError> {
    let ecxt = st.ecxt;
    let per_tuple = st.per_tuple;
    while batch_pull(&mut st.ipuller, &mut st.ibatch)? {
        pg_cfi(false)?;
        let nrows = st.ibatch.nrows;
        let (all_active, mask_copy) = {
            // SAFETY: `st.ibatch.sel` is valid while `ibatch` is active.
            let sel = unsafe { &*st.ibatch.sel };
            (sel.all_active, sel.mask)
        };
        let nwords = usize::from(nrows).div_ceil(64);
        let mut r = next_active_row(all_active, &mask_copy[..nwords], nrows, 0);
        let need_reset = st.has_kexpr[1];
        let mut reset_n = 0u16;
        while r < nrows {
            if need_reset || (reset_n & 63) == 0 {
                join_host::finish_node(ecxt, 0, 2, &[])?[0];
            }
            reset_n = reset_n.wrapping_add(1);
            let old = join_host::memory(per_tuple, 0, 2, &[])?[0];
            pipe_batch_slot_at(&st.ibatch, r, st.vslot[1])?;
            let key_null = key_of_batch_row(st, r, 1, st.vslot[1])?;
            let mt = join_host::complex::tail::execute(st.vslot[1], 0, 4, &[])?;
            join_host::memory(st.cx, 0, 2, &[])?[0];
            gjoin_feed_rs(st, false, key_null, mt)?;
            if to_dsm && *dsm_ok {
                *dsm_ok = join_host::ext::worker(
                    st.par_dsm,
                    u64_pm(st.kb.buf),
                    1,
                    &[u64::from(st.kb.len), u64::from(key_null), mt[0], mt[1]],
                )?[0]
                    != 0;
            }
            join_host::memory(old, 0, 2, &[])?[0];
            r = next_active_row(all_active, &mask_copy[..nwords], nrows, r + 1);
        }
    }
    Ok(())
}
pub fn cb_jpar_build(ctx: *mut c_void, to_dsm: bool, dsm_ok_ptr: u64) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let dsm_ok = &mut *p_u64::<bool>(dsm_ok_ptr);
        build_from_puller(st, to_dsm, dsm_ok)
    }
}
fn join_start(st: &mut AggJoinState, estate: u64) -> Result<(), SiftError> {
    let mem_budget = if st.par_dsm != 0 {
        join_host::ext::worker(st.par_dsm, 0, 0, &[])?[0]
    } else {
        join_host::ext::budgets(0)?[0]
    };
    let qcx = join_host::structs::tail::executor(estate, 0)?[0];
    st.ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    st.per_tuple = join_host::executor_state(st.ecxt, 0, 2)?[0];
    st.cx = join_host::memory(qcx, u64_p(c"sift agg join".as_ptr()), 3, &[0])?[0];
    st.probe_cx = join_host::memory(st.cx, u64_p(c"sift agg join probe".as_ptr()), 3, &[0])?[0];
    unsafe { sift_dkey_init(&mut st.kb, p_u64(st.cx)) };
    st.gj = join_host::ext::parallel_join(
        st.cx,
        u64::from(st.jtype),
        1,
        &[mem_budget, st.est_build_bytes],
    )?[0];
    if st.resid_qual != 0 {
        join_host::ext::tail::source(st.gj, u64_pm(st), 6, &[])?[0];
    }
    if st.par_dsm != 0 {
        let st_ptr = u64_pm(st);
        let ib_ptr = u64_pm(&mut st.is_builder);
        join_host::ext::tail::distinct(st.par_dsm, st.gj, 2, &[st.cx, st_ptr, ib_ptr])?[0];
    } else {
        let mut unused = false;
        st.is_builder = true;
        build_from_puller(st, false, &mut unused)?;
    }
    join_host::ext::tail::source(st.gj, 0, 8, &[])?[0];
    Ok(())
}
fn join_probe_done(st: &mut AggJoinState) -> Result<(), SiftError> {
    unsafe {
        let gs = join_host::ext::parallel_join(st.gj, 0, 4, &[])?[0];
        st.stats = *pc_u64::<CSiftGraceStats>(gs);
        if st.par_dsm != 0 {
            join_host::ext::tail::distinct(
                st.par_dsm,
                u64_p(&st.stats),
                3,
                &[u64::from(st.is_builder)],
            )?[0];
        }
        join_host::ext::tail::source(st.gj, 0, 10, &[])?[0];
        st.gj = 0;
        sift_dkey_free(&mut st.kb);
        Ok(())
    }
}
fn join_raw_next_pair(st: &mut AggJoinState, pair: &mut CSiftJoinPair) -> Result<bool, SiftError> {
    let mut ev = 0i32;
    loop {
        let (nr, all, mask_copy) = if st.drv.have_obatch {
            let sel = unsafe { &*st.obatch.sel };
            (st.obatch.nrows, sel.all_active, sel.mask)
        } else {
            (0, true, [0u64; 32])
        };
        let nwords = usize::from(nr).div_ceil(64);
        match st.drv.step(ev, nr, all, &mask_copy[..nwords]) {
            1 => {
                let estate = join_host::structs::tail::plan_state(st.node)?[2];
                join_start(st, estate)?;
                ev = 1;
            }
            2 => {
                if gjoin_drive_rs(st, false, pair)? {
                    return Ok(true);
                }
                ev = 2;
            }
            3 => {
                pg_cfi(false)?;
                mcxt_reset(st.probe_cx)?;
                st.probe_reset_n = 0;
                st.drv.have_obatch = batch_pull(&mut st.opuller, &mut st.obatch)?;
                ev = if st.drv.have_obatch { 3 } else { 4 };
            }
            4 => {
                let ecxt = st.ecxt;
                let per_tuple = st.per_tuple;
                if (st.probe_reset_n & 63) == 0 {
                    mcxt_reset(st.probe_cx)?;
                }
                if st.has_kexpr[0] || (st.probe_reset_n & 63) == 0 {
                    join_host::finish_node(ecxt, 0, 2, &[])?[0];
                }
                st.probe_reset_n = st.probe_reset_n.wrapping_add(1);
                let old = join_host::memory(st.probe_cx, 0, 2, &[])?[0];
                pipe_batch_slot_at(&st.obatch, st.drv.cur_row, st.vslot[0])?;
                let mt = join_host::complex::tail::execute(st.vslot[0], 0, 4, &[])?;
                join_host::memory(per_tuple, 0, 2, &[])?[0];
                let key_null = key_of_batch_row(st, st.drv.cur_row, 0, st.vslot[0])?;
                join_host::memory(st.cx, 0, 2, &[])?[0];
                gjoin_feed_rs(st, true, key_null, mt)?;
                join_host::memory(old, 0, 2, &[])?[0];
                ev = 5;
            }
            5 => {
                if gjoin_drive_rs(st, true, pair)? {
                    return Ok(true);
                }
                ev = 6;
            }
            6 => {
                join_probe_done(st)?;
                return Ok(false);
            }
            _ => return Ok(false),
        }
    }
}
fn join_next_pair(st: &mut AggJoinState, pair: &mut CSiftJoinPair) -> Result<bool, SiftError> {
    let pq = st.post_qual;
    while join_raw_next_pair(st, pair)? {
        if pq == 0 || join_eval_pair_qual(st, pair, pq)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn cb_join_batch_next(ctx: *mut c_void, out_ptr: u64) -> Result<u64, SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let out = &mut *p_u64::<CSiftPipeBatch>(out_ptr);
        let scan_slot = join_host::structs::tail::update_state(st.node, 0, 0)?[0];
        let mut pair = CSiftJoinPair::default();
        pump_pipe_batch(st.node, out, |ecxt| {
            if !join_next_pair(st, &mut pair)? {
                return Ok(0);
            }
            join_host::finish_node(ecxt, 0, 2, &[])?[0];
            project_pair_to_slot(st, &pair, scan_slot)?;
            Ok(scan_slot)
        })
    }
}
fn join_reset(st: &mut AggJoinState) -> Result<(), SiftError> {
    if st.gj != 0 {
        join_host::ext::tail::source(st.gj, 0, 10, &[])?[0];
        st.gj = 0;
    }
    if st.cx != 0 {
        mcxt_delete(st.cx)?;
        st.cx = 0;
        st.probe_cx = 0;
    }
    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
        join_host::finish_slot(sl, 0, 1, &[])?[0];
    }
    let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    join_host::finish_node(ecxt, 0, 2, &[])?[0];
    st.pbuf = 0;
    st.bbuf = 0;
    st.pcap = 0;
    st.bcap = 0;
    st.drv = JoinExecDriver::new();
    batch_puller_reset(&mut st.opuller)?;
    batch_puller_reset(&mut st.ipuller)?;
    Ok(())
}
pub fn cb_join_batch_reset(ctx: *mut c_void) -> Result<(), SiftError> {
    join_reset(unsafe { &mut *ctx.cast::<AggJoinState>() })
}
fn join_type_cstr(jt: u32) -> *const c_char {
    match join_type_label(jt) {
        "Left" => c"Left".as_ptr(),
        "Semi" => c"Semi".as_ptr(),
        "Anti" => c"Anti".as_ptr(),
        "Right" => c"Right".as_ptr(),
        "Full" => c"Full".as_ptr(),
        _ => c"Inner".as_ptr(),
    }
}
pub fn join_cscan_exec(op: u32, node: u64, a: u64, b: u64, flags: c_int) -> Result<u64, SiftError> {
    unsafe {
        match op {
            1 => {
                let plan = join_host::structs::tail::plan_state(node)?[1];
                let p2 = join_host::structs::tail::scan(plan)?;
                let priv_l = p2[3];
                let ints = list_nth(priv_l, 0)?;
                let oexprs = list_nth(priv_l, 1)?;
                let iexprs = list_nth(priv_l, 2)?;
                let resid = list_nth(priv_l, 3)?;
                let post = list_nth(priv_l, 4)?;
                let nints = list_len(ints)?;
                let mut ia = Vec::with_capacity(nints.max(5));
                for i in 0..nints {
                    ia.push(list_nth_int(ints, i)?);
                }
                let ops =
                    join_host::execute_node(list_nth(p2[2], 0)?, a, 0, &[i64::from(flags) as u64])?
                        [0];
                let ips =
                    join_host::execute_node(list_nth(p2[2], 1)?, a, 0, &[i64::from(flags) as u64])?
                        [0];
                join_host::structs::tail::update_state(node, list_make_ptrs(&[ops, ips])?, 1)?[0];
                let nkeys_in = ia[3].max(0) as usize;
                let nout_in = ia[4 + nkeys_in * 4].max(0) as usize;
                let mut k0 = vec![0i16; nkeys_in.max(1)];
                let mut k1 = vec![0i16; nkeys_in.max(1)];
                let mut kt0 = vec![0u32; nkeys_in.max(1)];
                let mut kt1 = vec![0u32; nkeys_in.max(1)];
                let mut out_in = vec![false; nout_in.max(1)];
                let mut out_res = vec![0i16; nout_in.max(1)];
                let hdr = decode_join_plan_ints(
                    &ia,
                    &mut k0[..nkeys_in],
                    &mut k1[..nkeys_in],
                    &mut kt0[..nkeys_in],
                    &mut kt1[..nkeys_in],
                    &mut out_in[..nout_in],
                    &mut out_res[..nout_in],
                )
                .ok_or_else(|| SiftError::invariant("invalid hash join plan ints"))?;
                let (nkeys, nout) = (hdr.nkeys as usize, hdr.nout as usize);
                let mut ke0 = vec![0u64; nkeys.max(1)];
                let mut ke1 = vec![0u64; nkeys.max(1)];
                for k in 0..nkeys {
                    let oe = list_nth(oexprs, k)?;
                    let ie = list_nth(iexprs, k)?;
                    if oe != 0 {
                        ke0[k] = join_host::execute_node(oe, node, 2, &[])?[0];
                    }
                    if ie != 0 {
                        ke1[k] = join_host::execute_node(ie, node, 2, &[])?[0];
                    }
                }
                let resid_qual = if resid != 0 {
                    join_host::execute_node(resid, node, 3, &[])?[0]
                } else {
                    0
                };
                let post_qual = if post != 0 {
                    join_host::execute_node(post, node, 3, &[])?[0]
                } else {
                    0
                };
                let odesc = join_host::execute_node(ops, 0, 1, &[])?[0];
                let idesc = join_host::execute_node(ips, 0, 1, &[])?[0];
                let qcx = join_host::structs::tail::executor(a, 0)?[0];
                let has_kexpr = [ke0.iter().any(|&e| e != 0), ke1.iter().any(|&e| e != 0)];
                let (raw, own_slot) = pg_own_box(
                    qcx as *mut _,
                    AggJoinState {
                        own_slot: ptr::null_mut(),
                        node,
                        jtype: hdr.join_type,
                        est_build_bytes: hdr.est_build_bytes,
                        nkeys,
                        key: [k0, k1],
                        ktyp: [kt0, kt1],
                        key_values: vec![0u64; nkeys.max(1)],
                        key_nulls: vec![false; nkeys.max(1)],
                        kexpr: [ke0, ke1],
                        resid_qual,
                        post_qual,
                        nout,
                        inner: out_in,
                        resno: out_res,
                        ops,
                        ips,
                        opuller: core::mem::zeroed(),
                        ipuller: core::mem::zeroed(),
                        obatch: core::mem::zeroed(),
                        ibatch: core::mem::zeroed(),
                        drv: JoinExecDriver::new(),
                        emitter: core::mem::zeroed(),
                        oslot: join_host::slot(odesc, 1, 0)?[0],
                        islot: join_host::slot(idesc, 1, 0)?[0],
                        vslot: [
                            join_host::slot(odesc, 0, 0)?[0],
                            join_host::slot(idesc, 0, 0)?[0],
                        ],
                        cx: 0,
                        probe_cx: 0,
                        ecxt: 0,
                        per_tuple: 0,
                        has_kexpr,
                        probe_reset_n: 0,
                        err: SiftErrBuf::default(),
                        is_builder: false,
                        pbuf: 0,
                        bbuf: 0,
                        pcap: 0,
                        bcap: 0,
                        kb: core::mem::zeroed(),
                        gj: 0,
                        stats: CSiftGraceStats::default(),
                        par_dsm: 0,
                        par_stats_saved: false,
                    },
                )?;
                let st = &mut *raw;
                st.own_slot = own_slot;
                pipe_batch_init(&mut st.obatch, qcx, odesc)?;
                pipe_batch_init(&mut st.ibatch, qcx, idesc)?;
                batch_puller_init(&mut st.opuller, a, ops, qcx)?;
                batch_puller_init(&mut st.ipuller, a, ips, qcx)?;
                let cbs = join_host::ext::tail::callback(0, 0, 2, &[])?;
                batch_register(
                    a,
                    node,
                    c"SiftHashJoin".as_ptr(),
                    cbs[0],
                    cbs[1],
                    u64_pm(raw),
                )?;
                join_host::structs::tail::update_state(node, u64_pm(raw), 2)?[0];
                Ok(0)
            }
            2 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &mut *p_u64::<AggJoinState>(cs[2]);
                let mut pair = CSiftJoinPair::default();
                if !join_next_pair(st, &mut pair)? {
                    return Ok(0);
                }
                project_pair_to_slot(st, &pair, cs[0])?;
                Ok(cs[0])
            }
            3 => {
                let estate = join_host::structs::tail::plan_state(node)?[2];
                sift_batch_unregister(p_u64(estate), p_u64(node));
                cscan_end_owned::<AggJoinState, _>(node, |_, raw| {
                    let st = &mut *raw;
                    if st.gj != 0 {
                        join_host::ext::tail::source(st.gj, 0, 10, &[])?[0];
                        st.gj = 0;
                    }
                    if st.cx != 0 {
                        mcxt_delete(st.cx)?;
                        st.cx = 0;
                        st.probe_cx = 0;
                    }
                    batch_puller_free(&mut st.opuller);
                    batch_puller_free(&mut st.ipuller);
                    pipe_batch_free(&mut st.obatch)?;
                    pipe_batch_free(&mut st.ibatch)?;
                    batch_emitter_free(&mut st.emitter)?;
                    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
                        join_host::finish_slot(sl, 0, 0, &[])?[0];
                    }
                    join_host::finish_node(st.ops, 0, 0, &[])?[0];
                    join_host::finish_node(st.ips, 0, 0, &[])?[0];
                    Ok(st.own_slot)
                })
            }
            4 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                join_reset(&mut *p_u64::<AggJoinState>(cs[2]))?;
                join_host::ext::tail::result(node, 0, 8, &[])?[0];
                Ok(0)
            }
            5 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &*pc_u64::<AggJoinState>(cs[2]);
                join_host::explain(
                    b,
                    u64_p(c"Join Type".as_ptr()),
                    0,
                    &[u64_p(join_type_cstr(st.jtype))],
                )?[0];
                if st.drv.started || st.par_stats_saved || st.par_dsm != 0 {
                    let mut gs = CSiftGraceStats::default();
                    if st.par_dsm != 0 && join_host::executor_state(0, 0, 3)?[0] == 0 {
                        join_host::ext::tail::distinct(st.par_dsm, u64_pm(&mut gs), 7, &[])?[0];
                    } else if st.par_stats_saved {
                        gs = st.stats;
                    } else if st.gj != 0 {
                        gs = *pc_u64::<CSiftGraceStats>(
                            join_host::ext::parallel_join(st.gj, 0, 4, &[])?[0],
                        );
                    } else {
                        gs = st.stats;
                    }
                    join_host::ext::tail::explain_count(b, c"Build Rows", gs.build_rows)?;
                    join_host::ext::tail::explain_count(b, c"Probe Rows", gs.probe_rows)?;
                    join_host::ext::tail::explain_count(
                        b,
                        c"Hash Partitions",
                        u64::from(gs.partitions),
                    )?;
                    join_host::explain(
                        b,
                        u64_p(c"Spill Bytes".as_ptr()),
                        3,
                        &[u64_p(c"bytes".as_ptr()), gs.spilled_bytes],
                    )?[0];
                    join_host::explain(
                        b,
                        u64_p(c"Peak Memory".as_ptr()),
                        3,
                        &[u64_p(c"bytes".as_ptr()), gs.peak_bytes],
                    )?[0];
                }
                Ok(0)
            }
            6 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let est = (&*pc_u64::<AggJoinState>(cs[2])).est_build_bytes;
                join_host::ext::worker(est, flags as u64, 2, &[]).map(|v| v[0])
            }
            7 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &mut *p_u64::<AggJoinState>(cs[2]);
                join_host::ext::tail::distinct(b, st.est_build_bytes, 4, &[flags as u64])?[0];
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(0)
            }
            8 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &mut *p_u64::<AggJoinState>(cs[2]);
                join_host::ext::tail::distinct(b, 0, 5, &[])?[0];
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(0)
            }
            9 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &mut *p_u64::<AggJoinState>(cs[2]);
                st.par_dsm = join_host::ext::worker(b, 0, 3, &[])?[0];
                Ok(0)
            }
            10 => {
                let cs = join_host::structs::tail::update_state(node, 0, 0)?;
                let st = &mut *p_u64::<AggJoinState>(cs[2]);
                if st.par_dsm == 0 {
                    return Ok(0);
                }
                if st.gj != 0 && !st.drv.probed {
                    st.stats = *pc_u64::<CSiftGraceStats>(
                        join_host::ext::parallel_join(st.gj, 0, 4, &[])?[0],
                    );
                    join_host::ext::tail::distinct(
                        st.par_dsm,
                        u64_p(&st.stats),
                        3,
                        &[u64::from(st.is_builder)],
                    )?[0];
                }
                if join_host::executor_state(0, 0, 3)?[0] == 0 {
                    join_host::ext::tail::distinct(st.par_dsm, u64_pm(&mut st.stats), 6, &[])?[0];
                    st.par_stats_saved = true;
                }
                st.par_dsm = 0;
                Ok(0)
            }
            _ => Ok(0),
        }
    }
}
