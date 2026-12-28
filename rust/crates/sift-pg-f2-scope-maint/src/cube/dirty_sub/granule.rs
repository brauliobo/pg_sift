use super::*;
use sift_pg_base::zero::FromZeros;
pub(super) struct CollectGranuleContribArgs<'a0, 'a1, 'a2> {
    pub(super) old: *const SiftScopeMetaC,
    pub(super) spec: *const crate::cube::abi::SiftScopeBuildSpecC,
    pub(super) nd: &'a0 SiftScopeL1NodeC,
    pub(super) d: *const SiftScopeDirtyC,
    pub(super) pm: *const SiftScopePairMapC,
    pub(super) src: *const crate::cube::abi::SiftScopeGranSourceC,
    pub(super) retired: &'a1 [SiftScopeGranRangeC],
    pub(super) gref: SiftScopeGranRefC,
    pub(super) key: i64,
    pub(super) out: *mut SiftKeySubStateC,
    pub(super) sub_granules: *mut u64,
    pub(super) err: &'a2 mut SiftErrBuf,
}
pub(super) unsafe fn collect_granule_contrib(
    CollectGranuleContribArgs {
        old,
        spec,
        nd,
        d,
        pm,
        mut src,
        retired,
        gref,
        key,
        out,
        sub_granules,
        err,
    }: CollectGranuleContribArgs<'_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        let oldr = &*old;
        let is_ret = !retired.is_empty() && gran_in_ranges(retired, gref.global_granule_idx);
        let sliced = gref.slice_id < SIFT_SCOPE_INLINE_SCAN;
        let (mut have_live, mut spec_shape) = (false, SiftScopeShapeC::default());
        let mut old_src = ptr::null();
        let mut bin_cut: *const [f64; 2] = ptr::null();
        let (mut retired_lossless, mut has_spec) = (false, false);
        if !spec.is_null() {
            has_spec = true;
            sift_f2a_spec_sub_info(
                spec,
                &mut spec_shape,
                &mut old_src,
                &mut bin_cut,
                &mut retired_lossless,
            );
            if !old_src.is_null() {
                src = old_src;
            }
        }
        let shape = if has_spec { spec_shape } else { (*out).shape };
        let has_time = oldr.hdr.time_leaf >= 0;
        let dual_excl = (oldr.hdr.flags & SIFT_SMETA_DUAL_EXCL) != 0;
        let null_filt = (oldr.hdr.flags & SIFT_SMETA_NULL_FILTERED) != 0;
        crate::check_status(sift_rs_f2a_scope_sub_state_init(
            out, shape, has_time, dual_excl, null_filt, err,
        ))?;
        let outr = &mut *out;
        if !outr.dual_excl && sliced {
            let mut sl_ok = false;
            let mut sl_cube = SiftScopeCubeAccC::default();
            crate::check_status(sift_f2a_scope_slice_cube_needs(
                old,
                gref.slice_id,
                true,
                true,
                &raw mut sl_cube,
                &mut sl_ok,
                err,
            ))?;
            if sl_ok {
                sift_scube_free(&mut outr.all);
                outr.all = sl_cube;
                if !outr.has_time || !outr.all.has_time {
                    return Ok(true);
                }
                if scope_month_of(outr.all.time_min) == scope_month_of(outr.all.time_max)
                    && sift_scope_day_of(outr.all.time_min) == sift_scope_day_of(outr.all.time_max)
                {
                    let mo = scope_month_of(outr.all.time_min);
                    let dy = sift_scope_day_of(outr.all.time_min);
                    crate::check_status(sift_rs_f2a_smonth_merge_cube(
                        &mut outr.months,
                        outr.shape,
                        mo,
                        &outr.all,
                        ptr::null(),
                        err,
                    ))?;
                    crate::check_status(sift_rs_f2a_sday_merge_cube(
                        &mut outr.days,
                        outr.l1_sh,
                        dy,
                        &outr.all,
                        ptr::null(),
                        err,
                    ))?;
                    return Ok(true);
                }
                have_live = true;
            }
        }
        if is_ret || src.is_null() {
            return Ok(false);
        }
        let (mut has_rows_cb, mut has_cube_cb) = (false, false);
        crate::f2::cube::abi::sift_f2a_gran_source_caps(src, &mut has_rows_cb, &mut has_cube_cb);
        if gref.slice_id == SIFT_SCOPE_PURE_GRANULE
            && !outr.dual_excl
            && !outr.null_filt
            && (!outr.has_time || !has_rows_cb)
            && has_cube_cb
        {
            let gran_cx =
                crate::f2::cube::create_temp_mcxt(c"scope subtract granule".as_ptr(), err)?;
            let mut gc = SiftScopeGranCubeC::default();
            let st = sift_f2a_gran_source_cube(src, gref.global_granule_idx, gran_cx, &mut gc, err);
            if !st.is_ok() {
                sift_f2a_mcxt_delete(gran_cx);
                return Err(st);
            }
            if !sub_granules.is_null() {
                *sub_granules += 1;
            }
            let mut mst = SiftStatus::Ok;
            if !gc.all.is_null() {
                mst = scube_merge_inner(&mut outr.all, gc.all, gc.map, err);
            }
            if mst.is_ok() && outr.has_time && !gc.days.is_null() {
                mst = sift_rs_f2a_sday_merge(&mut outr.days, outr.l1_sh, gc.days, gc.map, err);
            }
            if mst.is_ok() && outr.has_time && !gc.months.is_null() {
                mst =
                    sift_rs_f2a_smonth_merge(&mut outr.months, outr.shape, gc.months, gc.map, err);
            } else if mst.is_ok() && outr.has_time && !gc.days.is_null() {
                mst = sift_rs_f2a_smonth_from_days(&mut outr.months, outr.shape, gc.days, err);
            }
            sift_f2a_mcxt_delete(gran_cx);
            mst.into_result()?;
            return Ok(true);
        }
        if !has_rows_cb {
            return Ok(false);
        }
        let gran_cx = crate::f2::cube::create_temp_mcxt(c"scope subtract granule".as_ptr(), err)?;
        let mut rows: SiftScopeRowsFullC = FromZeros::new_zeroed();
        let rows = {
            let p = &raw mut rows;
            (*p).want_filter = outr.dual_excl || outr.null_filt;
            &mut rows
        };
        let mut map = ptr::null();
        let st =
            sift_f2a_gran_source_rows(src, gref.global_granule_idx, gran_cx, rows, &mut map, err);
        if !st.is_ok() {
            sift_f2a_mcxt_delete(gran_cx);
            return Err(st);
        }
        if !sub_granules.is_null() {
            *sub_granules += 1;
        }
        let pure = gref.slice_id == SIFT_SCOPE_PURE_GRANULE;
        let mut ok = true;
        let mut status = SiftStatus::Ok;
        let rb = rows.as_rows();
        for r in 0..rb.n {
            let ri = r as usize;
            let excl = !rb.excluded.is_null() && { *rb.excluded.add(ri) != 0 };
            if !rb.member_null.is_null() {
                if *rb.member_null.add(ri) != 0 {
                    continue;
                }
            }
            if !pure {
                let mut certain = true;
                let mem = *rb.member.add(ri);
                match old_member_owned(crate::cube::dirty_sub::OldMemberOwnedArgs {
                    old,
                    nd,
                    d,
                    pm,
                    key,
                    member: mem,
                    certain: &mut certain,
                    err,
                }) {
                    Ok(true) => {}
                    Ok(false) => {
                        if !certain {
                            ok = false;
                            break;
                        }
                        continue;
                    }
                    Err(st) => {
                        status = st;
                        break;
                    }
                }
            }
            if excl {
                if outr.dual_excl && !outr.null_filt {
                    status = sift_rs_f2a_scope_fold_row(out, rb, r, map, bin_cut, true, err);
                    if !status.is_ok() {
                        break;
                    }
                }
                continue;
            }
            if !have_live {
                status = scube_add_row_inner(&mut outr.all, rb, r, map, bin_cut, err);
                if !status.is_ok() {
                    break;
                }
            }
            let has_t = outr.has_time
                && !rb.time.is_null()
                && (rb.time_null.is_null() || { *rb.time_null.add(ri) == 0 });
            if has_t {
                status = sift_rs_f2a_smonth_add_rows(
                    &mut outr.months,
                    outr.shape,
                    rb,
                    &r,
                    1,
                    map,
                    SiftRsF2aSmonthAddRowsArgs { bin_cut, err },
                );
                if !status.is_ok() {
                    break;
                }
                status = sift_rs_f2a_sday_add_rows(
                    &mut outr.days,
                    outr.l1_sh,
                    &*rb,
                    &r,
                    1,
                    map,
                    SiftRsF2aSdayAddRowsArgs { bin_cut, err },
                );
                if !status.is_ok() {
                    break;
                }
            }
        }
        sift_f2a_mcxt_delete(gran_cx);
        status.into_result()?;
        Ok(ok)
    }
}
pub(crate) struct SiftRsF2aScopeSubGranIntoArgs<'a0, 'a1, 'a2> {
    pub(crate) l2: *mut SiftKeySubStateC,
    pub(crate) g: &'a0 SiftKeySubStateC,
    pub(crate) loss_all: *mut SiftScopeSubLossC,
    pub(crate) time_all: *mut bool,
    pub(crate) loss_mo: *mut SiftScopeSubLossC,
    pub(crate) time_mo: *mut bool,
    pub(crate) loss_day: *mut SiftScopeSubLossC,
    pub(crate) time_day: *mut bool,
    pub(crate) loss_ex: *mut SiftScopeSubLossC,
    pub(crate) time_ex: *mut bool,
    pub(crate) sub_days: bool,
    pub(crate) ok_out: &'a1 mut bool,
    pub(crate) err: &'a2 mut SiftErrBuf,
}
pub(crate) unsafe fn sift_rs_f2a_scope_sub_gran_into(
    SiftRsF2aScopeSubGranIntoArgs {
        l2,
        g,
        loss_all,
        time_all,
        loss_mo,
        time_mo,
        loss_day,
        time_day,
        loss_ex,
        time_ex,
        sub_days,
        ok_out,
        err,
    }: SiftRsF2aScopeSubGranIntoArgs<'_, '_, '_>,
) -> SiftStatus {
    unsafe {
        let (l2r, gr, la, ta, lm, tm, ld, td, le, te) = {
            *ok_out = false;
            (
                &mut *l2,
                g,
                &mut *loss_all,
                &mut *time_all,
                &mut *loss_mo,
                &mut *time_mo,
                &mut *loss_day,
                &mut *time_day,
                &mut *loss_ex,
                &mut *time_ex,
            )
        };
        match sub_cube_time_tables(SubCubeTimeTablesArgs {
            dst_all: &mut l2r.all,
            dst_mo: &mut l2r.months,
            dst_day: &mut l2r.days,
            src_all: &gr.all,
            src_mo: &gr.months,
            src_day: &gr.days,
            has_time: l2r.has_time,
            sub_days,
            la,
            ta,
            lm,
            tm,
            ld,
            td,
            err,
        }) {
            Ok(true) => {}
            Ok(false) => return SiftStatus::Ok,
            Err(st) => return st,
        }
        if l2r.dual_excl && !gr.excl.is_null() {
            let gex = &*gr.excl;
            if gex.all.row_count > 0 {
                if l2r.excl.is_null() {
                    return SiftStatus::Ok;
                }
                let lex = &mut *l2r.excl;
                let (mut le_mo, mut le_day, mut te_mo, mut te_day) = (*le, *le, *te, *te);
                let res = sub_cube_time_tables(SubCubeTimeTablesArgs {
                    dst_all: &mut lex.all,
                    dst_mo: &mut lex.months,
                    dst_day: &mut lex.days,
                    src_all: &gex.all,
                    src_mo: &gex.months,
                    src_day: &gex.days,
                    has_time: l2r.has_time,
                    sub_days,
                    la: le,
                    ta: te,
                    lm: &mut le_mo,
                    tm: &mut te_mo,
                    ld: &mut le_day,
                    td: &mut te_day,
                    err,
                });
                le.leaves = mm_or(le.leaves, mm_or(le_mo.leaves, le_day.leaves));
                le.float_leaves = mm_or(
                    le.float_leaves,
                    mm_or(le_mo.float_leaves, le_day.float_leaves),
                );
                le.groups = mm_or(le.groups, mm_or(le_mo.groups, le_day.groups));
                le.float_groups = mm_or(
                    le.float_groups,
                    mm_or(le_mo.float_groups, le_day.float_groups),
                );
                le.time_lost |= le_mo.time_lost || le_day.time_lost;
                *te |= te_mo || te_day;
                match res {
                    Ok(true) => {}
                    Ok(false) => return SiftStatus::Ok,
                    Err(st) => return st,
                }
            }
        }
        *ok_out = true;
        SiftStatus::Ok
    }
}
struct SubCubeTimeTablesArgs<'a0, 'a1, 'a2, 'a3, 'a4, 'a5, 'a6, 'a7, 'a8, 'a9, 'a10, 'a11, 'a12> {
    dst_all: &'a0 mut SiftScopeCubeAccC,
    dst_mo: &'a1 mut SiftScopeMonthTableC,
    dst_day: &'a2 mut SiftScopeDayTableC,
    src_all: &'a3 SiftScopeCubeAccC,
    src_mo: &'a4 SiftScopeMonthTableC,
    src_day: &'a5 SiftScopeDayTableC,
    has_time: bool,
    sub_days: bool,
    la: &'a6 mut SiftScopeSubLossC,
    ta: &'a7 mut bool,
    lm: &'a8 mut SiftScopeSubLossC,
    tm: &'a9 mut bool,
    ld: &'a10 mut SiftScopeSubLossC,
    td: &'a11 mut bool,
    err: &'a12 mut SiftErrBuf,
}
unsafe fn sub_cube_time_tables(
    SubCubeTimeTablesArgs {
        dst_all,
        dst_mo,
        dst_day,
        src_all,
        src_mo,
        src_day,
        has_time,
        sub_days,
        la,
        ta,
        lm,
        tm,
        ld,
        td,
        err,
    }: SubCubeTimeTablesArgs<'_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_, '_>,
) -> Result<bool, SiftStatus> {
    unsafe {
        if dst_all.row_count < src_all.row_count {
            return Ok(false);
        }
        sub_cube_proj(dst_all, src_all, la, false, err)?;
        if la.time_lost {
            *ta = true;
        }
        if has_time {
            if !sub_month_table(dst_mo, src_mo, lm, Some(tm), false, err)? {
                return Ok(false);
            }
            if sub_days {
                if !sub_day_table(dst_day, src_day, ld, Some(td), false) {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}
