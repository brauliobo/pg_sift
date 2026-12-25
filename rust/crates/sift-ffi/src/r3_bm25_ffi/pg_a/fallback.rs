//! Sift BM25 Score Scan fallback (two-pass heap corpus counting + BM25 scoring)
//! driving `sift_bm25::score_fallback` and `RsFbClause` directly in Rust
//! (`bm25_score_fallback.c` cutover).

use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::score_fallback::{fb_classify_clauses, fb_path_costs, fb_select_key_index};
use sift_host::SiftError;

use crate::bm25_engine::query_match::RsDoc;
use crate::guard::host_try;
use crate::r3_bm25_ffi::pg_a::host_a::{bm25a_is_utf8, bm25a_limit};
use crate::r3_bm25_ffi::pg_a::host_b::{
    bm25a_cscan_epq_fetch_try, bm25a_cscan_epq_finish_try, bm25a_cscan_exec_leaf_try,
    bm25a_cscan_rescan_leaf, bm25a_fb_begin_leaf_try, bm25a_fb_bind_clause_try,
    bm25a_fb_plan_build_try, bm25a_fb_plan_leaf_try, bm25a_fb_publish_finish_try,
    bm25a_fb_publish_leaf_try, bm25a_fb_scan_op_try,
};
use crate::r3_bm25_ffi::pg_a::{check_interrupts, pg_call, status_from_err};
use crate::r3_bm25_ffi::pg_score_fallback_ffi::{
    RsFbClause, fb_clause_count_rs, fb_clause_new_rs, fb_clause_score_rs, fb_clause_weigh_rs,
};

const LIMIT_TERM_BYTES: c_int = 8;
const FB_OP_BEGIN_PASS1: c_int = 0;
const FB_OP_NEXT_PASS1: c_int = 1;
const FB_OP_END_PASS1: c_int = 2;
const FB_OP_CLAUSE_DOC: c_int = 3;
const FB_OP_NEXT_KEPT: c_int = 4;
const FB_OP_RESCAN_KEPT: c_int = 5;
const FB_OP_STAMP_CUTS: c_int = 6;
const FB_OP_RELEASE: c_int = 7;
const FB_OP_END: c_int = 8;
const FB_OP_EPQ_FILL: c_int = 9;

struct FbScanState {
    pg_handles: *mut c_void,
    nclause: usize,
    clauses: Vec<Box<RsFbClause>>,
    need_max: bool,
    started: bool,
    empty: bool,
    max_score: f32,
}

impl FbScanState {
    fn op(
        &self,
        op: c_int,
        idx: c_int,
        keep: bool,
        score: f32,
    ) -> Result<(bool, *mut c_void), SiftError> {
        let (mut ok, mut p) = (false, ptr::null_mut());
        host_try(|eb| unsafe {
            bm25a_fb_scan_op_try(
                op,
                self.pg_handles,
                idx,
                keep,
                score,
                self.max_score,
                &mut ok,
                &mut p,
                eb,
            )
        })?;
        Ok((ok, p))
    }

    fn count_row(&mut self) -> Result<(), SiftError> {
        let lim = unsafe { bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) } as c_int;
        for i in 0..self.nclause {
            let (_ok, doc_ptr) = self.op(FB_OP_CLAUSE_DOC, i as c_int, false, 0.0)?;
            if !doc_ptr.is_null() {
                unsafe { fb_clause_count_rs(&mut self.clauses[i], doc_ptr.cast::<RsDoc>(), lim)? };
            }
        }
        Ok(())
    }

    fn row_score(&self) -> Result<f32, SiftError> {
        let lim = unsafe { bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) } as c_int;
        let mut total = 0.0f32;
        for i in 0..self.nclause {
            let (_ok, doc_ptr) = self.op(FB_OP_CLAUSE_DOC, i as c_int, false, 0.0)?;
            if !doc_ptr.is_null() {
                total +=
                    unsafe { fb_clause_score_rs(&self.clauses[i], doc_ptr.cast::<RsDoc>(), lim)? };
            }
        }
        Ok(total)
    }

    fn prepare(&mut self, keep: bool) -> Result<(), SiftError> {
        self.started = true;
        self.empty = false;
        self.clauses.clear();
        let utf8 = unsafe { bm25a_is_utf8() };
        let lim = unsafe { bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) } as c_int;
        for i in 0..self.nclause {
            let (mut root, mut k1, mut b, mut ok) = (ptr::null(), 0.0f32, 0.0f32, false);
            host_try(|eb| unsafe {
                bm25a_fb_bind_clause_try(
                    self.pg_handles,
                    i as c_int,
                    &mut root,
                    &mut k1,
                    &mut b,
                    &mut ok,
                    eb,
                )
            })?;
            if !ok {
                self.empty = true;
                return Ok(());
            }
            let cl = unsafe { fb_clause_new_rs(root, k1, b, utf8, lim)? };
            self.clauses.push(cl);
        }
        self.op(FB_OP_BEGIN_PASS1, 0, keep, 0.0)?;
        let pass1: Result<(), SiftError> = (|| {
            loop {
                check_interrupts()?;
                let (has, _) = self.op(FB_OP_NEXT_PASS1, 0, keep, 0.0)?;
                if !has {
                    break;
                }
                self.count_row()?;
            }
            Ok(())
        })();
        let end_res = self.op(FB_OP_END_PASS1, 0, keep, 0.0);
        pass1?;
        end_res?;
        for cl in &mut self.clauses {
            fb_clause_weigh_rs(cl);
        }
        if keep && self.need_max {
            loop {
                let (has, _) = self.op(FB_OP_NEXT_KEPT, 0, true, 0.0)?;
                if !has {
                    break;
                }
                let s = self.row_score()?;
                if s > self.max_score {
                    self.max_score = s;
                }
            }
            self.op(FB_OP_RESCAN_KEPT, 0, true, 0.0)?;
        }
        Ok(())
    }

    fn next_slot(&mut self) -> Result<*mut c_void, SiftError> {
        if !self.started {
            self.prepare(true)?;
        }
        while !self.empty {
            let (has, _) = self.op(FB_OP_NEXT_KEPT, 0, true, 0.0)?;
            if !has {
                break;
            }
            let score = self.row_score()?;
            let (passed, slot) = self.op(FB_OP_STAMP_CUTS, 0, true, score)?;
            if passed {
                return Ok(slot);
            }
        }
        Ok(ptr::null_mut())
    }

    fn epq_next(&mut self) -> Result<*mut c_void, SiftError> {
        let mut fetched = false;
        host_try(|eb| unsafe { bm25a_cscan_epq_fetch_try(self.pg_handles, &mut fetched, eb) })?;
        if !fetched {
            return Ok(ptr::null_mut());
        }
        if !self.started {
            self.prepare(self.need_max)?;
        }
        if self.empty {
            return Ok(ptr::null_mut());
        }
        self.op(FB_OP_EPQ_FILL, 0, false, 0.0)?;
        let score = self.row_score()?;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_epq_finish_try(self.pg_handles, score, self.max_score, &mut slot, eb)
        })?;
        Ok(slot)
    }

    fn release(&mut self) -> Result<(), SiftError> {
        self.clauses.clear();
        self.started = false;
        self.empty = false;
        self.max_score = 0.0;
        self.op(FB_OP_RELEASE, 0, false, 0.0)?;
        Ok(())
    }
}

fn run_fb_slot(arg: *mut c_void, epq: bool) -> *mut c_void {
    let fb = unsafe { &mut *(arg.cast::<FbScanState>()) };
    let mut eb = SiftErrBuf::zeroed();
    let mut out = ptr::null_mut();
    let st = status_from_err(&mut eb, || {
        out = if epq { fb.epq_next()? } else { fb.next_slot()? };
        Ok(())
    });
    if st != SiftStatus::Ok {
        unsafe { crate::r3_bm25_ffi::host::r3_raise_err(st, &eb) };
    }
    out
}

unsafe extern "C" fn fb_next_trampoline(arg: *mut c_void) -> *mut c_void {
    run_fb_slot(arg, false)
}

unsafe extern "C" fn fb_epq_trampoline(arg: *mut c_void) -> *mut c_void {
    run_fb_slot(arg, true)
}

/* ---- C-ABI entrypoints called by bm25_pg_a.c ---- */

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_fb_begin(
    node: *mut c_void,
    estate: *mut c_void,
    eflags: c_int,
    rs_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let (mut nclause, mut need_max, mut pg_handles) = (0, false, ptr::null_mut());
        host_try(|eb| unsafe {
            bm25a_fb_begin_leaf_try(
                node,
                estate,
                eflags,
                &mut nclause,
                &mut need_max,
                &mut pg_handles,
                eb,
            )
        })?;
        let fb = Box::new(FbScanState {
            pg_handles,
            nclause: nclause.max(0) as usize,
            clauses: Vec::new(),
            need_max,
            started: false,
            empty: false,
            max_score: 0.0,
        });
        unsafe { *rs_slot = Box::into_raw(fb).cast::<c_void>() };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_fb_exec(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    slot_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let fb = unsafe { &mut *(rs_ptr.cast::<FbScanState>()) };
        let mut epq_active = false;
        let mut slot = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_cscan_exec_leaf_try(
                node,
                0,
                fb.pg_handles,
                fb_next_trampoline,
                fb_epq_trampoline,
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
pub unsafe extern "C" fn sift_rs_bm25a_fb_end(
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        if rs_ptr.is_null() {
            return Ok(());
        }
        let mut fb = unsafe { Box::from_raw(rs_ptr.cast::<FbScanState>()) };
        let r1 = fb.release();
        let r2 = fb.op(FB_OP_END, 0, false, 0.0);
        r1?;
        r2?;
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_fb_rescan(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let fb = unsafe { &mut *(rs_ptr.cast::<FbScanState>()) };
        fb.release()?;
        unsafe { bm25a_cscan_rescan_leaf(fb.pg_handles, node) };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_fb_plan(
    root: *mut c_void,
    rel: *mut c_void,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    qual_sec_level: u32,
    plan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    status_from_err(err, || {
        let mut n = 0;
        let mut levels = vec![0u32; 256];
        let mut pseudo = vec![false; 256];
        let mut rscore = vec![false; 256];
        host_try(|eb| unsafe {
            bm25a_fb_plan_leaf_try(
                root,
                rel,
                best,
                tlist,
                clauses,
                &mut n,
                levels.as_mut_ptr(),
                pseudo.as_mut_ptr(),
                rscore.as_mut_ptr(),
                256,
                eb,
            )
        })?;
        let nu = n.max(0) as usize;
        if nu > 256 {
            levels.resize(nu, 0);
            pseudo.resize(nu, false);
            rscore.resize(nu, false);
            host_try(|eb| unsafe {
                bm25a_fb_plan_leaf_try(
                    root,
                    rel,
                    best,
                    tlist,
                    clauses,
                    &mut n,
                    levels.as_mut_ptr(),
                    pseudo.as_mut_ptr(),
                    rscore.as_mut_ptr(),
                    nu as c_int,
                    eb,
                )
            })?;
        }
        let classified =
            fb_classify_clauses(&levels[..nu], &pseudo[..nu], &rscore[..nu], qual_sec_level);
        let order: Vec<c_int> = classified.iter().map(|&(idx, _)| idx as c_int).collect();
        let bucket: Vec<u8> = classified.iter().map(|&(_, b)| b as u8).collect();
        let mut plan = ptr::null_mut();
        host_try(|eb| unsafe {
            bm25a_fb_plan_build_try(
                root,
                rel,
                best,
                tlist,
                clauses,
                order.as_ptr(),
                bucket.as_ptr(),
                nu as c_int,
                &mut plan,
                eb,
            )
        })?;
        unsafe { *plan_out = plan };
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_bm25a_fb_select_key_index(
    oids: *const u32,
    is_full: *const bool,
    n: c_int,
) -> u32 {
    let len = n.max(0) as usize;
    let (os, fs) = unsafe {
        (
            crate::guard::opt_slice(oids, len),
            crate::guard::opt_slice(is_full, len),
        )
    };
    let cands: Vec<(u32, bool)> = os.iter().copied().zip(fs.iter().copied()).collect();
    fb_select_key_index(&cands)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_fallback_publish(root: *mut c_void, rel: *mut c_void) {
    pg_call(ptr::null_mut(), || {
        let (mut seq_total, mut rel_tuples, mut rel_rows, mut cpu_op, mut cpu_tuple) =
            (0.0, 0.0, 0.0, 0.0, 0.0);
        host_try(|eb| unsafe {
            bm25a_fb_publish_leaf_try(
                root,
                rel,
                &mut seq_total,
                &mut rel_tuples,
                &mut rel_rows,
                &mut cpu_op,
                &mut cpu_tuple,
                eb,
            )
        })?;
        let (startup, total) = fb_path_costs(seq_total, rel_tuples, rel_rows, cpu_op, cpu_tuple);
        host_try(|eb| unsafe { bm25a_fb_publish_finish_try(rel, startup, total, eb) })
    });
}
