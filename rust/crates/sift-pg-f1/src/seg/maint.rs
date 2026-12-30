use crate::abi::bm::{SIFT_SEG_VERS, VU_FROZEN, VU_VEC};
pub(super) use crate::abi::consts::SIFT_BUDGET_MAINT_MEM;
use crate::core::batch::{sift_cbatch_reset, sift_cbatch_set_ver};
use crate::core::batch_unit::sift_rs_cunit_decode;
use crate::core::unit_find::sift_rs_cunit_find_addrs;
use crate::core::unit_read::{sift_cunit_parse, sift_rs_cunit_find_hits};
use crate::core::{SIFT_COL_UNIT_MAX_ROWS, SIFT_SB_PAGES, SiftCUnitViewC, SiftColBatchC};
pub(super) use crate::leaf::segment_callbacks::{
    sift_r3_bulkdelete_stats_add, sift_r3_call_dead_cb, sift_r3_call_found_cb,
    sift_r3_call_freeze_cb, sift_r3_cunit_row_keys, sift_r3_mark_dirty_clear,
};
use crate::seg::core::{
    cseg_live_impl, cseg_unit_fill_impl, cseg_unit_impl, cseg_unit_view_impl, unit_dirty_impl,
};
use crate::seg::dict::{cseg_dict_impl, cseg_dict_release_impl};
use crate::seg::dict_exports::sift_rs_cseg_dict_stream;
pub use crate::seg::vers_live::SiftColVerSumC;
use crate::seg::vers_live::{sift_rs_cseg_ver_sum, sift_rs_cseg_ver_unit, vers_units_impl};
use crate::seg::{SiftColSegmentC, seg_corrupt};
use crate::table::col::dict::SiftCDictC;
use core::ffi::c_void;
use core::ptr;
use sift_host::SiftError;
use sift_pg_base::guard::opt_slice;
use sift_pg_base::guard::opt_slice_mut;
use sift_pg_base::host_result;
#[inline]
pub(crate) fn seg_has_vers(seg: &SiftColSegmentC) -> bool {
    (seg.entry.flags & crate::abi::bm::SIFT_SEG_VERS) != 0
}
pub(super) use crate::common::bit_test;
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn decode_unit_impl(
    seg: *mut SiftColSegmentC,
    u: u32,
    dst: *mut SiftColBatchC,
    want: *const bool,
    rows: *const u32,
    m: u32,
    freeze: *const c_void,
    arg: *mut c_void,
) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let r = &opt_slice(s.sbdir, s.nsb as usize)[u as usize];
        let ncols = (&*s.schema).ncols as usize;
        let mut v = SiftCUnitViewC::default();
        let dirty = unit_dirty_impl(seg, u)?;
        if want.is_null() {
            let mut len = 0u32;
            let rec = cseg_unit_impl(seg, u, &mut len)?;
            if !sift_cunit_parse(rec, len, s.schema, &mut v) || v.nrows != r.nrows {
                return Err(seg_corrupt(format!(
                    "Unit {u} (SB {}) does not parse.",
                    r.id
                )));
            }
        } else if !cseg_unit_view_impl(seg, u, &mut v)? {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse.",
                r.id
            )));
        }
        let want_sl = opt_slice(want, ncols);
        let clen_sl = opt_slice(v.chunk_len, ncols);
        let coff_sl = opt_slice(v.chunk_off, ncols);
        let mut dicts: Vec<*mut SiftCDictC> = vec![ptr::null_mut(); ncols];
        for (c, slot) in dicts.iter_mut().enumerate() {
            if !want_sl.is_empty() {
                if want_sl[c] {
                    let clen = clen_sl[c];
                    if clen > 0 {
                        cseg_unit_fill_impl(seg, u, coff_sl[c], clen)?;
                    }
                    *slot = cseg_dict_impl(seg, c as i32)?;
                }
            } else {
                let mut d = ptr::null_mut();
                sift_rs_cseg_dict_stream(seg, c as i32, &mut d)?;
                *slot = d;
            }
        }
        sift_cbatch_reset(dst, r.id);
        (&mut *dst).keyed = v.keyed;
        let nw = crate::seg::net::col_nwords(r.nrows).max(8);
        let mut live = vec![0u64; nw];
        if !rows.is_null() {
            host_result!(sift_rs_cunit_decode(
                &v,
                r.id,
                dicts.as_ptr(),
                ptr::null(),
                rows,
                m,
                want,
                dst
            ))?;
        } else {
            cseg_live_impl(seg, u, live.as_mut_ptr())?;
            host_result!(sift_rs_cunit_decode(
                &v,
                r.id,
                dicts.as_ptr(),
                if dirty { live.as_ptr() } else { ptr::null() },
                ptr::null(),
                0,
                want,
                dst
            ))?;
        }
        if want.is_null() && u + 1 == s.nsb {
            cseg_dict_release_impl(seg)?;
        }
        if want.is_null() && seg_has_vers(s) {
            let mut sum = SiftColVerSumC::default();
            sift_rs_cseg_ver_sum(seg, u, &mut sum as *mut SiftColVerSumC)?;
            if sum.any {
                let mut xm = vec![0u32; r.nrows as usize];
                let mut cm = vec![0u32; r.nrows as usize];
                sift_rs_cseg_ver_unit(seg, u, xm.as_mut_ptr(), cm.as_mut_ptr())?;
                let mut k = 0u32;
                for i in 0..r.nrows {
                    if dirty && ((live[(i / 64) as usize] >> (i % 64)) & 1) == 0 {
                        continue;
                    }
                    let mut x = xm[i as usize];
                    let c = cm[i as usize];
                    if x != 0 && !freeze.is_null() {
                        let frz = sift_r3_call_freeze_cb(freeze, arg, x, c)?;
                        if frz {
                            x = 0;
                        }
                    }
                    sift_cbatch_set_ver(dst, k, x, c);
                    k += 1;
                }
            }
        }
        Ok(())
    }
}
pub(super) unsafe fn vals_have_ovf(ovf: *const u64, n: u32) -> bool {
    !ovf.is_null()
        && unsafe { opt_slice(ovf, (n as usize).div_ceil(64)) }
            .iter()
            .any(|&w| w != 0)
}
pub(super) fn batch_row_ovf(b: &SiftColBatchC, r: u32) -> bool {
    // SAFETY: Caller passes a valid initialized batch with valid schema and column arrays.
    let bv = unsafe { crate::abi::F1BatchView::from_ref(b) };
    let Some(sv) = bv.schema() else {
        return false;
    };
    let cols = bv.cols();
    for (c, v) in cols.iter().enumerate() {
        if v.ovf.is_null() {
            continue;
        }
        let parent = sv.col(c).map_or(-1, |d| d.parent);
        let (lo, hi) = if parent < 0 {
            (r, r + 1)
        } else {
            let pcol = &cols[parent as usize];
            // SAFETY: `pcol.eoff` has `nrows + 1` elements for a valid group column.
            let eoff = unsafe { opt_slice(pcol.eoff, (r as usize) + 2) };
            (eoff[r as usize], eoff[r as usize + 1])
        };
        for i in lo..hi {
            // SAFETY: `v.ovf` is non-null and valid for all row/element indices in the batch.
            if unsafe { bit_test(v.ovf, i) } {
                return true;
            }
        }
    }
    false
}
pub(super) fn keys_from_block(keys: &[u64], blk: u64) -> usize {
    let target = blk << 16;
    keys.partition_point(|&k| k < target)
}
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn unit_live_rows(
    seg: *mut SiftColSegmentC,
    u: u32,
    keys: &[u64],
    idx: *const c_void,
    rows: *mut u32,
    at: *mut u64,
    live: *mut u64,
    v: *mut SiftCUnitViewC,
) -> Result<u32, SiftError> {
    unsafe {
        let s = &*seg;
        let r = &opt_slice(s.sbdir, s.nsb as usize)[u as usize];
        if !cseg_unit_view_impl(seg, u, v)? {
            return Err(seg_corrupt(format!(
                "Unit {u} (SB {}) does not parse.",
                r.id
            )));
        }
        let vr = &*v;
        let blk0 = if vr.keyed {
            u64::from(vr.kblk0)
        } else {
            u64::from(r.id) * (SIFT_SB_PAGES as u64)
        };
        let blk1 = if vr.keyed {
            u64::from(vr.kblk1) + 1
        } else {
            u64::from(r.id + 1) * (SIFT_SB_PAGES as u64)
        };
        let lo = keys_from_block(keys, blk0);
        let hi = keys_from_block(keys, blk1);
        if lo == hi {
            return Ok(0);
        }
        let mut nr = 0u32;
        if !idx.is_null() && vr.keyed {
            sift_rs_cunit_find_addrs(v, idx.cast(), rows, at, &mut nr)?;
        } else {
            sift_rs_cunit_find_hits(
                v,
                r.id,
                opt_slice(keys[lo..].as_ptr(), ((hi - lo) as u32) as usize),
                (hi - lo) as u32,
                opt_slice_mut(rows, ((hi - lo) as u32) as usize),
                opt_slice_mut(at, ((hi - lo) as u32) as usize),
                &mut nr,
            )?;
        }
        cseg_live_impl(seg, u, live)?;
        let rows_sl = opt_slice_mut(rows, nr as usize);
        let at_sl = opt_slice_mut(at, nr as usize);
        let live_sl = opt_slice(live, (r.nrows as usize).div_ceil(64));
        let mut nl = 0usize;
        for i in 0..(nr as usize) {
            let row = rows_sl[i];
            if ((live_sl[(row / 64) as usize] >> (row % 64)) & 1) != 0 {
                rows_sl[nl] = row;
                at_sl[nl] = at_sl[i];
                nl += 1;
            }
        }
        Ok(nl as u32)
    }
}
pub use super::maint_exports::*;
use crate::common::xid_precedes;
pub(crate) unsafe fn verify_vers(seg: *mut SiftColSegmentC) -> Result<(), SiftError> {
    unsafe {
        let s = &*seg;
        let pv = &*s.priv_ptr;
        if pv.vers_len == 0 || !seg_has_vers(s) {
            return Ok(());
        }
        let vu = vers_units_impl(seg)?;
        let vu_sl = opt_slice(vu, s.nsb as usize);
        let sbdir = opt_slice(s.sbdir, s.nsb as usize);
        let mut xm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize];
        let mut cm = vec![0u32; SIFT_COL_UNIT_MAX_ROWS as usize];
        let (mut lo, mut hi, mut any) = (0u32, 0u32, false);
        for (u_idx, v) in vu_sl.iter().enumerate() {
            let u = u_idx as u32;
            if (v.flags & VU_VEC) == 0 {
                if v.xmin_lo != 0 || v.xmin_hi != 0 || v.cmin_hi != 0 || (v.flags & VU_FROZEN) != 0
                {
                    return Err(seg_corrupt(format!(
                        "Unit {u} has no versions but a summary of them."
                    )));
                }
                continue;
            }
            let n = sbdir[u_idx].nrows;
            sift_rs_cseg_ver_unit(seg, u, xm.as_mut_ptr(), cm.as_mut_ptr())?;
            let (mut ulo, mut uhi, mut cmax, mut flags) = (0u32, 0u32, 0u32, 0u32);
            let mut first = true;
            for i in 0..(n as usize) {
                if xm[i] == 0 {
                    flags |= VU_FROZEN;
                    if cm[i] != 0 {
                        return Err(seg_corrupt(format!(
                            "Row {i} of unit {u} is frozen and has a command."
                        )));
                    }
                    continue;
                }
                if first || xid_precedes(xm[i], ulo) {
                    ulo = xm[i];
                }
                if first || xid_precedes(uhi, xm[i]) {
                    uhi = xm[i];
                }
                cmax = cmax.max(cm[i]);
                first = false;
            }
            if first
                || ulo != v.xmin_lo
                || uhi != v.xmin_hi
                || cmax != v.cmin_hi
                || flags != (v.flags & VU_FROZEN)
            {
                return Err(seg_corrupt(format!(
                    "The summary of the versions of unit {u} (xmin {}..{}, cmin up to {}) is not what its vectors hold.",
                    v.xmin_lo, v.xmin_hi, v.cmin_hi
                )));
            }
            if !any || xid_precedes(ulo, lo) {
                lo = ulo;
            }
            if !any || xid_precedes(hi, uhi) {
                hi = uhi;
            }
            any = true;
            crate::pg::error::check_interrupts()?;
        }
        if !any
            || lo != pv.vmin
            || hi != pv.vmax
            || ((s.entry.flags & SIFT_SEG_VERS) != 0 && s.entry.reserved != lo)
        {
            return Err(seg_corrupt(format!(
                "The smallest xmin of the entry ({}) and the range of the version section ({}..{}) are not what the vectors ({lo}..{hi}) say.",
                s.entry.reserved, pv.vmin, pv.vmax
            )));
        }
        Ok(())
    }
}
