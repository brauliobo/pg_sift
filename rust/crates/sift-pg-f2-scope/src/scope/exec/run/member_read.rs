use super::abi::{SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH};
use crate::f2::cube::abi::{
    SiftScopeDictMapC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeRowsC,
};
use crate::f2::scope::common::check_interrupts;
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::core::date_utc_bucket_safe;
use crate::scope::exec::run::pg::{
    EntityOp, f2s_pg_entity_op, pg_pfree, scope_entity_month_cube, scope_entity_months_vec,
    scope_l2_find, scope_need, scope_overlay_classify_checked, scope_view, scube_add_row_checked,
    scube_copy, scube_dset_ids, scube_free, scube_init, scube_merge, scube_take_out,
    smonth_add_row,
};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_MONTH, sort_dedup_i64};
use sift_f2_agg::scope::exec_ext::{
    ScopeSpanC, sort_dedup_i32, whole_month_range, window_has_month,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_NO_MONTH, scope_month_of};
use sift_pg_base::zero::FromZeros;
#[inline]
fn row_in_window(w: &ScopeMonthWindowC, r: &SiftScopeRowsC, i: usize) -> bool {
    unsafe {
        !w.ranged
            || (!r.time.is_null()
                && (r.time_null.is_null() || { *r.time_null.add(i) == 0 })
                && window_has_month(w, scope_month_of(*r.time.add(i))))
    }
}
struct MemberDeltaBuf {
    gone_all: Vec<SiftScopeCubeAccC>,
    gone_months: Vec<SiftScopeMonthTableC>,
    added_all: Vec<SiftScopeCubeAccC>,
    added_months: Vec<SiftScopeMonthTableC>,
    added_null_time: Vec<bool>,
    runs_ptr: *mut u32,
}
impl Default for MemberDeltaBuf {
    fn default() -> Self {
        Self {
            gone_all: Vec::new(),
            gone_months: Vec::new(),
            added_all: Vec::new(),
            added_months: Vec::new(),
            added_null_time: Vec::new(),
            runs_ptr: ptr::null_mut(),
        }
    }
}
impl Drop for MemberDeltaBuf {
    fn drop(&mut self) {
        unsafe {
            for (cubes, months) in [
                (&mut self.gone_all, &mut self.gone_months),
                (&mut self.added_all, &mut self.added_months),
            ] {
                for c in cubes.iter_mut() {
                    scube_free(c);
                }
                for mt in months.iter_mut() {
                    crate::f2::cube::cube::sift_smonth_free(mt as *mut SiftScopeMonthTableC);
                }
            }
            if !self.runs_ptr.is_null() {
                pg_pfree(self.runs_ptr);
                self.runs_ptr = ptr::null_mut();
            }
        }
    }
}
unsafe fn init_delta_vecs(
    all_v: &mut Vec<SiftScopeCubeAccC>,
    months_v: &mut Vec<SiftScopeMonthTableC>,
    nm: usize,
    by_month: bool,
    sh: SiftScopeShapeC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        all_v.resize(nm, FromZeros::new_zeroed());
        for c in all_v.iter_mut() {
            scube_init(c, sh, err)?;
        }
        if by_month {
            months_v.resize(nm, FromZeros::new_zeroed());
            for mt in months_v.iter_mut() {
                crate::f2::cube::cube::sift_smonth_init(mt as *mut SiftScopeMonthTableC);
            }
        }
        Ok(())
    }
}
struct FoldMemberRowArgs<'a0, 'a1, 'a2, 'a3, 'a4> {
    by_month: bool,
    is_added: bool,
    w: &'a0 ScopeMonthWindowC,
    em_sh: SiftScopeShapeC,
    rows: &'a1 SiftScopeRowsC,
    i: usize,
    dmap: *const SiftScopeDictMapC,
    cut: *const [f64; 2],
    all_dst: &'a2 mut SiftScopeCubeAccC,
    months_dst: Option<&'a3 mut SiftScopeMonthTableC>,
    null_time_flag: Option<&'a4 mut bool>,
    err: *mut SiftErrBuf,
}
unsafe fn fold_member_row(
    FoldMemberRowArgs {
        by_month,
        is_added,
        w,
        em_sh,
        rows,
        i,
        dmap,
        cut,
        all_dst,
        months_dst,
        null_time_flag,
        err,
    }: FoldMemberRowArgs<'_, '_, '_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        if !by_month {
            if row_in_window(w, rows, i) {
                scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)?;
            }
            return Ok(());
        }
        let has_time =
            !rows.time.is_null() && (rows.time_null.is_null() || { *rows.time_null.add(i) == 0 });
        if !is_added {
            scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)?;
            if has_time {
                let mo = scope_month_of(*rows.time.add(i));
                if window_has_month(w, mo) {
                    if let Some(mt) = months_dst {
                        let sa = crate::scope::exec::run::cube::SmonthAddRowArgs { cut, err };
                        smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, sa)?;
                    }
                }
            }
        } else if !has_time {
            if !w.ranged {
                if let Some(f) = null_time_flag {
                    *f = true;
                }
            }
        } else {
            let mo = scope_month_of(*rows.time.add(i));
            if window_has_month(w, mo) {
                if let Some(mt) = months_dst {
                    let sa = crate::scope::exec::run::cube::SmonthAddRowArgs { cut, err };
                    smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, sa)?;
                }
                scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)?;
            }
        }
        Ok(())
    }
}
struct LoadMemberCubeWithDeltaArgs<'a0, 'a1, 'a2> {
    meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    eid: i64,
    mo_lo: i32,
    mo_hi: i32,
    incl_excl: bool,
    em_sh: SiftScopeShapeC,
    qn: &'a0 CSiftScopeQueryNeeds,
    gone_c: *const SiftScopeCubeAccC,
    added_c: *const SiftScopeCubeAccC,
    acc: &'a1 mut SiftScopeCubeAccC,
    inexact: &'a2 mut bool,
    err: *mut SiftErrBuf,
}
unsafe fn load_member_cube_with_delta(
    LoadMemberCubeWithDeltaArgs {
        meta,
        eid,
        mo_lo,
        mo_hi,
        incl_excl,
        em_sh,
        qn,
        gone_c,
        added_c,
        acc,
        inexact,
        err,
    }: LoadMemberCubeWithDeltaArgs<'_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let has =
            scope_entity_month_cube(crate::scope::exec::run::cube::ScopeEntityMonthCubeArgs {
                meta,
                eid,
                mo_lo,
                mo_hi,
                include_live: true,
                include_excl: incl_excl,
                shape: em_sh,
                out: acc,
                err,
            })?;
        if !has {
            scube_init(acc, em_sh, err)?;
        }
        if !gone_c.is_null() && (*gone_c).row_count > 0 {
            let tok = if has {
                match scube_take_out(acc, gone_c, qn, err) {
                    Ok(t) => t,
                    Err(s) => {
                        scube_free(acc);
                        return Err(s);
                    }
                }
            } else {
                false
            };
            if !tok {
                scube_free(acc);
                *inexact = true;
                return Ok(());
            }
        }
        if !added_c.is_null() && (*added_c).row_count > 0 {
            if let Err(s) = scube_merge(acc, added_c, err) {
                scube_free(acc);
                return Err(s);
            }
        }
        Ok(())
    }
}
#[inline]
fn smonth_find_at(tables: &[SiftScopeMonthTableC], mi: usize, mo: i32) -> *const SiftScopeCubeAccC {
    if tables.is_empty() {
        ptr::null()
    } else {
        unsafe { crate::f2::cube::cube::sift_smonth_find(&raw const tables[mi], mo) }
    }
}
pub unsafe fn read_member<F>(
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    grain: u32,
    w: &ScopeMonthWindowC,
    key: i64,
    mut rollup_out: Option<&mut SiftScopeCubeAccC>,
    mut has_rollup: Option<&mut bool>,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: *mut *const c_char,
    add_row: &mut F,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32, &mut SiftErrBuf) -> Result<(), SiftStatus>,
{
    unsafe {
        if let Some(hr) = has_rollup.as_deref_mut() {
            *hr = false;
        }
        if w.empty {
            return Ok(true);
        }
        let sv = scope_view(sc);
        let meta = &*sv.meta;
        if !sp.key_given
            || sp.key_array
            || sv.need_summary_excl()
            || (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) == 0
            || meta.entity_month.len == 0
            || (sp.by_month && grain != GRAIN_MONTH)
            || !whole_month_range(w)
            || (sv.any_dirty() && sv.nchanged > 0)
        {
            *inexact = true;
            return Ok(false);
        }
        let em_sh = SiftScopeShapeC {
            nmeas: sv.parts_shape.nmeas,
            ndims: sv.parts_shape.ndims,
            float_meas: sv.parts_shape.float_meas,
            bin_meas: sv.parts_shape.bin_meas,
            nrollups: sv.parts_shape.nrollups,
            minmax: sv.parts_shape.minmax,
            rollup: sv.parts_shape.rollup,
            ..SiftScopeShapeC::default()
        };
        *keys_read = keys_read.wrapping_add(1);
        let mut rbuf = SiftScopeL2RootC::default();
        let r = scope_l2_find(&*sv.meta, key, &mut rbuf, err)?;
        let (mut delta, mut nruns) = (MemberDeltaBuf::default(), 0u32);
        if !sv.added.is_null() {
            crate::check_status(f2s_pg_entity_op(
                crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                    sc,
                    op: EntityOp::DeltaRuns,
                    a0: key,
                    a1: 0,
                    span: ScopeSpanC::ALL,
                    p0: (&raw mut delta.runs_ptr).cast(),
                    p1: ptr::null_mut(),
                    p2: ptr::null_mut(),
                    u_out: &mut nruns,
                    b_out: ptr::null_mut(),
                    err,
                },
            ))?;
        }
        let incl_excl = sp.excl_col == 0;
        let mut members: Vec<i64> = Vec::new();
        if !r.is_null() {
            let bq = CSiftScopeQueryNeeds {
                month: SIFT_SCOPE_NO_MONTH,
                distinct: true,
                unfiltered_excl: incl_excl && (meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                ..CSiftScopeQueryNeeds::default()
            };
            let (mut base_all, mut got) = (SiftScopeCubeAccC::default(), false);
            crate::check_status(crate::f2::cube::delta::sift_rs_f2a_scope_key_gross_cube(
                sv.meta,
                r,
                (&raw const bq).cast(),
                &raw mut base_all,
                &mut got,
                err,
            ))?;
            if got {
                if base_all.shape.ndsets == 0
                    || (!base_all.dset[0].is_null() && (*base_all.dset[0]).overflow)
                {
                    scube_free(&mut base_all);
                    *inexact = true;
                    return Ok(false);
                }
                let mut nb = 0u32;
                let ids = scube_dset_ids(&base_all, 0, &mut nb);
                members.extend_from_slice(crate::guard::opt_slice(ids, nb as usize));
                scube_free(&mut base_all);
            }
        }
        if sv.nchanged > 0 {
            let mut ed = scope_overlay_classify_checked(
                sv.meta,
                r,
                key,
                sv.entity,
                sv.changed,
                sv.nchanged,
                err,
            )?;
            if !ed.exact {
                crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
                *inexact = true;
                return Ok(false);
            }
            let rem_sl = crate::guard::opt_slice(ed.removed, ed.nremoved as usize);
            members.retain(|x| rem_sl.binary_search(x).is_err());
            let add_sl = crate::guard::opt_slice(ed.added, ed.nadded as usize);
            members.extend_from_slice(add_sl);
            crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
        }
        if !sv.added.is_null() && nruns > 0 {
            for ri in 0..(nruns as usize) {
                let r_idx = (*delta.runs_ptr.add(ri)) as usize;
                let first_row = (*sv.added_run_first.add(r_idx)) as usize;
                members.push(*sv.added_member.add(first_row));
            }
        }
        let u = sort_dedup_i64(&mut members);
        members.truncate(u);
        if members.is_empty() {
            return Ok(true);
        }
        let nm = members.len();
        if sv.any_dirty() && !r.is_null() {
            let mut nrefs = 0u32;
            crate::check_status(crate::f2::cube::object::sift_rs_f2a_scope_key_refs(
                sv.meta,
                &*r,
                ptr::null_mut(),
                &mut nrefs,
                err,
            ))?;
            let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
            if nrefs > 0 {
                crate::check_status(crate::f2::cube::object::sift_rs_f2a_scope_key_refs(
                    sv.meta,
                    &*r,
                    refs.as_mut_ptr(),
                    &mut nrefs,
                    err,
                ))?;
            }
            init_delta_vecs(
                &mut delta.gone_all,
                &mut delta.gone_months,
                nm,
                sp.by_month,
                em_sh,
                err,
            )?;
            let (mut total_gone, mut ov_flags) = (0u64, 0u32);
            let mut slot_cut: *const [f64; 2] = ptr::null();
            crate::f2::cube::abi::sift_f2a_meta_overlay_info(sv.meta, &mut ov_flags, &mut slot_cut);
            for rf in &refs[..(nrefs as usize)] {
                let (mut part_gen, mut pid, mut found_g) = (0u64, 0u32, false);
                crate::check_status(crate::f2::cube::object::sift_rs_f2a_scope_gidx_part(
                    sv.meta,
                    rf.global_granule_idx,
                    &mut part_gen,
                    &mut pid,
                    &mut found_g,
                    err,
                ))?;
                if !found_g {
                    continue;
                }
                let mut dirty = false;
                crate::check_status(f2s_pg_entity_op(
                    crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                        sc,
                        op: EntityOp::PartitionDirty,
                        a0: part_gen as i64,
                        a1: 0,
                        span: ScopeSpanC::ALL,
                        p0: ptr::null_mut(),
                        p1: ptr::null_mut(),
                        p2: ptr::null_mut(),
                        u_out: ptr::null_mut(),
                        b_out: &mut dirty,
                        err,
                    },
                ))?;
                if !dirty {
                    continue;
                }
                let (mut nr, mut dc) = (0u32, 0u32);
                crate::check_status(f2s_pg_entity_op(
                    crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                        sc,
                        op: EntityOp::DeletedMembers,
                        a0: 0,
                        a1: rf.global_granule_idx,
                        span: ScopeSpanC::ALL,
                        p0: (&raw mut nr).cast(),
                        p1: ptr::null_mut(),
                        p2: ptr::null_mut(),
                        u_out: &mut dc,
                        b_out: ptr::null_mut(),
                        err,
                    },
                ))?;
                if dc == 0 {
                    continue;
                }
                total_gone += u64::from(dc);
                if total_gone > SIFT_SCOPE_DELTA_ROOT_MAX {
                    *inexact = true;
                    return Ok(false);
                }
                let mut drows: SiftScopeRowsC = FromZeros::new_zeroed();
                let mut dmap: *const SiftScopeDictMapC = ptr::null();
                crate::check_status(f2s_pg_entity_op(
                    crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                        sc,
                        op: EntityOp::DeltaRows,
                        a0: 0,
                        a1: rf.global_granule_idx,
                        span: ScopeSpanC::ALL,
                        p0: (&raw mut drows).cast(),
                        p1: (&raw mut dmap).cast(),
                        p2: ptr::null_mut(),
                        u_out: ptr::null_mut(),
                        b_out: ptr::null_mut(),
                        err,
                    },
                ))?;
                drows.dset_filter_meas_p1 = 0;
                for i in 0..(drows.n as usize) {
                    if (!drows.excluded.is_null() && *drows.excluded.add(i) != 0)
                        || (!drows.member_null.is_null() && *drows.member_null.add(i) != 0)
                    {
                        continue;
                    }
                    let Ok(mi) = members.binary_search(&*drows.member.add(i)) else {
                        continue;
                    };
                    fold_member_row(FoldMemberRowArgs {
                        by_month: sp.by_month,
                        is_added: false,
                        w,
                        em_sh,
                        rows: &drows,
                        i,
                        dmap,
                        cut: slot_cut,
                        all_dst: &mut delta.gone_all[mi],
                        months_dst: if sp.by_month {
                            Some(&mut delta.gone_months[mi])
                        } else {
                            None
                        },
                        null_time_flag: None,
                        err,
                    })?;
                }
            }
        }
        if !sv.added.is_null() && nruns > 0 {
            let mut ar = *sv.added_rows.cast::<SiftScopeRowsC>();
            ar.dset_filter_meas_p1 = 0;
            init_delta_vecs(
                &mut delta.added_all,
                &mut delta.added_months,
                nm,
                sp.by_month,
                em_sh,
                err,
            )?;
            if sp.by_month {
                delta.added_null_time.resize(nm, false);
            }
            for ri in 0..(nruns as usize) {
                let r_idx = (*delta.runs_ptr.add(ri)) as usize;
                let f_row = (*sv.added_run_first.add(r_idx)) as usize;
                let e_row = (*sv.added_run_first.add(r_idx + 1)) as usize;
                let Ok(mi) = members.binary_search(&*sv.added_member.add(f_row)) else {
                    continue;
                };
                for i in f_row..e_row {
                    fold_member_row(FoldMemberRowArgs {
                        by_month: sp.by_month,
                        is_added: true,
                        w,
                        em_sh,
                        rows: &ar,
                        i,
                        dmap: ptr::null(),
                        cut: sv.bin_cut,
                        all_dst: &mut delta.added_all[mi],
                        months_dst: if sp.by_month {
                            Some(&mut delta.added_months[mi])
                        } else {
                            None
                        },
                        null_time_flag: if sp.by_month {
                            Some(&mut delta.added_null_time[mi])
                        } else {
                            None
                        },
                        err,
                    })?;
                }
            }
        }
        let qn = CSiftScopeQueryNeeds {
            month: SIFT_SCOPE_NO_MONTH,
            has_need: true,
            need: scope_need(sc),
            ..CSiftScopeQueryNeeds::default()
        };
        let run_res = (|| -> Result<(), SiftStatus> {
            for (mi, &eid) in members.iter().enumerate() {
                if *inexact {
                    break;
                }
                check_interrupts(err)?;
                if !sp.by_month {
                    let mo_lo = if w.ranged {
                        if w.has_lo { w.first } else { i32::MIN }
                    } else {
                        SIFT_SCOPE_NO_MONTH
                    };
                    let mo_hi = if w.ranged {
                        if w.hi_max { i32::MAX } else { w.last }
                    } else {
                        SIFT_SCOPE_NO_MONTH
                    };
                    let mut acc = SiftScopeCubeAccC::default();
                    let gc = if delta.gone_all.is_empty() {
                        ptr::null()
                    } else {
                        &raw const delta.gone_all[mi]
                    };
                    let ac = if delta.added_all.is_empty() {
                        ptr::null()
                    } else {
                        &raw const delta.added_all[mi]
                    };
                    load_member_cube_with_delta(LoadMemberCubeWithDeltaArgs {
                        meta: sv.meta,
                        eid,
                        mo_lo,
                        mo_hi,
                        incl_excl,
                        em_sh,
                        qn: &qn,
                        gone_c: gc,
                        added_c: ac,
                        acc: &mut acc,
                        inexact,
                        err,
                    })?;
                    if *inexact {
                        break;
                    }
                    if acc.row_count > 0 {
                        let emit_res = add_row(&acc, eid, 0, &mut *err);
                        if let Err(s) = emit_res {
                            scube_free(&mut acc);
                            return Err(s);
                        }
                        if sp.member_rollup {
                            if let (Some(ro), Some(hr)) =
                                (rollup_out.as_deref_mut(), has_rollup.as_deref_mut())
                            {
                                if *hr {
                                    if let Err(s) = scube_merge(ro, &acc, err) {
                                        scube_free(&mut acc);
                                        return Err(s);
                                    }
                                } else {
                                    scube_copy(ro, &acc);
                                    *hr = true;
                                }
                            }
                        }
                    }
                    scube_free(&mut acc);
                } else {
                    let mut months = scope_entity_months_vec(&*sv.meta, eid, incl_excl, err)?;
                    if !delta.added_months.is_empty() {
                        let am = &delta.added_months[mi];
                        for ai in 0..(am.n as usize) {
                            months.push((*am.e.add(ai)).month_id);
                        }
                    }
                    let u = sort_dedup_i32(&mut months);
                    months.truncate(u);
                    if !w.ranged && !delta.added_null_time.is_empty() && delta.added_null_time[mi] {
                        *inexact = true;
                        break;
                    }
                    let mut in_months = 0u64;
                    for &mo in &months {
                        if *inexact {
                            break;
                        }
                        if !window_has_month(w, mo) {
                            continue;
                        }
                        if sp.time_type == DATEOID
                            && sp.month_utc
                            && !date_utc_bucket_safe(GRAIN_MONTH, mo, err)?
                        {
                            if !fallback.is_null() {
                                *fallback = c"the months of the summary are those of UTC, not of the session time zone".as_ptr();
                            }
                            *inexact = true;
                            break;
                        }
                        let gm = smonth_find_at(&delta.gone_months, mi, mo);
                        let ac = smonth_find_at(&delta.added_months, mi, mo);
                        let mut acc = SiftScopeCubeAccC::default();
                        load_member_cube_with_delta(LoadMemberCubeWithDeltaArgs {
                            meta: sv.meta,
                            eid,
                            mo_lo: mo,
                            mo_hi: mo,
                            incl_excl,
                            em_sh,
                            qn: &qn,
                            gone_c: gm,
                            added_c: ac,
                            acc: &mut acc,
                            inexact,
                            err,
                        })?;
                        if *inexact {
                            break;
                        }
                        if acc.row_count > 0 {
                            in_months = in_months.wrapping_add(acc.row_count);
                            if let Err(s) = add_row(&acc, eid, mo, &mut *err) {
                                scube_free(&mut acc);
                                return Err(s);
                            }
                        }
                        scube_free(&mut acc);
                    }
                    if !*inexact && !w.ranged {
                        let mut all_c = SiftScopeCubeAccC::default();
                        let has_all = scope_entity_month_cube(
                            crate::scope::exec::run::cube::ScopeEntityMonthCubeArgs {
                                meta: sv.meta,
                                eid,
                                mo_lo: SIFT_SCOPE_NO_MONTH,
                                mo_hi: SIFT_SCOPE_NO_MONTH,
                                include_live: true,
                                include_excl: incl_excl,
                                shape: em_sh,
                                out: &mut all_c,
                                err,
                            },
                        )?;
                        let mut all_rows = if has_all { all_c.row_count } else { 0 };
                        if all_rows > 0 {
                            scube_free(&mut all_c);
                        }
                        if !delta.gone_all.is_empty() {
                            all_rows = all_rows.wrapping_sub(delta.gone_all[mi].row_count);
                        }
                        if !delta.added_all.is_empty() {
                            all_rows = all_rows.wrapping_add(delta.added_all[mi].row_count);
                        }
                        if all_rows != in_months {
                            *inexact = true;
                        }
                    }
                }
            }
            Ok(())
        })();
        if run_res.is_err() || *inexact {
            if let (Some(ro), Some(hr)) = (rollup_out, has_rollup) {
                if *hr {
                    scube_free(ro);
                    *hr = false;
                }
            }
        }
        run_res?;
        Ok(!*inexact)
    }
}
#[derive(Debug)]
pub struct ReadEntCubeArgs<'a0, 'a1, 'a2> {
    pub sc: *mut sift_abi::HostScope,
    pub sp: &'a0 CScopeSpec,
    pub id: i64,
    pub mo_lo: i32,
    pub mo_hi: i32,
    pub span: ScopeSpanC,
    pub cube: &'a1 SiftScopeCubeAccC,
    pub ec: *mut SiftScopeCubeAccC,
    pub err: &'a2 mut SiftErrBuf,
}
pub unsafe fn read_ent_cube(
    ReadEntCubeArgs {
        sc,
        sp,
        id,
        mo_lo,
        mo_hi,
        span,
        cube,
        ec,
        err,
    }: ReadEntCubeArgs<'_, '_, '_>,
) -> Result<(), SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        let mut shape = cube.shape;
        shape.ndsets = 0;
        let got =
            scope_entity_month_cube(crate::scope::exec::run::cube::ScopeEntityMonthCubeArgs {
                meta: sv.meta,
                eid: id,
                mo_lo,
                mo_hi,
                include_live: true,
                include_excl: sp.excl_col == 0,
                shape,
                out: ec,
                err,
            })?;
        if !got {
            scube_init(ec, shape, err)?;
        }
        if !sv.gone.is_null() {
            let mut gone = SiftScopeCubeAccC::default();
            scube_init(&mut gone, (*ec).shape, err)?;
            let st = entity_member_cube(sc, id, span, (&raw mut gone).cast(), err);
            if st != SiftStatus::Ok {
                scube_free(&mut gone);
                return Err(st);
            }
            if gone.row_count > 0 {
                let mut mask_out = 0u32;
                let mut loss: crate::f2::cube::abi::SiftScopeSubLossC = FromZeros::new_zeroed();
                let all_need = ALL_SCOPE_NEED;
                let st = crate::f2::cube::cube::sift_rs_f2a_scube_sub_tracked(
                    ec,
                    &raw const gone,
                    all_need,
                    &mut loss,
                    &mut mask_out,
                    err,
                );
                if st != SiftStatus::Ok {
                    scube_free(&mut gone);
                    return Err(st);
                }
            }
            scube_free(&mut gone);
        }
        if !sv.added.is_null() {
            crate::check_status(f2s_pg_entity_op(
                crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
                    sc,
                    op: EntityOp::MemberCube,
                    a0: id,
                    a1: 1,
                    span,
                    p0: ec.cast(),
                    p1: ptr::null_mut(),
                    p2: ptr::null_mut(),
                    u_out: ptr::null_mut(),
                    b_out: ptr::null_mut(),
                    err,
                },
            ))?;
        }
        Ok(())
    }
}

const ALL_SCOPE_NEED: SiftScopeNeedMaskC = SiftScopeNeedMaskC {
    meas_mask: crate::shared::SiftMeasMaskC { w: [u64::MAX; 2] },
    dim_mask: u32::MAX,
    map_mask: crate::shared::SiftMeasMaskC { w: [u64::MAX; 2] },
    rollup_mask: u16::MAX,
    dset_mask: u8::MAX,
    distinct: true,
    dim_bins: true,
};

#[inline]
unsafe fn entity_member_cube(
    sc: *mut sift_abi::HostScope,
    id: i64,
    span: ScopeSpanC,
    gone: *mut core::ffi::c_void,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        f2s_pg_entity_op(crate::scope::leaf::entity_probe::F2sPgEntityOpArgs {
            sc,
            op: EntityOp::MemberCube,
            a0: id,
            a1: 0,
            span,
            p0: gone,
            p1: ptr::null_mut(),
            p2: ptr::null_mut(),
            u_out: ptr::null_mut(),
            b_out: ptr::null_mut(),
            err,
        })
    }
}
