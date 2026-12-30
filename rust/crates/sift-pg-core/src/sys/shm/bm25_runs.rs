use core::cmp::Ordering;
use core::ffi::c_char;
use crate::abi::consts::MAX_MERGE_FANIN;
pub use sift_bm25::seg_read_plan::{
    BLOB_POSTING_BYTES, CSegReadPlan, CTermCut, DICT_ENTRY_BYTES, SIFT_MAX_TERM_BYTES,
    cmp_terms, sift_rs_merge_term_bytes, sift_rs_seg_postings, sift_rs_seg_read_plan_add,
    sift_rs_seg_read_plan_docs, sift_rs_seg_read_plan_fits, sift_rs_shrink_work_docs,
};
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunSample {
    pub off: u64,
    pub vol: u64,
    pub len: i32,
    pub term: *const u8,
}
pub unsafe fn runs_choose_cuts(
    all: &mut [CRunSample],
    nall: i32,
    min_bytes: u64,
    target: i32,
    cuts: *mut CTermCut,
) -> i32 {
    if nall <= 0 || target < 2 || all.is_empty() || cuts.is_null() {
        return 0;
    }
    unsafe {
        let samples = all;
        let mut total = 0u64;
        for s in samples.iter() {
            total = total.wrapping_add(s.vol);
        }
        let nranges = (target as u64)
            .min(total / min_bytes.max(1))
            .min(nall as u64) as usize;
        if nranges < 2 {
            return 0;
        }
        sift_host::sort::sort_by(&mut samples[..], &mut |x, y| {
            let xs = sift_pg_base::guard::opt_slice(x.term, x.len.max(0) as usize);
            let ys = sift_pg_base::guard::opt_slice(y.term, y.len.max(0) as usize);
            cmp_terms(xs, ys)
        });
        let (mut acc, mut ncuts) = (0u64, 0usize);
        for s in samples.iter() {
            if ncuts >= nranges - 1 {
                break;
            }
            let take =
                if acc.saturating_mul(nranges as u64) < total.saturating_mul((ncuts + 1) as u64) {
                    false
                } else if ncuts > 0 {
                    let prev = &*cuts.add(ncuts - 1);
                    let ps = &prev.term[..(prev.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES)];
                    let cs = sift_pg_base::guard::opt_slice(s.term, s.len.max(0) as usize);
                    cmp_terms(cs, ps) == Ordering::Greater
                } else {
                    true
                };
            if take {
                let len = (s.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES);
                let dst = &mut *cuts.add(ncuts);
                dst.len = len as i32;
                sift_pg_base::guard::copy_opt(s.term, dst.term.as_mut_ptr(), len);
                ncuts += 1;
            }
            acc = acc.wrapping_add(s.vol);
        }
        ncuts as i32
    }
}

pub struct SiftRsSegReadPlanAdmitArgs<'a0, 'a1, 'a2, 'a3> {
    pub sb_los: &'a0 [u32],
    pub sb_his: &'a1 [u32],
    pub n: i32,
    pub max_workers: i32,
    pub seg_input_bytes: usize,
    pub seg_term_bytes: usize,
    pub seg_sb_bytes: usize,
    pub budget_for: unsafe fn(i32) -> usize,
    pub out_workers: &'a2 mut i32,
    pub out_stream: &'a3 mut bool,
}
impl core::fmt::Debug for SiftRsSegReadPlanAdmitArgs<'_, '_, '_, '_> {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SiftRsSegReadPlanAdmitArgs")
            .finish_non_exhaustive()
    }
}
pub unsafe fn sift_rs_seg_read_plan_admit(
    SiftRsSegReadPlanAdmitArgs {
        sb_los,
        sb_his,
        n,
        max_workers,
        seg_input_bytes,
        seg_term_bytes,
        seg_sb_bytes,
        budget_for,
        out_workers,
        out_stream,
    }: SiftRsSegReadPlanAdmitArgs<'_, '_, '_, '_>,
) -> i32 {
    unsafe {
        if n <= 0 {
            *out_workers = 0;
            *out_stream = false;
            return 0;
        }
        let nu = n as usize;
        let los = sb_los;
        let his = sb_his;
        let mut full = CSegReadPlan {
            inputs: 0,
            depth: 0,
            nedges: 0,
            edges: [0; 2 * MAX_MERGE_FANIN],
        };
        for i in 0..nu {
            sift_rs_seg_read_plan_add(&mut full, los[i], his[i], seg_input_bytes);
        }
        let mw = max_workers.max(0);
        for w in (0..=mw).rev() {
            if sift_rs_seg_read_plan_fits(&full, budget_for(w + 1), seg_term_bytes, seg_sb_bytes) {
                *out_workers = w;
                *out_stream = false;
                return n;
            }
        }
        for w in (0..=mw).rev() {
            let budget = budget_for(w + 1);
            let mut plan = CSegReadPlan {
                inputs: 0,
                depth: 0,
                nedges: 0,
                edges: [0; 2 * MAX_MERGE_FANIN],
            };
            let mut k = 0usize;
            for idx in 0..nu {
                sift_rs_seg_read_plan_add(&mut plan, los[idx], his[idx], seg_input_bytes);
                if !sift_rs_seg_read_plan_fits(&plan, budget, seg_term_bytes, seg_sb_bytes) {
                    break;
                }
                k = idx + 1;
            }
            if k >= nu.min(2) {
                *out_workers = w;
                *out_stream = false;
                return k as i32;
            }
        }
        *out_workers = 0;
        *out_stream = true;
        n.min(2)
    }
}
pub unsafe fn sift_rs_runs_note_term(
    maxdf: *mut u64,
    maxblob: *mut u64,
    dict: *mut u64,
    len: i32,
    df: u64,
    posbytes: u64,
) {
    unsafe {
        *maxdf = (*maxdf).max(df);
        *maxblob = (*maxblob).max(
            df.saturating_mul(BLOB_POSTING_BYTES)
                .saturating_add(posbytes),
        );
        *dict = (*dict).saturating_add((len.max(0) as u64).saturating_add(DICT_ENTRY_BYTES));
    }
}

pub unsafe fn sift_rs_run_file_fmt(worker: i32, run: i32, dst: *mut c_char, cap: usize) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let s = format!("sift-run-{worker}-{run}");
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap - 1);
    unsafe {
        sift_pg_base::guard::copy_opt(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
}
