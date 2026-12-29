use crate::f2::cube::abi::{
    KeyAccC, NodeRecC, SIFT_L1_ALL_PURE, SIFT_L1_FULL_SHAPE, SIFT_L1_HAS_IMPURE, SiftScopeL1NodeC,
    SiftScopeMonthTableC, SiftScopeShapeC, StringInfoDataC, sift_f2a_l1_encode_full_ex,
    sift_f2a_mcxt_mem_allocated, sift_f2a_sbld_append_node, sift_f2a_sbld_bump_l1_flushes,
    sift_f2a_sbld_ensure_excl, sift_f2a_sbld_l1_info, sift_f2a_sbld_l1_materialize,
    sift_f2a_scpool_append, sift_f2a_scpool_len,
};
use crate::f2::cube::common::SIFT_EXT_TOP2_MIN_ROWS;
use crate::f2::cube::cube::{
    scube_merge_inner, sift_rs_f2a_scube_init_group, sift_rs_f2a_smonth_merge, sift_scube_clear,
    sift_scube_free, sift_smonth_clear, sift_smonth_free, sift_smonth_sort,
};
use crate::f2::cube::dayblock::{
    sift_rs_f2a_sday_merge, sift_rs_f2a_smonth_from_days, sift_sday_clear, sift_sday_free,
};
use crate::f2::cube::dirty::meas_only_shape;
use crate::f2::cube::{palloc, pfree};
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_abi::SiftStatus;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::zero::FromZeros;
const SIFT_EXT_TOP2_KEY_ROWS: u64 = 4096;
#[inline]
const fn ext_top2_key_min(row_count: u64) -> u32 {
    if row_count >= SIFT_EXT_TOP2_KEY_ROWS {
        SIFT_EXT_TOP2_MIN_ROWS
    } else {
        0
    }
}
#[inline]
fn months_cover(months: &SiftScopeMonthTableC, rows: u64) -> bool {
    let mut in_months = 0u64;
    for i in 0..(months.n as usize) {
        in_months += unsafe { (*months.e.add(i)).cube.row_count };
    }
    in_months == rows
}
#[inline]
unsafe fn excl_acc_free(e: &mut *mut crate::f2::cube::abi::KeyExclAccC) {
    if !(*e).is_null() {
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
sift_pg_base::from_zeros!(SbldL1Info);
unsafe fn sbld_l1_info(b: *mut crate::cube::abi::RustScopeBuild) -> SbldL1Info {
    unsafe {
        let mut info: SbldL1Info = FromZeros::new_zeroed();
        info.time_leaf = -1;
        let SbldL1Info {
            shape,
            time_leaf,
            l1_meas_only,
            l1_full_shape,
            no_opt_streams,
            acc_cx,
            acc_limit,
            l1pool,
        } = &mut info;
        sift_f2a_sbld_l1_info(
            b,
            shape,
            &mut *time_leaf,
            &mut *l1_meas_only,
            &mut *l1_full_shape,
            &mut *no_opt_streams,
            &mut *acc_cx,
            &mut *acc_limit,
            &mut *l1pool,
        );
        info
    }
}
pub unsafe fn sift_rs_f2a_sbld_encode_l1_node(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    n: *mut NodeRecC,
    blk: &mut StringInfoDataC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let SbldL1Info {
            shape,
            time_leaf,
            l1_meas_only,
            l1_full_shape,
            no_opt_streams,
            ..
        } = sbld_l1_info(b);
        let l1_shape = if l1_meas_only {
            meas_only_shape(shape)
        } else {
            shape
        };
        let roll_day_to_month = time_leaf >= 0
            && (l1_meas_only || (shape.ndims == 0 && shape.nrollups == 0 && shape.ndsets == 0));
        let (kr, nr, blkr) = {
            ptr::write_bytes(n, 0, 1);
            let br = &mut *blk;
            br.data = palloc(1024, false).cast::<c_char>();
            br.len = 0;
            br.maxlen = 1024;
            br.cursor = 0;
            if !br.data.is_null() {
                *br.data = 0;
            }
            (&mut *k, &mut *n, br)
        };
        let has_members = !kr.members_unknown;
        let excl = !kr.l1_excl.is_null() && { (*kr.l1_excl).all.row_count > 0 };
        nr.d.flags = if kr.impure {
            SIFT_L1_HAS_IMPURE
        } else {
            SIFT_L1_ALL_PURE
        };
        if l1_full_shape {
            nr.d.flags |= SIFT_L1_FULL_SHAPE;
        }
        nr.d.member_lo = kr.mlo;
        nr.d.member_hi = kr.mhi;
        nr.d.member_count = kr.mcount;
        if has_members && kr.nmembers > 0 {
            kr.nmembers = crate::f2::cube::sort_dedup_i64(
                opt_slice_mut(kr.members, kr.nmembers as usize),
                kr.nmembers,
            );
        }
        sift_f2a_sbld_l1_materialize(&mut *b, &mut *k)?;
        if roll_day_to_month && kr.l1_days.n > 0 {
            sift_rs_f2a_smonth_from_days(&mut kr.l1_months, l1_shape, &kr.l1_days)?;
        }
        if excl && l1_meas_only {
            let ex = &mut *kr.l1_excl;
            if ex.days.n > 0 {
                sift_rs_f2a_smonth_from_days(&mut ex.months, l1_shape, &ex.days)?;
            }
        }
        sift_smonth_sort(&kr.l1_months);
        let (ex_all, ex_mo, ex_day) = if excl {
            let ex = &*kr.l1_excl;
            (
                ptr::from_ref(&ex.all),
                ptr::from_ref(&ex.months),
                ptr::from_ref(&ex.days),
            )
        } else {
            (ptr::null(), ptr::null(), ptr::null())
        };
        let top2_min = if no_opt_streams {
            2u32
        } else {
            ext_top2_key_min(kr.l1_all.row_count)
        };
        sift_f2a_l1_encode_full_ex(
            blkr,
            &mut nr.d,
            kr.refs.as_ptr(),
            u32::from(kr.nrefs),
            if has_members { kr.members } else { ptr::null() },
            if has_members { kr.nmembers } else { 0 },
            ptr::null(),
            0,
            &kr.l1_all,
            &kr.l1_months,
            &kr.l1_days,
            ex_all,
            ex_mo,
            ex_day,
            top2_min,
        )?;
        if time_leaf >= 0 && !months_cover(&kr.l1_months, nr.d.row_count) {
            kr.has_null_time = true;
        }
        nr.block_len = blkr.len as u32;
        nr.pm_ord = kr.ord;
        nr.first_arrival = kr.first_arrival;
        nr.part_id = kr.open_part_id;
        nr.part_gen = kr.open_part_gen;
        sift_f2a_sbld_bump_l1_flushes(&mut *b);
        kr.member_total += u64::from(nr.d.member_count);
        Ok(())
    }
}
pub unsafe fn sift_sbld_release_open_l1(k: *mut KeyAccC) {
    unsafe {
        let kr = &mut *k;
        sift_scube_free(&mut kr.l1_all);
        sift_smonth_free(&mut kr.l1_months);
        sift_sday_free(&mut kr.l1_days);
        excl_acc_free(&mut kr.l1_excl);
        pfree(kr.l1_rows.data);
        ptr::write_bytes(&mut kr.l1_rows, 0, 1);
        pfree(kr.members);
        kr.members = ptr::null_mut();
        kr.nmembers = 0;
        kr.capmembers = 0;
        kr.nrefs = 0;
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
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let SbldL1Info {
            shape,
            l1_meas_only,
            ..
        } = sbld_l1_info(b);
        let kr = &mut *k;
        let excl = !kr.l1_excl.is_null() && { (*kr.l1_excl).all.row_count > 0 };
        if excl {
            crate::try_status!(crate::status_of(err, sift_f2a_sbld_ensure_excl(b, k)));
        }
        if !l1_meas_only {
            crate::try_status!(crate::status_of(
                err,
                scube_merge_inner(&mut kr.l2_all, &kr.l1_all, ptr::null())
            ));
            if excl {
                crate::try_status!(crate::status_of(
                    err,
                    scube_merge_inner(&mut (*kr.excl).all, &(*kr.l1_excl).all, ptr::null())
                ));
            }
        }
        if kr.l2_from_l1 {
            return SiftStatus::Ok;
        }
        if !l1_meas_only {
            crate::try_status!(crate::status_of(
                err,
                sift_rs_f2a_smonth_merge(&mut kr.l2_months, shape, &kr.l1_months, ptr::null())
            ));
        }
        crate::try_status!(crate::status_of(
            err,
            sift_rs_f2a_sday_merge(&mut kr.l2_days, shape, &kr.l1_days, ptr::null())
        ));
        if excl {
            if !l1_meas_only {
                crate::try_status!(crate::status_of(
                    err,
                    sift_rs_f2a_smonth_merge(
                        &mut (*kr.excl).months,
                        shape,
                        &(*kr.l1_excl).months,
                        ptr::null()
                    )
                ));
            }
            return crate::status_of(
                err,
                sift_rs_f2a_sday_merge(
                    &mut (*kr.excl).days,
                    shape,
                    &(*kr.l1_excl).days,
                    ptr::null(),
                ),
            );
        }
        SiftStatus::Ok
    })
}
pub unsafe fn sift_rs_f2a_sbld_flush_l1(
    b: *mut crate::cube::abi::RustScopeBuild,
    k: *mut KeyAccC,
    release: bool,
) -> Result<(), sift_host::SiftError> {
    crate::call_host_ptr(|err| unsafe {
        let kr = &mut *k;
        if kr.nrefs == 0 {
            return SiftStatus::Ok;
        }
        let SbldL1Info {
            shape,
            l1_meas_only,
            acc_cx,
            acc_limit,
            l1pool,
            ..
        } = sbld_l1_info(b);
        let l1_shape = if l1_meas_only {
            meas_only_shape(shape)
        } else {
            shape
        };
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
        let mut blk = StringInfoDataC::default();
        let st = crate::status_of(err, sift_rs_f2a_sbld_encode_l1_node(b, k, &mut n, &mut blk));
        if !st.is_ok() {
            pfree(blk.data);
            return st;
        }
        let st = crate::status_of(err, sift_rs_f2a_sbld_fold_l1_to_l2(b, k));
        if !st.is_ok() {
            pfree(blk.data);
            return st;
        }
        let allocd = sift_f2a_mcxt_mem_allocated(acc_cx, true);
        let st = crate::status_of(
            err,
            open_node_reset(kr, l1_shape, release || allocd > acc_limit / 2),
        );
        if !st.is_ok() {
            pfree(blk.data);
            return st;
        }
        n.block_off = sift_f2a_scpool_len(l1pool);
        let st = crate::status_of(
            err,
            sift_f2a_scpool_append(l1pool, blk.data.cast(), blk.len as u64),
        );
        pfree(blk.data);
        crate::try_status!(st);
        let _ = size_of::<NodeRecC>();
        crate::status_of(err, sift_f2a_sbld_append_node(&mut *b, &n))
    })
}
