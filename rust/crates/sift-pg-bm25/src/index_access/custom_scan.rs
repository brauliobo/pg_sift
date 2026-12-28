pub(crate) use crate::consts::{
    SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_SEMI_MAX_SET, SIFT_SEMI_OVER,
};
use crate::eval_abi::{CSiftGroupCounts, CSiftPageMatch};
use crate::index_access::host::build::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aCscanBeginLeafTryArgs, Bm25aScanStats,
    bm25a_cscan_attr_append, bm25a_cscan_begin_leaf_try, bm25a_cscan_count_slot_try,
    bm25a_cscan_count_tuples, bm25a_cscan_epq_fetch_try, bm25a_cscan_exec_leaf_try,
    bm25a_cscan_fill_slot_try, bm25a_cscan_rescan_leaf,
};
use crate::index_access::host::system::bm25a_limit;
use crate::index_access::keyed_scan::{KeyedState, keyed_close, keyed_next, keyed_search};
use crate::index_access::scan_exec::{
    CscanRankNextRsArgs, CscanStartOpRsArgs, cscan_count_rs, cscan_dsm_op_rs,
    cscan_epq_eval_doc_rs, cscan_iter_next_rs, cscan_rank_next_rs, cscan_rank_reopen_rs,
    cscan_start_op_rs, cscan_vis_filter_page_rs,
};
use crate::index_access::scan_recheck::{
    CscanExplainRsArgs, CscanRankCheckHitRsArgs, CscanVerifyLeafRsArgs, cscan_end_rs,
    cscan_epq_finish_rs, cscan_explain_rs, cscan_rank_check_hit_rs, cscan_semi_scan_rs,
    cscan_unordered_fetch_rs, cscan_verify_leaf_rs,
};
use crate::index_access::{block_sb, pack_tid, status_from_err};
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_PAGEMASK_WORDS;
use sift_bm25::planner_rules::{
    CScanTotals, CscanAccumTotalsArgs, CscanStartPlanArgs, cscan_accum_totals, cscan_in_gate,
    cscan_limit_hint, cscan_start_plan,
};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_SB_PAGES;
use sift_pg_base::host_result;
const COL_MAX_SCORE: c_int = 2;
const LIMIT_CSCAN_HINT: c_int = 6;
const LIMIT_SEMI_SET: c_int = 7;
const LIMIT_HINT_MAX: i64 = 1 << 20;
pub(crate) struct CScanState {
    pub pg_handles: *mut c_void,
    pub info: Bm25aCScanPlanInfo,
    pub cols: Vec<Bm25aColDesc>,
    pub k: i64,
    pub late: bool,
    pub nread: i64,
    pub nkept: i64,
    pub started: bool,
    pub empty: bool,
    pub done: bool,
    pub need_heap: bool,
    pub max_score: f32,
    pub semi_done: bool,
    pub nattr_total: c_int,
    pub parallel: bool,
    pub gcounts: CSiftGroupCounts,
    pub gpos: c_int,
    pub gdone: bool,
    pub pm: CSiftPageMatch,
    pub wd: usize,
    pub mask: u64,
    pub vm_sb: u32,
    pub allvis: [u64; SIFT_PAGEMASK_WORDS],
    pub nsearches: i64,
    pub tot: CScanTotals,
    pub keyed: KeyedState,
}
impl CScanState {
    fn gated(&self) -> bool {
        self.info.gate > 0.0 || !self.info.gate_to.is_infinite()
    }
    fn need_max(&self) -> bool {
        self.cols.iter().any(|c| c.kind == COL_MAX_SCORE)
    }
    fn start_op_simple(&mut self, op: c_int) -> Result<Bm25aScanStats, SiftError> {
        let mut _e = self.empty;
        let mut _nh = false;
        let mut _ms = 0.0f32;
        let mut _pd = 0.0f64;
        sift_pg_base::guard::host_out(Bm25aScanStats::default(), |output, eb| unsafe {
            cscan_start_op_rs(CscanStartOpRsArgs {
                op,
                pg_handles: self.pg_handles,
                mode: self.info.mode,
                k: self.k,
                ties: self.info.ties,
                nkeys: self.info.nkeys,
                need_max: false,
                verify_cb: None,
                verify_arg: ptr::null_mut(),
                empty_io: &mut _e,
                need_heap_out: &mut _nh,
                max_score_out: &mut _ms,
                plan_docs_out: &mut _pd,
                stats_out: output,
                err: eb,
            })
        })
    }
    pub(crate) fn reset_iter(&mut self) -> Result<(), SiftError> {
        let _ = self.start_op_simple(7)?;
        self.wd = SIFT_OFFMASK_WORDS;
        self.mask = 0;
        self.vm_sb = u32::MAX;
        Ok(())
    }
    fn accum_stats(&mut self, s: &Bm25aScanStats) {
        cscan_accum_totals(CscanAccumTotalsArgs {
            tot: &mut self.tot,
            has_plan: s.has_plan,
            searches: s.searches,
            sb_scanned: s.sb_scanned,
            blocks_scored: s.blocks_scored,
            blocks_skipped: s.blocks_skipped,
            candidates: s.candidates,
            verified: s.verified,
            vis_open: true,
            heap_checks: s.heap_checks,
            heap_pages: s.heap_pages,
            has_filter: s.has_filter,
            filter_sbs: s.filter_sbs,
            filter_exact: s.filter_exact,
            filter_lossy: s.filter_lossy,
        });
    }
    fn close_scan(&mut self) -> Result<(), SiftError> {
        keyed_close(self)?;
        let stats = self.start_op_simple(5)?;
        self.accum_stats(&stats);
        self.wd = SIFT_OFFMASK_WORDS;
        self.mask = 0;
        self.vm_sb = u32::MAX;
        self.started = false;
        self.done = false;
        self.empty = false;
        self.gcounts = zero_gcounts();
        self.gpos = 0;
        self.gdone = false;
        Ok(())
    }
}
fn zero_gcounts() -> CSiftGroupCounts {
    CSiftGroupCounts {
        nkeys: 0,
        ngroups: 0,
        cap: 0,
        htcap: 0,
        keys: ptr::null_mut(),
        nulls: ptr::null_mut(),
        counts: ptr::null_mut(),
        slots: ptr::null_mut(),
    }
}
fn zero_page_match() -> CSiftPageMatch {
    CSiftPageMatch {
        blk: 0,
        offmask: [0; SIFT_OFFMASK_WORDS],
        sure: [0; SIFT_OFFMASK_WORDS],
        attr_sure: [0; SIFT_OFFMASK_WORDS],
        recheck: false,
    }
}
fn page_sure(pm: &CSiftPageMatch, off: u16) -> bool {
    let idx = usize::from(off.saturating_sub(1));
    let (w, b) = (idx / 64, idx % 64);
    w < SIFT_OFFMASK_WORDS && ((pm.sure[w] >> b) & 1) != 0
}
unsafe extern "C" fn scan_verify_cb(
    arg: *mut c_void,
    tid_ptr: *const c_void,
    want_doc: bool,
    doc_out: *mut *mut c_void,
) -> bool {
    unsafe {
        let ss = &mut *(arg.cast::<CScanState>());
        let (mut blk, mut off) = read_pg_tid(tid_ptr);
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let st = cscan_verify_leaf_rs(CscanVerifyLeafRsArgs {
            pg_handles: ss.pg_handles,
            blk_io: &mut blk,
            off_io: &mut off,
            wd: want_doc,
            late: ss.late,
            isc: ss.info.mode == SIFT_MODE_COUNT,
            vm_sb_io: &mut ss.vm_sb,
            allvis: ss.allvis.as_mut_ptr(),
            _kept_only: false,
            ok_out: &mut ok,
            doc_out,
            err: &mut eb,
        });
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
        if ok {
            let p = tid_ptr.cast_mut().cast::<u16>();
            *p = (blk >> 16) as u16;
            *p.add(1) = (blk & 0xFFFF) as u16;
            *p.add(2) = off;
        }
        ok
    }
}
#[inline]
unsafe fn read_pg_tid(tid_ptr: *const c_void) -> (u32, u16) {
    let p = tid_ptr.cast::<u16>();
    let (bi_hi, bi_lo, off) = unsafe { (*p, *p.add(1), *p.add(2)) };
    let blk = (u32::from(bi_hi) << 16) | u32::from(bi_lo);
    (blk, off)
}
fn load_semi(ss: &mut CScanState) -> Result<(), SiftError> {
    unsafe {
        if ss.semi_done || ss.info.nsemi <= 0 {
            return Ok(());
        }
        ss.semi_done = true;
        let max_set = bm25a_limit(LIMIT_SEMI_SET, SIFT_SEMI_MAX_SET) as i32;
        for i in 0..ss.info.nsemi {
            let (mut col, mut set, mut nset) = (0, ptr::null_mut(), 0);
            (cscan_semi_scan_rs(ss.pg_handles, i, max_set, &mut col, &mut set, &mut nset))?;
            if nset != SIFT_SEMI_OVER {
                bm25a_cscan_attr_append(ss.pg_handles, col, set, nset);
                ss.nattr_total += 1;
            }
        }
        Ok(())
    }
}
fn start_scan(ss: &mut CScanState) -> Result<(), SiftError> {
    ss.started = true;
    ss.nsearches += 1;
    let hint_max = bm25a_limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) as i64;
    let (late, kheld) = cscan_start_plan(CscanStartPlanArgs {
        mode: ss.info.mode,
        nkeys: ss.info.nkeys,
        has_quals: ss.info.has_quals,
        late_rows: ss.info.late_rows,
        secure: ss.info.secure,
        parallel: ss.parallel,
        k: ss.k,
        limit_hint_max: hint_max,
    });
    ss.late = late;
    ss.nread = 0;
    ss.nkept = 0;
    let run_op = |ss: &mut CScanState, op: c_int| -> Result<(f64, bool, f32), SiftError> {
        let (mut empty, mut need_heap, mut max_score) = (ss.empty, ss.need_heap, ss.max_score);
        let mut plan_docs = 0.0f64;
        let need_max = ss.need_max();
        let _stats =
            sift_pg_base::guard::host_out(Bm25aScanStats::default(), |_stats, eb| unsafe {
                cscan_start_op_rs(CscanStartOpRsArgs {
                    op,
                    pg_handles: ss.pg_handles,
                    mode: ss.info.mode,
                    k: ss.k,
                    ties: ss.info.ties,
                    nkeys: ss.info.nkeys,
                    need_max,
                    verify_cb: Some(scan_verify_cb),
                    verify_arg: core::ptr::from_mut(ss).cast::<c_void>(),
                    empty_io: &mut empty,
                    need_heap_out: &mut need_heap,
                    max_score_out: &mut max_score,
                    plan_docs_out: &mut plan_docs,
                    stats_out: _stats,
                    err: eb,
                })
            })?;
        ss.empty = empty;
        ss.need_heap = need_heap;
        ss.max_score = max_score;
        Ok((plan_docs, empty, max_score))
    };
    if ss.info.has_bitmap && !ss.gated() {
        run_op(ss, 0)?;
    }
    if !ss.empty {
        run_op(ss, 1)?;
    }
    load_semi(ss)?;
    if !ss.empty && ss.nattr_total > 0 {
        run_op(ss, 3)?;
    }
    if ss.info.has_bitmap && ss.gated() && !ss.empty {
        let (pdocs, _, _) = run_op(ss, 6)?;
        if cscan_in_gate(ss.info.gate, ss.info.gate_to, pdocs) {
            run_op(ss, 0)?;
        }
    }
    if !ss.empty {
        run_op(ss, 4)?;
        if ss.info.mode == SIFT_MODE_RANKED && ss.info.nkeys > 0 {
            ss.keyed.kheld = kheld;
            keyed_search(ss)?;
        }
    }
    Ok(())
}
fn load_page(ss: &mut CScanState) -> Result<bool, SiftError> {
    unsafe {
        let mut ok = false;
        (cscan_iter_next_rs(ss.pg_handles, ss.need_heap, &mut ss.pm, &mut ok))?;
        if !ok {
            return Ok(false);
        }
        ss.wd = 0;
        ss.mask = 0;
        if !ss.need_heap {
            let sb = block_sb(ss.pm.blk);
            let page = (ss.pm.blk & (SIFT_SB_PAGES as u32 - 1)) as usize;
            if sb != ss.vm_sb || ((ss.allvis[page / 64] >> (page % 64)) & 1) == 0 {
                (host_result!(cscan_vis_filter_page_rs(
                    ss.pg_handles,
                    ss.pm.blk,
                    ss.pm.offmask.as_mut_ptr(),
                    &mut ss.vm_sb,
                    ss.allvis.as_mut_ptr()
                )))?;
            }
        }
        Ok(true)
    }
}
fn next_tid(ss: &mut CScanState) -> Result<Option<(u32, u16)>, SiftError> {
    loop {
        while ss.mask == 0 && ss.wd < SIFT_OFFMASK_WORDS {
            ss.mask = ss.pm.offmask[ss.wd];
            ss.wd += 1;
        }
        if ss.mask != 0 {
            let bit = ss.mask.trailing_zeros() as usize;
            let off = ((ss.wd - 1) * 64 + bit + 1) as u16;
            ss.mask &= ss.mask - 1;
            return Ok(Some((ss.pm.blk, off)));
        }
        if !load_page(ss)? {
            return Ok(None);
        }
    }
}
pub(crate) fn next_row(ss: &mut CScanState) -> Result<Option<(u64, *mut c_void)>, SiftError> {
    unsafe {
        while let Some((blk, off)) = next_tid(ss)? {
            if !ss.need_heap {
                let slot = bm25a_cscan_fill_slot_try(ss.pg_handles, 0.0, ss.max_score)?;
                return Ok(Some((pack_tid(blk, off), slot)));
            }
            let need_recheck = ss.pm.recheck && !page_sure(&ss.pm, off);
            let (mut pass, mut slot) = (false, ptr::null_mut());
            (cscan_unordered_fetch_rs(
                ss.pg_handles,
                blk,
                off,
                need_recheck,
                &mut pass,
                &mut slot,
            ))?;
            if pass {
                return Ok(Some((pack_tid(blk, off), slot.cast())));
            }
        }
        Ok(None)
    }
}
fn ranked_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    unsafe {
        loop {
            let (mut blk, mut off, mut score, mut ok) = (0u32, 0u16, 0.0f32, false);
            (cscan_rank_next_rs(CscanRankNextRsArgs {
                pg_handles: ss.pg_handles,
                late: ss.late,
                nread: ss.nread,
                nkept: ss.nkept,
                want: ss.info.late_rows - ss.nkept,
                blk_out: &mut blk,
                off_out: &mut off,
                score_out: &mut score,
                ok_out: &mut ok,
            }))?;
            if !ok {
                return Ok(ptr::null_mut());
            }
            ss.nread += 1;
            let (mut kept, mut slot) = (false, ptr::null_mut());
            (cscan_rank_check_hit_rs(CscanRankCheckHitRsArgs {
                pg_handles: ss.pg_handles,
                blk,
                off,
                score,
                max_score: ss.max_score,
                late: ss.late,
                kept_out: &mut kept,
                slot_out: &mut slot,
            }))?;
            if kept {
                ss.nkept += 1;
                return Ok(slot.cast());
            }
            cscan_rank_reopen_rs(ss.pg_handles);
        }
    }
}
fn count_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    unsafe {
        if ss.info.ngcols > 0 {
            if !ss.gdone {
                let mut scalar = 0i64;
                (cscan_count_rs(ss.pg_handles, ss.empty, true, &mut ss.gcounts, &mut scalar))?;
                ss.gdone = true;
                bm25a_cscan_count_tuples(ss.pg_handles, scalar);
            }
            if ss.gpos >= ss.gcounts.ngroups {
                ss.done = true;
                return Ok(ptr::null_mut());
            }
            let idx = ss.gpos;
            ss.gpos += 1;
            let slot = (bm25a_cscan_count_slot_try(ss.pg_handles, true, &ss.gcounts, idx, 0))?;
            return Ok(slot);
        }
        let mut n = 0i64;
        (cscan_count_rs(ss.pg_handles, ss.empty, false, &mut ss.gcounts, &mut n))?;
        ss.done = true;
        bm25a_cscan_count_tuples(ss.pg_handles, n);
        Ok((bm25a_cscan_count_slot_try(ss.pg_handles, false, &ss.gcounts, 0, n))?)
    }
}
fn scan_next_impl(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    if ss.done {
        return Ok(ptr::null_mut());
    }
    if !ss.started {
        start_scan(ss)?;
    }
    if ss.info.mode == SIFT_MODE_COUNT {
        return count_next(ss);
    }
    if ss.empty {
        return Ok(ptr::null_mut());
    }
    let slot = if ss.info.mode == SIFT_MODE_RANKED {
        if ss.info.nkeys > 0 {
            keyed_next(ss)?
        } else {
            ranked_next(ss)?
        }
    } else {
        match next_row(ss)? {
            Some((_k, s)) => s,
            None => ptr::null_mut(),
        }
    };
    if !slot.is_null() {
        unsafe { bm25a_cscan_count_tuples(ss.pg_handles, 1) };
    }
    Ok(slot)
}
fn epq_next_impl(ss: &mut CScanState) -> Result<*mut sift_abi::HostSlot, SiftError> {
    unsafe {
        let fetched = bm25a_cscan_epq_fetch_try(ss.pg_handles)?;
        if !fetched {
            return Ok(ptr::null_mut());
        }
        if !ss.started {
            if ss.need_max() {
                start_scan(ss)?;
            } else {
                ss.started = true;
                let mut empty = ss.empty;
                let (mut _nh, mut _ms, mut _pd) = (false, 0.0f32, 0.0f64);
                let _st =
                    sift_pg_base::guard::host_out(Bm25aScanStats::default(), |output, eb| {
                        cscan_start_op_rs(CscanStartOpRsArgs {
                            op: 1,
                            pg_handles: ss.pg_handles,
                            mode: ss.info.mode,
                            k: ss.k,
                            ties: ss.info.ties,
                            nkeys: ss.info.nkeys,
                            need_max: false,
                            verify_cb: None,
                            verify_arg: ptr::null_mut(),
                            empty_io: &mut empty,
                            need_heap_out: &mut _nh,
                            max_score_out: &mut _ms,
                            plan_docs_out: &mut _pd,
                            stats_out: output,
                            err: eb,
                        })
                    })?;
                ss.empty = empty;
            }
        }
        if ss.empty {
            return Ok(ptr::null_mut());
        }
        let (mut score, mut ok) = (0.0f32, false);
        (cscan_epq_eval_doc_rs(ss.pg_handles, &mut score, &mut ok))?;
        if !ok {
            return Ok(ptr::null_mut());
        }
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            cscan_epq_finish_rs(ss.pg_handles, score, ss.max_score, output, eb)
        })
    }
}
unsafe extern "C" fn scan_next_trampoline(arg: *mut c_void) -> *mut c_void {
    unsafe {
        let ss = &mut *(arg.cast::<CScanState>());
        let mut eb = SiftErrBuf::default();
        let mut out = ptr::null_mut();
        let st = status_from_err(&mut eb, || {
            out = scan_next_impl(ss)?;
            Ok(())
        });
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
        out
    }
}
unsafe extern "C" fn epq_next_trampoline(arg: *mut c_void) -> *mut c_void {
    unsafe {
        let ss = &mut *(arg.cast::<CScanState>());
        let mut eb = SiftErrBuf::default();
        let mut out = ptr::null_mut();
        let st = status_from_err(&mut eb, || {
            out = epq_next_impl(ss)?.cast();
            Ok(())
        });
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
        out
    }
}
/* ---- C-ABI entrypoints called by CustomExecMethods in bm25_pg_query.c ---- */
pub unsafe extern "C" fn sift_rs_bm25a_cscan_begin(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
    rs_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let (mut info, mut pg_handles) = (Bm25aCScanPlanInfo::default(), ptr::null_mut());
            let mut cols = [Bm25aColDesc::default(); 256];
            let mut lim_vals = [0i64; 2];
            let mut lim_nulls = [false; 2];
            let lim_n = sift_pg_base::guard::host_out(0, |output, eb| {
                bm25a_cscan_begin_leaf_try(Bm25aCscanBeginLeafTryArgs {
                    node,
                    estate,
                    eflags,
                    info_out: &mut info,
                    pg_handles_out: &mut pg_handles,
                    cols_out: cols.as_mut_ptr(),
                    cols_cap: 256,
                    limit_vals_out: lim_vals.as_mut_ptr(),
                    limit_nulls_out: lim_nulls.as_mut_ptr(),
                    limit_n_out: output,
                    err: eb,
                })
            })?;
            let mut k = info.k;
            if k == 0 && !info.explain_only && lim_n > 0 {
                let n = (lim_n as usize).min(2);
                let opts: Vec<Option<i64>> = (0..n)
                    .map(|i| (!lim_nulls[i]).then_some(lim_vals[i]))
                    .collect();
                let hint_max = bm25a_limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) as i64;
                k = cscan_limit_hint(&opts, hint_max);
            }
            let ncols = (info.ncols.max(0) as usize).min(256);
            let state = Box::new(CScanState {
                pg_handles,
                info,
                cols: cols[..ncols].to_vec(),
                k,
                late: false,
                nread: 0,
                nkept: 0,
                started: false,
                empty: false,
                done: false,
                need_heap: false,
                max_score: 0.0,
                semi_done: false,
                nattr_total: info.nattrs,
                parallel: false,
                gcounts: zero_gcounts(),
                gpos: 0,
                gdone: false,
                pm: zero_page_match(),
                wd: SIFT_OFFMASK_WORDS,
                mask: 0,
                vm_sb: u32::MAX,
                allvis: [0; SIFT_PAGEMASK_WORDS],
                nsearches: 0,
                tot: CScanTotals::default(),
                keyed: KeyedState::default(),
            });
            *rs_slot = Box::into_raw(state).cast::<c_void>();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_exec(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    slot_out: *mut *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let ss = &mut *(rs_ptr.cast::<CScanState>());
            let mut epq_active = false;
            let slot = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_cscan_exec_leaf_try(
                    node,
                    ss.info.indexoid,
                    ss.pg_handles,
                    scan_next_trampoline,
                    epq_next_trampoline,
                    &mut epq_active,
                    output,
                    eb,
                )
            })?;
            *slot_out = slot;
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_end(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            if rs_ptr.is_null() {
                return Ok(());
            }
            let mut ss = Box::from_raw(rs_ptr.cast::<CScanState>());
            let close_res = ss.close_scan();
            cscan_end_rs(ss.pg_handles, node);
            close_res
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_rescan(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let ss = &mut *(rs_ptr.cast::<CScanState>());
            ss.close_scan()?;
            bm25a_cscan_rescan_leaf(ss.pg_handles, node);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_explain(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    ancestors: *mut c_void,
    es: *mut sift_abi::PgExplainState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let ss = &*(rs_ptr.cast::<CScanState>());
            let nattr_disp = if ss.semi_done {
                ss.nattr_total
            } else {
                ss.nattr_total + ss.info.nsemi * 4
            };
            cscan_explain_rs(CscanExplainRsArgs {
                node,
                pg_handles: ss.pg_handles,
                ancestors,
                es,
                mode: ss.info.mode,
                k: ss.k,
                ties: ss.info.ties,
                nattr_disp,
                gated: ss.gated(),
                gate: ss.info.gate,
                gate_to: ss.info.gate_to,
                secure: ss.info.secure,
                nsearches: ss.nsearches,
                nkeys: ss.info.nkeys,
                kpasses: ss.keyed.kpasses,
                tot: &ss.tot,
            })
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_dsm(
    op: c_int,
    node: *mut c_void,
    rs_ptr: *mut c_void,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    size_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let ss = &mut *(rs_ptr.cast::<CScanState>());
            if op >= 1 {
                ss.parallel = true;
            }
            let mut sz = 0usize;
            (cscan_dsm_op_rs(
                op,
                node,
                ss.pg_handles,
                pcxt_or_toc,
                coord,
                ss.info.mode,
                &mut sz,
            ))?;
            sift_pg_base::guard::write_opt(size_out, sz);
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_17_custom_scan: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    sift_rs_bm25a_cscan_begin as *const core::ffi::c_void,
    sift_rs_bm25a_cscan_exec as *const core::ffi::c_void,
    sift_rs_bm25a_cscan_end as *const core::ffi::c_void,
    sift_rs_bm25a_cscan_rescan as *const core::ffi::c_void,
    sift_rs_bm25a_cscan_explain as *const core::ffi::c_void,
    sift_rs_bm25a_cscan_dsm as *const core::ffi::c_void,
]);
