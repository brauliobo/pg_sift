use crate::cube::abi::SiftScopeRowHitsC;
use crate::f2::cube::abi::{
    SIFT_SCOPE_L1_CAP, SIFT_SMETA_CODED_MEM, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_MULTISET,
    SIFT_SMETA_PART_ALIGNED, SiftCubeKeyPlanC, SiftEntHomeC, SiftRefreshJobSnapC,
    SiftRefreshSpecInfoC, SiftScopeDirtyC, SiftScopeGranHeadC, SiftScopeGranRangeC,
    SiftScopeGranRefC, SiftScopeL1NodeC, SiftScopeL2RootC, SiftScopeMemberKeyC,
    SiftScopeMemberSpanC, SiftScopeMetaC, SiftScopePairMapC, SiftScopePartMapEntryC,
    SiftScopePartSwapC, StringInfoDataC, sift_f2a_gran_source_head,
    sift_f2a_gran_source_member_mask, sift_f2a_gran_source_runs, sift_f2a_phase_visit_refresh,
    sift_f2a_refresh_compact_rebuild, sift_f2a_refresh_mpost_hit_cb, sift_f2a_refresh_rebuild_cost,
    sift_f2a_refresh_set_dirty_out, sift_f2a_refresh_spec_info_raw, sift_f2a_refresh_walk_touched,
    sift_f2a_rjob_alloc, sift_f2a_rjob_flush_stats, sift_f2a_rjob_free, sift_f2a_rjob_get,
    sift_f2a_rjob_init_fields, sift_f2a_rjob_set_plans, sift_f2a_rjob_sub_granules_ptr,
    sift_f2a_scope_part_at,
};
use crate::f2::cube::assemble::{sift_rs_f2a_plan_drops_ex, sift_rs_f2a_refresh_run};
use crate::f2::cube::assemble_em::sift_rs_f2a_refresh_job_changed;
use crate::f2::cube::dirty::sift_rs_f2a_scope_held_granules;
use crate::f2::cube::kept::{sift_rs_f2a_refresh_free_plans, sift_rs_f2a_refresh_kept_init};
use crate::f2::cube::merge::scope_root_at;
use crate::f2::cube::mpost_read::sift_rs_f2a_mpost_lookup_parts;
use crate::f2::cube::native_v3::sift_rs_f2a_v3_copy_parts;
use crate::f2::cube::object::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
use crate::f2::cube::pair_ckpt_cow::sift_rs_f2a_pck2_keys_touched;
use crate::f2::cube::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_probed_subset, sift_spm_build, spm_key_of_res,
    spm_member_at_res, spm_member_lower_bound_res, spm_next_res, spm_ordinal_at_res,
    spm_owners_res,
};
use crate::f2::cube::part_contrib::{sift_scope_parts_base_order, sift_u64_sort_dedup};
use crate::f2::cube::row_delta::{sift_rs_f2a_scope_patch_membership, sift_rs_f2a_scope_take_rows};
use crate::f2::cube::{palloc, palloc_huge, pfree};
use crate::host::sift_host_current_mcxt;
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::opt_slice;
pub(super) unsafe fn load_node_and_hits(
    key_old: *const SiftScopeMetaC,
    idx: u32,
    d: *const SiftScopeDirtyC,
) -> Result<(SiftScopeL1NodeC, bool), sift_host::SiftError> {
    unsafe {
        let nd = crate::f2::cube::scope_node_at_val(key_old, idx)?;
        if usize::from(nd.nrefs) > SIFT_SCOPE_L1_CAP {
            let msg = format!("scope refresh: a node of {} refs", nd.nrefs);
            return Err(crate::err_of(SiftStatus::ErrInvariant, &msg));
        }
        let mut hits = false;
        if !d.is_null() {
            let dr = &*d;
            hits = sift_rs_f2a_scope_node_hits_any(
                key_old,
                &nd,
                opt_slice(dr.members, dr.nmembers as usize),
                dr.nmembers,
            )?;
        }
        Ok((nd, hits))
    }
}
pub(crate) mod combined;
pub mod dirty;
const GRANULE_ROW_CAP: usize = 1 << 14;
fn in_ranges(r: &[SiftScopeGranRangeC], g: u32) -> bool {
    let lo = r.partition_point(|e| e.hi <= g);
    lo < r.len() && g >= r[lo].lo && g < r[lo].hi
}
fn union_sorted(mut a: &[u32], mut b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    while let (Some(&x), Some(&y)) = (a.first(), b.first()) {
        let v = if x <= y {
            a = &a[1..];
            x
        } else {
            b = &b[1..];
            y
        };
        if out.last().copied() != Some(v) {
            out.push(v);
        }
    }
    for &v in a.iter().chain(b) {
        if out.last().copied() != Some(v) {
            out.push(v);
        }
    }
    out
}
unsafe fn key_pairs(
    pm: *const SiftScopePairMapC,
    keys: &[i64],
    multiset: bool,
    sub_out: &mut *mut SiftScopePairMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            return sift_rs_f2a_spm_probed_subset(&*pm, keys.as_ptr(), keys.len() as u32, sub_out);
        }
        let nk = pmr.nkeys as usize;
        let mut asked = vec![false; nk.max(1)];
        let mut a_rest = sift_pg_base::guard::opt_slice(pmr.scope_keys, nk);
        let mut b_rest = keys;
        let mut a_idx = 0usize;
        while let (Some(&sk), Some(&k)) = (a_rest.first(), b_rest.first()) {
            match sk.cmp(&k) {
                core::cmp::Ordering::Less => {
                    a_rest = &a_rest[1..];
                    a_idx += 1;
                }
                core::cmp::Ordering::Greater => {
                    b_rest = &b_rest[1..];
                }
                core::cmp::Ordering::Equal => {
                    asked[a_idx] = true;
                    a_rest = &a_rest[1..];
                    a_idx += 1;
                    b_rest = &b_rest[1..];
                }
            }
        }
        let mut n = 0u64;
        for i in 0..(pmr.nmembers as usize) {
            let (off0, off1) = (
                sift_pg_base::guard::opt_slice(pmr.offsets, pmr.nmembers as usize + 1)[i],
                sift_pg_base::guard::opt_slice(pmr.offsets, pmr.nmembers as usize + 1)[i + 1],
            );
            for j in off0..off1 {
                let ord = (sift_pg_base::guard::opt_slice(pmr.key_ordinals, pmr.npairs as usize)
                    [j as usize]) as usize;
                if asked[ord] {
                    n += 1;
                }
            }
        }
        let pairs = palloc_huge(
            (n.max(1) as usize) * size_of::<SiftScopeMemberKeyC>(),
            false,
        )
        .cast::<SiftScopeMemberKeyC>();
        let mut k = 0usize;
        let member_ids_s = sift_pg_base::guard::opt_slice(pmr.member_ids, pmr.nmembers as usize);
        for i in 0..(pmr.nmembers as usize) {
            let (mid, off0, off1) = (
                member_ids_s[i],
                sift_pg_base::guard::opt_slice(pmr.offsets, pmr.nmembers as usize + 1)[i],
                sift_pg_base::guard::opt_slice(pmr.offsets, pmr.nmembers as usize + 1)[i + 1],
            );
            for j in off0..off1 {
                let ord = (sift_pg_base::guard::opt_slice(pmr.key_ordinals, pmr.npairs as usize)
                    [j as usize]) as usize;
                if asked[ord] {
                    pairs.add(k).write(SiftScopeMemberKeyC {
                        member: mid,
                        key: sift_pg_base::guard::opt_slice(pmr.scope_keys, pmr.nkeys as usize)
                            [ord],
                    });
                    k += 1;
                }
            }
        }
        *sub_out = sift_spm_build(pairs, n, multiset);
        pfree(pairs);
        Ok(())
    }
}
#[derive(Copy, Clone)]
struct MemberKey {
    member: i64,
    k: u32,
}
struct MpostHitCtx {
    all: *const MemberKey,
    nall: usize,
    pairs: Vec<u64>,
}
pub unsafe extern "C" fn sift_rs_f2a_refresh_mpost_hit(arg: *mut c_void, member: i64, gidx: u32) {
    unsafe {
        let c = {
            sift_f2a_phase_visit_refresh(2);
            &mut *arg.cast::<MpostHitCtx>()
        };
        let slice = sift_pg_base::guard::opt_slice(c.all, c.nall);
        let j = slice.partition_point(|mk| mk.member < member);
        for mk in slice[j..].iter().take_while(|mk| mk.member == member) {
            c.pairs.push((u64::from(gidx) << 32) | u64::from(mk.k));
        }
    }
}
fn hits_add(hits: &mut [Vec<u32>], last: &mut [u32], k: usize, g: u32) {
    if last[k] == g + 1 {
        return;
    }
    last[k] = g + 1;
    hits[k].push(g);
}
unsafe fn granules_hit(
    old: &SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    coded: bool,
    hits: &mut [Vec<u32>],
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let oldr = {
            sift_f2a_phase_visit_refresh(3);
            old
        };
        let mut all: Vec<MemberKey> = Vec::new();
        for (k, dr) in opt_slice(dirty, ndirty as usize).iter().enumerate() {
            let members_s = sift_pg_base::guard::opt_slice(dr.members, dr.nmembers as usize);
            for i in 0..(dr.nmembers as usize) {
                all.push(MemberKey {
                    member: members_s[i],
                    k: k as u32,
                });
            }
        }
        sift_host::sort::sort_unstable_by(&mut all[..], &mut |a, b| {
            a.member.cmp(&b.member).then_with(|| a.k.cmp(&b.k))
        });
        let mut last = vec![0u32; (ndirty as usize).max(1)];
        let mut members: Vec<i64> = Vec::new();
        if !all.is_empty() && (coded || oldr.member_postings.len > 0) {
            for mk in &all {
                if members.last().copied() != Some(mk.member) {
                    members.push(mk.member);
                }
            }
        }
        let mut ctx = MpostHitCtx {
            all: all.as_ptr(),
            nall: all.len(),
            pairs: Vec::new(),
        };
        let mut covered = vec![false; (nparts as usize).max(1)];
        let mut has_covered = false;
        if !all.is_empty() && oldr.member_postings.len > 0 && nparts > 0 {
            has_covered = true;
            let mut ok = false;
            sift_rs_f2a_mpost_lookup_parts(
                old,
                parts,
                part_ids,
                nparts,
                members.as_ptr(),
                members.len() as u32,
                covered.as_mut_ptr(),
                sift_f2a_refresh_mpost_hit_cb(),
                ptr::from_mut(&mut ctx).cast(),
                &mut ok,
            )?;
            if !ok {
                return Err(crate::err_of(
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: malformed member postings section",
                ));
            }
            ctx.pairs.sort_unstable();
        }
        let mut runs = if coded && ndirty > 0 {
            vec![SiftEntHomeC::default(); GRANULE_ROW_CAP]
        } else {
            Vec::new()
        };
        let order = if !all.is_empty() {
            sift_scope_parts_base_order(parts, nparts)
        } else {
            ptr::null_mut()
        };
        let mut pairs_rest = ctx.pairs.as_slice();
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        if !all.is_empty() {
            let order_s = sift_pg_base::guard::opt_slice(order, nparts as usize);
            for o in 0..(nparts as usize) {
                let e = (order_s[o]) as usize;
                let pe = &sift_pg_base::guard::opt_slice(parts, nparts as usize)[e];
                let (base, ng) = (pe.base_granule_idx, pe.ngranules);
                let take = pairs_rest
                    .iter()
                    .take_while(|&&pair| ((pair >> 32) as u32) < base)
                    .count();
                for &pair in &pairs_rest[..take] {
                    hits_add(hits, &mut last, (pair as u32) as usize, (pair >> 32) as u32);
                }
                pairs_rest = &pairs_rest[take..];
                if pe.part_gen == 0 || ng == 0 || (has_covered && covered[e]) {
                    continue;
                }
                let (mut keep, mut has_keep) = (Vec::new(), false);
                if !runs.is_empty() && !members.is_empty() {
                    keep.resize(ng as usize, false);
                    status = sift_f2a_gran_source_member_mask(
                        src,
                        members.as_ptr(),
                        members.len() as u32,
                        base,
                        ng,
                        keep.as_mut_ptr(),
                        &mut has_keep,
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                for g in base..(base + ng) {
                    if has_keep && !keep[(g - base) as usize] {
                        continue;
                    }
                    if !runs.is_empty() {
                        let mut nr = 0u32;
                        let caller = sift_host_current_mcxt();
                        status =
                            sift_f2a_gran_source_runs(src, g, runs.as_mut_ptr(), caller, &mut nr);
                        if !status.is_ok() {
                            break;
                        }
                        for run in runs.iter().take(nr as usize) {
                            let j = all.partition_point(|mk| mk.member < run.entity_id);
                            for mk in all[j..].iter().take_while(|mk| mk.member == run.entity_id) {
                                hits_add(hits, &mut last, mk.k as usize, g);
                            }
                        }
                    } else {
                        let mut h: SiftScopeGranHeadC = sift_pg_base::zero::FromZeros::new_zeroed();
                        status = sift_f2a_gran_source_head(src, g, &raw mut h);
                        if !status.is_ok() {
                            break;
                        }
                        if !h.member.has_min_max {
                            continue;
                        }
                        let j = all.partition_point(|mk| mk.member < h.member.min);
                        for mk in all[j..].iter().take_while(|mk| mk.member <= h.member.max) {
                            hits_add(hits, &mut last, mk.k as usize, g);
                        }
                    }
                }
                if !status.is_ok() {
                    break;
                }
            }
        }
        if status.is_ok() {
            for &pair in pairs_rest {
                hits_add(hits, &mut last, (pair as u32) as usize, (pair >> 32) as u32);
            }
        }
        pfree(order);
        status
    }
}
unsafe fn held_granules_hit(
    spec_held: *const SiftScopeRowHitsC,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    below: u32,
    hits: &mut [Vec<u32>],
    held_out: &mut *mut u32,
    off_out: &mut *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_f2a_phase_visit_refresh(4);
        *held_out = ptr::null_mut();
        *off_out = ptr::null_mut();
        if spec_held.is_null() {
            return Ok(());
        }
        let st = sift_rs_f2a_scope_held_granules(
            spec_held.cast::<crate::f2::cube::abi::SiftScopeRowHitsC>(),
            dirty,
            ndirty,
            off_out,
            held_out,
        );
        if !st.is_ok() || held_out.is_null() {
            return st;
        }
        let offsets = sift_pg_base::guard::opt_slice(*off_out, ndirty as usize + 1);
        let held = sift_pg_base::guard::opt_slice(*held_out, offsets[ndirty as usize] as usize);
        for (pair, hit_k) in offsets.windows(2).zip(hits) {
            let sub = &held[pair[0] as usize..pair[1] as usize];
            let end = sub.partition_point(|&g| g < below);
            if end > 0 {
                *hit_k = union_sorted(hit_k, &sub[..end]);
            }
        }
        Ok(())
    }
}
unsafe fn resolve_old_key(
    old: *const SiftScopeMetaC,
    key: i64,
    buf: *mut SiftScopeL2RootC,
    ord: *mut u32,
    from_ov: *mut bool,
) -> Result<*const SiftScopeMetaC, sift_host::SiftError> {
    let mut meta = core::ptr::null();
    unsafe {
        let ov = (&*old).delta_overlay;
        if !ov.is_null() {
            let mut found_p = ptr::null();
            sift_rs_f2a_scope_l2_find_ord(&*ov, key, buf, ord, &mut found_p)?;
            if !found_p.is_null() {
                *from_ov = true;
                return Ok(ov);
            }
        }
        *from_ov = false;
        let mut found_p = ptr::null();
        sift_rs_f2a_scope_l2_find_ord(&*old, key, buf, ord, &mut found_p)?;
        if !found_p.is_null() {
            meta = old;
        }
        Ok(meta)
    }
}
unsafe fn plan_dirty_key(
    old: *const SiftScopeMetaC,
    spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pm: *const SiftScopePairMapC,
    d: *const SiftScopeDirtyC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    hits: &[u32],
    held: *const u32,
    nheld: u32,
    p: *mut SiftCubeKeyPlanC,
    sub_granules: *mut u64,
    job: *mut crate::cube::abi::RustRefreshJob,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (oldr, dr, pr) = (&*old, &*d, &mut *p);
        let meas_only = (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let key_old = resolve_old_key(
            old,
            dr.key,
            &mut pr.old_root,
            &mut pr.old_ord,
            &mut pr.from_overlay,
        )?;
        pr.key = dr.key;
        pr.old = if !key_old.is_null() {
            &pr.old_root
        } else {
            ptr::null()
        };
        if !pr.old.is_null() {
            let l1c = pr.old_root.l1_count;
            pr.dirty_node = palloc((l1c as usize).max(1), true).cast::<bool>();
            if meas_only {
                pr.dirty_refs = palloc((l1c as usize).max(1) * 8, true).cast::<u64>();
            }
            if meas_only {
                let mut took = false;
                let st = sift_rs_f2a_scope_take_rows(
                    key_old,
                    spec,
                    pm,
                    &*d,
                    src,
                    held,
                    nheld,
                    hits.as_ptr(),
                    hits.len() as u32,
                    p,
                    job,
                    &mut took,
                );
                if !st.is_ok() || took {
                    return st;
                }
                if nheld == 0 {
                    let mut patched = false;
                    let st = sift_rs_f2a_scope_patch_membership(
                        key_old,
                        spec,
                        pm,
                        d,
                        src,
                        hits.as_ptr(),
                        hits.len() as u32,
                        p,
                        job,
                        &mut patched,
                    );
                    if !st.is_ok() || patched {
                        return st;
                    }
                }
            }
            let dirty_node_s = sift_pg_base::guard::opt_slice_mut(pr.dirty_node, (l1c) as usize);
            let dirty_refs_s = sift_pg_base::guard::opt_slice_mut(pr.dirty_refs, (l1c) as usize);
            for i in 0..l1c {
                let (nd, hits_node) = load_node_and_hits(key_old, pr.old_root.l1_first + i, d)?;
                let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                if meas_only {
                    let mut nt = 0u32;
                    if hits_node || !hits.is_empty() {
                        let mut _nr = 0u32;
                        sift_rs_f2a_scope_node_refs(key_old, &nd, refs.as_mut_ptr(), &mut _nr)?;
                        for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                            if hits.binary_search(&r.global_granule_idx).is_ok() {
                                dirty_refs_s[i as usize] |= 1u64 << q;
                                nt += 1;
                            }
                        }
                    }
                    if nt == u32::from(nd.nrefs) {
                        dirty_node_s[i as usize] = true;
                        dirty_refs_s[i as usize] = 0;
                    }
                } else {
                    dirty_node_s[i as usize] = hits_node;
                    let mut _nr = 0u32;
                    sift_rs_f2a_scope_node_refs(key_old, &nd, refs.as_mut_ptr(), &mut _nr)?;
                    for r in refs.iter().take(usize::from(nd.nrefs)) {
                        if dirty_node_s[i as usize] {
                            break;
                        }
                        if hits.binary_search(&r.global_granule_idx).is_ok() {
                            dirty_node_s[i as usize] = true;
                        }
                    }
                }
            }
        }
        let drop_old = if !key_old.is_null() { key_old } else { old };
        sift_rs_f2a_plan_drops_ex(
            drop_old,
            spec,
            pm,
            d,
            src,
            ptr::null(),
            0,
            p,
            sub_granules,
            job,
        )?;
        let drops = if pr.ndrop > 0 && !pr.drop.is_null() {
            sift_pg_base::guard::opt_slice(pr.drop, pr.ndrop as usize)
        } else {
            &[]
        };
        let mask_v = union_sorted(drops, hits);
        pr.mask = palloc(mask_v.len().max(1) * 4, false).cast::<u32>();
        sift_pg_base::guard::write_slice(pr.mask, mask_v.as_ref());
        pr.nmask = mask_v.len() as u32;
        Ok(())
    }
}
