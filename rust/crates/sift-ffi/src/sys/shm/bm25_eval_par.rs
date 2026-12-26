//! Portable Rust C-ABI cutover for `src/bm25/eval/fields.c` and `src/bm25/parallel.c` (deleted).
//! Compiles under both `host-pg` and `host-embed` (SQLite / MariaDB).

use core::slice;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

const MORSEL_MAX: i64 = 16;
const MORSELS_PER_PARTICIPANT: i64 = 4;
#[allow(unused_imports)]
use crate::abi::consts::SIFT_PAR_FILTER_NONE;
const SIFT_PAR_FILTER_BUILDING: u32 = 1;

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CParHit {
    pub key: u64,
    pub root: u64,
    pub score: f32,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CEstimate {
    pub postings: f64,
    pub terms: f64,
    pub range_terms: f64,
}

pub extern "C" fn sift_rs_par_morsel_size(n: i64, nparticipants: i32) -> u32 {
    let denom = MORSELS_PER_PARTICIPANT.saturating_mul(i64::from(nparticipants.max(1)));
    let raw = n / denom;
    raw.clamp(1, MORSEL_MAX) as u32
}

pub extern "C" fn sift_rs_par_estimate(
    slot_offset: usize,
    slot_size: usize,
    nworkers: i32,
) -> usize {
    slot_offset.saturating_add(((nworkers + 1).max(1) as usize).saturating_mul(slot_size))
}

/// # Safety
/// `next` must point to a valid `AtomicU64`; `lo` and `hi` must be valid.
pub unsafe extern "C" fn sift_rs_par_next_range(
    next: *const AtomicU64,
    morsel: u32,
    nsb: u32,
    lo: *mut u32,
    hi: *mut u32,
) -> bool {
    // SAFETY: atomic fetch_add on shared morsel counter.
    unsafe {
        let m = (*next).fetch_add(1, Ordering::AcqRel);
        let start = m.saturating_mul(u64::from(morsel));
        if start >= u64::from(nsb) {
            return false;
        }
        *lo = start as u32;
        *hi = (start + u64::from(morsel)).min(u64::from(nsb)) as u32;
        true
    }
}

/// # Safety
/// `state` must point to a valid `AtomicU32`.
pub unsafe extern "C" fn sift_rs_par_cas_claim(state: *const AtomicU32) -> bool {
    // SAFETY: CAS from NONE to BUILDING.
    unsafe {
        (*state)
            .compare_exchange(
                SIFT_PAR_FILTER_NONE,
                SIFT_PAR_FILTER_BUILDING,
                Ordering::AcqRel,
                Ordering::Relaxed,
            )
            .is_ok()
    }
}

/// # Safety
/// `next`, `lo`, and `hi` must be valid.
pub unsafe extern "C" fn sift_rs_par_next_units(
    next: *const AtomicU64,
    nplanned: i32,
    nunit: i64,
    lo: *mut i64,
    hi: *mut i64,
) -> bool {
    let size = i64::from(sift_rs_par_morsel_size(nunit, nplanned));
    // SAFETY: atomic fetch_add on shared morsel counter.
    unsafe {
        let m = (*next).fetch_add(1, Ordering::AcqRel) as i64;
        let start = m.saturating_mul(size);
        if start >= nunit {
            return false;
        }
        *lo = start;
        *hi = (start + size).min(nunit);
        true
    }
}

/// # Safety
/// `next` and `task` must be valid.
pub unsafe extern "C" fn sift_rs_par_next_task(
    next: *const AtomicU64,
    ntasks: i64,
    task: *mut i64,
) -> bool {
    // SAFETY: atomic fetch_add on shared counter.
    unsafe {
        let m = (*next).fetch_add(1, Ordering::AcqRel) as i64;
        if m >= ntasks {
            return false;
        }
        *task = m;
        true
    }
}

/// # Safety
/// `next` must point to a valid `AtomicU64`.
pub unsafe extern "C" fn sift_rs_par_units_claimed(
    next: *const AtomicU64,
    nplanned: i32,
    nunit: i64,
) -> i64 {
    let size = i64::from(sift_rs_par_morsel_size(nunit, nplanned));
    // SAFETY: relaxed atomic load.
    let m = unsafe { (*next).load(Ordering::Relaxed) } as i64;
    m.saturating_mul(size).min(nunit)
}

/// Evaluates `leaf_prob` over `ldfs` (flat array across all segments) plus tail estimate.
///
/// # Safety
/// `seg_nterms` (length `nsegs`), `ldfs` (length `total_terms`), and `est` must be valid.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_eval_leaf_prob(
    ndocs: f64,
    seg_nterms: *const i32,
    nsegs: i32,
    ldfs: *const u32,
    tail_none: f64,
    tail_postings: f64,
    tail_terms: f64,
    est: *mut CEstimate,
) -> f64 {
    let d = ndocs.max(1.0);
    let mut none = 1.0f64;
    // SAFETY: caller passes valid slices and output `est`.
    unsafe {
        let e = &mut *est;
        let counts = if nsegs > 0 && !seg_nterms.is_null() {
            slice::from_raw_parts(seg_nterms, nsegs as usize)
        } else {
            &[]
        };
        let mut off = 0usize;
        for &nt in counts {
            let ntu = nt.max(0) as usize;
            if ntu > 0 && !ldfs.is_null() {
                let s = slice::from_raw_parts(ldfs.add(off), ntu);
                for &ldf in s {
                    let df = f64::from(ldf);
                    none *= 1.0 - (df / d).min(1.0);
                    e.postings += df;
                    e.terms += 1.0;
                }
                off += ntu;
            }
            if nt > 1 {
                e.range_terms += f64::from(nt - 1);
            }
        }
        e.postings += tail_postings;
        e.terms += tail_terms;
        e.range_terms += tail_terms;
        1.0 - none * tail_none
    }
}

/// Computes field avgdl array for `bind_field_params` (`src/bm25/eval/fields.c`).
///
/// # Safety
/// `seg_fsum`, `wbuf_fsum`, and `out_avg` must each have at least `nfields` entries.
pub unsafe extern "C" fn sift_rs_eval_field_avgs(
    seg_fdocs: u64,
    wbuf_fdocs: u64,
    nfields: i32,
    seg_fsum: *const u64,
    wbuf_fsum: *const u64,
    out_avg: *mut f32,
) -> bool {
    let docs = (seg_fdocs as f64) + (wbuf_fdocs as f64);
    let fscored = docs > 0.0;
    let nf = nfields.max(0) as usize;
    // SAFETY: caller provides slices of length `nf`.
    unsafe {
        for f in 0..nf {
            let avg = if fscored {
                ((*seg_fsum.add(f) as f64) + (*wbuf_fsum.add(f) as f64)) / docs
            } else {
                0.0
            };
            *out_avg.add(f) = if avg > 0.0 { avg as f32 } else { 1.0f32 };
        }
    }
    fscored
}
