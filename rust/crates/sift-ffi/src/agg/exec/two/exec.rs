//! Rust CustomScan execution engine for Sift Two-Level Aggregate
//! (replaces `src/host_pg/agg_exec_two_exec.c`, 966 LOC).

use core::ffi::{c_int, c_void};
use core::mem::size_of;
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::agg::exec::group::summary::{
    sift_agg_group_budget, sift_agg_group_bytes, sift_agg_group_spill_parts,
    sift_agg_group_spill_stats,
};
use crate::agg::exec::two::abi::{
    pg_hash_probe_each, pg_list_len, pg_list_nth, pg_list_nth_int, state_tail, two_call,
    two_pg_ptr_call,
};
use crate::agg::exec::two::fold::{
    TwoFold, sift_two_fold_cells, sift_two_fold_group, sift_two_fold_stream_parallel_batches,
};
use crate::agg::exec::two::hash::CTwoHash;
use crate::agg::exec::two::join_plan::{
    two_explain_arms, two_explain_routes, two_fold_arms, two_fold_pair,
};
use crate::agg::exec::two::plan_exports::{
    sift_rs_two_compute_dim_offsets, sift_rs_two_need_dim_slot, sift_rs_two_stream_fallback_ok,
};
use crate::agg::exec::two::preagg::two_run_preagg;
use crate::c_host::sift_host_alloc;
use crate::r3_f2su_ffi::unnest_two_stream_cb::sift_two_stream_explain;
use crate::tgv_host::{
    CTgvIo, TWO_OP_EXEC, TWO_OP_EXPLAIN, TWO_OP_STATE_CSS, TWO_OP_TSORT, VX_OP_EXPLAIN_META,
    explain_int, explain_text, explain_uint, mcxt_delete, tgv_pg_rs_call,
};

const TWOL_KEYS: c_int = 0;
const TWOL_CELLS: c_int = 1;
const TWOL_AGGS: c_int = 2;

/// Direct C-ABI export of `sift_agg_two_input_states` (`src/agg/two/two.h`).
///
/// # Safety
/// `node` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_agg_two_input_states(node: *const c_void) -> *mut c_void {
    // SAFETY: reads `st->arms` directly from `TwoState` tail.
    unsafe { state_tail(node.cast_mut()).arms }
}

/// Direct C-ABI export of `sift_two_note_inner_group` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// `st_ptr` must be valid; `g` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_note_inner_group(st_ptr: *mut c_void, g: *const c_void) {
    if g.is_null() {
        return;
    }
    let st = unsafe { state_tail(st_ptr) };
    let mut puts = 0u64;
    let mut bytes = 0u64;
    // SAFETY: reads group spill stats and memory directly in Rust.
    unsafe {
        sift_agg_group_spill_stats(g, &mut puts, &mut bytes);
        st.inner_spill_count += puts;
        st.inner_spill_bytes += bytes;
        st.inner_spill_parts += sift_agg_group_spill_parts(g);
        st.inner_peak_bytes = st.inner_peak_bytes.max(sift_agg_group_bytes(g));
        st.inner_budget_bytes = st.inner_budget_bytes.max(sift_agg_group_budget(g));
    }
}

/// Direct C-ABI export of `sift_two_drop_fold` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// `st_ptr` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_drop_fold(st_ptr: *mut c_void) -> *mut TwoFold {
    let st = unsafe { state_tail(st_ptr) };
    if !st.group.is_null() {
        let mut io = CTgvIo::default();
        io.i[0] = 15; // sift_agg_group_free(st->group)
        io.p[0] = st.group;
        let _ = unsafe { two_call(TWO_OP_EXEC, &mut io, ptr::null_mut()) };
        st.group = ptr::null_mut();
    }
    ptr::null_mut()
}

pub(crate) unsafe fn two_open_fold_inner(
    st_ptr: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<*mut TwoFold, SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let mut cio = CTgvIo::default();
    cio.p[0] = st_ptr;
    unsafe { two_call(TWO_OP_STATE_CSS, &mut cio, eb) }?;
    let mut fio = CTgvIo::default();
    fio.i[0] = 12;
    fio.p = [
        st.spec.cast(),
        st.inputs,
        st.fold_cx,
        st.gcx.cast(),
        cio.p[2],
        ptr::null_mut(),
    ];
    unsafe { two_call(TWO_OP_EXEC, &mut fio, eb) }?;
    let fold = fio.p[5].cast::<TwoFold>();
    st.group = unsafe { sift_two_fold_group(fold) };
    Ok(fold)
}

/// Direct C-ABI export of `sift_two_open_fold` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// `st_ptr` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_open_fold(st_ptr: *mut c_void) -> *mut TwoFold {
    unsafe { two_pg_ptr_call(|eb| two_open_fold_inner(st_ptr, eb).map(|f| f.cast())) }.cast()
}

unsafe fn drain_inner_group_inner(
    st_ptr: *mut c_void,
    sub: *mut c_void,
    css: *mut c_void,
    igroup: *mut c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let mut fin = CTgvIo::default();
    fin.i[0] = 16; // sift_agg_group_finish(igroup)
    fin.p[0] = igroup;
    unsafe { two_call(TWO_OP_EXEC, &mut fin, eb) }?;
    loop {
        let mut nio = CTgvIo::default();
        nio.i[0] = 17; // step igroup -> project through css & sub -> out_slot
        nio.p[0] = igroup;
        nio.p[1] = css;
        nio.p[2] = sub;
        unsafe { two_call(TWO_OP_EXEC, &mut nio, eb) }?;
        if !nio.b[0] {
            break;
        }
        let out_slot = nio.p[3];
        if !hash.is_null() {
            unsafe {
                pg_hash_probe_each(hash, out_slot, eb, |sp| {
                    two_fold_pair(st_ptr, fold, out_slot, sp, eb)
                })
            }?;
        } else {
            let mut fio = CTgvIo::default();
            fio.i[0] = 1; // sift_two_fold_cell(fold, out_slot, NULL)
            fio.p[0] = fold.cast();
            fio.p[1] = out_slot;
            unsafe { two_call(TWO_OP_EXEC, &mut fio, eb) }?;
        }
    }
    Ok(())
}

/// Direct C-ABI export of `sift_two_drain_inner_group` (`src/agg/two/exec_int.h`).
///
/// # Safety
/// All PostgreSQL pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_two_drain_inner_group(
    st_ptr: *mut c_void,
    sub: *mut c_void,
    css: *mut c_void,
    igroup: *mut c_void,
    hash: *mut CTwoHash,
    fold: *mut TwoFold,
) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            match drain_inner_group_inner(st_ptr, sub, css, igroup, hash, fold, eb) {
                Ok(()) => SiftStatus::Ok,
                Err(st) => st,
            }
        });
    }
}

unsafe fn sort_groups(st_ptr: *mut c_void, eb: *mut SiftErrBuf) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let n = unsafe { pg_list_len(st.sort, eb) }?;
    let mut att = Vec::with_capacity(n.max(1) as usize);
    let mut op = Vec::with_capacity(n.max(1) as usize);
    let mut coll = Vec::with_capacity(n.max(1) as usize);
    let mut nf = Vec::with_capacity(n.max(1) as usize);
    for i in 0..n {
        let k = unsafe { pg_list_nth(st.sort, i, eb) }?;
        att.push(unsafe { pg_list_nth_int(k, 0, eb) }? as i16);
        op.push(unsafe { pg_list_nth_int(k, 1, eb) }? as u32);
        coll.push(unsafe { pg_list_nth_int(k, 2, eb) }? as u32);
        nf.push(unsafe { pg_list_nth_int(k, 3, eb) }? != 0);
    }
    let mut io = CTgvIo::default();
    io.i[0] = 0; // tuplesort_begin_heap + drain arm_groups & group + performsort
    io.p[0] = st_ptr;
    io.p[1] = att.as_ptr().cast_mut().cast();
    io.p[2] = op.as_ptr().cast_mut().cast();
    io.p[3] = coll.as_ptr().cast_mut().cast();
    io.p[4] = nf.as_ptr().cast_mut().cast();
    io.i[1] = i64::from(n);
    unsafe { two_call(TWO_OP_TSORT, &mut io, eb) }
}

unsafe fn two_run(
    st_ptr: *mut c_void,
    estate: *mut c_void,
    eb: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let st = unsafe { state_tail(st_ptr) };
    let mut init = CTgvIo::default();
    init.i[0] = 28; // create gcx in es_query_cxt + alloc arm_groups
    init.p[0] = st_ptr;
    init.p[1] = estate;
    unsafe { two_call(TWO_OP_EXEC, &mut init, eb) }?;
    let old_cx = init.p[2];
    st.preagg_grans = 0;
    st.stored_preagg_arms = 0;
    st.fallback_reason = ptr::null();
    st.disjoint_folds = 0;
    st.cells = 0;
    st.n_arm_groups = 0;
    st.arm_group_at = 0;
    let res = (|| -> Result<(), SiftStatus> {
        let mut fold: *mut TwoFold = ptr::null_mut();
        if !unsafe { two_run_preagg(st_ptr, estate, &mut fold, eb) }? {
            let dk0 = if st.ndims > 0 {
                unsafe { *st.dim_kind }
            } else {
                0
            };
            if sift_rs_two_stream_fallback_ok(st.ndims, dk0, !st.post.is_null()) {
                let mut sio = CTgvIo::default();
                sio.i[0] = 29; // sift_two_stream fallback over st->arms
                sio.p[0] = st_ptr;
                unsafe { two_call(TWO_OP_EXEC, &mut sio, eb) }?;
                fold = sio.p[1].cast::<TwoFold>();
            }
            if fold.is_null() {
                fold = unsafe { two_open_fold_inner(st_ptr, eb) }?;
                unsafe { two_fold_arms(st_ptr, fold, eb) }?;
            }
        }
        let mut fin = CTgvIo::default();
        fin.i[0] = 14; // sift_two_fold_finish(fold)
        fin.p[0] = fold.cast();
        unsafe { two_call(TWO_OP_EXEC, &mut fin, eb) }?;
        st.group = fin.p[1];
        st.stream_parallel_batches = unsafe { sift_two_fold_stream_parallel_batches(fold) };
        st.cells += unsafe { sift_two_fold_cells(fold) };
        st.ran = true;
        if !st.sort.is_null() {
            unsafe { sort_groups(st_ptr, eb) }?;
        }
        Ok(())
    })();
    let mut sw = CTgvIo::default();
    sw.i[0] = 30; // MemoryContextSwitchTo(old_cx)
    sw.p[0] = old_cx;
    let _ = unsafe { two_call(TWO_OP_EXEC, &mut sw, ptr::null_mut()) };
    res
}

unsafe fn two_reset(st_ptr: *mut c_void) {
    let st = unsafe { state_tail(st_ptr) };
    if !st.sorted.is_null() {
        let mut tio = CTgvIo::default();
        tio.i[0] = 1; // tuplesort_end
        tio.p[0] = st.sorted;
        let _ = unsafe { two_call(TWO_OP_TSORT, &mut tio, ptr::null_mut()) };
        st.sorted = ptr::null_mut();
    }
    for i in 0..st.n_arm_groups.max(0) as usize {
        let g = unsafe { *st.arm_groups.add(i) };
        if !g.is_null() {
            let mut fio = CTgvIo::default();
            fio.i[0] = 15;
            fio.p[0] = g;
            let _ = unsafe { two_call(TWO_OP_EXEC, &mut fio, ptr::null_mut()) };
        }
    }
    st.n_arm_groups = 0;
    st.arm_group_at = 0;
    if !st.group.is_null() {
        let mut fio = CTgvIo::default();
        fio.i[0] = 15;
        fio.p[0] = st.group;
        let _ = unsafe { two_call(TWO_OP_EXEC, &mut fio, ptr::null_mut()) };
    }
    if !st.gcx.is_null() {
        unsafe { mcxt_delete(st.gcx.cast()) };
    }
    st.gcx = ptr::null_mut();
    st.group = ptr::null_mut();
    st.cells = 0;
    st.preagg_grans = 0;
    st.stored_preagg_arms = 0;
    st.fallback_reason = ptr::null();
    st.scope_served = false;
    st.scope_dirty = false;
    st.streamed = 0;
    st.stream_parallel_batches = 0;
    st.inner_peak_bytes = 0;
    st.inner_budget_bytes = 0;
    st.inner_spill_count = 0;
    st.inner_spill_bytes = 0;
    st.inner_spill_parts = 0;
    st.ran = false;
    let mut rio = CTgvIo::default();
    rio.i[0] = 31; // ResetExprContext(st->fold_cx)
    rio.p[0] = st.fold_cx;
    let _ = unsafe { two_call(TWO_OP_EXEC, &mut rio, ptr::null_mut()) };
}

// ---- `CustomExecMethods` Direct Rust Entrypoints ----

/// `BeginCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// All PostgreSQL executor pointers must be valid.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_begin(node: *mut c_void, estate: *mut c_void, eflags: c_int) {
    // SAFETY: executes inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.i[0] = 1; // two_begin PG init (spec_unpack, copyObject, fix_opfuncids, ExecInitNode, ExprContexts)
            io.p[0] = node;
            io.p[1] = estate;
            io.i[1] = i64::from(eflags);
            if let Err(st) = two_call(TWO_OP_STATE_CSS, &mut io, eb) {
                return st;
            }
            let st = state_tail(node);
            let dk0 = if st.ndims > 0 { *st.dim_kind } else { 0 };
            if sift_rs_two_need_dim_slot(st.ndims, dk0) {
                let nd = st.ndims as usize;
                let off_raw = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    nd * size_of::<c_int>(),
                    0,
                    false,
                    eb,
                );
                let nc_raw = sift_host_alloc(
                    ptr::null_mut(),
                    ptr::null_mut(),
                    nd * size_of::<c_int>(),
                    0,
                    false,
                    eb,
                );
                if off_raw.is_null() || nc_raw.is_null() {
                    return SiftStatus::ErrOom;
                }
                st.dim_off = off_raw.cast::<c_int>();
                st.dim_ncols = nc_raw.cast::<c_int>();
                let mut dio = CTgvIo::default();
                dio.i[0] = 2; // populate dim_ncols[0..ndims]
                dio.p[0] = node;
                if let Err(s) = two_call(TWO_OP_STATE_CSS, &mut dio, eb) {
                    return s;
                }
                let tot = sift_rs_two_compute_dim_offsets(st.dim_ncols, st.ndims, st.dim_off);
                let mut sio = CTgvIo::default();
                sio.i[0] = 3; // create combined dim_slot TupleDesc & ExtraTupleSlot
                sio.p[0] = node;
                sio.p[1] = estate;
                sio.i[1] = i64::from(tot);
                if let Err(s) = two_call(TWO_OP_STATE_CSS, &mut sio, eb) {
                    return s;
                }
            }
            SiftStatus::Ok
        });
    }
}

/// Callback invoked by `ExecScan` inside `sift_tgv_two_exec`.
///
/// # Safety
/// `ss` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_next(ss: *mut c_void) -> *mut c_void {
    unsafe {
        two_pg_ptr_call(|eb| {
            let st = state_tail(ss);
            if !st.ran {
                let mut eio = CTgvIo::default();
                eio.i[0] = 4;
                eio.p[0] = ss;
                two_call(TWO_OP_STATE_CSS, &mut eio, eb)?;
                two_run(ss, eio.p[1], eb)?;
            }
            let mut nio = CTgvIo::default();
            nio.i[0] = 5;
            nio.p[0] = ss;
            two_call(TWO_OP_STATE_CSS, &mut nio, eb)?;
            Ok(nio.p[1])
        })
    }
}

/// `ExecCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// `node` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_exec(node: *mut c_void) -> *mut c_void {
    unsafe {
        two_pg_ptr_call(|eb| {
            let mut io = CTgvIo::default();
            io.i[0] = 6;
            io.p[0] = node;
            two_call(TWO_OP_STATE_CSS, &mut io, eb)?;
            Ok(io.p[1])
        })
    }
}

/// `EndCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// `node` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_end(node: *mut c_void) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.i[0] = 7; // ExecEndNode over arms + custom_ps
            io.p[0] = node;
            if let Err(s) = two_call(TWO_OP_STATE_CSS, &mut io, eb) {
                return s;
            }
            two_reset(node);
            SiftStatus::Ok
        });
    }
}

/// `ShutdownCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// `node` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_shutdown(node: *mut c_void) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let mut io = CTgvIo::default();
            io.i[0] = 8; // ExecShutdownNode over arms
            io.p[0] = node;
            match two_call(TWO_OP_STATE_CSS, &mut io, eb) {
                Ok(()) => SiftStatus::Ok,
                Err(s) => s,
            }
        });
    }
}

/// `ReScanCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// `node` must be a valid `TwoState *`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_rescan(node: *mut c_void) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            two_reset(node);
            let mut io = CTgvIo::default();
            io.i[0] = 9; // sift_agg_rescan_child over arms + sift_cscan_rescan(node)
            io.p[0] = node;
            match two_call(TWO_OP_STATE_CSS, &mut io, eb) {
                Ok(()) => SiftStatus::Ok,
                Err(s) => s,
            }
        });
    }
}

/// `ExplainCustomScan` for `Sift Two-Level Aggregate`.
///
/// # Safety
/// `node`, `ancestors`, and `es` must be valid PG pointers.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_tgv_two_explain(
    node: *mut c_void,
    _ancestors: *mut c_void,
    es: *mut c_void,
) {
    // SAFETY: runs inside `tgv_pg_rs_call` with zero live `Drop` locals.
    unsafe {
        tgv_pg_rs_call(ptr::null_mut(), |eb| {
            let st = state_tail(node);
            let narms = match pg_list_len(st.arms, eb) {
                Ok(n) => n,
                Err(s) => return s,
            };
            let s0 = explain_int(
                es,
                c"Input Aggregate Count".as_ptr(),
                ptr::null(),
                i64::from(narms),
                eb,
            );
            if s0 != SiftStatus::Ok {
                return s0;
            }
            let mut eio = CTgvIo::default();
            eio.i[0] = 4; // emit keys (sift_agg_explain_grouping), cells, aggs from st->labels
            eio.p[0] = node;
            eio.p[1] = es;
            eio.i[1] = i64::from(TWOL_KEYS);
            eio.i[2] = i64::from(TWOL_CELLS);
            eio.i[3] = i64::from(TWOL_AGGS);
            if let Err(s) = two_call(TWO_OP_EXPLAIN, &mut eio, eb) {
                return s;
            }
            let mut em = CTgvIo::default();
            em.p[0] = es;
            let em_st = crate::tgv_host::sift_tgv_vx_op(VX_OP_EXPLAIN_META, &mut em, eb);
            if em_st != SiftStatus::Ok {
                return em_st;
            }
            let analyze = em.b[0];
            let text_fmt = em.b[1];
            let verbose = em.b[2];
            if let Err(s) = two_explain_routes(node, es, analyze, eb) {
                return s;
            }
            if analyze {
                if st.scope_served {
                    let s1 =
                        explain_text(es, c"Scope Source".as_ptr(), c"Stored summary".as_ptr(), eb);
                    if s1 != SiftStatus::Ok {
                        return s1;
                    }
                    let cov = if st.scope_dirty {
                        c"Corrected with changes"
                    } else {
                        c"Current"
                    };
                    let s2 = explain_text(es, c"Summary Coverage".as_ptr(), cov.as_ptr(), eb);
                    if s2 != SiftStatus::Ok {
                        return s2;
                    }
                }
                let s3 = explain_uint(
                    es,
                    c"Intermediate Groups".as_ptr(),
                    ptr::null(),
                    st.cells,
                    eb,
                );
                if s3 != SiftStatus::Ok {
                    return s3;
                }
                sift_two_stream_explain(st.streamed, st.stream_parallel_batches, es);
                if st.disjoint_folds > 0 {
                    let s4 = explain_int(
                        es,
                        c"Disjoint Arms".as_ptr(),
                        ptr::null(),
                        i64::from(st.disjoint_folds),
                        eb,
                    );
                    if s4 != SiftStatus::Ok {
                        return s4;
                    }
                }
                if st.preagg_grans > 0 {
                    let s5 = explain_uint(
                        es,
                        c"Pre-Aggregated Granules".as_ptr(),
                        ptr::null(),
                        st.preagg_grans,
                        eb,
                    );
                    if s5 != SiftStatus::Ok {
                        return s5;
                    }
                }
                if st.stored_preagg_arms > 0 {
                    let s6 = explain_int(
                        es,
                        c"Stored Preaggregate Arms".as_ptr(),
                        ptr::null(),
                        i64::from(st.stored_preagg_arms),
                        eb,
                    );
                    if s6 != SiftStatus::Ok {
                        return s6;
                    }
                }
                if !st.fallback_reason.is_null() {
                    let s7 = explain_text(es, c"Fallback Reason".as_ptr(), st.fallback_reason, eb);
                    if s7 != SiftStatus::Ok {
                        return s7;
                    }
                }
                if let Err(s) = two_explain_arms(node, es, text_fmt, verbose, eb) {
                    return s;
                }
            }
            SiftStatus::Ok
        });
    }
}
