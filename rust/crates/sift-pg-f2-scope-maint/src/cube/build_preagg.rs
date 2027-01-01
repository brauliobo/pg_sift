use crate::cube::gran_source::in_context;
use crate::f2::cube::abi::{
    KeyAccC, SIFT_SCOPE_INLINE_SCAN, SIFT_SCOPE_L1_CAP, SIFT_SCOPE_NO_MONTH, SIFT_SCOPE_PURE_GRANULE,
    SIFT_SCOPE_RDIMS_CAP, SIFT_SLA_BINS, SIFT_SMETA_CLUSTERED_11, SIFT_SMETA_CLUSTERED_PP, SIFT_SMETA_DUAL_EXCL,
    SIFT_SMETA_MULTISET, SIFT_SMETA_NULL_FILTERED, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeDimC,
    SiftScopeGranCubeC, SiftScopeGranHeadC, SiftScopeGranMaskC, SiftScopeMonthTableC, SiftScopePreaggCellC,
    SiftScopeShapeC, SiftScopeZoneC, sift_f2a_mcxt_reset, sift_f2a_sbld_preagg_em_add,
    sift_f2a_sbld_preagg_finish_part, sift_f2a_sbld_preagg_fold_key, sift_f2a_sbld_preagg_mpost_note,
    sift_f2a_sbld_preagg_part_switch, sift_f2a_sbld_preagg_prepare_part, sift_f2a_sbld_preagg_ref_append,
};
use crate::f2::cube::build_l1::sift_rs_f2a_sbld_flush_l1;
use crate::f2::cube::cube::{
    scope_month_of, scube_init_inner, sift_rs_f2a_smonth_merge_cube, sift_scube_clear, sift_scube_free,
    sift_smonth_clear, sift_smonth_free, sift_smonth_init,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_sday_merge_cube, sift_scope_day_of, sift_sday_clear, sift_sday_free, sift_sday_init,
};
use crate::f2::cube::dim::sift_sdim_group_for;
use crate::f2::cube::dirty::{mm_test, sift_scube_set_time};
use crate::f2::cube::extrema::{ext_merge2_raw, rec_cnt_mut, shape_bin_ord};
use crate::f2::cube::heap::sift_topk_invalidate;
use crate::f2::cube::pairmap::{spm_next_res, spm_owners_res};
use crate::f2::cube::topk::sift_rs_f2a_mmap_add;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::zero::FromZeros;
use sift_pg_f2_storage::storage::cube::core::{SiftScopeListMeasuresC, SiftScopeMapMeasuresC};
use std::collections::HashMap;
struct TouchedKey {
    ord: u32,
    months: Vec<i32>,
}
struct PreaggPartCtx<'a> {
    b: &'a mut crate::cube::abi::RustScopeBuild,
    mask: Option<&'a SiftScopeGranMaskC>,
    shape: SiftScopeShapeC,
    nrings: u32,
    key_shard_n: u32,
    key_shard_id: u32,
    base_gidx: u32,
    want_em: bool,
    has_time: bool,
    dset_filter_meas: i32,
    cell_cube: SiftScopeCubeAccC,
    cell_months: SiftScopeMonthTableC,
    cell_days: SiftScopeDayTableC,
    touched: Vec<TouchedKey>,
    touched_map: HashMap<u32, usize>,
}
#[inline]
fn key_in_shard(shard_n: u32, shard_id: u32, ord: u32) -> bool {
    shard_n <= 1 || (ord % shard_n) == shard_id
}
#[inline]
fn em_in_shard(shard_n: u32, shard_id: u32, member: i64) -> bool {
    shard_n <= 1 || ((member as u64) % u64::from(shard_n)) == u64::from(shard_id)
}
fn key_takes_part(ctx: &PreaggPartCtx<'_>, ord: u32) -> bool {
    unsafe {
        if !key_in_shard(ctx.key_shard_n, ctx.key_shard_id, ord) {
            return false;
        }
        let Some(mask) = ctx.mask else { return true };
        if ctx.base_gidx >= mask.all_lo && ctx.base_gidx < mask.all_hi {
            return true;
        }
        let offsets = sift_pg_base::guard::opt_slice(mask.off.add(ord as usize), 2);
        let (lo, hi) = (offsets[0], offsets[1]);
        sift_pg_base::guard::opt_slice(mask.gidx.add(lo as usize), (hi - lo) as usize)
            .binary_search(&ctx.base_gidx)
            .is_ok()
    }
}
unsafe fn mask_aligns_part(mask: Option<&SiftScopeGranMaskC>, nkeys: u32, base_gidx: u32, ngranules: u32) -> bool {
    unsafe {
        let Some(&SiftScopeGranMaskC { all_lo, all_hi, off, gidx }) = mask else { return true };
        let end_gidx = base_gidx + ngranules;
        if base_gidx >= all_lo && end_gidx <= all_hi {
            return true;
        }
        if all_lo < end_gidx && all_hi > base_gidx {
            return false;
        }
        for pair in sift_pg_base::guard::opt_slice(off, nkeys as usize + 1).windows(2) {
            let (start, end) = (pair[0], pair[1]);
            let granules = sift_pg_base::guard::opt_slice(gidx.add(start as usize), end.saturating_sub(start) as usize);
            let lo = granules.partition_point(|&g| g < base_gidx);
            let Some(&v_lo) = granules.get(lo) else {
                continue;
            };
            if v_lo >= end_gidx {
                continue;
            }
            if v_lo != base_gidx
                || lo + ngranules as usize > granules.len()
                || granules[lo + ngranules as usize - 1] != end_gidx - 1
            {
                return false;
            }
        }
        true
    }
}
fn fill_cell_group(
    sh: &SiftScopeShapeC,
    dim: &mut SiftScopeDimC,
    key: &[i64],
    cell: &SiftScopePreaggCellC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(at) = sift_sdim_group_for(sh, dim, key)? else { return Ok(()) };
        let rec = crate::cube::extrema::dim_rec(sh, dim, at);
        let nk = u32::from(dim.nk);
        let (gm, ge, gb) = crate::f2::cube::cube::ops::rec_agg_ptrs(sh, rec, nk);
        *rec_cnt_mut(rec, nk) += cell.row_count;
        let n = usize::from(sh.nmeas);
        let measures = sift_pg_base::guard::opt_slice_mut(gm, n);
        let extrema = sift_pg_base::guard::opt_slice_mut(ge, n);
        for (mi, (gm_m, la)) in measures.iter_mut().zip(&cell.leaf).enumerate() {
            let (m, nn) = (mi as u32, cell.row_count - la.nnull);
            if !extrema.is_empty() && nn > 0 {
                let ge_m = &mut extrema[mi];
                ext_merge2_raw(
                    mm_test(sh.float_meas, m),
                    gm_m.nn > 0,
                    true,
                    &mut ge_m.min,
                    &mut ge_m.max,
                    &mut ge_m.min_cnt,
                    &mut ge_m.max_cnt,
                    &mut ge_m.min2_pack,
                    &mut ge_m.max2_pack,
                    la.min,
                    la.max,
                    0,
                    0,
                    0,
                    0,
                );
            }
            gm_m.nn += nn;
            if mm_test(sh.float_meas, m) {
                gm_m.val.sum_f += la.sum_f;
            } else {
                {
                    let a = (gm_m.val.sum.lo as u128) | ((gm_m.val.sum.hi as u128) << 64);
                    let b = (la.sum.lo as u128) | ((la.sum.hi as u128) << 64);
                    let s = a.wrapping_add(b);
                    gm_m.val.sum.lo = s as u64;
                    gm_m.val.sum.hi = (s >> 64) as u64;
                }
            }
            if !gb.is_null() && mm_test(sh.bin_meas, m) && (la.zflags & SIFT_SLA_BINS) != 0 {
                let ord = shape_bin_ord(sh, m) as usize;
                let gbo =
                    &mut sift_pg_base::guard::opt_slice_mut(gb, crate::cube::extrema::shape_nbins(sh) as usize)[ord];
                for b in 0..5 {
                    gbo.bin_n[b] += la.bin_n[b];
                }
            }
        }
    }
    Ok(())
}
fn fill_cell_cube(
    ar: &mut SiftScopeCubeAccC,
    cell: &SiftScopePreaggCellC,
    has_time: bool,
    dset_filter_meas: i32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let sh = ar.shape;
        sift_scube_clear(ar);
        ar.row_count = cell.row_count;
        if has_time && cell.has_time {
            sift_scube_set_time(ar, cell.time, cell.time, cell.row_count, cell.row_count, cell.row_count);
        }
        let n = sh.nmeas as usize;
        sift_pg_base::guard::opt_slice_mut(ar.leaf, n).copy_from_slice(&cell.leaf[..n]);
        if sh.ndsets >= 1 {
            ar.append_dset(0, Some(&[cell.member]))?;
        }
        if sh.ndsets >= 2
            && dset_filter_meas >= 0
            && (dset_filter_meas as u32) < u32::from(sh.nmeas)
            && cell.row_count > cell.leaf[dset_filter_meas as usize].nnull
        {
            ar.append_dset(1, Some(&[cell.member]))?;
        }
        for d in 0..(sh.ndims as usize) {
            fill_cell_group(&sh, &mut ar.dim[d], &cell.dim[d..=d], cell)?;
        }
        for r in 0..(sh.nrollups as usize) {
            let mut rkey = [0i64; SIFT_SCOPE_RDIMS_CAP];
            for (j, slot) in rkey.iter_mut().enumerate().take(sh.rollup[r].nd as usize) {
                *slot = cell.dim[sh.rollup[r].dim[j] as usize];
            }
            fill_cell_group(&sh, &mut ar.rollup[r], &rkey[..sh.rollup[r].nd as usize], cell)?;
        }
    }
    Ok(())
}
unsafe fn add_preagg_cell(ctx: &mut PreaggPartCtx<'_>, cr: &SiftScopePreaggCellC) -> Result<(), sift_host::SiftError> {
    unsafe {
        if cr.row_count == 0 {
            return Ok(());
        }
        let _gran_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.b.gran_cx);
        fill_cell_cube(&mut ctx.cell_cube, cr, ctx.has_time, ctx.dset_filter_meas)?;
        let mut gc = SiftScopeGranCubeC { all: &ctx.cell_cube, months: ptr::null(), days: ptr::null() };
        let mut month_id = SIFT_SCOPE_NO_MONTH;
        if ctx.has_time && cr.has_time {
            month_id = scope_month_of(cr.time);
            let day_id = sift_scope_day_of(cr.time);
            sift_smonth_clear(&mut ctx.cell_months);
            sift_sday_clear(&mut ctx.cell_days);
            sift_rs_f2a_smonth_merge_cube(&mut ctx.cell_months, ctx.shape, month_id, &ctx.cell_cube)?;
            sift_rs_f2a_sday_merge_cube(&mut ctx.cell_days, ctx.shape, day_id, &ctx.cell_cube)?;
            gc.months = &ctx.cell_months;
            gc.days = &ctx.cell_days;
        }
        let _acc_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(ctx.b.acc_cx);
        if ctx.want_em && em_in_shard(ctx.key_shard_n, ctx.key_shard_id, cr.member) {
            let em_mo = if ctx.has_time && cr.has_time { month_id } else { SIFT_SCOPE_NO_MONTH };
            sift_f2a_sbld_preagg_em_add(ctx.b, cr.member, em_mo, &ctx.cell_cube)?;
        }
        let mut owners = crate::f2::cube::empty_owners();
        spm_owners_res(&*ctx.b.pm, cr.member, &mut owners)?;
        let mut ord = 0u32;
        loop {
            let mut more = false;
            spm_next_res(&mut owners, &mut ord, &mut more)?;
            if !more {
                break;
            }
            if !key_takes_part(ctx, ord) {
                continue;
            }
            let id = ctx.b.key_id(ord)?;
            let (tk_idx, added) = if let Some(&idx) = ctx.touched_map.get(&ord) {
                (idx, false)
            } else {
                let idx = ctx.touched.len();
                ctx.touched.push(TouchedKey { ord, months: Vec::new() });
                ctx.touched_map.insert(ord, idx);
                (idx, true)
            };
            if added {
                let k = ctx.b.key_ptr(id).as_mut();
                sift_f2a_sbld_preagg_part_switch(ctx.b, k)?;
                if k.nrefs > 0 {
                    sift_rs_f2a_sbld_flush_l1(ctx.b, k, false)?;
                }
                let ring_s = sift_pg_base::guard::opt_slice_mut(k.ring, ctx.nrings as usize);
                for q in 0..(ctx.nrings as usize) {
                    sift_topk_invalidate(&mut ring_s[q]);
                }
            }
            let k = ctx.b.key_ptr(id).as_mut();
            sift_f2a_sbld_preagg_fold_key(ctx.b, k, &gc, cr.member, !k.members_unknown)?;
            if ctx.has_time {
                if cr.has_time {
                    let months = &mut ctx.touched[tk_idx].months;
                    if !months.contains(&month_id) {
                        months.push(month_id);
                    }
                } else {
                    ctx.b.key_ptr(id).as_mut().has_null_time = true;
                }
            }
        }
        Ok(())
    }
}
fn key_members_overlap_zone(k: &KeyAccC, mz: &SiftScopeZoneC) -> bool {
    if !mz.has_min_max {
        return true;
    }
    if mz.max < k.mlo || mz.min > k.mhi {
        return false;
    }
    if k.members.is_null() || k.members_unknown {
        return true;
    }
    let s = unsafe { sift_pg_base::guard::opt_slice(k.members, k.nmembers as usize) };
    let lo = s.partition_point(|&v| v < mz.min);
    lo < s.len() && s[lo] <= mz.max
}
pub unsafe fn sift_rs_f2a_scope_build_try_preagg_part(
    b: &mut crate::cube::abi::RustScopeBuild,
    src: &crate::cube::abi::SiftScopeGranSourceC,
    base_gidx: u32,
    ngranules: u32,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        if ngranules == 0 || (ngranules as usize) > SIFT_SCOPE_L1_CAP {
            return Ok(false);
        }
        let spec = &b.spec;
        let shape = spec.shape;
        if !src.has_members()
            || (spec.flags
                & (SIFT_SMETA_NULL_FILTERED
                    | SIFT_SMETA_DUAL_EXCL
                    | SIFT_SMETA_CLUSTERED_11
                    | SIFT_SMETA_CLUSTERED_PP
                    | SIFT_SMETA_MULTISET))
                != 0
            || shape.ndsets > 2
            || spec.list_meas.as_ref().is_some_and(|m| m.n > 0)
        {
            return Ok(false);
        }
        let mask = b.mask.as_ref();
        let nkeys = (*b.pm).nkeys;
        if !mask_aligns_part(mask, nkeys, base_gidx, ngranules) {
            return Ok(false);
        }
        let dset_filter_meas = crate::host::sift_dset_filter_pick(
            spec.map_meas.cast::<SiftScopeMapMeasuresC>().as_ref(),
            spec.list_meas.cast::<SiftScopeListMeasuresC>().as_ref(),
        );
        let em_live = crate::f2::cube::ent_month_part::sift_em_live(b.em.as_ref());
        let (store_l0, row_filter) = (spec.store_l0, spec.row_filter);
        let (acc_cx, gran_cx) = (b.acc_cx, b.gran_cx);
        let caller_cx = sift_pg_base::pg::mcxt_current();
        let _caller_mcxt = sift_pg_base::pg::PgMcxtGuard::switch(acc_cx);
        sift_pg_base::pg::check_interrupts()?;
        sift_f2a_mcxt_reset(gran_cx);
        sift_f2a_sbld_preagg_prepare_part(b, sift_pg_base::pg::context(caller_cx), base_gidx);
        let run_res: Result<bool, sift_host::SiftError> = (|| {
            let caller = b.caller;
            let mut heads = [SiftScopeGranHeadC::default(); SIFT_SCOPE_L1_CAP];
            for (g, head) in heads.iter_mut().take(ngranules as usize).enumerate() {
                *head = in_context(caller, || src.head(base_gidx + (g as u32)))?;
                if head.nabsorbed != 0 {
                    return Ok(false);
                }
            }
            let want_em = em_live && mask.is_none_or(|m| base_gidx >= m.all_lo && base_gidx + ngranules <= m.all_hi);
            let _old_g = sift_pg_base::pg::PgMcxtGuard::switch(gran_cx);
            let mut cell_cube: SiftScopeCubeAccC = FromZeros::new_zeroed();
            let mut cell_months: SiftScopeMonthTableC = FromZeros::new_zeroed();
            let mut cell_days: SiftScopeDayTableC = FromZeros::new_zeroed();
            let init_res = scube_init_inner(&mut cell_cube, shape);
            if init_res.is_ok() {
                sift_smonth_init(&raw mut cell_months);
                sift_sday_init(&raw mut cell_days);
            }
            drop(_old_g);
            init_res?;
            let mut ctx = PreaggPartCtx {
                shape,
                nrings: b.nrings,
                key_shard_n: b.spec.key_shard_n,
                key_shard_id: b.spec.key_shard_id,
                base_gidx,
                want_em,
                has_time: b.spec.time_leaf >= 0,
                dset_filter_meas,
                mask,
                b,
                cell_cube,
                cell_months,
                cell_days,
                touched: Vec::new(),
                touched_map: HashMap::new(),
            };
            let granules = base_gidx..base_gidx + ngranules;
            let found = in_context(caller, || src.part_preagg(granules, &mut |cell| add_preagg_cell(&mut ctx, cell)));
            sift_scube_free(&mut ctx.cell_cube);
            sift_smonth_free(&mut ctx.cell_months);
            sift_sday_free(&mut ctx.cell_days);
            if !found? {
                if !ctx.touched.is_empty() {
                    return Err(crate::err_of(
                        SiftStatus::ErrInvariant,
                        "scope preagg part: part_preagg returned false after emitting cells",
                    ));
                }
                return Ok(false);
            }
            let PreaggPartCtx { touched, has_time, .. } = ctx;
            for (g, head) in heads.iter().take(ngranules as usize).enumerate() {
                sift_f2a_sbld_preagg_mpost_note(b, base_gidx + (g as u32), head)?;
            }
            for tk in &touched {
                let id = b.key_id(tk.ord)?;
                let kr = b.key_ptr(id).as_mut();
                if !kr.members.is_null() && !kr.members_unknown && kr.nmembers > 0 {
                    let s = sift_pg_base::guard::opt_slice_mut(kr.members, kr.nmembers as usize);
                    s.sort_unstable();
                    let mut w = 0usize;
                    for i in 0..s.len() {
                        if w == 0 || s[w - 1] != s[i] {
                            s[w] = s[i];
                            w += 1;
                        }
                    }
                    kr.nmembers = w as u32;
                }
                for (g, head) in heads.iter().take(ngranules as usize).enumerate() {
                    if head.nrows == 0 || !key_members_overlap_zone(kr, &head.member) {
                        continue;
                    }
                    if has_time {
                        let has_tz = head.time.has_min_max;
                        let mo_lo = if has_tz { scope_month_of(head.time.min) } else { 0 };
                        let mo_hi = if has_tz { scope_month_of(head.time.max) } else { 0 };
                        for &mo in &tk.months {
                            if !has_tz || (mo >= mo_lo && mo <= mo_hi) {
                                sift_rs_f2a_mmap_add(&mut kr.mmap, mo, kr.narrivals)?;
                            }
                        }
                    }
                    let slice = if !store_l0
                        && !row_filter
                        && head.member.has_min_max
                        && head.member.nnull == 0
                        && head.member.min == head.member.max
                    {
                        SIFT_SCOPE_PURE_GRANULE
                    } else {
                        SIFT_SCOPE_INLINE_SCAN
                    };
                    sift_f2a_sbld_preagg_ref_append(kr, base_gidx + (g as u32), slice);
                }
                if kr.nrefs > 0 {
                    sift_rs_f2a_sbld_flush_l1(b, kr, false)?;
                }
                let k = b.key_ptr(id).as_mut();
                crate::f2::cube::abi::sift_f2a_sbld_preagg_account(b, k)?;
            }
            Ok(true)
        })();
        let committed = matches!(run_res, Ok(true));
        sift_f2a_sbld_preagg_finish_part(b, ngranules, committed)?;
        run_res
    }
}
