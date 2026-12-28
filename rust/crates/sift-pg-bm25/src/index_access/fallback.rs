use crate::entry::score_fallback::{
    RsFbClause, fb_clause_count_rs, fb_clause_new_rs, fb_clause_score_rs, fb_clause_weigh_rs,
};
use crate::index_access::host::build::{
    Bm25aFbPlanLeafTryArgs, Bm25aFbPublishLeafTryArgs, bm25a_cscan_epq_fetch_try,
    bm25a_cscan_exec_leaf_try, bm25a_cscan_rescan_leaf, bm25a_fb_plan_leaf_try,
    bm25a_fb_publish_finish_try, bm25a_fb_publish_leaf_try,
};
use crate::index_access::host::system::{bm25a_is_utf8, bm25a_limit};
use crate::index_access::scan_init::fb_begin_rs;
use crate::index_access::scan_recheck::{
    FbPlanBuildRsArgs, FbScanOpRsArgs, cscan_epq_finish_rs, fb_bind_clause_rs, fb_plan_build_rs,
    fb_scan_op_rs,
};
use crate::index_access::{check_interrupts, pg_call, status_from_err};
use crate::query_match::RsDoc;
use core::ffi::{c_int, c_void};
use core::ptr;
use sift_abi::{HostPlannerInfo, HostRelOptInfo, SiftErrBuf, SiftStatus};
use sift_bm25::SIFT_MAX_TERM_BYTES;
use sift_bm25::score_fallback::{fb_classify_clauses, fb_path_costs, fb_select_key_index};
use sift_host::SiftError;
const LIMIT_TERM_BYTES: c_int = 8;
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[repr(i32)]
enum FallbackOp {
    BeginPass1 = 0,
    NextPass1 = 1,
    EndPass1 = 2,
    ClauseDoc = 3,
    NextKept = 4,
    RescanKept = 5,
    StampCuts = 6,
    Release = 7,
    End = 8,
    EpqFill = 9,
}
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
        let (ok, p) =
            sift_pg_base::guard::host_out((false, ptr::null_mut()), |(ok, p), eb| unsafe {
                fb_scan_op_rs(FbScanOpRsArgs {
                    op,
                    pg_handles: self.pg_handles,
                    idx,
                    keep,
                    score,
                    max_score: self.max_score,
                    ok_out: ok,
                    ptr_out: p,
                    err: eb,
                })
            })?;
        Ok((ok, p))
    }
    fn count_row(&mut self) -> Result<(), SiftError> {
        let lim = bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) as i32;
        for i in 0..self.nclause {
            let (_ok, doc_ptr) = self.op(FallbackOp::ClauseDoc as i32, i as i32, false, 0.0)?;
            if !doc_ptr.is_null() {
                unsafe { fb_clause_count_rs(&mut self.clauses[i], doc_ptr.cast::<RsDoc>(), lim)? };
            }
        }
        Ok(())
    }
    fn row_score(&self) -> Result<f32, SiftError> {
        let lim = bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) as i32;
        let mut total = 0.0f32;
        for i in 0..self.nclause {
            let (_ok, doc_ptr) = self.op(FallbackOp::ClauseDoc as i32, i as i32, false, 0.0)?;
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
        let utf8 = bm25a_is_utf8();
        let lim = bm25a_limit(LIMIT_TERM_BYTES, SIFT_MAX_TERM_BYTES as u64) as i32;
        for i in 0..self.nclause {
            let (mut root, mut k1, mut b, mut ok) = (ptr::null(), 0.0f32, 0.0f32, false);
            unsafe {
                fb_bind_clause_rs(
                    self.pg_handles,
                    i as i32,
                    &mut root,
                    &mut k1,
                    &mut b,
                    &mut ok,
                )
            }?;
            if !ok {
                self.empty = true;
                return Ok(());
            }
            let cl = fb_clause_new_rs(root, k1, b, utf8, lim)?;
            self.clauses.push(cl);
        }
        self.op(FallbackOp::BeginPass1 as i32, 0, keep, 0.0)?;
        let pass1: Result<(), SiftError> = (|| {
            loop {
                check_interrupts()?;
                let (has, _) = self.op(FallbackOp::NextPass1 as i32, 0, keep, 0.0)?;
                if !has {
                    break;
                }
                self.count_row()?;
            }
            Ok(())
        })();
        let end_res = self.op(FallbackOp::EndPass1 as i32, 0, keep, 0.0);
        pass1?;
        end_res?;
        for cl in &mut self.clauses {
            fb_clause_weigh_rs(cl);
        }
        if keep && self.need_max {
            loop {
                let (has, _) = self.op(FallbackOp::NextKept as i32, 0, true, 0.0)?;
                if !has {
                    break;
                }
                let s = self.row_score()?;
                if s > self.max_score {
                    self.max_score = s;
                }
            }
            self.op(FallbackOp::RescanKept as i32, 0, true, 0.0)?;
        }
        Ok(())
    }
    fn next_slot(&mut self) -> Result<*mut c_void, SiftError> {
        if !self.started {
            self.prepare(true)?;
        }
        while !self.empty {
            let (has, _) = self.op(FallbackOp::NextKept as i32, 0, true, 0.0)?;
            if !has {
                break;
            }
            let score = self.row_score()?;
            let (passed, slot) = self.op(FallbackOp::StampCuts as i32, 0, true, score)?;
            if passed {
                return Ok(slot);
            }
        }
        Ok(ptr::null_mut())
    }
    fn epq_next(&mut self) -> Result<*mut sift_abi::HostSlot, SiftError> {
        let fetched = unsafe { bm25a_cscan_epq_fetch_try(self.pg_handles) }?;
        if !fetched {
            return Ok(ptr::null_mut());
        }
        if !self.started {
            self.prepare(self.need_max)?;
        }
        if self.empty {
            return Ok(ptr::null_mut());
        }
        self.op(FallbackOp::EpqFill as i32, 0, false, 0.0)?;
        let score = self.row_score()?;
        sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| unsafe {
            cscan_epq_finish_rs(self.pg_handles, score, self.max_score, output, eb)
        })
    }
    fn release(&mut self) -> Result<(), SiftError> {
        self.clauses.clear();
        self.started = false;
        self.empty = false;
        self.max_score = 0.0;
        self.op(FallbackOp::Release as i32, 0, false, 0.0)?;
        Ok(())
    }
}
fn run_fb_slot(arg: *mut c_void, epq: bool) -> *mut c_void {
    unsafe {
        let fb = &mut *(arg.cast::<FbScanState>());
        let mut eb = SiftErrBuf::default();
        let mut out = ptr::null_mut();
        let st = status_from_err(&mut eb, || {
            out = if epq {
                fb.epq_next()?.cast()
            } else {
                fb.next_slot()?
            };
            Ok(())
        });
        if st != SiftStatus::Ok {
            crate::host::pg_raise_err(st, &eb);
        }
        out
    }
}
unsafe extern "C" fn fb_next_trampoline(arg: *mut c_void) -> *mut c_void {
    run_fb_slot(arg, false)
}
unsafe extern "C" fn fb_epq_trampoline(arg: *mut c_void) -> *mut c_void {
    run_fb_slot(arg, true)
}
/* ---- C-ABI entrypoints called by bm25_pg_query.c ---- */
pub unsafe extern "C" fn sift_rs_bm25a_fb_begin(
    node: *mut c_void,
    estate: *mut sift_abi::PgExecutorState,
    eflags: c_int,
    rs_slot: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let (mut nclause, mut need_max, mut pg_handles) = (0, false, ptr::null_mut());
            (fb_begin_rs(
                node,
                estate,
                eflags,
                &mut nclause,
                &mut need_max,
                &mut pg_handles,
            ))?;
            let fb = Box::new(FbScanState {
                pg_handles,
                nclause: nclause.max(0) as usize,
                clauses: Vec::new(),
                need_max,
                started: false,
                empty: false,
                max_score: 0.0,
            });
            *rs_slot = Box::into_raw(fb).cast::<c_void>();
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_fb_exec(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    slot_out: *mut *mut sift_abi::HostSlot,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let fb = &mut *(rs_ptr.cast::<FbScanState>());
            let mut epq_active = false;
            let slot = sift_pg_base::guard::host_out(ptr::null_mut(), |output, eb| {
                bm25a_cscan_exec_leaf_try(
                    node,
                    0,
                    fb.pg_handles,
                    fb_next_trampoline,
                    fb_epq_trampoline,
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
        let r2 = fb.op(FallbackOp::End as i32, 0, false, 0.0);
        r1?;
        r2?;
        Ok(())
    })
}
pub unsafe extern "C" fn sift_rs_bm25a_fb_rescan(
    node: *mut c_void,
    rs_ptr: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let fb = &mut *(rs_ptr.cast::<FbScanState>());
            fb.release()?;
            bm25a_cscan_rescan_leaf(fb.pg_handles, node);
            Ok(())
        })
    }
}
pub unsafe extern "C" fn sift_rs_bm25a_fb_plan(
    root: *mut HostPlannerInfo,
    rel: *mut HostRelOptInfo,
    best: *mut c_void,
    tlist: *mut c_void,
    clauses: *mut c_void,
    qual_sec_level: u32,
    plan_out: *mut *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_from_err(err, || {
            let mut levels = vec![0u32; 256];
            let mut pseudo = vec![false; 256];
            let mut rscore = vec![false; 256];
            let mut n = sift_pg_base::guard::host_out(0, |n, eb| {
                bm25a_fb_plan_leaf_try(Bm25aFbPlanLeafTryArgs {
                    root,
                    rel,
                    best,
                    tlist,
                    clauses,
                    n_out: n,
                    levels: levels.as_mut_ptr(),
                    pseudo: pseudo.as_mut_ptr(),
                    rscore: rscore.as_mut_ptr(),
                    cap: 256,
                    err: eb,
                })
            })?;
            let nu = n.max(0) as usize;
            if nu > 256 {
                levels.resize(nu, 0);
                pseudo.resize(nu, false);
                rscore.resize(nu, false);
                (sift_pg_base::guard::call_host(|__err| {
                    bm25a_fb_plan_leaf_try(Bm25aFbPlanLeafTryArgs {
                        root,
                        rel,
                        best,
                        tlist,
                        clauses,
                        n_out: &mut n,
                        levels: levels.as_mut_ptr(),
                        pseudo: pseudo.as_mut_ptr(),
                        rscore: rscore.as_mut_ptr(),
                        cap: nu as i32,
                        err: __err,
                    })
                }))?;
            }
            let classified =
                fb_classify_clauses(&levels[..nu], &pseudo[..nu], &rscore[..nu], qual_sec_level);
            let order: Vec<c_int> = classified.iter().map(|&(idx, _)| idx as i32).collect();
            let bucket: Vec<u8> = classified.iter().map(|&(_, b)| b as u8).collect();
            let mut plan = ptr::null_mut();
            (fb_plan_build_rs(FbPlanBuildRsArgs {
                root,
                rel,
                best,
                tlist: tlist.cast(),
                clauses: clauses.cast(),
                order: order.as_ptr(),
                bucket: bucket.as_ptr(),
                n: nu as i32,
                out_plan: &mut plan,
            }))?;
            *plan_out = plan;
            Ok(())
        })
    }
}
pub(crate) fn sift_rs_bm25a_fb_select_key_index(oids: &[u32], is_full: &[bool], n: c_int) -> u32 {
    let _len = n.max(0) as usize;
    let (os, fs) = (oids, is_full);
    let cands: Vec<(u32, bool)> = os.iter().copied().zip(fs.iter().copied()).collect();
    fb_select_key_index(&cands)
}
pub unsafe fn sift_fallback_publish(root: *mut HostPlannerInfo, rel: *mut HostRelOptInfo) {
    unsafe {
        pg_call(ptr::null_mut(), || {
            let (seq_total, rel_tuples, rel_rows, cpu_op, cpu_tuple) =
                sift_pg_base::guard::host_out(
                    (0.0, 0.0, 0.0, 0.0, 0.0),
                    |(seq_total, rel_tuples, rel_rows, cpu_op, cpu_tuple), eb| {
                        bm25a_fb_publish_leaf_try(Bm25aFbPublishLeafTryArgs {
                            root,
                            rel,
                            seq_total_out: seq_total,
                            rel_tuples_out: rel_tuples,
                            rel_rows_out: rel_rows,
                            cpu_op_out: cpu_op,
                            cpu_tuple_out: cpu_tuple,
                            err: eb,
                        })
                    },
                )?;
            let (startup, total) =
                fb_path_costs(seq_total, rel_tuples, rel_rows, cpu_op, cpu_tuple);
            bm25a_fb_publish_finish_try(rel.cast(), startup, total)
        });
    }
}
