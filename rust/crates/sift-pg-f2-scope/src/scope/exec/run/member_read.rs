use super::abi::{
    SIFT_SCOPE_DELTA_ROOT_MAX, SIFT_SCOPE_MEMBERS_BATCH, SIFT_SMETA_DUAL_EXCL, SIFT_SMETA_ENTITY_MONTH,
    ScopeViewBorrowed,
};
use crate::f2::cube::abi::{
    SiftScopeDictMapC, SiftScopeGranRefC, SiftScopeL2RootC, SiftScopeMonthTableC, SiftScopeNeedMaskC, SiftScopeRowsC,
};
use crate::f2::scope::common::check_interrupts_rs;
use crate::f2::scope::exec::map_each::{EmCubeReader, fetch_edge_cubes, fetch_scope_live_members, to_cube_need};
use crate::f2::scope::store::delta::serve::CSiftScopeQueryNeeds;
use crate::scope::exec::run::core::date_utc_bucket_safe;
use crate::scope::exec::run::pg::{
    EntityOp, f2s_pg_entity_op, pg_pfree, scope_entity_month_cube, scope_entity_months_vec, scope_l2_find, scope_need,
    scope_overlay_classify_checked, scube_add_row_checked, scube_copy, scube_dset_ids, scube_free, scube_init,
    scube_merge, scube_take_out, smonth_add_row,
};
use crate::shared::{CScopeSpec, SiftScopeCubeAccC, SiftScopeShapeC};
use core::ffi::c_char;
use core::ptr;
use sift_abi::pg::DATEOID;
use sift_f2_agg::scope::exec::{GRAIN_MONTH, sort_dedup_i64};
use sift_f2_agg::scope::exec_ext::{
    DistWindowPartsC, ScopeSpanC, dist_window_split, sort_dedup_i32, whole_month_range, window_has_month,
};
use sift_f2_agg::two_scope::ScopeMonthWindowC;
use sift_f2_cube::shape::{SIFT_SCOPE_NO_MONTH, scope_month_end, scope_month_first, scope_month_of};
use sift_host::SiftError;
use sift_pg_base::zero::FromZeros;

#[inline]
fn row_in_window(w: &ScopeMonthWindowC, r: &SiftScopeRowsC, i: usize) -> bool {
    unsafe {
        !w.ranged
            || (!r.time.is_null()
                && (r.time_null.is_null() || *r.time_null.add(i) == 0)
                && window_has_month(w, scope_month_of(*r.time.add(i))))
    }
}

struct OwnedCube(SiftScopeCubeAccC);
impl Default for OwnedCube {
    fn default() -> Self {
        Self(SiftScopeCubeAccC::default())
    }
}
impl Drop for OwnedCube {
    fn drop(&mut self) {
        unsafe { scube_free(&mut self.0) };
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
            for (cubes, months) in
                [(&mut self.gone_all, &mut self.gone_months), (&mut self.added_all, &mut self.added_months)]
            {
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
) -> Result<(), SiftError> {
    unsafe {
        all_v.resize(nm, FromZeros::new_zeroed());
        for c in all_v.iter_mut() {
            scube_init(c, sh)?;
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
) -> Result<(), SiftError> {
    unsafe {
        if !by_month {
            if row_in_window(w, rows, i) {
                scube_add_row_checked(all_dst, rows, i as u32, dmap, cut)?;
            }
            return Ok(());
        }
        let has_time = !rows.time.is_null() && (rows.time_null.is_null() || *rows.time_null.add(i) == 0);
        if !is_added {
            scube_add_row_checked(all_dst, rows, i as u32, dmap, cut)?;
            if has_time {
                let mo = scope_month_of(*rows.time.add(i));
                if window_has_month(w, mo) {
                    if let Some(mt) = months_dst {
                        smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut)?;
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
                    smonth_add_row(mt, mo, em_sh, rows, i as u32, dmap, cut)?;
                }
                scube_add_row_checked(all_dst, rows, i as u32, dmap, cut)?;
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
) -> Result<(), SiftError> {
    unsafe {
        let has = scope_entity_month_cube(meta, eid, mo_lo, mo_hi, true, incl_excl, em_sh, acc)?;
        if !has {
            scube_init(acc, em_sh)?;
        }
        if !gone_c.is_null() && (*gone_c).row_count > 0 {
            let tok = if has {
                match scube_take_out(acc, gone_c, qn) {
                    Ok(t) => t,
                    Err(e) => {
                        scube_free(acc);
                        return Err(e);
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
            if let Err(e) = scube_merge(acc, added_c) {
                scube_free(acc);
                return Err(e);
            }
        }
        Ok(())
    }
}

unsafe fn partition_is_dirty(sc: *mut sift_abi::HostScope, part_gen: u64) -> Result<bool, SiftError> {
    let mut dirty = false;
    crate::call_host_ptr(|err| unsafe {
        f2s_pg_entity_op(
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
        )
    })?;
    Ok(dirty)
}

unsafe fn check_month_utc_safe(
    sp: &CScopeSpec,
    mo: i32,
    fallback: *mut *const c_char,
    inexact: &mut bool,
) -> Result<bool, SiftError> {
    if sp.time_type == DATEOID && sp.month_utc && !unsafe { date_utc_bucket_safe(GRAIN_MONTH, mo) }? {
        if !fallback.is_null() {
            unsafe {
                *fallback = c"the months of the summary are those of UTC, not of the session time zone".as_ptr();
            }
        }
        *inexact = true;
        return Ok(false);
    }
    Ok(true)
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
    filter_members: Option<&[i64]>,
    mut rollup_out: Option<&mut SiftScopeCubeAccC>,
    mut has_rollup: Option<&mut bool>,
    keys_read: &mut u64,
    inexact: &mut bool,
    fallback: *mut *const c_char,
    add_row: &mut F,
) -> Result<bool, SiftError>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32) -> Result<(), SiftError>,
{
    unsafe {
        if let Some(hr) = has_rollup.as_deref_mut() {
            *hr = false;
        }
        if w.empty {
            return Ok(true);
        }
        let sv = ScopeViewBorrowed::from_scope(sc);
        let Some(meta) = sv.meta else {
            *inexact = true;
            return Ok(false);
        };
        let has_em = (meta.hdr.flags & SIFT_SMETA_ENTITY_MONTH) != 0 && meta.entity_month.len > 0;
        let is_whole = whole_month_range(w);
        let mut dp_partial = if !is_whole { dist_window_split(false, Some(w), 0, 0) } else { None };
        let can_edge = !has_em
            && !sp.by_month
            && w.ranged
            && w.has_lo
            && !w.hi_max
            && !sv.any_dirty()
            && !sv.has_added()
            && sv.has_members_cubes();
        if can_edge && (is_whole || dp_partial.as_ref().is_some_and(|dp| dp.has_whole)) {
            let e0 = ScopeSpanC { all: false, hi_open: false, lo: w.lo, hi: w.hi };
            dp_partial = Some(DistWindowPartsC {
                has_whole: false,
                whole_lo: 0,
                whole_hi: -1,
                nedges: 1,
                edges: [e0, ScopeSpanC::default()],
            });
        }
        let need_em = (is_whole && dp_partial.is_none()) || dp_partial.as_ref().is_some_and(|dp| dp.has_whole);
        if !sp.key_given
            || sp.key_array
            || sv.need_summary_excl()
            || (need_em && !has_em)
            || (sp.by_month && grain != GRAIN_MONTH)
            || (dp_partial.is_some() && (sv.any_dirty() || sv.has_added() || !sv.has_members_cubes()))
            || (!is_whole && dp_partial.is_none())
        {
            *inexact = true;
            return Ok(false);
        }
        *keys_read = keys_read.wrapping_add(1);
        if filter_members.is_some_and(|a| a.is_empty()) {
            return Ok(true);
        }
        let ps = sv.parts_shape();
        let em_sh = SiftScopeShapeC {
            nmeas: ps.nmeas,
            ndims: ps.ndims,
            float_meas: ps.float_meas,
            bin_meas: ps.bin_meas,
            nrollups: ps.nrollups,
            minmax: ps.minmax,
            rollup: ps.rollup,
            ..SiftScopeShapeC::default()
        };
        let mut rbuf = SiftScopeL2RootC::default();
        let r = scope_l2_find(meta, key, &mut rbuf)?;
        let (mut delta, mut nruns) = (MemberDeltaBuf::default(), 0u32);
        if sv.has_added() {
            crate::call_host_ptr(|err| {
                f2s_pg_entity_op(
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
                )
            })?;
        }
        let incl_excl = sp.excl_col == 0;
        let mut members: Vec<i64> = Vec::new();
        let mut used_live_members = false;
        if !r.is_null() {
            let bq = CSiftScopeQueryNeeds {
                month: SIFT_SCOPE_NO_MONTH,
                distinct: true,
                unfiltered_excl: incl_excl && (meta.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0,
                ..CSiftScopeQueryNeeds::default()
            };
            let (mut base_all, mut got) = (OwnedCube::default(), false);
            crate::f2::cube::delta::sift_rs_f2a_scope_key_gross_cube(
                sv.meta_ptr(),
                r,
                (&raw const bq).cast(),
                &raw mut base_all.0,
                &mut got,
            )?;
            if got {
                if base_all.0.shape.ndsets == 0 || (!base_all.0.dset[0].is_null() && (*base_all.0.dset[0]).overflow) {
                    let Some(live) = fetch_scope_live_members(sc, sp, key, ptr::null_mut())? else {
                        *inexact = true;
                        return Ok(false);
                    };
                    members = live;
                    used_live_members = true;
                } else {
                    let mut nb = 0u32;
                    let ids = scube_dset_ids(&base_all.0, 0, &mut nb);
                    members.extend_from_slice(crate::guard::opt_slice(ids, nb as usize));
                }
            }
        }
        let mut added_members: Vec<i64> = Vec::new();
        let changed = sv.changed();
        if !changed.is_empty() && (!used_live_members || sv.any_dirty()) {
            let mut ed = scope_overlay_classify_checked(
                sv.meta_ptr(),
                r,
                key,
                sv.raw().entity,
                changed.as_ptr(),
                changed.len() as u32,
            )?;
            if !ed.exact {
                crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
                *inexact = true;
                return Ok(false);
            }
            let add_sl = crate::guard::opt_slice(ed.added, ed.nadded as usize);
            if !used_live_members {
                let rem_sl = crate::guard::opt_slice(ed.removed, ed.nremoved as usize);
                members.retain(|x| rem_sl.binary_search(x).is_err());
                members.extend_from_slice(add_sl);
            }
            added_members.extend_from_slice(add_sl);
            crate::f2::cube::overlay::sift_scope_edit_free(&mut ed);
        }
        if !used_live_members && sv.has_added() && nruns > 0 {
            let raw_sv = sv.raw();
            for ri in 0..(nruns as usize) {
                let r_idx = (*delta.runs_ptr.add(ri)) as usize;
                let first_row = (*raw_sv.added_run_first.add(r_idx)) as usize;
                members.push(*raw_sv.added_member.add(first_row));
            }
        }
        let u = sort_dedup_i64(&mut members);
        members.truncate(u);
        if let Some(allowed) = filter_members {
            members.retain(|x| allowed.binary_search(x).is_ok());
            added_members.retain(|x| allowed.binary_search(x).is_ok());
        }
        if members.is_empty() {
            return Ok(true);
        }
        let nm = members.len();
        if sv.any_dirty() && (!r.is_null() || !added_members.is_empty()) {
            let mut dirty_gidxs: Vec<u32> = Vec::new();
            let parts = sv.parts();
            if !added_members.is_empty() && !parts.is_empty() {
                for pm in parts {
                    if partition_is_dirty(sc, pm.part_gen)? {
                        for off in 0..pm.ngranules {
                            dirty_gidxs.push(pm.base_granule_idx + off);
                        }
                    }
                }
            } else if !r.is_null() {
                let mut nrefs = 0u32;
                crate::f2::cube::object::sift_rs_f2a_scope_key_refs(sv.meta_ptr(), &*r, ptr::null_mut(), &mut nrefs)?;
                let mut refs = vec![SiftScopeGranRefC::default(); nrefs.max(1) as usize];
                if nrefs > 0 {
                    crate::f2::cube::object::sift_rs_f2a_scope_key_refs(
                        sv.meta_ptr(),
                        &*r,
                        refs.as_mut_ptr(),
                        &mut nrefs,
                    )?;
                }
                for rf in &refs[..(nrefs as usize)] {
                    let (mut part_gen, mut pid, mut found_g) = (0u64, 0u32, false);
                    crate::f2::cube::object::sift_rs_f2a_scope_gidx_part(
                        sv.meta_ptr(),
                        rf.global_granule_idx,
                        &mut part_gen,
                        &mut pid,
                        &mut found_g,
                    )?;
                    if found_g && partition_is_dirty(sc, part_gen)? {
                        dirty_gidxs.push(rf.global_granule_idx);
                    }
                }
            }
            if !dirty_gidxs.is_empty() {
                init_delta_vecs(&mut delta.gone_all, &mut delta.gone_months, nm, sp.by_month, em_sh)?;
                let (mut total_gone, mut ov_flags) = (0u64, 0u32);
                let mut slot_cut: *const [f64; 2] = ptr::null();
                crate::f2::cube::abi::sift_f2a_meta_overlay_info(sv.meta_ptr(), &mut ov_flags, &mut slot_cut);
                for &gidx in &dirty_gidxs {
                    let (mut nr, mut dc) = (0u32, 0u32);
                    crate::call_host_ptr(|err| {
                        f2s_pg_entity_op(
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
                        )
                    })?;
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
                    crate::call_host_ptr(|err| {
                        f2s_pg_entity_op(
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
                        )
                    })?;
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
                            if sp.by_month { Some(&mut delta.gone_months[mi]) } else { None },
                            None,
                        )?;
                    }
                }
            }
        }
        if let Some(&added_rows) = sv.added_rows
            && sv.has_added()
            && nruns > 0
        {
            let mut ar = added_rows;
            ar.dset_filter_meas_p1 = 0;
            init_delta_vecs(&mut delta.added_all, &mut delta.added_months, nm, sp.by_month, em_sh)?;
            if sp.by_month {
                delta.added_null_time.resize(nm, false);
            }
            let raw_sv = sv.raw();
            for ri in 0..(nruns as usize) {
                let r_idx = (*delta.runs_ptr.add(ri)) as usize;
                let f_row = (*raw_sv.added_run_first.add(r_idx)) as usize;
                let e_row = (*raw_sv.added_run_first.add(r_idx + 1)) as usize;
                let Ok(mi) = members.binary_search(&*raw_sv.added_member.add(f_row)) else {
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
                        raw_sv.bin_cut,
                        &mut delta.added_all[mi],
                        if sp.by_month { Some(&mut delta.added_months[mi]) } else { None },
                        if sp.by_month { Some(&mut delta.added_null_time[mi]) } else { None },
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
        if let Some(dp) = dp_partial {
            let run_res = read_member_partial(
                sc,
                sv.meta_ptr(),
                sp,
                incl_excl,
                to_cube_need(qn.need),
                &dp,
                &members,
                &mut rollup_out,
                &mut has_rollup,
                inexact,
                fallback,
                add_row,
            );
            if run_res.is_err() || *inexact {
                if let (Some(ro), Some(hr)) = (rollup_out, has_rollup) {
                    if *hr {
                        scube_free(ro);
                        *hr = false;
                    }
                }
            }
            run_res?;
            return Ok(!*inexact);
        }
        let run_res = (|| -> Result<(), SiftError> {
            for (mi, &eid) in members.iter().enumerate() {
                if *inexact {
                    break;
                }
                check_interrupts_rs()?;
                if !sp.by_month {
                    let mo_lo = if w.ranged { if w.has_lo { w.first } else { i32::MIN } } else { SIFT_SCOPE_NO_MONTH };
                    let mo_hi = if w.ranged { if w.hi_max { i32::MAX } else { w.last } } else { SIFT_SCOPE_NO_MONTH };
                    let mut acc = OwnedCube::default();
                    let gc = if delta.gone_all.is_empty() { ptr::null() } else { &raw const delta.gone_all[mi] };
                    let ac = if delta.added_all.is_empty() { ptr::null() } else { &raw const delta.added_all[mi] };
                    load_member_cube_with_delta(
                        sv.meta_ptr(),
                        eid,
                        mo_lo,
                        mo_hi,
                        incl_excl,
                        em_sh,
                        &qn,
                        gc,
                        ac,
                        &mut acc.0,
                        inexact,
                    )?;
                    if *inexact {
                        break;
                    }
                    if acc.0.row_count > 0 {
                        add_row(&acc.0, eid, 0)?;
                        if sp.member_rollup {
                            if let (Some(ro), Some(hr)) = (rollup_out.as_deref_mut(), has_rollup.as_deref_mut()) {
                                if *hr {
                                    scube_merge(ro, &acc.0)?;
                                } else {
                                    scube_copy(ro, &acc.0);
                                    *hr = true;
                                }
                            }
                        }
                    }
                } else {
                    let mut months = scope_entity_months_vec(meta, eid, incl_excl)?;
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
                        if !check_month_utc_safe(sp, mo, fallback, inexact)? {
                            break;
                        }
                        let gm = smonth_find_at(&delta.gone_months, mi, mo);
                        let ac = smonth_find_at(&delta.added_months, mi, mo);
                        let mut acc = OwnedCube::default();
                        load_member_cube_with_delta(
                            sv.meta_ptr(),
                            eid,
                            mo,
                            mo,
                            incl_excl,
                            em_sh,
                            &qn,
                            gm,
                            ac,
                            &mut acc.0,
                            inexact,
                        )?;
                        if *inexact {
                            break;
                        }
                        if acc.0.row_count > 0 {
                            in_months = in_months.wrapping_add(acc.0.row_count);
                            add_row(&acc.0, eid, mo)?;
                        }
                    }
                    if !*inexact && !w.ranged {
                        let mut all_c = OwnedCube::default();
                        let has_all = scope_entity_month_cube(
                            sv.meta_ptr(),
                            eid,
                            SIFT_SCOPE_NO_MONTH,
                            SIFT_SCOPE_NO_MONTH,
                            true,
                            incl_excl,
                            em_sh,
                            &mut all_c.0,
                        )?;
                        let mut all_rows = if has_all { all_c.0.row_count } else { 0 };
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
    c.dim[..usize::from(c.shape.ndims)].iter().any(|d| d.overflow)
        || c.rollup[..usize::from(c.shape.nrollups)].iter().any(|r| r.overflow)
}
unsafe fn apply_ent_live_delta(
    sc: *mut sift_abi::HostScope,
    id: i64,
    span: ScopeSpanC,
    ec: *mut SiftScopeCubeAccC,
    inexact: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let sv = ScopeViewBorrowed::from_scope(sc);
        if sv.has_gone() {
            let mut gone = OwnedCube::default();
            scube_init(&mut gone.0, (*ec).shape)?;
            entity_member_cube(sc, id, span, (&raw mut gone.0).cast())?;
            if gone.0.row_count > 0 {
                if (*ec).row_count < gone.0.row_count {
                    *inexact = true;
                    return Ok(());
                }
                let mut mask_out = 0u32;
                let mut loss: crate::f2::cube::abi::SiftScopeSubLossC = FromZeros::new_zeroed();
                crate::f2::cube::cube::sift_rs_f2a_scube_sub_tracked(
                    ec,
                    &raw const gone.0,
                    ALL_SCOPE_NEED,
                    &mut loss,
                    &mut mask_out,
                )?;
                if (mask_out & crate::f2::cube::abi::SIFT_SUB_DSETS) != 0
                    || loss.dsets != 0
                    || scube_dims_overflowed(&*ec)
                {
                    *inexact = true;
                    return Ok(());
                }
            }
        }
        if sv.has_added() {
            entity_member_cube_op(sc, id, 1, span, ec.cast())?;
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
) -> Result<(), SiftError> {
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
) -> Result<(), SiftError> {
    unsafe { entity_member_cube_op(sc, id, 0, span, gone) }
}

pub(crate) unsafe fn read_ent_cube_with_reader(
    reader: &mut EmCubeReader,
    sc: *mut sift_abi::HostScope,
    sp: &CScopeSpec,
    id: i64,
    mo_lo: i32,
    mo_hi: i32,
    span: ScopeSpanC,
    cube: &SiftScopeCubeAccC,
    ec: *mut SiftScopeCubeAccC,
    inexact: &mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let sv = ScopeViewBorrowed::from_scope(sc);
        if !reader.read_cube(sc, id, mo_lo, mo_hi, sp.excl_col == 0, Some(span), ec, inexact)? {
            if *inexact || !sv.has_added() {
                return Ok(());
            }
            let mut shape = cube.shape;
            shape.ndsets = 0;
            scube_init(ec, shape)?;
        }
        apply_ent_live_delta(sc, id, span, ec, inexact)
    }
}

unsafe fn read_member_partial<F>(
    sc: *mut sift_abi::HostScope,
    meta: *const crate::f2::cube::abi::SiftScopeMetaC,
    sp: &CScopeSpec,
    incl_excl: bool,
    need: SiftScopeNeedMaskC,
    dp: &DistWindowPartsC,
    members: &[i64],
    rollup_out: &mut Option<&mut SiftScopeCubeAccC>,
    has_rollup: &mut Option<&mut bool>,
    inexact: &mut bool,
    fallback: *mut *const c_char,
    add_row: &mut F,
) -> Result<(), SiftError>
where
    F: FnMut(&SiftScopeCubeAccC, i64, i32) -> Result<(), SiftError>,
{
    unsafe {
        let mut reader = EmCubeReader::open(meta, need)?;
        let mut edge_cubes: Vec<SiftScopeCubeAccC> = vec![FromZeros::new_zeroed(); SIFT_SCOPE_MEMBERS_BATCH];
        let mut edge_has = [false; SIFT_SCOPE_MEMBERS_BATCH];
        if sp.by_month {
            let meta_ref = &*meta;
            if dp.has_whole {
                for &eid in members {
                    if *inexact {
                        break;
                    }
                    check_interrupts_rs()?;
                    for mo in scope_entity_months_vec(meta_ref, eid, incl_excl)? {
                        if *inexact {
                            break;
                        }
                        if mo < dp.whole_lo || mo > dp.whole_hi {
                            continue;
                        }
                        if !check_month_utc_safe(sp, mo, fallback, inexact)? {
                            break;
                        }
                        let mut acc = OwnedCube::default();
                        let got = reader.read_cube(sc, eid, mo, mo, incl_excl, None, &raw mut acc.0, inexact)?;
                        if *inexact {
                            break;
                        }
                        if got && acc.0.row_count > 0 {
                            add_row(&acc.0, eid, mo)?;
                        }
                    }
                }
            }
            // dist_window_split coalesces adjacent partial edges into one span; split by month.
            let mut month_edges = [(0i32, ScopeSpanC::default()); 2];
            let mut nme = 0usize;
            for e in 0..(dp.nedges as usize) {
                let spn = dp.edges[e];
                let m0 = scope_month_of(spn.lo);
                let m1 = scope_month_of(spn.hi - 1);
                if m0 == m1 {
                    month_edges[nme] = (m0, spn);
                    nme += 1;
                } else {
                    month_edges[nme] =
                        (m0, ScopeSpanC { all: false, hi_open: false, lo: spn.lo, hi: scope_month_end(m0) });
                    month_edges[nme + 1] =
                        (m1, ScopeSpanC { all: false, hi_open: false, lo: scope_month_first(m1), hi: spn.hi });
                    nme += 2;
                }
            }
            for &(edge_mo, edge_span) in &month_edges[..nme] {
                if *inexact || !check_month_utc_safe(sp, edge_mo, fallback, inexact)? {
                    break;
                }
                for batch in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
                    if *inexact {
                        break;
                    }
                    check_interrupts_rs()?;
                    let nb = batch.len();
                    fetch_edge_cubes(sc, batch, edge_span, &mut edge_cubes[..nb], &mut edge_has[..nb])?;
                    let mut err_opt: Option<SiftError> = None;
                    for (i, &eid) in batch.iter().enumerate() {
                        if !edge_has[i] {
                            continue;
                        }
                        if err_opt.is_none() && !*inexact && edge_cubes[i].row_count > 0 {
                            if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(meta, &mut edge_cubes[i])
                                .and_then(|()| add_row(&edge_cubes[i], eid, edge_mo))
                            {
                                err_opt = Some(err);
                            }
                        }
                        scube_free(&mut edge_cubes[i]);
                    }
                    if let Some(err) = err_opt {
                        return Err(err);
                    }
                }
            }
            return Ok(());
        }
        for batch in members.chunks(SIFT_SCOPE_MEMBERS_BATCH) {
            if *inexact {
                break;
            }
            check_interrupts_rs()?;
            let nb = batch.len();
            let mut accs: Vec<OwnedCube> = (0..nb).map(|_| OwnedCube::default()).collect();
            let mut have = [false; SIFT_SCOPE_MEMBERS_BATCH];
            if dp.has_whole {
                for (i, &eid) in batch.iter().enumerate() {
                    have[i] = reader.read_cube(
                        sc,
                        eid,
                        dp.whole_lo,
                        dp.whole_hi,
                        incl_excl,
                        None,
                        &raw mut accs[i].0,
                        inexact,
                    )?;
                    if *inexact {
                        break;
                    }
                }
            }
            for e in 0..(dp.nedges as usize) {
                fetch_edge_cubes(sc, batch, dp.edges[e], &mut edge_cubes[..nb], &mut edge_has[..nb])?;
                let mut err_opt: Option<SiftError> = None;
                for i in 0..nb {
                    if !edge_has[i] {
                        continue;
                    }
                    if err_opt.is_none() {
                        if have[i] {
                            if let Err(err) = scube_merge(&mut accs[i].0, &edge_cubes[i]) {
                                err_opt = Some(err);
                            }
                            scube_free(&mut edge_cubes[i]);
                        } else {
                            accs[i].0 = edge_cubes[i];
                            edge_cubes[i] = FromZeros::new_zeroed();
                            have[i] = true;
                            if let Err(err) = crate::f2::cube::abi::sift_f2a_scope_meta_fit(meta, &mut accs[i].0) {
                                err_opt = Some(err);
                            }
                        }
                    } else {
                        scube_free(&mut edge_cubes[i]);
                    }
                }
                if let Some(err) = err_opt {
                    return Err(err);
                }
            }
            for (i, &eid) in batch.iter().enumerate() {
                if *inexact {
                    break;
                }
                if have[i] && accs[i].0.row_count > 0 {
                    add_row(&accs[i].0, eid, 0)?;
                    if sp.member_rollup
                        && let (Some(ro), Some(hr)) = (rollup_out.as_deref_mut(), has_rollup.as_deref_mut())
                    {
                        if *hr {
                            scube_merge(ro, &accs[i].0)?;
                        } else {
                            scube_copy(ro, &accs[i].0);
                            *hr = true;
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
