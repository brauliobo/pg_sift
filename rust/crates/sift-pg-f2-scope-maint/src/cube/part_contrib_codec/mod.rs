use crate::f2::cube::abi::{
    SIFT_L2_PART_LOCAL, SIFT_PART_CONTRIB_MAGIC, SIFT_PCONTRIB_FLAG_BOUNDS, SIFT_SCOPE_NO_MONTH,
    SiftKeyExclC, SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeL1NodeC, SiftScopeL2RootC,
    SiftScopeMonthCellC, SiftScopeMonthTableC, SiftScopePartContribBlobHdrC,
    SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopeShapeC, sift_f2a_bytes_read, sift_f2a_l2_month_dir_off, sift_f2a_meta_pcontrib_info,
    sift_f2a_scope_excl_merge_key, sift_f2a_scope_key_cube, sift_f2a_scope_node_at,
    sift_f2a_scope_node_part_id, sift_f2a_section_len,
};
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube, sift_scube_free,
    sift_smonth_free, sift_smonth_init, sift_smonth_sort,
};
use crate::f2::cube::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2::cube::dayblock::{
    l1_excl_fold_inner, sift_rs_f2a_l1_days_read, sift_rs_f2a_l1_days_write,
    sift_rs_f2a_l1_excl_write, sift_sday_free, sift_sday_init, sift_sday_sort,
};
use crate::f2::cube::dirty::repair::sift_rs_f2a_scope_fold_node_days;
use sift_f2_cube::l1_dayindex::{
    SIFT_PCONTRIB_FLAG_DAY_MASK, encode_pcontrib_day_mask, pcontrib_day_mask_from_days,
};
use crate::f2::cube::native_v3_read::{v3_contrib_entry_at_inner, v3_contrib_span_inner};
use crate::f2::cube::wire::{put_pod, si_append};
use crate::f2::cube::{palloc, pfree};
use core::ffi::{c_char, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::zero::FromZeros;
pub(crate) mod decode;
pub(crate) use decode::*;
pub use decode::{
    sift_rs_f2a_pcontrib_fold_blob, sift_rs_f2a_pcontrib_key_range, sift_rs_f2a_pcontrib_read_hdr,
};
#[inline]
pub(crate) fn pcontrib_hdr_size(bh: &SiftScopePartContribBlobHdrC) -> u32 {
    size_of::<SiftScopePartContribBlobHdrC>() as u32
        + if (bh.flags & SIFT_PCONTRIB_FLAG_BOUNDS) != 0 {
            size_of::<SiftScopePartContribBoundsC>() as u32
        } else {
            0
        }
        + if (bh.flags & SIFT_PCONTRIB_FLAG_DAY_MASK) != 0 {
            size_of::<u64>() as u32
        } else {
            0
        }
}
#[inline]
fn shape_needs_pcontrib(shape: &SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}
fn fill_bounds(
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    b: &mut SiftScopePartContribBoundsC,
) -> bool {
    let mut have_m = false;
    let mut have_d = false;
    *b = SiftScopePartContribBoundsC {
        min_month: i32::MAX,
        max_month: i32::MIN,
        min_day: i32::MAX,
        max_day: i32::MIN,
        sub_blocks: 0,
        sub_span_bytes: 0,
    };
    let mut note_bound = |have: &mut bool, lo: &mut i32, hi: &mut i32, val: i32| {
        if !*have || val < *lo {
            *lo = val;
        }
        if !*have || val > *hi {
            *hi = val;
        }
        *have = true;
        b.sub_blocks += 1;
    };
    if !months.is_null() {
        let mr = unsafe { &*months };
        for me in unsafe { sift_pg_base::guard::opt_slice(mr.e, mr.n.max(0) as usize) } {
            if me.cube.row_count > 0 {
                note_bound(&mut have_m, &mut b.min_month, &mut b.max_month, me.month_id);
            }
        }
    }
    if !days.is_null() {
        let dr = unsafe { &*days };
        for de in unsafe { sift_pg_base::guard::opt_slice(dr.e, dr.n.max(0) as usize) } {
            if de.row_count > 0 {
                note_bound(&mut have_d, &mut b.min_day, &mut b.max_day, de.day_id);
            }
        }
    }
    have_m || have_d
}
pub unsafe fn sift_pcontrib_free_excl(ex: *mut *mut SiftKeyExclC) {
    if ex.is_null() {
        return;
    }
    unsafe {
        let p = *ex;
        if !p.is_null() {
            *ex = ptr::null_mut();
            crate::f2::cube::free_excl_tables(
                &mut (*p).all,
                None,
                &mut (*p).months,
                &mut (*p).days,
                p.cast(),
            );
        }
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_single_part_id(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        if r.is_null() {
            *out = 0;
            return Ok(());
        }
        let rr = &*r;
        if rr.l1_count == 0 {
            *out = 0;
            return Ok(());
        }
        let mut nd = SiftScopeL1NodeC::default();
        sift_f2a_scope_node_at(m, rr.l1_first, &mut nd)?;
        sift_f2a_scope_node_part_id(m, &nd, out)
    }
}
impl ColdTables {
    pub(crate) unsafe fn ensure(
        &mut self,
        shape: SiftScopeShapeC,
        has_time: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        unsafe { self.ensure_opts(shape, has_time, true, err) }
    }
    pub(crate) unsafe fn ensure_opts(
        &mut self,
        shape: SiftScopeShapeC,
        has_time: bool,
        need_days: bool,
        err: *mut SiftErrBuf,
    ) -> SiftStatus {
        if !self.all.is_null() {
            return SiftStatus::Ok;
        }
        let ap =
            unsafe { palloc(size_of::<SiftScopeCubeAccC>(), false) }.cast::<SiftScopeCubeAccC>();
        let st = unsafe { crate::status_of(err, scube_init_inner(ap, shape)) };
        if !st.is_ok() {
            unsafe { pfree(ap) };
            return st;
        }
        self.all = ap;
        if has_time {
            unsafe {
                let mp =
                    palloc(size_of::<SiftScopeMonthTableC>(), false).cast::<SiftScopeMonthTableC>();
                sift_smonth_init(mp);
                self.months = mp;
                if need_days {
                    let dp =
                        palloc(size_of::<SiftScopeDayTableC>(), false).cast::<SiftScopeDayTableC>();
                    sift_sday_init(dp);
                    self.days = dp;
                }
            }
        }
        SiftStatus::Ok
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_encode(
    all: *const SiftScopeCubeAccC,
    months: *const SiftScopeMonthTableC,
    days: *const SiftScopeDayTableC,
    excl_all: *const SiftScopeCubeAccC,
    excl_months: *const SiftScopeMonthTableC,
    excl_days: *const SiftScopeDayTableC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut hdr = SiftScopePartContribBlobHdrC::default();
        let mut bounds = SiftScopePartContribBoundsC::default();
        let has_bounds = fill_bounds(months, days, &mut bounds);
        let has_days = if days.is_null() { false } else { (*days).n > 0 };
        let day_mask = if has_days && has_bounds && bounds.min_day <= bounds.max_day {
            let dr = &*days;
            let slice = sift_pg_base::guard::opt_slice(dr.e, dr.n.max(0) as usize);
            Some(pcontrib_day_mask_from_days(
                bounds.min_day,
                slice
                    .iter()
                    .filter(|de| de.row_count > 0)
                    .map(|de| de.day_id),
            ))
        } else {
            None
        };
        hdr.flags = if has_bounds {
            SIFT_PCONTRIB_FLAG_BOUNDS
        } else {
            0
        } | if day_mask.is_some() {
            SIFT_PCONTRIB_FLAG_DAY_MASK
        } else {
            0
        };
        let mut buf = Vec::new();
        put_pod(&mut buf, &hdr);
        if has_bounds {
            put_pod(&mut buf, &bounds);
        }
        if let Some(mask) = day_mask {
            buf.extend_from_slice(&encode_pcontrib_day_mask(mask));
        }
        if !all.is_null() {
            let ar = &*all;
            if ar.row_count > 0 {
                let mut mrows = 0u64;
                let mut mn = 0u32;
                if !months.is_null() {
                    let mr = &*months;
                    mn = mr.n;
                    for i in 0..mr.n {
                        mrows += (*mr.e.add(i as usize)).cube.row_count;
                    }
                }
                if months.is_null() || mn == 0 || mrows != ar.row_count {
                    let mark = buf.len();
                    scube_write_ex_vec(&mut buf, ar, ptr::null_mut(), 2)?;
                    hdr.all_len = (buf.len() - mark) as u32;
                }
            }
        }
        if !months.is_null() {
            let mr = &*months;
            if mr.n > 0 {
                let mark = buf.len();
                for me in sift_pg_base::guard::opt_slice(mr.e, mr.n.max(0) as usize) {
                    if me.cube.row_count == 0 {
                        continue;
                    }
                    buf.extend_from_slice(&me.month_id.to_ne_bytes());
                    let len_pos = buf.len();
                    buf.extend_from_slice(&0u32.to_ne_bytes());
                    scube_write_ex_vec(&mut buf, &me.cube, ptr::null_mut(), 2)?;
                    let clen = (buf.len() - (len_pos + 4)) as u32;
                    buf[len_pos..len_pos + 4].copy_from_slice(&clen.to_ne_bytes());
                    hdr.nmonths += 1;
                }
                hdr.months_len = (buf.len() - mark) as u32;
            }
        }
        let has_excl = if excl_all.is_null() {
            false
        } else {
            (*excl_all).row_count > 0
        };
        let hdr_pos = crate::c::sift_host_stringinfo_len(out.cast()) as usize;
        si_append(out, &buf)?;
        if has_days {
            let mark = crate::c::sift_host_stringinfo_len(out.cast());
            sift_rs_f2a_l1_days_write(days, out)?;
            let end = crate::c::sift_host_stringinfo_len(out.cast());
            hdr.days_len = (end - mark) as u32;
        }
        if has_excl {
            let empty_days: SiftScopeDayTableC = FromZeros::new_zeroed();
            let empty_days = &empty_days;
            let ed = if excl_days.is_null() {
                empty_days as *const SiftScopeDayTableC
            } else {
                excl_days
            };
            let mark = crate::c::sift_host_stringinfo_len(out.cast());
            sift_rs_f2a_l1_excl_write(excl_all, excl_months, ed, out)?;
            let end = crate::c::sift_host_stringinfo_len(out.cast());
            hdr.excl_len = (end - mark) as u32;
        }
        let si = &*(out.cast::<crate::f2::cube::abi::StringInfoDataC>());
        let base = si.data.cast::<u8>().add(hdr_pos);
        ptr::copy_nonoverlapping(
            ptr::from_ref(&hdr).cast::<u8>(),
            base,
            size_of::<SiftScopePartContribBlobHdrC>(),
        );
        if has_bounds {
            bounds.sub_span_bytes = hdr.months_len + hdr.days_len;
            ptr::copy_nonoverlapping(
                ptr::from_ref(&bounds).cast::<u8>(),
                base.add(size_of::<SiftScopePartContribBlobHdrC>()),
                size_of::<SiftScopePartContribBoundsC>(),
            );
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f2a_pcontrib_encode_state_with_days(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    days: *mut SiftScopeDayTableC,
    excl: &mut *mut SiftKeyExclC,
    out: *mut crate::f2::cube::abi::StringInfoDataC,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_smonth_sort(months);
        if !days.is_null() {
            sift_sday_sort(days);
        }
        let ex = *excl;
        let (ea, em, ed) = if ex.is_null() {
            (ptr::null(), ptr::null(), ptr::null())
        } else {
            sift_sday_sort(&(*ex).days);
            (
                ptr::addr_of!((*ex).all),
                ptr::addr_of!((*ex).months),
                ptr::addr_of!((*ex).days),
            )
        };
        let st = sift_rs_f2a_pcontrib_encode(all, months, days, ea, em, ed, out.cast());
        sift_scube_free(all);
        sift_smonth_free(months);
        if !days.is_null() {
            sift_sday_free(days);
        }
        sift_pcontrib_free_excl(excl);
        st
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_encode_state(
    all: *mut SiftScopeCubeAccC,
    months: *mut SiftScopeMonthTableC,
    excl: &mut *mut SiftKeyExclC,
    out: *mut c_void,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        sift_rs_f2a_pcontrib_encode_state_with_days(
            all,
            months,
            ptr::null_mut(),
            excl,
            out.cast(),
        )
    }
}
#[derive(Default)]
pub(super) struct MetaPcontribInfo {
    pub(super) is_part_aligned: bool,
    pub(super) has_time: bool,
    pub(super) dual: bool,
    pub(super) l2_sec: *const crate::cube::abi::SiftScopeSectionC,
    pub(super) excl_len: u64,
}
pub(super) unsafe fn meta_pcontrib_info(
    m: *const crate::cube::abi::SiftScopeMetaC,
) -> MetaPcontribInfo {
    let mut info = MetaPcontribInfo::default();
    let MetaPcontribInfo {
        is_part_aligned,
        has_time,
        dual,
        l2_sec,
        excl_len,
    } = &mut info;
    unsafe { sift_f2a_meta_pcontrib_info(m, is_part_aligned, has_time, dual, l2_sec, excl_len) };
    info
}
pub unsafe fn sift_rs_f2a_pcontrib_encode_l2(
    m: *const crate::cube::abi::SiftScopeMetaC,
    r: *const SiftScopeL2RootC,
    ord: u32,
    out: *mut c_void,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let MetaPcontribInfo {
            has_time,
            dual,
            l2_sec,
            excl_len,
            ..
        } = meta_pcontrib_info(m);
        let mut all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut ok = false;
        sift_f2a_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &raw mut all, &mut ok)?;
        if !ok {
            *ok_out = false;
            return Ok(());
        }
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        sift_smonth_init(&raw mut months);
        let rr = &*r;
        if has_time && rr.nmonths > 0 {
            let dir_off = sift_f2a_l2_month_dir_off(&*r);
            let csz = size_of::<SiftScopeMonthCellC>() as u64;
            for j in 0..u32::from(rr.nmonths) {
                let mut cell = SiftScopeMonthCellC::default();
                let st = sift_f2a_bytes_read(
                    l2_sec,
                    dir_off + u64::from(j) * csz,
                    csz,
                    ptr::from_mut(&mut cell).cast(),
                );
                if !st.is_ok() {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    return st;
                }
                let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
                let mut mok = false;
                let st = sift_f2a_scope_key_cube(m, r, cell.month_id, &raw mut mc, &mut mok);
                if !st.is_ok() || !mok {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    *ok_out = false;
                    return st;
                }
                let st = sift_rs_f2a_smonth_merge_cube(
                    &mut months,
                    all.shape,
                    cell.month_id,
                    &mc,
                    ptr::null(),
                );
                sift_scube_free(&mut mc);
                if !st.is_ok() {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    return st;
                }
            }
        }
        let mut days: SiftScopeDayTableC = FromZeros::new_zeroed();
        sift_sday_init(&raw mut days);
        if has_time && rr.l1_count > 0 {
            for j in 0..rr.l1_count {
                let mut node = SiftScopeL1NodeC::default();
                let st = sift_f2a_scope_node_at(m, rr.l1_first + j, &mut node);
                if !st.is_ok() {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    sift_sday_free(&mut days);
                    return st;
                }
                if node.day_len == 0 {
                    continue;
                }
                let mut dok = false;
                let st = sift_rs_f2a_scope_fold_node_days(m, &node, false, &mut days, &mut dok);
                if !st.is_ok() || !dok {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    sift_sday_free(&mut days);
                    *ok_out = false;
                    return st;
                }
            }
        }
        let mut excl = ptr::null_mut();
        if dual && excl_len > 0 {
            let st = sift_f2a_scope_excl_merge_key(m, ord, all.shape, &mut excl);
            if !st.is_ok() {
                sift_scube_free(&mut all);
                sift_smonth_free(&mut months);
                sift_sday_free(&mut days);
                sift_pcontrib_free_excl(&mut excl);
                return st;
            }
        }
        let st = sift_rs_f2a_pcontrib_encode_state_with_days(
            &mut all,
            &mut months,
            &mut days,
            &mut excl,
            out.cast(),
        );
        if st.is_ok() {
            *ok_out = true;
        }
        st
    }
}
unsafe fn fold_months_blob(
    p: &[u8],
    nmonths: u32,
    shape: SiftScopeShapeC,
    months: *mut SiftScopeMonthTableC,
    all_out: *mut SiftScopeCubeAccC,
    err: *mut SiftErrBuf,
) -> Result<bool, SiftStatus> {
    unsafe {
        crate::f2::cube::native_v3_read::for_each_month_blob_entry(p, nmonths, |mid, slice| {
            let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
            let ok = scube_read_slice(slice, true, true, &raw mut mc, err)?;
            if !ok {
                return Ok(false);
            }
            let mut st = SiftStatus::Ok;
            if !all_out.is_null() {
                st = crate::status_of(err, scube_merge_inner(all_out, &mc, ptr::null()));
            }
            if st.is_ok() && !months.is_null() {
                st = crate::status_of(
                    err,
                    sift_rs_f2a_smonth_merge_cube(months, shape, mid, &mc, ptr::null()),
                );
            }
            sift_scube_free(&mut mc);
            st.into_result()?;
            Ok(true)
        })
    }
}
