use crate::cube::abi::SiftScopeRowHitsC;
use crate::f2::cube::abi::{
    SIFT_SCOPE_L1_CAP, SIFT_SMETA_CODED_MEM, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_MULTISET,
    SIFT_SMETA_PART_ALIGNED, SiftCubeKeyPlanC, SiftEntHomeC, SiftF2aGranSourceMemberMaskArgs,
    SiftF2aRefreshCompactRebuildArgs, SiftF2aRjobInitFieldsArgs, SiftRefreshJobSnapC,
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
use crate::f2::cube::assemble::{
    SiftRsF2aPlanDropsExArgs, sift_rs_f2a_plan_drops_ex, sift_rs_f2a_refresh_run,
};
use crate::f2::cube::assemble_em::sift_rs_f2a_refresh_job_changed;
use crate::f2::cube::dirty::sift_rs_f2a_scope_held_granules;
use crate::f2::cube::kept::{sift_rs_f2a_refresh_free_plans, sift_rs_f2a_refresh_kept_init};
use crate::f2::cube::merge::scope_root_at;
use crate::f2::cube::mpost_read::{SiftRsF2aMpostLookupPartsArgs, sift_rs_f2a_mpost_lookup_parts};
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
use crate::f2::cube::row_delta::{
    SiftRsF2aScopePatchMembershipArgs, SiftRsF2aScopeTakeRowsArgs,
    sift_rs_f2a_scope_patch_membership, sift_rs_f2a_scope_take_rows,
};
use crate::f2::cube::{palloc, palloc_huge, pfree, set_err, set_err_hint};
use crate::host::sift_host_current_mcxt;
use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::opt_slice;
pub(super) unsafe fn load_node_and_hits(
    key_old: *const SiftScopeMetaC,
    idx: u32,
    d: *const SiftScopeDirtyC,
    err: &mut SiftErrBuf,
) -> Result<(SiftScopeL1NodeC, bool), SiftStatus> {
    unsafe {
        let nd = crate::f2::cube::scope_node_at_val(key_old, idx, err)?;
        if usize::from(nd.nrefs) > SIFT_SCOPE_L1_CAP {
            let msg = format!("scope refresh: a node of {} refs", nd.nrefs);
            return Err(set_err(err, SiftStatus::ErrInvariant, &msg));
        }
        let mut hits = false;
        if !d.is_null() {
            let dr = &*d;
            crate::check_status(sift_rs_f2a_scope_node_hits_any(
                key_old,
                &nd,
                opt_slice(dr.members, dr.nmembers as usize),
                dr.nmembers,
                &mut hits,
                err,
            ))?;
        }
        Ok((nd, hits))
    }
}
pub(crate) mod combined;
pub(crate) mod dirty;
const GRANULE_ROW_CAP: usize = 1 << 14;
fn in_ranges(r: &[SiftScopeGranRangeC], g: u32) -> bool {
    let (mut lo, mut hi) = (0usize, r.len());
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if r[mid].hi <= g {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo < r.len() && g >= r[lo].lo && g < r[lo].hi
}
fn union_sorted(a: &[u32], b: &[u32]) -> Vec<u32> {
    let mut out = Vec::with_capacity(a.len() + b.len());
    let (mut i, mut j) = (0usize, 0usize);
    while i < a.len() || j < b.len() {
        let v = if j == b.len() || (i < a.len() && a[i] <= b[j]) {
            let x = a[i];
            i += 1;
            x
        } else {
            let x = b[j];
            j += 1;
            x
        };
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
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let pmr = &*pm;
        if !pmr.probe.is_null() {
            return sift_rs_f2a_spm_probed_subset(
                &*pm,
                keys.as_ptr(),
                keys.len() as u32,
                sub_out,
                err,
            );
        }
        let nk = pmr.nkeys as usize;
        let mut asked = vec![false; nk.max(1)];
        let (mut a, mut b) = (0usize, 0usize);
        while a < nk && b < keys.len() {
            let sk = *pmr.scope_keys.add(a);
            if sk < keys[b] {
                a += 1;
            } else if sk > keys[b] {
                b += 1;
            } else {
                asked[a] = true;
                a += 1;
                b += 1;
            }
        }
        let mut n = 0u64;
        for i in 0..(pmr.nmembers as usize) {
            let (off0, off1) = (*pmr.offsets.add(i), *pmr.offsets.add(i + 1));
            for j in off0..off1 {
                let ord = (*pmr.key_ordinals.add(j as usize)) as usize;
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
        for i in 0..(pmr.nmembers as usize) {
            let (mid, off0, off1) = (
                *pmr.member_ids.add(i),
                *pmr.offsets.add(i),
                *pmr.offsets.add(i + 1),
            );
            for j in off0..off1 {
                let ord = (*pmr.key_ordinals.add(j as usize)) as usize;
                if asked[ord] {
                    *pairs.add(k) = SiftScopeMemberKeyC {
                        member: mid,
                        key: *pmr.scope_keys.add(ord),
                    };
                    k += 1;
                }
            }
        }
        *sub_out = sift_spm_build(pairs, n, multiset);
        pfree(pairs);
        SiftStatus::Ok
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
        let slice = core::slice::from_raw_parts(c.all, c.nall);
        let mut j = slice.partition_point(|mk| mk.member < member);
        while j < slice.len() && slice[j].member == member {
            c.pairs
                .push((u64::from(gidx) << 32) | u64::from(slice[j].k));
            j += 1;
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
pub(crate) struct GranulesHitArgs<'a0, 'a1, 'a2> {
    pub(crate) old: &'a0 SiftScopeMetaC,
    pub(crate) parts: *const SiftScopePartMapEntryC,
    pub(crate) part_ids: *const u64,
    pub(crate) nparts: u32,
    pub(crate) dirty: *const SiftScopeDirtyC,
    pub(crate) ndirty: u32,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) coded: bool,
    pub(crate) hits: &'a1 mut [Vec<u32>],
    pub(crate) err: &'a2 mut SiftErrBuf,
}
unsafe fn granules_hit(
    GranulesHitArgs {
        old,
        parts,
        part_ids,
        nparts,
        dirty,
        ndirty,
        src,
        coded,
        hits,
        err,
    }: GranulesHitArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let oldr = {
            sift_f2a_phase_visit_refresh(3);
            old
        };
        let mut all: Vec<MemberKey> = Vec::new();
        for (k, dr) in opt_slice(dirty, ndirty as usize).iter().enumerate() {
            for i in 0..(dr.nmembers as usize) {
                all.push(MemberKey {
                    member: *dr.members.add(i),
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
            crate::try_status!(sift_rs_f2a_mpost_lookup_parts(
                SiftRsF2aMpostLookupPartsArgs {
                    old,
                    parts,
                    part_ids,
                    nparts,
                    sorted_members: members.as_ptr(),
                    nmembers: members.len() as u32,
                    covered: covered.as_mut_ptr(),
                    cb: sift_f2a_refresh_mpost_hit_cb(),
                    cb_arg: ptr::from_mut(&mut ctx).cast(),
                    ok_out: &mut ok,
                    err
                }
            ));
            if !ok {
                return set_err(
                    err,
                    SiftStatus::ErrCorruptOtherData,
                    "corrupt scope object: malformed member postings section",
                );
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
        let mut mi = 0usize;
        let mut status = SiftStatus::Ok;
        if !all.is_empty() {
            for o in 0..(nparts as usize) {
                let e = (*order.add(o)) as usize;
                let pe = &*parts.add(e);
                let (base, ng) = (pe.base_granule_idx, pe.ngranules);
                while mi < ctx.pairs.len() && ((ctx.pairs[mi] >> 32) as u32) < base {
                    hits_add(
                        hits,
                        &mut last,
                        (ctx.pairs[mi] as u32) as usize,
                        (ctx.pairs[mi] >> 32) as u32,
                    );
                    mi += 1;
                }
                if pe.part_gen == 0 || ng == 0 || (has_covered && covered[e]) {
                    continue;
                }
                let (mut keep, mut has_keep) = (Vec::new(), false);
                if !runs.is_empty() && !members.is_empty() {
                    keep.resize(ng as usize, false);
                    status = sift_f2a_gran_source_member_mask(SiftF2aGranSourceMemberMaskArgs {
                        src,
                        members: members.as_ptr(),
                        nmembers: members.len() as u32,
                        base,
                        ng,
                        keep: keep.as_mut_ptr(),
                        has_cb_out: &mut has_keep,
                        err,
                    });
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
                        status = sift_f2a_gran_source_runs(
                            src,
                            g,
                            runs.as_mut_ptr(),
                            caller,
                            &mut nr,
                            err,
                        );
                        if !status.is_ok() {
                            break;
                        }
                        for run in runs.iter().take(nr as usize) {
                            let mut j = all.partition_point(|mk| mk.member < run.entity_id);
                            while j < all.len() && all[j].member == run.entity_id {
                                hits_add(hits, &mut last, all[j].k as usize, g);
                                j += 1;
                            }
                        }
                    } else {
                        let mut h = MaybeUninit::<SiftScopeGranHeadC>::zeroed();
                        status = sift_f2a_gran_source_head(src, g, h.as_mut_ptr(), err);
                        if !status.is_ok() {
                            break;
                        }
                        let h = h.assume_init();
                        if !h.member.has_min_max {
                            continue;
                        }
                        let mut j = all.partition_point(|mk| mk.member < h.member.min);
                        while j < all.len() && all[j].member <= h.member.max {
                            hits_add(hits, &mut last, all[j].k as usize, g);
                            j += 1;
                        }
                    }
                }
                if !status.is_ok() {
                    break;
                }
            }
        }
        if status.is_ok() {
            while mi < ctx.pairs.len() {
                hits_add(
                    hits,
                    &mut last,
                    (ctx.pairs[mi] as u32) as usize,
                    (ctx.pairs[mi] >> 32) as u32,
                );
                mi += 1;
            }
        }
        pfree(order);
        status
    }
}
pub(crate) struct HeldGranulesHitArgs<'a0, 'a1, 'a2, 'a3> {
    pub(crate) spec_held: *const SiftScopeRowHitsC,
    pub(crate) dirty: *const SiftScopeDirtyC,
    pub(crate) ndirty: u32,
    pub(crate) below: u32,
    pub(crate) hits: &'a0 mut [Vec<u32>],
    pub(crate) held_out: &'a1 mut *mut u32,
    pub(crate) off_out: &'a2 mut *mut u32,
    pub(crate) err: &'a3 mut SiftErrBuf,
}
unsafe fn held_granules_hit(
    HeldGranulesHitArgs {
        spec_held,
        dirty,
        ndirty,
        below,
        hits,
        held_out,
        off_out,
        err,
    }: HeldGranulesHitArgs<'_, '_, '_, '_>,
) -> SiftStatus {
    unsafe {
        sift_f2a_phase_visit_refresh(4);
        *held_out = ptr::null_mut();
        *off_out = ptr::null_mut();
        if spec_held.is_null() {
            return SiftStatus::Ok;
        }
        let st = sift_rs_f2a_scope_held_granules(
            spec_held.cast::<crate::f2::cube::abi::SiftScopeRowHitsC>(),
            dirty,
            ndirty,
            off_out,
            held_out,
            err,
        );
        if !st.is_ok() || (*held_out).is_null() {
            return st;
        }
        for (k, hit_k) in hits.iter_mut().enumerate().take(ndirty as usize) {
            let (o0, mut end) = (*(*off_out).add(k) as usize, *(*off_out).add(k + 1) as usize);
            while end > o0 && *(*held_out).add(end - 1) >= below {
                end -= 1;
            }
            if end > o0 {
                let sub = core::slice::from_raw_parts((*held_out).add(o0), end - o0);
                *hit_k = union_sorted(hit_k, sub);
            }
        }
        SiftStatus::Ok
    }
}
unsafe fn resolve_old_key(
    old: *const SiftScopeMetaC,
    key: i64,
    buf: *mut SiftScopeL2RootC,
    ord: *mut u32,
    from_ov: *mut bool,
    meta_out: &mut *const SiftScopeMetaC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        *meta_out = ptr::null();
        let ov = (*old).delta_overlay;
        if !ov.is_null() {
            let mut found_p = ptr::null();
            crate::try_status!(sift_rs_f2a_scope_l2_find_ord(
                &*ov,
                key,
                buf,
                ord,
                &mut found_p,
                err
            ));
            if !found_p.is_null() {
                *from_ov = true;
                *meta_out = ov;
                return SiftStatus::Ok;
            }
        }
        *from_ov = false;
        let mut found_p = ptr::null();
        crate::try_status!(sift_rs_f2a_scope_l2_find_ord(
            &*old,
            key,
            buf,
            ord,
            &mut found_p,
            err
        ));
        if !found_p.is_null() {
            *meta_out = old;
        }
        SiftStatus::Ok
    }
}
pub(crate) struct PlanDirtyKeyArgs<'a0, 'a1> {
    pub(crate) old: *const SiftScopeMetaC,
    pub(crate) spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(crate) pm: *const SiftScopePairMapC,
    pub(crate) d: *const SiftScopeDirtyC,
    pub(crate) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(crate) hits: &'a0 [u32],
    pub(crate) held: *const u32,
    pub(crate) nheld: u32,
    pub(crate) p: *mut SiftCubeKeyPlanC,
    pub(crate) sub_granules: *mut u64,
    pub(crate) job: *mut crate::cube::abi::RustRefreshJob,
    pub(crate) err: &'a1 mut SiftErrBuf,
}
unsafe fn plan_dirty_key(
    PlanDirtyKeyArgs {
        old,
        spec,
        pm,
        d,
        src,
        hits,
        held,
        nheld,
        p,
        sub_granules,
        job,
        err,
    }: PlanDirtyKeyArgs<'_, '_>,
) -> SiftStatus {
    unsafe {
        let (oldr, dr, pr) = (&*old, &*d, &mut *p);
        let meas_only = (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
        let mut key_old = ptr::null();
        crate::try_status!(resolve_old_key(
            old,
            dr.key,
            &mut pr.old_root,
            &mut pr.old_ord,
            &mut pr.from_overlay,
            &mut key_old,
            err,
        ));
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
                let st = sift_rs_f2a_scope_take_rows(SiftRsF2aScopeTakeRowsArgs {
                    old: key_old,
                    spec,
                    pm,
                    d: &*d,
                    src,
                    taken: held,
                    ntaken: nheld,
                    live: hits.as_ptr(),
                    nlive: hits.len() as u32,
                    p,
                    job,
                    ok_out: &mut took,
                    err,
                });
                if !st.is_ok() || took {
                    return st;
                }
                if nheld == 0 {
                    let mut patched = false;
                    let st =
                        sift_rs_f2a_scope_patch_membership(SiftRsF2aScopePatchMembershipArgs {
                            old: key_old,
                            spec,
                            pm,
                            d,
                            src,
                            hits: hits.as_ptr(),
                            nhits: hits.len() as u32,
                            p,
                            job,
                            ok_out: &mut patched,
                            err,
                        });
                    if !st.is_ok() || patched {
                        return st;
                    }
                }
            }
            for i in 0..l1c {
                let (nd, hits_node) =
                    match load_node_and_hits(key_old, pr.old_root.l1_first + i, d, err) {
                        Ok(v) => v,
                        Err(st) => return st,
                    };
                let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
                if meas_only {
                    let mut nt = 0u32;
                    if hits_node || !hits.is_empty() {
                        let mut _nr = 0u32;
                        crate::try_status!(sift_rs_f2a_scope_node_refs(
                            key_old,
                            &nd,
                            refs.as_mut_ptr(),
                            &mut _nr,
                            err
                        ));
                        for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                            if hits.binary_search(&r.global_granule_idx).is_ok() {
                                *pr.dirty_refs.add(i as usize) |= 1u64 << q;
                                nt += 1;
                            }
                        }
                    }
                    if nt == u32::from(nd.nrefs) {
                        *pr.dirty_node.add(i as usize) = true;
                        *pr.dirty_refs.add(i as usize) = 0;
                    }
                } else {
                    *pr.dirty_node.add(i as usize) = hits_node;
                    let mut _nr = 0u32;
                    crate::try_status!(sift_rs_f2a_scope_node_refs(
                        key_old,
                        &nd,
                        refs.as_mut_ptr(),
                        &mut _nr,
                        err
                    ));
                    for r in refs.iter().take(usize::from(nd.nrefs)) {
                        if *pr.dirty_node.add(i as usize) {
                            break;
                        }
                        if hits.binary_search(&r.global_granule_idx).is_ok() {
                            *pr.dirty_node.add(i as usize) = true;
                        }
                    }
                }
            }
        }
        let drop_old = if !key_old.is_null() { key_old } else { old };
        crate::try_status!(sift_rs_f2a_plan_drops_ex(SiftRsF2aPlanDropsExArgs {
            old: drop_old,
            spec,
            pm,
            dirty: d,
            src,
            retired: ptr::null(),
            nretired: 0,
            p,
            sub_granules,
            job,
            err
        }));
        let drops = if pr.ndrop > 0 && !pr.drop.is_null() {
            core::slice::from_raw_parts(pr.drop, pr.ndrop as usize)
        } else {
            &[]
        };
        let mask_v = union_sorted(drops, hits);
        pr.mask = palloc(mask_v.len().max(1) * 4, false).cast::<u32>();
        sift_pg_base::guard::write_slice(pr.mask, mask_v.as_ref());
        pr.nmask = mask_v.len() as u32;
        SiftStatus::Ok
    }
}
