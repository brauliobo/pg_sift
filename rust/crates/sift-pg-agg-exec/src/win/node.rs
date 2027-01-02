use crate::abi::handles::{CSiftWinCarry, sift_win_carry_free, sift_win_carry_open, sift_win_carry_take};
use crate::abi::par::PWT_TAG_VAR;
use crate::abi::pg_leaves::{
    c_try, check_interrupts, equal, fast_flags, fast_scan, fast_set_state, fast_state, invariant_check, list_iter_ptr,
    list_len, list_nth_i32, list_nth_ptr, mcxt_alloc_aligned, mcxt_create_small, mcxt_cur, node_fields, node_tag,
    pwt_pg_entry, sift_agg_release_src_cx, sift_pwt_rescan, sift_win_partsort_open, sift_work_budget, u64_p,
};
use crate::abi::win_topn::CSiftAggSplitQuals;
use crate::guard::run_ffi;
use crate::host::sift_agg_input_bind;
use crate::host::{
    sift_agg_explain_count, sift_agg_explain_index, sift_agg_numeric_nan, sift_agg_rel_open, sift_agg_source_close,
    sift_agg_source_enter, sift_agg_source_open, sift_agg_source_over_quals, sift_agg_split_quals,
    sift_agg_split_quals_columns, sift_agg_window_datum, sift_agg_window_step, sift_mem_allocset_create,
};
use crate::par::win_run::{
    CSiftAggParWinRun, sift_agg_par_win_close, sift_agg_par_win_open, sift_agg_par_win_stats, sift_agg_par_win_step,
    sift_agg_par_win_threads, sift_agg_par_win_wanted,
};
use crate::pg::externs::MemoryContextReset;
use crate::shared::plan::expr_lower::CSiftAggInput;
use crate::unnest::leaf::{CSiftAggWindowSpec, sift_agg_window_partsort};
use crate::win::partsort::CSiftAggSource;
use crate::win::plan_node::*;
use crate::win::regroup_run::sift_win_regroup_over;
use crate::win::stream_abi::{CSiftWinStats, CSiftWinVal, CSiftWindowExec};
use crate::win::stream_step::sift_window_free;
use crate::win::winx_glue::{WinxRun, sift_agg_winx_datum, sift_agg_winx_filters};
use core::ffi::{c_int, c_void};
use core::mem::{align_of, size_of};
use core::ptr;
use sift_abi::{HostMemCtx, PgExecutorState, PgList, SiftErrBuf, SiftStatus};
use sift_host::SiftError;
use sift_pg_base::abi::externs::MemoryContextDelete;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::pg::borrow::PgRefOpt;
use sift_pg_base::pg::explain::Explain;

use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::executor::Slot;
use sift_pg_base::pg::planner::live;
use sift_pg_base::pg::{McxtOps, McxtRef};
#[repr(C)]
struct ApWindowInput {
    spec: *const CSiftAggWindowSpec,
    source: *mut CSiftAggSource,
    carry: *mut CSiftWinCarry,
}
unsafe extern "C" {
    fn sift_ap_window_run(
        context: *mut HostMemCtx,
        input: &ApWindowInput,
        emit: unsafe extern "C" fn(*mut c_void, *const u8),
        arg: *mut c_void,
        out: &mut *mut c_void,
        err: &mut SiftErrBuf,
    ) -> SiftStatus;
}
struct WindowRun(ptr::NonNull<*mut CSiftWindowExec>);
impl WindowRun {
    fn stats(&self) -> &CSiftWinStats {
        unsafe { &(**self.0.as_ref()).st }
    }
    fn close(self) {
        unsafe {
            if let Some(w) = sift_pg_base::pg::PgBox::from_raw(*self.0.as_ref()) {
                sift_window_free(w);
            }
            crate::pg::externs::sift_par_host_pfree(self.0.as_ptr().cast());
        }
    }
}
struct WindowState {
    node: *mut u8,
    priv_: *mut PgList,
    quals: *mut PgList,
    spec: *mut CSiftAggWindowSpec,
    cx: *mut HostMemCtx,
    src: *mut CSiftAggSource,
    run: Option<WindowRun>,
    winx: Option<WinxRun>,
    parallel: *mut CSiftAggParWinRun,
    row_cx: *mut HostMemCtx,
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
fn window_put(st: &mut WindowState, tag: u64) -> Result<(), SiftError> {
    unsafe {
        let csf = fast_scan(&*st.node.cast());
        let slot = &*u64_p::<sift_abi::HostSlot>(csf[1]);
        let nattrs = st.attnos.len() as i32;
        let have = if nattrs == 0 {
            true
        } else if !st.carry.is_null()
            && c_try(|| sift_win_carry_take(&mut *st.carry, tag, &mut st.fetched, &mut st.fnull))?
        {
            true
        } else {
            let fetch_fn = sift_pg_base::guard::require_cb((*st.src).fetch, "fetch")?;
            let src = st.src;
            c_try(|| fetch_fn(src, tag, st.attnos.as_ptr(), nattrs, st.fetched.as_mut_ptr(), st.fnull.as_mut_ptr()))?
        };
        invariant_check(
            have,
            &format!("a row of the window scan of relation {} has no columns to fetch", (*st.spec).indexoid),
        )?;
        slot.store(|vals, nulls| {
            for (i, &e) in st.entry.iter().take(vals.len()).enumerate() {
                let (v, n) = if e >= 0 {
                    (st.fetched[e as usize], st.fnull[e as usize])
                } else {
                    let f = (-1 - e) as usize;
                    (st.res[f], st.res_null[f])
                };
                vals[i].set(v as usize);
                nulls[i].set(n);
            }
        })?;
        Ok(())
    }
}
fn emit_res(
    st: &mut WindowState,
    tag: u64,
    vals_s: &[CSiftWinVal],
    nulls_s: &[bool],
    nans_s: &[bool],
) -> Result<(), SiftError> {
    unsafe {
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
        let nf = (*st.spec).win.n_funcs as usize;
        for f in 0..nf {
            st.res_null[f] = nulls_s[f];
            st.res[f] = if st.res_null[f] {
                0
            } else if !nans_s.is_empty() && nans_s[f] {
                c_try(|| sift_agg_numeric_nan())? as u64
            } else {
                let mut vf = vals_s[f];
                c_try(|| {
                    sift_agg_window_datum(
                        PgRef::from_raw(st.spec.cast()),
                        f as i32,
                        PgRef::from_raw((&raw mut vf).cast()),
                    )
                })?
            };
        }
        window_put(st, tag)
    }
}
unsafe extern "C" fn window_emit_vals_cb(arg: *mut c_void, tag: u64, val: *const CSiftWinVal, nulls: *const bool) {
    unsafe {
        pwt_pg_entry(|| {
            let st = &mut *arg.cast::<WindowState>();
            let nf = (*st.spec).win.n_funcs as usize;
            emit_res(st, tag, opt_slice(val, nf), opt_slice(nulls, nf), &[])
        });
    }
}
unsafe extern "C" fn window_emit_cb(arg: *mut c_void, row: *const u8) {
    unsafe {
        pwt_pg_entry(|| {
            let st = &mut *arg.cast::<WindowState>();
            let nf = (*st.spec).win.n_funcs as usize;
            let tag = core::ptr::read_unaligned(row.cast::<u64>());
            let res = row.add(16).cast::<CSiftWinVal>();
            let flags = res.add(nf).cast::<bool>();
            emit_res(st, tag, opt_slice(res, nf), opt_slice(flags, nf), opt_slice(flags.add(nf), nf))
        });
    }
}
fn window_release(st: &mut WindowState) -> Result<(), SiftError> {
    unsafe {
        if let Some(run) = st.run.take() {
            run.close();
        }
        if let Some(run) = st.winx.take() {
            run.close()?;
        }
        if let Some(parallel) = core::mem::replace(&mut st.parallel, ptr::null_mut()).as_mut() {
            c_try(|| sift_agg_par_win_close(parallel))?;
        }
        if let Some(carry) = core::mem::replace(&mut st.carry, ptr::null_mut()).as_mut() {
            c_try(|| sift_win_carry_free(carry))?;
        }
        c_try(|| sift_agg_release_src_cx(&mut st.src, &mut st.cx))?;
        st.started = false;
        st.done = false;
        st.stats = CSiftWinStats::default();
        Ok(())
    }
}
fn window_start(st: &mut WindowState, estate: PgRef<'_, PgExecutorState>) -> Result<(), SiftError> {
    let st_ptr = ptr::from_mut(st);
    unsafe {
        let mut filters = &mut [][..];
        let mut inp: CSiftAggInput = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut quals: CSiftAggSplitQuals = sift_pg_base::zero::FromZeros::new_zeroed();
        let cx = {
            let csf = fast_scan(&*st.node.cast());
            let qcx: *mut HostMemCtx = u64_p(csf[5]);
            let snap: *mut sift_abi::HostSnap = u64_p(csf[6]);
            let params: *mut u8 = u64_p(csf[7]);
            let ints = list_nth_ptr(st.priv_.cast::<PgList>().as_ref(), 0);
            let is_table = list_nth_i32(ints.cast::<PgList>().as_ref(), 6) != 0;
            let oid = list_nth_i32(ints.cast::<PgList>().as_ref(), 0) as u32;
            let source = c_try(|| sift_agg_source_open(oid, is_table, 1, (&raw mut inp).cast()))?;
            c_try(|| sift_agg_source_enter(source, is_table, snap))?;
            st.cx = c_try(|| sift_mem_allocset_create(qcx, c"sift agg run".as_ptr()))?.cast();
            st.started = true;
            sift_agg_input_bind(&raw mut inp, estate.as_ptr());
            c_try(|| sift_agg_source_close(source, is_table, 0))?;
            let _old_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.cx);
            let comp = (|| -> Result<bool, SiftError> {
                let priv_ref: PgListRef<'_, c_void> = PgListRef::from_raw(st.priv_.cast());
                if !build_window_spec(priv_ref, &mut inp, PgRef::from_raw(params.cast()), &mut *st.spec)? {
                    return Ok(false);
                }
                let (rti, cx) = ((*st.spec).rti, st.cx);
                if !c_try(|| {
                    sift_agg_split_quals(
                        PgRef::from_raw(cx.cast()),
                        None,
                        PgListRef::from_raw(st.quals.cast()),
                        rti,
                        PgRef::from_raw(params.cast()),
                        PgRef::from_raw((&raw mut inp).cast()),
                        PgRef::from_raw((&raw mut quals).cast()),
                    )
                })? {
                    return Ok(false);
                }
                if !(*st.spec).winx.is_null() {
                    let nf = (*(*st.spec).winx).spec.nfilters.max(0) as usize;
                    filters = McxtRef::from_raw(cx).alloc_zeroed_slice(nf)?;
                    let funcs_ref: PgListRef<'_, c_void> =
                        PgListRef::from_raw(list_nth_ptr(st.priv_.as_ref(), PRIV_FUNCS as c_int).cast());
                    if !sift_agg_winx_filters(
                        McxtRef::from_raw(cx),
                        funcs_ref,
                        rti,
                        PgRef::from_raw(params.cast()),
                        &mut inp,
                        filters,
                    )? {
                        return Ok(false);
                    }
                }
                Ok(true)
            })();
            drop(_old_mcxt);
            let compiled = comp?;
            invariant_check(compiled, &format!("the window scan of relation {} is not compiled", (*st.spec).indexoid))?;
            if (*st.spec).empty {
                st.done = true;
                return Ok(());
            }
            st.carry = if !(*st.spec).winx.is_null() {
                ptr::null_mut()
            } else {
                let cx = st.cx;
                let bgt = sift_work_budget() / 4;
                let av = opt_slice(st.attvar.as_ptr().cast(), st.attvar.len());
                c_try(|| sift_win_carry_open(&mut *cx, &mut inp, av, bgt))?
            };
            let mut open_in = inp;
            sift_agg_split_quals_columns(
                PgRef::from_raw((&raw mut open_in).cast()),
                PgRef::from_raw((&raw const quals).cast()),
            )?;
            let sorted = !(*st.spec).partsort || (!(*st.spec).regroup && (*st.spec).win.n_part > 0);
            let qm = if quals.has_machine { quals.machine.as_ptr().cast::<c_void>() } else { ptr::null() };
            let raw_src = c_try(|| sift_agg_rel_open(estate.as_ptr(), (&raw const open_in).cast(), qm.cast(), sorted))?;
            let cx = st.cx;
            st.src = c_try(|| {
                sift_agg_source_over_quals(
                    PgRef::from_raw(cx.cast()),
                    PgRef::from_raw(raw_src.cast()),
                    &*(&raw const open_in).cast(),
                    PgRef::from_raw((&raw const quals).cast()),
                )
            })?
            .cast();
            if (*st.spec).regroup {
                let src_ref = PgRef::from_raw(st.src).ok_or_else(|| SiftError::invariant("missing regroup src"))?;
                let sp = &mut *st.spec;
                let bgt = sift_work_budget() / 2;
                st.src = sift_win_regroup_over(McxtRef::from_raw(cx), src_ref, &mut inp, sp, bgt)?.as_ptr();
            }
            cx
        };
        if sift_agg_par_win_wanted(&*st.spec, &inp) {
            let (src, sp, ca) = (st.src, st.spec, st.carry);
            st.parallel = c_try(|| {
                sift_agg_par_win_open(
                    &mut *cx,
                    &*sp,
                    &inp,
                    &mut *src,
                    ca.cast::<crate::abi::handles::CSiftWinCarry>().as_mut(),
                    window_emit_vals_cb,
                    &mut *st_ptr,
                )
            })?;
            return Ok(());
        }
        if (*st.spec).partsort {
            sift_agg_window_partsort(st.spec, &raw const inp);
            let src = st.src;
            let ps = &(*st.spec).ps;
            st.src = sift_win_partsort_open(McxtRef::from_raw(cx), live(src)?, ps)?.as_ptr();
        }
        let src = st.src;
        if let Some(wx) = (*st.spec).winx.as_ref() {
            st.winx = Some(WinxRun::open(McxtRef::from_raw(cx), wx, inp.ncols as usize, filters)?);
        } else {
            let input = ApWindowInput { spec: st.spec, source: src, carry: st.carry };
            let mut run = ptr::null_mut();
            sift_pg_base::host_result!(sift_ap_window_run(cx, &input, window_emit_cb, st_ptr.cast(), &mut run))?;
            st.run = ptr::NonNull::new(run.cast()).map(WindowRun);
        }
        Ok(())
    }
}
pub extern "C" fn sift_rs_pwt_win_begin(
    node: Option<PgRef<'_, c_void>>,
    _estate: Option<PgRef<'_, c_void>>,
    _eflags: c_int,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let node = node.as_ptr();
    unsafe {
        run_ffi(err.as_ptr(), || {
            let csf = fast_scan(&*node.cast());
            let priv_: *mut PgList = u64_p(csf[0]);
            let qcx: *mut HostMemCtx = u64_p(csf[5]);
            let tlist = list_nth_ptr(priv_.as_ref(), 1);
            let funcs = list_nth_ptr(priv_.as_ref(), PRIV_FUNCS as c_int);
            let quals = if list_len(priv_.as_ref()) > WIN_PRIV_QUALS as c_int {
                list_nth_ptr(priv_.as_ref(), WIN_PRIV_QUALS as c_int)
            } else {
                ptr::null_mut()
            };
            let spec = mcxt_alloc_aligned(
                &*mcxt_cur().cast(),
                size_of::<CSiftAggWindowSpec>(),
                align_of::<CSiftAggWindowSpec>(),
                true,
            )?
            .cast::<CSiftAggWindowSpec>();
            let row_cx = mcxt_create_small(qcx.cast::<sift_abi::HostMemCtx>().as_ref(), c"sift window row")?;
            let nt = list_len(tlist.cast::<PgList>().as_ref()) as usize;
            let nf = list_len(funcs.cast::<PgList>().as_ref()) as usize;
            let mut attnos = Vec::with_capacity(nt);
            let mut attvar = Vec::with_capacity(nt);
            let mut entry = vec![-1i32; nt];
            for (ent, te) in entry.iter_mut().zip(list_iter_ptr::<u8>(tlist.cast())) {
                let expr: *mut u8 = u64_p(node_fields::target(live(te)?)[0]);
                if node_tag(PgRef::from_raw(expr.cast())) == PWT_TAG_VAR {
                    let vatt = node_fields::var(live(expr)?)[1] as i64 as i16;
                    *ent = attnos.len() as i32;
                    attvar.push(expr as *const u8);
                    attnos.push(vatt);
                } else {
                    for (f, wf) in list_iter_ptr::<u8>(funcs.cast()).take(nf).enumerate() {
                        if c_try(|| equal(wf.cast(), expr.cast()))? {
                            *ent = -1 - (f as i32);
                            break;
                        }
                    }
                }
            }
            let state = WindowState {
                node: node.cast(),
                priv_,
                quals: quals.cast(),
                spec,
                cx: ptr::null_mut(),
                src: ptr::null_mut(),
                run: None,
                winx: None,
                parallel: ptr::null_mut(),
                row_cx,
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
            };
            let (st, _) = sift_pg_base::pg::mcxt::pg_own_box(qcx, state)?;
            fast_set_state(&*node.cast(), st.expose_provenance());
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_pwt_win_next(
    ss: Option<PgRef<'_, c_void>>,
    slot_out: Option<&mut *mut c_void>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let ss = ss.as_ptr();
    unsafe {
        run_ffi(err.as_ptr(), || {
            let slot_out = slot_out.ok_or_else(|| SiftError::invariant("missing slot_out"))?;
            let st = &mut *u64_p::<WindowState>(fast_state(&*ss.cast()));
            check_interrupts()?;
            let csf = fast_scan(&*ss.cast());
            if !st.started {
                let estate = PgRef::from_raw(u64_p::<PgExecutorState>(csf[2]))
                    .ok_or_else(|| SiftError::invariant("missing executor state"))?;
                window_start(st, estate)?;
            }
            let slot: *mut u8 = u64_p(csf[1]);
            (&*slot.cast::<sift_abi::HostSlot>()).clear()?;
            c_try(|| MemoryContextReset(st.row_cx))?;
            if st.done {
                *slot_out = ptr::null_mut();
                return Ok(());
            }
            let more = if let Some(wx) = st.winx.as_mut() {
                let src = PgRef::from_raw(st.src).ok_or_else(|| SiftError::invariant("missing window source"))?;
                let sp = &*st.spec;
                if let Some((tag, values)) = wx.advance(src, sp, &mut st.stats)? {
                    let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(st.row_cx);
                    for (f, v) in values.iter().enumerate() {
                        st.res_null[f] = v.null;
                        st.res[f] = if v.null { 0 } else { sift_agg_winx_datum(&*sp.winx, f, v)? };
                    }
                    window_put(st, tag)?;
                    true
                } else {
                    false
                }
            } else if let Some(pw) = st.parallel.as_mut() {
                c_try(|| sift_agg_par_win_step(pw))?
            } else {
                let run = st.run.as_ref().ok_or_else(|| SiftError::invariant("missing window executor"))?;
                let handle = run.0.as_ptr();
                c_try(|| sift_agg_window_step(PgRef::from_raw(handle.cast())))?
            };
            st.done = !more;
            *slot_out = if st.done { ptr::null_mut() } else { slot.cast() };
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_pwt_win_end(
    node: Option<PgRef<'_, c_void>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let node = node.as_ptr();
    unsafe {
        run_ffi(err.as_ptr(), || {
            let p: *mut WindowState = u64_p(fast_state(&*node.cast()));
            let Some(st) = p.as_mut() else {
                return Ok(());
            };
            fast_set_state(&*node.cast(), 0);
            let r = window_release(st);
            let rcx = st.row_cx;
            let del = c_try(|| MemoryContextDelete(rcx));
            r.and(del)
        })
    }
}
pub extern "C" fn sift_rs_pwt_win_rescan(
    node: Option<PgRef<'_, c_void>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let node = node.as_ptr();
    unsafe {
        run_ffi(err.as_ptr(), || {
            let st = &mut *u64_p::<WindowState>(fast_state(&*node.cast()));
            window_release(st)?;
            c_try(|| MemoryContextReset(st.row_cx))?;
            c_try(|| sift_pwt_rescan(node.cast()))?;
            Ok(())
        })
    }
}
pub extern "C" fn sift_rs_pwt_win_explain(
    node: Option<PgRef<'_, c_void>>,
    _anc: Option<PgRef<'_, c_void>>,
    es: Option<PgRef<'_, sift_abi::PgExplainState>>,
    err: Option<PgRef<'_, SiftErrBuf>>,
) -> SiftStatus {
    let (node, es) = (node.as_ptr(), es.as_ptr());
    unsafe {
        run_ffi(err.as_ptr(), || {
            let st = &*u64_p::<WindowState>(fast_state(&*node.cast()));
            let s = if let Some(run) = &st.run {
                run.stats()
            } else if let Some(pw) = st.parallel.as_ref() {
                sift_agg_par_win_stats(pw)
            } else {
                &st.stats
            };
            let ints = list_nth_ptr(st.priv_.cast::<PgList>().as_ref(), 0);
            let oid = list_nth_i32(ints.cast::<PgList>().as_ref(), 0) as u32;
            let is_tbl = list_nth_i32(ints.cast::<PgList>().as_ref(), 6) != 0;
            c_try(|| sift_agg_explain_index(es, oid, is_tbl))?;
            if st.started {
                let flags = fast_flags(&*es.cast());
                c_try(|| {
                    sift_agg_explain_count(es, c"Input Rows".as_ptr(), s.rows_in as i64);
                    sift_agg_explain_count(es, c"Output Rows".as_ptr(), s.rows_out as i64);
                    sift_agg_explain_count(es, c"Window Partitions Skipped".as_ptr(), s.skips as i64);
                })?;
                if !st.parallel.is_null() {
                    let th = sift_agg_par_win_threads(&*st.parallel);
                    c_try(|| sift_agg_explain_count(es, c"Execution Threads".as_ptr(), i64::from(th)))?;
                }
                if (*st.spec).regroup && !(*st.spec).partsort {
                    (&*es).boolean(c"Window Regroup Spilled", true)?;
                }
                if (flags & 1) != 0 && (s.dict_hits > 0 || s.dict_entries > 0) {
                    c_try(|| {
                        sift_agg_explain_count(es, c"Window Dict Hits".as_ptr(), s.dict_hits as i64);
                        sift_agg_explain_count(es, c"Window Dict Entries".as_ptr(), s.dict_entries as i64);
                    })?;
                }
            }
            Ok(())
        })
    }
}
