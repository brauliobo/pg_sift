use crate::cube::abi::ScopeGenerationRunV3C;
use crate::cube::abi::{SiftScopeAbsorbedC, SiftScopeMetaC};
use crate::f2::scope::common::{SIFT_LINEAGE_F_GRANULE_MAP, SIFT_LINEAGE_F_PURE};
use crate::scope::store::Phase;
use crate::scope::store::common::CScopeNewPart;
use crate::scope::store::dims::lin_rt::sift_f2b_hook_lineage_map_holds;
use crate::scope::store::prebuilt_lineage::CSiftLineageLog;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use core::mem::size_of;
use sift_abi::pg::BLCKSZ;
use sift_f2_scope_store::lineage_handoff_exec::{V3AffPart, V3RemapFallback};
use std::collections::{HashMap, HashSet};
const SIFT_LINEAGE_F_PARTIAL_MAP: u32 = 32;
pub use crate::shared::CSiftLineageGranMap;
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub struct CSiftScopeGenSwap {
    pub old_gen: u64,
    pub new_gen: u64,
}
#[derive(Debug)]
pub(super) struct RemapChanges {
    pub parts: Vec<CScopeNewPart>,
    pub bytes: Vec<u64>,
    pub min_added: u32,
    pub swaps: Vec<CSiftScopeGenSwap>,
    pub retired: Vec<u64>,
}
use sift_f2_scope_store::lineage_remap::{Relocation, TrackedRun, relocate};
fn push_gap_part(
    np: CScopeNewPart,
    nb: u64,
    phys_first: u32,
    gap: u32,
    want_bytes: bool,
    mand_parts: &mut Vec<CScopeNewPart>,
    mand_bytes: &mut Vec<u64>,
) {
    mand_parts.push(CScopeNewPart {
        part_gen: np.part_gen,
        ngranules: gap,
        _pad0: 0,
        part_id: np.part_id,
        phys_first,
        _pad1: 0,
    });
    if want_bytes {
        let gb = (BLCKSZ as u64).max(nb.saturating_mul(u64::from(gap)).div_ceil(u64::from(np.ngranules)));
        mand_bytes.push(gb);
    }
}
const _: () = assert!(size_of::<CSiftLineageGranMap>() == 32);
const _: () = assert!(size_of::<ScopeGenerationRunV3C>() == 24);
const _: () = assert!(size_of::<CSiftScopeGenSwap>() == 16);
crate::scope::store::pg::pg_safe_fns! {
    pub(super) plan_remap(
    old: &SiftScopeMetaC,
    d: &CSiftF2PartDiff,
    log: &CSiftLineageLog<'_>,
    absorbed: &SiftScopeAbsorbedC,
    aff: &[V3AffPart],
    read_bloom: u64,
) -> Result<Option<(V3RemapFallback, RemapChanges)>, sift_host::SiftError> => {
        Phase::LineagePlanRemap.visit();
        let retired = sift_pg_base::guard::opt_slice(d.retired, d.nretired as usize);
        let added = sift_pg_base::guard::opt_slice(d.added, d.nadded as usize);
        let retired_set: HashSet<_> = retired.iter().copied().collect();
        let added_set: HashSet<_> = added.iter().map(|p| p.part_gen).collect();
        let part_to_aff: HashMap<_, _> = aff.iter().enumerate().map(|(i, part)| (part.part_id, i)).collect();
        let mut max_gen = old.hdr.max_part_gen;
        let naff_u = aff.len();
        let mut ptruns: Vec<Vec<TrackedRun>> = Vec::with_capacity(naff_u);
        let mut aff_orig_gens: HashSet<u64> = HashSet::new();
        let mut original = Vec::new();
        for part in aff {
            original.resize(part.rcnt as usize, ScopeGenerationRunV3C::default());
            if !original.is_empty() {
                old.part_dir.get().read_slice(part.pdir.generation_runs_off, &mut original)?;
            }
            aff_orig_gens.extend(original.iter().map(|r| r.part_gen).filter(|&g| g != 0));
            ptruns.push(original.iter().copied().map(TrackedRun::from).collect());
        }
        let mut moves = Vec::new();
        for event in log.events() {
            let flags = event.header().flags;
            let pure = SIFT_LINEAGE_F_PURE | SIFT_LINEAGE_F_GRANULE_MAP;
            if flags & pure != pure && flags & SIFT_LINEAGE_F_PARTIAL_MAP == 0 {
                continue;
            }
            let Some(&idx) = part_to_aff.get(&event.header().part_id) else { continue };
            moves.clear();
            for gm in event.gran_map() {
                let relocation = Relocation {
                    source: (gm.old_gen, gm.old_granule),
                    target: (gm.new_gen, gm.new_granule),
                    count: gm.ngranules,
                };
                if !relocation.valid() {
                    moves.clear();
                    break;
                }
                if sift_f2b_hook_lineage_map_holds(event, gm, absorbed, read_bloom) {
                    moves.push(relocation);
                }
            }
            relocate(&mut ptruns[idx], &mut moves);
        }
        let mut still_retired: HashSet<u64> = HashSet::new();
        let mut nremapped_g = 0u64;
        let mut gen_swaps: Vec<CSiftScopeGenSwap> = Vec::new();
        let mut cov: Vec<(u64, u32, u32)> = Vec::new();
        for runs_a in &mut ptruns {
            for tr in runs_a.iter_mut() {
                if tr.run.part_gen == 0 {
                    continue;
                }
                if tr.run.part_gen != tr.original_gen {
                    if !added_set.contains(&tr.run.part_gen) {
                        tr.restore();
                    } else {
                        nremapped_g += u64::from(tr.run.granule_count);
                        gen_swaps.push(CSiftScopeGenSwap { old_gen: tr.original_gen, new_gen: tr.run.part_gen });
                        cov.push((tr.run.part_gen, tr.run.physical_first, tr.run.granule_count));
                    }
                }
                if tr.run.part_gen != 0 && retired_set.contains(&tr.run.part_gen) {
                    still_retired.insert(tr.run.part_gen);
                }
            }
        }
        gen_swaps.sort_unstable();
        gen_swaps.dedup();
        if nremapped_g == 0 {
            return Ok(None);
        }
        let want_bytes = !d.added_bytes.is_null();
        sift_host::sort::sort_unstable_by_key(&mut cov[..], |&(pg, pf, _)| (pg, pf));
        let mut mand_parts: Vec<CScopeNewPart> = Vec::new();
        let mut mand_bytes: Vec<u64> = Vec::new();
        let mut opt_parts: Vec<CScopeNewPart> = Vec::new();
        let mut opt_bytes: Vec<u64> = Vec::new();
        let mut nprod = 0u32;
        for (i, &np) in added.iter().enumerate() {
            let nb = if want_bytes { sift_pg_base::guard::opt_slice(d.added_bytes, d.nadded as usize)[i] } else { 0 };
            let lo = cov.partition_point(|&(pg, _, _)| pg < np.part_gen);
            let mut cur = 0u32;
            let (mut any_cov, mut any_uncov) = (false, false);
            for &(pg, pf, cnt) in &cov[lo..] {
                if pg != np.part_gen {
                    break;
                }
                if pf < cur || u64::from(pf) + u64::from(cnt) > u64::from(np.ngranules) {
                    return Ok(None);
                }
                any_cov = true;
                if pf > cur {
                    push_gap_part(np, nb, cur, pf - cur, want_bytes, &mut mand_parts, &mut mand_bytes);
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
                    push_gap_part(np, nb, cur, np.ngranules - cur, want_bytes, &mut mand_parts, &mut mand_bytes);
                    any_uncov = true;
                }
                if !any_uncov {
                    max_gen = max_gen.max(np.part_gen);
                }
            }
        }
        let min_added = mand_parts.len() as u32;
        mand_parts.append(&mut opt_parts);
        mand_bytes.append(&mut opt_bytes);
        let retired: Vec<_> =
            retired.iter().copied().filter(|g| !aff_orig_gens.contains(g) || still_retired.contains(g)).collect();
        let mut emit_runs = Vec::with_capacity(ptruns.iter().map(Vec::len).sum());
        let mut emit_cnts = Vec::with_capacity(naff_u);
        let mut local_offs = Vec::with_capacity(naff_u);
        for group in ptruns {
            local_offs.push(emit_runs.len() as u32);
            emit_cnts.push(group.len() as u32);
            emit_runs.extend(group.into_iter().map(|tr| tr.run));
        }
        let runs = V3RemapFallback {
            has_extra_or_rem: !mand_parts.is_empty() || !retired.is_empty(),
            nprod,
            new_max_gen: max_gen,
            emit_runs,
            emit_cnts,
            local_offs,
        };
        let changes = RemapChanges { parts: mand_parts, bytes: mand_bytes, min_added, swaps: gen_swaps, retired };
        Ok(Some((runs, changes)))
    };
}
