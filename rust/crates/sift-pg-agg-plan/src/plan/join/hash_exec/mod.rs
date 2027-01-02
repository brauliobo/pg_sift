use crate::pg::{node_ptr, opt_abi, planner_ints, planner_list, planner_node, required_node};
use crate::plan::bridge::pg as bpg;
use crate::plan::host::client;
use crate::plan::host::pg as host_pg;
use crate::plan::join::pg::ScanOutput;
use sift_pg_base::pg::borrow::{PgListRef, PgRef, PgRefOpt};
mod remap;
use crate::abi::consts::MAX_ALLOC_SIZE;
use crate::hooks::{sift_dkey_free, sift_dkey_init, sift_dkey_reset};
use crate::plan::bridge::shells::CSiftGraceJoin;
use crate::plan::host::join as join_host;
use crate::plan::join::batch_pipe::{
    CSiftBatchEmitter, CSiftBatchPuller, CSiftPipeBatch, batch_emitter_free, batch_pull, batch_puller_free,
    batch_puller_init, batch_puller_reset, pipe_batch_free, pipe_batch_init, pipe_batch_slot_at, sift_batch_unregister,
};
use crate::plan::join::grace::{CSiftGraceStats, CSiftJoinPair, sift_rs_gjoin_build, sift_rs_gjoin_probe};
use crate::plan::join::grace_spill::{sift_rs_gjoin_next_step, sift_rs_gjoin_probe_confirm, sift_rs_gjoin_probe_step};
use crate::plan::join::pg::{
    ExprMutate, JoinScanStep, cscan_end_owned, list_append, list_concat, list_make_ints, mcxt_delete, mcxt_reset,
    pg_own_box, pg_var_info, pump_pipe_batch, u64_p,
};
use crate::plan::join::search::exports::{child_resno, child_targets};
use core::ffi::{CStr, c_int};
use core::ptr;
pub use remap::JoinRemap;
use sift_abi::PgNode;
use sift_agg_exec::join_exec_driver::{
    JoinExecDriver, decode_join_plan_ints, grow_side_buf_cap, join_type_label, next_active_row,
};
use sift_host::SiftError;
use sift_pg_agg_abi::vector::CSiftBytes;
use sift_pg_agg_exec::vexpr::dkey::{sift_distinct_row_key_res, sift_dkey_null_res};
use sift_pg_base::zero::FromZeros;
pub(crate) fn finish_join_custom_plan<'pg>(
    kind: u64,
    tlist_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    custom_plans_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    flags: u32,
    cpriv_items: &[u64],
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let (tlist, custom_plans) = (tlist_r.as_ptr().cast::<PgNode>(), custom_plans_r.as_ptr().cast::<PgNode>());
    let cpriv = join_host::complex::make_list(cpriv_items)?.as_ptr().cast::<PgNode>();
    join_host::complex::tail::custom_scan_plan(
        kind,
        planner_list(&tlist.cast()),
        Default::default(),
        u64::from(flags),
        planner_list(&custom_plans.cast()),
        planner_list(&tlist.cast()),
        planner_list(&cpriv.cast()),
        0,
    )
    .map(opt_abi)
}

pub fn join_plan_path<'pg>(
    _root: PgRef<'pg, sift_pg_sys::pg::Node>,
    _rel: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    best_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    tlist_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
    _clauses: PgListRef<'pg, sift_pg_sys::pg::Node>,
    custom_plans_r: PgListRef<'pg, sift_pg_sys::pg::Node>,
) -> Result<Option<PgRef<'pg, PgNode>>, SiftError> {
    let (_, cp) = join_host::ext::tail::custom_path(best_r)?;
    let priv_l = cp.custom_private().map_or(ptr::null_mut(), |n| n.as_ptr().cast::<PgNode>());
    let otl = child_targets(custom_plans_r, 0)?;
    let itl = child_targets(custom_plans_r, 1)?;
    let head = client::list_node(priv_l.cast(), 0).cast::<PgNode>();
    let okeys = client::list_node(priv_l.cast(), 1).cast::<PgNode>();
    let ikeys = client::list_node(priv_l.cast(), 2).cast::<PgNode>();
    let resid_in = client::list_node(priv_l.cast(), 3).cast::<PgNode>();
    let post_in = client::list_node(priv_l.cast(), 4).cast::<PgNode>();
    let nkeys = client::list_length(okeys.cast()) as usize;
    let mut ints = list_make_ints(&[
        (client::list_int(planner_ints(&(head as *mut PgNode)), 0) as i32),
        (client::list_int(planner_ints(&(head as *mut PgNode)), 1) as i32),
        (client::list_int(planner_ints(&(head as *mut PgNode)), 2) as i32),
        nkeys as i32,
    ])?;
    let (mut oexprs, mut iexprs, mut resid_out, mut post_out) = (0u64, 0u64, 0u64, 0u64);
    for (ok, ik) in unsafe {
        sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(okeys.cast())
            .zip(sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(ikeys.cast()))
    } {
        let resno = |tl, k: *mut PgNode| -> Result<i32, SiftError> {
            if (join_host::jpg_node_tag(planner_node(&k.cast()))? as u32) != 1 {
                return Ok(0);
            }
            let (rel, att, ..) = pg_var_info(planner_node(&k))?;
            Ok(child_resno(tl, rel, att))
        };
        let (ores, ires) = (resno(otl, ok)?, resno(itl, ik)?);
        let quad = list_make_ints(&[
            ores,
            ires,
            crate::plan::join::pg::pg_expr_type_mod_coll(planner_node(&ok))?.0 as i32,
            crate::plan::join::pg::pg_expr_type_mod_coll(planner_node(&ik))?.0 as i32,
        ])?;
        ints = list_concat(ints, quad)?;
        let mut orm = JoinRemap { outer: otl, inner: PgListRef::NIL };
        let mut irm = JoinRemap { outer: PgListRef::NIL, inner: itl };
        let oe =
            if ores == 0 { orm.step(bpg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&ok)))?)? } else { 0 };
        let ie =
            if ires == 0 { irm.step(bpg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&ik)))?)? } else { 0 };
        oexprs = list_append(oexprs, oe)?;
        iexprs = list_append(iexprs, ie)?;
    }
    ints = u64_p(host_pg::append_int(node_ptr(ints), tlist_r.len() as i64)?);
    for te in tlist_r.iter().flatten() {
        let (rel, att, ..) = pg_var_info(planner_node(
            &join_host::structs::target_fields(planner_node(&te.as_ptr().cast())).0.as_ptr(),
        ))?;
        let o = child_resno(otl, rel, att);
        let pair = if o > 0 { list_make_ints(&[0, o])? } else { list_make_ints(&[1, child_resno(itl, rel, att)])? };
        ints = list_concat(ints, pair)?;
    }
    if !resid_in.is_null() || !post_in.is_null() {
        let mut rm = JoinRemap { outer: otl, inner: itl };
        for (input, output) in [(resid_in, &mut resid_out), (post_in, &mut post_out)] {
            for item in client::list_ptrs(input.cast()) {
                let q = bpg::copy_object(opt_abi(planner_node::<sift_pg_sys::Node>(&item)))?;
                *output = list_append(*output, rm.step(q)?)?;
            }
        }
    }
    finish_join_custom_plan(0, tlist_r, custom_plans_r, cp.flags(), &[ints, oexprs, iexprs, resid_out, post_out])
}
pub(crate) struct AggJoinState {
    own_slot: *mut PgNode,
    node: *mut PgNode,
    jtype: u32,
    est_build_bytes: u64,
    nkeys: usize,
    key: [Vec<i16>; 2],
    ktyp: [Vec<u32>; 2],
    key_values: Vec<u64>,
    key_nulls: Vec<bool>,
    kexpr: [Vec<*mut PgNode>; 2],
    resid_qual: *mut PgNode,
    post_qual: *mut PgNode,
    nout: usize,
    inner: Vec<bool>,
    resno: Vec<i16>,
    ops: *mut PgNode,
    ips: *mut PgNode,
    opuller: CSiftBatchPuller,
    ipuller: CSiftBatchPuller,
    obatch: CSiftPipeBatch,
    ibatch: CSiftPipeBatch,
    drv: JoinExecDriver,
    emitter: CSiftBatchEmitter,
    oslot: *mut PgNode,
    islot: *mut PgNode,
    vslot: [*mut PgNode; 2],
    cx: *mut sift_abi::HostMemCtx,
    probe_cx: *mut PgNode,
    ecxt: u64,
    per_tuple: *mut PgNode,
    has_kexpr: [bool; 2],
    probe_reset_n: u16,
    is_builder: bool,
    pbuf: TupleBuffer,
    bbuf: TupleBuffer,
    kb: CSiftBytes,
    gj: *mut PgNode,
    stats: CSiftGraceStats,
    par_dsm: *mut PgNode,
    par_stats_saved: bool,
}
impl AggJoinState {
    #[inline]
    fn batch_sel(&self, outer: bool) -> (bool, [u64; 32]) {
        let s = unsafe { &*if outer { self.obatch.sel } else { self.ibatch.sel } };
        (s.all_active, s.mask)
    }
}
#[derive(Default, Debug)]
struct TupleBuffer {
    data: *mut PgNode,
    capacity: usize,
}
impl TupleBuffer {
    fn load(
        &mut self,
        cx: PgRef<'_, sift_abi::HostMemCtx>,
        slot: PgRef<'_, sift_pg_sys::pg::Node>,
        bytes: &[u8],
    ) -> Result<(), SiftError> {
        let l = bytes.len();
        unsafe {
            if l > self.capacity {
                self.capacity = grow_side_buf_cap(self.capacity, l, MAX_ALLOC_SIZE);
                self.data =
                    join_host::resize(PgRef::from_raw(self.data.cast()), self.capacity as u64, opt_abi(Some(cx)))?
                        .as_ptr()
                        .cast::<PgNode>();
            }
            if l > 0 {
                sift_pg_base::guard::copy_opt(bytes.as_ptr(), self.data.cast::<u8>(), l);
            }
            host_pg::store_minimal(PgRef::from_raw(self.data), opt_abi(Some(slot)))?;
        }
        Ok(())
    }
}
fn load_pair_sides<'a>(
    st: &'a mut AggJoinState,
    pair: &CSiftJoinPair,
    null_as_tuple: bool,
) -> Result<(crate::pg::NodeOpt<'a>, crate::pg::NodeOpt<'a>), SiftError> {
    unsafe {
        let (cx_r, oslot_r, islot_r) =
            (PgRef::from_raw(st.cx), PgRef::from_raw(st.oslot.cast()), PgRef::from_raw(st.islot.cast()));
        let outer = if pair.probe.is_null() {
            if null_as_tuple { join_host::null_tuple(st.vslot[0])? } else { ptr::null_mut() }
        } else if st.drv.probe_live {
            st.vslot[0]
        } else {
            let bytes = crate::guard::opt_slice(pair.probe, pair.plen as usize);
            if let (Some(cx_r), Some(oslot_r)) = (cx_r, oslot_r) {
                st.pbuf.load(cx_r, oslot_r, bytes)?;
            }
            st.oslot
        };
        let inner = if pair.build.is_null() {
            if null_as_tuple { join_host::null_tuple(st.vslot[1])? } else { ptr::null_mut() }
        } else {
            let bytes = crate::guard::opt_slice(pair.build, pair.blen as usize);
            if let (Some(cx_r), Some(islot_r)) = (cx_r, islot_r) {
                st.bbuf.load(cx_r, islot_r, bytes)?;
            }
            st.islot
        };
        Ok((PgRef::from_raw(outer), PgRef::from_raw(inner)))
    }
}
fn join_eval_pair_qual(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    qual: Option<PgRef<'_, sift_pg_sys::pg::Node>>,
) -> Result<bool, SiftError> {
    let ecxt = u64_p(join_host::structs::tail::plan_state(planner_node(&st.node.cast()))?.3.as_ptr());
    join_host::reset_expr_context(ecxt)?;
    let (outer, inner) = load_pair_sides(st, pair, true)?;
    let per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(ecxt)?.as_ptr().cast::<PgNode>();
    let qual_p: *mut PgNode = qual.map_or(ptr::null_mut(), |q| q.as_ptr().cast());
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast());
        join_host::set_exprcontext_ecxt_outertuple(ecxt, PgRef::from_raw(outer.as_ptr().cast()))?;
        join_host::set_exprcontext_ecxt_innertuple(
            planner_node(&node_ptr(ecxt).cast()),
            PgRef::from_raw(inner.as_ptr().cast()),
        )?;
        Ok(host_pg::exec_qual(qual_p, node_ptr(ecxt), core::ptr::null_mut())? != 0)
    }
}
fn project_pair_to_slot(
    st: &mut AggJoinState,
    pair: &CSiftJoinPair,
    out_slot_r: PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<(), SiftError> {
    let out_slot: *mut PgNode = out_slot_r.as_ptr().cast();
    let outer = load_pair_sides(st, pair, false)?.0.as_ptr();
    host_pg::clear_tuple(out_slot)?;
    let osl = host_pg::slot_info(out_slot, 0)?;
    let (vals, nulls) = unsafe {
        (
            crate::guard::opt_slice_mut::<usize>(osl.values.cast(), st.nout),
            crate::guard::opt_slice_mut(osl.nulls.cast::<bool>(), st.nout),
        )
    };
    for i in 0..st.nout {
        let (v, n) = if st.inner[i] {
            if pair.build.is_null() {
                (0usize, true)
            } else {
                let g = host_pg::slot_attr(st.islot, i64::from(st.resno[i]) as u64 as i64)?;
                (g.value as usize, g.is_null != 0)
            }
        } else if outer.is_null() {
            (0usize, true)
        } else {
            let g = host_pg::slot_attr(outer, i64::from(st.resno[i]) as u64 as i64)?;
            (g.value as usize, g.is_null != 0)
        };
        vals[i] = v;
        nulls[i] = n;
    }
    host_pg::store_virtual(out_slot)?;
    Ok(())
}
fn gjoin_feed_rs(st: &mut AggJoinState, is_probe: bool, key_null: bool, pay: &[u8]) -> Result<(), SiftError> {
    // SAFETY: `st.gj` is a live `CSiftGraceJoin`; `st.kb.buf` is valid.
    unsafe {
        let rs = (*st.gj.cast::<CSiftGraceJoin>()).rs;
        let feed = if is_probe { sift_rs_gjoin_probe } else { sift_rs_gjoin_build };
        let key = (!key_null).then(|| crate::guard::opt_slice(st.kb.buf.cast_const(), st.kb.len as usize));
        feed(&mut *rs, key, pay)
    }
}
fn gjoin_drive_rs(st: &mut AggJoinState, is_next: bool, pair: &mut CSiftJoinPair) -> Result<bool, SiftError> {
    let (rs, rq) = unsafe { (&mut *(*st.gj.cast::<CSiftGraceJoin>()).rs, PgRef::from_raw(st.resid_qual.cast())) };
    let step_fn = if is_next { sift_rs_gjoin_next_step } else { sift_rs_gjoin_probe_step };
    loop {
        let act = step_fn(rs, pair)?;
        if act == 0 || act == 1 {
            return Ok(act == 1);
        }
        let matched = join_eval_pair_qual(st, pair, rq)?;
        if sift_rs_gjoin_probe_confirm(rs, matched, pair)? == 1 {
            return Ok(true);
        }
    }
}
fn key_of_batch_row(
    st: &mut AggJoinState,
    r: u16,
    side: usize,
    slot_r: PgRef<'_, sift_pg_sys::pg::Node>,
) -> Result<bool, SiftError> {
    let slot: *mut PgNode = slot_r.as_ptr().cast();
    let ecxt = st.ecxt;
    let mut any_null = false;
    for k in 0..st.nkeys {
        let (val, isnull) = if st.key[side][k] > 0 {
            let b = if side == 0 { &st.obatch } else { &st.ibatch };
            let col = &b.col[(st.key[side][k] - 1) as usize];
            join_host::ext::vec_datum_res(col, r, st.ktyp[side][k], 0)?
        } else {
            let raw = node_ptr(ecxt);
            let context = required_node::<sift_pg_sys::pg::ExprContext>(&raw)?;
            if side == 0 {
                crate::plan::fields::write_fields!(context, ecxt_outertuple = slot.cast())
            } else {
                crate::plan::fields::write_fields!(context, ecxt_innertuple = slot.cast())
            }
            let ev = host_pg::eval_expr(st.kexpr[side][k], node_ptr(ecxt))?;
            (ev.value, ev.is_null != 0)
        };
        st.key_values[k] = val;
        st.key_nulls[k] = isnull;
        any_null |= isnull;
    }
    if any_null {
        sift_dkey_reset(&mut st.kb);
        // SAFETY: `st.kb` is initialized in `join_start`.
        sift_dkey_null_res(&mut st.kb)?;
    } else {
        // SAFETY: `st.kb` is initialized and slices have length >= `st.nkeys`.
        {
            sift_distinct_row_key_res(
                &mut st.kb,
                &st.ktyp[side][..st.nkeys],
                &st.key_values[..st.nkeys],
                &st.key_nulls[..st.nkeys],
            )?;
        }
    }
    Ok(any_null)
}
fn build_from_puller(st: &mut AggJoinState, to_dsm: bool, dsm_ok: &mut bool) -> Result<(), SiftError> {
    unsafe {
        let ecxt = st.ecxt;
        let per_tuple = st.per_tuple;
        while batch_pull(&mut st.ipuller, &mut st.ibatch)? {
            host_pg::ast_check_stack()?;
            let nrows = st.ibatch.nrows;
            let (all_active, mask_copy) = st.batch_sel(false);
            let nwords = usize::from(nrows).div_ceil(64);
            let need_reset = st.has_kexpr[1];
            let rows = core::iter::successors(
                Some(next_active_row(all_active, &mask_copy[..nwords], nrows, 0)).filter(|&r| r < nrows),
                |&r| Some(next_active_row(all_active, &mask_copy[..nwords], nrows, r + 1)).filter(|&n| n < nrows),
            );
            for (reset_n, r) in rows.enumerate() {
                if need_reset || (reset_n & 63) == 0 {
                    join_host::reset_expr_context(ecxt)?;
                }
                let (key_null, mt) = {
                    let (_mcxt, slot_r) =
                        (sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast()), PgRef::from_raw(st.vslot[1].cast()));
                    if let Some(slot_r) = slot_r {
                        pipe_batch_slot_at(&st.ibatch, r, slot_r)?;
                        let key_null = key_of_batch_row(st, r, 1, slot_r)?;
                        let mt = host_pg::minimal_tuple(st.vslot[1])?;
                        (key_null, mt)
                    } else {
                        (true, Default::default())
                    }
                };
                {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.cx.cast());
                    let pay = crate::guard::opt_slice(mt.tuple.cast::<u8>(), mt.len as usize);
                    gjoin_feed_rs(st, false, key_null, pay)?;
                    if to_dsm && *dsm_ok {
                        *dsm_ok = join_host::ext::sift_jpar_buf_append(
                            PgRef::from_raw(st.par_dsm.cast()),
                            crate::plan::common::c_slice(st.kb.buf.cast(), st.kb.len as usize),
                            key_null,
                            pay,
                        );
                    }
                }
            }
        }
        Ok(())
    }
}
pub(crate) fn cb_jpar_build(st: &mut AggJoinState, to_dsm: bool, dsm_ok: &mut bool) -> Result<(), SiftError> {
    build_from_puller(st, to_dsm, dsm_ok)
}
unsafe extern "C" fn jpar_build_entry(ctx: *mut PgNode, to_dsm: bool, dsm_ok: *mut bool) {
    crate::ile::pg_entry((), || {
        let mut ok = to_dsm;
        unsafe {
            cb_jpar_build(&mut *ctx.cast(), to_dsm, &mut ok)?;
            *dsm_ok = ok;
        }
        Ok(())
    });
}
fn join_start(st: &mut AggJoinState, estate: PgRef<'_, sift_pg_sys::pg::Node>) -> Result<(), SiftError> {
    unsafe {
        let mem_budget = if !st.par_dsm.is_null() {
            join_host::ext::sift_jpar_worker_work_mem(PgRef::from_raw(st.par_dsm))
        } else {
            join_host::ext::budgets(0)?[0]
        };
        let qcx = join_host::structs::tail::executor(PgRef::from_raw(estate.as_ptr().cast()), 0)?.0.as_ptr();
        st.ecxt = u64_p(join_host::structs::tail::plan_state(PgRef::from_raw(st.node.cast()))?.3.as_ptr());
        st.per_tuple = join_host::exprcontext_ecxt_per_tuple_memory(st.ecxt)?.as_ptr().cast::<PgNode>();
        st.cx = host_pg::create_context(qcx, c"sift agg join".as_ptr().cast())?.cast();
        st.probe_cx = host_pg::create_context(st.cx.cast(), c"sift agg join probe".as_ptr().cast())?.cast();
        sift_dkey_init(&mut st.kb, st.cx);
        st.gj = join_host::ext::sift_gjoin_create(
            <sift_pg_base::pg::McxtRef<'_> as sift_pg_base::pg::McxtOps>::from_raw(st.cx.cast()),
            st.jtype,
            mem_budget,
            st.est_build_bytes,
        )?
        .as_ptr()
        .cast();
        super::grace::sift_rs_gjoin_set_has_filter(
            &mut *(*st.gj.cast::<CSiftGraceJoin>()).rs,
            !st.resid_qual.is_null(),
        );
        if !st.par_dsm.is_null() {
            join_host::ext::sift_jpar_run_build(
                PgRef::from_raw(st.par_dsm),
                sift_pg_base::pg::planner::live(st.gj)?,
                PgRef::from_raw(st.cx.cast()),
                PgRef::from_raw((jpar_build_entry as *mut sift_pg_sys::pg::Node).cast()),
                PgRef::from_raw(ptr::from_mut(st).cast()),
                sift_pg_base::pg::planner::live(&raw mut st.is_builder)?,
            )?;
        } else {
            let mut unused = false;
            st.is_builder = true;
            build_from_puller(st, false, &mut unused)?;
        }
        join_host::ext::sift_rs_gjoin_build_done(&mut *(*st.gj.cast::<join_host::ext::CSiftGraceJoin>()).rs)?;
        Ok(())
    }
}
fn join_probe_done(st: &mut AggJoinState) -> Result<(), SiftError> {
    unsafe {
        st.stats = *join_host::ext::sift_rs_gjoin_stats(&*(*st.gj.cast::<join_host::ext::CSiftGraceJoin>()).rs);
        if !st.par_dsm.is_null() {
            join_host::ext::sift_jpar_record_stats(PgRef::from_raw(st.par_dsm), &st.stats, st.is_builder);
        }
        join_host::ext::sift_gjoin_free(PgRef::from_raw(st.gj.cast()));
        st.gj = ptr::null_mut();
        sift_dkey_free(&mut st.kb);
        Ok(())
    }
}
fn join_raw_next_pair(st: &mut AggJoinState, pair: &mut CSiftJoinPair) -> Result<bool, SiftError> {
    unsafe {
        let mut ev = 0i32;
        loop {
            let (nr, all, mask_copy) = if st.drv.have_obatch {
                let (all, mask) = st.batch_sel(true);
                (st.obatch.nrows, all, mask)
            } else {
                (0, true, [0u64; 32])
            };
            let nwords = usize::from(nr).div_ceil(64);
            match st.drv.step(ev, nr, all, &mask_copy[..nwords]) {
                1 => {
                    let estate = join_host::structs::tail::plan_state(planner_node(&st.node.cast()))?.2.as_ptr();
                    if let Some(er) = { PgRef::from_raw(estate.cast()) } {
                        join_start(st, er)?;
                    }
                    ev = 1;
                }
                2 => {
                    if gjoin_drive_rs(st, false, pair)? {
                        return Ok(true);
                    }
                    ev = 2;
                }
                3 => {
                    host_pg::ast_check_stack()?;
                    mcxt_reset(PgRef::from_raw(st.probe_cx.cast()))?;
                    st.probe_reset_n = 0;
                    st.drv.have_obatch = batch_pull(&mut st.opuller, &mut st.obatch)?;
                    ev = if st.drv.have_obatch { 3 } else { 4 };
                }
                4 => {
                    let ecxt = st.ecxt;
                    let per_tuple = st.per_tuple;
                    let need_reset = (st.probe_reset_n & 63) == 0;
                    if st.has_kexpr[0] || need_reset {
                        join_host::reset_expr_context(ecxt)?;
                    }
                    st.probe_reset_n = st.probe_reset_n.wrapping_add(1);
                    let mt = {
                        let (_mcxt, slot_r) = {
                            if need_reset {
                                mcxt_reset(PgRef::from_raw(st.probe_cx.cast()))?;
                            }
                            (
                                sift_pg_base::pg::PgMcxtGuard::switch(st.probe_cx.cast()),
                                PgRef::from_raw(st.vslot[0].cast()),
                            )
                        };
                        if let Some(slot_r) = slot_r {
                            pipe_batch_slot_at(&st.obatch, st.drv.cur_row, slot_r)?;
                        }
                        host_pg::minimal_tuple(st.vslot[0])?
                    };
                    let key_null = {
                        let (_mcxt, slot_r) = (
                            sift_pg_base::pg::PgMcxtGuard::switch(per_tuple.cast()),
                            PgRef::from_raw(st.vslot[0].cast()),
                        );
                        if let Some(slot_r) = slot_r { key_of_batch_row(st, st.drv.cur_row, 0, slot_r)? } else { true }
                    };
                    {
                        let (_mcxt, pay) = (
                            sift_pg_base::pg::PgMcxtGuard::switch(st.cx.cast()),
                            crate::guard::opt_slice(mt.tuple.cast::<u8>(), mt.len as usize),
                        );
                        gjoin_feed_rs(st, true, key_null, pay)?;
                    }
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
}
fn join_next_pair(st: &mut AggJoinState, pair: &mut CSiftJoinPair) -> Result<bool, SiftError> {
    let pq = unsafe { PgRef::from_raw(st.post_qual.cast()) };
    while join_raw_next_pair(st, pair)? {
        if pq.is_none() || join_eval_pair_qual(st, pair, pq)? {
            return Ok(true);
        }
    }
    Ok(false)
}
pub(crate) fn cb_join_batch_next(st: &mut AggJoinState, out: &mut CSiftPipeBatch) -> Result<u64, SiftError> {
    let scan_slot = join_host::structs::tail::update_state(planner_node(&st.node.cast()), None, 0)?[0];
    let (Some(node_r), Some(slot_r)) =
        (unsafe { (PgRef::from_raw(st.node.cast()), PgRef::from_raw(scan_slot.cast())) })
    else {
        return Ok(0);
    };
    let mut pair = CSiftJoinPair::default();
    pump_pipe_batch(node_r, out, |ecxt| {
        if !join_next_pair(st, &mut pair)? {
            return Ok(None);
        }
        join_host::reset_expr_context(ecxt)?;
        project_pair_to_slot(st, &pair, slot_r)?;
        Ok(opt_abi(Some(slot_r)))
    })
}
fn join_reset(st: &mut AggJoinState) -> Result<(), SiftError> {
    unsafe {
        if !st.gj.is_null() {
            join_host::ext::sift_gjoin_free(PgRef::from_raw(st.gj.cast()));
            st.gj = ptr::null_mut();
        }
        if !st.cx.is_null() {
            mcxt_delete(PgRef::from_raw(st.cx))?;
            st.cx = ptr::null_mut();
            st.probe_cx = ptr::null_mut();
        }
    }
    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
        host_pg::clear_tuple(sl)?;
    }
    let ecxt = u64_p(join_host::structs::tail::plan_state(planner_node(&st.node.cast()))?.3.as_ptr());
    join_host::reset_expr_context(ecxt)?;
    st.pbuf = TupleBuffer::default();
    st.bbuf = TupleBuffer::default();
    st.drv = JoinExecDriver::new();
    batch_puller_reset(&mut st.opuller)?;
    batch_puller_reset(&mut st.ipuller)?;
    Ok(())
}
pub(crate) fn cb_join_batch_reset(st: &mut AggJoinState) -> Result<(), SiftError> {
    join_reset(st)
}
fn join_type_cstr(jt: u32) -> &'static CStr {
    match join_type_label(jt) {
        "Left" => c"Left",
        "Semi" => c"Semi",
        "Anti" => c"Anti",
        "Right" => c"Right",
        "Full" => c"Full",
        _ => c"Inner",
    }
}
pub fn join_cscan_exec<'pg>(
    op: JoinScanStep,
    node_r: PgRef<'pg, sift_pg_sys::pg::Node>,
    a_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    b_r: Option<PgRef<'pg, sift_pg_sys::pg::Node>>,
    flags: c_int,
) -> Result<ScanOutput<'pg>, SiftError> {
    let node = node_r.as_ptr().cast::<PgNode>();
    let a = opt_abi(a_r).as_ptr();
    let b = opt_abi(b_r).as_ptr();
    unsafe {
        match op {
            JoinScanStep::Begin => {
                let plan = join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?.1.as_ptr();
                let p2 = join_host::structs::tail::scan(PgRef::from_raw(plan.cast()))?;
                let priv_l = p2.3.as_ptr();
                let ints = client::list_node(priv_l.cast(), 0).cast::<PgNode>();
                let oexprs = client::list_node(priv_l.cast(), 1).cast::<PgNode>();
                let iexprs = client::list_node(priv_l.cast(), 2).cast::<PgNode>();
                let resid = client::list_node(priv_l.cast(), 3).cast::<PgNode>();
                let post = client::list_node(priv_l.cast(), 4).cast::<PgNode>();
                let ia: Vec<i32> = sift_pg_base::pg::ast::list_iter_int(ints.cast()).collect();
                let ops = host_pg::init_node(
                    client::list_node(p2.2.as_ptr().cast(), 0).cast(),
                    a,
                    (i64::from(flags) as u64) as i64,
                )?;
                let ips = host_pg::init_node(
                    client::list_node(p2.2.as_ptr().cast(), 1).cast(),
                    a,
                    (i64::from(flags) as u64) as i64,
                )?;
                join_host::structs::tail::update_state(
                    planner_node(&node.cast()),
                    {
                        PgRef::from_raw(
                            (join_host::complex::make_list(&[u64_p(ops), u64_p(ips)])?.as_ptr().cast::<PgNode>())
                                .cast(),
                        )
                    },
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
                let mut ke0 = vec![ptr::null_mut(); nkeys.max(1)];
                let mut ke1 = vec![ptr::null_mut(); nkeys.max(1)];
                for (k, (oe, ie)) in sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(oexprs.cast())
                    .zip(sift_pg_base::pg::ast::list_iter_ptr::<PgNode>(iexprs.cast()))
                    .take(nkeys)
                    .enumerate()
                {
                    if !oe.is_null() {
                        ke0[k] = join_host::init_expr(oe, node)?.cast();
                    }
                    if !ie.is_null() {
                        ke1[k] = join_host::init_expr(ie, node)?.cast();
                    }
                }
                let resid_qual =
                    if !resid.is_null() { host_pg::init_qual(resid.cast(), node)? } else { ptr::null_mut() };
                let post_qual = if !post.is_null() { host_pg::init_qual(post.cast(), node)? } else { ptr::null_mut() };
                let odesc = join_host::result_desc(PgRef::from_raw(ops))?;
                let idesc = join_host::result_desc(PgRef::from_raw(ips))?;
                let qcx = join_host::structs::tail::executor(PgRef::from_raw(a.cast()), 0)?.0.as_ptr().cast();
                let has_kexpr =
                    [ke0.iter().any(|e: &*mut PgNode| !e.is_null()), ke1.iter().any(|e: &*mut PgNode| !e.is_null())];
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
                        oslot: host_pg::single_slot(odesc, 1)?,
                        islot: host_pg::single_slot(idesc, 1)?,
                        vslot: [host_pg::single_slot(odesc, 0)?, host_pg::single_slot(idesc, 0)?],
                        cx: ptr::null_mut(),
                        probe_cx: ptr::null_mut(),
                        ecxt: 0,
                        per_tuple: ptr::null_mut(),
                        has_kexpr,
                        probe_reset_n: 0,
                        is_builder: false,
                        pbuf: TupleBuffer::default(),
                        bbuf: TupleBuffer::default(),
                        kb: FromZeros::new_zeroed(),
                        gj: ptr::null_mut(),
                        stats: CSiftGraceStats::default(),
                        par_dsm: ptr::null_mut(),
                        par_stats_saved: false,
                    },
                )?;
                let st = &mut *raw;
                st.own_slot = own_slot.cast();
                let qcx_r = PgRef::from_raw(qcx.cast());
                if let Some(qcx_r) = qcx_r {
                    pipe_batch_init(&mut st.obatch, qcx_r, PgRef::from_raw(odesc.cast()))?;
                    pipe_batch_init(&mut st.ibatch, qcx_r, PgRef::from_raw(idesc.cast()))?;
                }
                if let (Some(er), Some(opr), Some(ipr)) =
                    (PgRef::from_raw(a.cast()), PgRef::from_raw(ops.cast()), PgRef::from_raw(ips.cast()))
                {
                    batch_puller_init(&mut st.opuller, er, opr, qcx_r)?;
                    batch_puller_init(&mut st.ipuller, er, ipr, qcx_r)?;
                    if let Some(raw_r) = PgRef::from_raw(raw.cast()) {
                        crate::plan::join::batch_pipe::register_batches(
                            er,
                            node_r,
                            c"SiftHashJoin",
                            crate::plan::join::batch_pipe::Producer::Join,
                            raw_r,
                        )?;
                    }
                }
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Next => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                let mut pair = CSiftJoinPair::default();
                if !join_next_pair(st, &mut pair)? {
                    return Ok(ScanOutput::Done);
                }
                if let Some(sr) = PgRef::from_raw(cs[0].cast()) {
                    project_pair_to_slot(st, &pair, sr)?;
                }
                Ok({ PgRef::from_raw(cs[0]) }.into())
            }
            JoinScanStep::End => {
                let estate = join_host::structs::tail::plan_state(PgRef::from_raw(node.cast()))?.2.as_ptr().cast();
                sift_batch_unregister(PgRef::from_raw(estate), Some(node_r));
                cscan_end_owned::<AggJoinState, _>(node_r, |_, st| {
                    if !st.gj.is_null() {
                        join_host::ext::sift_gjoin_free(PgRef::from_raw(st.gj.cast()));
                        st.gj = ptr::null_mut();
                    }
                    if !st.cx.is_null() {
                        mcxt_delete(PgRef::from_raw(st.cx))?;
                        st.cx = ptr::null_mut();
                        st.probe_cx = ptr::null_mut();
                    }
                    batch_puller_free(&mut st.opuller);
                    batch_puller_free(&mut st.ipuller);
                    pipe_batch_free(&mut st.obatch)?;
                    pipe_batch_free(&mut st.ibatch)?;
                    batch_emitter_free(&mut st.emitter)?;
                    for &sl in &[st.oslot, st.islot, st.vslot[0], st.vslot[1]] {
                        host_pg::drop_slot(sl)?;
                    }
                    host_pg::end_node(st.ops)?;
                    host_pg::end_node(st.ips)?;
                    Ok({ PgRef::from_raw(st.own_slot) })
                })
            }
            JoinScanStep::Rescan => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                join_reset(&mut *cs[2].cast::<AggJoinState>())?;
                crate::plan::host::inlines::sift_cscan_rescan(PgRef::from_raw(node))?;
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Explain => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &*cs[2].cast::<AggJoinState>();
                join_host::explain_text(b_r, c"Join Type", {
                    PgRef::from_raw((join_type_cstr(st.jtype).as_ptr()).cast())
                })?;
                if st.drv.started || st.par_stats_saved || !st.par_dsm.is_null() {
                    let mut gs = CSiftGraceStats::default();
                    if !st.par_dsm.is_null() && !crate::plan::host::inlines::is_parallel_worker()? {
                        join_host::ext::sift_jpar_read_stats(PgRef::from_raw(st.par_dsm), &mut gs);
                    } else if st.par_stats_saved {
                        gs = st.stats;
                    } else if !st.gj.is_null() {
                        gs = *join_host::ext::sift_rs_gjoin_stats(
                            &*(*st.gj.cast::<join_host::ext::CSiftGraceJoin>()).rs,
                        );
                    } else {
                        gs = st.stats;
                    }
                    for (lbl, val) in [
                        (c"Build Rows", gs.build_rows),
                        (c"Probe Rows", gs.probe_rows),
                        (c"Hash Partitions", u64::from(gs.partitions)),
                    ] {
                        sift_pg_base::pg::pg_try_call(|| {
                            join_host::ext::sift_agg_explain_count(b.cast(), lbl.as_ptr().cast_mut(), val as i64)
                        })?;
                    }
                    join_host::explain_unsigned(b_r, c"Spill Bytes", c"bytes", gs.spilled_bytes)?;
                    join_host::explain_unsigned(b_r, c"Peak Memory", c"bytes", gs.peak_bytes)?;
                }
                Ok(ScanOutput::Done)
            }
            JoinScanStep::EstimateParallel => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let est = (&*cs[2].cast::<AggJoinState>()).est_build_bytes;
                Ok(ScanOutput::ParallelBytes(join_host::ext::sift_jpar_dsm_estimate(est, flags)))
            }
            JoinScanStep::InitParallel => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                join_host::ext::sift_jpar_dsm_init(PgRef::from_raw(b), st.est_build_bytes, flags);
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(ScanOutput::Done)
            }
            JoinScanStep::ReinitParallel => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                join_host::ext::sift_jpar_dsm_reinit(PgRef::from_raw(b));
                st.par_dsm = b;
                st.par_stats_saved = false;
                Ok(ScanOutput::Done)
            }
            JoinScanStep::AttachWorker => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                st.par_dsm = join_host::ext::sift_jpar_worker_attach(PgRef::from_raw(b)).as_ptr();
                Ok(ScanOutput::Done)
            }
            JoinScanStep::Shutdown => {
                let cs = join_host::structs::tail::update_state(planner_node(&node.cast()), None, 0)?;
                let st = &mut *cs[2].cast::<AggJoinState>();
                if st.par_dsm.is_null() {
                    return Ok(ScanOutput::Done);
                }
                if !st.gj.is_null() && !st.drv.probed {
                    st.stats =
                        *join_host::ext::sift_rs_gjoin_stats(&*(*st.gj.cast::<join_host::ext::CSiftGraceJoin>()).rs);
                    join_host::ext::sift_jpar_record_stats(PgRef::from_raw(st.par_dsm), &st.stats, st.is_builder);
                }
                if !crate::plan::host::inlines::is_parallel_worker()? {
                    join_host::ext::sift_jpar_finish_stats(PgRef::from_raw(st.par_dsm), &mut st.stats);
                    st.par_stats_saved = true;
                }
                st.par_dsm = ptr::null_mut();
                Ok(ScanOutput::Done)
            }
        }
    }
}
