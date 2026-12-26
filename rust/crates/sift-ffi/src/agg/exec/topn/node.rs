//! Top-N CustomScan executor (`sift_rs_pwt_topn_*`, `sift_agg_topn_explain_fetches`)
//! (replaces Part 1 of `src/host_pg/agg_exec_topn_node.c`).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::HostMemCtx;
use sift_host::SiftError;

use crate::agg::exec::consts::INT8OID;
use crate::agg::exec::unnest::tail::{
    sift_rs_topn_partition_payload, sift_rs_topn_tournament_rows,
};
use crate::agg::exec::win::partsort::{CSiftAggBatch, CSiftAggSource};
use crate::agg_plan_ffi::tourn_ffi::sift_tourn_fits;
use crate::r3_apc_ffi::bsort::{sift_bsort_end, sift_bsort_set_bound};
use crate::r3_core_ffi::progress_ops::{sift_progress_finish, sift_progress_value};

use crate::agg::exec::abi::{
    par::SIFT_TOURN_MAX_KEYS,
    win_topn::{
        CSiftAggGpu, CSiftAggInput, CSiftAggTopNDevice, CSiftAggTopNSource, CSiftAggTopNSpec,
        CSiftTopNWinBatch, CSiftTournSpec,
    },
};
use crate::agg::exec::topn::batch::{
    sift_agg_topn_table_open, sift_topn_win_batch_end, sift_topn_win_batch_init,
    sift_topn_win_batch_reset,
};
use crate::agg::exec::topn::plan::{
    sift_agg_topn_count_value, sift_agg_topn_leading_key_ordered, sift_agg_topn_tournament_keys_ok,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::exec::{
        abi::pg_leaves::{
            CreateExprContext, CreateTemplateTupleDesc, ExecDropSingleTupleTableSlot, ExecInitExpr,
            FreeExprContext, FunctionCall2Coll, MakeSingleTupleTableSlot, TTSOpsMinimalTuple,
            TTSOpsVirtual, TupleDescInitEntry, TupleDescInitEntryCollation, c_try,
            check_interrupts, fast, fmgr_info, get_equality_op_for_ordering_op, get_opcode,
            invariant_check, mcxt_switch, node_fields, p_u64, pg_op, plan_op, pull_var_clause,
            pwt_pg_entry, sift_agg_offset_value, sift_tupdesc_finalize, table_open, u64_p,
        },
        gpu::query_api::{sift_agg_gpu_end, sift_agg_gpu_topn},
        topn::tourn::{
            sift_tourn_create, sift_tourn_finish, sift_tourn_free, sift_tourn_rewind,
            sift_tourn_run,
        },
    },
    agg_core::plan::bsort_cursor::{
        sift_bsort_begin_tuple, sift_bsort_finish, sift_bsort_get_slot, sift_bsort_put_slot,
        sift_bsort_skip,
    },
    ile::{
        keys_src::{sift_agg_source_close, sift_agg_source_enter, sift_agg_source_open},
        util::sift_agg_rel_open,
    },
    pg::externs::{table_close, work_mem},
    r3_apv_ffi::vexpr_plan_ffi::sift_agg_vexpr_quals,
    sys::crt::host::{runtime_ext::sift_mem_allocset_create, store_host::sift_store_order_ops},
};

pub(crate) use crate::abi::consts::SIFT_XI_KEEP;
pub(crate) use crate::agg::exec::consts::FMGR_INFO_SIZE;

unsafe fn tournament_rows(
    params: *mut c_void,
    spec: *const CSiftAggTopNSpec,
    rows: *mut u64,
) -> bool {
    let mut limit = 0i64;
    let mut offset = 0i64;
    // SAFETY: reads limit/offset values and checks tournament budget fit.
    unsafe {
        if !sift_agg_topn_count_value(params, (*spec).limit, &raw mut limit) {
            return false;
        }
        let _ = sift_agg_topn_count_value(params, (*spec).offset, &raw mut offset);
        sift_rs_topn_tournament_rows(limit, offset, rows)
            && sift_tourn_fits(*rows, (work_mem as u64) * 1024 / 4)
    }
}

unsafe fn topn_tournament(
    cxt: *mut HostMemCtx,
    spec: *const CSiftAggTopNSpec,
    src: *mut CSiftAggTopNSource,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: creates, seeds, runs, and finishes `SiftTournament`.
    unsafe {
        let ts = CSiftTournSpec {
            nkeys: (*spec).nkeys as u8,
            keys: (*spec).order,
            _pad0: [0; 7],
            offset: 0,
            limit: (*spec).rows,
            with_ties: (*spec).with_ties,
            _pad1: [0; 7],
        };
        let bgt = (work_mem as u64) * 1024 / 4;
        let t =
            c_try(|| sift_tourn_create(cxt.cast(), (&raw const ts).cast(), bgt, ptr::null_mut()))?;
        if (*spec).rows != 0 {
            let seed_fn = (*src).seed.unwrap_or_else(|| unreachable!());
            let s = (*src).src;
            let ops = &raw const (*src).ops;
            c_try(|| {
                seed_fn(s, t.cast());
                sift_tourn_run(t, ops.cast(), s);
            })?;
        }
        c_try(|| sift_tourn_finish(t))?;
        Ok(t.cast())
    }
}

pub(crate) struct TopNState {
    pub(crate) node: *mut c_void,
    pub(crate) spec: *mut CSiftAggTopNSpec,
    pub(crate) attnos: Vec<i16>,
    pub(crate) quals: *mut c_void,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) src: CSiftAggTopNSource,
    pub(crate) tourn: *mut c_void,
    pub(crate) win_batch: CSiftTopNWinBatch,
    pub(crate) resources: *mut c_void,
    pub(crate) sort_src: *mut CSiftAggSource,
    pub(crate) sort_in: *mut c_void,
    pub(crate) payload: Vec<i16>,
    pub(crate) npayload: usize,
    pub(crate) payload_pos: Vec<i32>,
    pub(crate) payload_values: Vec<u64>,
    pub(crate) payload_nulls: Vec<bool>,
    pub(crate) skip: i64,
    pub(crate) offset: *mut c_void,
    pub(crate) gpu: CSiftAggGpu,
    pub(crate) ran: bool,
    pub(crate) sort: *mut c_void,
    pub(crate) sorted: *mut c_void,
    pub(crate) ties_at: i64,
    pub(crate) given: i64,
    pub(crate) last: *mut c_void,
    pub(crate) row: *mut c_void,
    pub(crate) row_att: Vec<i16>,
    pub(crate) key_from: [i32; SIFT_TOURN_MAX_KEYS],
    pub(crate) key_state: [*mut c_void; SIFT_TOURN_MAX_KEYS],
    pub(crate) keycx: *mut c_void,
    pub(crate) keycol: Vec<i32>,
    pub(crate) eq: [[u8; FMGR_INFO_SIZE]; SIFT_TOURN_MAX_KEYS],
}

pub(crate) unsafe fn topn_release(st: &mut TopNState) -> Result<(), SiftError> {
    // SAFETY: releases tournament, win_batch, blocksort, slots, GPU, source, and context.
    unsafe {
        if !st.tourn.is_null() {
            let t = st.tourn;
            st.tourn = ptr::null_mut();
            c_try(|| sift_tourn_free(t.cast()))?;
        }
        c_try(|| sift_topn_win_batch_end(&raw mut st.win_batch))?;
        if !st.keycx.is_null() {
            let kc = st.keycx;
            st.keycx = ptr::null_mut();
            c_try(|| FreeExprContext(kc, true))?;
        }
        if !st.sort.is_null() {
            sift_bsort_end(st.sort.cast());
            c_try(|| {
                ExecDropSingleTupleTableSlot(st.sort_in);
                ExecDropSingleTupleTableSlot(st.sorted);
                ExecDropSingleTupleTableSlot(st.last);
                ExecDropSingleTupleTableSlot(st.row);
            })?;
            let ss = st.sort_src;
            let close_fn = (*ss).close.unwrap_or_else(|| unreachable!());
            c_try(|| close_fn(ss))?;
        } else if !st.row.is_null() {
            let r = st.row;
            c_try(|| ExecDropSingleTupleTableSlot(r))?;
        }
        st.last = ptr::null_mut();
        st.row = ptr::null_mut();
        st.sort = ptr::null_mut();
        st.sorted = ptr::null_mut();
        c_try(|| sift_agg_gpu_end(&raw mut st.gpu))?;
        st.gpu = CSiftAggGpu {
            run: ptr::null_mut(),
            skip: ptr::null_mut(),
            nskip: 0,
            cpu_rows: ptr::null(),
        };
        if let Some(close_fn) = st.src.close {
            let s = st.src.src;
            c_try(|| close_fn(s))?;
        }
        if !st.cx.is_null() {
            let cx = st.cx;
            st.cx = ptr::null_mut();
            c_try(|| MemoryContextDelete(cx.cast()))?;
        }
        st.resources = ptr::null_mut();
        st.src = core::mem::zeroed();
        st.ran = false;
        st.npayload = 0;
        Ok(())
    }
}

struct RowVarsCtx {
    row_att: Vec<i16>,
    typ: Vec<u32>,
    tmod: Vec<i32>,
    coll: Vec<u32>,
}

unsafe extern "C" fn row_place_cb(ctx: *mut c_void, v: *const c_void) -> c_int {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let rv = &mut *ctx.cast::<RowVarsCtx>();
            let vf = node_fields(0, v)?;
            let vatt = vf[1] as i64 as i16;
            if let Some(pos) = rv.row_att.iter().position(|&a| a == vatt) {
                return Ok(pos as i32);
            }
            let idx = rv.row_att.len() as i32;
            rv.row_att.push(vatt);
            rv.typ.push(vf[3] as u32);
            rv.tmod.push(vf[4] as i64 as i32);
            rv.coll.push(vf[5] as u32);
            Ok(idx)
        })
    }
}

unsafe fn key_row_init(
    st: &mut TopNState,
    estate: *mut c_void,
    inp: *const CSiftAggInput,
    key_att: &mut [i16; SIFT_TOURN_MAX_KEYS],
) -> Result<(), SiftError> {
    // SAFETY: builds TupleDesc + ExprState for sort-path expression keys.
    unsafe {
        let spec = &*st.spec;
        let mut rv = RowVarsCtx {
            row_att: Vec::new(),
            typ: Vec::new(),
            tmod: Vec::new(),
            coll: Vec::new(),
        };
        for k in 0..(spec.nkeys as usize) {
            key_att[k] = if !spec.keyexpr[k].is_null() {
                0
            } else {
                crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_attno(
                    inp.cast(),
                    i32::from(spec.key[k].attno),
                ) as i16
            };
            if key_att[k] == 0 {
                continue;
            }
            st.key_from[k] = rv.row_att.len() as i32;
            rv.typ.push(spec.key[k].typid);
            rv.tmod.push(-1);
            rv.coll.push(spec.collation[k]);
            rv.row_att.push(key_att[k]);
        }
        for k in 0..(spec.nkeys as usize) {
            if spec.keyexpr[k].is_null() {
                st.key_state[k] = ptr::null_mut();
            } else {
                let mut_e: *mut c_void = u64_p(
                    plan_op(
                        11,
                        &[
                            2,
                            p_u64(spec.keyexpr[k]),
                            row_place_cb as *const () as usize as u64,
                            p_u64(&raw mut rv),
                        ],
                    )?[0],
                );
                st.key_state[k] = c_try(|| ExecInitExpr(mut_e, ptr::null_mut()))?;
            }
        }
        let nrow = rv.row_att.len();
        let td = c_try(|| CreateTemplateTupleDesc(nrow as i32))?;
        for i in 0..nrow {
            let att = (i + 1) as i16;
            let ty = rv.typ[i];
            let tm = rv.tmod[i];
            let co = rv.coll[i];
            c_try(|| {
                TupleDescInitEntry(td, att, ptr::null(), ty, tm, 0);
                TupleDescInitEntryCollation(td, att, co);
            })?;
        }
        c_try(|| sift_tupdesc_finalize(td))?;
        st.row_att = rv.row_att;
        st.row = c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsVirtual))?;
        st.keycx = c_try(|| CreateExprContext(estate))?;
        let _ = plan_op(11, &[1, p_u64(st.keycx), p_u64(st.row)])?;
        let _ = pull_var_clause;
        Ok(())
    }
}

unsafe fn row_keys(st: &mut TopNState, tag: u64, input: *mut c_void) -> Result<bool, SiftError> {
    // SAFETY: fetches row columns and evaluates any expression sort keys.
    unsafe {
        let row = st.row;
        fast(6, p_u64(row), 0, 0);
        let mut rsf = [0u64; 4];
        fast(17, p_u64(row), p_u64(rsf.as_mut_ptr()), 0);
        let rvals: *mut u64 = u64_p(rsf[0]);
        let rnulls: *mut bool = u64_p(rsf[1]);
        let fetch_fn = (*st.sort_src).fetch.unwrap_or_else(|| unreachable!());
        let ss = st.sort_src;
        let ra = st.row_att.as_ptr();
        let nr = st.row_att.len() as i32;
        if !c_try(|| fetch_fn(ss, tag, ra, nr, rvals, rnulls))? {
            return Ok(false);
        }
        fast(6, p_u64(row), 1, 0);
        let _ = plan_op(11, &[0, p_u64(st.keycx)])?;
        let mut isf = [0u64; 4];
        fast(17, p_u64(input), p_u64(isf.as_mut_ptr()), 0);
        let ivals: *mut u64 = u64_p(isf[0]);
        let inulls: *mut bool = u64_p(isf[1]);
        let nkeys = (*st.spec).nkeys as usize;
        for k in 0..nkeys {
            if st.key_state[k].is_null() {
                let from = st.key_from[k] as usize;
                *ivals.add(k) = *rvals.add(from);
                *inulls.add(k) = *rnulls.add(from);
            } else {
                let ev = plan_op(10, &[p_u64(st.key_state[k]), p_u64(st.keycx)])?;
                *ivals.add(k) = ev[0];
                *inulls.add(k) = ev[1] != 0;
            }
        }
        Ok(true)
    }
}

unsafe fn topn_sort_rows(
    st: &mut TopNState,
    estate: *mut c_void,
    inp: *const CSiftAggInput,
    quals: *const c_void,
) -> Result<(), SiftError> {
    // SAFETY: falls back to `SiftBlockSort` when tournament cannot handle keys/rows.
    unsafe {
        let mut csf = [0u64; 9];
        fast(18, p_u64(st.node), p_u64(csf.as_mut_ptr()), 0);
        let params: *mut c_void = u64_p(csf[7]);
        let spec = &*st.spec;
        let old = mcxt_switch(st.cx);
        let setup_res = (|| -> Result<(), SiftError> {
            st.sort_src = c_try(|| sift_agg_rel_open(estate, inp.cast(), quals, false))?.cast();
            let nattrs = st.attnos.len();
            st.payload = vec![0i16; nattrs];
            st.payload_pos = vec![0i32; nattrs];
            st.payload_values = vec![0u64; nattrs];
            st.payload_nulls = vec![false; nattrs];
            st.keycol = vec![0i32; nattrs];
            let mut key_att = [0i16; SIFT_TOURN_MAX_KEYS];
            key_row_init(st, estate, inp, &mut key_att)?;
            let mut keys = [0i16; SIFT_TOURN_MAX_KEYS];
            let mut nf = [false; SIFT_TOURN_MAX_KEYS];
            for k in 0..(spec.nkeys as usize) {
                keys[k] = (k + 1) as i16;
                nf[k] = spec.order[k].nulls_first;
                let sop = spec.sortop[k];
                let eqp = st.eq[k].as_mut_ptr().cast::<c_void>();
                c_try(|| {
                    let eq_op = get_equality_op_for_ordering_op(sop, ptr::null_mut());
                    fmgr_info(get_opcode(eq_op), eqp);
                })?;
            }
            st.npayload = sift_rs_topn_partition_payload(
                st.attnos.as_ptr(),
                nattrs as i32,
                key_att.as_ptr(),
                spec.nkeys,
                st.keycol.as_mut_ptr(),
                st.payload.as_mut_ptr(),
                st.payload_pos.as_mut_ptr(),
            ) as usize;
            let td = c_try(|| CreateTemplateTupleDesc(spec.nkeys + i32::from(st.npayload > 0)))?;
            for k in 0..(spec.nkeys as usize) {
                let att = keys[k];
                let ty = spec.key[k].typid;
                c_try(|| TupleDescInitEntry(td, att, ptr::null(), ty, -1, 0))?;
            }
            if st.npayload > 0 {
                c_try(|| {
                    TupleDescInitEntry(td, (spec.nkeys + 1) as i16, ptr::null(), INT8OID, -1, 0)
                })?;
            }
            c_try(|| sift_tupdesc_finalize(td))?;
            let cx = st.cx;
            let nkeys = spec.nkeys;
            let wm = (work_mem as u64) * 1024;
            st.sort = c_try(|| {
                sift_bsort_begin_tuple(
                    cx.cast(),
                    td,
                    nkeys,
                    keys.as_ptr(),
                    spec.sortop.as_ptr(),
                    spec.collation.as_ptr(),
                    nf.as_ptr(),
                    wm,
                    -1,
                    false,
                )
            })?
            .cast();
            st.sort_in = c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsVirtual))?;
            st.sorted = c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsMinimalTuple))?;
            st.last = c_try(|| MakeSingleTupleTableSlot(td, &raw const TTSOpsMinimalTuple))?;
            Ok(())
        })();
        mcxt_switch(old);
        setup_res?;
        let mut limit = 0i64;
        let mut offset = 0i64;
        let _ = sift_agg_topn_count_value(params, spec.offset, &raw mut offset);
        st.ties_at = -1;
        if sift_agg_topn_count_value(params, spec.limit, &raw mut limit)
            && let Some(bound) = limit.checked_add(offset)
        {
            if spec.with_ties {
                st.ties_at = if limit == 0 { 0 } else { bound };
            } else if (0..=i64::from(i32::MAX)).contains(&bound) {
                sift_bsort_set_bound(st.sort.cast(), bound);
            }
        }
        let mut b: CSiftAggBatch = core::mem::zeroed();
        let next_fn = (*st.sort_src).next.unwrap_or_else(|| unreachable!());
        let ss = st.sort_src;
        let mut isf = [0u64; 4];
        fast(17, p_u64(st.sort_in), p_u64(isf.as_mut_ptr()), 0);
        let ivals: *mut u64 = u64_p(isf[0]);
        let inulls: *mut bool = u64_p(isf[1]);
        while c_try(|| next_fn(ss, &raw mut b))? {
            check_interrupts()?;
            let nwords = (usize::from(b.n)).div_ceil(64);
            for w in 0..nwords {
                let mut bits = if !b.mask.is_null() {
                    *b.mask.add(w)
                } else {
                    u64::MAX
                };
                while bits != 0 {
                    let r = w * 64 + (bits.trailing_zeros() as usize);
                    bits &= bits - 1;
                    if r >= usize::from(b.n) {
                        break;
                    }
                    let input = st.sort_in;
                    fast(6, p_u64(input), 0, 0);
                    let tag = *b.tag.add(r);
                    if !row_keys(st, tag, input)? {
                        continue;
                    }
                    if st.npayload > 0 {
                        *ivals.add(spec.nkeys as usize) = tag;
                        *inulls.add(spec.nkeys as usize) = false;
                    }
                    fast(6, p_u64(input), 1, 0);
                    let srt = st.sort;
                    c_try(|| sift_bsort_put_slot(srt.cast(), input))?;
                }
            }
        }
        let srt = st.sort;
        c_try(|| sift_bsort_finish(srt.cast()))
    }
}

unsafe fn topn_tie(st: &mut TopNState) -> Result<bool, SiftError> {
    // SAFETY: compares all sort keys between `st.last` and `st.sorted`.
    unsafe {
        let spec = &*st.spec;
        for k in 0..(spec.nkeys as usize) {
            let att = (k + 1) as u64;
            let ga = pg_op(6, &[2, p_u64(st.last), att])?;
            let gb = pg_op(6, &[2, p_u64(st.sorted), att])?;
            let na = ga[1] != 0;
            let nb = gb[1] != 0;
            if na != nb {
                return Ok(false);
            }
            if !na {
                let eqp = st.eq[k].as_mut_ptr().cast::<c_void>();
                let coll = spec.collation[k];
                let eq = c_try(|| FunctionCall2Coll(eqp, coll, ga[0], gb[0]))?;
                if (eq & 0xff) == 0 {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

pub(crate) unsafe fn topn_sorted_next(
    st: &mut TopNState,
    slot: *mut c_void,
) -> Result<*mut c_void, SiftError> {
    // SAFETY: reads next tuple from `st.sort` handling WITH TIES and payload fetch.
    unsafe {
        let nkeys = (*st.spec).nkeys as usize;
        if st.ties_at == 0
            || !c_try(|| sift_bsort_get_slot(st.sort.cast(), true, st.sorted))?
            || (st.ties_at >= 0 && st.given >= st.ties_at && !topn_tie(st)?)
        {
            return Ok(ptr::null_mut());
        }
        st.given += 1;
        if st.given == st.ties_at {
            let _ = pg_op(6, &[0, p_u64(st.last), p_u64(st.sorted)])?;
        }
        let mut tsf = [0u64; 4];
        fast(17, p_u64(slot), p_u64(tsf.as_mut_ptr()), 0);
        let vals: *mut u64 = u64_p(tsf[0]);
        let nulls: *mut bool = u64_p(tsf[1]);
        if st.npayload > 0 {
            let tg = pg_op(6, &[2, p_u64(st.sorted), (nkeys + 1) as u64])?;
            let tag = tg[0];
            let ss = st.sort_src;
            let fetch_fn = (*ss).fetch.unwrap_or_else(|| unreachable!());
            let fetched = c_try(|| {
                fetch_fn(
                    ss,
                    tag,
                    st.payload.as_ptr(),
                    st.npayload as i32,
                    st.payload_values.as_mut_ptr(),
                    st.payload_nulls.as_mut_ptr(),
                )
            })?;
            invariant_check(fetched, "a row of the Top-N sort could not be fetched")?;
            for i in 0..st.npayload {
                let pos = st.payload_pos[i] as usize;
                *vals.add(pos) = st.payload_values[i];
                *nulls.add(pos) = st.payload_nulls[i];
            }
        }
        for i in 0..st.attnos.len() {
            if (st.keycol[i] as usize) <= nkeys {
                let g = pg_op(6, &[2, p_u64(st.sorted), st.keycol[i] as u64])?;
                *vals.add(i) = g[0];
                *nulls.add(i) = g[1] != 0;
            }
        }
        fast(6, p_u64(slot), 1, 0);
        Ok(slot)
    }
}

unsafe fn topn_device(
    st: &mut TopNState,
    snap: *mut c_void,
    index: *mut c_void,
    inp: *mut CSiftAggInput,
) -> Result<(), SiftError> {
    // SAFETY: checks optional GPU acceleration for 1-key Top-N.
    unsafe {
        let spec = &*st.spec;
        if spec.is_table || spec.with_ties || st.src.device.is_none() || spec.nkeys != 1 {
            return Ok(());
        }
        let mut rinfo = [0u64; 4];
        fast(21, p_u64(index), p_u64(rinfo.as_mut_ptr()), 0);
        let heap = c_try(|| table_open(rinfo[0] as u32, 1))?;
        let mut dev = CSiftAggTopNDevice {
            cand: ptr::null(),
            ncand: 0,
            skip: ptr::null(),
            nskip: 0,
        };
        let ordered = sift_agg_topn_leading_key_ordered(st.spec);
        let taken = c_try(|| {
            sift_agg_gpu_topn(
                st.spec.cast(),
                inp,
                st.quals,
                heap,
                index,
                snap,
                ordered,
                st.cx,
                &raw mut st.gpu,
                &raw mut dev,
            )
        });
        let _ = c_try(|| table_close(heap, 0));
        if taken? {
            let dev_fn = st.src.device.unwrap_or_else(|| unreachable!());
            let s = st.src.src;
            c_try(|| dev_fn(s, &raw const dev))?;
        }
        Ok(())
    }
}

pub(crate) unsafe fn topn_rewind(st: &mut TopNState) -> Result<(), SiftError> {
    // SAFETY: rewinds blocksort or tournament + win_batch past `st.skip`.
    unsafe {
        st.given = st.skip;
        if !st.sort.is_null() {
            let srt = st.sort;
            let sk = st.skip;
            let _ = c_try(|| sift_bsort_skip(srt.cast(), sk))?;
            Ok(())
        } else {
            c_try(|| {
                sift_topn_win_batch_reset(&raw mut st.win_batch);
                sift_tourn_rewind(st.tourn.cast(), st.skip as u64);
            })
        }
    }
}

pub(crate) unsafe fn topn_run(st: &mut TopNState, estate: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: opens source, runs tournament or blocksort fallback, and prepares emission.
    unsafe {
        fast(5, 16, 0, 0);
        let mut csf = [0u64; 9];
        fast(18, p_u64(st.node), p_u64(csf.as_mut_ptr()), 0);
        let ec: *mut c_void = u64_p(csf[3]);
        let qcx: *mut HostMemCtx = u64_p(csf[5]);
        let snap: *mut c_void = u64_p(csf[6]);
        let params: *mut c_void = u64_p(csf[7]);
        let instr = csf[8] != 0;
        let spec = st.spec;
        let mut inp: CSiftAggInput = core::mem::zeroed();
        let source = c_try(|| {
            sift_agg_source_open((*spec).indexoid, (*spec).is_table, 1, (&raw mut inp).cast())
        })?;
        let order = if (*spec).is_table {
            ptr::null()
        } else {
            sift_store_order_ops((*spec).indexoid, false)
                .cast::<crate::agg::exec::abi::win_topn::CSiftOrderOps>()
        };
        st.skip = c_try(|| sift_agg_offset_value(st.offset, ec))?;
        (*spec).skip = st.skip as u64;
        c_try(|| sift_agg_source_enter(source, (*spec).is_table, snap))?;
        st.cx = c_try(|| sift_mem_allocset_create(qcx.cast(), c"sift agg topn".as_ptr()))?.cast();
        crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_bind((&raw mut inp).cast(), estate);
        let mut quals_buf = vec![0u8; 41616];
        let compiled = c_try(|| {
            sift_agg_vexpr_quals(
                st.cx,
                st.quals,
                (*spec).rti,
                params,
                &raw mut inp,
                quals_buf.as_mut_ptr().cast(),
            )
        })?;
        invariant_check(
            compiled,
            &format!(
                "the quals of the Top-N scan of relation {} are not compiled",
                (*spec).indexoid
            ),
        )?;
        st.ran = true;
        let topn_open_fn = if !sift_agg_topn_tournament_keys_ok(spec) {
            None
        } else if (*spec).is_table {
            Some(sift_agg_topn_table_open as _)
        } else if !order.is_null() {
            (*order).topn_open
        } else {
            None
        };
        let qptr = if st.quals.is_null() {
            ptr::null()
        } else {
            quals_buf.as_ptr().cast::<c_void>()
        };
        let opened = if let Some(open_fn) = topn_open_fn {
            tournament_rows(params, spec, &raw mut (*spec).rows)
                && c_try(|| {
                    open_fn(
                        estate,
                        spec,
                        &raw const inp,
                        qptr,
                        st.quals,
                        &raw mut st.src,
                    )
                })?
        } else {
            false
        };
        if !opened {
            c_try(|| sift_agg_source_close(source, (*spec).is_table, 0))?;
            topn_sort_rows(st, estate, &raw const inp, qptr)?;
            return topn_rewind(st);
        }
        topn_device(st, snap, source, &raw mut inp)?;
        let report = st.src.unsorted_f2 && st.gpu.run.is_null();
        if report {
            let _ = pg_op(12, &[p_u64(source), (*spec).rows])?;
        }
        c_try(|| sift_agg_source_close(source, (*spec).is_table, 0))?;
        st.tourn = topn_tournament(st.cx, spec, &raw mut st.src)?;
        c_try(|| sift_topn_win_batch_init(&raw mut st.win_batch, st.cx))?;
        if report {
            let ft_res = fast(5, 17, 0, 0) as i32;
            sift_progress_value(ft_res, 0);
            st.resources =
                sift_progress_finish(if instr { st.cx.cast() } else { ptr::null_mut() }).cast();
        }
        st.skip -= st.src.skipped as i64;
        topn_rewind(st)
    }
}
