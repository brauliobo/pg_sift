use super::super::absorb_rt::sift_pg_manifest_read_parts;
#[cfg(feature = "testing")]
use super::super::pg_leaf::debug1_str;
use super::super::structs::{CScopeParts, CScopeSlot};
use super::*;
use crate::c::sift_host_free;
use crate::cube::abi::{SiftScopeMetaC, SiftScopePairMapC};
use crate::cube::object::part_at;
use crate::scope::store::Phase;
use crate::scope::store::cfg::structs::CScopeCfgFull;
use crate::scope::store::refresh::budget::CSiftF2PartDiff;
use crate::scope::store::refresh::rt::sift_f2b_hook_part_shape_run;
use crate::scope::store::types::{
    CGenMap, CManifestRead, sift_pg_gen_map_init, sift_pg_limit_exceeded_err, sift_pg_meta_map, sift_pg_scan_parts_new,
};
use core::ptr;
use sift_pg_base::abi::sift_types::CSiftPartDesc;
unsafe fn attach_lazy(
    p: &mut CScopeParts,
    old: &SiftScopeMetaC,
    mr: &CManifestRead,
    plan: &V3ScanPlan,
    scap: i32,
) -> Result<(), SiftError> {
    unsafe {
        p.lazy_v3 = true;
        p.lazy_old = old;
        p.lazy_extra_rows = plan.skipped_rows;
        p.mr = *mr;
        p.lazy_loaded = super::super::state::alloc_copy_min1(&plan.mr_dirty)?;
        let so = (crate::f2::scope::store::common::host_palloc((scap.max(1) as usize) * 4, false)?).cast::<i32>();
        p.slot_order = so;
        for i in 0..p.n.get().max(0) {
            p.slot_order.add(i as usize).write(i);
        }
        sift_pg_gen_map_init(&mut p.part_id_map, (mr.n.max(1)) as u32)?;
        let entries_s = sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize);
        for k in 0..mr.n.max(0) as usize {
            let pid = entries_s[k].part_id;
            p.part_id_map.insert(pid + 1, k as u32);
        }
        Ok(())
    }
}
pub(crate) unsafe fn refresh_parts<'a>(
    input: &'a crate::scope::store::refresh::main_rt::RefreshInput<'_>,
    cfg: &CScopeCfgFull,
    pm: &mut SiftScopePairMapC,
    old: &SiftScopeMetaC,
    df: &CSiftF2PartDiff,
) -> Result<&'a mut CScopeParts, SiftError> {
    unsafe {
        let (heap, rel, st, sn, mr) = (
            input.heap,
            input.storage.base.cast(),
            core::ptr::from_ref(input.store).cast_mut().cast(),
            input.snap,
            input.mr,
        );
        let cx = crate::f2::scope::store::common::mcxt_create_child(c"scope refresh parts", false)?;
        let _context = sift_pg_base::pg::PgMcxtGuard::switch(cx);
        let mr_parts: u32 = (0..mr.n.max(0) as usize).map(|k| (*mr.entries.add(k)).nparts).sum();
        let nadded = df.nadded;
        let scap = (mr_parts + old.hdr.nparts + nadded) as i32;
        let mut p_ptr = ptr::null_mut();
        sift_pg_scan_parts_new(
            sift_pg_base::pg::held(rel),
            st,
            sift_pg_base::pg::held(heap),
            (&raw const *cfg).cast(),
            sift_pg_base::pg::held(sn),
            ptr::from_mut(pm).cast(),
            scap,
            &mut p_ptr,
        )?;
        let p = &mut *p_ptr;
        let mut named = CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 };
        let mut plan = None;
        let mut runs = Vec::new();
        let mut next = Vec::new();
        let iv3 = is_native_v3(old);
        if iv3 {
            let mut fp: Vec<u64> =
                sift_pg_base::guard::opt_slice(df.added, nadded as usize).iter().map(|part| part.part_id).collect();
            fp.extend_from_slice(sift_pg_base::guard::opt_slice(df.absorbing, df.nabsorbing as usize));
            fp.sort_unstable();
            fp.dedup();
            let allow_lazy = !df.partial && !df.no_v3_skip;
            if let Some(scan) = v3_scan(old, mr, allow_lazy, &fp)? {
                plan = Some(scan.plan);
                runs = scan.runs;
            } else {
                let offset =
                    old.root_v3.directory_off + old.root_v3.npartitions * size_of::<ScopePartitionV3C>() as u64;
                runs = run_buffer(old.hdr.nparts)?;
                if !runs.is_empty() {
                    old.part_dir.get().read_slice(offset, &mut runs)?;
                }
            }
            next.try_reserve_exact(runs.len())
                .map_err(|_| SiftError::oom("out of memory indexing scope runs", String::new()))?;
            next.resize(runs.len(), u32::MAX);
            sift_pg_gen_map_init(&mut named, runs.len().max(1) as u32)?;
            for (i, run) in runs.iter().enumerate().rev() {
                if run.part_gen != 0 {
                    next[i] = named.find(run.part_gen).unwrap_or(u32::MAX);
                    named.insert(run.part_gen, i as u32);
                }
            }
        } else {
            sift_pg_meta_map(old, &mut named)?;
        }
        let has_add = nadded > 0;
        let mut abase: Vec<u64> = Vec::new();
        let mut anext: Vec<u32> = Vec::new();
        let mut ahead = CGenMap { gen_arr: ptr::null_mut(), val_arr: ptr::null_mut(), mask: 0, _pad: 0 };
        if has_add {
            let mut nxt = old.hdr.total_granules;
            abase.resize(nadded as usize, 0);
            anext.resize(nadded as usize, u32::MAX);
            sift_pg_gen_map_init(&mut ahead, nadded.max(1))?;
            for i in 0..(nadded as usize) {
                let np = *df.added.add(i);
                if nxt > u64::from(u32::MAX) - u64::from(np.ngranules) {
                    return sift_pg_limit_exceeded_err(
                        c"scope summary granule index exceeds limit".as_ptr(),
                        c"Rebuild the scope summary to compact granule indices.".as_ptr(),
                    )
                    .map(|()| p);
                }
                abase[i] = nxt;
                nxt += u64::from(np.ngranules);
            }
            for i in (0..(nadded as usize)).rev() {
                let pg = (*df.added.add(i)).part_gen;
                anext[i] = ahead.find(pg).unwrap_or(u32::MAX);
                ahead.insert(pg, i as u32);
            }
        }
        Phase::RefreshParts.visit();
        #[cfg(feature = "testing")]
        let (mut descriptors, mut visits) = (0, 0);
        let entries_s = sift_pg_base::guard::opt_slice(mr.entries, mr.n.max(0) as usize);
        for k in 0..mr.n.max(0) as usize {
            if plan.as_ref().is_some_and(|plan| !plan.mr_dirty[k]) {
                continue;
            }
            let e = &entries_s[k];
            let (mut pts, mut np) = (ptr::null_mut(), 0i32);
            sift_pg_manifest_read_parts(rel.cast::<sift_abi::HostRel>().as_ref(), e, &mut pts, &mut np)?;
            Phase::RefreshManifestPart.visit();
            #[cfg(feature = "testing")]
            {
                descriptors += np;
            }
            for pd in sift_pg_base::guard::opt_slice(pts, np.max(0) as usize) {
                let at_wm = (old.hdr.flags & SIFT_SMETA_L2_ONLY) == 0 || pd.level >= 2;
                if !at_wm {
                    continue;
                }
                let (mut ng, mut nr) = (0u32, 0u64);
                sift_f2b_hook_part_shape_run(
                    rel.cast::<sift_abi::HostRel>().as_ref(),
                    &*(pd as *const CSiftPartDesc).cast(),
                    e.part_id as u32,
                    &mut ng,
                    &mut nr,
                )?;
                if ng == 0 {
                    continue;
                }
                if let Some(at) = named.find(pd.part_gen) {
                    if iv3 {
                        Phase::AddV3Slots.visit();
                        let mut r = at;
                        while r != u32::MAX {
                            #[cfg(feature = "testing")]
                            {
                                visits += 1;
                            }
                            let rn = runs[r as usize];
                            let (base, ng) = (rn.local_base as u32, rn.granule_count);
                            p.add_slot(CScopeSlot::new(pd, e.part_id, base, ng, rn.physical_first))?;
                            r = next[r as usize];
                        }
                    } else {
                        let pe = part_at(old, at)?;
                        p.add_slot(CScopeSlot::new(pd, e.part_id, pe.base_granule_idx, ng, 0))?;
                    }
                }
                if has_add && let Some(at) = ahead.find(pd.part_gen) {
                    let mut i = at;
                    while i != u32::MAX {
                        let ad = *df.added.add(i as usize);
                        let base = abase[i as usize] as u32;
                        p.add_slot(CScopeSlot::new(pd, e.part_id, base, ad.ngranules, ad.phys_first))?;
                        i = anext[i as usize];
                    }
                }
            }
            sift_pg_base::guard::free_opt(pts);
        }
        if p.n.get() > 1 {
            let sl = sift_pg_base::guard::opt_slice_mut(p.s, p.n.get().max(0) as usize);
            sift_host::sort::sort_by_key(&mut sl[..], |s| s.base);
        }
        if let Some(plan) = plan.as_ref().filter(|plan| plan.skipped_parts > 0) {
            attach_lazy(p, old, mr, plan, scap)?;
        }
        #[cfg(feature = "testing")]
        let (lp, zp) = plan.as_ref().map_or((mr.n as u32, 0), |plan| (plan.dirty_parts, plan.skipped_parts));
        #[cfg(feature = "testing")]
        debug1_str(&format!(
            "scope refresh parts: partitions={} loaded={lp} lazy={zp} descriptors={descriptors} v3_run_visits={visits}",
            mr.n
        ));
        if has_add {
            if !ahead.gen_arr.is_null() {
                sift_host_free(ahead.gen_arr);
            }
            if !ahead.val_arr.is_null() {
                sift_host_free(ahead.val_arr);
            }
        }
        if iv3 {
            crate::scope::store::common::free_nonnull_ptrs(&[named.gen_arr.cast(), named.val_arr.cast()]);
        }
        Ok(p)
    }
}
