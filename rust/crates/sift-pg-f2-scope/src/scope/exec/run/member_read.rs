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
unsafe fn fold_member_row(
    by_month: bool,
    is_added: bool,
    w: &ScopeMonthWindowC,
    em_sh: SiftScopeShapeC,
    rows: &SiftScopeRowsC,
    i: usize,
    dmap: *const SiftScopeDictMapC,
    cut: *const [f64; 2],
    all_dst: &mut SiftScopeCubeAccC,
    months_dst: Option<&mut SiftScopeMonthTableC>,
    null_time_flag: Option<&mut bool>,
    err: *mut SiftErrBuf,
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
                        smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut, err)?;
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
                    smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut, err)?;
                }
                scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)?;
            }
        }
        Ok(())
    }
}
unsafe fn load_member_cube_with_delta(
    meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    eid: i64,
    mo_lo: i32,
    mo_hi: i32,
    incl_excl: bool,
    em_sh: SiftScopeShapeC,
    qn: &CSiftScopeQueryNeeds,
    gone_c: *const SiftScopeCubeAccC,
    added_c: *const SiftScopeCubeAccC,
    acc: &mut SiftScopeCubeAccC,
    inexact: &mut bool,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let has = scope_entity_month_cube(meta, eid, mo_lo, mo_hi, true, incl_excl, em_sh, acc)
            .map_err(|e| crate::status_of(err, Err(e)))?;
        if !has {
            scube_init(acc, em_sh, err)?;
        }
        if !gone_c.is_null() && (*gone_c).row_count > 0 {
            let tok = if has {
                match scube_take_out(acc, gone_c, qn).map_err(|e| crate::status_of(err, Err(e))) {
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
        let r =
            scope_l2_find(&*sv.meta, key, &mut rbuf).map_err(|e| crate::status_of(err, Err(e)))?;
        let (mut delta, mut nruns) = (MemberDeltaBuf::default(), 0u32);
        if !sv.added.is_null() {
            crate::check_status(f2s_pg_entity_op(
                sc,
                EntityOp::DeltaRuns,
                key,
                0,
                ScopeSpanC::ALL,
                (&raw mut delta.runs_ptr).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut nruns,
                ptr::null_mut(),
                err,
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
            crate::check_status(crate::status_of(
                err,
                crate::f2::cube::delta::sift_rs_f2a_scope_key_gross_cube(
                    sv.meta,
                    r,
                    (&raw const bq).cast(),
                    &raw mut base_all,
                    &mut got,
                ),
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
        let mut added_members: Vec<i64> = Vec::new();
        if sv.nchanged > 0 {
            let mut ed =
                scope_overlay_classify_checked(sv.meta, r, key, sv.entity, sv.changed, sv.nchanged)
                    .map_err(|e| crate::status_of(err, Err(e)))?;
            if !ed.exact {
                crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
                *inexact = true;
                return Ok(false);
            }
            let rem_sl = crate::guard::opt_slice(ed.removed, ed.nremoved as usize);
            members.retain(|x| rem_sl.binary_search(x).is_err());
            let add_sl = crate::guard::opt_slice(ed.added, ed.nadded as usize);
            members.extend_from_slice(add_sl);
            added_members.extend_from_slice(add_sl);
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
        if sv.any_dirty() && (!r.is_null() || !added_members.is_empty()) {
            let mut dirty_gidxs: Vec<u32> = Vec::new();
            if !added_members.is_empty() && !meta.parts.is_null() {
                let parts = crate::guard::opt_slice(meta.parts, meta.hdr.nparts as usize);
                for pm in parts {
                    let mut dirty = false;
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        EntityOp::PartitionDirty,
                        pm.part_gen as i64,
                        0,
                        ScopeSpanC::ALL,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut dirty,
                        err,
                    ))?;
                    if dirty {
                        for off in 0..pm.ngranules {
                            dirty_gidxs.push(pm.base_granule_idx + off);
                        }
                    }
                }
            } else if !r.is_null() {
                let mut nrefs = 0u32;
                crate::check_status(crate::status_of(
                    err,
                    crate::f2::cube::object::sift_rs_f2a_scope_key_refs(
                        sv.meta,
                        &*r,
                        ptr::null_mut(),
                        &mut nrefs,
                    ),
                ))?;
                let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
                if nrefs > 0 {
                    crate::check_status(crate::status_of(
                        err,
                        crate::f2::cube::object::sift_rs_f2a_scope_key_refs(
                            sv.meta,
                            &*r,
                            refs.as_mut_ptr(),
                            &mut nrefs,
                        ),
                    ))?;
                }
                for rf in &refs[..(nrefs as usize)] {
                    let (mut part_gen, mut pid, mut found_g) = (0u64, 0u32, false);
                    crate::check_status(crate::status_of(
                        err,
                        crate::f2::cube::object::sift_rs_f2a_scope_gidx_part(
                            sv.meta,
                            rf.global_granule_idx,
                            &mut part_gen,
                            &mut pid,
                            &mut found_g,
                        ),
                    ))?;
                    if !found_g {
                        continue;
                    }
                    let mut dirty = false;
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        EntityOp::PartitionDirty,
                        part_gen as i64,
                        0,
                        ScopeSpanC::ALL,
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut dirty,
                        err,
                    ))?;
                    if dirty {
                        dirty_gidxs.push(rf.global_granule_idx);
                    }
                }
            }
            if !dirty_gidxs.is_empty() {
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
                crate::f2::cube::abi::sift_f2a_meta_overlay_info(
                    sv.meta,
                    &mut ov_flags,
                    &mut slot_cut,
                );
                for &gidx in &dirty_gidxs {
                    let (mut nr, mut dc) = (0u32, 0u32);
                    crate::check_status(f2s_pg_entity_op(
                        sc,
                        EntityOp::DeletedMembers,
                        0,
                        gidx,
                        ScopeSpanC::ALL,
                        (&raw mut nr).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        &mut dc,
                        ptr::null_mut(),
                        err,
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
                        sc,
                        EntityOp::DeltaRows,
                        0,
                        gidx,
                        ScopeSpanC::ALL,
                        (&raw mut drows).cast(),
                        (&raw mut dmap).cast(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        ptr::null_mut(),
                        err,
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
                        fold_member_row(
                            sp.by_month,
                            false,
                            w,
                            em_sh,
                            &drows,
                            i,
                            dmap,
                            slot_cut,
                            &mut delta.gone_all[mi],
                            if sp.by_month {
                                Some(&mut delta.gone_months[mi])
                            } else {
                                None
                            },
                            None,
                            err,
                        )?;
                    }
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
                    fold_member_row(
                        sp.by_month,
                        true,
                        w,
                        em_sh,
                        &ar,
                        i,
                        ptr::null(),
                        sv.bin_cut,
                        &mut delta.added_all[mi],
                        if sp.by_month {
                            Some(&mut delta.added_months[mi])
                        } else {
                            None
                        },
                        if sp.by_month {
                            Some(&mut delta.added_null_time[mi])
                        } else {
                            None
                        },
                        err,
                    )?;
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
                    load_member_cube_with_delta(
                        sv.meta, eid, mo_lo, mo_hi, incl_excl, em_sh, &qn, gc, ac, &mut acc,
                        inexact, err,
                    )?;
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
                        load_member_cube_with_delta(
                            sv.meta, eid, mo, mo, incl_excl, em_sh, &qn, gm, ac, &mut acc, inexact,
                            err,
                        )?;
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
                            sv.meta,
                            eid,
                            SIFT_SCOPE_NO_MONTH,
                            SIFT_SCOPE_NO_MONTH,
                            true,
                            incl_excl,
                            em_sh,
                            &mut all_c,
                        )
                        .map_err(|e| crate::status_of(err, Err(e)))?;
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
#[inline]
fn scube_dims_overflowed(c: &SiftScopeCubeAccC) -> bool {
    for d in 0..usize::from(c.shape.ndims) {
        if c.dim[d].overflow {
            return true;
        }
    }
    for r in 0..usize::from(c.shape.nrollups) {
        if c.rollup[r].overflow {
            return true;
        }
    }
    false
}
pub unsafe fn read_ent_cube(
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    span: ScopeSpanC,
    cube: &SiftScopeCubeAccC,
    ec: *mut SiftScopeCubeAccC,
    inexact: &mut bool,
    err: &mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    unsafe {
        let sv = scope_view(sc);
        let mut shape = cube.shape;
        shape.ndsets = 0;
        let got =
            scope_entity_month_cube(sv.meta, id, mo_lo, mo_hi, true, sp.excl_col == 0, shape, ec)
                .map_err(|e| crate::status_of(err, Err(e)))?;
        if !got {
            scube_init(ec, shape, err)?;
        }
        if !sv.gone.is_null() {
            let mut gone = SiftScopeCubeAccC::default();
            scube_init(&mut gone, (*ec).shape, err)?;
            let st = crate::status_of(
                err,
                entity_member_cube(sc, id, span, (&raw mut gone).cast()),
            );
            if st != SiftStatus::Ok {
                scube_free(&mut gone);
                return Err(st);
            }
            if gone.row_count > 0 {
                if (*ec).row_count < gone.row_count {
                    scube_free(&mut gone);
                    *inexact = true;
                    return Ok(());
                }
                let mut mask_out = 0u32;
                let mut loss: crate::f2::cube::abi::SiftScopeSubLossC = FromZeros::new_zeroed();
                let all_need = ALL_SCOPE_NEED;
                let st = crate::status_of(
                    err,
                    crate::f2::cube::cube::sift_rs_f2a_scube_sub_tracked(
                        ec,
                        &raw const gone,
                        all_need,
                        &mut loss,
                        &mut mask_out,
                    ),
                );
                if st != SiftStatus::Ok {
                    scube_free(&mut gone);
                    return Err(st);
                }
                if (mask_out & crate::f2::cube::abi::SIFT_SUB_DSETS) != 0
                    || loss.dsets != 0
                    || scube_dims_overflowed(&*ec)
                {
                    scube_free(&mut gone);
                    *inexact = true;
                    return Ok(());
                }
            }
            scube_free(&mut gone);
        }
        if !sv.added.is_null() {
            crate::check_status(crate::status_of(
                err,
                entity_member_cube_op(sc, id, 1, span, ec.cast()),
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
unsafe fn entity_member_cube_op(
    sc: *mut sift_abi::HostScope,
    id: i64,
    a1: u32,
    span: ScopeSpanC,
    p0: *mut core::ffi::c_void,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        f2s_pg_entity_op(
            sc,
            EntityOp::MemberCube,
            id,
            a1,
            span,
            p0.cast(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            ptr::null_mut(),
            err,
        )
    })
}

#[inline]
unsafe fn entity_member_cube(
    sc: *mut sift_abi::HostScope,
    id: i64,
    span: ScopeSpanC,
    gone: *mut core::ffi::c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe { entity_member_cube_op(sc, id, 0, span, gone) }
}
