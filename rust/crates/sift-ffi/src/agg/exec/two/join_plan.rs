//! Rust dimension-join folding, EXPLAIN aggregation, cohort partitioning, and
//! pair-rollup validation for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_join.c`, 781 LOC).

use core::ffi::{c_int, c_void};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::abi::spec::{CSiftAggExplainStats, CSiftAggScanStats, CSiftAggSpec};
use crate::agg::exec::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::agg::exec::two::abi::{
    CTwoStateTail, SIFT_AGG_XELEM_COLS, TWO_DIM_ANTI, TWO_DIM_INNER, TWO_DIM_LEFT, TWO_DIM_SEMI,
    TWO_DIM_SPINE_LEFT, pg_bms_is_member, pg_exec_proc_node, pg_hash_next, pg_hash_probe_each,
    pg_list_len, pg_list_nth, state_tail, two_call,
};
use crate::agg::exec::two::fold::{TwoFold, sift_two_fold_cells};
use crate::agg::exec::two::hash::{
    CTwoHash, sift_two_hash_close, sift_two_hash_left, sift_two_hash_spilled,
    sift_two_hash_unmatched,
};
use crate::agg::exec::two::join::{
    CExplainRouteKey, sift_rs_two_dedup_routes, sift_rs_two_fmt_io_mem,
    sift_rs_two_pair_elem_check, sift_rs_two_partition_arm_cohorts,
};
use crate::agg::exec::two::plan_bridges::{
    sift_rs_two_accum_arm_stats, sift_rs_two_add_group_stats, sift_rs_two_explain_has_stats,
    sift_rs_two_star_dims_compat, sift_two_xdim_keys_match,
};
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_arms_scan_meta_compat, sift_rs_two_pair_rollup_agg_ok,
    sift_rs_two_pair_rollup_meta_ok,
};
use crate::tgv_host::{
    CTgvIo, TWO_OP_EXEC, TWO_OP_EXPLAIN, TWO_OP_EXTPLAN, TWO_OP_STATE_CSS, explain_group,
    explain_int, explain_text, tgv_pg_rs_call,
};

pub(crate) unsafe fn two_fold_pair(
    st_ptr: *mut c_void,
    fold: *mut TwoFold,
    cell: *mut c_void,
    sp: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    if !st.post.is_null() {
        let mut io = CTgvIo::default();
        io.i[0] = 0; // ResetExprContext(post_cx) + ExecQual(post, post_cx)
        io.p[0] = st.post;
        io.p[1] = st.post_cx;
        io.p[2] = cell;
        io.p[3] = sp;
        unsafe { two_call(TWO_OP_EXEC, &mut io, eb) }?;
        if !io.b[0] {
            return Ok(());
        }
    }
    let mut fio = CTgvIo::default();
    fio.i[0] = 1; // sift_two_fold_cell(fold, cell, sp)
    fio.p[0] = fold.cast();
    fio.p[1] = cell;
    fio.p[2] = sp;
    unsafe { two_call(TWO_OP_EXEC, &mut fio, eb) }
}

struct TwoSpillEmit {
    st: *mut c_void,
    fold: *mut TwoFold,
    err_st: SiftStatus,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn fold_spilled_pair(arg: *mut c_void, cell: *mut c_void, sp: *mut c_void) {
    // SAFETY: `arg` points to stack-live `TwoSpillEmit`.
    let se = unsafe { &mut *arg.cast::<TwoSpillEmit>() };
    if se.err_st != SiftStatus::Ok {
        return;
    }
    if let Err(st) = unsafe { two_fold_pair(se.st, se.fold, cell, sp, se.eb) } {
        se.err_st = st;
    }
}

pub(crate) unsafe fn two_fold_unmatched(
    st_ptr: *mut c_void,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let arm0 = unsafe { pg_list_nth(st.arms, 0, eb) }?;
    let mut nio = CTgvIo::default();
    nio.i[0] = 2; // make virtual all-null slot for arm0
    nio.p[0] = arm0;
    unsafe { two_call(TWO_OP_EXEC, &mut nio, eb) }?;
    let none = nio.p[1];
    let mut res = Ok(());
    loop {
        let sp = unsafe { sift_two_hash_unmatched(hash) };
        if sp.is_null() {
            break;
        }
        if let Err(s) = unsafe { two_fold_pair(st_ptr, fold, none, sp, eb) } {
            res = Err(s);
            break;
        }
    }
    let mut dio = CTgvIo::default();
    dio.i[0] = 3; // ExecDropSingleTupleTableSlot(none)
    dio.p[0] = none;
    let _ = unsafe { two_call(TWO_OP_EXEC, &mut dio, ptr::null_mut()) };
    res
}

pub(crate) unsafe fn two_fold_hashed(
    st_ptr: *mut c_void,
    fold: *mut TwoFold,
    hash: *mut CTwoHash,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = unsafe { pg_list_len(st.arms, eb) }?;
    if unsafe { sift_two_hash_spilled(hash) } {
        let arm0 = if narms > 0 {
            unsafe { pg_list_nth(st.arms, 0, eb) }?
        } else {
            ptr::null_mut()
        };
        for i in 0..narms {
            let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
            while let Some(cell) = unsafe { pg_exec_proc_node(arm, eb) }? {
                let mut hio = CTgvIo::default();
                hio.i[0] = 5; // sift_two_hash_put_cell(hash, cell)
                hio.p[0] = hash.cast();
                hio.p[1] = cell;
                unsafe { two_call(TWO_OP_EXEC, &mut hio, eb) }?;
            }
        }
        let mut se = TwoSpillEmit {
            st: st_ptr,
            fold,
            err_st: SiftStatus::Ok,
            eb,
        };
        let mut jio = CTgvIo::default();
        jio.i[0] = 6; // sift_two_hash_join_spilled(hash, arm0_desc, cb, &se)
        jio.p[0] = hash.cast();
        jio.p[1] = arm0;
        jio.p[2] = fold_spilled_pair as *mut c_void;
        jio.p[3] = (&raw mut se).cast();
        unsafe { two_call(TWO_OP_EXEC, &mut jio, eb) }?;
        return if se.err_st == SiftStatus::Ok {
            Ok(())
        } else {
            Err(se.err_st)
        };
    }
    for i in 0..narms {
        let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
        while let Some(cell) = unsafe { pg_exec_proc_node(arm, eb) }? {
            unsafe {
                pg_hash_probe_each(hash, cell, eb, |sp| {
                    two_fold_pair(st_ptr, fold, cell, sp, eb)
                })
            }?;
        }
    }
    if unsafe { sift_two_hash_left(hash) } {
        unsafe { two_fold_unmatched(st_ptr, fold, hash, eb) }?;
    }
    Ok(())
}

unsafe fn store_dim(
    st: &CTwoStateTail,
    d: c_int,
    sp: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut io = CTgvIo::default();
    io.i[0] = 9; // store_dim into st->dim_slot at dim_off[d]..dim_ncols[d]
    io.p[0] = st.dim_slot;
    io.p[1] = sp;
    // SAFETY: `st.dim_off` and `st.dim_ncols` cover `d`.
    io.i[1] = unsafe { i64::from(*st.dim_off.add(d as usize)) };
    io.i[2] = unsafe { i64::from(*st.dim_ncols.add(d as usize)) };
    unsafe { two_call(TWO_OP_EXEC, &mut io, eb) }
}

unsafe fn probe_dims(
    st_ptr: *mut c_void,
    fold: *mut TwoFold,
    hashes: &[*mut CTwoHash],
    cell: *mut c_void,
    d: c_int,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    if d == st.ndims {
        return unsafe { two_fold_pair(st_ptr, fold, cell, st.dim_slot, eb) };
    }
    let kind = unsafe { *st.dim_kind.add(d as usize) };
    let mut pio = CTgvIo::default();
    pio.i[0] = 10; // set hash_cx->{outer,inner}tuple = dim_slot + sift_two_hash_probe(hashes[d], cell)
    pio.p[0] = st.hash_cx;
    pio.p[1] = st.dim_slot;
    pio.p[2] = hashes[d as usize].cast();
    pio.p[3] = cell;
    unsafe { two_call(TWO_OP_EXEC, &mut pio, eb) }?;
    let next_sp = |eb_inner: *mut SiftErrBuf| -> Result<*mut c_void, SiftStatus> {
        unsafe { pg_hash_next(hashes[d as usize], eb_inner) }
    };
    if kind == TWO_DIM_SEMI {
        let sp = next_sp(eb)?;
        if !sp.is_null() {
            unsafe { store_dim(st, d, sp, eb) }?;
            unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        return Ok(());
    }
    if kind == TWO_DIM_ANTI {
        if next_sp(eb)?.is_null() {
            unsafe { store_dim(st, d, ptr::null_mut(), eb) }?;
            unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
        }
        return Ok(());
    }
    let mut matched = false;
    loop {
        let sp = next_sp(eb)?;
        if sp.is_null() {
            break;
        }
        matched = true;
        unsafe { store_dim(st, d, sp, eb) }?;
        unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
    }
    if !matched && kind == TWO_DIM_LEFT {
        unsafe { store_dim(st, d, ptr::null_mut(), eb) }?;
        unsafe { probe_dims(st_ptr, fold, hashes, cell, d + 1, eb) }?;
    }
    Ok(())
}

pub(crate) unsafe fn two_fold_arms(
    st_ptr: *mut c_void,
    fold: *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = unsafe { pg_list_len(st.arms, eb) }?;
    if st.ndims == 0 {
        for i in 0..narms {
            let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
            while let Some(cell) = unsafe { pg_exec_proc_node(arm, eb) }? {
                unsafe { two_fold_pair(st_ptr, fold, cell, ptr::null_mut(), eb) }?;
            }
        }
        return Ok(());
    }
    let mut cio = CTgvIo::default();
    cio.i[0] = 0; // css.custom_ps, css.ss.ss_ScanTupleSlot->tts_tupleDescriptor
    cio.p[0] = st_ptr;
    unsafe { two_call(TWO_OP_STATE_CSS, &mut cio, eb) }?;
    let custom_ps = cio.p[1];
    let scan_desc = cio.p[2];
    let dk0 = unsafe { *st.dim_kind };
    if st.ndims == 1 && (dk0 == TWO_DIM_INNER || dk0 == TWO_DIM_SPINE_LEFT) {
        let mut hio = CTgvIo::default();
        hio.i[0] = 11; // sift_two_hash_new(dm, ps, hash_cx, gcx, allow_spill)
        hio.p[0] = unsafe { pg_list_nth(st.dims, 0, eb) }?;
        hio.p[1] = unsafe { pg_list_nth(custom_ps, 0, eb) }?;
        hio.p[2] = st.hash_cx;
        hio.p[3] = st.gcx.cast();
        hio.b[0] = true;
        unsafe { two_call(TWO_OP_EXEC, &mut hio, eb) }?;
        let hash = hio.p[4].cast::<CTwoHash>();
        let res = unsafe { two_fold_hashed(st_ptr, fold, hash, eb) };
        unsafe { sift_two_hash_close(hash) };
        return res;
    }
    let nd = st.ndims as usize;
    let mut hashes: Vec<*mut CTwoHash> = vec![ptr::null_mut(); nd];
    let mut none: *mut c_void = ptr::null_mut();
    let res = (|| -> Result<(), SiftStatus> {
        for (d, slot) in hashes.iter_mut().enumerate() {
            let mut hio = CTgvIo::default();
            hio.i[0] = 11;
            hio.p[0] = unsafe { pg_list_nth(st.dims, d as c_int, eb) }?;
            hio.p[1] = unsafe { pg_list_nth(custom_ps, d as c_int, eb) }?;
            hio.p[2] = st.hash_cx;
            hio.p[3] = st.gcx.cast();
            hio.b[0] = false;
            unsafe { two_call(TWO_OP_EXEC, &mut hio, eb) }?;
            *slot = hio.p[4].cast::<CTwoHash>();
        }
        for i in 0..narms {
            let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
            let disj = unsafe { pg_bms_is_member(i, st.disjoint_arms) };
            let afold = if disj {
                let mut fio = CTgvIo::default();
                fio.i[0] = 12; // sift_two_fold_new(spec, inputs, fold_cx, gcx, desc)
                fio.p[0] = st.spec.cast();
                fio.p[1] = st.inputs;
                fio.p[2] = st.fold_cx;
                fio.p[3] = st.gcx.cast();
                fio.p[4] = scan_desc;
                unsafe { two_call(TWO_OP_EXEC, &mut fio, eb) }?;
                fio.p[5].cast::<TwoFold>()
            } else {
                fold
            };
            let mut zio = CTgvIo::default();
            zio.i[0] = 13; // ExecStoreAllNullTuple(st->dim_slot)
            zio.p[0] = st.dim_slot;
            unsafe { two_call(TWO_OP_EXEC, &mut zio, eb) }?;
            loop {
                let mut pio = CTgvIo::default();
                pio.i[0] = 4;
                pio.p[0] = arm;
                unsafe { two_call(TWO_OP_EXEC, &mut pio, eb) }?;
                if !pio.b[0] {
                    break;
                }
                unsafe { probe_dims(st_ptr, afold, &hashes, pio.p[1], 0, eb) }?;
            }
            if disj {
                let mut fin = CTgvIo::default();
                fin.i[0] = 14; // sift_two_fold_finish(afold)
                fin.p[0] = afold.cast();
                unsafe { two_call(TWO_OP_EXEC, &mut fin, eb) }?;
                let idx = st.n_arm_groups as usize;
                // SAFETY: `st.arm_groups` has length `narms`.
                unsafe { *st.arm_groups.add(idx) = fin.p[1] };
                st.n_arm_groups += 1;
                st.cells += unsafe { sift_two_fold_cells(afold) };
                st.disjoint_folds += 1;
            }
        }
        if unsafe { sift_two_hash_left(hashes[0]) } {
            let arm0 = unsafe { pg_list_nth(st.arms, 0, eb) }?;
            let mut nio = CTgvIo::default();
            nio.i[0] = 2; // all-null virtual slot for arm0
            nio.p[0] = arm0;
            unsafe { two_call(TWO_OP_EXEC, &mut nio, eb) }?;
            none = nio.p[1];
            let mut zio = CTgvIo::default();
            zio.i[0] = 13; // ExecStoreAllNullTuple(st->dim_slot)
            zio.p[0] = st.dim_slot;
            unsafe { two_call(TWO_OP_EXEC, &mut zio, eb) }?;
            loop {
                let sp = unsafe { sift_two_hash_unmatched(hashes[0]) };
                if sp.is_null() {
                    break;
                }
                unsafe { store_dim(st, 0, sp, eb) }?;
                unsafe { probe_dims(st_ptr, fold, &hashes, none, 1, eb) }?;
            }
        }
        Ok(())
    })();
    if !none.is_null() {
        let mut dio = CTgvIo::default();
        dio.i[0] = 3;
        dio.p[0] = none;
        let _ = unsafe { two_call(TWO_OP_EXEC, &mut dio, ptr::null_mut()) };
    }
    for h in hashes {
        if !h.is_null() {
            unsafe { sift_two_hash_close(h) };
        }
    }
    res
}

unsafe fn two_add_group_stats(g: *const c_void, ex: &mut CSiftAggExplainStats, sum_peak: bool) {
    if g.is_null() {
        return;
    }
    let mut puts = 0u64;
    let mut bytes = 0u64;
    // SAFETY: reads group spill stats, parts, bytes, and budget directly in Rust.
    unsafe {
        sift_agg_group_spill_stats(g, &mut puts, &mut bytes);
        let parts = sift_agg_group_spill_parts(g);
        let peak = sift_agg_group_bytes(g);
        let budget = sift_agg_group_budget(g);
        sift_rs_two_add_group_stats(ex, puts, bytes, parts, peak, budget, sum_peak);
    }
}

pub(crate) unsafe fn two_explain_routes(
    st_ptr: *mut c_void,
    es: *mut c_void,
    analyze: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let narms = unsafe { pg_list_len(st.arms, eb) }?;
    let mut cand: Vec<*mut c_void> = Vec::with_capacity(narms.max(1) as usize);
    let mut crel: Vec<u32> = Vec::with_capacity(narms.max(1) as usize);
    let mut keys: Vec<CExplainRouteKey> = Vec::with_capacity(narms.max(1) as usize);
    for i in 0..narms {
        let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
        let mut rio = CTgvIo::default();
        rio.i[0] = 0; // inspect arm's SiftAggState route for EXPLAIN
        rio.p[0] = arm;
        rio.b[0] = analyze;
        unsafe { two_call(TWO_OP_EXPLAIN, &mut rio, eb) }?;
        if !rio.b[1] {
            continue;
        }
        cand.push(rio.p[1]);
        crel.push(rio.u[0] as u32);
        keys.push(CExplainRouteKey {
            eff_oid: rio.u[1] as u32,
            ord: rio.u[2] as u32,
            once: rio.b[2],
            has_router: rio.b[3],
            kept: rio.u[3],
            total: rio.u[4],
        });
    }
    let mut sel = [0; 16];
    let nroutes = unsafe {
        sift_rs_two_dedup_routes(
            keys.as_ptr(),
            keys.len() as c_int,
            analyze,
            16,
            sel.as_mut_ptr(),
        )
    };
    if nroutes > 0 {
        let emit_one = |idx: usize, eb_i: *mut SiftErrBuf| -> Result<(), SiftStatus> {
            let mut eio = CTgvIo::default();
            eio.i[0] = 1; // sift_agg_scope_route_explain(r, relid, es)
            eio.p[0] = cand[idx];
            eio.p[1] = es;
            eio.u[0] = u64::from(crel[idx]);
            unsafe { two_call(TWO_OP_EXPLAIN, &mut eio, eb_i) }
        };
        emit_one(sel[0] as usize, eb)?;
        if nroutes > 1 {
            let grp = c"Scope Routes".as_ptr();
            let s1 = unsafe { explain_group(true, es, grp, grp, false, eb) };
            if s1 != SiftStatus::Ok {
                return Err(s1);
            }
            for &sidx in sel.iter().take(nroutes as usize) {
                let rlbl = c"Route".as_ptr();
                let s2 = unsafe { explain_group(true, es, rlbl, ptr::null(), true, eb) };
                if s2 != SiftStatus::Ok {
                    return Err(s2);
                }
                emit_one(sidx as usize, eb)?;
                let s3 = unsafe { explain_group(false, es, rlbl, ptr::null(), true, eb) };
                if s3 != SiftStatus::Ok {
                    return Err(s3);
                }
            }
            let s4 = unsafe { explain_group(false, es, grp, grp, false, eb) };
            if s4 != SiftStatus::Ok {
                return Err(s4);
            }
        }
    }
    Ok(())
}

pub(crate) unsafe fn two_explain_arms(
    st_ptr: *mut c_void,
    es: *mut c_void,
    text_fmt: bool,
    verbose: bool,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let mut ex: CSiftAggExplainStats = unsafe { core::mem::zeroed() };
    let mut star_passes = 0u32;
    unsafe { two_add_group_stats(st.group, &mut ex, true) };
    for i in 0..st.n_arm_groups.max(0) as usize {
        unsafe { two_add_group_stats(*st.arm_groups.add(i), &mut ex, true) };
    }
    ex.spill_count += st.inner_spill_count;
    ex.spill_bytes += st.inner_spill_bytes;
    ex.spill_partitions += st.inner_spill_parts;
    ex.peak_mem_bytes = ex.peak_mem_bytes.max(st.inner_peak_bytes);
    ex.budget_mem_bytes = ex.budget_mem_bytes.max(st.inner_budget_bytes);
    let narms = unsafe { pg_list_len(st.arms, eb) }?;
    for i in 0..narms {
        let arm = unsafe { pg_list_nth(st.arms, i, eb) }?;
        let mut aio = CTgvIo::default();
        aio.i[0] = 2; // get ist->stats, ist->star_passes, ist->group
        aio.p[0] = arm;
        unsafe { two_call(TWO_OP_EXPLAIN, &mut aio, eb) }?;
        if !aio.b[0] {
            continue;
        }
        unsafe {
            sift_rs_two_accum_arm_stats(&mut ex, aio.p[1].cast::<CSiftAggScanStats>());
            star_passes = star_passes.max(aio.u[0] as u32);
            two_add_group_stats(aio.p[2], &mut ex, false);
        }
    }
    if text_fmt {
        if star_passes > 1 {
            let s = unsafe {
                explain_int(
                    es,
                    c"Lookup Passes".as_ptr(),
                    ptr::null(),
                    i64::from(star_passes),
                    eb,
                )
            };
            if s != SiftStatus::Ok {
                return Err(s);
            }
        }
        if ex.spill_count > 0 || verbose {
            let mut buf = [0; 160];
            unsafe {
                sift_rs_two_fmt_io_mem(
                    ex.peak_mem_bytes,
                    ex.budget_mem_bytes,
                    ex.spill_count,
                    ex.spill_bytes,
                    ex.spill_partitions,
                    buf.as_mut_ptr(),
                    buf.len(),
                );
            }
            let s = unsafe { explain_text(es, c"I/O and Memory".as_ptr(), buf.as_ptr(), eb) };
            if s != SiftStatus::Ok {
                return Err(s);
            }
        }
        return Ok(());
    }
    if unsafe { sift_rs_two_explain_has_stats(&ex) } {
        let mut eio = CTgvIo::default();
        eio.i[0] = 3; // sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0)
        eio.p[0] = es;
        eio.p[1] = (&raw const ex).cast_mut().cast();
        unsafe { two_call(TWO_OP_EXPLAIN, &mut eio, eb) }?;
    }
    Ok(())
}

struct DimCompatCtx {
    x: *const crate::agg::exec::abi::spec::CSiftAggExt,
    y: *const crate::agg::exec::abi::spec::CSiftAggExt,
    pa: *const c_void,
    pb: *const c_void,
    estate: *mut c_void,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn dim_compat_cb(arg: *mut c_void, d: c_int, j: c_int) -> bool {
    // SAFETY: `arg` points to stack-live `DimCompatCtx`.
    let c = unsafe { &*arg.cast::<DimCompatCtx>() };
    // SAFETY: `x.dim[d]` and `y.dim[j]` are valid within `ndims`.
    let xdim = unsafe { &(*c.x).dim[d as usize] };
    let ydim = unsafe { &(*c.y).dim[j as usize] };
    if !unsafe { sift_two_xdim_keys_match(xdim, ydim, true) } {
        return false;
    }
    let mut io = CTgvIo::default();
    io.i[0] = 1; // same_star_dim_plan(estate, list_nth(pa, d), list_nth(pb, j))
    io.p[0] = c.estate;
    io.p[1] = c.pa.cast_mut();
    io.p[2] = c.pb.cast_mut();
    io.i[1] = i64::from(d);
    io.i[2] = i64::from(j);
    unsafe { two_call(TWO_OP_EXTPLAN, &mut io, c.eb) }.is_ok() && io.b[0]
}

unsafe fn arms_scan_compatible(a: *const c_void, b: *const c_void, eb: *mut SiftErrBuf) -> bool {
    let mut io = CTgvIo::default();
    io.i[0] = 2; // extract arms_scan_meta_compat inputs + star plans + qual/scankey eq
    io.p[0] = a.cast_mut();
    io.p[1] = b.cast_mut();
    if unsafe { two_call(TWO_OP_EXTPLAN, &mut io, eb) }.is_err() || !io.b[0] {
        return false;
    }
    let f = io.u[0];
    if !sift_rs_two_arms_scan_meta_compat(
        io.i[1] as c_int,
        io.i[2] as c_int,
        (f & 1) != 0,
        (f & 2) != 0,
        (f & 4) != 0,
        (f & 8) != 0,
        (f & 16) != 0,
        (f & 32) != 0,
        (f & 64) != 0,
        (f & 128) != 0,
        (f & 256) != 0,
        (f & 512) != 0,
        (f & 1024) != 0,
        (io.u[1] & 0xffff_ffff) as u32,
        (io.u[1] >> 32) as u32,
        (io.u[2] & 0xffff_ffff) as u32,
        (io.u[2] >> 32) as u32,
        (f & 2048) != 0,
        (f & 4096) != 0,
        (f & 8192) != 0,
        (f & 16384) != 0,
        (f & 32768) != 0,
        (f & 65536) != 0,
        (f & 131072) != 0,
        (io.u[3] & 0xffff_ffff) as u32,
        (io.u[3] >> 32) as u32,
        (io.u[4] & 0xffff_ffff) as u32,
        (io.u[4] >> 32) as u32,
        io.i[3] as c_int,
        io.i[4] as c_int,
        (io.u[5] & 0xffff_ffff) as u32,
        (io.u[5] >> 32) as u32,
    ) {
        return false;
    }
    if (f & 1) != 0 {
        let mut ctx = DimCompatCtx {
            x: io.p[2].cast(),
            y: io.p[3].cast(),
            pa: io.p[4],
            pb: io.p[5],
            estate: io.i[5] as usize as *mut c_void,
            eb,
        };
        let npa = unsafe { pg_list_len(ctx.pa, eb) }.unwrap_or(0);
        let npb = unsafe { pg_list_len(ctx.pb, eb) }.unwrap_or(0);
        if !unsafe {
            sift_rs_two_star_dims_compat(
                ctx.x,
                ctx.y,
                npa,
                npb,
                (&raw mut ctx).cast(),
                dim_compat_cb,
            )
        } {
            return false;
        }
    }
    io.b[1]
}

struct ArmsCompatCtx {
    ists: *const *mut c_void,
    eb: *mut SiftErrBuf,
}

unsafe extern "C" fn arms_compat_cb(arg: *mut c_void, rep: c_int, arm: c_int) -> bool {
    // SAFETY: `arg` points to stack-live `ArmsCompatCtx`.
    let c = unsafe { &*arg.cast::<ArmsCompatCtx>() };
    // SAFETY: `rep` and `arm` index `c.ists`.
    unsafe { arms_scan_compatible(*c.ists.add(rep as usize), *c.ists.add(arm as usize), c.eb) }
}

pub(crate) unsafe fn two_partition_cohorts_inner(
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const c_void,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: *mut c_int,
    cohort_sz: *mut c_int,
    eb: *mut SiftErrBuf,
) -> Result<c_int, SiftStatus> {
    let mut elig = vec![false; narms.max(1) as usize];
    for oi in 0..nord.max(0) as usize {
        // SAFETY: `order` covers `nord`.
        let a = unsafe { *order.add(oi) };
        if !unsafe { pg_bms_is_member(a, eligible) } {
            continue;
        }
        let mut io = CTgvIo::default();
        io.i[0] = 3; // check single source + unnest_two_level_multi + ExecIndexEvalRuntimeKeys
        io.p[0] = unsafe { *csss.add(a as usize) };
        io.p[1] = unsafe { *ists.add(a as usize) };
        unsafe { two_call(TWO_OP_EXTPLAN, &mut io, eb) }?;
        if io.b[0] {
            elig[a as usize] = true;
        }
    }
    let mut ctx = ArmsCompatCtx {
        ists: ists.cast_const(),
        eb,
    };
    Ok(unsafe {
        sift_rs_two_partition_arm_cohorts(
            order,
            nord,
            narms,
            elig.as_ptr(),
            has_pair,
            pair_a0,
            pair_a1,
            cohort_of,
            cohort_sz,
            (&raw mut ctx).cast(),
            arms_compat_cb,
        )
    })
}

/// Direct C-ABI export of `sift_two_partition_cohorts` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// All pointers satisfy C-ABI contracts.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_two_partition_cohorts(
    order: *const c_int,
    nord: c_int,
    narms: c_int,
    eligible: *const c_void,
    csss: *mut *mut c_void,
    ists: *mut *mut c_void,
    has_pair: bool,
    pair_a0: c_int,
    pair_a1: c_int,
    cohort_of: *mut c_int,
    cohort_sz: *mut c_int,
) -> c_int {
    let mut out = 0;
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            match two_partition_cohorts_inner(
                order, nord, narms, eligible, csss, ists, has_pair, pair_a0, pair_a1, cohort_of,
                cohort_sz, eb,
            ) {
                Ok(n) => {
                    out = n;
                    SiftStatus::Ok
                }
                Err(st) => st,
            }
        });
    }
    out
}

pub(crate) unsafe fn two_pair_rollup_ok(
    outer_spec: *const CSiftAggSpec,
    ist0: *const c_void,
    ist1: *const c_void,
    p0: *const c_void,
    p1: *const c_void,
    sub_ecol: c_int,
    eb: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    if sub_ecol < 0 || !unsafe { arms_scan_compatible(ist0, ist1, eb) } {
        return Ok(false);
    }
    let mut io = CTgvIo::default();
    io.i[0] = 4; // extract elem leaves + 5 masks + rewrite_dist_id for pair_elem_check
    io.p[0] = ist0.cast_mut();
    io.p[1] = ist1.cast_mut();
    io.p[2] = p0.cast_mut();
    io.p[3] = p1.cast_mut();
    let mut m0 = [0u64; 5];
    let mut m1 = [0u64; 5];
    io.p[4] = m0.as_mut_ptr().cast();
    io.p[5] = m1.as_mut_ptr().cast();
    unsafe { two_call(TWO_OP_EXTPLAN, &mut io, eb) }?;
    if !io.b[0] {
        return Ok(false);
    }
    let rewrite_dist_id = io.u[0];
    let leaves0 = io.u[1] as usize as *const c_int;
    let leaves1 = io.u[2] as usize as *const c_int;
    let n0 = io.i[1] as c_int;
    let n1 = io.i[2] as c_int;
    let mut map = [0; SIFT_AGG_XELEM_COLS];
    let mut identity = true;
    if !unsafe {
        sift_rs_two_pair_elem_check(
            leaves0,
            n0,
            leaves1,
            n1,
            map.as_mut_ptr(),
            &mut identity,
            m0.as_ptr(),
            m1.as_ptr(),
            5,
        )
    } {
        return Ok(false);
    }
    let mut mio = CTgvIo::default();
    mio.i[0] = 5; // check elem_where/mapped_elem_quals eq + extract pair_rollup_meta_ok inputs + keys/spine_keys eq
    mio.p[0..6].copy_from_slice(&[
        outer_spec.cast_mut().cast(),
        ist0.cast_mut(),
        ist1.cast_mut(),
        p0.cast_mut(),
        p1.cast_mut(),
        map.as_mut_ptr().cast(),
    ]);
    mio.i[1] = i64::from(n0);
    mio.i[2] = i64::from(sub_ecol);
    mio.b[0] = identity;
    let mut pay0 = [0u32; 16];
    let mut pay1 = [0u32; 16];
    mio.u[0] = pay0.as_mut_ptr() as usize as u64;
    mio.u[1] = pay1.as_mut_ptr() as usize as u64;
    unsafe { two_call(TWO_OP_EXTPLAN, &mut mio, eb) }?;
    if !mio.b[1] {
        return Ok(false);
    }
    let meta_i = mio.p[0].cast::<c_int>();
    // SAFETY: `meta_i` points to static/stack int summary written by `TWO_OP_EXTPLAN` sub-op 5.
    let ok_meta = unsafe {
        let p0_mrl = *meta_i.add(0);
        let p1_mrl = *meta_i.add(1);
        let p0_dld = *meta_i.add(2);
        let p1_dld = *meta_i.add(3);
        let p0_med = *meta_i.add(4);
        let p1_med = *meta_i.add(5);
        let p0_nsk = *meta_i.add(6);
        let p1_nsk = *meta_i.add(7);
        let p0_mdr = *meta_i.add(8);
        let p1_mdr = *meta_i.add(9);
        let p0_mip = *meta_i.add(10);
        let p1_mip = *meta_i.add(11);
        let n_lpay = *meta_i.add(12);
        sift_rs_two_pair_rollup_meta_ok(
            sub_ecol,
            p0_mrl,
            p1_mrl,
            p0_dld,
            p1_dld,
            p0_med,
            p1_med,
            (mio.u[2] & 0xffff_ffff) as u32,
            (mio.u[2] >> 32) as u32,
            pay0.as_ptr(),
            pay1.as_ptr(),
            n_lpay,
            mio.u[3],
            p0_nsk,
            p1_nsk,
            (mio.u[4] & 1) != 0,
            (mio.u[4] & 2) != 0,
            (mio.u[4] & 4) != 0,
            (mio.u[4] & 8) != 0,
            (mio.u[5] & 0xffff_ffff) as u32,
            (mio.u[5] >> 32) as u32,
            p0_mdr,
            p1_mdr,
            p0_mip,
            p1_mip,
        )
    };
    if !ok_meta {
        return Ok(false);
    }
    let mut m = rewrite_dist_id;
    while m != 0 {
        let j = m.trailing_zeros() as c_int;
        m &= m - 1;
        let mut aio = CTgvIo::default();
        aio.i[0] = 6; // read agg[j] from p0->base and p1->base + memcmp bin
        aio.p[0] = p0.cast_mut();
        aio.p[1] = p1.cast_mut();
        aio.i[1] = i64::from(j);
        unsafe { two_call(TWO_OP_EXTPLAN, &mut aio, eb) }?;
        if !unsafe {
            sift_rs_two_pair_rollup_agg_ok(
                aio.u[0] as u32,
                aio.u[1] as u32,
                aio.b[0],
                aio.b[1],
                aio.i[2] as c_int,
                aio.i[3] as c_int,
                aio.b[2],
                map.as_ptr(),
                n0,
            )
        } {
            return Ok(false);
        }
    }
    Ok(true)
}
