use crate::consts::{SIFT_MODE_COUNT, SIFT_MODE_RANKED, SIFT_SEMI_MAX_SET, SIFT_SEMI_OVER};
use crate::eval_abi::{CSiftGroupCounts, CSiftPageMatch};
use crate::index_access::host::build::{
    Bm25aCScanPlanInfo, Bm25aColDesc, Bm25aScanStats, bm25a_cscan_attr_append, bm25a_cscan_begin_leaf_try,
    bm25a_cscan_count_slot_try, bm25a_cscan_count_tuples, bm25a_cscan_epq_fetch_try, bm25a_cscan_exec_leaf_try,
    bm25a_cscan_fill_slot_try, bm25a_cscan_rescan_leaf,
};
use crate::index_access::keyed_scan::{KeyedRoundCtx, KeyedRow, KeyedState, keyed_close, keyed_next, keyed_search};
pub(crate) use crate::index_access::safe_requests::limit;
use crate::index_access::scan_exec::{
    ScanHandles, cscan_count_rs, cscan_dsm_op_rs, cscan_epq_eval_doc_rs, cscan_iter_next_rs, cscan_keyed_op_rs,
    cscan_rank_next_rs, cscan_rank_reopen_rs, cscan_start_op_rs, cscan_vis_filter_page_rs,
};
use crate::index_access::scan_recheck::{
    cscan_end_rs, cscan_epq_finish_rs, cscan_explain_rs, cscan_rank_check_hit_rs, cscan_semi_scan_rs,
    cscan_unordered_fetch_rs, cscan_verify_leaf_rs,
};
use crate::index_access::{block_sb, pack_tid, pg_call, status_from_err, with_current};
use crate::seg_abi::CItemPointerData;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::format::SIFT_OFFMASK_WORDS;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_PAGEMASK_WORDS;
use sift_bm25::index_access_keyed_scan_records::KeyedScanOp;
use sift_bm25::planner_rules::{CScanTotals, cscan_accum_totals, cscan_in_gate, cscan_limit_hint, cscan_start_plan};
use sift_host::SiftError;
use sift_pg_base::abi::consts::SIFT_SB_PAGES;
use sift_pg_base::host_result;
use sift_pg_base::pg::{McxtOps, PgOwned};
const COL_MAX_SCORE: c_int = 2;
const LIMIT_CSCAN_HINT: c_int = 6;
const LIMIT_SEMI_SET: c_int = 7;
const LIMIT_HINT_MAX: i64 = 1 << 20;
pub(crate) struct CScanState {
    pg_handles: Option<ScanHandles>,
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
fn active(handles: &Option<ScanHandles>) -> Result<&ScanHandles, SiftError> {
    handles.as_ref().ok_or_else(|| SiftError::invariant("the custom scan has ended"))
}
impl CScanState {
    fn gated(&self) -> bool {
        self.info.gate > 0.0 || !self.info.gate_to.is_infinite()
    }
    fn need_max(&self) -> bool {
        self.cols.iter().any(|c| c.kind == COL_MAX_SCORE)
    }
    fn start_op(&mut self, op: c_int, with_verify: bool) -> Result<(f64, Bm25aScanStats), SiftError> {
        let (mut empty, mut need_heap, mut max_score, mut plan_docs) =
            (self.empty, self.need_heap, self.max_score, 0.0f64);
        let (mode, k, ties, nkeys) = (self.info.mode, self.k, self.info.ties, self.info.nkeys);
        let need_max = with_verify && self.need_max();
        let (cb, arg) =
            if with_verify { (Some(scan_verify_cb as _), ptr::from_mut(self).cast()) } else { (None, ptr::null_mut()) };
        let handles = active(&self.pg_handles)?;
        let stats = sift_pg_base::guard::host_out(Bm25aScanStats::default(), |output, eb| {
            // SAFETY: `handles` is live until `end` takes `self.pg_handles`.
            unsafe {
                cscan_start_op_rs(
                    op,
                    handles,
                    mode,
                    k,
                    ties,
                    nkeys,
                    need_max,
                    cb,
                    arg,
                    &mut empty,
                    &mut need_heap,
                    &mut max_score,
                    &mut plan_docs,
                    output,
                    eb,
                )
            }
        })?;
        if with_verify || op == 1 {
            self.empty = empty;
        }
        if with_verify {
            self.need_heap = need_heap;
            self.max_score = max_score;
        }
        Ok((plan_docs, stats))
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn keyed_op(
        &self,
        op: KeyedScanOp,
        round_cx: Option<KeyedRoundCtx>,
        pa: Option<KeyedRow>,
        pb: Option<KeyedRow>,
        tid: &mut u64,
        score: &mut f32,
        mask: Option<&[u64; SIFT_OFFMASK_WORDS]>,
        held: usize,
    ) -> Result<(*mut c_void, c_int, bool), SiftError> {
        let handles = active(&self.pg_handles)?;
        let rcx = round_cx.map_or(ptr::null_mut(), KeyedRoundCtx::as_ptr);
        let a = pa.map_or(ptr::null_mut(), KeyedRow::as_ptr);
        let b = pb.map_or(ptr::null_mut(), KeyedRow::as_ptr);
        let mp = mask.map_or(ptr::null(), |m| m.as_ptr());
        sift_pg_base::guard::host_out((ptr::null_mut(), 0, false), |(out_ptr, out_int, out_bool), eb| {
            // SAFETY: `handles`, `rcx`, `a`, `b` belong to this scan's active keyed round.
            unsafe {
                cscan_keyed_op_rs(
                    op as c_int,
                    handles,
                    rcx.cast::<sift_abi::HostMemCtx>().as_ref(),
                    a,
                    b,
                    tid,
                    score,
                    mp,
                    held,
                    out_ptr,
                    out_int,
                    out_bool,
                    eb,
                )
            }
        })
    }
    pub(crate) fn fill_slot(&self, score: f32) -> Result<*mut c_void, SiftError> {
        let handles = active(&self.pg_handles)?;
        // SAFETY: `handles` is live.
        unsafe { bm25a_cscan_fill_slot_try(handles, score, self.max_score) }
    }
    pub(crate) fn reset_iter(&mut self) -> Result<(), SiftError> {
        let _ = self.start_op(7, false)?;
        (self.wd, self.mask, self.vm_sb) = (SIFT_OFFMASK_WORDS, 0, u32::MAX);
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
        let (_, stats) = self.start_op(5, false)?;
        self.accum_stats(&stats);
        (self.wd, self.mask, self.vm_sb) = (SIFT_OFFMASK_WORDS, 0, u32::MAX);
        (self.started, self.done, self.empty, self.gpos, self.gdone) = (false, false, false, 0, false);
        self.gcounts = zero_gcounts();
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
    // SAFETY: `start_op` passes `&mut CScanState`; `tid_ptr` points to a mutable `CItemPointerData`.
    unsafe {
        let ss = arg.cast::<CScanState>();
        let Some(handles) = &(*ss).pg_handles else {
            return false;
        };
        let tid = &mut *tid_ptr.cast_mut().cast::<CItemPointerData>();
        let (mut blk, mut off) = (tid.block(), tid.ip_posid);
        let mut ok = false;
        let mut eb = SiftErrBuf::default();
        let st = cscan_verify_leaf_rs(
            handles,
            &mut blk,
            &mut off,
            want_doc,
            (*ss).late,
            (*ss).info.mode == SIFT_MODE_COUNT,
            &mut (*ss).vm_sb,
            &mut (*ss).allvis,
            false,
            &mut ok,
            doc_out,
            &mut eb,
        );
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
        if ok {
            *tid = CItemPointerData::new(blk, off);
        }
        ok
    }
}
fn load_semi(ss: &mut CScanState) -> Result<(), SiftError> {
    if ss.semi_done || ss.info.nsemi <= 0 {
        return Ok(());
    }
    let handles = active(&ss.pg_handles)?;
    ss.semi_done = true;
    let max_set = limit(LIMIT_SEMI_SET, SIFT_SEMI_MAX_SET) as c_int;
    for i in 0..ss.info.nsemi {
        let (mut col, mut set, mut nset) = (0, ptr::null_mut(), 0);
        // SAFETY: `handles` is live and `i < ss.info.nsemi`.
        unsafe {
            cscan_semi_scan_rs(handles, i, max_set, &mut col, &mut set, &mut nset)?;
            if nset != SIFT_SEMI_OVER {
                bm25a_cscan_attr_append(handles, col, set, nset);
                ss.nattr_total += 1;
            }
        }
    }
    Ok(())
}
fn start_scan(ss: &mut CScanState) -> Result<(), SiftError> {
    ss.started = true;
    ss.nsearches += 1;
    let hint_max = limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) as i64;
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
    if ss.info.has_bitmap && !ss.gated() {
        ss.start_op(0, true)?;
    }
    if !ss.empty {
        ss.start_op(1, true)?;
    }
    load_semi(ss)?;
    if !ss.empty && ss.nattr_total > 0 {
        ss.start_op(3, true)?;
    }
    if ss.info.has_bitmap && ss.gated() && !ss.empty {
        let (pdocs, _) = ss.start_op(6, true)?;
        if cscan_in_gate(ss.info.gate, ss.info.gate_to, pdocs) {
            ss.start_op(0, true)?;
        }
    }
    if !ss.empty {
        ss.start_op(4, true)?;
        if ss.info.mode == SIFT_MODE_RANKED && ss.info.nkeys > 0 {
            ss.keyed.kheld = kheld;
            keyed_search(ss)?;
        }
    }
    Ok(())
}
fn load_page(ss: &mut CScanState) -> Result<bool, SiftError> {
    let handles = active(&ss.pg_handles)?;
    let mut ok = false;
    // SAFETY: `handles` is live.
    unsafe { cscan_iter_next_rs(handles, ss.need_heap, &mut ss.pm, &mut ok) }?;
    if !ok {
        return Ok(false);
    }
    ss.wd = 0;
    ss.mask = 0;
    if !ss.need_heap {
        let sb = block_sb(ss.pm.blk);
        let page = (ss.pm.blk & (SIFT_SB_PAGES as u32 - 1)) as usize;
        if sb != ss.vm_sb || ((ss.allvis[page / 64] >> (page % 64)) & 1) == 0 {
            // SAFETY: `handles` is live and `pm.offmask` / `allvis` are fixed-size arrays.
            unsafe {
                host_result!(cscan_vis_filter_page_rs(
                    handles,
                    ss.pm.blk,
                    &mut ss.pm.offmask,
                    &mut ss.vm_sb,
                    &mut ss.allvis
                ))?;
            }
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
            return Ok(Some((pack_tid(blk, off), ss.fill_slot(0.0)?)));
        }
        let handles = active(&ss.pg_handles)?;
        let need_recheck = ss.pm.recheck && !page_sure(&ss.pm, off);
        let mut pass = false;
        let mut slot = ptr::null_mut();
        // SAFETY: `handles` is live.
        unsafe { cscan_unordered_fetch_rs(handles, blk, off, need_recheck, &mut pass, &mut slot) }?;
        if pass {
            return Ok(Some((pack_tid(blk, off), slot.cast())));
        }
    }
    Ok(None)
}
fn ranked_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    let handles = active(&ss.pg_handles)?;
    // SAFETY: `handles` is live with an active ranker.
    unsafe {
        loop {
            let (mut blk, mut off, mut score, mut ok) = (0u32, 0u16, 0.0f32, false);
            cscan_rank_next_rs(
                handles,
                ss.late,
                ss.nread,
                ss.nkept,
                ss.info.late_rows - ss.nkept,
                &mut blk,
                &mut off,
                &mut score,
                &mut ok,
            )?;
            if !ok {
                return Ok(ptr::null_mut());
            }
            ss.nread += 1;
            let (mut kept, mut slot) = (false, ptr::null_mut());
            cscan_rank_check_hit_rs(handles, blk, off, score, ss.max_score, ss.late, &mut kept, &mut slot)?;
            if kept {
                ss.nkept += 1;
                return Ok(slot.cast());
            }
            cscan_rank_reopen_rs(handles);
        }
    }
}
fn count_next(ss: &mut CScanState) -> Result<*mut c_void, SiftError> {
    let handles = active(&ss.pg_handles)?;
    // SAFETY: `handles` is live.
    unsafe {
        if ss.info.ngcols > 0 {
            if !ss.gdone {
                let mut scalar = 0i64;
                cscan_count_rs(handles, ss.empty, true, &mut ss.gcounts, &mut scalar)?;
                ss.gdone = true;
                bm25a_cscan_count_tuples(handles, scalar);
            }
            if ss.gpos >= ss.gcounts.ngroups {
                ss.done = true;
                return Ok(ptr::null_mut());
            }
            let idx = ss.gpos;
            ss.gpos += 1;
            return bm25a_cscan_count_slot_try(handles, true, &ss.gcounts, idx, 0);
        }
        let mut n = 0i64;
        cscan_count_rs(handles, ss.empty, false, &mut ss.gcounts, &mut n)?;
        ss.done = true;
        bm25a_cscan_count_tuples(handles, n);
        bm25a_cscan_count_slot_try(handles, false, &ss.gcounts, 0, n)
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
        if ss.info.nkeys > 0 { keyed_next(ss)? } else { ranked_next(ss)? }
    } else {
        match next_row(ss)? {
            Some((_k, s)) => s,
            None => ptr::null_mut(),
        }
    };
    if !slot.is_null() {
        let handles = active(&ss.pg_handles)?;
        // SAFETY: `handles` is live.
        unsafe { bm25a_cscan_count_tuples(handles, 1) };
    }
    Ok(slot)
}
fn epq_next_impl(ss: &mut CScanState) -> Result<*mut sift_abi::HostSlot, SiftError> {
    let handles = active(&ss.pg_handles)?;
    // SAFETY: `handles` is live.
    if !unsafe { bm25a_cscan_epq_fetch_try(handles) }? {
        return Ok(ptr::null_mut());
    }
    if !ss.started {
        if ss.need_max() {
            start_scan(ss)?;
        } else {
            ss.started = true;
            ss.start_op(1, false)?;
        }
    }
    if ss.empty {
        return Ok(ptr::null_mut());
    }
    let (mut score, mut ok) = (0.0f32, false);
    let handles = active(&ss.pg_handles)?;
    // SAFETY: `handles` is live.
    unsafe {
        cscan_epq_eval_doc_rs(handles, &mut score, &mut ok)?;
        if !ok {
            return Ok(ptr::null_mut());
        }
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
            cscan_epq_finish_rs(handles, score, ss.max_score, output, eb)
        })
    }
}
/// # Safety
/// `rs_ptr` must be an opaque pointer created by `sift_rs_bm25a_cscan_begin`.
unsafe fn with_state<R>(
    rs_ptr: *mut c_void,
    f: impl FnOnce(&mut CScanState) -> Result<R, SiftError>,
) -> Result<R, SiftError> {
    // SAFETY: the caller supplies the `PgOwned<CScanState>` pointer from `cscan_begin`.
    let mut owned = unsafe { PgOwned::<CScanState>::from_opaque(rs_ptr) }?;
    let ss = owned.get().ok_or_else(|| SiftError::invariant("the custom scan has ended"))?;
    f(ss)
}
unsafe extern "C" fn scan_next_trampoline(arg: *mut c_void) -> *mut c_void {
    // SAFETY: PostgreSQL passes the opaque pointer stored by `sift_rs_bm25a_cscan_begin`.
    pg_call(ptr::null_mut(), || unsafe { with_state(arg, scan_next_impl) })
}
unsafe extern "C" fn epq_next_trampoline(arg: *mut c_void) -> *mut c_void {
    // SAFETY: PostgreSQL passes the opaque pointer stored by `sift_rs_bm25a_cscan_begin`.
    pg_call(ptr::null_mut(), || unsafe { with_state(arg, epq_next_impl).map(<*mut sift_abi::HostSlot>::cast) })
}
/// # Safety
/// `rs_ptr` must be an opaque pointer created by `sift_rs_bm25a_cscan_begin`.
unsafe fn state_status(
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
    f: impl FnOnce(&mut CScanState) -> Result<(), SiftError>,
) -> SiftStatus {
    // SAFETY: caller supplies the `PgOwned<CScanState>` pointer from `cscan_begin`.
    status_from_err(err, || unsafe { with_state(rs_ptr, f) })
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_begin(
    node: *mut sift_abi::PgNode,
    estate: *mut sift_abi::PgExecutorState,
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
        let lim_n = sift_pg_base::guard::host_out(0, |output, eb| {
            // SAFETY: caller supplies live `node` and `estate`; stack buffers have fixed capacities.
            unsafe {
                bm25a_cscan_begin_leaf_try(
                    node,
                    &*estate,
                    eflags,
                    &mut info,
                    &mut pg_handles,
                    cols.as_mut_ptr(),
                    256,
                    lim_vals.as_mut_ptr(),
                    lim_nulls.as_mut_ptr(),
                    output,
                    eb,
                )
            }
        })?;
        let pg_handles = ScanHandles::new(pg_handles)?;
        let mut k = info.k;
        if k == 0 && !info.explain_only && lim_n > 0 {
            let n = (lim_n as usize).min(2);
            let opts: Vec<Option<i64>> = (0..n).map(|i| (!lim_nulls[i]).then_some(lim_vals[i])).collect();
            let hint_max = limit(LIMIT_CSCAN_HINT, LIMIT_HINT_MAX as u64) as i64;
            k = cscan_limit_hint(&opts, hint_max);
        }
        let ncols = (info.ncols.max(0) as usize).min(256);
        let state = CScanState {
            pg_handles: Some(pg_handles),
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
        };
        let opaque = with_current(|cx| Ok::<_, SiftError>(cx.own(state)?.as_opaque()))?;
        // SAFETY: caller supplies writable `rs_slot`.
        unsafe { *rs_slot = opaque };
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_exec(
    node: *mut sift_abi::PgNode,
    rs_ptr: *mut c_void,
    slot_out: *mut *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        // SAFETY: `rs_ptr` is from `cscan_begin`; end the borrow before `bm25a_cscan_exec_leaf_try`
        // re-enters via the trampolines, and `node` / `slot_out` are valid.
        unsafe {
            let (indexoid, handles) =
                with_state(rs_ptr, |ss| Ok((ss.info.indexoid, active(&ss.pg_handles)?.as_ptr())))?;
            let mut epq_active = false;
            *slot_out = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_cscan_exec_leaf_try(
                    node,
                    indexoid,
                    handles.cast(),
                    scan_next_trampoline,
                    epq_next_trampoline,
                    &mut epq_active,
                    output,
                    eb,
                )
            })?;
            Ok(())
        }
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_end(
    node: *mut sift_abi::PgNode,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    if rs_ptr.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: `rs_ptr` is from `cscan_begin` and `node` is valid.
    unsafe {
        state_status(rs_ptr, err, |ss| {
            let close_res = ss.close_scan();
            if let Some(handles) = ss.pg_handles.take() {
                cscan_end_rs(handles, node);
            }
            close_res
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_rescan(
    node: *mut sift_abi::PgNode,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rs_ptr` is from `cscan_begin` and `node` is valid.
    unsafe {
        state_status(rs_ptr, err, |ss| {
            ss.close_scan()?;
            bm25a_cscan_rescan_leaf(active(&ss.pg_handles)?, node);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_explain(
    node: *mut sift_abi::PgNode,
    rs_ptr: *mut c_void,
    ancestors: *mut sift_abi::PgList,
    es: *mut sift_abi::PgExplainState,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rs_ptr` is from `cscan_begin`; `node`, `ancestors`, and `es` are valid.
    unsafe {
        state_status(rs_ptr, err, |ss| {
            let nattr_disp = if ss.semi_done { ss.nattr_total } else { ss.nattr_total + ss.info.nsemi * 4 };
            cscan_explain_rs(
                node,
                active(&ss.pg_handles)?,
                ancestors.cast(),
                &*es,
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
            )
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_cscan_dsm(
    op: c_int,
    node: *mut sift_abi::PgNode,
    rs_ptr: *mut c_void,
    pcxt_or_toc: *mut c_void,
    coord: *mut c_void,
    size_out: *mut usize,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `rs_ptr` is from `cscan_begin`; parallel context pointers and optional `size_out` are valid.
    unsafe {
        state_status(rs_ptr, err, |ss| {
            ss.parallel |= op >= 1;
            let mut sz = 0usize;
            cscan_dsm_op_rs(op, node, active(&ss.pg_handles)?, pcxt_or_toc, coord, ss.info.mode, &mut sz)?;
            sift_pg_base::guard::write_opt(size_out, sz);
            Ok(())
        })
    }
}
#[unsafe(no_mangle)]
pub static sift_fn_tbl_17_custom_scan: sift_pg_base::FnTable<6> = sift_pg_base::FnTable([
    sift_rs_bm25a_cscan_begin as *const (),
    sift_rs_bm25a_cscan_exec as *const (),
    sift_rs_bm25a_cscan_end as *const (),
    sift_rs_bm25a_cscan_rescan as *const (),
    sift_rs_bm25a_cscan_explain as *const (),
    sift_rs_bm25a_cscan_dsm as *const (),
]);
