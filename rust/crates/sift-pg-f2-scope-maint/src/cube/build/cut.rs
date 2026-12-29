use super::*;
use crate::f2::cube::cube::{scope_month_of, sift_rs_f2a_smonth_add_rows};
use crate::f2::cube::dayblock::{sift_day_time_ok, sift_rs_f2a_sday_add_rows};
use crate::f2::cube::evict::sbld_l1_meas_only;
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use sift_pg_base::zero::FromZeros;

pub(crate) const IDENTITY_RIDS: [u32; SIFT_GRANULE_ROWS] = {
    let mut a = [0u32; SIFT_GRANULE_ROWS];
    let mut i = 0;
    while i < SIFT_GRANULE_ROWS {
        a[i] = i as u32;
        i += 1;
    }
    a
};

unsafe fn direct_fold_l1_run(
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    rids_ptr: *const u32,
    rstart: u32,
    rlen: u32,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (kr, rr) = (&mut *k, &*rows);
        let sh = sp.shape;
        let l1_sh = sbld_l1_shape(sp);
        let l1_meas = sbld_l1_meas_only(sp);
        let ht = sp.time_leaf >= 0;
        let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
        let l1_map = if l1_meas { ptr::null() } else { map };
        sift_rs_f2a_scube_add_rows(&mut kr.l1_all, rows, rids_ptr, rlen, l1_map, sp.bin_cut_ptr)?;
        if l1_meas {
            sift_rs_f2a_scube_add_rows(&mut kr.l2_all, rows, rids_ptr, rlen, map, sp.bin_cut_ptr)?;
        }
        if ht {
            if l1_meas {
                sift_rs_f2a_smonth_add_rows(
                    &mut kr.l2_months,
                    sh,
                    rows,
                    rids_ptr,
                    rlen,
                    map,
                    sp.bin_cut_ptr,
                )?;
            }
            if !rdm {
                sift_rs_f2a_smonth_add_rows(
                    &mut kr.l1_months,
                    l1_sh,
                    rows,
                    rids_ptr,
                    rlen,
                    l1_map,
                    sp.bin_cut_ptr,
                )?;
            } else if !rr.time.is_null() {
                for r in rstart..(rstart + rlen) {
                    if (rr.time_null.is_null() || *rr.time_null.add(r as usize) == 0)
                        && !sift_day_time_ok(*rr.time.add(r as usize))
                    {
                        sift_rs_f2a_smonth_add_rows(
                            &mut kr.l1_months,
                            l1_sh,
                            rows,
                            &r,
                            1,
                            l1_map,
                            sp.bin_cut_ptr,
                        )?;
                    }
                }
            }
            sift_rs_f2a_sday_add_rows(
                &mut kr.l1_days,
                l1_sh,
                rr,
                rids_ptr,
                rlen,
                ptr::null(),
                sp.bin_cut_ptr,
            )?;
            if !rr.time.is_null() {
                let arr = kr.narrivals;
                for r in rstart..(rstart + rlen) {
                    if rr.time_null.is_null() || *rr.time_null.add(r as usize) == 0 {
                        let ts = *rr.time.add(r as usize);
                        sift_rs_f2a_mmap_add(&mut kr.mmap, scope_month_of(ts), arr)?;
                    }
                }
            }
        }
        Ok(())
    }
}
#[inline]
unsafe fn sel_run_at(
    runs: *const SiftMemberRunC,
    sel: *const u32,
    i: usize,
    excl: u16,
) -> SiftMemberRunC {
    unsafe {
        let s = *sel.add(i);
        if !runs.is_null() {
            *runs.add(s as usize)
        } else {
            SiftMemberRunC {
                start: s as u16,
                len: 1,
                excl,
                uid: u16::MAX,
            }
        }
    }
}
unsafe fn member_rows(
    m: &mut SiftMembershipsC,
    sel: *mut u32,
    n_out: &mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_bld_phase_visit(6);
        let group = (*m).head >> 31;
        let mut n = 0usize;
        loop {
            let head = (*m).head;
            *sel.add(n) = (head & (i32::MAX as u64)) as u32;
            n += 1;
            crate::try_status!(crate::status_of(err, sift_rs_f2a_sbld_member_next(m)));
            if ((*m).head >> 31) != group || n >= SIFT_GRANULE_ROWS {
                break;
            }
        }
        *n_out = n as u32;
        SiftStatus::Ok
    }
}
fn offer_run_topk(
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: &mut KeyAccC,
    rows: &SiftScopeRowsC,
    gidx: u32,
    rn: &SiftMemberRunC,
    excl: bool,
) {
    unsafe {
        if sp.time_leaf < 0 || (sp.flags & SIFT_SMETA_MULTISET) != 0 {
            return;
        }
        let (nrings, start) = ((*v.nrings) as usize, u32::from(rn.start));
        let end = start + u32::from(rn.len);
        for r in start..end {
            let ri = r as usize;
            if rows.time_null.is_null() || *rows.time_null.add(ri) == 0 {
                let ts = *rows.time.add(ri);
                if sift_topk_wants(k.ring, ts) {
                    sift_topk_offer_excl(k.ring, ts, gidx, r, excl);
                }
            }
            for q in 1..nrings {
                if ((rows.want_extra >> (q - 1)) & 1) != 0
                    && (rows.extra_null[q - 1].is_null() || *rows.extra_null[q - 1].add(ri) == 0)
                {
                    let ev = *rows.extra[q - 1].add(ri);
                    let rq = k.ring.add(q);
                    if sift_topk_wants(rq, ev) {
                        sift_topk_offer_excl(rq, ev, gidx, r, excl);
                    }
                }
            }
        }
    }
}
unsafe fn fold_member_cube(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    mf: *mut SiftMemberFoldC,
    excl: bool,
    thin: *mut SiftScopeCubeAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mfr = &mut *mf;
        let gc = SiftScopeGranCubeC {
            all: if excl { &mfr.excl_all } else { &mfr.all },
            months: if excl {
                if mfr.excl_months.n > 0 {
                    &mfr.excl_months
                } else {
                    ptr::null()
                }
            } else if mfr.months.n > 0 {
                &mfr.months
            } else {
                ptr::null()
            },
            days: if excl {
                if mfr.excl_days.n > 0 {
                    &mfr.excl_days
                } else {
                    ptr::null()
                }
            } else if mfr.days.n > 0 {
                &mfr.days
            } else {
                ptr::null()
            },
            map: ptr::null(),
        };
        if !thin.is_null() {
            sift_rs_f2a_scube_merge(thin, &mfr.all, ptr::null())?;
        }
        sift_rs_f2a_sbld_fold_gran_cube(b, k, &gc, excl)
    }
}
unsafe fn cut_apply_excl_run(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    gidx: u32,
    rn: &SiftMemberRunC,
    folds: *mut SiftMemberFoldC,
    seen: *mut u32,
    pgen: u32,
    dual: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let keep_dual = dual && (sp.flags & SIFT_SMETA_NULL_FILTERED) == 0;
        if !folds.is_null() {
            let uid = usize::from(rn.uid);
            if *seen.add(uid) != pgen {
                *seen.add(uid) = pgen;
                let mf = folds.add(uid);
                fold_member_cube(b, k, mf, true, ptr::null_mut())?;
                if keep_dual {
                    let coded = !(*k).members_unknown;
                    sift_rs_f2a_sbld_member_note(k, (*mf).member, coded)?;
                }
            }
            if keep_dual {
                offer_run_topk(v, sp, &mut *(k), &*rows, gidx, rn, true);
            }
            return Ok(());
        }
        sift_rs_f2a_sbld_cut_excl_rows(b, k, rows, map, u32::from(rn.start), u32::from(rn.len))?;
        if keep_dual {
            let mem = *(*rows).member.add(usize::from(rn.start));
            let coded = !(*k).members_unknown;
            sift_rs_f2a_sbld_member_note(k, mem, coded)?;
            offer_run_topk(v, sp, &mut *(k), &*rows, gidx, rn, true);
        }
        Ok(())
    }
}
pub(super) unsafe fn granule_cut(
    b: *mut crate::cube::abi::RustScopeBuild,
    v: &SiftBuildViewC,
    sp: &SiftBuildSpecSnapC,
    src: *const crate::cube::abi::SiftScopeGranSourceC,
    gidx: u32,
    h: &SiftScopeGranHeadC,
    skip_ord: u32,
    touched_out: &mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        sift_f2a_bld_phase_visit(7);
        *touched_out = false;
        let dual = (sp.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let mut want_em = em_want(v, gidx);
        if sp.key_shard_n > 1
            && h.member.has_min_max
            && h.member.nnull == 0
            && h.member.min == h.member.max
            && !(want_em && sbld_em_in_shard(sp, h.member.min))
        {
            let mut chk = crate::f2::cube::empty_owners();
            crate::try_status!(crate::status_of(
                err,
                spm_owners_res(v.pm, h.member.min, &mut chk)
            ));
            let mut need = false;
            while !need {
                let (mut o, mut more) = (0u32, false);
                crate::try_status!(crate::status_of(
                    err,
                    spm_next_res(&mut chk, &mut o, &mut more)
                ));
                if !more {
                    break;
                }
                need = o != skip_ord && sbld_key_in_shard(sp, o);
            }
            if !need {
                return SiftStatus::Ok;
            }
        }
        let mut rows_full: SiftScopeRowsFullC = FromZeros::new_zeroed();
        let rows_full = &mut rows_full;
        let mut map = ptr::null();
        rows_full.want_filter =
            sp.row_filter || (sp.flags & (SIFT_SMETA_NULL_FILTERED | SIFT_SMETA_DUAL_EXCL)) != 0;
        let nrings = *v.nrings;
        for r in 1..(nrings as usize) {
            if (sp.flags & SIFT_SMETA_MULTISET) == 0 && h.extra_topk[r - 1].has_min_max {
                rows_full.want_extra |= 1u8 << (r - 1);
            }
        }
        crate::try_status!(crate::status_of(
            err,
            sift_f2a_gran_source_rows(src, gidx, *v.caller_ptr, rows_full, &mut map)
        ));
        let rows = rows_full.as_rows();
        want_em = want_em && sift_em_live(*v.em_ptr);
        if rows.n == 0 {
            return SiftStatus::Ok;
        }
        *v.stats_core.add(ST_ROW_DECODES) += 1;
        if sbld_mpost_want(v, gidx)
            && (sp.flags & SIFT_SMETA_CLUSTERED_PP) == 0
            && !(h.member.has_min_max && h.member.nnull == 0 && h.member.min == h.member.max)
        {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_mpost_note_rows(
                    v.mpost,
                    *v.cur_part_id,
                    gidx,
                    rows.member,
                    rows.member_null,
                    rows.n,
                    h
                )
            ));
        }
        let mut mset = SiftMembershipsC {
            cx: v.gran_cx,
            file: ptr::null_mut(),
            items: ptr::null_mut(),
            runs: ptr::null_mut(),
            mtab: ptr::null_mut(),
            nuniq: 0,
            nruns: 0,
            capruns: 0,
            n: 0,
            cap: 0,
            pad0: sift_f2_cube::pcontrib_order::member_run_cap(*v.budget),
            total: 0,
            row_total: 0,
            pos: 0,
            head: u64::MAX,
            peak: 0,
            sorted: false,
            no_uid: *v.budget < 512 * 1024,
            pad1: [0; 6],
            last_key: 0,
        };
        let mut first_ord = u32::MAX;
        let mut one_key = (*v.mask_ptr).is_null();
        let first_owned_row = rows_full.first_owned_row;
        let mut r = if !want_em
            && rows_full.has_first_owners
            && rows_full.first_owners_pm == v.pm.cast::<u8>().cast_const().cast()
        {
            first_owned_row
        } else {
            0
        };
        let mut status = SiftStatus::Ok;
        while status.is_ok() && r < rows.n {
            if !rows.member_null.is_null() && *rows.member_null.add(r as usize) != 0 {
                r += 1;
                continue;
            }
            let excl = !rows.excluded.is_null() && *rows.excluded.add(r as usize) != 0;
            if excl && !dual {
                r += 1;
                continue;
            }
            let start = r;
            let m = *rows.member.add(r as usize);
            let mut len = 1u32;
            while r + len < rows.n {
                let ri = (r + len) as usize;
                if !rows.member_null.is_null() && *rows.member_null.add(ri) != 0 {
                    break;
                }
                let e2 = !rows.excluded.is_null() && *rows.excluded.add(ri) != 0;
                if e2 != excl || *rows.member.add(ri) != m {
                    break;
                }
                len += 1;
            }
            if want_em && sbld_em_in_shard(sp, m) {
                for j in start..(start + len) {
                    status = crate::status_of(
                        err,
                        sift_rs_f2a_em_add_row_map(*v.em_ptr, m, rows, j, map, u8::from(excl)),
                    );
                    if !status.is_ok() {
                        break;
                    }
                }
                if !status.is_ok() {
                    break;
                }
            }
            let mut owners = if rows_full.has_first_owners
                && rows_full.first_owners_pm == v.pm.cast::<u8>().cast_const().cast()
                && start == first_owned_row
            {
                SiftScopeOwnersC {
                    pm: v.pm,
                    pos: rows_full.first_owners_pos,
                    end: rows_full.first_owners_end,
                }
            } else {
                let mut ow = crate::f2::cube::empty_owners();
                status = crate::status_of(err, spm_owners_res(v.pm, m, &mut ow));
                if !status.is_ok() {
                    break;
                }
                ow
            };
            let mut run_idx = u32::MAX;
            loop {
                let (mut ord, mut more) = (0u32, false);
                status = crate::status_of(err, spm_next_res(&mut owners, &mut ord, &mut more));
                if !status.is_ok() || !more {
                    break;
                }
                if first_ord == u32::MAX {
                    first_ord = ord;
                } else if ord != first_ord {
                    one_key = false;
                }
                if ord != skip_ord && key_takes(v, sp, ord, gidx) {
                    if mset.no_uid {
                        for j in start..(start + len) {
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_sbld_member_put(&mut mset, ord, j, excl),
                            );
                            if !status.is_ok() {
                                break;
                            }
                        }
                    } else {
                        if run_idx == u32::MAX {
                            let uid = sift_sbld_run_uid(&mut mset, m);
                            run_idx = sift_sbld_run_put(&mut mset, start, len, uid, excl);
                        }
                        status = crate::status_of(
                            err,
                            sift_rs_f2a_sbld_member_put(&mut mset, ord, run_idx, excl),
                        );
                    }
                    if !status.is_ok() {
                        break;
                    }
                }
            }
            r += len;
        }
        if !status.is_ok() {
            if !mset.file.is_null() {
                sift_host_buffile_close(mset.file);
            }
            return status;
        }
        if mset.total == 0 {
            *touched_out = true;
            return SiftStatus::Ok;
        }
        status = crate::status_of(err, sift_rs_f2a_sbld_member_sort(&mut mset));
        if !status.is_ok() {
            if !mset.file.is_null() {
                sift_host_buffile_close(mset.file);
            }
            return status;
        }
        sift_f2a_bld_testing_memberships(b, mset.row_total, !mset.file.is_null());
        let sel = if !mset.items.is_null() {
            mset.items.cast::<u32>()
        } else {
            palloc_in(v.gran_cx, size_of::<u32>() * SIFT_GRANULE_ROWS, false).cast::<u32>()
        };
        let gp = mset.peak.max(sift_f2a_mcxt_mem_allocated(v.gran_cx, true))
            + size_of::<SiftMembershipsC>();
        *v.gran_peak = (*v.gran_peak).max(gp);
        let budget = *v.budget;
        let sh_terms = usize::from(sp.shape.ndims)
            + usize::from(sp.shape.nrollups)
            + usize::from(sp.shape.nmeas);
        let fold_est = (mset.nuniq as usize)
            * (65536 + sh_terms * 65536 * if sp.time_leaf >= 0 { 8 } else { 1 });
        let fold_members = mset.nuniq > 0
            && mset.nuniq <= 64
            && rows.n >= mset.nuniq * 2
            && budget >= 512 * 1024
            && fold_est <= budget / 4;
        let mut folds = ptr::null_mut();
        let mut seen: *mut u32 = ptr::null_mut();
        let mut seen_gen = 0u32;
        if fold_members {
            status = crate::status_of(
                err,
                sift_rs_f2a_sbld_fold_members(
                    &mut *b, rows, map, mset.runs, mset.nruns, mset.nuniq, &mut folds,
                ),
            );
            if status.is_ok() {
                seen = palloc_in(v.gran_cx, size_of::<u32>() * (mset.nuniq as usize), true)
                    .cast::<u32>();
            }
        }
        while status.is_ok() && mset.head != u64::MAX {
            let ord = (mset.head >> 32) as u32;
            let k = match sbld_prepare_key(b, ord, err) {
                Ok(v) => v,
                Err(st) => {
                    status = st;
                    break;
                }
            };
            if (mset.head >> 31) == u64::from(ord) * 2 {
                let pgen = if fold_members {
                    seen_gen += 1;
                    seen_gen
                } else {
                    0
                };
                while status.is_ok() && (mset.head >> 31) == u64::from(ord) * 2 {
                    let mut nruns = 0u32;
                    status = member_rows(&mut mset, sel, &mut nruns, err);
                    if !status.is_ok() {
                        break;
                    }
                    status = crate::status_of(err, key_ensure_l1_excl(v, sp, k));
                    if !status.is_ok() {
                        break;
                    }
                    for i in 0..(nruns as usize) {
                        let rn = sel_run_at(mset.runs, sel, i, 1);
                        status = crate::status_of(
                            err,
                            cut_apply_excl_run(
                                b, v, sp, k, rows, map, gidx, &rn, folds, seen, pgen, dual,
                            ),
                        );
                        if !status.is_ok() {
                            break;
                        }
                    }
                }
                if !status.is_ok() {
                    break;
                }
            }
            if (mset.head >> 32) != u64::from(ord) {
                sift_rs_f2a_sbld_ref_append(&mut *k, gidx, SIFT_SCOPE_INLINE_SCAN);
                status = crate::status_of(err, close_ref(b, v, k));
                continue;
            }
            let mut nruns = 0u32;
            status = member_rows(&mut mset, sel, &mut nruns, err);
            if !status.is_ok() {
                break;
            }
            let pgen = if fold_members {
                seen_gen += 1;
                seen_gen
            } else {
                0
            };
            let mut nkey_inc = 0u32;
            for i in 0..(nruns as usize) {
                nkey_inc += if !mset.runs.is_null() {
                    u32::from((*mset.runs.add(*sel.add(i) as usize)).len)
                } else {
                    1
                };
            }
            let stored = (sp.store_l0 && (one_key || nkey_inc == h.nrows))
                || (mset.head >> 32) == u64::from(ord)
                || (nkey_inc != h.nrows && nkey_inc >= scope_min_slice_rows(h.nrows));
            let independent = stored && scope_independent_slices(sp.flags, sp.time_leaf);
            if independent {
                status = crate::status_of(err, sift_rs_f2a_sbld_flush_l1(b, k, false));
                if !status.is_ok() {
                    break;
                }
            }
            let mut thin = SiftScopeCubeAccC::default();
            if stored {
                status = crate::status_of(err, scube_init_inner(&raw mut thin, sp.shape));
                if !status.is_ok() {
                    break;
                }
            }
            loop {
                for i in 0..(nruns as usize) {
                    let rn = sel_run_at(mset.runs, sel, i, 0);
                    let rn = &rn;
                    if fold_members {
                        let uid = usize::from(rn.uid);
                        if *seen.add(uid) != pgen {
                            *seen.add(uid) = pgen;
                            let mf = folds.add(uid);
                            status = crate::status_of(
                                err,
                                fold_member_cube(
                                    b,
                                    k,
                                    mf,
                                    false,
                                    if stored {
                                        (&raw mut thin)
                                    } else {
                                        ptr::null_mut()
                                    },
                                ),
                            );
                            if !status.is_ok() {
                                break;
                            }
                            let coded = !(*k).members_unknown;
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_sbld_member_note(k, (*mf).member, coded),
                            );
                            if !status.is_ok() {
                                break;
                            }
                        }
                        offer_run_topk(v, sp, &mut *(k), rows, gidx, rn, false);
                    } else {
                        let (rlen, rstart) = (u32::from(rn.len), u32::from(rn.start));
                        let rids_ptr = IDENTITY_RIDS.as_ptr().add(rstart as usize);
                        if stored {
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_scube_add_rows(
                                    &raw mut thin,
                                    rows,
                                    rids_ptr,
                                    rlen,
                                    map,
                                    sp.bin_cut_ptr,
                                ),
                            );
                            if !status.is_ok() {
                                break;
                            }
                        }
                        if (*k).l1_rows.len == 0 && ((*k).l1_all.row_count > 0 || nkey_inc >= 8) {
                            status = crate::status_of(
                                err,
                                direct_fold_l1_run(sp, k, rows, rids_ptr, rstart, rlen, map),
                            );
                        } else {
                            status = crate::status_of(
                                err,
                                sift_rs_f2a_sbld_l1_push_rows(
                                    &mut *b,
                                    k,
                                    rows,
                                    rids_ptr,
                                    rlen,
                                    map,
                                ),
                            );
                        }
                        if !status.is_ok() {
                            break;
                        }
                        let mem = *rows.member.add(rstart as usize);
                        let coded = !(*k).members_unknown;
                        status = crate::status_of(err, sift_rs_f2a_sbld_member_note(k, mem, coded));
                        if !status.is_ok() {
                            break;
                        }
                        offer_run_topk(v, sp, &mut *(k), rows, gidx, rn, false);
                    }
                }
                if !status.is_ok() || (mset.head >> 32) != u64::from(ord) {
                    break;
                }
                status = member_rows(&mut mset, sel, &mut nruns, err);
                if !status.is_ok() {
                    break;
                }
                for i in 0..(nruns as usize) {
                    nkey_inc += if !mset.runs.is_null() {
                        u32::from((*mset.runs.add(*sel.add(i) as usize)).len)
                    } else {
                        1
                    };
                }
            }
            let mut slice = SIFT_SCOPE_PURE_GRANULE;
            if status.is_ok() {
                if stored {
                    status = store_slice(b, v, sp, gidx, &raw const thin, &mut slice, err);
                } else if nkey_inc != h.nrows {
                    slice = SIFT_SCOPE_INLINE_SCAN;
                }
            }
            if status.is_ok() {
                sift_rs_f2a_sbld_ref_append(&mut *k, gidx, slice);
                if independent {
                    status = crate::status_of(err, sift_rs_f2a_sbld_flush_l1(b, k, false));
                }
            }
            if status.is_ok() {
                status = crate::status_of(err, close_ref(b, v, k));
            }
            if stored {
                sift_scube_free(&raw mut thin);
            }
        }
        if !folds.is_null() {
            sift_rs_f2a_sbld_free_member_folds(b);
        }
        pfree(sel);
        if !mset.runs.is_null() {
            pfree(mset.runs);
        }
        if !mset.file.is_null() {
            sift_host_buffile_close(mset.file);
        }
        if status.is_ok() {
            *touched_out = true;
        }
        status
    }
}
