//! Portable Rust C-ABI cutover for `src/bm25/runs/{runs,cuts,segs}.c` (deleted).
//! Compiles under both `host-pg` and `host-embed` (SQLite / MariaDB).

use core::cmp::Ordering;
use core::ffi::c_char;
use core::ptr;
use core::slice;

const SIFT_MAX_TERM_BYTES: usize = 255;
#[allow(unused_imports)]
use crate::abi::consts::MAX_MERGE_FANIN;
const BLOB_POSTING_BYTES: u64 = 8;
const DICT_ENTRY_BYTES: u64 = 32;
const SIFT_POSTW_BYTES: usize = 10;

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CRunSample {
    pub off: u64,
    pub vol: u64,
    pub len: i32,
    pub term: *const u8,
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CTermCut {
    pub len: i32,
    pub term: [u8; SIFT_MAX_TERM_BYTES],
}

#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSegReadPlan {
    pub edges: [u64; 2 * MAX_MERGE_FANIN],
    pub nedges: i32,
    pub depth: i32,
    pub inputs: usize,
}

const _: () = assert!(core::mem::offset_of!(CSegReadPlan, nedges) == 2 * MAX_MERGE_FANIN * 8);
const _: () = assert!(core::mem::offset_of!(CSegReadPlan, depth) == 2 * MAX_MERGE_FANIN * 8 + 4);
const _: () = assert!(core::mem::offset_of!(CSegReadPlan, inputs) == 2 * MAX_MERGE_FANIN * 8 + 8);

#[inline]
fn cmp_terms(a: &[u8], b: &[u8]) -> Ordering {
    a.cmp(b)
}

/// # Safety
/// `all` must point to `nall` valid `CRunSample`s; `cuts` must hold at least `target` `CTermCut`s.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn runs_choose_cuts(
    all: *mut CRunSample,
    nall: i32,
    min_bytes: u64,
    target: i32,
    cuts: *mut CTermCut,
) -> i32 {
    if nall <= 0 || target < 2 || all.is_null() || cuts.is_null() {
        return 0;
    }
    // SAFETY: caller provides `nall` samples and room for `target` cuts.
    unsafe {
        let samples = slice::from_raw_parts_mut(all, nall as usize);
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
        samples.sort_by(|x, y| {
            let xs = slice::from_raw_parts(x.term, x.len.max(0) as usize);
            let ys = slice::from_raw_parts(y.term, y.len.max(0) as usize);
            cmp_terms(xs, ys)
        });
        let mut acc = 0u64;
        let mut ncuts = 0usize;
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
                    let cs = slice::from_raw_parts(s.term, s.len.max(0) as usize);
                    cmp_terms(cs, ps) == Ordering::Greater
                } else {
                    true
                };
            if take {
                let len = (s.len.max(0) as usize).min(SIFT_MAX_TERM_BYTES);
                let dst = &mut *cuts.add(ncuts);
                dst.len = len as i32;
                ptr::copy_nonoverlapping(s.term, dst.term.as_mut_ptr(), len);
                ncuts += 1;
            }
            acc = acc.wrapping_add(s.vol);
        }
        ncuts as i32
    }
}

fn read_plan_edge(plan: &mut CSegReadPlan, edge: u64) {
    let mut i = plan.nedges as usize;
    plan.nedges += 1;
    while i > 0 && plan.edges[i - 1] > edge {
        plan.edges[i] = plan.edges[i - 1];
        i -= 1;
    }
    plan.edges[i] = edge;
}

/// # Safety
/// `plan` must point to a valid `CSegReadPlan`.
pub unsafe extern "C" fn sift_rs_seg_read_plan_add(
    plan: *mut CSegReadPlan,
    sb_lo: u32,
    sb_hi: u32,
    seg_input_bytes: usize,
) {
    // SAFETY: caller passes valid `plan` with `nedges + 2 <= 2 * MAX_MERGE_FANIN`.
    let p = unsafe { &mut *plan };
    read_plan_edge(p, u64::from(sb_lo) * 2);
    read_plan_edge(p, u64::from(sb_hi) * 2 + 1);
    let mut active = 0i32;
    for i in 0..(p.nedges as usize) {
        if (p.edges[i] & 1) != 0 {
            active -= 1;
        } else {
            active += 1;
        }
        if active > p.depth {
            p.depth = active;
        }
    }
    p.inputs = p.inputs.saturating_add(seg_input_bytes);
}

#[inline]
fn merge_reader_bytes(budget: usize) -> usize {
    budget / 2
}

/// # Safety
/// `plan` must point to a valid `CSegReadPlan`.
pub unsafe extern "C" fn sift_rs_seg_read_plan_fits(
    plan: *const CSegReadPlan,
    budget: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
) -> bool {
    // SAFETY: caller passes valid `plan`.
    let p = unsafe { &*plan };
    let reader = merge_reader_bytes(budget);
    let room = reader - reader / 4;
    let plan_bytes = p
        .inputs
        .saturating_add((p.depth.max(0) as usize).saturating_mul(seg_term_bytes.max(seg_sb_bytes)))
        .saturating_add(seg_sb_bytes);
    p.inputs <= reader / 4 && plan_bytes <= room
}

/// # Safety
/// `plan` must point to a valid `CSegReadPlan`.
pub unsafe extern "C" fn sift_rs_seg_read_plan_docs(
    plan: *const CSegReadPlan,
    reader: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
) -> usize {
    // SAFETY: caller passes valid `plan`.
    let p = unsafe { &*plan };
    let room = reader - reader / 4;
    let term_bytes = p
        .inputs
        .saturating_add((p.depth.max(0) as usize).saturating_mul(seg_term_bytes))
        .saturating_add(seg_sb_bytes);
    (reader / 2).min(reader - term_bytes.min(room))
}

/// # Safety
/// `sb_los`, `sb_his`, `out_workers`, `out_stream` must be valid; `budget_for` must be non-throwing.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_seg_read_plan_admit(
    sb_los: *const u32,
    sb_his: *const u32,
    n: i32,
    max_workers: i32,
    seg_input_bytes: usize,
    seg_term_bytes: usize,
    seg_sb_bytes: usize,
    budget_for: unsafe extern "C" fn(i32) -> usize,
    out_workers: *mut i32,
    out_stream: *mut bool,
) -> i32 {
    // SAFETY: caller provides valid slices and output pointers.
    unsafe {
        if n <= 0 {
            *out_workers = 0;
            *out_stream = false;
            return 0;
        }
        let nu = n as usize;
        let los = slice::from_raw_parts(sb_los, nu);
        let his = slice::from_raw_parts(sb_his, nu);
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
            while k < nu {
                sift_rs_seg_read_plan_add(&mut plan, los[k], his[k], seg_input_bytes);
                if !sift_rs_seg_read_plan_fits(&plan, budget, seg_term_bytes, seg_sb_bytes) {
                    break;
                }
                k += 1;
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

/// # Safety
/// `maxdf`, `maxblob`, and `dict` must be valid mutable pointers.
pub unsafe extern "C" fn sift_rs_runs_note_term(
    maxdf: *mut u64,
    maxblob: *mut u64,
    dict: *mut u64,
    len: i32,
    df: u64,
    posbytes: u64,
) {
    // SAFETY: caller passes valid field pointers on `SiftRun`.
    unsafe {
        *maxdf = (*maxdf).max(df);
        *maxblob = (*maxblob).max(
            df.saturating_mul(BLOB_POSTING_BYTES)
                .saturating_add(posbytes),
        );
        *dict = (*dict).saturating_add((len.max(0) as u64).saturating_add(DICT_ENTRY_BYTES));
    }
}

pub extern "C" fn sift_rs_seg_postings(budget: usize, test_knob: i32) -> u64 {
    if test_knob > 0 {
        test_knob as u64
    } else {
        (budget / 10) as u64
    }
}

pub extern "C" fn sift_rs_merge_term_bytes(budget: usize, test_knob: i32) -> usize {
    let base = budget / 8;
    if test_knob > 0 {
        (((test_knob as usize) / 4).saturating_mul(SIFT_POSTW_BYTES)).min(base)
    } else {
        base
    }
}

/// Computes total document merge work when shrinking `nruns` runs down to `target` with `fanin`.
///
/// # Safety
/// `docs` must point to `nruns` `u64` document counts.
pub unsafe extern "C" fn sift_rs_shrink_work_docs(
    docs: *const u64,
    nruns: i32,
    target: i32,
    fanin: i32,
) -> u64 {
    if nruns <= target || nruns <= 0 || target <= 0 || fanin < 2 || docs.is_null() {
        return 0;
    }
    // SAFETY: caller provides `nruns` valid document counts.
    let slice = unsafe { slice::from_raw_parts(docs, nruns as usize) };
    let mut heap = std::collections::BinaryHeap::with_capacity(slice.len());
    for &d in slice {
        heap.push(core::cmp::Reverse(d));
    }
    let mut rem = nruns as usize;
    let tgt = target as usize;
    let fi = fanin as usize;
    let mut total = 0u64;
    while rem > tgt {
        let take = fi.min(rem - tgt + 1);
        let mut sum = 0u64;
        for _ in 0..take {
            if let Some(core::cmp::Reverse(d)) = heap.pop() {
                sum = sum.wrapping_add(d);
            }
        }
        heap.push(core::cmp::Reverse(sum));
        total = total.wrapping_add(sum);
        rem -= take - 1;
    }
    total
}

/// Formats `sift-run-<worker>-<run>` into a NUL-terminated buffer.
///
/// # Safety
/// `dst` must hold at least `cap` bytes.
pub unsafe extern "C" fn sift_rs_run_file_fmt(worker: i32, run: i32, dst: *mut c_char, cap: usize) {
    if dst.is_null() || cap == 0 {
        return;
    }
    let s = format!("sift-run-{worker}-{run}");
    let bytes = s.as_bytes();
    let n = bytes.len().min(cap - 1);
    // SAFETY: `dst` has `cap` writable bytes.
    unsafe {
        ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), n);
        *dst.add(n) = 0;
    }
}
