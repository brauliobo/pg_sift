use crate::abi::handles::CSiftWinCarry;
use crate::abi::handles::{sift_win_carry_free, sift_win_carry_open, sift_win_carry_take};
use crate::abi::par::PWT_TAG_VAR;
use crate::abi::pg_leaves::opaque;
use crate::abi::pg_leaves::{
    ExplainPropertyBool, c_try, check_interrupts, equal, fast_clear, fast_flags, fast_scan,
    fast_set_state, fast_state, fast_store, fast_tuple, invariant_check, list_len, list_nth_i32,
    list_nth_ptr, mcxt_alloc_aligned, mcxt_create_small, mcxt_cur, mcxt_switch, node_fields,
    node_tag, p_u64, palloc0, pg_op, pwt_pg_entry, sift_agg_release_src_cx, sift_win_partsort_open,
    sift_work_budget, u64_p,
};
use crate::abi::win_topn::CSiftAggSplitQuals;
use crate::guard::run_ffi;
use crate::host::sift_agg_input_bind;
use crate::host::{
    sift_agg_explain_count, sift_agg_explain_index, sift_agg_numeric_nan, sift_agg_rel_open,
    sift_agg_source_close, sift_agg_source_enter, sift_agg_source_open, sift_agg_source_over_quals,
    sift_agg_split_quals, sift_agg_split_quals_columns, sift_agg_window_datum,
    sift_agg_window_open, sift_agg_window_step, sift_mem_allocset_create,
};
use crate::par::win_run::{
    CSiftAggParWinRun, sift_agg_par_win_close, sift_agg_par_win_open, sift_agg_par_win_stats,
    sift_agg_par_win_step, sift_agg_par_win_threads, sift_agg_par_win_wanted,
};
use crate::pg::externs::MemoryContextReset;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::{CSiftAggWindowSpec, sift_agg_window_partsort};
use crate::win::datebin::CSiftWinxVal;
use crate::win::partsort::CSiftAggSource;
use crate::win::plan_exports::{sift_agg_window_close, sift_agg_window_stats};
use crate::win::plan_node::*;
use crate::win::regroup_run::sift_win_regroup_over;
use crate::win::stream_abi::{CSiftWinStats, CSiftWinVal};
use crate::win::winx_glue::{
    CSiftAggWinxRun, SiftAggWinxOpenArgs, sift_agg_winx_close, sift_agg_winx_datum,
    sift_agg_winx_filters, sift_agg_winx_open, sift_agg_winx_step,
};
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
/* ---- Executor (WindowState) ---- */
struct WindowState {
    node: *mut u8,
    priv_: *mut PgList,
    quals: *mut PgList,
    spec: *mut CSiftAggWindowSpec,
    cx: *mut HostMemCtx,
    src: *mut CSiftAggSource,
    run: *mut u8,
    winx: *mut CSiftAggWinxRun,
    parallel: *mut CSiftAggParWinRun,
    row_cx: *mut HostMemCtx,
    filters: *mut u8,
    attnos: Vec<i16>,
    attvar: Vec<*const u8>,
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
fn window_put(
    st: &mut WindowState,
    tag: u64,
    res: &[u64],
    res_null: &[bool],
) -> Result<(), SiftError> {
    unsafe {
        let mut csf = [0u64; 9];
        fast_scan(opaque(st.node), opaque(csf.as_mut_ptr()));
        let slot: *mut u8 = u64_p(csf[1]);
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
        fast_tuple(opaque(slot), opaque(tsf.as_mut_ptr()));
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
        fast_store(opaque(slot));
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
unsafe fn release_handle<T>(slot: &mut *mut T, close: unsafe fn(*mut T)) -> Result<(), SiftError> {
    let p = core::mem::replace(slot, ptr::null_mut());
    if !p.is_null() {
        unsafe { c_try(|| close(p))? };
    }
    Ok(())
}
fn window_release(st: &mut WindowState) -> Result<(), SiftError> {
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
unsafe fn window_start(
    st: &mut WindowState,
    estate: *mut sift_abi::PgExecutorState,
) -> Result<(), SiftError> {
    unsafe {
        let mut csf = [0u64; 9];
        fast_scan(opaque(st.node), opaque(csf.as_mut_ptr()));
        let qcx: *mut HostMemCtx = u64_p(csf[5]);
        let snap: *mut sift_abi::HostSnap = u64_p(csf[6]);
        let params: *mut u8 = u64_p(csf[7]);
        let ints = list_nth_ptr(st.priv_, 0);
        let is_table = list_nth_i32(ints.cast(), 6) != 0;
        let oid = list_nth_i32(ints.cast(), 0) as u32;
        let mut inp: CSiftAggInput = core::mem::zeroed();
        let source = c_try(|| sift_agg_source_open(oid, is_table, 1, (&raw mut inp).cast()))?;
        c_try(|| sift_agg_source_enter(source, is_table, snap))?;
        st.cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?.cast();
        st.started = true;
        sift_agg_input_bind(&raw mut inp, estate);
        c_try(|| sift_agg_source_close(source, is_table, 0))?;
        let mut quals: CSiftAggSplitQuals = core::mem::zeroed();
        let old = mcxt_switch(st.cx);
        let comp = (|| -> Result<bool, SiftError> {
            if !build_window_spec(st.priv_, &raw mut inp, params.cast(), st.spec)? {
                return Ok(false);
            }
            let (rti, cx) = ((*st.spec).rti, st.cx);
            if !c_try(|| {
                sift_agg_split_quals(
                    cx.cast(),
                    ptr::null_mut(),
                    st.quals,
                    rti,
                    params.cast(),
                    (&raw mut inp).cast(),
                    (&raw mut quals).cast(),
                )
            })? {
                return Ok(false);
            }
            if !(*st.spec).winx.is_null() {
                let nf = (*(*st.spec).winx).spec.nfilters.max(0) as usize;
                st.filters = palloc0(nf.max(1) * 41616)?.cast();
                if !sift_agg_winx_filters(
                    cx,
                    list_nth_ptr(st.priv_, PRIV_FUNCS).cast(),
                    rti,
                    params.cast(),
                    &raw mut inp,
                    st.filters.cast(),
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
            let (av, na) = (st.attvar.as_ptr(), st.attvar.len() as i32);
            c_try(|| {
                sift_win_carry_open(cx, (&raw const inp).cast_mut().cast(), av.cast(), na, bgt)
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
        let raw_src =
            c_try(|| sift_agg_rel_open(estate, (&raw const open_in).cast(), qm.cast(), sorted))?;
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
            let (src, sp) = (st.src, st.spec);
            let bgt = sift_work_budget() / 2;
            st.src = c_try(|| sift_win_regroup_over(cx, src, &raw mut inp, sp, bgt))?;
        }
        if sift_agg_par_win_wanted(st.spec, &raw const inp) {
            let (src, sp, ca) = (st.src, st.spec, st.carry);
            let st_ptr: *mut u8 = core::ptr::from_mut(st).cast();
            st.parallel = c_try(|| {
                sift_agg_par_win_open(
                    cx,
                    sp,
                    &raw const inp,
                    src,
                    ca.cast(),
                    window_emit_vals_cb,
                    st_ptr.cast(),
                )
            })?;
            return Ok(());
        }
        if (*st.spec).partsort {
            sift_agg_window_partsort(st.spec, &raw const inp);
            let src = st.src;
            let ps = &raw const (*st.spec).ps;
            st.src = sift_win_partsort_open(cx, src, ps)?;
        }
        let src = st.src;
        let st_ptr: *mut u8 = core::ptr::from_mut(st).cast();
        if !(*st.spec).winx.is_null() {
            let (wx, pslot) = ((*st.spec).winx, (*st.spec).part_slot);
            let (oslot, filt) = ((*st.spec).ord_slot, st.filters);
            st.winx = c_try(|| {
                sift_agg_winx_open(SiftAggWinxOpenArgs {
                    cx,
                    w: wx,
                    part_slot: pslot,
                    ord_slot: oslot,
                    src,
                    filters: filt.cast_const().cast(),
                    emit: winx_emit_cb,
                    emit_arg: st_ptr.cast(),
                })
            })?;
        } else {
            let (sp, ca) = (st.spec, st.carry);
            st.run = (c_try(|| {
                sift_agg_window_open(
                    cx.cast(),
                    sp.cast(),
                    src.cast(),
                    ca.cast(),
                    (window_emit_cb as *mut u8).cast(),
                    st_ptr.cast(),
                )
            })?)
            .cast();
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_rs_pwt_win_begin(
    node: *mut c_void,
    _estate: *mut c_void,
    _eflags: c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let mut csf = [0u64; 9];
            fast_scan(opaque(node), opaque(csf.as_mut_ptr()));
            let priv_: *mut PgList = u64_p(csf[0]);
            let qcx: *mut HostMemCtx = u64_p(csf[5]);
            let tlist = list_nth_ptr(priv_, 1);
            let funcs = list_nth_ptr(priv_, PRIV_FUNCS);
            let quals = if list_len(priv_) > WIN_PRIV_QUALS {
                list_nth_ptr(priv_, WIN_PRIV_QUALS)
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
            let nt = list_len(tlist.cast()) as usize;
            let nf = list_len(funcs.cast()) as usize;
            let mut attnos = Vec::with_capacity(nt);
            let mut attvar = Vec::with_capacity(nt);
            let mut entry = vec![-1i32; nt];
            for (i, ent) in entry.iter_mut().enumerate() {
                let te = list_nth_ptr(tlist.cast(), i as i32);
                let expr: *mut u8 = u64_p(node_fields(8, te)?[0]);
                if node_tag(expr.cast()) == PWT_TAG_VAR {
                    let vatt = node_fields(0, expr)?[1] as i64 as i16;
                    *ent = attnos.len() as i32;
                    attvar.push(expr as *const u8);
                    attnos.push(vatt);
                } else {
                    for f in 0..nf {
                        let wf = list_nth_ptr(funcs.cast(), f as i32);
                        if c_try(|| equal(wf.cast(), expr.cast()))? {
                            *ent = -1 - (f as i32);
                            break;
                        }
                    }
                }
            }
            let st = Box::new(WindowState {
                node: node.cast(),
                priv_,
                quals: quals.cast(),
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
            fast_set_state(opaque(node), opaque(Box::into_raw(st)));
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_pwt_win_next(
    ss: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<WindowState>(fast_state(opaque(ss)));
            check_interrupts()?;
            let mut csf = [0u64; 9];
            fast_scan(opaque(ss), opaque(csf.as_mut_ptr()));
            if !st.started {
                window_start(st, u64_p(csf[2]))?;
            }
            let slot: *mut u8 = u64_p(csf[1]);
            fast_clear(opaque(slot));
            c_try(|| MemoryContextReset(st.row_cx))?;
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
                c_try(|| sift_agg_window_step(run.cast()))?
            };
            st.done = !more;
            *slot_out = if st.done {
                ptr::null_mut()
            } else {
                slot.cast()
            };
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_pwt_win_end(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let p: *mut WindowState = u64_p(fast_state(opaque(node)));
            if p.is_null() {
                return Ok(());
            }
            fast_set_state(opaque(node), u64_p(0));
            let mut st = Box::from_raw(p);
            let r = window_release(&mut st);
            let rcx = st.row_cx;
            let _ = c_try(|| MemoryContextDelete(rcx));
            r
        })
    }
}
pub unsafe extern "C" fn sift_rs_pwt_win_rescan(
    node: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let st = &mut *u64_p::<WindowState>(fast_state(opaque(node)));
            window_release(st)?;
            c_try(|| MemoryContextReset(st.row_cx))?;
            let _ = pg_op(11, &[p_u64(node)])?;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_pwt_win_explain(
    node: *mut c_void,
    _anc: *mut c_void,
    es: *mut sift_abi::PgExplainState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        run_ffi(err, || {
            let st = &*u64_p::<WindowState>(fast_state(opaque(node)));
            let s = if !st.run.is_null() {
                &*sift_agg_window_stats(st.run.cast()).cast::<CSiftWinStats>()
            } else if !st.parallel.is_null() {
                &*sift_agg_par_win_stats(st.parallel)
            } else {
                &st.stats
            };
            let ints = list_nth_ptr(st.priv_, 0);
            let oid = list_nth_i32(ints.cast(), 0) as u32;
            let is_tbl = list_nth_i32(ints.cast(), 6) != 0;
            c_try(|| sift_agg_explain_index(es, oid, is_tbl))?;
            if st.started {
                let flags = fast_flags(opaque(es));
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
                    let th = sift_agg_par_win_threads(&*st.parallel);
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
