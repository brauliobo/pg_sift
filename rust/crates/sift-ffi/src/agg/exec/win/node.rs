//! Window planner hooks & CustomScan executor (`sift_agg_window_upper_paths`,
//! `sift_rs_pwt_win_*`) (replaces `src/host_pg/agg_exec_win_node.c`).

use crate::agg::exec::abi::handles::CSiftWinCarry;
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::agg::exec::unnest::leaf::{CSiftAggWindowSpec, sift_agg_window_partsort};
use crate::agg::exec::win::partsort::CSiftAggSource;
use crate::agg::exec::win::plan_exports::{sift_agg_window_close, sift_agg_window_stats};
use crate::agg::exec::win::stream_abi::{CSiftWinStats, CSiftWinVal};
use crate::guard::run_ffi;
use crate::r3_apv_ffi::vexpr_plan_ffi::sift_agg_input_bind;

use crate::agg::exec::abi::{
    par::PWT_TAG_VAR,
    win_topn::{CSiftAggInput, CSiftAggSplitQuals},
};
use crate::agg::exec::par::win_run::{
    CSiftAggParWinRun, sift_agg_par_win_close, sift_agg_par_win_open, sift_agg_par_win_stats,
    sift_agg_par_win_step, sift_agg_par_win_threads, sift_agg_par_win_wanted,
};
use crate::agg::exec::win::datebin::CSiftWinxVal;
use crate::agg::exec::win::regroup_run::sift_win_regroup_over;
use crate::agg::exec::win::winx_glue::{
    CSiftAggWinxRun, sift_agg_winx_close, sift_agg_winx_datum, sift_agg_winx_filters,
    sift_agg_winx_open, sift_agg_winx_step,
};
use crate::{
    abi::externs::MemoryContextDelete,
    agg::{
        exec::abi::{
            handles::{sift_win_carry_free, sift_win_carry_open, sift_win_carry_take},
            pg_leaves::{
                ExplainPropertyBool, c_try, check_interrupts, equal, fast, invariant_check,
                list_len, list_nth_i32, list_nth_ptr, mcxt_alloc_aligned, mcxt_create_small,
                mcxt_cur, mcxt_switch, node_fields, node_tag, p_u64, palloc0, pg_op, pwt_pg_entry,
                sift_agg_release_src_cx, sift_win_partsort_open, sift_work_budget, u64_p,
            },
        },
        plan::pb::exports::part3::{
            sift_agg_window_datum, sift_agg_window_open, sift_agg_window_step,
        },
    },
    agg_core::plan::qual_exports::{
        sift_agg_source_over_quals, sift_agg_split_quals, sift_agg_split_quals_columns,
    },
    agg_plan_pl_rest_ffi::path_build::{sift_agg_explain_count, sift_agg_explain_index},
    ile::{
        keys_src::{sift_agg_source_close, sift_agg_source_enter, sift_agg_source_open},
        util::sift_agg_rel_open,
    },
    pg::externs::MemoryContextReset,
    r3_apv_ffi::core_a::datum::sift_agg_numeric_nan,
    sys::crt::host::runtime_ext::sift_mem_allocset_create,
};

use crate::agg::exec::win::plan_node::*;

/* ---- Executor (WindowState) ---- */

struct WindowState {
    node: *mut c_void,
    priv_: *mut c_void,
    quals: *mut c_void,
    spec: *mut CSiftAggWindowSpec,
    cx: *mut HostMemCtx,
    src: *mut CSiftAggSource,
    run: *mut c_void,
    winx: *mut CSiftAggWinxRun,
    parallel: *mut CSiftAggParWinRun,
    row_cx: *mut HostMemCtx,
    filters: *mut c_void,
    attnos: Vec<i16>,
    attvar: Vec<*const c_void>,
    fetched: Vec<u64>,
    fnull: Vec<bool>,
    res: Vec<u64>,
    res_null: Vec<bool>,
    carry: *mut CSiftWinCarry,
    entry: Vec<i32>,
    stats: CSiftWinStats,
    started: bool,
    done: bool,
}

unsafe fn window_put(
    st: &mut WindowState,
    tag: u64,
    res: &[u64],
    res_null: &[bool],
) -> Result<(), SiftError> {
    // SAFETY: populates scan slot from carry/fetch + window function results.
    unsafe {
        let mut csf = [0u64; 9];
        fast(18, p_u64(st.node), p_u64(csf.as_mut_ptr()), 0);
        let slot: *mut c_void = u64_p(csf[1]);
        let nattrs = st.attnos.len() as i32;
        let have = if nattrs == 0 {
            true
        } else if !st.carry.is_null()
            && c_try(|| {
                sift_win_carry_take(
                    st.carry,
                    tag,
                    st.fetched.as_mut_ptr(),
                    st.fnull.as_mut_ptr(),
                )
            })?
        {
            true
        } else {
            let fetch_fn = (*st.src).fetch.unwrap_or_else(|| unreachable!());
            let src = st.src;
            c_try(|| {
                fetch_fn(
                    src,
                    tag,
                    st.attnos.as_ptr(),
                    nattrs,
                    st.fetched.as_mut_ptr(),
                    st.fnull.as_mut_ptr(),
                )
            })?
        };
        invariant_check(
            have,
            &format!(
                "a row of the window scan of relation {} has no columns to fetch",
                (*st.spec).indexoid
            ),
        )?;
        let mut tsf = [0u64; 4];
        fast(17, p_u64(slot), p_u64(tsf.as_mut_ptr()), 0);
        let vals: *mut u64 = u64_p(tsf[0]);
        let nulls: *mut bool = u64_p(tsf[1]);
        let td_natts = tsf[3] as usize;
        for i in 0..td_natts {
            let e = st.entry[i];
            if e >= 0 {
                *vals.add(i) = st.fetched[e as usize];
                *nulls.add(i) = st.fnull[e as usize];
            } else {
                let f = (-1 - e) as usize;
                *nulls.add(i) = res_null[f];
                *vals.add(i) = res[f];
            }
        }
        fast(6, p_u64(slot), 1, 0);
        Ok(())
    }
}

unsafe fn emit_res(
    st: &mut WindowState,
    tag: u64,
    val: *const CSiftWinVal,
    nulls: *const bool,
    nans: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: converts engine `CSiftWinVal` array to PG Datums in `st.row_cx`.
    unsafe {
        let old = mcxt_switch(st.row_cx);
        let r = (|| -> Result<(), SiftError> {
            let nf = (*st.spec).win.n_funcs as usize;
            for f in 0..nf {
                st.res_null[f] = *nulls.add(f);
                st.res[f] = if st.res_null[f] {
                    0
                } else if !nans.is_null() && *nans.add(f) {
                    c_try(|| sift_agg_numeric_nan())? as u64
                } else {
                    let sp = st.spec;
                    c_try(|| {
                        sift_agg_window_datum(sp.cast(), f as i32, val.add(f).cast_mut().cast())
                    })?
                };
            }
            let res_copy = st.res.clone();
            let null_copy = st.res_null.clone();
            window_put(st, tag, &res_copy, &null_copy)
        })();
        mcxt_switch(old);
        r
    }
}

unsafe extern "C" fn window_emit_vals_cb(
    arg: *mut c_void,
    tag: u64,
    val: *const CSiftWinVal,
    nulls: *const bool,
) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            emit_res(
                &mut *arg.cast::<WindowState>(),
                tag,
                val,
                nulls,
                ptr::null(),
            )
        });
    }
}

unsafe extern "C" fn window_emit_cb(arg: *mut c_void, row: *const u8) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let st = &mut *arg.cast::<WindowState>();
            let nf = (*st.spec).win.n_funcs as usize;
            let tag = *row.cast::<u64>();
            let res = row.add(16).cast::<CSiftWinVal>();
            let flags = res.add(nf).cast::<bool>();
            emit_res(st, tag, res, flags, flags.add(nf))
        });
    }
}

unsafe extern "C" fn winx_emit_cb(arg: *mut c_void, tag: u64, vals: *const CSiftWinxVal) {
    // SAFETY: runs inside `pwt_pg_entry`.
    unsafe {
        pwt_pg_entry(|| {
            let st = &mut *arg.cast::<WindowState>();
            let old = mcxt_switch(st.row_cx);
            let r = (|| -> Result<(), SiftError> {
                let nf = (*st.spec).win.n_funcs as usize;
                for f in 0..nf {
                    let vf = vals.add(f);
                    st.res_null[f] = (*vf).null;
                    st.res[f] = if (*vf).null {
                        0
                    } else {
                        let wx = (*st.spec).winx;
                        c_try(|| sift_agg_winx_datum(wx, f as i32, vf))?
                    };
                }
                let res_copy = st.res.clone();
                let null_copy = st.res_null.clone();
                window_put(st, tag, &res_copy, &null_copy)
            })();
            mcxt_switch(old);
            r
        });
    }
}

unsafe fn release_handle<T>(
    slot: &mut *mut T,
    close: unsafe extern "C" fn(*mut T),
) -> Result<(), SiftError> {
    let p = core::mem::replace(slot, ptr::null_mut());
    if !p.is_null() {
        // SAFETY: `p` is a live handle closed under `c_try`.
        unsafe { c_try(|| close(p))? };
    }
    Ok(())
}

unsafe fn window_release(st: &mut WindowState) -> Result<(), SiftError> {
    // SAFETY: releases active window executor handles and run memory context.
    unsafe {
        if !st.run.is_null() {
            sift_agg_window_close(core::mem::replace(&mut st.run, ptr::null_mut()).cast());
        }
        release_handle(&mut st.winx, sift_agg_winx_close)?;
        release_handle(&mut st.parallel, sift_agg_par_win_close)?;
        release_handle(&mut st.carry, sift_win_carry_free)?;
        let sp = &raw mut st.src;
        let cp = &raw mut st.cx;
        c_try(|| sift_agg_release_src_cx(sp, cp))?;
        st.started = false;
        st.done = false;
        st.stats = CSiftWinStats::default();
        Ok(())
    }
}

unsafe fn window_start(st: &mut WindowState, estate: *mut c_void) -> Result<(), SiftError> {
    // SAFETY: opens source, compiles spec/quals/filters, and initializes execution engine.
    unsafe {
        let mut csf = [0u64; 9];
        fast(18, p_u64(st.node), p_u64(csf.as_mut_ptr()), 0);
        let qcx: *mut HostMemCtx = u64_p(csf[5]);
        let snap: *mut c_void = u64_p(csf[6]);
        let params: *mut c_void = u64_p(csf[7]);
        let ints = list_nth_ptr(st.priv_, 0);
        let is_table = list_nth_i32(ints, 6) != 0;
        let oid = list_nth_i32(ints, 0) as u32;
        let mut inp: CSiftAggInput = core::mem::zeroed();
        let source = c_try(|| sift_agg_source_open(oid, is_table, 1, (&raw mut inp).cast()))?;
        c_try(|| sift_agg_source_enter(source, is_table, snap))?;
        st.cx = c_try(|| sift_mem_allocset_create(qcx.cast(), c"sift agg run".as_ptr()))?.cast();
        st.started = true;
        sift_agg_input_bind((&raw mut inp).cast(), estate);
        c_try(|| sift_agg_source_close(source, is_table, 0))?;
        let mut quals: CSiftAggSplitQuals = core::mem::zeroed();
        let old = mcxt_switch(st.cx);
        let comp = (|| -> Result<bool, SiftError> {
            if !build_window_spec(st.priv_, &raw mut inp, params, st.spec)? {
                return Ok(false);
            }
            let rti = (*st.spec).rti;
            let cx = st.cx;
            if !c_try(|| {
                sift_agg_split_quals(
                    cx.cast(),
                    ptr::null_mut(),
                    st.quals,
                    rti,
                    params,
                    (&raw mut inp).cast(),
                    (&raw mut quals).cast(),
                )
            })? {
                return Ok(false);
            }
            if !(*st.spec).winx.is_null() {
                let nf = (*(*st.spec).winx).spec.nfilters.max(0) as usize;
                st.filters = palloc0(nf.max(1) * 41616)?;
                if !sift_agg_winx_filters(
                    cx,
                    list_nth_ptr(st.priv_, PRIV_FUNCS),
                    rti,
                    params,
                    &raw mut inp,
                    st.filters,
                ) {
                    return Ok(false);
                }
            }
            Ok(true)
        })();
        mcxt_switch(old);
        let compiled = comp?;
        invariant_check(
            compiled,
            &format!(
                "the window scan of relation {} is not compiled",
                (*st.spec).indexoid
            ),
        )?;
        if (*st.spec).empty {
            st.done = true;
            return Ok(());
        }
        st.carry = if !(*st.spec).winx.is_null() {
            ptr::null_mut()
        } else {
            let cx = st.cx;
            let bgt = sift_work_budget() / 4;
            let av = st.attvar.as_ptr();
            let na = st.attvar.len() as i32;
            c_try(|| {
                sift_win_carry_open(cx.cast(), (&raw const inp).cast_mut().cast(), av, na, bgt)
            })?
        };
        let mut open_in = inp;
        c_try(|| {
            sift_agg_split_quals_columns((&raw mut open_in).cast(), (&raw const quals).cast())
        })?;
        let sorted = !(*st.spec).partsort || (!(*st.spec).regroup && (*st.spec).win.n_part > 0);
        let qm = if quals.has_machine {
            quals.machine.as_ptr().cast::<c_void>()
        } else {
            ptr::null()
        };
        let raw_src = c_try(|| sift_agg_rel_open(estate, (&raw const open_in).cast(), qm, sorted))?;
        let cx = st.cx;
        st.src = c_try(|| {
            sift_agg_source_over_quals(
                cx.cast(),
                raw_src,
                (&raw const open_in).cast(),
                (&raw const quals).cast(),
            )
        })?
        .cast();
        if (*st.spec).regroup {
            let src = st.src;
            let sp = st.spec;
            let bgt = sift_work_budget() / 2;
            st.src = c_try(|| sift_win_regroup_over(cx, src, &raw mut inp, sp, bgt))?;
        }
        if sift_agg_par_win_wanted(st.spec, &raw const inp) {
            let src = st.src;
            let sp = st.spec;
            let ca = st.carry;
            let st_ptr: *mut c_void = (st as *mut WindowState).cast();
            st.parallel = c_try(|| {
                sift_agg_par_win_open(
                    cx,
                    sp,
                    &raw const inp,
                    src,
                    ca.cast(),
                    window_emit_vals_cb,
                    st_ptr,
                )
            })?;
            return Ok(());
        }
        if (*st.spec).partsort {
            sift_agg_window_partsort(st.spec, (&raw const inp).cast());
            let src = st.src;
            let ps = &raw const (*st.spec).ps;
            st.src = sift_win_partsort_open(cx, src, ps)?;
        }
        let src = st.src;
        let st_ptr: *mut c_void = (st as *mut WindowState).cast();
        if !(*st.spec).winx.is_null() {
            let wx = (*st.spec).winx;
            let pslot = (*st.spec).part_slot;
            let oslot = (*st.spec).ord_slot;
            let filt = st.filters;
            st.winx = c_try(|| {
                sift_agg_winx_open(cx, wx, pslot, oslot, src, filt, winx_emit_cb, st_ptr)
            })?;
        } else {
            let sp = st.spec;
            let ca = st.carry;
            st.run = c_try(|| {
                sift_agg_window_open(
                    cx.cast(),
                    sp.cast(),
                    src.cast(),
                    ca.cast(),
                    window_emit_cb as *mut c_void,
                    st_ptr,
                )
            })?;
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_begin(
    node: *mut c_void,
    _estate: *mut c_void,
    _eflags: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let mut csf = [0u64; 9];
            fast(18, p_u64(node), p_u64(csf.as_mut_ptr()), 0);
            let priv_: *mut c_void = u64_p(csf[0]);
            let qcx: *mut HostMemCtx = u64_p(csf[5]);
            let tlist = list_nth_ptr(priv_, 1);
            let funcs = list_nth_ptr(priv_, PRIV_FUNCS);
            let quals = if list_len(priv_) > PRIV_QUALS {
                list_nth_ptr(priv_, PRIV_QUALS)
            } else {
                ptr::null_mut()
            };
            let spec = mcxt_alloc_aligned(
                mcxt_cur(),
                size_of::<CSiftAggWindowSpec>(),
                align_of::<CSiftAggWindowSpec>(),
                true,
            )?
            .cast::<CSiftAggWindowSpec>();
            let row_cx = mcxt_create_small(qcx, c"sift window row")?;
            let nt = list_len(tlist) as usize;
            let nf = list_len(funcs) as usize;
            let mut attnos = Vec::with_capacity(nt);
            let mut attvar = Vec::with_capacity(nt);
            let mut entry = vec![-1i32; nt];
            for (i, ent) in entry.iter_mut().enumerate() {
                let te = list_nth_ptr(tlist, i as i32);
                let expr: *mut c_void = u64_p(node_fields(8, te)?[0]);
                if node_tag(expr) == PWT_TAG_VAR {
                    let vatt = node_fields(0, expr)?[1] as i64 as i16;
                    *ent = attnos.len() as i32;
                    attvar.push(expr as *const c_void);
                    attnos.push(vatt);
                } else {
                    for f in 0..nf {
                        let wf = list_nth_ptr(funcs, f as i32);
                        if c_try(|| equal(wf, expr))? {
                            *ent = -1 - (f as i32);
                            break;
                        }
                    }
                }
            }
            let st = Box::new(WindowState {
                node,
                priv_,
                quals,
                spec,
                cx: ptr::null_mut(),
                src: ptr::null_mut(),
                run: ptr::null_mut(),
                winx: ptr::null_mut(),
                parallel: ptr::null_mut(),
                row_cx,
                filters: ptr::null_mut(),
                fetched: vec![0u64; nt],
                fnull: vec![false; nt],
                res: vec![0u64; nf],
                res_null: vec![false; nf],
                attnos,
                attvar,
                carry: ptr::null_mut(),
                entry,
                stats: CSiftWinStats::default(),
                started: false,
                done: false,
            });
            fast(16, p_u64(node), 1, p_u64(Box::into_raw(st)));
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_next(
    ss: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<WindowState>(fast(16, p_u64(ss), 0, 0));
            check_interrupts()?;
            let mut csf = [0u64; 9];
            fast(18, p_u64(ss), p_u64(csf.as_mut_ptr()), 0);
            if !st.started {
                window_start(st, u64_p(csf[2]))?;
            }
            let slot: *mut c_void = u64_p(csf[1]);
            fast(6, p_u64(slot), 0, 0);
            c_try(|| MemoryContextReset(st.row_cx.cast()))?;
            if st.done {
                *slot_out = ptr::null_mut();
                return Ok(());
            }
            let more = if !st.winx.is_null() {
                let wx = st.winx;
                let stp = &raw mut st.stats;
                c_try(|| sift_agg_winx_step(wx, stp))?
            } else if !st.parallel.is_null() {
                let pw = st.parallel;
                c_try(|| sift_agg_par_win_step(pw))?
            } else {
                let run = st.run;
                c_try(|| sift_agg_window_step(run))?
            };
            st.done = !more;
            *slot_out = if st.done { ptr::null_mut() } else { slot };
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_end(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let p: *mut WindowState = u64_p(fast(16, p_u64(node), 0, 0));
            if p.is_null() {
                return Ok(());
            }
            fast(16, p_u64(node), 1, 0);
            let mut st = Box::from_raw(p);
            let r = window_release(&mut st);
            let rcx = st.row_cx;
            let _ = c_try(|| MemoryContextDelete(rcx.cast()));
            r
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_rescan(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<WindowState>(fast(16, p_u64(node), 0, 0));
            window_release(st)?;
            c_try(|| MemoryContextReset(st.row_cx.cast()))?;
            let _ = pg_op(11, &[p_u64(node)])?;
            Ok(())
        })
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_pwt_win_explain(
    node: *mut c_void,
    _anc: *mut c_void,
    es: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: runs inside `run_ffi`.
    unsafe {
        run_ffi(err, || {
            let st = &*u64_p::<WindowState>(fast(16, p_u64(node), 0, 0));
            let s = if !st.run.is_null() {
                &*sift_agg_window_stats(st.run.cast()).cast::<CSiftWinStats>()
            } else if !st.parallel.is_null() {
                &*sift_agg_par_win_stats(st.parallel)
            } else {
                &st.stats
            };
            let ints = list_nth_ptr(st.priv_, 0);
            let oid = list_nth_i32(ints, 0) as u32;
            let is_tbl = list_nth_i32(ints, 6) != 0;
            c_try(|| sift_agg_explain_index(es, oid, is_tbl))?;
            if st.started {
                let flags = fast(19, p_u64(es), 0, 0);
                c_try(|| {
                    sift_agg_explain_count(es, c"Input Rows".as_ptr(), s.rows_in as i64);
                    sift_agg_explain_count(es, c"Output Rows".as_ptr(), s.rows_out as i64);
                    sift_agg_explain_count(
                        es,
                        c"Window Partitions Skipped".as_ptr(),
                        s.skips as i64,
                    );
                })?;
                if !st.parallel.is_null() {
                    let th = sift_agg_par_win_threads(st.parallel);
                    c_try(|| {
                        sift_agg_explain_count(es, c"Execution Threads".as_ptr(), i64::from(th))
                    })?;
                }
                if (*st.spec).regroup && !(*st.spec).partsort {
                    c_try(|| ExplainPropertyBool(c"Window Regroup Spilled".as_ptr(), true, es))?;
                }
                if (flags & 1) != 0 && (s.dict_hits > 0 || s.dict_entries > 0) {
                    c_try(|| {
                        sift_agg_explain_count(
                            es,
                            c"Window Dict Hits".as_ptr(),
                            s.dict_hits as i64,
                        );
                        sift_agg_explain_count(
                            es,
                            c"Window Dict Entries".as_ptr(),
                            s.dict_entries as i64,
                        );
                    })?;
                }
            }
            Ok(())
        })
    }
}
