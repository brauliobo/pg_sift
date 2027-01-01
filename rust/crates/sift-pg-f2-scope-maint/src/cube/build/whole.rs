use super::*;
use crate::cube::gran_source::in_context;
use crate::cube::out::ScopeOut;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::host::record_bytes;
pub(super) unsafe fn close_ref(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if usize::from((&*k).nrefs) == SIFT_SCOPE_L1_CAP {
            let release = *v.open_live > *v.acc_room / 2;
            sift_rs_f2a_sbld_flush_l1(b, k, release)?;
        }
        sift_rs_f2a_sbld_account(&mut *b, k)
    }
}
fn tail_offer(
    sp: &SiftBuildSpecSnapC,
    rq: &mut crate::cube::abi::SiftTopKHeapC,
    t: &[SiftScopeTailC],
    gidx: u32,
    excl: bool,
) {
    if (sp.flags & SIFT_SMETA_MULTISET) != 0 {
        return;
    }
    for ti in t {
        unsafe { sift_topk_offer_excl(rq, ti.time, gidx, ti.row_ord, excl) };
    }
}
#[inline]
fn ring_zone(h: &SiftScopeGranHeadC, ring: u32) -> &SiftScopeZoneC {
    if ring == 0 { &h.time } else { &h.extra_topk[(ring - 1) as usize] }
}
pub(super) unsafe fn em_fold_granule(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    gc: *const SiftScopeGranCubeC,
    is_excl: u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let _mcxt_prev = sift_pg_base::pg::PgMcxtGuard::switch(*v.caller_ptr);
        let res = sift_rs_f2a_em_fold_granule(
            (*v.em_ptr).as_mut(),
            src.as_ref(),
            gidx,
            h,
            gc.as_ref(),
            sp.time_leaf >= 0,
            is_excl,
        );
        drop(_mcxt_prev);
        let by_rows = res?;
        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_ROW_DECODES] += u64::from(by_rows);
        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_CUBE_READS] += u64::from(!by_rows && gc.is_null());
        Ok(())
    }
}
pub(super) unsafe fn em_fold_rows(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let filt = (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
        let _mcxt_prev = sift_pg_base::pg::PgMcxtGuard::switch(*v.caller_ptr);
        let res = sift_rs_f2a_em_fold_rows((*v.em_ptr).as_mut(), src.as_ref(), gidx, filt, dual);
        drop(_mcxt_prev);
        let by_rows = res?;
        sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_ROW_DECODES] += u64::from(by_rows);
        Ok(())
    }
}
pub(super) unsafe fn store_slice(
    #[cfg(feature = "testing")] hash: &mut u64,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    gidx: u32,
    cube: &SiftScopeCubeAccC,
    id_out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let out: &mut dyn ScopeOut = match sp.output.get() {
            Some(out) => out,
            None => &mut *v.l0pool,
        };
        let entry_bytes = scope_l0_entry_bytes(sp.time_leaf < 0) as u64;
        let off = out.len();
        let id = u64::from(sp.slice_base) + (&*v.entries_pool).len / entry_bytes;
        if id >= u64::from(SIFT_SCOPE_INLINE_SCAN) {
            return Err(crate::err_of_hint(
                SiftStatus::ErrLimit,
                "too many level-0 scope slices",
                "Use fewer keys per member or cluster the scope.",
            ));
        }
        let cr = cube;
        let mut e = SiftScopeL0SliceEntryC {
            global_granule_idx: gidx,
            row_count: cr.row_count as u32,
            cube_off: off as u32,
            cube_len: 0,
            time_min: if cr.has_time { cr.time_min } else { 0 },
            time_max: if cr.has_time { cr.time_max } else { 0 },
        };
        let from = out.len();
        sift_rs_f2a_scube_write_opt(out, cube, None)?;
        e.cube_len = (out.len() - from) as u32;
        #[cfg(feature = "testing")]
        crate::cube::fanout::hash_entry(hash, &e);
        let status = (*v.entries_pool).append(record_bytes(core::slice::from_ref(&e)));
        if status.is_ok() {
            *id_out = id as u32;
        }
        status
    }
}
pub(super) unsafe fn first_owner(
    pm: *const SiftScopePairMapC,
    member: i64,
    owners: &mut SiftScopeOwnersC,
    first: &mut u32,
    found_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe { spm_owners_res(pm, member, owners) }?;
    unsafe { spm_next_res(owners, first, found_out) }
}
pub(super) unsafe fn granule_whole(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    mut owners: SiftScopeOwnersC,
    mut ord: u32,
    all_excl: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut gc: SiftScopeGranCubeC = FromZeros::new_zeroed();
        let mut stored = None;
        let mut tail = [[SiftScopeTailC::default(); SIFT_SCOPE_TOPK_CAP]; SIFT_SCOPE_TOPK_RINGS_CAP];
        let mut nt = [0u32; SIFT_SCOPE_TOPK_RINGS_CAP];
        let mut tail_read = [false; SIFT_SCOPE_TOPK_RINGS_CAP];
        let mut cube_read = false;
        let single = h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max;
        let ht = sp.time_leaf >= 0;
        let nrings = *v.nrings;
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        loop {
            if key_takes(v, sp, ord, gidx) {
                if !cube_read {
                    status = in_context(*v.caller_ptr, || (*src).cube(gidx)).map(|cube| gc = cube);
                    if !status.is_ok() {
                        break;
                    }
                    sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_CUBE_READS] += 1;
                    cube_read = true;
                    let gcr = &gc;
                    if sp.store_l0 && !all_excl {
                        stored = gcr.all.as_ref();
                    }
                    if single && em_want(v, gidx) && sbld_em_in_shard(sp, h.member.min) {
                        status = em_fold_granule(v, sp, src, gidx, h, &raw const gc, u8::from(all_excl));
                        if !status.is_ok() {
                            break;
                        }
                    }
                }
                let k = match sbld_prepare_key(&mut *b, ord) {
                    Ok(id) => ptr::from_mut((*b).key_mut(id)),
                    Err(e) => {
                        status = Err(e);
                        break;
                    }
                };
                status = sift_rs_f2a_sbld_fold_gran_cube(b, k, &raw const gc, all_excl);
                if !status.is_ok() {
                    break;
                }
                if single {
                    let coded = !(&*k).members_unknown;
                    status = sift_rs_f2a_sbld_member_note(k, h.member.min, coded);
                    if !status.is_ok() {
                        break;
                    }
                } else {
                    let kr = &mut *k;
                    kr.mlo = if kr.nrefs == 0 { h.member.min } else { kr.mlo.min(h.member.min) };
                    kr.mhi = if kr.nrefs == 0 { h.member.max } else { kr.mhi.max(h.member.max) };
                    kr.mcount += h.member_distinct.max(1);
                    kr.members_unknown = true;
                }
                if !all_excl || (sp.flags & SIFT_SMETA_NULL_FILTERED) == 0 {
                    for r in 0..nrings {
                        let z = ring_zone(h, r);
                        if !ht || !z.has_min_max {
                            continue;
                        }
                        let rq = &mut *(*k).ring.add(r as usize);
                        if !sift_topk_wants(rq, z.max) {
                            continue;
                        }
                        if !tail_read[r as usize] {
                            status = in_context(*v.caller_ptr, || (*src).tail_ring(gidx, r, &mut tail[r as usize]))
                                .map(|n| nt[r as usize] = n);
                            if !status.is_ok() {
                                break;
                            }
                            tail_read[r as usize] = true;
                            sift_pg_base::guard::opt_slice_mut(v.stats_core, 16)[ST_TAIL_READS] += 1;
                        }
                        tail_offer(sp, rq, &tail[r as usize][..(nt[r as usize] as usize)], gidx, all_excl);
                    }
                    if !status.is_ok() {
                        break;
                    }
                }
                let mut slice = if all_excl { SIFT_SCOPE_INLINE_SCAN } else { SIFT_SCOPE_PURE_GRANULE };
                if let Some(stored) = stored {
                    status = store_slice(
                        #[cfg(feature = "testing")]
                        &mut (*b).fanout.hash,
                        v,
                        sp,
                        gidx,
                        stored,
                        &mut slice,
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                sift_rs_f2a_sbld_ref_append(&mut *k, gidx, slice);
                status = close_ref(b, v, k);
                if !status.is_ok() {
                    break;
                }
            }
            let mut more = false;
            if !owners.pm.is_null() {
                status = spm_next_res(&mut owners, &mut ord, &mut more);
                if !status.is_ok() {
                    break;
                }
            }
            if !more {
                break;
            }
        }
        if status.is_ok() && single && !cube_read && em_want(v, gidx) && sbld_em_in_shard(sp, h.member.min) {
            status = em_fold_granule(v, sp, src, gidx, h, ptr::null(), u8::from(all_excl));
        }
        status
    }
}
