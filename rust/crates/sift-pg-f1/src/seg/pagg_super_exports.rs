use crate::abi::bm::{SIFT_SEC_DICTIDX, SUPER_KMAGIC};
use crate::common::align8_u64;
use crate::core::wide::SiftW128C;
use crate::core::{SIFT_COLZ_CONST, SIFT_PAGEMASK_WORDS, SIFT_SB_PAGES};
use crate::pagg::types::{SIFT_CAGG_SUMSQ_OVF, SIFT_SUPER_LEAF_OK, SiftCAggC, SiftCSuperLeafC};
use crate::seg::core::seg_read_impl;
use crate::seg::pagg_super::{
    SiftCSbSpanC, SuperPart, cseg_super_count_impl, seg_keyed, super_at_impl, super_blob,
    super_dset_mask_impl, super_has_rollup_impl, super_header, super_leaf_ok, super_pm_off,
    super_range_impl, super_sets_part, unit_pagemasks_impl,
};
use crate::seg::{SiftColSegmentC, seg_corrupt, seg_sec_ref};
use crate::table::col::api::{SIFT_COLS_INT, SIFT_COLS_STR};
use crate::table::host_helpers::host_alloc;
use core::ffi::c_int;
use core::mem::size_of;
use core::ptr;
use sift_abi::{SiftErrBuf, SiftStatus};
use sift_pg_base::guard::{opt_slice, opt_slice_mut};
pub unsafe fn sift_rs_cseg_super_fan(
    seg: *mut SiftColSegmentC,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let h = super_header(seg)?;
            *out = h.as_ref().map_or(0, |hr| hr.fan);
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_cseg_super_keyed(
    seg: *mut SiftColSegmentC,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = super_header(seg)?;
        *out = h.as_ref().is_some_and(|hr| hr.magic == SUPER_KMAGIC);
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_count(
    seg: *mut SiftColSegmentC,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let n = cseg_super_count_impl(seg)?;
        *out = n;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_range(
    seg: *mut SiftColSegmentC,
    k: u32,
    first: &mut u32,
    n: *mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe { super_range_impl(seg, k, first, n) }
}
pub unsafe fn sift_rs_cseg_super_at(
    seg: *mut SiftColSegmentC,
    u: u32,
    skip: u32,
    k: &mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let ok = super_at_impl(seg, u, skip, k)?;
        *out = ok;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_of(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    k: &mut u32,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = super_header(seg)?;
        let mut found = false;
        if !h.is_null() {
            let mut skip = 0u32;
            while super_at_impl(seg, first, skip, k)? {
                let (mut f, mut m) = (0u32, 0u32);
                super_range_impl(seg, *k, &mut f, &mut m)?;
                if m == n {
                    found = true;
                    break;
                }
                skip += 1;
            }
        }
        *out = found;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_unit_pagemasks(
    seg: *mut SiftColSegmentC,
    first: u32,
    n: u32,
    pm: *mut u64,
) -> Result<(), sift_host::SiftError> {
    unsafe { unit_pagemasks_impl(seg, first, n, pm) }
}
pub unsafe fn sift_rs_cseg_unit_pagemask(
    seg: *mut SiftColSegmentC,
    u: u32,
    pm: *mut u64,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = super_header(seg)?;
        if h.is_null() || u >= (&*seg).nsb {
            *out = false;
            return Ok(());
        }
        unit_pagemasks_impl(seg, u, 1, pm)?;
        *out = true;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_sb_spans(
    seg: *mut SiftColSegmentC,
    spans: &mut *const SiftCSbSpanC,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let s = &*seg;
        let pv = &mut *s.priv_ptr;
        if pv.spans.is_null() {
            let nsb = s.nsb as usize;
            let keyed = seg_keyed(s);
            let mut r = Vec::with_capacity(nsb.max(1));
            let has_super = !super_header(seg)?.is_null();
            let sb_pages = SIFT_SB_PAGES as u32;
            let sbdir = opt_slice(s.sbdir, nsb);
            for u in 0..nsb {
                if !keyed {
                    let id = sbdir[u].id;
                    r.push(SiftCSbSpanC { lo: id, hi: id });
                } else if has_super {
                    let mut pm = [0u64; SIFT_PAGEMASK_WORDS];
                    unit_pagemasks_impl(seg, u as u32, 1, pm.as_mut_ptr())?;
                    r.push(SiftCSbSpanC {
                        lo: (pm[0] as u32) / sb_pages,
                        hi: ((pm[0] >> 32) as u32) / sb_pages,
                    });
                } else {
                    r.push(SiftCSbSpanC {
                        lo: 0,
                        hi: u32::MAX,
                    });
                }
            }
            if keyed {
                sift_host::sort::sort_unstable_by_key(&mut r[..], |x| x.lo);
            }
            let mut merged: Vec<SiftCSbSpanC> = Vec::with_capacity(r.len());
            for sp in r {
                if let Some(last) = merged.last_mut()
                    && u64::from(sp.lo) <= u64::from(last.hi) + 1
                {
                    if sp.hi > last.hi {
                        last.hi = sp.hi;
                    }
                } else {
                    merged.push(sp);
                }
            }
            let n = merged.len();
            let dst: *mut SiftCSbSpanC =
                host_alloc(s.mcxt, n.max(1) * size_of::<SiftCSbSpanC>(), 4, false).cast();
            if n > 0 {
                sift_pg_base::guard::copy_opt(merged.as_ptr(), dst, n);
            }
            pv.spans = dst.cast();
            pv.nspans = n as u32;
        }
        *spans = pv.spans.cast();
        *out = pv.nspans;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_super_agg(
    seg: *mut SiftColSegmentC,
    col: c_int,
    k: u32,
    a: *mut SiftCAggC,
    out: *mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let h = super_header(seg)?;
        let (s, c) = (&*seg, col as usize);
        let sc = &*s.schema;
        let ncols = sc.ncols as usize;
        let cols = opt_slice(sc.cols, ncols);
        let def = &cols[c];
        let Some(hr) = h.as_ref() else {
            *out = false;
            return Ok(());
        };
        if k >= hr.nsu || !super_leaf_ok(def) {
            *out = false;
            return Ok(());
        }
        let pv = &mut *s.priv_ptr;
        let sleaf_sl = opt_slice_mut(pv.sleaf, ncols);
        if sleaf_sl[c].is_null() {
            let slot = cols[..c].iter().filter(|d| super_leaf_ok(d)).count() as u64;
            let nsu = hr.nsu as usize;
            let bytes = nsu * size_of::<SiftCSuperLeafC>();
            let blk: *mut SiftCSuperLeafC = host_alloc(s.mcxt, bytes.max(1), 8, false).cast();
            let pagg_r = &*pv.pagg;
            let sdir = pagg_r.lagg_off((pagg_r.ncols as usize) + 4);
            let off = seg_sec_ref(s, SIFT_SEC_DICTIDX).off
                + (pv.pagg_end as u64)
                + sdir
                + super_pm_off(hr)
                + u64::from(s.nsb) * (SIFT_PAGEMASK_WORDS as u64) * 8
                + slot * (bytes as u64);
            seg_read_impl(seg, off, bytes, blk.cast())?;
            for (i, l) in opt_slice(blk, nsu).iter().enumerate() {
                let bad = (l.flags & !(SIFT_CAGG_SUMSQ_OVF | SIFT_SUPER_LEAF_OK)) != 0
                    || (l.zflags & !SIFT_COLZ_CONST) != 0
                    || if (l.flags & SIFT_SUPER_LEAF_OK) != 0 {
                        l.nnull > l.nvals
                            || (l.nnull < l.nvals && l.min > l.max)
                            || ((l.flags & SIFT_CAGG_SUMSQ_OVF) != 0
                                && (l.sumsq_lo != 0 || l.sumsq_hi != 0))
                            || (def.store == SIFT_COLS_STR
                                && (l.sum_lo != 0
                                    || l.sum_hi != 0
                                    || l.sumsq_lo != 0
                                    || l.sumsq_hi != 0
                                    || l.flags != SIFT_SUPER_LEAF_OK))
                    } else {
                        l.flags != 0
                            || l.zflags != 0
                            || l.nvals != 0
                            || l.nnull != 0
                            || l.sum_lo != 0
                            || l.sum_hi != 0
                    };
                if bad {
                    return Err(seg_corrupt(format!(
                        "The summary of leaf {col} in superunit {i} is malformed."
                    )));
                }
            }
            sleaf_sl[c] = blk;
        }
        let r = &opt_slice(sleaf_sl[c], hr.nsu as usize)[k as usize];
        if (r.flags & SIFT_SUPER_LEAF_OK) == 0 {
            *out = false;
            return Ok(());
        }
        *a = SiftCAggC {
            nvals: r.nvals,
            nnull: r.nnull,
            min: r.min,
            max: r.max,
            sum_f: 0.0,
            sum: SiftW128C {
                lo: r.sum_lo,
                hi: r.sum_hi as i64,
            },
            sumsq: SiftW128C {
                lo: r.sumsq_lo,
                hi: r.sumsq_hi as i64,
            },
            zflags: r.zflags,
            flags: r.flags & SIFT_CAGG_SUMSQ_OVF,
            has_sums: def.store == SIFT_COLS_INT,
        };
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_cseg_super_cube(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: &mut u32,
    out: *mut *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let p = super_blob(seg, k, SuperPart::Merged, len)?;
            *out = p;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub(crate) unsafe fn sift_rs_cseg_super_extra(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: &mut u32,
    out: *mut *const u8,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let _f = || {
            let p = super_blob(seg, k, SuperPart::Extra, len)?;
            *out = p;
            Ok(())
        };
        crate::guard::run_ffi(err, _f)
    }
}
pub unsafe fn sift_rs_cseg_super_rollup(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: &mut u32,
    out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let p = super_blob(seg, k, SuperPart::Rollup, len)?;
        *out = p;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_days(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: &mut u32,
    out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let b = super_sets_part(seg, k, len)?;
        if b.is_null() {
            *len = 0;
            *out = ptr::null();
        } else {
            *len = ptr::read_unaligned(b.cast::<u64>()) as u32;
            *out = b.add(8);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_sets(
    seg: *mut SiftColSegmentC,
    k: u32,
    len: &mut u32,
    out: *mut *const u8,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let b = super_sets_part(seg, k, len)?;
        if b.is_null() {
            *out = ptr::null();
        } else {
            let days = align8_u64(ptr::read_unaligned(b.cast::<u64>()));
            let skip = 8 + (days as usize);
            *len -= skip as u32;
            *out = b.add(skip);
        }
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_has_sets(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let has = super_dset_mask_impl(seg, k)? != 0;
        *out = has;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_dset_mask(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let mask = super_dset_mask_impl(seg, k)?;
        *out = mask;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_has_rollup(
    seg: *mut SiftColSegmentC,
    k: u32,
    out: &mut bool,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let has = super_has_rollup_impl(seg, k)?;
        *out = has;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_sets_count(
    seg: *mut SiftColSegmentC,
    groups: &mut u32,
    units: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut g, mut u) = (0u32, 0u32);
        let nsu = cseg_super_count_impl(seg)?;
        let sgn_sl = opt_slice((&*(&*seg).priv_ptr).sgn, nsu as usize);
        for k in 0..nsu {
            if super_dset_mask_impl(seg, k)? != 0 {
                g += 1;
                u += sgn_sl[k as usize];
            }
        }
        *groups = g;
        *units = u;
        Ok(())
    }
}
pub unsafe fn sift_rs_cseg_super_rollups(
    seg: *mut SiftColSegmentC,
    groups: &mut u32,
    units: &mut u32,
) -> Result<(), sift_host::SiftError> {
    unsafe {
        let (mut g, mut u) = (0u32, 0u32);
        let nsu = cseg_super_count_impl(seg)?;
        let sgn_sl = opt_slice((&*(&*seg).priv_ptr).sgn, nsu as usize);
        for k in 0..nsu {
            if super_has_rollup_impl(seg, k)? {
                g += 1;
                u += sgn_sl[k as usize];
            }
        }
        *groups = g;
        *units = u;
        Ok(())
    }
}
