use super::*;
use crate::store_run::sel::srcsel_leaf_buf_impl;
use core::mem::MaybeUninit;
pub(crate) fn sift_rs_f1_idx_read(
    r: &mut SiftF1IdxC<'_>,
    leaf: c_int,
    vec: &mut MaybeUninit<SiftSrcVecC>,
) -> Result<(), SiftError> {
    unsafe {
        let lane_n: u32 = sift_rs_col_lane_n(&r.unit, leaf)?;
        let idx = leaf as usize;
        let (cxt, _, _, _, b, _) = r.read_parts(idx);
        srcsel_leaf_buf_impl(cxt, b, lane_n as usize)?;
        let buf = SiftSrcBufC { data: b.data, isnull: b.isnull, ovf: b.ovf };
        if r.is_wide(idx) {
            let (w, dict) = wide_unit(r, leaf)?;
            let (m, codes) = (w.n as usize, buf.data as *mut u32);
            sift_pg_base::guard::copy_opt(w.codes, codes, m);
            sift_pg_base::guard::copy_opt(w.isnull, buf.isnull, m);
            sift_pg_base::zero::zero_slice(codes.add(m), SIFT_SRC_PAD);
            vec.write(SiftSrcVecC {
                data: codes.cast(),
                isnull: if w.has_null { buf.isnull } else { ptr::null() },
                dict,
                n: m as i64,
                ovf: ptr::null(),
                eoff: ptr::null(),
            });
        } else {
            let (_, leaf_def, sel, unit, _, dict) = r.read_parts(idx);
            if sel.compact {
                let mut v = SiftColVecC::default();
                sift_col_unit_lazy_dict(unit, true);
                let read_res = srcsel_read_impl(sel, unit, leaf, &mut v);
                sift_col_unit_lazy_dict(unit, false);
                read_res?;
                srcsel_fill_impl(sel, leaf_def, &v, &buf, dict, vec.write(SiftSrcVecC::default()))?;
            } else {
                srcsel_read_lane_impl(sel, unit, leaf, leaf_def, &buf, dict, vec.write(SiftSrcVecC::default()))?;
            }
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_filter_text(
    r: &SiftF1IdxC<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    negate: bool,
    bits: &mut [u64],
    left: &mut core::mem::MaybeUninit<bool>,
) -> Result<bool, SiftError> {
    unsafe {
        let handled = sift_rs_col_unit_filter_inline_text(&r.unit, leaf, op, c, negate, bits)?;
        if !handled {
            return Ok(false);
        }
        left.write(sift_srcsel_rows_left(&bits[..(unit.nrow as usize).div_ceil(64)]));
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_filter_types(
    r: &SiftF1IdxC<'_>,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: &mut [u64],
    known: &mut core::mem::MaybeUninit<bool>,
) -> Result<bool, SiftError> {
    unsafe {
        let l = r.leaf(leaf as usize);
        known.write(srcsel_filter_types_impl(&r.sel, &r.unit, leaf, l.typid, l.astext, types, bits)?);
        Ok(sift_srcsel_rows_left(&bits[..(unit.nrow as usize).div_ceil(64)]))
    }
}
pub(crate) fn sift_rs_f1_idx_unit_rows(r: &mut SiftF1IdxC<'_>) -> Result<c_int, SiftError> {
    unsafe { if r.sel.compact { Ok(-1) } else { f1_unit_rows_impl(&mut r.unit) } }
}
pub(crate) fn sift_rs_f1_idx_zone(
    r: &SiftF1IdxC<'_>,
    leaf: c_int,
    z: &mut MaybeUninit<SiftSrcZoneC>,
) -> Result<(), SiftError> {
    unsafe {
        let cz = sift_rs_col_zone(&r.unit, leaf)?;
        z.write(SiftSrcZoneC {
            min: cz.min,
            max: cz.max,
            nvals: cz.nvals,
            nnull: cz.nnull,
            inexact: cz.has_ovf || cz.inline_vals || r.unit.in_wbuf,
        });
        Ok(())
    }
}
pub(crate) fn sift_rs_f1_idx_unit_head(
    r: &SiftF1IdxC<'_>,
    leaf: c_int,
    desc: bool,
    ent: &mut [core::mem::MaybeUninit<SiftCHeadEntC>],
) -> Result<bool, SiftError> {
    unsafe { if r.sel.compact { Ok(false) } else { f1_unit_head_impl(&r.unit, leaf, desc, ent) } }
}
pub(crate) fn sift_rs_f1_idx_unit_agg(
    r: &mut SiftF1IdxC<'_>,
    leaf: c_int,
    agg: &mut MaybeUninit<SiftSrcUnitAggC>,
) -> Result<bool, SiftError> {
    unsafe {
        let def = &*crate::scan::source::ops::sift_col_def(ptr::from_ref(r.cs()).cast(), leaf);
        f1_unit_agg_impl(&r.unit, leaf, def, agg)
    }
}
pub(crate) fn sift_rs_f1_idx_unit_hist(
    r: &mut SiftF1IdxC<'_>,
    dim: c_int,
    need: &SiftSrcRollupNeedC,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe {
        let (hcx, cs, unit, hdict, _) = r.hist_cx_parts()?;
        let def = &*crate::scan::source::ops::sift_col_def(ptr::from_ref(cs).cast(), dim % SIFT_SRC_CAL);
        f1_unit_hist_impl(unit, dim, def, hcx, None, None, need, hdict, h)
    }
}
pub(crate) fn sift_rs_f1_idx_unit_rollup(
    r: &mut SiftF1IdxC<'_>,
    list: c_int,
    need: Option<&SiftSrcRollupNeedC>,
    rollup: &mut MaybeUninit<SiftSrcRollupC>,
) -> Result<bool, SiftError> {
    unsafe {
        let (hcx, _, unit, _, rdict) = r.hist_cx_parts()?;
        f1_unit_rollup_impl(unit, list, hcx, None, None, need, rdict, rollup)
    }
}
pub(crate) fn sift_rs_f1_idx_split(r: &mut SiftF1IdxC<'_>) -> Result<(), SiftError> {
    let unit = r.unit;
    unsafe { crate::scan::source::ops::sift_col_unit_split(r.cs_mut(), &unit) };
    Ok(())
}
pub(crate) fn sift_rs_f1_idx_unit_except(r: &mut SiftF1IdxC<'_>, leaf: c_int) -> Result<bool, SiftError> {
    unsafe { sift_rs_col_unit_except(&mut r.unit, leaf) }
}
pub(crate) fn sift_rs_f1_idx_unit_keeps_except(r: &SiftF1IdxC<'_>, leaf: c_int) -> Result<bool, SiftError> {
    unsafe { sift_rs_col_unit_keeps_except(&r.unit, leaf) }
}
pub(crate) fn sift_rs_f1_idx_unit_presence(
    r: &mut SiftF1IdxC<'_>,
    leaf: c_int,
    p: &mut core::mem::MaybeUninit<SiftSrcPresenceC>,
) -> Result<bool, SiftError> {
    unsafe {
        let (hcx, _, unit, _, _) = r.hist_cx_parts()?;
        f1_unit_presence_impl(unit, leaf, hcx, p)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_count(
    r: &SiftF1IdxC<'_>,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    rows: &mut core::mem::MaybeUninit<u64>,
) -> Result<bool, SiftError> {
    unsafe {
        if r.sel.compact {
            return Ok(false);
        }
        Ok(sift_rs_col_unit_seg_count(&r.unit, leaf, op, c)?.map(|n| rows.write(n)).is_some())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_elem_count(
    r: &SiftF1IdxC<'_>,
    p: &SiftColPredC,
    rows: &mut core::mem::MaybeUninit<u64>,
) -> Result<bool, SiftError> {
    unsafe {
        if r.sel.compact {
            return Ok(false);
        }
        Ok(sift_rs_col_unit_seg_elems(&r.unit, p)?.map(|n| rows.write(n)).is_some())
    }
}
pub(crate) fn sift_rs_f1_idx_seg_hist(
    r: &mut SiftF1IdxC<'_>,
    dim: c_int,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe { if r.sel.compact { Ok(false) } else { f1_seg_hist_impl(&r.unit, dim, None, h) } }
}
