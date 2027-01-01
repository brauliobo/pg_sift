use crate::cube::common::pg_bytes;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::{
    KeyAccC, NodeRecC, SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_IMPURE, SiftScopeL1NodeC,
    SiftScopeMonthTableC, SiftScopeShapeC, sift_f2a_bld_mem_used, sift_f2a_l1_encode_full_ex,
    sift_f2a_mcxt_mem_allocated, sift_f2a_sbld_append_node, sift_f2a_sbld_bump_l1_flushes, sift_f2a_sbld_ensure_excl,
    sift_f2a_sbld_l1_materialize,
};
use crate::f2::cube::common::SIFT_EXT_TOP2_MIN_ROWS;
use crate::f2::cube::cube::{
    scube_merge_inner, sift_rs_f2a_scube_init_group, sift_rs_f2a_smonth_merge, sift_scube_clear, sift_scube_free,
    sift_smonth_clear, sift_smonth_free, sift_smonth_sort,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days, sift_sday_clear, sift_sday_free,
};
use crate::f2::cube::dirty::meas_only_shape;
use crate::f2::cube::evict::{bld_view, step_note};
use crate::f2::cube::pfree;
use core::ptr;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::pg::PgBytes;

const SIFT_EXT_TOP2_KEY_ROWS: u64 = 4096;
#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= SIFT_EXT_TOP2_KEY_ROWS { SIFT_EXT_TOP2_MIN_ROWS } else { 0 }
}
#[inline]
fn months_cover(months: &SiftScopeMonthTableC, rows: u64) -> bool {
    let mut in_months = 0u64;
    for i in 0..(months.n as usize) {
        in_months += unsafe { sift_pg_base::guard::opt_slice(months.e, months.n as usize)[i].cube.row_count };
    }
    in_months == rows
}
#[inline]
unsafe fn excl_acc_free(e: &mut *mut crate::f2::cube::abi::KeyExclAccC) {
    if !e.is_null() {
        unsafe {
            let ex = &mut **e;
            sift_scube_free(&mut ex.all);
            sift_smonth_free(&mut ex.months);
            sift_sday_free(&mut ex.days);
            pfree(*e);
        }
        *e = ptr::null_mut();
    }
}
struct SbldL1Info {
    shape: SiftScopeShapeC,
    time_leaf: i16,
    l1_meas_only: bool,
    l1_full_shape: bool,
    no_opt_streams: bool,
    acc_cx: *mut sift_abi::HostMemCtx,
    acc_limit: usize,
    l1pool: *mut crate::cube::abi::SiftScopePoolC,
}

fn sbld_l1_info(b: &mut crate::cube::abi::RustScopeBuild) -> SbldL1Info {
    SbldL1Info {
        shape: b.spec.shape,
        time_leaf: b.spec.time_leaf,
        l1_meas_only: (b.spec.flags & crate::cube::abi::SIFT_SMETA_L1_MEAS_ONLY) != 0 && !b.spec.l1_full_shape,
        l1_full_shape: b.spec.l1_full_shape,
        no_opt_streams: b.spec.no_opt_streams,
        acc_cx: b.acc_cx,
        acc_limit: b.acc_limit,
        l1pool: &raw mut b.l1pool,
    }
}
pub(crate) unsafe fn sift_rs_f2a_sbld_encode_l1_node<'a>(
    b: &mut crate::cube::abi::RustScopeBuild,
    k: &mut KeyAccC,
    n: &mut NodeRecC,
) -> Result<PgBytes<'a>, sift_host::SiftError> {
    unsafe {
        let SbldL1Info { shape, time_leaf, l1_meas_only, l1_full_shape, no_opt_streams, .. } = sbld_l1_info(b);
        let l1_shape = if l1_meas_only { meas_only_shape(shape) } else { shape };
        let roll_day_to_month =
            time_leaf >= 0 && (l1_meas_only || (shape.ndims == 0 && shape.nrollups == 0 && shape.ndsets == 0));
        *n = sift_pg_base::zero::FromZeros::new_zeroed();
        let mut blk = pg_bytes(1024)?;
        let nr = &mut *n;
        let has_members = !k.members_unknown;
        let excl = !k.l1_excl.is_null() && { (&*k.l1_excl).all.row_count > 0 };
        nr.d.flags = if k.impure { SIFT_L1_HAS_IMPURE } else { SIFT_L1_ALL_PURE };
        if l1_full_shape {
            nr.d.flags |= SIFT_L1_FULL_SHAPE;
        }
        nr.d.member_lo = k.mlo;
        nr.d.member_hi = k.mhi;
        nr.d.member_count = k.mcount;
        if has_members && k.nmembers > 0 {
            k.nmembers = sift_abi::sorted::sort_dedup(opt_slice_mut(k.members, k.nmembers as usize)) as u32;
        }
        sift_f2a_sbld_l1_materialize(b, k)?;
        if roll_day_to_month && k.l1_days.n > 0 {
            sift_rs_f2a_smonth_from_days(&mut k.l1_months, l1_shape, &k.l1_days)?;
        }
        if excl && l1_meas_only {
            let ex = &mut *k.l1_excl;
            if ex.days.n > 0 {
                sift_rs_f2a_smonth_from_days(&mut ex.months, l1_shape, &ex.days)?;
            }
        }
        sift_smonth_sort(&k.l1_months);
        let (ex_all, ex_mo, ex_day) = if excl {
            let ex = &*k.l1_excl;
            (ptr::from_ref(&ex.all), ptr::from_ref(&ex.months), ptr::from_ref(&ex.days))
        } else {
            (ptr::null(), ptr::null(), ptr::null())
        };
        let top2_min = if no_opt_streams { 2u32 } else { ext_top2_key_min(k.l1_all.row_count) };
        sift_f2a_l1_encode_full_ex(
            &mut blk,
            &mut nr.d,
            k.refs.as_ptr(),
            u32::from(k.nrefs),
            if has_members { k.members } else { ptr::null() },
            if has_members { k.nmembers } else { 0 },
            ptr::null(),
            0,
            &k.l1_all,
            &k.l1_months,
            &k.l1_days,
            ex_all,
            ex_mo,
            ex_day,
            top2_min,
        )?;
        if time_leaf >= 0 && !months_cover(&k.l1_months, nr.d.row_count) {
            k.has_null_time = true;
        }
        nr.block_len = blk.len() as u32;
        nr.pm_ord = k.ord;
        nr.first_arrival = k.first_arrival;
        nr.part_id = k.open_part_id;
        nr.part_gen = k.open_part_gen;
        sift_f2a_sbld_bump_l1_flushes(b);
        k.member_total += u64::from(nr.d.member_count);
        Ok(blk)
    }
}
pub unsafe fn sift_sbld_release_open_l1(k: &mut KeyAccC) {
    unsafe {
        sift_scube_free(&mut k.l1_all);
        sift_smonth_free(&mut k.l1_months);
        sift_sday_free(&mut k.l1_days);
        excl_acc_free(&mut k.l1_excl);
        pfree(k.l1_rows.data);
        k.l1_rows = sift_pg_base::zero::FromZeros::new_zeroed();
        pfree(k.members);
        k.members = ptr::null_mut();
        k.nmembers = 0;
        k.capmembers = 0;
        k.nrefs = 0;
    }
}
pub unsafe fn sift_sbld_release_written(k: &mut KeyAccC) {
    unsafe {
        sift_scube_free(&mut k.l2_all);
        excl_acc_free(&mut k.excl);
    }
}
unsafe fn open_node_reset(
    kr: &mut KeyAccC,
    l1_shape: SiftScopeShapeC,
    release: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        kr.first_arrival = kr.narrivals;
        kr.nrefs = 0;
        kr.impure = false;
        kr.mcount = 0;
        kr.nmembers = 0;
        kr.members_unknown = false;
        if !release {
            sift_scube_clear(&mut kr.l1_all);
            sift_smonth_clear(&mut kr.l1_months);
            sift_sday_clear(&mut kr.l1_days);
            kr.l1_rows.len = 0;
            if !kr.l1_excl.is_null() {
                let ex = &mut *kr.l1_excl;
                sift_scube_clear(&mut ex.all);
                sift_smonth_clear(&mut ex.months);
                sift_sday_clear(&mut ex.days);
            }
            return Ok(());
        }
        sift_sbld_release_open_l1(kr);
        sift_rs_f2a_scube_init_group(&mut kr.l1_all, l1_shape)
    }
}
pub unsafe fn sift_rs_f2a_sbld_fold_l1_to_l2(
    b: &mut crate::cube::abi::RustScopeBuild,
    k: &mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldL1Info { shape, l1_meas_only, .. } = sbld_l1_info(b);
        let excl = !k.l1_excl.is_null() && { (&*k.l1_excl).all.row_count > 0 };
        if excl {
            sift_f2a_sbld_ensure_excl(b, k)?;
        }
        if !l1_meas_only {
            scube_merge_inner(&mut k.l2_all, &k.l1_all)?;
            if excl {
                scube_merge_inner(&mut (&mut *k.excl).all, &(&*k.l1_excl).all)?;
            }
        }
        if k.l2_from_l1 {
            return Ok(());
        }
        if !l1_meas_only {
            sift_rs_f2a_smonth_merge(&mut k.l2_months, shape, &k.l1_months)?;
        }
        sift_rs_f2a_sday_merge(&mut k.l2_days, shape, &k.l1_days)?;
        if excl {
            if !l1_meas_only {
                sift_rs_f2a_smonth_merge(&mut (&mut *k.excl).months, shape, &(&*k.l1_excl).months)?;
            }
            return sift_rs_f2a_sday_merge(&mut (&mut *k.excl).days, shape, &(&*k.l1_excl).days);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_sbld_flush_l1(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: &mut KeyAccC,
    release: bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if k.nrefs == 0 {
            return Ok(());
        }
        let SbldL1Info { shape, l1_meas_only, acc_cx, acc_limit, l1pool, .. } = sbld_l1_info(&mut *b);
        let l1_shape = if l1_meas_only { meas_only_shape(shape) } else { shape };
        let mut n = NodeRecC {
            d: SiftScopeL1NodeC::default(),
            pm_ord: 0,
            block_len: 0,
            block_off: 0,
            first_arrival: 0,
            pad: 0,
            part_id: 0,
            part_gen: 0,
        };
        let from = sift_f2a_bld_mem_used(b);
        let blk = sift_rs_f2a_sbld_encode_l1_node(&mut *b, k, &mut n)?;
        sift_rs_f2a_sbld_fold_l1_to_l2(&mut *b, k)?;
        step_note(b, &mut *bld_view(&mut *b).write_max, from);
        let allocd = sift_f2a_mcxt_mem_allocated(sift_pg_base::pg::context(acc_cx), true);
        open_node_reset(k, l1_shape, release || allocd > acc_limit / 2)?;
        n.block_off = (*l1pool).len;
        (*l1pool).append(blk.as_slice())?;
        drop(blk);
        sift_f2a_sbld_append_node(&mut *b, &n)
    }
}
