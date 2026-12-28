use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::hooks::child_resno;
use crate::hooks::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::plan::bridge::shells::CSiftGraceJoin;
use crate::plan::consts::{INNER_VAR, OUTER_VAR};
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_pull,
    batch_puller_free, batch_puller_init, batch_puller_reset, pipe_batch_free, pipe_batch_init,
    pipe_batch_slot_at, sift_batch_unregister,
};
use crate::plan::join::grace::{
    CSiftGraceStats, CSiftJoinPair, sift_rs_gjoin_build, sift_rs_gjoin_probe,
};
use crate::plan::join::grace_spill::{
    sift_rs_gjoin_next_step, sift_rs_gjoin_probe_confirm, sift_rs_gjoin_probe_step,
};
use crate::plan::join::pg::{
    ExprCbHeader, JoinScanStep, cscan_end_owned, list_append, list_append_int, list_concat,
    list_len, list_make_ints, list_make_ptrs, list_nth, list_nth_int, mcxt_delete, mcxt_reset,
    pg_cfi, pg_copy_object, pg_expr_type, pg_node_tag, pg_own_box, pg_var_info, pump_pipe_batch,
    u64_p,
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
use sift_pg_base::zero::FromZeros;
#[repr(C)]
struct JoinRemap {
    hdr: ExprCbHeader,
    otlist: u64,
    itlist: u64,
    only_inner: bool,
}
impl JoinRemap {
    fn new(otlist: u64, itlist: u64, only_inner: bool) -> Self {
        Self {
            hdr: ExprCbHeader {
                step: cb_mutate_remap_join_vars,
            },
            otlist,
            itlist,
            only_inner,
        }
    }
}
pub fn cb_mutate_remap_join_vars(ctx: *mut c_void, n: u64) -> Result<u64, SiftError> {
    if n == 0 {
        return Ok(0);
    }
    let rm = unsafe { &*ctx.cast::<JoinRemap>() };
    if pg_node_tag(n as usize as *mut c_void)? == 1 {
        let (_, _, ty, _, tm, co, _) = pg_var_info(n as usize as *mut c_void)?;
        let sides = [
            (OUTER_VAR, if rm.only_inner { 0 } else { rm.otlist }),
            (INNER_VAR, rm.itlist),
        ];
        for (varno, tlist) in sides.into_iter().filter(|side| side.1 != 0) {
            let resno = child_resno(tlist, n)?;
            if resno > 0 {
                let (varno, typid, typmod) = (u64::from(varno), u64::from(ty), tm as u32 as u64);
                return join_host::complex::make_var(
                    varno,
                    resno as u64,
                    typid,
                    typmod,
                    u64::from(co),
                )
                .map(|v| v[0]);
            }
        }
    }
    join_host::mutate(n, ctx, 0, &[]).map(|v| v[0])
}
pub fn join_plan_path(
    _root: *mut c_void,
    _rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    _clauses: *mut c_void,
    custom_plans: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    let cp = join_host::ext::tail::custom_path(best)?;
    let priv_l = cp[2] as usize as *mut c_void;
    let op = list_nth(custom_plans.cast(), 0)?.cast::<c_void>();
    let ip = list_nth(custom_plans.cast(), 1)?.cast::<c_void>();
    let otl = join_host::structs::tail::plan(op)?[1];
    let itl = join_host::structs::tail::plan(ip)?[1];
    let head = list_nth(priv_l.cast(), 0)?.cast::<c_void>();
    let okeys = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
    let ikeys = list_nth(priv_l.cast(), 2)?.cast::<c_void>();
    let resid_in = list_nth(priv_l.cast(), 3)?.cast::<c_void>();
    let post_in = list_nth(priv_l.cast(), 4)?.cast::<c_void>();
    let nkeys = list_len(okeys.cast())?;
    let mut ints = list_make_ints(&[
        list_nth_int(head.cast(), 0)?,
        list_nth_int(head.cast(), 1)?,
        list_nth_int(head.cast(), 2)?,
        nkeys as i32,
    ])?;
    let (mut oexprs, mut iexprs, mut resid_out, mut post_out) = (0u64, 0u64, 0u64, 0u64);
    for i in 0..nkeys {
        let ok = list_nth(okeys.cast(), i)?.cast::<c_void>();
        let ik = list_nth(ikeys.cast(), i)?.cast::<c_void>();
        let resno = |tl, k| -> Result<i32, SiftError> {
            Ok(if pg_node_tag(k)? == 1 {
                child_resno(tl, u64_p(k))?
            } else {
                0
            })
        };
        let (ores, ires) = (resno(otl, ok)?, resno(itl, ik)?);
        let quad = list_make_ints(&[
            ores,
            ires,
            pg_expr_type(ok)? as i32,
            pg_expr_type(ik)? as i32,
        ])?;
        ints = list_concat(ints, quad)?;
        let mut orm = JoinRemap::new(otl, 0, false);
        let mut irm = JoinRemap::new(0, itl, true);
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
    let ntl = list_len(tlist.cast())?;
    ints = u64_p(list_append_int(ints as usize as *mut c_void, ntl as i32)?);
    for i in 0..ntl {
        let v = join_host::structs::target(list_nth(tlist.cast(), i)?.cast())?[0];
        let o = child_resno(otl, v)?;
        let pair = if o > 0 {
            list_make_ints(&[0, o])?
        } else {
            list_make_ints(&[1, child_resno(itl, v)?])?
        };
        ints = list_concat(ints, pair)?;
    }
    if !resid_in.is_null() || !post_in.is_null() {
        let mut rm = JoinRemap::new(otl, itl, false);
        let rmp = (&raw mut rm).cast::<c_void>();
        for i in 0..list_len(resid_in.cast())? {
            let q = pg_copy_object(list_nth(resid_in.cast(), i)?.cast())?;
            resid_out = list_append(resid_out, cb_mutate_remap_join_vars(rmp, q)?)?;
        }
        for i in 0..list_len(post_in.cast())? {
            let q = pg_copy_object(list_nth(post_in.cast(), i)?.cast())?;
            post_out = list_append(post_out, cb_mutate_remap_join_vars(rmp, q)?)?;
        }
    }
    let cpriv = list_make_ptrs(&[ints, oexprs, iexprs, resid_out, post_out])?;
    join_host::complex::tail::custom_scan_plan(
        0,
        tlist,
        ptr::null_mut(),
        cp[3],
        custom_plans,
        tlist,
        cpriv,
        0,
    )
    .map(|v| v[0])
}
struct AggJoinState {
    own_slot: *mut c_void,
    node: *mut c_void,
    jtype: u32,
    est_build_bytes: u64,
    nkeys: usize,
    key: [Vec<i16>; 2],
    ktyp: [Vec<u32>; 2],
    key_values: Vec<u64>,
    key_nulls: Vec<bool>,
    kexpr: [Vec<*mut c_void>; 2],
    resid_qual: *mut c_void,
    post_qual: *mut c_void,
    nout: usize,
    inner: Vec<bool>,
    resno: Vec<i16>,
    ops: *mut c_void,
    ips: *mut c_void,
    opuller: CSiftBatchPuller,
    ipuller: CSiftBatchPuller,
    obatch: CSiftPipeBatch,
    ibatch: CSiftPipeBatch,
    drv: JoinExecDriver,
    emitter: CSiftBatchEmitter,
    oslot: *mut c_void,
    islot: *mut c_void,
    vslot: [*mut c_void; 2],
    cx: *mut sift_abi::HostMemCtx,
    probe_cx: *mut c_void,
    ecxt: u64,
    per_tuple: *mut c_void,
    has_kexpr: [bool; 2],
    probe_reset_n: u16,
    err: SiftErrBuf,
    is_builder: bool,
    pbuf: *mut c_void,
    bbuf: *mut c_void,
    pcap: usize,
    bcap: usize,
    kb: CSiftBytes,
    gj: *mut c_void,
    stats: CSiftGraceStats,
    par_dsm: *mut c_void,
    par_stats_saved: bool,
}
fn load_side(
    cx: *mut c_void,
    slot: *mut c_void,
    buf: &mut *mut c_void,
    cap: &mut usize,
    bytes: *const u8,
    len: u32,
) -> Result<(), SiftError> {
    let l = len as usize;
    if l > *cap {
        *cap = grow_side_buf_cap(*cap, l, MAX_ALLOC_SIZE);
        *buf = join_host::resize(*buf, *cap as u64, cx)?;
    }
    if l > 0 {
        unsafe { ptr::copy_nonoverlapping(bytes, (*buf).cast::<u8>(), l) };
    }
    join_host::store_minimal(*buf, slot)?;
    Ok(())
}
fn join_eval_pair_qual(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    qual: *mut c_void,
) -> Result<bool, SiftError> {
    let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    join_host::reset_expr_context(ecxt)?;
    let outer = if pair.probe.is_null() {
        join_host::null_tuple(st.vslot[0])?
    } else if st.drv.probe_live {
        st.vslot[0]
    } else {
        load_side(
            st.cx.cast(),
            st.oslot,
            &mut st.pbuf,
            &mut st.pcap,
            pair.probe,
            pair.plen,
        )?;
        st.oslot
    };
    let inner = if pair.build.is_null() {
        join_host::null_tuple(st.vslot[1])?
    } else {
        load_side(
            st.cx.cast(),
            st.islot,
            &mut st.bbuf,
            &mut st.bcap,
            pair.build,
            pair.blen,
        )?;
        st.islot
    };
    let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?;
    let old = join_host::switch_context(per_tuple)?[0];
    join_host::set_exprcontext_ecxt_outertuple(ecxt, outer)?;
    join_host::set_exprcontext_ecxt_innertuple(ecxt as usize as *mut c_void, inner)?;
    let ok = join_host::eval_qual(qual, ecxt)? != 0;
    join_host::switch_context(old)?[0];
    Ok(ok)
}
pub fn cb_gjoin_filter(ctx: *mut c_void, pair_ptr: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let pair = &*pair_ptr.cast::<CSiftJoinPair>();
        let rq = st.resid_qual;
        Ok(u64::from(join_eval_pair_qual(st, pair, rq)?))
    }
}
fn project_pair_to_slot(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    out_slot: *mut c_void,
) -> Result<(), SiftError> {
    let outer = if !pair.probe.is_null() {
        if st.drv.probe_live {
            st.vslot[0]
        } else {
            load_side(
                st.cx.cast(),
                st.oslot,
                &mut st.pbuf,
                &mut st.pcap,
                pair.probe,
                pair.plen,
            )?;
            st.oslot
        }
    } else {
        ptr::null_mut::<c_void>()
    };
    if !pair.build.is_null() {
        load_side(
            st.cx.cast(),
            st.islot,
            &mut st.bbuf,
            &mut st.bcap,
            pair.build,
            pair.blen,
        )?;
    }
    join_host::clear_slot(out_slot)?;
    let osl = join_host::complex::tail::slot_values(out_slot, 0)?;
    let vals = osl.0.cast::<usize>();
    let nulls = osl.1.cast::<bool>();
    for i in 0..st.nout {
        let (v, n) = if st.inner[i] {
            if pair.build.is_null() {
                (0usize, true)
            } else {
                let g =
                    join_host::complex::tail::slot_attr(st.islot, i64::from(st.resno[i]) as u64)?;
                (g.0 as usize, g.1 != 0)
            }
        } else if outer.is_null() {
            (0usize, true)
        } else {
            let g = join_host::complex::tail::slot_attr(outer, i64::from(st.resno[i]) as u64)?;
            (g.0 as usize, g.1 != 0)
        };
        unsafe {
            *vals.add(i) = v;
            *nulls.add(i) = n;
        }
    }
    join_host::store_virtual(out_slot)?[0];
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
    mt: (*mut c_void, *mut c_void),
) -> Result<(), SiftError> {
    // SAFETY: `st.gj` is a live `CSiftGraceJoin`; `st.kb.buf` and `mt.0` are valid.
    let rs = unsafe { (*st.gj.cast::<CSiftGraceJoin>()).rs };
    let feed = if is_probe {
        sift_rs_gjoin_probe
    } else {
        sift_rs_gjoin_build
    };
    let rc = unsafe {
        feed(
            rs,
            st.kb.buf.cast_const(),
            st.kb.len,
            key_null,
            mt.0.cast::<u8>(),
            mt.1 as usize as u32,
            &mut st.err,
        )
    };
    check_status(rc, &mut st.err)
}
fn gjoin_drive_rs(
    st: &mut AggJoinState,
    is_next: bool,
    pair: &mut CSiftJoinPair,
) -> Result<bool, SiftError> {
    let rs = unsafe { (*st.gj.cast::<CSiftGraceJoin>()).rs };
    let step_fn = if is_next {
        sift_rs_gjoin_next_step
    } else {
        sift_rs_gjoin_probe_step
    };
    loop {
        let act = unsafe { step_fn(rs, pair, &mut st.err) };
        if act == 0 || act == 1 {
            return Ok(act == 1);
        }
        let act = if act == -1 {
            -1
        } else {
            let matched = join_eval_pair_qual(st, pair, st.resid_qual)?;
            unsafe { sift_rs_gjoin_probe_confirm(rs, matched, pair, &mut st.err) }
        };
        if act == -1 {
            let e = err_from_buf(SiftStatus::from_u32(st.err.status), &st.err);
            st.err.clear_header();
            return Err(e);
        }
        if act == 1 {
            return Ok(true);
        }
    }
}
fn key_of_batch_row(
    st: &mut AggJoinState,
    r: u16,
    side: usize,
    slot: *mut c_void,
) -> Result<bool, SiftError> {
    let ecxt = st.ecxt;
    let mut any_null = false;
    for k in 0..st.nkeys {
        let (val, isnull) = if st.key[side][k] > 0 {
            let b = if side == 0 { &st.obatch } else { &st.ibatch };
            let col = &b.col[(st.key[side][k] - 1) as usize];
            join_host::ext::vec_datum_res(col, r, st.ktyp[side][k], 0)?
        } else {
            join_host::finish_node(
                ecxt as usize as *mut c_void,
                slot,
                if side == 0 { 4 } else { 5 },
                &[],
            )?[0];
            let ev = join_host::complex::tail::eval_expr(st.kexpr[side][k], ecxt)?;
            (ev.0, ev.1 != 0)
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
                st.nkeys as i32,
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
                join_host::reset_expr_context(ecxt)?;
            }
            reset_n = reset_n.wrapping_add(1);
            let old = join_host::switch_context(per_tuple)?[0];
            pipe_batch_slot_at(&st.ibatch, r, st.vslot[1])?;
            let key_null = key_of_batch_row(st, r, 1, st.vslot[1])?;
            let mt = join_host::complex::tail::minimal_tuple(st.vslot[1])?;
            join_host::switch_context(st.cx.cast())?[0];
            gjoin_feed_rs(st, false, key_null, mt)?;
            if to_dsm && *dsm_ok {
                *dsm_ok = join_host::ext::jpar_buf_append(
                    st.par_dsm,
                    st.kb.buf.cast(),
                    u64::from(st.kb.len),
                    u64::from(key_null),
                    mt.0,
                    mt.1,
                )? != 0;
            }
            join_host::switch_context(old)?[0];
            r = next_active_row(all_active, &mask_copy[..nwords], nrows, r + 1);
        }
    }
    Ok(())
}
pub fn cb_jpar_build(
    ctx: *mut c_void,
    to_dsm: bool,
    dsm_ok_ptr: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let dsm_ok = &mut *dsm_ok_ptr.cast::<bool>();
        build_from_puller(st, to_dsm, dsm_ok)
    }
}
fn join_start(st: &mut AggJoinState, estate: *mut c_void) -> Result<(), SiftError> {
    let mem_budget = if !st.par_dsm.is_null() {
        join_host::ext::jpar_worker_work_mem(st.par_dsm)?
    } else {
        join_host::ext::budgets(0)?[0]
    };
    let qcx = join_host::structs::tail::executor(estate, 0)?[0] as usize as *mut c_void;
    st.ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    st.per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(st.ecxt)?;
    st.cx = join_host::create_context(qcx, c"sift agg join".as_ptr().cast_mut().cast())?;
    st.probe_cx = join_host::create_context(
        st.cx.cast(),
        c"sift agg join probe".as_ptr().cast_mut().cast(),
    )?
    .cast();
    unsafe { sift_dkey_init(&mut st.kb, st.cx) };
    st.gj = join_host::ext::gjoin_create(
        st.cx.cast(),
        u64::from(st.jtype),
        mem_budget,
        st.est_build_bytes,
    )?;
    if !st.resid_qual.is_null() {
        join_host::ext::tail::set_join_filter(st.gj, ptr::from_mut(st).cast())?;
    }
    if !st.par_dsm.is_null() {
        let st_ptr = ptr::from_mut(st).cast::<c_void>();
        let ib_ptr = (&raw mut st.is_builder).cast::<c_void>();
        join_host::ext::tail::run_parallel_build(st.par_dsm, st.gj, st.cx.cast(), st_ptr, ib_ptr)?;
    } else {
        let mut unused = false;
        st.is_builder = true;
        build_from_puller(st, false, &mut unused)?;
    }
    join_host::ext::tail::gjoin_build_done(st.gj)?;
    Ok(())
}
fn join_probe_done(st: &mut AggJoinState) -> Result<(), SiftError> {
    unsafe {
        let gs = join_host::ext::gjoin_stats(st.gj)?;
        st.stats = *gs.cast::<CSiftGraceStats>();
        if !st.par_dsm.is_null() {
            join_host::ext::tail::jpar_record_stats(
                st.par_dsm,
                (&raw const st.stats).cast_mut().cast(),
                u64::from(st.is_builder),
            )?;
        }
        join_host::ext::tail::gjoin_free(st.gj)?;
        st.gj = ptr::null_mut();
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
                let estate =
                    join_host::structs::tail::plan_state(st.node)?[2] as usize as *mut c_void;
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
                mcxt_reset(st.probe_cx.cast())?;
                st.probe_reset_n = 0;
                st.drv.have_obatch = batch_pull(&mut st.opuller, &mut st.obatch)?;
                ev = if st.drv.have_obatch { 3 } else { 4 };
            }
            4 => {
                let ecxt = st.ecxt;
                let per_tuple = st.per_tuple;
                if (st.probe_reset_n & 63) == 0 {
                    mcxt_reset(st.probe_cx.cast())?;
                }
                if st.has_kexpr[0] || (st.probe_reset_n & 63) == 0 {
                    join_host::reset_expr_context(ecxt)?;
                }
                st.probe_reset_n = st.probe_reset_n.wrapping_add(1);
                let old = join_host::switch_context(st.probe_cx)?[0];
                pipe_batch_slot_at(&st.obatch, st.drv.cur_row, st.vslot[0])?;
                let mt = join_host::complex::tail::minimal_tuple(st.vslot[0])?;
                join_host::switch_context(per_tuple)?[0];
                let key_null = key_of_batch_row(st, st.drv.cur_row, 0, st.vslot[0])?;
                join_host::switch_context(st.cx.cast())?[0];
                gjoin_feed_rs(st, true, key_null, mt)?;
                join_host::switch_context(old)?[0];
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
        if pq.is_null() || join_eval_pair_qual(st, pair, pq)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn cb_join_batch_next(ctx: *mut c_void, out_ptr: *mut c_void) -> Result<u64, SiftError> {
    unsafe {
        let st = &mut *ctx.cast::<AggJoinState>();
        let out = &mut *out_ptr.cast::<CSiftPipeBatch>();
        let scan_slot = join_host::structs::tail::update_state(st.node, ptr::null_mut(), 0)?[0];
        let mut pair = CSiftJoinPair::default();
        pump_pipe_batch(st.node, out, |ecxt| {
            if !join_next_pair(st, &mut pair)? {
                return Ok(ptr::null_mut());
            }
            join_host::reset_expr_context(ecxt)?;
            project_pair_to_slot(st, &pair, scan_slot)?;
            Ok(scan_slot)
        })
    }
}
fn join_reset(st: &mut AggJoinState) -> Result<(), SiftError> {
    if !st.gj.is_null() {
        join_host::ext::tail::gjoin_free(st.gj)?;
        st.gj = ptr::null_mut();
    }
    if !st.cx.is_null() {
        mcxt_delete(st.cx)?;
        st.cx = ptr::null_mut();
        st.probe_cx = ptr::null_mut();
    }
    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
        join_host::clear_slot(sl)?;
    }
    let ecxt = join_host::structs::tail::plan_state(st.node)?[3];
    join_host::reset_expr_context(ecxt)?;
    st.pbuf = ptr::null_mut();
    st.bbuf = ptr::null_mut();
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
pub fn join_cscan_exec(
    op: JoinScanStep,
    node: *mut c_void,
    a: *mut c_void,
    b: *mut c_void,
    flags: c_int,
) -> Result<*mut c_void, SiftError> {
    unsafe {
        match op {
            JoinScanStep::Begin => {
                let plan = join_host::structs::tail::plan_state(node)?[1] as usize as *mut c_void;
                let p2 = join_host::structs::tail::scan(plan)?;
                let priv_l = p2[3] as usize as *mut c_void;
                let ints = list_nth(priv_l.cast(), 0)?.cast::<c_void>();
                let oexprs = list_nth(priv_l.cast(), 1)?.cast::<c_void>();
                let iexprs = list_nth(priv_l.cast(), 2)?.cast::<c_void>();
                let resid = list_nth(priv_l.cast(), 3)?.cast::<c_void>();
                let post = list_nth(priv_l.cast(), 4)?.cast::<c_void>();
                let nints = list_len(ints.cast())?;
                let mut ia = Vec::with_capacity(nints.max(5));
                for i in 0..nints {
                    ia.push(list_nth_int(ints.cast(), i)?);
                }
                let ops = join_host::init_node(
                    list_nth(p2[2] as usize as *mut sift_abi::PgList, 0)?.cast(),
                    a,
                    i64::from(flags) as u64,
                )?;
                let ips = join_host::init_node(
                    list_nth(p2[2] as usize as *mut sift_abi::PgList, 1)?.cast(),
                    a,
                    i64::from(flags) as u64,
                )?;
                join_host::structs::tail::update_state(
                    node,
                    list_make_ptrs(&[u64_p(ops), u64_p(ips)])?,
                    1,
                )?[0];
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
                let mut ke0 = vec![ptr::null_mut::<c_void>(); nkeys.max(1)];
                let mut ke1 = vec![ptr::null_mut::<c_void>(); nkeys.max(1)];
                for k in 0..nkeys {
                    let oe = list_nth(oexprs.cast(), k)?.cast::<c_void>();
                    let ie = list_nth(iexprs.cast(), k)?.cast::<c_void>();
                    if !oe.is_null() {
                        ke0[k] = join_host::init_expr(oe, node)?;
                    }
                    if !ie.is_null() {
                        ke1[k] = join_host::init_expr(ie, node)?;
                    }
                }
                let resid_qual = if !resid.is_null() {
                    join_host::init_qual(resid, node)?
                } else {
                    ptr::null_mut::<c_void>()
                };
                let post_qual = if !post.is_null() {
                    join_host::init_qual(post, node)?
                } else {
                    ptr::null_mut::<c_void>()
                };
                let odesc = join_host::result_desc(ops)?;
                let idesc = join_host::result_desc(ips)?;
                let qcx = join_host::structs::tail::executor(a, 0)?[0] as usize
                    as *mut sift_abi::HostMemCtx;
                let has_kexpr = [
                    ke0.iter().any(|e| !e.is_null()),
                    ke1.iter().any(|e| !e.is_null()),
                ];
                let (raw, own_slot) = pg_own_box(
                    qcx,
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
                        opuller: FromZeros::new_zeroed(),
                        ipuller: FromZeros::new_zeroed(),
                        obatch: FromZeros::new_zeroed(),
                        ibatch: FromZeros::new_zeroed(),
                        drv: JoinExecDriver::new(),
                        emitter: FromZeros::new_zeroed(),
                        oslot: join_host::single_slot(odesc, 1)?,
                        islot: join_host::single_slot(idesc, 1)?,
                        vslot: [
                            join_host::single_slot(odesc, 0)?,
                            join_host::single_slot(idesc, 0)?,
                        ],
                        cx: ptr::null_mut(),
                        probe_cx: ptr::null_mut(),
                        ecxt: 0,
                        per_tuple: ptr::null_mut(),
                        has_kexpr,
                        probe_reset_n: 0,
                        err: SiftErrBuf::default(),
                        is_builder: false,
                        pbuf: ptr::null_mut(),
                        bbuf: ptr::null_mut(),
                        pcap: 0,
                        bcap: 0,
                        kb: FromZeros::new_zeroed(),
                        gj: ptr::null_mut(),
                        stats: CSiftGraceStats::default(),
                        par_dsm: ptr::null_mut(),
                        par_stats_saved: false,
                    },
                )?;
                let st = &mut *raw;
                st.own_slot = own_slot;
                pipe_batch_init(&mut st.obatch, qcx.cast(), odesc)?;
                pipe_batch_init(&mut st.ibatch, qcx.cast(), idesc)?;
                batch_puller_init(&mut st.opuller, a.cast(), ops, qcx.cast())?;
                batch_puller_init(&mut st.ipuller, a.cast(), ips, qcx.cast())?;
                crate::plan::join::batch_pipe::register_batches(
                    a.cast(),
                    node,
                    c"SiftHashJoin",
                    0,
                    raw.cast(),
                )?;
                Ok(ptr::null_mut())
            }
            JoinScanStep::Next => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                let mut pair = CSiftJoinPair::default();
                if !join_next_pair(st, &mut pair)? {
                    return Ok(ptr::null_mut());
                }
                project_pair_to_slot(st, &pair, cs[0])?;
                Ok(cs[0])
            }
            JoinScanStep::End => {
                let estate = join_host::structs::tail::plan_state(node)?[2] as usize
                    as *mut sift_abi::PgExecutorState;
                sift_batch_unregister(estate, node);
                cscan_end_owned::<AggJoinState, _>(node, |_, raw| {
                    let st = &mut *raw;
                    if !st.gj.is_null() {
                        join_host::ext::tail::gjoin_free(st.gj)?;
                        st.gj = ptr::null_mut();
                    }
                    if !st.cx.is_null() {
                        mcxt_delete(st.cx)?;
                        st.cx = ptr::null_mut();
                        st.probe_cx = ptr::null_mut();
                    }
                    batch_puller_free(&mut st.opuller);
                    batch_puller_free(&mut st.ipuller);
                    pipe_batch_free(&mut st.obatch)?;
                    pipe_batch_free(&mut st.ibatch)?;
                    batch_emitter_free(&mut st.emitter)?;
                    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
                        join_host::drop_slot(sl)?;
                    }
                    join_host::end_node(st.ops)?;
                    join_host::end_node(st.ips)?;
                    Ok(st.own_slot)
                })
            }
            JoinScanStep::Rescan => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                join_reset(&mut *cs[2].cast::<AggJoinState>())?;
                join_host::ext::tail::cscan_rescan(node)?;
                Ok(ptr::null_mut())
            }
            JoinScanStep::Explain => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &*cs[2].cast::<AggJoinState>();
                join_host::explain(
                    b,
                    c"Join Type".as_ptr().cast_mut().cast(),
                    0,
                    &[u64_p(join_type_cstr(st.jtype).cast_mut().cast::<c_void>())],
                )?[0];
                if st.drv.started || st.par_stats_saved || !st.par_dsm.is_null() {
                    let mut gs = CSiftGraceStats::default();
                    if !st.par_dsm.is_null() && join_host::query_memory_context()? == 0 {
                        join_host::ext::tail::jpar_read_stats(st.par_dsm, (&raw mut gs).cast())?;
                    } else if st.par_stats_saved {
                        gs = st.stats;
                    } else if !st.gj.is_null() {
                        gs = *join_host::ext::gjoin_stats(st.gj)?.cast::<CSiftGraceStats>();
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
                        c"Spill Bytes".as_ptr().cast_mut().cast(),
                        3,
                        &[
                            u64_p(c"bytes".as_ptr().cast_mut().cast::<c_void>()),
                            gs.spilled_bytes,
                        ],
                    )?[0];
                    join_host::explain(
                        b,
                        c"Peak Memory".as_ptr().cast_mut().cast(),
                        3,
                        &[
                            u64_p(c"bytes".as_ptr().cast_mut().cast::<c_void>()),
                            gs.peak_bytes,
                        ],
                    )?[0];
                }
                Ok(ptr::null_mut())
            }
            JoinScanStep::EstimateParallel => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let est = (&*cs[2].cast::<AggJoinState>()).est_build_bytes;
                join_host::ext::jpar_dsm_estimate(est, flags as u64).map(|v| v[0])
            }
            JoinScanStep::InitParallel => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                join_host::ext::tail::jpar_dsm_init(b, st.est_build_bytes, flags as u64)?;
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(ptr::null_mut())
            }
            JoinScanStep::ReinitParallel => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                join_host::ext::tail::jpar_dsm_reinit(b)?;
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(ptr::null_mut())
            }
            JoinScanStep::AttachWorker => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                st.par_dsm = join_host::ext::jpar_worker_attach(b)?;
                Ok(ptr::null_mut())
            }
            JoinScanStep::Shutdown => {
                let cs = join_host::structs::tail::update_state(node, ptr::null_mut(), 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                if st.par_dsm.is_null() {
                    return Ok(ptr::null_mut());
                }
                if !st.gj.is_null() && !st.drv.probed {
                    st.stats = *join_host::ext::gjoin_stats(st.gj)?.cast::<CSiftGraceStats>();
                    join_host::ext::tail::jpar_record_stats(
                        st.par_dsm,
                        (&raw const st.stats).cast_mut().cast(),
                        u64::from(st.is_builder),
                    )?;
                }
                if join_host::query_memory_context()? == 0 {
                    join_host::ext::tail::jpar_finish_stats(
                        st.par_dsm,
                        (&raw mut st.stats).cast(),
                    )?;
                    st.par_stats_saved = true;
                }
                st.par_dsm = ptr::null_mut();
                Ok(ptr::null_mut())
            }
        }
    }
}
