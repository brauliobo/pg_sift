//! Executor side of Sift BM25 Search (heap order, ranked, keyed) and Sift BM25 Count:
//! begin, exec, end, rescan, explain, DSM parallel hooks, iteration, and EPQ
//! (`bm25_cscan.c` and `bm25_cscan_exec.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_PAGEMASK_WORDS;
use sift_bm25::planner_rules::{
    CScanTotals, cscan_accum_totals, cscan_in_gate, cscan_limit_hint, cscan_start_plan,
};
use sift_host::SiftError;

use crate::guard::host_try;
use crate::r3_bm25_ffi::eval_abi::{CSiftGroupCounts, CSiftPageMatch};
use crate::r3_bm25_ffi::pg_a::cscan_keyed::{KeyedState, keyed_close, keyed_next, keyed_search};
use crate::r3_bm25_ffi::pg_a::host_a::bm25a_limit;
use crate::r3_bm25_ffi::pg_a::host_b::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aScanStats, bm25a_cscan_attr_append,
    bm25a_cscan_begin_leaf_try, bm25a_cscan_count_slot_try, bm25a_cscan_count_try,
    bm25a_cscan_count_tuples, bm25a_cscan_dsm_op_try, bm25a_cscan_end_leaf,
    bm25a_cscan_epq_eval_doc_try, bm25a_cscan_epq_fetch_try, bm25a_cscan_epq_finish_try,
    bm25a_cscan_exec_leaf_try, bm25a_cscan_explain_leaf_try, bm25a_cscan_fill_slot_try,
    bm25a_cscan_iter_next_try, bm25a_cscan_rank_check_hit_try, bm25a_cscan_rank_next_try,
    bm25a_cscan_rank_reopen, bm25a_cscan_rescan_leaf, bm25a_cscan_semi_scan_try,
    bm25a_cscan_start_op_try, bm25a_cscan_unordered_fetch_try, bm25a_cscan_verify_leaf_try,
    bm25a_cscan_vis_filter_page_try,
};
use crate::r3_bm25_ffi::pg_a::{block_sb, pack_tid, status_from_err, unpack_tid};

pub(crate) const SIFT_MODE_UNORDERED: c_int = 0;
pub(crate) const SIFT_MODE_RANKED: c_int = 1;
pub(crate) const SIFT_MODE_COUNT: c_int = 2;

const COL_MAX_SCORE: c_int = 2;
const LIMIT_CSCAN_HINT: c_int = 6;
const LIMIT_SEMI_SET: c_int = 7;
const LIMIT_HINT_MAX: i64 = 1i64 << 20;
const SIFT_SEMI_MAX_SET: u64 = 65536;
const SIFT_SEMI_OVER: c_int = -1;
const SIFT_SB_PAGES: u32 = 1u32 << sift_bm25::SIFT_SB_SHIFT;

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
        let mut stats = Bm25aScanStats::default();
        host_try(|eb| unsafe {
            bm25a_cscan_start_op_try(
                op,
                self.pg_handles,
                self.info.mode,
                self.k,
                self.info.ties,
                self.info.nkeys,
                false,
                None,
                ptr::null_mut(),
                &mut _e,
                &mut _nh,
                &mut _ms,
                &mut _pd,
                &mut stats,
                eb,
            )
        })?;
        Ok(stats)
    }

    pub(crate) fn reset_iter(&mut self) -> Result<(), SiftError> {
        let _ = self.start_op_simple(7)?;
        self.wd = SIFT_OFFMASK_WORDS;
        self.mask = 0;
        self.vm_sb = u32::MAX;
        Ok(())
    }

    fn accum_stats(&mut self, s: &Bm25aScanStats) {
        cscan_accum_totals(
            &mut self.tot,
            s.has_plan,
            s.searches,
            s.sb_scanned,
            s.blocks_scored,
            s.blocks_skipped,
            s.candidates,
            s.verified,
            true,
            s.heap_checks,
            s.heap_pages,
            s.has_filter,
            s.filter_sbs,
            s.filter_exact,
            s.filter_lossy,
        );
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
    let w = idx / 64;
    let b = idx % 64;
    w < SIFT_OFFMASK_WORDS && ((pm.sure[w] >> b) & 1) != 0
}

unsafe extern "C" fn scan_verify_cb(
    arg: *mut c_void,
    tid_ptr: *const c_void,
    want_doc: bool,
    doc_out: *mut *mut c_void,
) -> bool {
    let ss = unsafe { &mut *(arg.cast::<CScanState>()) };
    let (mut blk, mut off) = unsafe { read_pg_tid(tid_ptr) };
    let mut ok = false;
    let mut eb = SiftErrBuf::zeroed();
    let st = unsafe {
        bm25a_cscan_verify_leaf_try(
            ss.pg_handles,
            &mut blk,
            &mut off,
            want_doc,
            ss.late,
            ss.info.mode == SIFT_MODE_COUNT,
            &mut ss.vm_sb,
            ss.allvis.as_mut_ptr(),
            false,
            &mut ok,
            doc_out,
            &mut eb,
        )
    };
    if st != SiftStatus::Ok {
        unsafe { crate::r3_bm25_ffi::host::r3_raise_err(st, &eb) };
    }
    if ok {
        let p = tid_ptr.cast_mut().cast::<u16>();
        unsafe {
            *p = (blk >> 16) as u16;
            *p.add(1) = (blk & 0xFFFF) as u16;
            *p.add(2) = off;
        }
    }
    ok
}

#[inline]
unsafe fn read_pg_tid(tid_ptr: *const c_void) -> (u32, u16) {
    // PostgreSQL ItemPointerData layout: { BlockIdData { uint16 bi_hi, bi_lo }; OffsetNumber ip_posid }
    let p = tid_ptr.cast::<u16>();
    let bi_hi = unsafe { *p };
    let bi_lo = unsafe { *p.add(1) };
    let off = unsafe { *p.add(2) };
    let blk = (u32::from(bi_hi) << 16) | u32::from(bi_lo);
    (blk, off)
}

fn load_semi(ss: &mut CScanState) -> Result<(), SiftError> {
    if ss.semi_done || ss.info.nsemi <= 0 {
        return Ok(());
    }
    ss.semi_done = true;
    let max_set = unsafe { bm25a_limit(LIMIT_SEMI_SET, SIFT_SEMI_MAX_SET) } as c_int;
    for i in 0..ss.info.nsemi {
        let (mut col, mut set, mut nset) = (0, ptr::null_mut(), 0);
        host_try(|eb| unsafe {
            bm25a_cscan_semi_scan_try(ss.pg_handles, i, max_set, &mut col, &mut set, &mut nset, eb)
        })?;
        if nset != SIFT_SEMI_OVER {
            unsafe { bm25a_cscan_attr_append(ss.pg_handles, col, set, nset) };
            ss.nattr_total += 1;
        }
    }
    Ok(())
}

fn start_scan(ss: &mut CScanState) -> Result<(), SiftError> {
    ss.started = true;
    ss.nsearches += 1;
    let hint_max = unsafe { bm25a_limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) } as i64;
    let (late, kheld) = cscan_start_plan(
        ss.info.mode,
        ss.info.nkeys,
        ss.info.has_quals,
        ss.info.late_rows,
        ss.info.secure,
        ss.parallel,
        ss.k,
        hint_max,
    );
    ss.late = late;
    ss.nread = 0;
    ss.nkept = 0;

    let run_op = |ss: &mut CScanState, op: c_int| -> Result<(f64, bool, f32), SiftError> {
        let mut empty = ss.empty;
        let mut need_heap = ss.need_heap;
        let mut max_score = ss.max_score;
        let mut plan_docs = 0.0f64;
        let mut _stats = Bm25aScanStats::default();
        let need_max = ss.need_max();
        host_try(|eb| unsafe {
            bm25a_cscan_start_op_try(
                op,
                ss.pg_handles,
                ss.info.mode,
                ss.k,
                ss.info.ties,
                ss.info.nkeys,
                need_max,
                Some(scan_verify_cb),
                (ss as *mut CScanState).cast::<c_void>(),
                &mut empty,
                &mut need_heap,
                &mut max_score,
                &mut plan_docs,
                &mut _stats,
                eb,
            )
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
    let mut ok = false;
    host_try(|eb| unsafe {
        bm25a_cscan_iter_next_try(ss.pg_handles, ss.need_heap, &mut ss.pm, &mut ok, eb)
    })?;
    if !ok {
        return Ok(false);
    }
    ss.wd = 0;
    ss.mask = 0;
    if !ss.need_heap {
        let sb = block_sb(ss.pm.blk);
        let page = (ss.pm.blk & (SIFT_SB_PAGES - 1)) as usize;
        if sb != ss.vm_sb || ((ss.allvis[page / 64] >> (page % 64)) & 1) == 0 {
            host_try(|eb| unsafe {
                bm25a_cscan_vis_filter_page_try(
                    ss.pg_handles,
                    ss.pm.blk,
                    ss.pm.offmask.as_mut_ptr(),
                    &mut ss.vm_sb,
                    ss.allvis.as_mut_ptr(),
                    eb,
                )
            })?;
        }
    }
    Ok(true)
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
    while let Some((blk, off)) = next_tid(ss)? {
        if !ss.need_heap {
            let mut slot = ptr::null_mut();
            host_try(|eb| unsafe {
                bm25a_cscan_fill_slot_try(ss.pg_handles, 0.0, ss.max_score, &mut slot, eb)
            })?;
            return Ok(Some((pack_tid(blk, off), slot)));
        }
        let need_recheck = ss.pm.recheck && !page_sure(&ss.pm, off);
        let mut pass = false;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_unordered_fetch_try(
                ss.pg_handles,
                blk,
                off,
                need_recheck,
                &mut pass,
                &mut slot,
                eb,
            )
        })?;
        if pass {
            return Ok(Some((pack_tid(blk, off), slot)));
        }
    }
    Ok(None)
}

fn ranked_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    loop {
        let (mut blk, mut off, mut score, mut ok) = (0u32, 0u16, 0.0f32, false);
        host_try(|eb| unsafe {
            bm25a_cscan_rank_next_try(
                ss.pg_handles,
                ss.late,
                ss.nread,
                ss.nkept,
                ss.info.late_rows - ss.nkept,
                &mut blk,
                &mut off,
                &mut score,
                &mut ok,
                eb,
            )
        })?;
        if !ok {
            return Ok(ptr::null_mut());
        }
        ss.nread += 1;
        let mut kept = false;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_rank_check_hit_try(
                ss.pg_handles,
                blk,
                off,
                score,
                ss.max_score,
                ss.late,
                &mut kept,
                &mut slot,
                eb,
            )
        })?;
        if kept {
            ss.nkept += 1;
            return Ok(slot);
        }
        unsafe { bm25a_cscan_rank_reopen(ss.pg_handles) };
    }
}

fn count_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    if ss.info.ngcols > 0 {
        if !ss.gdone {
            let mut scalar = 0i64;
            host_try(|eb| unsafe {
                bm25a_cscan_count_try(
                    ss.pg_handles,
                    ss.empty,
                    true,
                    &mut ss.gcounts,
                    &mut scalar,
                    eb,
                )
            })?;
            ss.gdone = true;
            unsafe { bm25a_cscan_count_tuples(ss.pg_handles, scalar) };
        }
        if ss.gpos >= ss.gcounts.ngroups {
            ss.done = true;
            return Ok(ptr::null_mut());
        }
        let idx = ss.gpos;
        ss.gpos += 1;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_count_slot_try(ss.pg_handles, true, &ss.gcounts, idx, 0, &mut slot, eb)
        })?;
        return Ok(slot);
    }
    let mut n = 0i64;
    host_try(|eb| unsafe {
        bm25a_cscan_count_try(ss.pg_handles, ss.empty, false, &mut ss.gcounts, &mut n, eb)
    })?;
    ss.done = true;
    unsafe { bm25a_cscan_count_tuples(ss.pg_handles, n) };
    let mut slot = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_cscan_count_slot_try(ss.pg_handles, false, &ss.gcounts, 0, n, &mut slot, eb)
    })?;
    Ok(slot)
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

fn epq_next_impl(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    let mut fetched = false;
    host_try(|eb| unsafe { bm25a_cscan_epq_fetch_try(ss.pg_handles, &mut fetched, eb) })?;
    if !fetched {
        return Ok(ptr::null_mut());
    }
    if !ss.started {
        if ss.need_max() {
            start_scan(ss)?;
        } else {
            ss.started = true;
            let mut empty = ss.empty;
            let mut _nh = false;
            let mut _ms = 0.0f32;
            let mut _pd = 0.0f64;
            let mut _st = Bm25aScanStats::default();
            host_try(|eb| unsafe {
                bm25a_cscan_start_op_try(
                    1,
                    ss.pg_handles,
                    ss.info.mode,
                    ss.k,
                    ss.info.ties,
                    ss.info.nkeys,
                    false,
                    None,
                    ptr::null_mut(),
                    &mut empty,
                    &mut _nh,
                    &mut _ms,
                    &mut _pd,
                    &mut _st,
                    eb,
                )
            })?;
            ss.empty = empty;
        }
    }
    if ss.empty {
        return Ok(ptr::null_mut());
    }
    let mut score = 0.0f32;
    let mut ok = false;
    host_try(|eb| unsafe { bm25a_cscan_epq_eval_doc_try(ss.pg_handles, &mut score, &mut ok, eb) })?;
    if !ok {
        return Ok(ptr::null_mut());
    }
    let mut slot = ptr::null_mut();
    host_try(|eb| unsafe {
        bm25a_cscan_epq_finish_try(ss.pg_handles, score, ss.max_score, &mut slot, eb)
    })?;
    Ok(slot)
}

unsafe extern "C" fn scan_next_trampoline(arg: *mut c_void) -> *mut c_void {
    let ss = unsafe { &mut *(arg.cast::<CScanState>()) };
    let mut eb = SiftErrBuf::zeroed();
    let mut out = ptr::null_mut();
    let st = status_from_err(&mut eb, || {
        out = scan_next_impl(ss)?;
        Ok(())
    });
    if st != SiftStatus::Ok {
        unsafe { crate::r3_bm25_ffi::host::r3_raise_err(st, &eb) };
    }
    out
}

unsafe extern "C" fn epq_next_trampoline(arg: *mut c_void) -> *mut c_void {
    let ss = unsafe { &mut *(arg.cast::<CScanState>()) };
    let mut eb = SiftErrBuf::zeroed();
    let mut out = ptr::null_mut();
    let st = status_from_err(&mut eb, || {
        out = epq_next_impl(ss)?;
        Ok(())
    });
    if st != SiftStatus::Ok {
        unsafe { crate::r3_bm25_ffi::host::r3_raise_err(st, &eb) };
    }
    out
}

/* ---- C-ABI entrypoints called by CustomExecMethods in bm25_pg_a.c ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_begin(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
    rs_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let mut info = Bm25aCScanPlanInfo::default();
        let mut pg_handles = ptr::null_mut();
        let mut cols = [Bm25aColDesc::default(); 256];
        let mut lim_vals = [0i64; 2];
        let mut lim_nulls = [false; 2];
        let mut lim_n = 0;
        host_try(|eb| unsafe {
            bm25a_cscan_begin_leaf_try(
                node,
                estate,
                eflags,
                &mut info,
                &mut pg_handles,
                cols.as_mut_ptr(),
                256,
                lim_vals.as_mut_ptr(),
                lim_nulls.as_mut_ptr(),
                &mut lim_n,
                eb,
            )
        })?;
        let mut k = info.k;
        if k == 0 && !info.explain_only && lim_n > 0 {
            let n = (lim_n as usize).min(2);
            let opts: Vec<Option<i64>> = (0..n)
                .map(|i| (!lim_nulls[i]).then_some(lim_vals[i]))
                .collect();
            let hint_max = unsafe { bm25a_limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) } as i64;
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
        unsafe { *rs_slot = Box::into_raw(state).cast::<c_void>() };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_exec(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let ss = unsafe { &mut *(rs_ptr.cast::<CScanState>()) };
        let mut epq_active = false;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_exec_leaf_try(
                node,
                ss.info.indexoid,
                ss.pg_handles,
                scan_next_trampoline,
                epq_next_trampoline,
                &mut epq_active,
                &mut slot,
                eb,
            )
        })?;
        unsafe { *slot_out = slot };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_end(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        if rs_ptr.is_null() {
            return Ok(());
        }
        let mut ss = unsafe { Box::from_raw(rs_ptr.cast::<CScanState>()) };
        let close_res = ss.close_scan();
        unsafe { bm25a_cscan_end_leaf(ss.pg_handles, node) };
        close_res
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_rescan(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let ss = unsafe { &mut *(rs_ptr.cast::<CScanState>()) };
        ss.close_scan()?;
        unsafe { bm25a_cscan_rescan_leaf(ss.pg_handles, node) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_explain(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    ancestors: *mut c_void,
    es: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let ss = unsafe { &*(rs_ptr.cast::<CScanState>()) };
        let nattr_disp = if ss.semi_done {
            ss.nattr_total
        } else {
            ss.nattr_total + ss.info.nsemi * 4
        };
        host_try(|eb| unsafe {
            bm25a_cscan_explain_leaf_try(
                node,
                ss.pg_handles,
                ancestors,
                es,
                ss.info.mode,
                ss.k,
                ss.info.ties,
                nattr_disp,
                ss.gated(),
                ss.info.gate,
                ss.info.gate_to,
                ss.info.secure,
                ss.nsearches,
                ss.info.nkeys,
                ss.keyed.kpasses,
                &ss.tot,
                eb,
            )
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_cscan_dsm(
    op: c_int,
    node: *mut c_void,
    rs_ptr: *mut c_void,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    size_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let ss = unsafe { &mut *(rs_ptr.cast::<CScanState>()) };
        if op >= 1 {
            ss.parallel = true;
        }
        let mut sz = 0usize;
        host_try(|eb| unsafe {
            bm25a_cscan_dsm_op_try(
                op,
                node,
                ss.pg_handles,
                pcxt_or_toc,
                coord,
                ss.info.mode,
                &mut sz,
                eb,
            )
        })?;
        if !size_out.is_null() {
            unsafe { *size_out = sz };
        }
        Ok(())
    })
}

/// Keeps `unpack_tid` referenced cleanly if needed.
#[allow(dead_code)]
fn _cscan_unpack_ref(k: u64) -> (u32, u16) {
    unpack_tid(k)
}
