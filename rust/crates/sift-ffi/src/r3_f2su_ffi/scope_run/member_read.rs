//! Entity-member summary execution (`read_member`, `read_ent_cube`)
//! split from `time_member.rs` (<= 1000 LOC, zero clones via `MemberDeltaBuf`).

use core::ffi::{c_char, c_void};
use core::ptr;

use sift_abi::pg::DATEOID;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_f2_agg::scope::exec::{GRAIN_MONTH, sort_dedup_i64};
use sift_f2_agg::scope::exec_ext::{
    ScopeSpanC, sort_dedup_i32, whole_month_range, window_has_month,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_NO_MONTH, scope_month_of};

use crate::agg_plan_ffi::scope_abi::CScopeSpec;
use crate::f2_storage::cube::{SiftScopeCubeAccC, SiftScopeShapeC};
use crate::f2a_cube_ffi::abi::{
    SiftScopeDictMapC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMonthTableC,
    SiftScopeNeedMaskC, SiftScopeRowsC,
};
use crate::f2b_scope_ffi::delta_serve::CSiftScopeQueryNeeds;
use crate::r3_f2su_ffi::check_interrupts;

use super::abi::{SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH};
use super::core_bridge::date_utc_bucket_safe;
use super::pg_leaf::{
    f2s_pg_entity_op, pg_pfree, scope_entity_month_cube, scope_entity_months_vec, scope_l2_find,
    scope_need, scope_overlay_classify_checked, scope_view, scube_add_row_checked, scube_copy,
    scube_dset_ids, scube_free, scube_init, scube_merge, scube_take_out, smonth_add_row,
};

#[inline]
unsafe fn row_in_window(w: &ScopeMonthWindowC, r: &SiftScopeRowsC, i: usize) -> bool {
    !w.ranged
        || (!r.time.is_null()
            && (r.time_null.is_null() || unsafe { *r.time_null.add(i) == 0 })
            && window_has_month(w, scope_month_of(unsafe { *r.time.add(i) })))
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
        for c in &mut self.gone_all {
            unsafe { scube_free(c) };
        }
        for mt in &mut self.gone_months {
            unsafe {
                crate::f2a_cube_ffi::cube::sift_smonth_free(
                    (mt as *mut SiftScopeMonthTableC).cast(),
                )
            };
        }
        for c in &mut self.added_all {
            unsafe { scube_free(c) };
        }
        for mt in &mut self.added_months {
            unsafe {
                crate::f2a_cube_ffi::cube::sift_smonth_free(
                    (mt as *mut SiftScopeMonthTableC).cast(),
                )
            };
        }
        if !self.runs_ptr.is_null() {
            unsafe { pg_pfree(self.runs_ptr.cast()) };
            self.runs_ptr = ptr::null_mut();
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
    all_v.resize(nm, unsafe { core::mem::zeroed() });
    for c in all_v.iter_mut() {
        unsafe { scube_init(c, sh, err)? };
    }
    if by_month {
        months_v.resize(nm, unsafe { core::mem::zeroed() });
        for mt in months_v.iter_mut() {
            unsafe {
                crate::f2a_cube_ffi::cube::sift_smonth_init(
                    (mt as *mut SiftScopeMonthTableC).cast(),
                )
            };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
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
    if !by_month {
        if unsafe { row_in_window(w, rows, i) } {
            unsafe { scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)? };
        }
        return Ok(());
    }
    let has_time = !rows.time.is_null()
        && (rows.time_null.is_null() || unsafe { *rows.time_null.add(i) == 0 });
    if !is_added {
        unsafe { scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)? };
        if has_time {
            let mo = scope_month_of(unsafe { *rows.time.add(i) });
            if window_has_month(w, mo) {
                if let Some(mt) = months_dst {
                    unsafe { smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut, err)? };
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
        let mo = scope_month_of(unsafe { *rows.time.add(i) });
        if window_has_month(w, mo) {
            if let Some(mt) = months_dst {
                unsafe { smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut, err)? };
            }
            unsafe { scube_add_row_checked(all_dst, rows, i as u32, dmap, cut, err)? };
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
unsafe fn load_member_cube_with_delta(
    meta: *const crate::f2a_cube_ffi::abi::SiftScopeMetaC,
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
    let has = unsafe {
        scope_entity_month_cube(meta, eid, mo_lo, mo_hi, true, incl_excl, em_sh, acc, err)?
    };
    if !has {
        unsafe { scube_init(acc, em_sh, err)? };
    }
    if !gone_c.is_null() && unsafe { (*gone_c).row_count > 0 } {
        let tok = if has {
            match unsafe { scube_take_out(acc, gone_c, qn, err) } {
                Ok(t) => t,
                Err(s) => {
                    unsafe { scube_free(acc) };
                    return Err(s);
                }
            }
        } else {
            false
        };
        if !tok {
            unsafe { scube_free(acc) };
            *inexact = true;
            return Ok(());
        }
    }
    if !added_c.is_null() && unsafe { (*added_c).row_count > 0 } {
        if let Err(s) = unsafe { scube_merge(acc, added_c, err) } {
            unsafe { scube_free(acc) };
            return Err(s);
        }
    }
    Ok(())
}

#[inline]
unsafe fn smonth_find_at(
    tables: &[SiftScopeMonthTableC],
    mi: usize,
    mo: i32,
) -> *const SiftScopeCubeAccC {
    if tables.is_empty() {
        ptr::null()
    } else {
        unsafe { crate::f2a_cube_ffi::cube::sift_smonth_find((&raw const tables[mi]).cast(), mo) }
            .cast::<SiftScopeCubeAccC>()
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe fn read_member<F>(
    sc: *mut c_void,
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
    F: FnMut(&SiftScopeCubeAccC, i64, i32, *mut SiftErrBuf) -> Result<(), SiftStatus>,
{
    if let Some(hr) = has_rollup.as_deref_mut() {
        *hr = false;
    }
    if w.empty {
        return Ok(true);
    }
    let sv = unsafe { scope_view(sc) };
    let meta = unsafe { &*sv.meta };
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
    let mut rbuf: SiftScopeL2RootC = unsafe { core::mem::zeroed() };
    let r = unsafe { scope_l2_find(sv.meta, key, &mut rbuf, err)? };
    let mut delta = MemberDeltaBuf::default();
    let mut nruns = 0u32;
    if !sv.added.is_null() {
        let st = unsafe {
            f2s_pg_entity_op(
                sc,
                6,
                key,
                0,
                ScopeSpanC::ALL,
                (&raw mut delta.runs_ptr).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut nruns,
                ptr::null_mut(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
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
        let mut base_all: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        let mut got = false;
        let st = unsafe {
            crate::f2a_cube_ffi::delta::sift_rs_f2a_scope_key_gross_cube(
                sv.meta,
                r,
                (&raw const bq).cast(),
                (&raw mut base_all).cast(),
                &mut got,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        if got {
            if base_all.shape.ndsets == 0
                || (!base_all.dset[0].is_null() && unsafe { (*base_all.dset[0]).overflow })
            {
                unsafe { scube_free(&mut base_all) };
                *inexact = true;
                return Ok(false);
            }
            let mut nb = 0u32;
            let ids = unsafe { scube_dset_ids(&base_all, 0, &mut nb) };
            members.extend_from_slice(unsafe { crate::guard::opt_slice(ids, nb as usize) });
            unsafe { scube_free(&mut base_all) };
        }
    }
    if sv.nchanged > 0 {
        let mut ed = unsafe {
            scope_overlay_classify_checked(
                sv.meta,
                r,
                key,
                sv.entity,
                sv.changed,
                sv.nchanged,
                err,
            )?
        };
        if !ed.exact {
            unsafe { crate::f2a_cube_ffi::overlay::sift_scope_edit_free(&mut ed) };
            *inexact = true;
            return Ok(false);
        }
        let rem_sl = unsafe { crate::guard::opt_slice(ed.removed, ed.nremoved as usize) };
        members.retain(|x| rem_sl.binary_search(x).is_err());
        let add_sl = unsafe { crate::guard::opt_slice(ed.added, ed.nadded as usize) };
        members.extend_from_slice(add_sl);
        unsafe { crate::f2a_cube_ffi::overlay::sift_scope_edit_free(&mut ed) };
    }
    if !sv.added.is_null() && nruns > 0 {
        for ri in 0..(nruns as usize) {
            let r_idx = unsafe { *delta.runs_ptr.add(ri) } as usize;
            let first_row = unsafe { *sv.added_run_first.add(r_idx) } as usize;
            members.push(unsafe { *sv.added_member.add(first_row) });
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
        let st = unsafe {
            crate::f2a_cube_ffi::object::sift_rs_f2a_scope_key_refs(
                sv.meta,
                r,
                ptr::null_mut(),
                &mut nrefs,
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
        let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
        if nrefs > 0 {
            let st = unsafe {
                crate::f2a_cube_ffi::object::sift_rs_f2a_scope_key_refs(
                    sv.meta,
                    r,
                    refs.as_mut_ptr(),
                    &mut nrefs,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
        }
        unsafe {
            init_delta_vecs(
                &mut delta.gone_all,
                &mut delta.gone_months,
                nm,
                sp.by_month,
                em_sh,
                err,
            )?;
        }
        let mut total_gone = 0u64;
        let mut ov_flags = 0u32;
        let mut slot_cut: *const [f64; 2] = ptr::null();
        unsafe {
            crate::f2a_cube_ffi::abi::sift_f2a_meta_overlay_info(
                sv.meta.cast(),
                &mut ov_flags,
                &mut slot_cut,
            );
        }
        for rf in &refs[..(nrefs as usize)] {
            let (mut part_gen, mut pid, mut found_g) = (0u64, 0u32, false);
            let st = unsafe {
                crate::f2a_cube_ffi::object::sift_rs_f2a_scope_gidx_part(
                    sv.meta,
                    rf.global_granule_idx,
                    &mut part_gen,
                    &mut pid,
                    &mut found_g,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !found_g {
                continue;
            }
            let mut dirty = false;
            let st = unsafe {
                f2s_pg_entity_op(
                    sc,
                    3,
                    part_gen as i64,
                    0,
                    ScopeSpanC::ALL,
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut dirty,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if !dirty {
                continue;
            }
            let (mut nr, mut dc) = (0u32, 0u32);
            let st = unsafe {
                f2s_pg_entity_op(
                    sc,
                    4,
                    0,
                    rf.global_granule_idx,
                    ScopeSpanC::ALL,
                    (&raw mut nr).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    &mut dc,
                    ptr::null_mut(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            if dc == 0 {
                continue;
            }
            total_gone += u64::from(dc);
            if total_gone > SIFT_SCOPE_DELTA_ROOT_MAX {
                *inexact = true;
                return Ok(false);
            }
            let mut drows: SiftScopeRowsC = unsafe { core::mem::zeroed() };
            let mut dmap: *const SiftScopeDictMapC = ptr::null();
            let st = unsafe {
                f2s_pg_entity_op(
                    sc,
                    5,
                    0,
                    rf.global_granule_idx,
                    ScopeSpanC::ALL,
                    (&raw mut drows).cast(),
                    (&raw mut dmap).cast(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    err,
                )
            };
            if st != SiftStatus::Ok {
                return Err(st);
            }
            drows.dset_filter_meas_p1 = 0;
            for i in 0..(drows.n as usize) {
                if (!drows.excluded.is_null() && unsafe { *drows.excluded.add(i) != 0 })
                    || (!drows.member_null.is_null() && unsafe { *drows.member_null.add(i) != 0 })
                {
                    continue;
                }
                let Ok(mi) = members.binary_search(&unsafe { *drows.member.add(i) }) else {
                    continue;
                };
                unsafe {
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
        let mut ar = unsafe { *sv.added_rows.cast::<SiftScopeRowsC>() };
        ar.dset_filter_meas_p1 = 0;
        unsafe {
            init_delta_vecs(
                &mut delta.added_all,
                &mut delta.added_months,
                nm,
                sp.by_month,
                em_sh,
                err,
            )?;
        }
        if sp.by_month {
            delta.added_null_time.resize(nm, false);
        }
        for ri in 0..(nruns as usize) {
            let r_idx = unsafe { *delta.runs_ptr.add(ri) } as usize;
            let f_row = unsafe { *sv.added_run_first.add(r_idx) } as usize;
            let e_row = unsafe { *sv.added_run_first.add(r_idx + 1) } as usize;
            let Ok(mi) = members.binary_search(&unsafe { *sv.added_member.add(f_row) }) else {
                continue;
            };
            for i in f_row..e_row {
                unsafe {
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
    }

    let qn = CSiftScopeQueryNeeds {
        month: SIFT_SCOPE_NO_MONTH,
        has_need: true,
        need: unsafe { scope_need(sc) },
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
                let mut acc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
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
                unsafe {
                    load_member_cube_with_delta(
                        sv.meta, eid, mo_lo, mo_hi, incl_excl, em_sh, &qn, gc, ac, &mut acc,
                        inexact, err,
                    )?;
                }
                if *inexact {
                    break;
                }
                if acc.row_count > 0 {
                    let emit_res = add_row(&acc, eid, 0, err);
                    if let Err(s) = emit_res {
                        unsafe { scube_free(&mut acc) };
                        return Err(s);
                    }
                    if sp.member_rollup {
                        if let (Some(ro), Some(hr)) =
                            (rollup_out.as_deref_mut(), has_rollup.as_deref_mut())
                        {
                            if *hr {
                                if let Err(s) = unsafe { scube_merge(ro, &acc, err) } {
                                    unsafe { scube_free(&mut acc) };
                                    return Err(s);
                                }
                            } else {
                                unsafe { scube_copy(ro, &acc) };
                                *hr = true;
                            }
                        }
                    }
                }
                unsafe { scube_free(&mut acc) };
            } else {
                let mut months = unsafe { scope_entity_months_vec(sv.meta, eid, incl_excl, err)? };
                if !delta.added_months.is_empty() {
                    let am = &delta.added_months[mi];
                    for ai in 0..(am.n as usize) {
                        months.push(unsafe { (*am.e.add(ai)).month_id });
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
                        && !unsafe { date_utc_bucket_safe(GRAIN_MONTH, mo, err)? }
                    {
                        if !fallback.is_null() {
                            unsafe {
                                *fallback = c"the months of the summary are those of UTC, not of the session time zone".as_ptr();
                            }
                        }
                        *inexact = true;
                        break;
                    }
                    let gm = unsafe { smonth_find_at(&delta.gone_months, mi, mo) };
                    let ac = unsafe { smonth_find_at(&delta.added_months, mi, mo) };
                    let mut acc: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
                    unsafe {
                        load_member_cube_with_delta(
                            sv.meta, eid, mo, mo, incl_excl, em_sh, &qn, gm, ac, &mut acc, inexact,
                            err,
                        )?;
                    }
                    if *inexact {
                        break;
                    }
                    if acc.row_count > 0 {
                        in_months = in_months.wrapping_add(acc.row_count);
                        if let Err(s) = add_row(&acc, eid, mo, err) {
                            unsafe { scube_free(&mut acc) };
                            return Err(s);
                        }
                    }
                    unsafe { scube_free(&mut acc) };
                }
                if !*inexact && !w.ranged {
                    let mut all_c: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
                    let has_all = unsafe {
                        scope_entity_month_cube(
                            sv.meta,
                            eid,
                            SIFT_SCOPE_NO_MONTH,
                            SIFT_SCOPE_NO_MONTH,
                            true,
                            incl_excl,
                            em_sh,
                            &mut all_c,
                            err,
                        )?
                    };
                    let mut all_rows = if has_all { all_c.row_count } else { 0 };
                    if all_rows > 0 {
                        unsafe { scube_free(&mut all_c) };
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
                unsafe { scube_free(ro) };
                *hr = false;
            }
        }
    }
    run_res?;
    Ok(!*inexact)
}

/// Pure Rust replacement of `sift_f2_scope_read_ent_cube`.
#[allow(clippy::too_many_arguments)]
pub unsafe fn read_ent_cube(
    sc: *mut c_void,
    sp: &CScopeSpec,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    span: ScopeSpanC,
    cube: &SiftScopeCubeAccC,
    ec: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    let sv = unsafe { scope_view(sc) };
    let mut shape = cube.shape;
    shape.ndsets = 0;
    let got = unsafe {
        scope_entity_month_cube(
            sv.meta,
            id,
            mo_lo,
            mo_hi,
            true,
            sp.excl_col == 0,
            shape,
            ec,
            err,
        )?
    };
    if !got {
        unsafe { scube_init(ec, shape, err)? };
    }
    if !sv.gone.is_null() {
        let mut gone: SiftScopeCubeAccC = unsafe { core::mem::zeroed() };
        unsafe { scube_init(&mut gone, (*ec).shape, err)? };
        let st = unsafe {
            f2s_pg_entity_op(
                sc,
                7,
                id,
                0,
                span,
                (&raw mut gone).cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            unsafe { scube_free(&mut gone) };
            return Err(st);
        }
        if gone.row_count > 0 {
            let mut mask_out = 0u32;
            let mut loss: crate::f2a_cube_ffi::abi::SiftScopeSubLossC =
                unsafe { core::mem::zeroed() };
            let all_need = SiftScopeNeedMaskC {
                meas_mask: crate::f2_storage::cube::SiftMeasMaskC { w: [u64::MAX; 2] },
                dim_mask: u32::MAX,
                map_mask: crate::f2_storage::cube::SiftMeasMaskC { w: [u64::MAX; 2] },
                rollup_mask: u16::MAX,
                dset_mask: u8::MAX,
                distinct: true,
                dim_bins: true,
            };
            let st = unsafe {
                crate::f2a_cube_ffi::cube::sift_rs_f2a_scube_sub_tracked(
                    ec.cast(),
                    (&raw const gone).cast(),
                    all_need,
                    &mut loss,
                    &mut mask_out,
                    err,
                )
            };
            if st != SiftStatus::Ok {
                unsafe { scube_free(&mut gone) };
                return Err(st);
            }
        }
        unsafe { scube_free(&mut gone) };
    }
    if !sv.added.is_null() {
        let st = unsafe {
            f2s_pg_entity_op(
                sc,
                7,
                id,
                1,
                span,
                ec.cast(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                err,
            )
        };
        if st != SiftStatus::Ok {
            return Err(st);
        }
    }
    Ok(())
}
