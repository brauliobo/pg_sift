use super::unspill::{ensure_l1_excl, fold_months_leaves};
use super::*;
use sift_pg_base::zero::FromZeros;
unsafe fn merge_gran_tables(
    dst_all: *mut SiftScopeCubeAccC,
    dst_months: *mut SiftScopeMonthTableC,
    dst_days: *mut SiftScopeDayTableC,
    sh: SiftScopeShapeC,
    ht: bool,
    fold_months: bool,
    gcr: &SiftScopeGranCubeC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_scube_merge(dst_all, gcr.all, gcr.map)?;
        if ht && !gcr.days.is_null() {
            sift_rs_f2a_sday_merge(dst_days, sh, gcr.days, gcr.map)?;
        }
        if ht && fold_months && !gcr.months.is_null() {
            sift_rs_f2a_smonth_merge(dst_months, sh, gcr.months, gcr.map)?;
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_fold_gran_l1_meas(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    gc: &SiftScopeGranCubeC,
    all_excl: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp, gcr) = {
            let v = bld_view(&mut *b.cast_mut());
            let sp = bld_spec(&v);
            (v, sp, gc)
        };
        let sh = sp.shape;
        let l1_sh = sbld_l1_shape(&sp);
        let ht = sp.time_leaf >= 0;
        let (l1_all, l1_mo, l1_dy, l2_all, l2_mo) = if all_excl {
            sift_rs_f2a_sbld_ensure_excl(b, k)?;
            let k_ref = &*k;
            let l1e = &mut *k_ref.l1_excl;
            let l2e = &mut *k_ref.excl;
            (
                &mut l1e.all as *mut SiftScopeCubeAccC,
                &mut l1e.months as *mut SiftScopeMonthTableC,
                &mut l1e.days as *mut SiftScopeDayTableC,
                &mut l2e.all as *mut SiftScopeCubeAccC,
                &mut l2e.months as *mut SiftScopeMonthTableC,
            )
        } else {
            let k_ref = &mut *k;
            (
                &mut k_ref.l1_all as *mut SiftScopeCubeAccC,
                &mut k_ref.l1_months as *mut SiftScopeMonthTableC,
                &mut k_ref.l1_days as *mut SiftScopeDayTableC,
                &mut k_ref.l2_all as *mut SiftScopeCubeAccC,
                &mut k_ref.l2_months as *mut SiftScopeMonthTableC,
            )
        };
        let mut st = sift_rs_f2a_scube_merge(l2_all, gcr.all, gcr.map);
        if st.is_ok() {
            st = sift_rs_f2a_scube_merge_leaves(l1_all, gcr.all);
        }
        if st.is_ok() && ht && !gcr.days.is_null() {
            st = sift_rs_f2a_sday_merge(l1_dy, l1_sh, gcr.days, gcr.map);
        }
        st?;
        if ht && !gcr.months.is_null() {
            sift_rs_f2a_smonth_merge(l2_mo, sh, gcr.months, gcr.map)?;
            if gcr.days.is_null() {
                fold_months_leaves(l1_mo, l1_sh, gcr.months, false)?;
            } else if !gcr.all.is_null() {
                let allr = &*gcr.all;
                if allr.has_time
                    && (!sift_day_time_ok(allr.time_min) || !sift_day_time_ok(allr.time_max))
                {
                    fold_months_leaves(l1_mo, l1_sh, gcr.months, true)?;
                }
            }
        }
        let _ = v;
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_fold_gran_cube(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    gc: *const SiftScopeGranCubeC,
    all_excl: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp, gcr) = {
            let v = bld_view(&mut *b.cast_mut());
            let sp = bld_spec(&v);
            (v, sp, &*gc)
        };
        let sh = sp.shape;
        let ht = sp.time_leaf >= 0;
        let l1_meas = sbld_l1_meas_only(&sp);
        let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
        if l1_meas {
            if all_excl {
                ensure_l1_excl(&v, &sp, k)?;
            }
            sift_rs_f2a_sbld_fold_gran_l1_meas(b, k, &*gc, all_excl)?;
        } else if all_excl {
            ensure_l1_excl(&v, &sp, k)?;
            let l1e = &mut *(&*k).l1_excl;

            merge_gran_tables(
                &mut l1e.all,
                &mut l1e.months,
                &mut l1e.days,
                sh,
                ht,
                true,
                gcr,
            )?;
        } else {
            let k_ref = &mut *k;
            merge_gran_tables(
                &mut k_ref.l1_all,
                &mut k_ref.l1_months,
                &mut k_ref.l1_days,
                sh,
                ht,
                !rdm,
                gcr,
            )?;
            if ht && !gcr.months.is_null() {
                if !rdm {
                } else if !gcr.all.is_null() {
                    let allr = &*gcr.all;
                    if allr.has_time
                        && (!sift_day_time_ok(allr.time_min) || !sift_day_time_ok(allr.time_max))
                    {
                        let min_mo = sift_scope_month_of(i64::MIN);
                        let ms_tab = &*gcr.months;
                        for entry in sift_pg_base::guard::opt_slice(ms_tab.e, ms_tab.n as usize) {
                            let mo = entry.month_id;
                            let ms = if mo <= min_mo {
                                i64::MIN
                            } else {
                                sift_scope_month_start(mo)
                            };
                            if !sift_day_time_ok(ms) {
                                sift_rs_f2a_smonth_merge_cube(
                                    &mut k_ref.l1_months,
                                    sh,
                                    mo,
                                    &entry.cube,
                                    gcr.map,
                                )?;
                            }
                        }
                    }
                }
            }
        }
        if ht && !gcr.months.is_null() {
            let k_ref = &mut *k;
            let (ms_tab, arr) = (&*gcr.months, k_ref.narrivals);
            let e_s = sift_pg_base::guard::opt_slice(ms_tab.e, ms_tab.n as usize);
            for i in 0..(ms_tab.n as usize) {
                let mo = e_s[i].month_id;
                sift_rs_f2a_mmap_add(&mut k_ref.mmap, mo, arr)?;
            }
        } else if ht && !gcr.days.is_null() {
            let k_ref = &mut *k;
            let (ds_tab, arr) = (&*gcr.days, k_ref.narrivals);
            let e_s = sift_pg_base::guard::opt_slice(ds_tab.e, ds_tab.n as usize);
            for i in 0..(ds_tab.n as usize) {
                let day_id = e_s[i].day_id;
                let mo = sift_scope_month_of(sift_scope_day_start(day_id));
                sift_rs_f2a_mmap_add(&mut k_ref.mmap, mo, arr)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_fold_members(
    b: &mut crate::cube::abi::RustScopeBuild,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    runs: *const SiftMemberRunC,
    nruns: u32,
    nuniq: u32,
    out: &mut *mut SiftMemberFoldC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp, rr) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            (v, sp, &*rows)
        };
        let sh = sp.shape;
        let ht = sp.time_leaf >= 0;
        let l1_meas = sbld_l1_meas_only(&sp);
        let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
        let mut fold_cx = *v.fold_cx_ptr;
        if fold_cx.is_null() {
            sift_f2a_allocset_create(v.mcxt, c"scope member folds".as_ptr(), &mut fold_cx)?;
            *v.fold_cx_ptr = fold_cx;
        } else {
            sift_f2a_mcxt_reset(fold_cx);
        }
        let _mcxt = sift_pg_base::pg::PgMcxtGuard::switch(fold_cx);
        let folds = palloc_in(
            fold_cx,
            size_of::<SiftMemberFoldC>() * (nuniq as usize),
            true,
        )
        .cast::<SiftMemberFoldC>();
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        for rn in sift_pg_base::guard::opt_slice(runs, nruns as usize) {
            let mf =
                &mut sift_pg_base::guard::opt_slice_mut(folds, nuniq as usize)[rn.uid as usize];
            let is_excl = rn.excl != 0;
            let (all, mo, dy) = if is_excl {
                (
                    &mut mf.excl_all as *mut SiftScopeCubeAccC,
                    &mut mf.excl_months as *mut SiftScopeMonthTableC,
                    &mut mf.excl_days as *mut SiftScopeDayTableC,
                )
            } else {
                (
                    &mut mf.all as *mut SiftScopeCubeAccC,
                    &mut mf.months as *mut SiftScopeMonthTableC,
                    &mut mf.days as *mut SiftScopeDayTableC,
                )
            };
            mf.member = sift_pg_base::guard::opt_slice(rr.member, rr.n as usize)[rn.start as usize];
            let (has_flag, cnt_slot) = if is_excl {
                (&mut mf.has_excl, &mut mf.nexcl)
            } else {
                (&mut mf.has_inc, &mut mf.ninc)
            };
            if !*has_flag {
                status = scube_init_inner(all, sh);
                if !status.is_ok() {
                    break;
                }
                {
                    sift_smonth_init(mo);
                    sift_sday_init(dy);
                }
                *has_flag = true;
            }
            *cnt_slot += u32::from(rn.len);
            let start = u32::from(rn.start);
            let len = u32::from(rn.len);
            let end = start + len;
            for r in start..end {
                status = scube_add_row_inner(all, rows, r, map, sp.bin_cut_ptr);
                if !status.is_ok() {
                    break;
                }
            }
            if !status.is_ok() {
                break;
            }
            if ht && !rr.time.is_null() {
                let rids_ptr = crate::cube::build::cut::IDENTITY_RIDS
                    .as_ptr()
                    .add(start as usize);
                if is_excl || l1_meas || !rdm {
                    status = sift_rs_f2a_smonth_add_rows(
                        mo,
                        sh,
                        rows,
                        rids_ptr,
                        len,
                        map,
                        sp.bin_cut_ptr,
                    );
                } else {
                    for r in start..end {
                        if (rr.time_null.is_null()
                            || sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)
                                [r as usize]
                                == 0)
                            && !sift_day_time_ok(
                                sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[r as usize],
                            )
                        {
                            status = sift_rs_f2a_smonth_add_rows(
                                mo,
                                sh,
                                rows,
                                &r,
                                1,
                                map,
                                sp.bin_cut_ptr,
                            );
                            if !status.is_ok() {
                                break;
                            }
                        }
                    }
                }
                if !status.is_ok() {
                    break;
                }
                status =
                    sift_rs_f2a_sday_add_rows(dy, sh, &*rows, rids_ptr, len, map, sp.bin_cut_ptr);
                if !status.is_ok() {
                    break;
                }
            }
        }
        if status.is_ok() {
            let mut add = 0u64;
            for mf in sift_pg_base::guard::opt_slice(folds, nuniq as usize) {
                add += u64::from(mf.has_inc) + u64::from(mf.has_excl);
            }
            sift_f2a_bld_testing_fanout_folds(add);
            *out = folds;
        }
        drop(_mcxt);
        status
    }
}
#[inline]
pub unsafe fn sift_rs_f2a_sbld_free_member_folds(b: *mut crate::cube::abi::RustScopeBuild) {
    unsafe {
        let v = bld_view(&mut *b);
        let fold_cx = *v.fold_cx_ptr;
        if !fold_cx.is_null() {
            sift_f2a_mcxt_reset(fold_cx);
        }
    }
}
pub unsafe fn sift_rs_f2a_sbld_cut_excl_rows(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    map: *const SiftScopeDictMapC,
    start: u32,
    len: u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp, rr) = {
            let v = bld_view(&mut *b.cast_mut());
            let sp = bld_spec(&v);
            (v, sp, &*rows)
        };
        let _ = v;
        let mut rids = [0u32; SIFT_GRANULE_ROWS];
        for (j, rid) in rids.iter_mut().enumerate().take(len as usize) {
            *rid = start + (j as u32);
        }
        if sbld_l1_meas_only(&sp) {
            sift_rs_f2a_sbld_cut_excl_l1_meas(b, k, rows, rids.as_ptr(), len, map)?;
        } else {
            let l1e = &mut *(&*k).l1_excl;
            sift_rs_f2a_scube_add_rows(
                &mut l1e.all,
                rows,
                rids.as_ptr(),
                len,
                map,
                sp.bin_cut_ptr,
            )?;
            if sp.time_leaf >= 0 {
                sift_rs_f2a_smonth_add_rows(
                    &mut l1e.months,
                    sp.shape,
                    rows,
                    rids.as_ptr(),
                    len,
                    map,
                    sp.bin_cut_ptr,
                )?;
                sift_rs_f2a_sday_add_rows(
                    &mut l1e.days,
                    sp.shape,
                    &*rows,
                    rids.as_ptr(),
                    len,
                    map,
                    sp.bin_cut_ptr,
                )?;
            }
        }
        if sp.time_leaf >= 0 && !rr.time.is_null() {
            let k_ref = &mut *k;
            let arr = k_ref.narrivals;
            for &rid in &rids[..(len as usize)] {
                if rr.time_null.is_null()
                    || sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[rid as usize]
                        == 0
                {
                    let ts = sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[rid as usize];
                    sift_rs_f2a_mmap_add(&mut k_ref.mmap, sift_scope_month_of(ts), arr)?;
                }
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_cut_excl_l1_meas(
    b: *const crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    rows: *const SiftScopeRowsC,
    sel: *const u32,
    nsel: u32,
    map: *const SiftScopeDictMapC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (sp, rr) = {
            let v = bld_view(&mut *b.cast_mut());
            (bld_spec(&v), &*rows)
        };
        let sh = sp.shape;
        let l1_sh = sbld_l1_shape(&sp);
        sift_rs_f2a_sbld_ensure_excl(b, k)?;
        let k = &*k;
        let (l2e, l1e) = (k.excl, k.l1_excl);
        let l2e = &mut *l2e;
        sift_rs_f2a_scube_add_rows(&mut l2e.all, rows, sel, nsel, map, sp.bin_cut_ptr)?;
        let l1e = &mut *l1e;
        sift_rs_f2a_scube_add_rows(&mut l1e.all, rows, sel, nsel, ptr::null(), sp.bin_cut_ptr)?;
        if sp.time_leaf >= 0 {
            sift_rs_f2a_smonth_add_rows(&mut l2e.months, sh, rows, sel, nsel, map, sp.bin_cut_ptr)?;
            sift_rs_f2a_sday_add_rows(
                &mut l1e.days,
                l1_sh,
                &*rows,
                sel,
                nsel,
                ptr::null(),
                sp.bin_cut_ptr,
            )?;
            if !rr.time.is_null() {
                for &er in sift_pg_base::guard::opt_slice(sel, nsel as usize) {
                    if (rr.time_null.is_null()
                        || sift_pg_base::guard::opt_slice(rr.time_null, rr.n as usize)[er as usize]
                            == 0)
                        && !sift_day_time_ok(
                            sift_pg_base::guard::opt_slice(rr.time, rr.n as usize)[er as usize],
                        )
                    {
                        sift_rs_f2a_smonth_add_rows(
                            &mut l1e.months,
                            l1_sh,
                            rows,
                            &er,
                            1,
                            ptr::null(),
                            sp.bin_cut_ptr,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}
#[inline]
fn meas_mask_from_ne_bytes(b: [u8; size_of::<SiftMeasMaskC>()]) -> SiftMeasMaskC {
    let mut lo = [0u8; 8];
    let mut hi = [0u8; 8];
    lo.copy_from_slice(&b[0..8]);
    hi.copy_from_slice(&b[8..16]);
    SiftMeasMaskC {
        w: [u64::from_ne_bytes(lo), u64::from_ne_bytes(hi)],
    }
}
struct MonthAddCursor {
    cur_mid: Option<i32>,
    cur_c: *mut SiftScopeCubeAccC,
    cur_flat: bool,
    cur_before: usize,
    cur_nl: SiftMeasMaskC,
}
impl MonthAddCursor {
    #[inline]
    fn new() -> Self {
        Self {
            cur_mid: None,
            cur_c: ptr::null_mut(),
            cur_flat: false,
            cur_before: 0,
            cur_nl: SiftMeasMaskC::default(),
        }
    }
    #[inline]
    unsafe fn flush(&mut self, t: *mut SiftScopeMonthTableC) {
        if !self.cur_c.is_null() {
            unsafe {
                let tr = &mut *t;
                if self.cur_flat {
                    let nl_after = (&*self.cur_c).null_leaves;
                    if !crate::f2::cube::extrema::mm_eq(self.cur_nl, nl_after) {
                        let materialized = crate::f2::cube::extrema::mm_popcount(self.cur_nl)
                            .saturating_sub(crate::f2::cube::extrema::mm_popcount(nl_after));
                        tr.bytes = tr.bytes.wrapping_add(
                            (materialized as usize)
                                * size_of::<crate::f2::cube::abi::SiftScopeLeafAggC>(),
                        );
                    }
                } else {
                    let after = sift_scube_bytes(self.cur_c);
                    tr.bytes = tr.bytes.wrapping_add(after.wrapping_sub(self.cur_before));
                }
            }
            self.cur_c = ptr::null_mut();
            self.cur_mid = None;
        }
    }
    #[inline]
    unsafe fn add_row(
        &mut self,
        t: *mut SiftScopeMonthTableC,
        shape: SiftScopeShapeC,
        mid: i32,
        sr: *const SiftScopeRowsC,
        bin_cut: *const [f64; 2],
    ) -> Result<(), sift_host::SiftError> {
        unsafe {
            if self.cur_mid != Some(mid) {
                self.flush(t);
                let mut c = ptr::null_mut();
                sift_rs_f2a_smonth_get(t, mid, shape, &mut c)?;
                self.cur_mid = Some(mid);
                self.cur_c = c;
                let cs = (&*c).shape;
                self.cur_flat = cs.ndims == 0 && cs.nrollups == 0 && cs.ndsets == 0;
                if self.cur_flat {
                    self.cur_nl = (&*c).null_leaves;
                } else {
                    self.cur_before = sift_scube_bytes(c);
                }
            }
            scube_add_row_inner(self.cur_c, sr, 0, ptr::null(), bin_cut)
        }
    }
}
#[inline]
unsafe fn sday_add_row_direct(
    t: &SiftScopeDayTableC,
    de: &mut crate::f2::cube::abi::SiftScopeDayEntryC,
    r: &SiftScopeRowsC,
    ts: i64,
    bin_cut: *const [f64; 2],
) {
    unsafe {
        let nm = usize::from(t.shape.nmeas);
        let leaf = if nm > 0 {
            t.meas.add((de.slot as usize) * nm)
        } else {
            ptr::null_mut()
        };
        let leaf_s = sift_pg_base::guard::opt_slice_mut(leaf, nm);
        for m in 0..nm {
            let l = &mut leaf_s[m];
            if r.meas[m].is_null() {
                l.zflags |= crate::f2::cube::abi::SIFT_SLA_SKIP;
                continue;
            }
            if !r.meas_null[m].is_null() && *r.meas_null[m] != 0 {
                l.nnull += 1;
                continue;
            }
            crate::f2::cube::extrema::leaf_add_val(
                &t.shape,
                bin_cut,
                l,
                m as u32,
                de.row_count == l.nnull,
                *r.meas[m],
            );
        }
        let (mut tnn, mut tlo) = (u64::from(de.time_nn), u64::from(de.time_min_cnt));
        let mut thi = u64::from(de.time_max_cnt);
        crate::f2::cube::extrema::time_add_one(
            &mut de.has_time,
            &mut de.time_min,
            &mut de.time_max,
            &mut tnn,
            &mut tlo,
            &mut thi,
            ts,
        );
        de.time_nn = u32::try_from(tnn).unwrap_or(0);
        de.time_min_cnt = u32::try_from(tlo).unwrap_or(0);
        de.time_max_cnt = u32::try_from(thi).unwrap_or(0);
        de.row_count += 1;
    }
}
pub unsafe fn sift_rs_f2a_sbld_l1_materialize(
    b: &mut crate::cube::abi::RustScopeBuild,
    k: &mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (v, sp, kr) = {
            let v = bld_view(b);
            let sp = bld_spec(&v);
            (v, sp, &mut *k)
        };
        if kr.l1_rows.len == 0 {
            return Ok(());
        }
        let sh = sp.shape;
        let l1_sh = sbld_l1_shape(&sp);
        let l1_meas = sbld_l1_meas_only(&sp);
        let ht = sp.time_leaf >= 0;
        let rdm = ht && (l1_meas || (sh.ndims == 0 && sh.nrollups == 0 && sh.ndsets == 0));
        let buf = sift_pg_base::guard::opt_slice(
            kr.l1_rows.data.cast::<u8>(),
            kr.l1_rows.len.max(0) as usize,
        );
        let mut c = WireSlice::new(buf);
        let mut ts = 0i64;
        let mut dim_v = [0i64; SIFT_SCOPE_DIMS_CAP];
        let mut meas_v = [0i64; SIFT_SCOPE_MEAS_CAP as usize];
        let mut dset_v = [0i64; SIFT_SCOPE_DSETS_CAP];
        let zero_v = 0i64;
        let one_null = 1u8;
        let mut l2_mo_cur = MonthAddCursor::new();
        let mut l1_mo_cur = MonthAddCursor::new();
        let mut cur_day_id: Option<i32> = None;
        let mut cur_day_entry: *mut crate::f2::cube::abi::SiftScopeDayEntryC = ptr::null_mut();
        let mut status: Result<(), sift_host::SiftError> = Ok(());
        while c.pos < c.data.len() && !c.bad {
            let mut vm_bytes = [0u8; size_of::<SiftMeasMaskC>()];
            let mut sm_bytes = [0u8; size_of::<SiftMeasMaskC>()];
            let mut hw_bytes = [0u8; 4];
            c.get_bytes(&mut vm_bytes);
            c.get_bytes(&mut sm_bytes);
            c.get_bytes(&mut hw_bytes);
            let valid_mask = meas_mask_from_ne_bytes(vm_bytes);
            let skip_mask = meas_mask_from_ne_bytes(sm_bytes);
            let hdr_word = u32::from_ne_bytes(hw_bytes);
            let dim_mask = (hdr_word & 0xFFFF) as u16;
            let hdr_flags = (hdr_word >> 16) as u16;
            let has_t = (hdr_flags & 1) != 0;
            let mut sr: SiftScopeRowsC = FromZeros::new_zeroed();
            let sr = &mut sr;
            if has_t {
                let mut ts_bytes = [0u8; 8];
                c.get_bytes(&mut ts_bytes);
                ts = i64::from_ne_bytes(ts_bytes);
                sr.time = &ts;
            }
            for (d, dv) in dim_v.iter_mut().enumerate().take(usize::from(sh.ndims)) {
                if (dim_mask & (1u16 << d)) != 0 {
                    *dv = wire_unzig(c.get_var());
                    sr.dim[d] = dv;
                }
            }
            for (m, mv) in meas_v.iter_mut().enumerate().take(usize::from(sh.nmeas)) {
                if mm_test(skip_mask, m as u32) {
                    continue;
                }
                if mm_test(valid_mask, m as u32) {
                    let mut mv_bytes = [0u8; 8];
                    c.get_bytes(&mut mv_bytes);
                    *mv = i64::from_ne_bytes(mv_bytes);
                    sr.meas[m] = mv;
                } else {
                    sr.meas[m] = &zero_v;
                    sr.meas_null[m] = &one_null;
                }
            }
            sr.dset_ovf_mask = 0;
            for (d, dv) in dset_v.iter_mut().enumerate().take(usize::from(sh.ndsets)) {
                if (hdr_flags & (1u16 << (1 + d))) != 0 {
                    *dv = wire_unzig(c.get_var());
                    sr.dset[d] = dv;
                } else if (hdr_flags & (1u16 << (5 + d))) != 0 {
                    sr.dset_ovf_mask |= 1u8 << d;
                }
            }
            if c.bad {
                status = Err(crate::err_of(
                    SiftStatus::ErrInvariant,
                    "scope build: truncated L1 row buffer",
                ));
                break;
            }
            sr.n = 1;
            if let Err(e) = scube_add_row_inner(&mut kr.l1_all, sr, 0, ptr::null(), sp.bin_cut_ptr)
            {
                status = Err(e);
                break;
            }
            if l1_meas
                && let Err(e) =
                    scube_add_row_inner(&mut kr.l2_all, sr, 0, ptr::null(), sp.bin_cut_ptr)
            {
                status = Err(e);
                break;
            }
            if ht && has_t {
                let mid = sift_scope_month_of(ts);
                let day_ok = sift_day_time_ok(ts);
                if l1_meas
                    && let Err(e) =
                        l2_mo_cur.add_row(&mut kr.l2_months, sh, mid, sr, sp.bin_cut_ptr)
                {
                    status = Err(e);
                    break;
                }
                if (!rdm || !day_ok)
                    && let Err(e) =
                        l1_mo_cur.add_row(&mut kr.l1_months, l1_sh, mid, sr, sp.bin_cut_ptr)
                {
                    status = Err(e);
                    break;
                }
                if day_ok {
                    let did = crate::f2::cube::dayblock::sift_scope_day_of(ts);
                    if cur_day_id == Some(did) && !cur_day_entry.is_null() {
                        sday_add_row_direct(
                            &kr.l1_days,
                            &mut *cur_day_entry,
                            sr,
                            ts,
                            sp.bin_cut_ptr,
                        );
                    } else {
                        if let Err(e) = sift_rs_f2a_sday_add_rows(
                            &mut kr.l1_days,
                            l1_sh,
                            &*sr,
                            ptr::null(),
                            1,
                            ptr::null(),
                            sp.bin_cut_ptr,
                        ) {
                            status = Err(e);
                            break;
                        }
                        if kr.l1_days.last < kr.l1_days.n {
                            cur_day_id = Some(did);
                            cur_day_entry = kr.l1_days.e.add(kr.l1_days.last as usize);
                        } else {
                            cur_day_id = None;
                            cur_day_entry = ptr::null_mut();
                        }
                    }
                }
            }
        }
        l2_mo_cur.flush(&mut kr.l2_months);
        l1_mo_cur.flush(&mut kr.l1_months);
        status?;
        let budget = *v.budget;
        let keep_cap = if budget < 2 * SIFT_L1_ROWBUF_FOLD_SMALL {
            BLCKSZ.max(budget / 16)
        } else {
            SIFT_L1_ROWBUF_KEEP
        };
        if (kr.l1_rows.maxlen as usize) > keep_cap {
            pfree(kr.l1_rows.data);
            kr.l1_rows = StringInfoDataC::default();
        } else {
            kr.l1_rows.len = 0;
        }
        Ok(())
    }
}
