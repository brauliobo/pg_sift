//! Live Rust replacement for `src/col/f2/cube/refresh.c`.
//!
//! Incremental scope summary refresh entrypoints (`sift_scope_refresh_dirty`,
//! `sift_scope_refresh_parts`, `sift_scope_refresh_combined`), dirty-granule
//! discovery, part retirement/compaction planning, and touched-key discovery.

use core::ffi::c_void;
use core::mem::{MaybeUninit, size_of};
use core::ptr;

use sift_abi::{SiftErrBuf, SiftStatus};

use crate::f2a_cube_ffi::abi::{
    SIFT_SCOPE_L1_CAP, SIFT_SMETA_CODED_MEM, SIFT_SMETA_L1_MEAS_ONLY, SIFT_SMETA_MULTISET,
    SIFT_SMETA_PART_ALIGNED, SiftEntHomeC, SiftKeyPlanC, SiftRefreshJobSnapC, SiftRefreshSpecInfoC,
    SiftScopeDirtyC, SiftScopeGranHeadC, SiftScopeGranRangeC, SiftScopeGranRefC, SiftScopeL1NodeC,
    SiftScopeL2RootC, SiftScopeMemberKeyC, SiftScopeMemberSpanC, SiftScopeMetaC, SiftScopePairMapC,
    SiftScopePartMapEntryC, SiftScopePartSwapC, StringInfoDataC, sift_f2a_gran_source_head,
    sift_f2a_gran_source_member_mask, sift_f2a_gran_source_runs, sift_f2a_phase_visit_refresh,
    sift_f2a_refresh_compact_rebuild, sift_f2a_refresh_mpost_hit_cb, sift_f2a_refresh_rebuild_cost,
    sift_f2a_refresh_set_dirty_out, sift_f2a_refresh_spec_info_raw, sift_f2a_refresh_walk_touched,
    sift_f2a_rjob_alloc, sift_f2a_rjob_flush_stats, sift_f2a_rjob_free, sift_f2a_rjob_get,
    sift_f2a_rjob_init_fields, sift_f2a_rjob_set_plans, sift_f2a_rjob_sub_granules_ptr,
    sift_f2a_scope_part_at,
};
use crate::f2a_cube_ffi::assemble::{sift_rs_f2a_plan_drops_ex, sift_rs_f2a_refresh_run};
use crate::f2a_cube_ffi::assemble_em::sift_rs_f2a_refresh_job_changed;
use crate::f2a_cube_ffi::dirty::sift_rs_f2a_scope_held_granules;
use crate::f2a_cube_ffi::kept::{sift_rs_f2a_refresh_free_plans, sift_rs_f2a_refresh_kept_init};
use crate::f2a_cube_ffi::merge::scope_root_at;
use crate::f2a_cube_ffi::mpost_read::sift_rs_f2a_mpost_lookup_parts;
use crate::f2a_cube_ffi::native_v3::sift_rs_f2a_v3_copy_parts;
use crate::f2a_cube_ffi::object::{
    sift_rs_f2a_scope_l2_find_ord, sift_rs_f2a_scope_node_hits_any, sift_rs_f2a_scope_node_refs,
};
use crate::f2a_cube_ffi::pair_ckpt_cow::sift_rs_f2a_pck2_keys_touched;
use crate::f2a_cube_ffi::pairmap::{
    sift_rs_f2a_spm_free, sift_rs_f2a_spm_probed_subset, sift_spm_build, spm_key_of_res,
    spm_member_at_res, spm_member_lower_bound_res, spm_next_res, spm_ordinal_at_res,
    spm_owners_res,
};
use crate::f2a_cube_ffi::part_contrib::{sift_scope_parts_base_order, sift_u64_sort_dedup};
use crate::f2a_cube_ffi::row_delta::{
    sift_rs_f2a_scope_patch_membership, sift_rs_f2a_scope_take_rows,
};
use crate::f2a_cube_ffi::{palloc, palloc_huge, pfree, set_err, set_err_hint};
use crate::flip5_agg_exec::sift_host_current_mcxt;

pub(super) unsafe fn load_node_and_hits(
    key_old: *const SiftScopeMetaC,
    idx: u32,
    d: *const SiftScopeDirtyC,
    err: *mut SiftErrBuf,
) -> Result<(SiftScopeL1NodeC, bool), SiftStatus> {
    // SAFETY: reads L1 node `idx`.
    let nd = unsafe { crate::f2a_cube_ffi::scope_node_at_val(key_old.cast::<c_void>(), idx, err)? };
    if usize::from(nd.nrefs) > SIFT_SCOPE_L1_CAP {
        let msg = format!("scope refresh: a node of {} refs", nd.nrefs);
        return Err(set_err(err, SiftStatus::ErrInvariant, &msg));
    }
    let mut hits = false;
    if !d.is_null() {
        // SAFETY: `d` is non-null; checks if node hits any dirty member.
        let dr = unsafe { &*d };
        // SAFETY: checks if node hits dirty members.
        let st = unsafe {
            sift_rs_f2a_scope_node_hits_any(key_old, &nd, dr.members, dr.nmembers, &mut hits, err)
        };
        if !st.is_ok() {
            return Err(st);
        }
    }
    Ok((nd, hits))
}

pub(crate) mod combined;
pub(crate) mod dirty;

pub use combined::{sift_rs_f2a_scope_refresh_combined, sift_rs_f2a_scope_refresh_parts};
pub use dirty::{
    sift_rs_f2a_refresh_touched_fallback, sift_rs_f2a_refresh_touched_member,
    sift_rs_f2a_scope_refresh_dirty,
};

const GRANULE_ROW_CAP: usize = 1 << 14;

fn in_ranges(r: &[SiftScopeGranRangeC], g: u32) -> bool {
    let mut lo = 0usize;
    let mut hi = r.len();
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
    let mut i = 0usize;
    let mut j = 0usize;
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
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `pm` is valid.
    let pmr = unsafe { &*pm };
    if !pmr.probe.is_null() {
        // SAFETY: builds probed subset pairmap.
        return unsafe {
            sift_rs_f2a_spm_probed_subset(pm, keys.as_ptr(), keys.len() as u32, sub_out, err)
        };
    }
    let nk = pmr.nkeys as usize;
    let mut asked = vec![false; nk.max(1)];
    let mut a = 0usize;
    let mut b = 0usize;
    while a < nk && b < keys.len() {
        // SAFETY: `a < pmr.nkeys`.
        let sk = unsafe { *pmr.scope_keys.add(a) };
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
        // SAFETY: `i < pmr.nmembers`.
        let (off0, off1) = unsafe { (*pmr.offsets.add(i), *pmr.offsets.add(i + 1)) };
        for j in off0..off1 {
            // SAFETY: `j < pmr.npairs`.
            let ord = unsafe { *pmr.key_ordinals.add(j as usize) } as usize;
            if asked[ord] {
                n += 1;
            }
        }
    }
    // SAFETY: allocates huge pair buffer.
    let pairs = unsafe {
        palloc_huge(
            (n.max(1) as usize) * size_of::<SiftScopeMemberKeyC>(),
            false,
        )
    }
    .cast::<SiftScopeMemberKeyC>();
    let mut k = 0usize;
    for i in 0..(pmr.nmembers as usize) {
        // SAFETY: `i < pmr.nmembers`.
        let (mid, off0, off1) = unsafe {
            (
                *pmr.member_ids.add(i),
                *pmr.offsets.add(i),
                *pmr.offsets.add(i + 1),
            )
        };
        for j in off0..off1 {
            // SAFETY: `j < pmr.npairs`.
            let ord = unsafe { *pmr.key_ordinals.add(j as usize) } as usize;
            if asked[ord] {
                // SAFETY: `ord < pmr.nkeys`, `k < n`.
                unsafe {
                    *pairs.add(k) = SiftScopeMemberKeyC {
                        member: mid,
                        key: *pmr.scope_keys.add(ord),
                    };
                }
                k += 1;
            }
        }
    }
    // SAFETY: builds pairmap and frees temporary pairs array.
    unsafe {
        *sub_out = sift_spm_build(pairs, n, multiset);
        pfree(pairs.cast::<c_void>());
    }
    SiftStatus::Ok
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

/// Callback invoked by `sift_mpost_lookup_parts` during `granules_hit`.
///
/// # Safety
/// `arg` must point to a valid `MpostHitCtx`.
pub unsafe extern "C" fn sift_rs_f2a_refresh_mpost_hit(arg: *mut c_void, member: i64, gidx: u32) {
    // SAFETY: records phase visit and borrows `c`.
    let c = unsafe {
        sift_f2a_phase_visit_refresh(2);
        &mut *arg.cast::<MpostHitCtx>()
    };
    // SAFETY: `c.all` spans `c.nall` sorted `MemberKey`s.
    let slice = unsafe { core::slice::from_raw_parts(c.all, c.nall) };
    let mut j = slice.partition_point(|mk| mk.member < member);
    while j < slice.len() && slice[j].member == member {
        c.pairs
            .push((u64::from(gidx) << 32) | u64::from(slice[j].k));
        j += 1;
    }
}

fn hits_add(hits: &mut [Vec<u32>], last: &mut [u32], k: usize, g: u32) {
    if last[k] == g + 1 {
        return;
    }
    last[k] = g + 1;
    hits[k].push(g);
}

#[allow(clippy::too_many_arguments)]
unsafe fn granules_hit(
    old: *const SiftScopeMetaC,
    parts: *const SiftScopePartMapEntryC,
    part_ids: *const u64,
    nparts: u32,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    src: *const c_void,
    coded: bool,
    hits: &mut [Vec<u32>],
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit and borrows `old`.
    let oldr = unsafe {
        sift_f2a_phase_visit_refresh(3);
        &*old
    };
    let mut all: Vec<MemberKey> = Vec::new();
    for k in 0..(ndirty as usize) {
        // SAFETY: `k < ndirty`.
        let dr = unsafe { &*dirty.add(k) };
        for i in 0..(dr.nmembers as usize) {
            // SAFETY: `i < dr.nmembers`.
            all.push(MemberKey {
                // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                member: unsafe { *dr.members.add(i) },
                k: k as u32,
            });
        }
    }
    all.sort_unstable_by(|a, b| a.member.cmp(&b.member).then_with(|| a.k.cmp(&b.k)));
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
        // SAFETY: looks up member postings across parts.
        crate::try_status!(unsafe {
            sift_rs_f2a_mpost_lookup_parts(
                old,
                parts,
                part_ids,
                nparts,
                members.as_ptr(),
                members.len() as u32,
                covered.as_mut_ptr(),
                sift_f2a_refresh_mpost_hit_cb(),
                ptr::from_mut(&mut ctx).cast::<c_void>(),
                &mut ok,
                err,
            )
        });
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
        // SAFETY: computes base-granule part order.
        unsafe { sift_scope_parts_base_order(parts, nparts) }
    } else {
        ptr::null_mut()
    };
    let mut mi = 0usize;
    let mut status = SiftStatus::Ok;
    if !all.is_empty() {
        for o in 0..(nparts as usize) {
            // SAFETY: `o < nparts`.
            let e = unsafe { *order.add(o) } as usize;
            // SAFETY: `e < nparts`.
            let pe = unsafe { &*parts.add(e) };
            let base = pe.base_granule_idx;
            let ng = pe.ngranules;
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
            let mut keep = Vec::new();
            let mut has_keep = false;
            if !runs.is_empty() && !members.is_empty() {
                keep.resize(ng as usize, false);
                // SAFETY: invokes optional `src->member_mask`.
                status = unsafe {
                    sift_f2a_gran_source_member_mask(
                        src,
                        members.as_ptr(),
                        members.len() as u32,
                        base,
                        ng,
                        keep.as_mut_ptr(),
                        &mut has_keep,
                        err,
                    )
                };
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
                    // SAFETY: gets current context and reads coded entity runs for granule `g`.
                    let caller = unsafe { sift_host_current_mcxt() };
                    // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
                    status = unsafe {
                        sift_f2a_gran_source_runs(src, g, runs.as_mut_ptr(), caller, &mut nr, err)
                    };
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
                    // SAFETY: reads granule head `g`.
                    status = unsafe { sift_f2a_gran_source_head(src, g, h.as_mut_ptr(), err) };
                    if !status.is_ok() {
                        break;
                    }
                    // SAFETY: initialized above.
                    let h = unsafe { h.assume_init() };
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
    // SAFETY: frees `order`.
    unsafe { pfree(order.cast::<c_void>()) };
    status
}

unsafe fn held_granules_hit(
    spec_held: *const c_void,
    dirty: *const SiftScopeDirtyC,
    ndirty: u32,
    below: u32,
    hits: &mut [Vec<u32>],
    held_out: &mut *mut u32,
    off_out: &mut *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: records phase visit.
    unsafe { sift_f2a_phase_visit_refresh(4) };
    *held_out = ptr::null_mut();
    *off_out = ptr::null_mut();
    if spec_held.is_null() {
        return SiftStatus::Ok;
    }
    // SAFETY: gathers granules where held members had row updates.
    let st = unsafe {
        sift_rs_f2a_scope_held_granules(
            spec_held.cast::<crate::f2a_cube_ffi::abi::SiftScopeRowHitsC>(),
            dirty,
            ndirty,
            off_out,
            held_out,
            err,
        )
    };
    if !st.is_ok() || (*held_out).is_null() {
        return st;
    }
    for (k, hit_k) in hits.iter_mut().enumerate().take(ndirty as usize) {
        // SAFETY: `k < ndirty`.
        let (o0, mut end) =
            unsafe { (*(*off_out).add(k) as usize, *(*off_out).add(k + 1) as usize) };
        // SAFETY: C-ABI pointer/offset access within caller-guaranteed bounds and lifetime.
        while end > o0 && unsafe { *(*held_out).add(end - 1) } >= below {
            end -= 1;
        }
        if end > o0 {
            // SAFETY: `o0..end` is a valid slice of `*held_out`.
            let sub = unsafe { core::slice::from_raw_parts((*held_out).add(o0), end - o0) };
            *hit_k = union_sorted(hit_k, sub);
        }
    }
    SiftStatus::Ok
}

unsafe fn resolve_old_key(
    old: *const SiftScopeMetaC,
    key: i64,
    buf: *mut SiftScopeL2RootC,
    ord: *mut u32,
    from_ov: *mut bool,
    meta_out: &mut *const SiftScopeMetaC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    *meta_out = ptr::null();
    // SAFETY: `old` is valid.
    let ov = unsafe { (*old).delta_overlay.cast::<SiftScopeMetaC>() };
    if !ov.is_null() {
        let mut found_p: *const SiftScopeL2RootC = ptr::null();
        // SAFETY: looks up key in delta overlay.
        crate::try_status!(unsafe {
            sift_rs_f2a_scope_l2_find_ord(ov, key, buf, ord, &mut found_p, err)
        });
        if !found_p.is_null() {
            // SAFETY: `from_ov` is valid.
            unsafe { *from_ov = true };
            *meta_out = ov;
            return SiftStatus::Ok;
        }
    }
    // SAFETY: `from_ov` is valid.
    unsafe { *from_ov = false };
    let mut found_p: *const SiftScopeL2RootC = ptr::null();
    // SAFETY: looks up key in `old`.
    crate::try_status!(unsafe {
        sift_rs_f2a_scope_l2_find_ord(old, key, buf, ord, &mut found_p, err)
    });
    if !found_p.is_null() {
        *meta_out = old;
    }
    SiftStatus::Ok
}

#[allow(clippy::too_many_arguments)]
unsafe fn plan_dirty_key(
    old: *const SiftScopeMetaC,
    spec: *const c_void,
    pm: *const SiftScopePairMapC,
    d: *const SiftScopeDirtyC,
    src: *const c_void,
    hits: &[u32],
    held: *const u32,
    nheld: u32,
    p: *mut SiftKeyPlanC,
    sub_granules: *mut u64,
    job: *mut c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: `old`, `d`, `p` are valid.
    let (oldr, dr, pr) = unsafe { (&*old, &*d, &mut *p) };
    let meas_only = (oldr.hdr.flags & SIFT_SMETA_L1_MEAS_ONLY) != 0;
    let mut key_old: *const SiftScopeMetaC = ptr::null();
    // SAFETY: resolves key root from overlay or base `old`.
    crate::try_status!(unsafe {
        resolve_old_key(
            old,
            dr.key,
            &mut pr.old_root,
            &mut pr.old_ord,
            &mut pr.from_overlay,
            &mut key_old,
            err,
        )
    });
    pr.key = dr.key;
    pr.old = if !key_old.is_null() {
        &pr.old_root
    } else {
        ptr::null()
    };
    if !pr.old.is_null() {
        let l1c = pr.old_root.l1_count;
        // SAFETY: allocates `dirty_node` (and `dirty_refs` if `meas_only`).
        unsafe {
            pr.dirty_node = palloc((l1c as usize).max(1), true).cast::<bool>();
            if meas_only {
                pr.dirty_refs = palloc((l1c as usize).max(1) * 8, true).cast::<u64>();
            }
        }
        if meas_only {
            let mut took = false;
            // SAFETY: tries in-place row subtraction.
            let st = unsafe {
                sift_rs_f2a_scope_take_rows(
                    key_old,
                    spec,
                    pm,
                    d,
                    src,
                    held,
                    nheld,
                    hits.as_ptr(),
                    hits.len() as u32,
                    p,
                    job,
                    &mut took,
                    err,
                )
            };
            if !st.is_ok() || took {
                return st;
            }
            if nheld == 0 {
                let mut patched = false;
                // SAFETY: tries in-place membership patch.
                let st = unsafe {
                    sift_rs_f2a_scope_patch_membership(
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
                        err,
                    )
                };
                if !st.is_ok() || patched {
                    return st;
                }
            }
        }
        for i in 0..l1c {
            // SAFETY: reads L1 node, validates `nrefs`, and checks dirty member hits.
            let (nd, hits_node) =
                match unsafe { load_node_and_hits(key_old, pr.old_root.l1_first + i, d, err) } {
                    Ok(v) => v,
                    Err(st) => return st,
                };
            let mut refs = [SiftScopeGranRefC::default(); SIFT_SCOPE_L1_CAP];
            if meas_only {
                let mut nt = 0u32;
                if hits_node || !hits.is_empty() {
                    let mut _nr = 0u32;
                    // SAFETY: reads node refs.
                    crate::try_status!(unsafe {
                        sift_rs_f2a_scope_node_refs(key_old, &nd, refs.as_mut_ptr(), &mut _nr, err)
                    });
                    for (q, r) in refs.iter().enumerate().take(usize::from(nd.nrefs)) {
                        if hits.binary_search(&r.global_granule_idx).is_ok() {
                            // SAFETY: `i < l1c`.
                            unsafe { *pr.dirty_refs.add(i as usize) |= 1u64 << q };
                            nt += 1;
                        }
                    }
                }
                if nt == u32::from(nd.nrefs) {
                    // SAFETY: `i < l1c`.
                    unsafe {
                        *pr.dirty_node.add(i as usize) = true;
                        *pr.dirty_refs.add(i as usize) = 0;
                    }
                }
            } else {
                // SAFETY: `i < l1c`.
                unsafe { *pr.dirty_node.add(i as usize) = hits_node };
                let mut _nr = 0u32;
                // SAFETY: reads node refs.
                crate::try_status!(unsafe {
                    sift_rs_f2a_scope_node_refs(key_old, &nd, refs.as_mut_ptr(), &mut _nr, err)
                });
                for r in refs.iter().take(usize::from(nd.nrefs)) {
                    // SAFETY: `i < l1c`.
                    if unsafe { *pr.dirty_node.add(i as usize) } {
                        break;
                    }
                    if hits.binary_search(&r.global_granule_idx).is_ok() {
                        // SAFETY: `i < l1c`.
                        unsafe { *pr.dirty_node.add(i as usize) = true };
                    }
                }
            }
        }
    }
    let drop_old = if !key_old.is_null() { key_old } else { old };
    // SAFETY: plans dropped granules & dead slices.
    crate::try_status!(unsafe {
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
            err,
        )
    });
    let drops = if pr.ndrop > 0 && !pr.drop.is_null() {
        // SAFETY: `pr.drop` has `pr.ndrop` entries.
        unsafe { core::slice::from_raw_parts(pr.drop, pr.ndrop as usize) }
    } else {
        &[]
    };
    let mask_v = union_sorted(drops, hits);
    // SAFETY: allocates PG-owned `pr.mask`.
    pr.mask = unsafe { palloc(mask_v.len().max(1) * 4, false) }.cast::<u32>();
    if !mask_v.is_empty() {
        // SAFETY: copies unioned mask.
        unsafe { ptr::copy_nonoverlapping(mask_v.as_ptr(), pr.mask, mask_v.len()) };
    }
    pr.nmask = mask_v.len() as u32;
    SiftStatus::Ok
}
