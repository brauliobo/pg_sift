use crate::cube::object::node_at;
use crate::cube::out::ScopeOut;
use crate::f2::cube::abi::SIFT_SMETA_DUAL_EXCL;
use crate::f2::cube::abi::{
    SIFT_L2_PART_LOCAL, SIFT_PART_CONTRIB_MAGIC, SIFT_PCONTRIB_FLAG_BOUNDS, SIFT_SCOPE_NO_MONTH, SiftKeyExclC,
    SiftScopeCubeAccC, SiftScopeDayTableC, SiftScopeL2RootC, SiftScopeMonthCellC, SiftScopeMonthTableC,
    SiftScopePartContribBlobHdrC, SiftScopePartContribBoundsC, SiftScopePartContribEntryC, SiftScopePartContribHdrC,
    SiftScopeShapeC, sift_f2a_l2_month_dir_off, sift_f2a_scope_excl_merge_key, sift_f2a_scope_key_cube,
    sift_f2a_scope_node_part_id,
};
use crate::f2::cube::cube::{
    scube_init_inner, scube_merge_inner, sift_rs_f2a_smonth_merge_cube, sift_scube_free, sift_smonth_free,
    sift_smonth_sort,
};
use crate::f2::cube::cubewire::{scube_read_slice, scube_write_ex_vec};
use crate::f2::cube::dayblock::{
    l1_excl_fold_inner, sift_rs_f2a_l1_days_write, sift_rs_f2a_l1_excl_write, sift_sday_free, sift_sday_sort,
};
use crate::f2::cube::dirty::repair::sift_rs_f2a_scope_fold_node_days;
use crate::f2::cube::pfree;
use core::ffi::c_char;
use core::mem::size_of;
use core::ptr;
use sift_f2_cube::l1_dayindex::{SIFT_PCONTRIB_FLAG_DAY_MASK, encode_pcontrib_day_mask, pcontrib_day_mask_from_days};
use sift_pg_base::guard::opt_slice;
use sift_pg_base::zero::FromZeros;
pub(crate) mod decode;
pub use decode::sift_rs_f2a_pcontrib_fold_blob;
pub(crate) use decode::*;
#[inline]
pub(crate) fn pcontrib_hdr_size(bh: &SiftScopePartContribBlobHdrC) -> u32 {
    size_of::<SiftScopePartContribBlobHdrC>() as u32
        + if (bh.flags & SIFT_PCONTRIB_FLAG_BOUNDS) != 0 { size_of::<SiftScopePartContribBoundsC>() as u32 } else { 0 }
        + if (bh.flags & SIFT_PCONTRIB_FLAG_DAY_MASK) != 0 { size_of::<u64>() as u32 } else { 0 }
}
#[inline]
fn shape_needs_pcontrib(shape: &SiftScopeShapeC) -> bool {
    shape.ndims > 0 || shape.nrollups > 0 || shape.ndsets > 0
}
fn fill_bounds(
    months: &[crate::cube::abi::SiftScopeMonthEntryC],
    days: Option<&SiftScopeDayTableC>,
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
    for me in months {
        if me.cube.row_count > 0 {
            note_bound(&mut have_m, &mut b.min_month, &mut b.max_month, me.month_id);
        }
    }
    if let Some(dr) = days {
        for de in dr.entries() {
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
            let excl = &mut *p;
            crate::f2::cube::free_excl_tables(&mut excl.all, None, &mut excl.months, &mut excl.days, p.cast());
        }
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_single_part_id(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: Option<&SiftScopeL2RootC>,
    out: &mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let Some(r) = r else {
            *out = 0;
            return Ok(());
        };
        let rr = &*r;
        if rr.l1_count == 0 {
            *out = 0;
            return Ok(());
        }
        let nd = node_at(m, rr.l1_first)?;
        sift_f2a_scope_node_part_id(m, Some(&nd), out)
    }
}
impl ColdTables {
    pub(crate) unsafe fn ensure(&mut self, shape: SiftScopeShapeC, has_time: bool) -> Result<(), sift_host::SiftError> {
        unsafe { self.ensure_opts(shape, has_time, true) }
    }
    pub(crate) unsafe fn ensure_opts(
        &mut self,
        shape: SiftScopeShapeC,
        has_time: bool,
        need_days: bool,
    ) -> Result<(), sift_host::SiftError> {
        if !self.all.is_null() {
            return Ok(());
        }
        let ap = sift_pg_base::pg::alloc_typed::<SiftScopeCubeAccC>(1, true)?;
        if let Err(e) = unsafe { scube_init_inner(&mut *ap, shape) } {
            unsafe { pfree(ap) };
            return Err(e);
        }
        self.all = ap;
        if has_time {
            self.months = sift_pg_base::pg::alloc_typed(1, true)?;
            if need_days {
                self.days = sift_pg_base::pg::alloc_typed(1, true)?;
            }
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_encode(
    all: &SiftScopeCubeAccC,
    months: Option<&mut SiftScopeMonthTableC>,
    days: Option<&mut SiftScopeDayTableC>,
    excl: Option<(&SiftScopeCubeAccC, &mut SiftScopeMonthTableC, Option<&mut SiftScopeDayTableC>)>,
    out: &mut dyn ScopeOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mut hdr = SiftScopePartContribBlobHdrC::default();
        let mut bounds = SiftScopePartContribBoundsC::default();
        let months = months.map_or(&[][..], |m| {
            sift_smonth_sort(m);
            opt_slice(m.e, m.n as usize)
        });
        let days = days.filter(|d| d.n > 0);
        let has_bounds = fill_bounds(months, days.as_deref(), &mut bounds);
        let day_mask = days.as_deref().filter(|_| has_bounds && bounds.min_day <= bounds.max_day).map(|dr| {
            pcontrib_day_mask_from_days(
                bounds.min_day,
                dr.entries().iter().filter(|de| de.row_count > 0).map(|de| de.day_id),
            )
        });
        hdr.flags = if has_bounds { SIFT_PCONTRIB_FLAG_BOUNDS } else { 0 }
            | if day_mask.is_some() { SIFT_PCONTRIB_FLAG_DAY_MASK } else { 0 };
        let mut buf = Vec::new();
        if all.row_count > 0 && months.iter().map(|m| m.cube.row_count).sum::<u64>() != all.row_count {
            scube_write_ex_vec(&mut buf, all, None, 2)?;
            hdr.all_len = buf.len() as u32;
        }
        let mark = buf.len();
        for me in months {
            if me.cube.row_count == 0 {
                continue;
            }
            buf.extend_from_slice(&me.month_id.to_ne_bytes());
            let len_pos = buf.len();
            buf.extend_from_slice(&0u32.to_ne_bytes());
            scube_write_ex_vec(&mut buf, &me.cube, None, 2)?;
            let clen = (buf.len() - (len_pos + 4)) as u32;
            buf[len_pos..len_pos + 4].copy_from_slice(&clen.to_ne_bytes());
            hdr.nmonths += 1;
        }
        hdr.months_len = (buf.len() - mark) as u32;
        if let Some(days) = days {
            let mark = buf.len();
            sift_rs_f2a_l1_days_write(days, &mut buf)?;
            hdr.days_len = (buf.len() - mark) as u32;
        }
        if let Some((ea, em, ed)) = excl.filter(|(a, _, _)| a.row_count > 0) {
            let mark = buf.len();
            sift_rs_f2a_l1_excl_write(ea, em, ed.unwrap_or(&mut SiftScopeDayTableC::default()), &mut buf)?;
            hdr.excl_len = (buf.len() - mark) as u32;
        }
        out.put(&hdr)?;
        if has_bounds {
            bounds.sub_span_bytes = hdr.months_len + hdr.days_len;
            out.put(&bounds)?;
        }
        if let Some(mask) = day_mask {
            out.append(&encode_pcontrib_day_mask(mask))?;
        }
        out.append(&buf)
    }
}
pub(crate) unsafe fn sift_rs_f2a_pcontrib_encode_state_with_days(
    all: &mut SiftScopeCubeAccC,
    months: &mut SiftScopeMonthTableC,
    mut days: Option<&mut SiftScopeDayTableC>,
    excl: &mut *mut SiftKeyExclC,
    out: &mut dyn ScopeOut,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ex = (*excl).as_mut().map(|e| (&e.all, &mut e.months, Some(&mut e.days)));
        let st = sift_rs_f2a_pcontrib_encode(all, Some(months), days.as_deref_mut(), ex, out);
        sift_scube_free(all);
        sift_smonth_free(months);
        if let Some(days) = days {
            sift_sday_free(days);
        }
        sift_pcontrib_free_excl(excl);
        st
    }
}
pub unsafe fn sift_rs_f2a_pcontrib_encode_l2(
    m: &crate::cube::abi::SiftScopeMetaC,
    r: &SiftScopeL2RootC,
    ord: u32,
    out: &mut dyn ScopeOut,
    ok_out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (has_time, dual) = (m.hdr.time_leaf >= 0, m.hdr.flags & SIFT_SMETA_DUAL_EXCL != 0);
        let (l2_sec, excl_len) = (m.l2.get(), m.excl.len());
        let mut all: SiftScopeCubeAccC = FromZeros::new_zeroed();
        let mut ok = false;
        sift_f2a_scope_key_cube(m, r, SIFT_SCOPE_NO_MONTH, &mut all, &mut ok)?;
        if !ok {
            *ok_out = false;
            return Ok(());
        }
        let mut months: SiftScopeMonthTableC = FromZeros::new_zeroed();
        let rr = &*r;
        if has_time && rr.nmonths > 0 {
            let dir_off = sift_f2a_l2_month_dir_off(&*r);
            let csz = size_of::<SiftScopeMonthCellC>() as u64;
            for j in 0..u32::from(rr.nmonths) {
                let mut cell = SiftScopeMonthCellC::default();
                let st = l2_sec.read(dir_off + u64::from(j) * csz).map(|v| cell = v);
                if !st.is_ok() {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    return st;
                }
                let mut mc: SiftScopeCubeAccC = FromZeros::new_zeroed();
                let mut mok = false;
                let st = sift_f2a_scope_key_cube(m, r, cell.month_id, &mut mc, &mut mok);
                if !st.is_ok() || !mok {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    *ok_out = false;
                    return st;
                }
                let st = sift_rs_f2a_smonth_merge_cube(&mut months, all.shape, cell.month_id, &mc);
                sift_scube_free(&mut mc);
                if !st.is_ok() {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    return st;
                }
            }
        }
        let mut days: SiftScopeDayTableC = FromZeros::new_zeroed();
        if has_time && rr.l1_count > 0 {
            for j in 0..rr.l1_count {
                let node = node_at(m, rr.l1_first + j).inspect_err(|_| {
                    sift_scube_free(&mut all);
                    sift_smonth_free(&mut months);
                    sift_sday_free(&mut days);
                })?;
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
        let st = sift_rs_f2a_pcontrib_encode_state_with_days(&mut all, &mut months, Some(&mut days), &mut excl, out);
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
    mut months: Option<&mut SiftScopeMonthTableC>,
    mut all_out: Option<&mut SiftScopeCubeAccC>,
) -> Result<bool, sift_host::SiftError> {
    unsafe {
        crate::f2::cube::native_v3_read::for_each_month_blob_entry(p, nmonths, |mid, slice| {
            let Some(mc) = scube_read_slice(slice, true, true)? else { return Ok(false) };
            if let Some(all) = all_out.as_deref_mut() {
                scube_merge_inner(all, &mc.0)?;
            }
            if let Some(months) = months.as_deref_mut() {
                sift_rs_f2a_smonth_merge_cube(months, shape, mid, &mc.0)?;
            }
            Ok(true)
        })
    }
}
