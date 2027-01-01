use super::absorb_rt::sift_pg_manifest_read_parts;
use super::query_rt::sift_pg_over_slot_of;
use super::structs::CScopeSlot;
use crate::c::sift_host_free;
use crate::cube::abi::{ScopeGenerationRunV3C, ScopePartitionV3C};
use crate::f2::cube::abi::SiftScopeMetaC;
pub(crate) use crate::scope::store::pg::{
    sift_pg_partentry_at_watermark, sift_pg_pck2_iter_diff_live, sift_pg_reconcile_should_rebuild,
};
use crate::scope::store::types::{CGenMap, CManifestRead, sift_pg_gen_map_init};
use core::mem::size_of;
use core::ptr;
use sift_f2_scope_store::hooks_exec2::{V3ManifestItem, V3ScanPlan, plan_v3_partition_scan};
use sift_host::SiftError;
pub(crate) mod lazy_run_index;
pub(crate) use self::lazy_run_index::*;
pub(crate) use crate::f2::consts::SIFT_SMETA_CODED_MEM;
pub(super) use crate::f2::consts::SIFT_SMETA_L2_ONLY;
pub(super) use crate::f2::scope::common::SIFT_SMETA_NATIVE_V3;
#[repr(C)]
pub(crate) struct CReconcileCost {
    pub changed_members: u64,
    pub total_members: u64,
    pub ckpt_pairs: u64,
    pub live_pairs: u64,
    pub granules: u64,
    pub rounds: u64,
    pub rebuild_steps: u64,
    pub can_resume: bool,
    pub _pad: [u8; 7],
}
pub(crate) use crate::f2::scope::common::sift_scope_pairs_multiset;
pub(crate) use sift_scope_pairs_multiset as sift_pg_pairs_multiset;
#[inline]
pub(super) fn is_native_v3(m: &SiftScopeMetaC) -> bool {
    (m.hdr.flags & SIFT_SMETA_NATIVE_V3) != 0 && m.part_dir.len() > 0
}
pub(super) unsafe fn v3_can_skip(
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    ask: bool,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if !ask || !is_native_v3(old) || old.hdr.max_part_gen == 0 || old.root_v3.npartitions == 0 {
            return Ok(false);
        }
        let p0: ScopePartitionV3C = old.part_dir.get().read(old.root_v3.directory_off)?;
        let single_zero = p0.partition_id == 0 && (mr.n > 1 || (mr.n == 1 && (*mr.entries).part_id != 0));
        Ok(!single_zero)
    }
}
pub(super) struct V3Scan {
    pub plan: V3ScanPlan,
    pub runs: Vec<ScopeGenerationRunV3C>,
}
fn run_buffer(len: u32) -> Result<Vec<ScopeGenerationRunV3C>, SiftError> {
    let mut runs = Vec::new();
    runs.try_reserve_exact(len as usize)
        .map_err(|_| SiftError::oom("out of memory reading scope runs", String::new()))?;
    runs.resize(len as usize, ScopeGenerationRunV3C::default());
    Ok(runs)
}
pub(super) unsafe fn v3_scan(
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    allow_skip: bool,
    forced: &[u64],
) -> Result<Option<V3Scan>, SiftError> {
    unsafe {
        if !v3_can_skip(old, mr, allow_skip)? {
            return Ok(None);
        }
        let npd = old.root_v3.npartitions as usize;
        let mut pd = vec![ScopePartitionV3C::default(); npd];
        old.part_dir.get().read_slice(old.root_v3.directory_off, &mut pd)?;
        let mr_n = mr.n.max(0) as usize;
        let mut mi = Vec::with_capacity(mr_n.max(1));
        for k in 0..mr_n {
            let e = &*mr.entries.add(k);
            mi.push(V3ManifestItem {
                part_id: e.part_id,
                manifest_gen: e.manifest_gen,
                total_rows: e.total_rows,
                nparts: e.nparts,
                at_watermark: sift_pg_partentry_at_watermark(mr.entries.add(k).cast()),
            });
        }
        let plan =
            plan_v3_partition_scan(&pd, &mi, forced, old.hdr.flags & SIFT_SMETA_L2_ONLY != 0, old.hdr.max_part_gen);
        let mut runs = run_buffer(plan.total_runs)?;
        let mut remaining = runs.as_mut_slice();
        for &(offset, count) in &plan.read_batches {
            let (batch, rest) = remaining
                .split_at_mut_checked(count as usize)
                .ok_or_else(|| SiftError::invariant("scope directory run count overflow"))?;
            old.part_dir.get().read_slice(offset, batch)?;
            remaining = rest;
        }
        Ok(Some(V3Scan { plan, runs }))
    }
}
#[inline]
pub(super) fn read_v3_run_at(
    m: &SiftScopeMetaC,
    runs_off: u64,
    idx: u64,
) -> Result<ScopeGenerationRunV3C, sift_host::SiftError> {
    m.part_dir.get().read_nth(runs_off, idx)
}
pub(crate) unsafe fn sift_f2b_hook_lazy_slot_load_run<'a>(
    p: &'a crate::scope::store::structs::CScopeParts,
    gidx: u32,
    g: &mut u32,
) -> Result<&'a CScopeSlot, sift_host::SiftError> {
    unsafe {
        let Some(m) = p.lazy_old.as_ref() else {
            return Err(sift_host::SiftError::invariant("scope granule outside the parts"));
        };
        let (mut sp, mut fnd) = (ScopePartitionV3C::default(), false);
        for pi in 0..m.root_v3.npartitions {
            if fnd {
                break;
            }
            sp = m.part_dir.get().read_nth(m.root_v3.directory_off, pi)?;
            let lo = sift_host::sort::try_partition_point_u64(0, sp.generation_runs_count, |mid| {
                let rn = read_v3_run_at(m, sp.generation_runs_off, mid)?;
                Ok(rn.local_base + u64::from(rn.granule_count) <= u64::from(gidx))
            })?;
            if lo < sp.generation_runs_count {
                let rn = read_v3_run_at(m, sp.generation_runs_off, lo)?;
                if u64::from(gidx) >= rn.local_base && u64::from(gidx) < rn.local_base + u64::from(rn.granule_count) {
                    fnd = true;
                }
            }
        }
        let rcnt = if fnd { sp.generation_runs_count as u32 } else { 0 };
        let Some(mri) = (rcnt != 0).then(|| p.part_id_map.find(sp.partition_id + 1)).flatten() else {
            return Err(sift_host::SiftError::invariant("lazy v3 scope slot partition missing"));
        };
        if *p.lazy_loaded.add(mri as usize) {
            return Err(sift_host::SiftError::invariant("lazy v3 scope partition already loaded"));
        }
        *p.lazy_loaded.add(mri as usize) = true;
        let (mut pts, mut np) = (ptr::null_mut(), 0i32);
        let entry = p.mr.entries.add(mri as usize);
        sift_pg_manifest_read_parts(p.rel.cast::<sift_abi::HostRel>().as_ref(), entry, &mut pts, &mut np)?;
        let mut pdm = CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 };
        sift_pg_gen_map_init(&mut pdm, (np.max(1)) as u32)?;
        let pts_s = sift_pg_base::guard::opt_slice(pts, np.max(0) as usize);
        for j in 0..np.max(0) as usize {
            let pg = pts_s[j].part_gen;
            if pg != 0 {
                pdm.insert(pg, j as u32);
            }
        }
        let mut rns = vec![ScopeGenerationRunV3C::default(); rcnt as usize];
        let rs = m.part_dir.get().read_slice(sp.generation_runs_off, &mut rns);
        if rs.is_ok() {
            for rn in &rns {
                let Some(pj) = pdm.find(rn.part_gen) else {
                    continue;
                };
                let idx = p.n.get();
                let mut pos = idx as usize;
                let (desc, base) = (&pts_s[pj as usize], rn.local_base as u32);
                let sl =
                    p.add_slot(CScopeSlot::new(desc, sp.partition_id, base, rn.granule_count, rn.physical_first))?;
                while pos > 0 && p.slots()[*p.slot_order.add(pos - 1) as usize].base > sl.base {
                    *p.slot_order.add(pos) = *p.slot_order.add(pos - 1);
                    pos -= 1;
                }
                *p.slot_order.add(pos) = idx;
            }
        }
        if !pdm.gen_arr.is_null() {
            sift_host_free(pdm.gen_arr);
        }
        if !pdm.val_arr.is_null() {
            sift_host_free(pdm.val_arr);
        }
        sift_pg_base::guard::free_opt(pts);
        rs?;
        sift_pg_over_slot_of(p, gidx, g)
    }
}
