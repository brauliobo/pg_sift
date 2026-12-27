//! Live Rust FFI implementation replacing `src/col/f2/scope/lineage_remap.c`.
//!
//! Pure Rust interval splitting, binary search, dedup, covered-span gap
//! partitioning, and gen-swap computation.

use core::ffi::c_void;
use core::mem::size_of;
use core::{ptr, slice};
use std::collections::HashSet;

use crate::scope::store::host_palloc;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::budget::CSiftScopeNewPart;

use crate::f2::consts::SIFT_LINEAGE_F_FOLDED_DELTA;
use crate::f2::scope::common::{SIFT_LINEAGE_F_GRANULE_MAP, SIFT_LINEAGE_F_PURE};
use sift_abi::pg::BLCKSZ;
const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 32;
use crate::f2::consts::SIFT_LINEAGE_GMAP_EXCISED;

/// Exact C ABI layout of `SiftLineageGranMap` (32 bytes).
pub use crate::shared::CSiftLineageGranMap;

/// Exact C ABI layout of `ScopeGenerationRunV3` (24 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct CScopeGenerationRunV3 {
    pub local_base: u64,
    pub part_gen: u64,
    pub physical_first: u32,
    pub granule_count: u32,
}

/// Exact C ABI layout of `SiftScopeGenSwap` (16 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeGenSwap {
    pub old_gen: u64,
    pub new_gen: u64,
}

/// Exact C ABI layout of `SiftHandoffExtra` (32 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHandoffExtra {
    pub parts: *mut CSiftScopeNewPart,
    pub bytes: *mut u64,
    pub n: u32,
    pub min_added: u32,
    pub nprod: u32,
    pub pad: u32,
}

/// Exact C ABI layout of `SiftHandoffRemap` (88 bytes).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftHandoffRemap {
    pub extra: CSiftHandoffExtra,
    pub gen_swaps: *mut CSiftScopeGenSwap,
    pub ngen_swaps: u32,
    pub pad0: u32,
    pub max_gen: u64,
    pub rem_retired: *mut u64,
    pub nrem_retired: u32,
    pub pad1: u32,
    pub emit_runs: *mut CScopeGenerationRunV3,
    pub emit_cnts: *mut u32,
}

#[derive(Copy, Clone)]
struct TrackRun {
    local_base: u64,
    part_gen: u64,
    physical_first: u32,
    granule_count: u32,
    orig_gen: u64,
    orig_phys: u32,
}

#[derive(Copy, Clone)]
struct EvGm {
    ev_idx: u32,
    gm: CSiftLineageGranMap,
}

fn push_gap_part(
    np: CSiftScopeNewPart,
    nb: u64,
    phys_first: u32,
    gap: u32,
    want_bytes: bool,
    mand_parts: &mut Vec<CSiftScopeNewPart>,
    mand_bytes: &mut Vec<u64>,
) {
    mand_parts.push(CSiftScopeNewPart {
        part_gen: np.part_gen,
        ngranules: gap,
        pad0: 0,
        part_id: np.part_id,
        phys_first,
        pad1: 0,
    });
    if want_bytes {
        let gb = (BLCKSZ as u64).max(
            nb.saturating_mul(u64::from(gap))
                .div_ceil(u64::from(np.ngranules)),
        );
        mand_bytes.push(gb);
    }
}

fn concat_host_vecs<T: Copy>(a: &[T], b: &[T]) -> Result<*mut T, sift_host::SiftError> {
    let ntot = a.len() + b.len();
    if ntot == 0 {
        return Ok(ptr::null_mut());
    }
    let p = host_palloc(ntot * size_of::<T>(), false)? as *mut T;
    unsafe { sift_pg_base::guard::write_slice(p, a.as_ref()) };
    if !b.is_empty() {
        // SAFETY: `p.add(a.len())` has capacity `b.len()`.
        unsafe { sift_pg_base::guard::write_slice(p.add(a.len()), b.as_ref()) };
    }
    Ok(p)
}

const _: () = assert!(size_of::<CSiftLineageGranMap>() == 32);
const _: () = assert!(size_of::<CScopeGenerationRunV3>() == 24);
const _: () = assert!(size_of::<CSiftScopeGenSwap>() == 16);
const _: () = assert!(size_of::<CSiftHandoffExtra>() == 32);
const _: () = assert!(size_of::<CSiftHandoffRemap>() == 88);

use crate::scope::store::dims::lin_rt::sift_f2b_hook_gen_map_find;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_aff_read_runs;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_aff_set_off;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_ev_info;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_map_holds;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_plan_init;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_u64set_has;

/// Replaces `sift_f2s_lineage_map_holds` (`src/col/f2/scope/lineage_remap.c`).
///
/// # Safety
/// All pointers must be valid.
pub(crate) unsafe fn sift_f2s_lineage_map_holds(
    ev: *const c_void,
    gm: *const CSiftLineageGranMap,
    absorbed: *const c_void,
    read_bloom: u64,
) -> bool {
    let _ = (SIFT_LINEAGE_F_FOLDED_DELTA, SIFT_LINEAGE_GMAP_EXCISED);
    // SAFETY: checks lineage event fold digest and absorbed span counts (infallible).
    unsafe { sift_f2b_hook_lineage_map_holds(ev.cast(), gm, absorbed.cast(), read_bloom) }
}

fn find_first_gm(gms: &[EvGm], old_gen: u64, cur: u32) -> usize {
    gms.partition_point(|x| {
        x.gm.old_gen < old_gen
            || (x.gm.old_gen == old_gen && x.gm.old_granule + x.gm.ngranules <= cur)
    })
}

/// Replaces `sift_f2s_lineage_plan_remap` (`src/col/f2/scope/lineage_remap.c`).
///
/// # Safety
/// All pointers must be valid.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f2b_lineage_plan_remap(
    old: *const c_void,
    diff: *const CSiftF2PartDiff,
    log: *const c_void,
    aff: *mut c_void,
    naff: u32,
    _naff_runs: u32,
    runs: *mut CScopeGenerationRunV3,
    part_to_aff: *const c_void,
    retired_set: *const c_void,
    added_set: *const c_void,
    read_bloom: u64,
    out: *mut CSiftHandoffRemap,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let mut absorbed_buf = [0u64; 16]; // SiftScopeAbsorbed <= 128 bytes
        let mut max_gen = 0u64;
        let nevents = sift_pg_base::guard::host_out(0u32, |output, eb| {
            sift_f2b_hook_lineage_plan_init(
                old.cast(),
                log.cast(),
                absorbed_buf.as_mut_ptr() as *mut c_void,
                &mut max_gen,
                output,
                eb,
            )
        })?;
        let absorbed_ptr = absorbed_buf.as_ptr() as *const c_void;

        let naff_u = naff as usize;
        let mut ptruns: Vec<Vec<TrackRun>> = Vec::with_capacity(naff_u);
        let mut aff_orig_gens: HashSet<u64> = HashSet::new();
        for a in 0..naff {
            let (rcnt, local_off) =
                sift_pg_base::guard::host_out((0u32, 0u32), |(rcnt, local_off), eb| {
                    sift_f2b_hook_lineage_aff_read_runs(
                        old.cast(),
                        aff.cast(),
                        a,
                        runs,
                        rcnt,
                        local_off,
                        eb,
                    )
                })?;
            let mut v = Vec::with_capacity(rcnt as usize);
            for r in 0..rcnt {
                let sr = *runs.add((local_off + r) as usize);
                v.push(TrackRun {
                    local_base: sr.local_base,
                    part_gen: sr.part_gen,
                    physical_first: sr.physical_first,
                    granule_count: sr.granule_count,
                    orig_gen: sr.part_gen,
                    orig_phys: sr.physical_first,
                });
                if sr.part_gen != 0 {
                    aff_orig_gens.insert(sr.part_gen);
                }
            }
            ptruns.push(v);
        }

        let ne = nevents as usize;
        let mut ev_aidx = vec![naff; ne];
        let mut ev_off = vec![0usize; ne];
        let mut ev_cnt = vec![0usize; ne];
        let mut by_old: Vec<EvGm> = Vec::new();
        for e in 0..nevents {
            let mut ev_ptr = ptr::null();
            let (mut flags, mut nmap) = (0u32, 0u32);
            let mut part_id = 0u64;
            let mut gmap = ptr::null();

            sift_f2b_hook_lineage_ev_info(
                log.cast(),
                e,
                &mut ev_ptr,
                &mut flags,
                &mut part_id,
                &mut nmap,
                &mut gmap,
            );

            let is_full_pure = (flags & (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP))
                == (SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP);
            let is_partial_pure = (flags & SIFT_LINEAGE_F_PARTIAL_MAP) != 0;
            let mut aidx = naff;
            let has_aff = sift_f2b_hook_gen_map_find(part_to_aff, part_id + 1, &mut aidx);
            if !(is_full_pure || is_partial_pure) || nmap == 0 || gmap.is_null() || !has_aff {
                continue;
            }
            let gm_slice = slice::from_raw_parts(gmap, nmap as usize);
            let ev_valid = gm_slice.iter().all(|gm| {
                gm.ngranules > 0
                    && gm.old_gen != 0
                    && gm.new_gen != 0
                    && u64::from(gm.old_granule) + u64::from(gm.ngranules) <= u64::from(u32::MAX)
                    && u64::from(gm.new_granule) + u64::from(gm.ngranules) <= u64::from(u32::MAX)
            });
            if !ev_valid {
                continue;
            }
            let off = by_old.len();
            for gm in gm_slice {
                if sift_f2b_hook_lineage_map_holds(
                    ev_ptr.cast(),
                    gm,
                    absorbed_ptr.cast(),
                    read_bloom,
                ) {
                    by_old.push(EvGm { ev_idx: e, gm: *gm });
                }
            }
            let cnt = by_old.len() - off;
            if cnt > 0 {
                ev_aidx[e as usize] = aidx;
                ev_off[e as usize] = off;
                ev_cnt[e as usize] = cnt;
            }
        }

        if by_old.len() > 1 {
            let mut by_new = by_old.clone();
            by_old.sort_unstable_by_key(|x| (x.ev_idx, x.gm.old_gen, x.gm.old_granule));
            by_new.sort_unstable_by_key(|x| (x.ev_idx, x.gm.new_gen, x.gm.new_granule));
            for i in 1..by_old.len() {
                if by_old[i].ev_idx == by_old[i - 1].ev_idx
                    && by_old[i].gm.old_gen == by_old[i - 1].gm.old_gen
                    && by_old[i].gm.old_granule
                        < by_old[i - 1].gm.old_granule + by_old[i - 1].gm.ngranules
                {
                    ev_aidx[by_old[i].ev_idx as usize] = naff;
                }
                if by_new[i].ev_idx == by_new[i - 1].ev_idx
                    && by_new[i].gm.new_gen == by_new[i - 1].gm.new_gen
                    && by_new[i].gm.new_granule
                        < by_new[i - 1].gm.new_granule + by_new[i - 1].gm.ngranules
                {
                    ev_aidx[by_new[i].ev_idx as usize] = naff;
                }
            }
        }

        for e in 0..ne {
            let aidx = ev_aidx[e] as usize;
            if aidx >= naff_u {
                continue;
            }
            let gms = &by_old[ev_off[e]..ev_off[e] + ev_cnt[e]];
            let any_match = ptruns[aidx].iter().any(|tr| {
                if tr.part_gen == 0 {
                    return false;
                }
                let m = find_first_gm(gms, tr.part_gen, 0);
                m < gms.len() && gms[m].gm.old_gen == tr.part_gen
            });
            if !any_match {
                continue;
            }
            let mut next_tr: Vec<TrackRun> = Vec::with_capacity(ptruns[aidx].len());
            for &tr in &ptruns[aidx] {
                if tr.part_gen == 0 {
                    next_tr.push(tr);
                    continue;
                }
                let mut cur = tr.physical_first;
                let end = tr.physical_first + tr.granule_count;
                let mut m = find_first_gm(gms, tr.part_gen, cur);
                while m < gms.len() && cur < end {
                    let gm = gms[m].gm;
                    if gm.old_gen != tr.part_gen || gm.old_granule >= end {
                        break;
                    }
                    let lo = cur.max(gm.old_granule);
                    let hi = end.min(gm.old_granule + gm.ngranules);
                    if lo > cur {
                        next_tr.push(TrackRun {
                            local_base: tr.local_base + u64::from(cur - tr.physical_first),
                            part_gen: tr.part_gen,
                            physical_first: cur,
                            granule_count: lo - cur,
                            orig_gen: tr.orig_gen,
                            orig_phys: tr.orig_phys + (cur - tr.physical_first),
                        });
                    }
                    next_tr.push(TrackRun {
                        local_base: tr.local_base + u64::from(lo - tr.physical_first),
                        part_gen: gm.new_gen,
                        physical_first: gm.new_granule + (lo - gm.old_granule),
                        granule_count: hi - lo,
                        orig_gen: tr.orig_gen,
                        orig_phys: tr.orig_phys + (lo - tr.physical_first),
                    });
                    cur = hi;
                    m += 1;
                }
                if cur < end {
                    next_tr.push(TrackRun {
                        local_base: tr.local_base + u64::from(cur - tr.physical_first),
                        part_gen: tr.part_gen,
                        physical_first: cur,
                        granule_count: end - cur,
                        orig_gen: tr.orig_gen,
                        orig_phys: tr.orig_phys + (cur - tr.physical_first),
                    });
                }
            }
            ptruns[aidx] = next_tr;
        }

        let mut still_retired: HashSet<u64> = HashSet::new();
        let mut nremapped_g = 0u64;
        let mut gen_swaps: Vec<CSiftScopeGenSwap> = Vec::new();
        let mut cov: Vec<(u64, u32, u32)> = Vec::new();
        for runs_a in &mut ptruns {
            for tr in runs_a.iter_mut() {
                if tr.part_gen == 0 {
                    continue;
                }
                if tr.part_gen != tr.orig_gen {
                    if !sift_f2b_hook_u64set_has(added_set, tr.part_gen) {
                        tr.part_gen = tr.orig_gen;
                        tr.physical_first = tr.orig_phys;
                    } else {
                        nremapped_g += u64::from(tr.granule_count);
                        gen_swaps.push(CSiftScopeGenSwap {
                            old_gen: tr.orig_gen,
                            new_gen: tr.part_gen,
                        });
                        cov.push((tr.part_gen, tr.physical_first, tr.granule_count));
                    }
                }
                if tr.part_gen != 0 && sift_f2b_hook_u64set_has(retired_set, tr.part_gen) {
                    still_retired.insert(tr.part_gen);
                }
            }
        }
        gen_swaps.sort_unstable();
        gen_swaps.dedup();
        if nremapped_g == 0 {
            *ok_out = false;
            return Ok(());
        }

        let d = &*diff;
        let want_bytes = !d.added_bytes.is_null();
        cov.sort_unstable_by_key(|&(pg, pf, _)| (pg, pf));
        let mut mand_parts: Vec<CSiftScopeNewPart> = Vec::new();
        let mut mand_bytes: Vec<u64> = Vec::new();
        let mut opt_parts: Vec<CSiftScopeNewPart> = Vec::new();
        let mut opt_bytes: Vec<u64> = Vec::new();
        let mut nprod = 0u32;
        for (i, &np) in sift_pg_base::guard::opt_slice(d.added, d.nadded as usize)
            .iter()
            .enumerate()
        {
            let nb = if want_bytes { *d.added_bytes.add(i) } else { 0 };
            let lo = cov.partition_point(|&(pg, _, _)| pg < np.part_gen);
            let mut cur = 0u32;
            let (mut any_cov, mut any_uncov) = (false, false);
            for &(pg, pf, cnt) in &cov[lo..] {
                if pg != np.part_gen {
                    break;
                }
                if pf < cur || u64::from(pf) + u64::from(cnt) > u64::from(np.ngranules) {
                    *ok_out = false;
                    return Ok(());
                }
                any_cov = true;
                if pf > cur {
                    push_gap_part(
                        np,
                        nb,
                        cur,
                        pf - cur,
                        want_bytes,
                        &mut mand_parts,
                        &mut mand_bytes,
                    );
                    any_uncov = true;
                }
                cur = pf + cnt;
            }
            if !any_cov {
                opt_parts.push(np);
                if want_bytes {
                    opt_bytes.push(nb);
                }
            } else {
                nprod += 1;
                if cur < np.ngranules {
                    push_gap_part(
                        np,
                        nb,
                        cur,
                        np.ngranules - cur,
                        want_bytes,
                        &mut mand_parts,
                        &mut mand_bytes,
                    );
                    any_uncov = true;
                }
                if !any_uncov {
                    max_gen = max_gen.max(np.part_gen);
                }
            }
        }

        let nmand = mand_parts.len();
        let ntot = nmand + opt_parts.len();
        let ex_parts = concat_host_vecs(&mand_parts, &opt_parts)?;
        let ex_bytes = if want_bytes {
            concat_host_vecs(&mand_bytes, &opt_bytes)?
        } else {
            ptr::null_mut()
        };
        let gs_ptr = if !gen_swaps.is_empty() {
            let p = host_palloc(gen_swaps.len() * size_of::<CSiftScopeGenSwap>(), false)?
                as *mut CSiftScopeGenSwap;
            sift_pg_base::guard::write_slice(p, gen_swaps.as_ref());
            p
        } else {
            ptr::null_mut()
        };
        let mut rem_vec: Vec<u64> = Vec::new();
        for &rg in sift_pg_base::guard::opt_slice(d.retired, d.nretired as usize) {
            if !aff_orig_gens.contains(&rg) || still_retired.contains(&rg) {
                rem_vec.push(rg);
            }
        }
        let rem_ptr = if !rem_vec.is_empty() {
            let p = host_palloc(rem_vec.len() * size_of::<u64>(), false)? as *mut u64;
            sift_pg_base::guard::write_slice(p, rem_vec.as_ref());
            p
        } else {
            ptr::null_mut()
        };
        let total_tr: usize = ptruns.iter().map(Vec::len).sum();
        let emit_runs = if total_tr > 0 {
            host_palloc(total_tr * size_of::<CScopeGenerationRunV3>(), false)?
                as *mut CScopeGenerationRunV3
        } else {
            ptr::null_mut()
        };
        let emit_cnts = host_palloc(naff_u.max(1) * size_of::<u32>(), true)? as *mut u32;
        let mut off = 0usize;
        for (a, runs_a) in ptruns.iter().enumerate() {
            sift_f2b_hook_lineage_aff_set_off(aff.cast(), a as u32, off as u32);
            *emit_cnts.add(a) = runs_a.len() as u32;

            for tr in runs_a {
                *emit_runs.add(off) = CScopeGenerationRunV3 {
                    local_base: tr.local_base,
                    part_gen: tr.part_gen,
                    physical_first: tr.physical_first,
                    granule_count: tr.granule_count,
                };

                off += 1;
            }
        }

        *out = CSiftHandoffRemap {
            extra: CSiftHandoffExtra {
                parts: ex_parts,
                bytes: ex_bytes,
                n: ntot as u32,
                min_added: nmand as u32,
                nprod,
                pad: 0,
            },
            gen_swaps: gs_ptr,
            ngen_swaps: gen_swaps.len() as u32,
            pad0: 0,
            max_gen,
            rem_retired: rem_ptr,
            nrem_retired: rem_vec.len() as u32,
            pad1: 0,
            emit_runs,
            emit_cnts,
        };
        *ok_out = true;

        Ok(())
    }
}
