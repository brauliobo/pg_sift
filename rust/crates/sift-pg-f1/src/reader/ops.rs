use super::*;
use crate::common::host_out;
use core::mem::MaybeUninit;
use sift_pg_base::host_result;
pub(crate) unsafe fn sift_rs_f1_idx_read(
    r: &mut SiftF1IdxC,
    leaf: c_int,
    vec: &mut MaybeUninit<SiftSrcVecC>,
) -> Result<(), SiftError> {
    unsafe {
        let lane_n: u32 = host_out(0, |output, err| sift_rs_col_lane_n(&r.unit, leaf, output, err))?;
        let idx = leaf as usize;
        let b = &mut *r.buf.add(idx);
        srcsel_leaf_buf_impl(McxtRef::from_raw(r.cxt), b, lane_n as usize)?;
        let buf = SiftSrcBufC { data: b.data, isnull: b.isnull, ovf: b.ovf };
        if idx_is_wide(r, leaf) {
            let w = wide_unit(r, leaf)?;
            let (m, codes) = (w.n as usize, buf.data as *mut u32);
            sift_pg_base::guard::copy_opt(w.codes, codes, m);
            sift_pg_base::guard::copy_opt(w.isnull, buf.isnull, m);
            sift_pg_base::zero::zero_slice(codes.add(m), SIFT_SRC_PAD);
            vec.write(SiftSrcVecC {
                data: codes.cast(),
                isnull: if w.has_null { buf.isnull } else { ptr::null() },
                dict: r.dict.add(idx),
                n: m as i64,
                ovf: ptr::null(),
                eoff: ptr::null(),
            });
        } else if r.sel.compact {
            let mut v = SiftColVecC::default();
            sift_col_unit_lazy_dict(&r.unit, true);
            let read_res = srcsel_read_impl(&r.sel, &r.unit, leaf, &mut v);
            sift_col_unit_lazy_dict(&r.unit, false);
            read_res?;
            srcsel_fill_impl(
                &r.sel,
                &*(*r.lay).leaf.add(idx),
                &v,
                &buf,
                &mut *r.dict.add(idx),
                vec.write(SiftSrcVecC::default()),
            )?;
        } else {
            srcsel_read_lane_impl(
                &r.sel,
                &r.unit,
                leaf,
                &*(*r.lay).leaf.add(idx),
                &buf,
                &mut *r.dict.add(idx),
                vec.write(SiftSrcVecC::default()),
            )?;
        }
        Ok(())
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_filter_text(
    r: &SiftF1IdxC,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    negate: bool,
    bits: &mut [u64],
    left: &mut core::mem::MaybeUninit<bool>,
) -> Result<bool, SiftError> {
    unsafe {
        let handled = host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(&r.unit, leaf, op, c, negate, bits.as_mut_ptr(), output, err)
        })?;
        if !handled {
            return Ok(false);
        }
        left.write(sift_srcsel_rows_left(&bits[..(unit.nrow as usize).div_ceil(64)]));
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_filter_types(
    r: &SiftF1IdxC,
    unit: &SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: &mut [u64],
    known: &mut core::mem::MaybeUninit<bool>,
) -> Result<bool, SiftError> {
    unsafe {
        let l = &*(*r.lay).leaf.add(leaf as usize);
        known.write(srcsel_filter_types_impl(&r.sel, &r.unit, leaf, l.typid, l.astext, types, bits)?);
        Ok(sift_srcsel_rows_left(&bits[..(unit.nrow as usize).div_ceil(64)]))
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rows(r: &mut SiftF1IdxC) -> Result<c_int, SiftError> {
    unsafe { if r.sel.compact { Ok(-1) } else { f1_unit_rows_impl(&mut r.unit) } }
}
pub(crate) unsafe fn sift_rs_f1_idx_zone(
    r: &SiftF1IdxC,
    leaf: c_int,
    z: &mut MaybeUninit<SiftSrcZoneC>,
) -> Result<(), SiftError> {
    unsafe {
        let mut cz = SiftColZoneC::default();
        host_result!(sift_rs_col_zone(&r.unit, leaf, &mut cz))?;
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
pub(crate) unsafe fn sift_rs_f1_idx_unit_head(
    r: &SiftF1IdxC,
    leaf: c_int,
    desc: bool,
    ent: &mut [core::mem::MaybeUninit<SiftCHeadEntC>],
) -> Result<bool, SiftError> {
    unsafe { if r.sel.compact { Ok(false) } else { f1_unit_head_impl(&r.unit, leaf, desc, ent) } }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_agg(
    r: &mut SiftF1IdxC,
    leaf: c_int,
    agg: &mut MaybeUninit<SiftSrcUnitAggC>,
) -> Result<bool, SiftError> {
    unsafe {
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
        f1_unit_agg_impl(&r.unit, leaf, def, agg)
    }
}
fn unit_cx(r: &mut SiftF1IdxC) -> Result<(), SiftError> {
    unsafe {
        if r.hcx.is_null() {
            sift_pg_base::host_result!(allocset_create(r.cxt, c"sift f1 histogram".as_ptr(), &mut r.hcx))?;
        }
        sift_r3_mcxt_reset(r.hcx);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_hist(
    r: &mut SiftF1IdxC,
    dim: c_int,
    need: &SiftSrcRollupNeedC,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe {
        unit_cx(r)?;
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), dim % SIFT_SRC_CAL);
        f1_unit_hist_impl(&r.unit, dim, def, &*r.hcx, None, None, need, &mut r.hdict, h)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rollup(
    r: &mut SiftF1IdxC,
    list: c_int,
    need: Option<&SiftSrcRollupNeedC>,
    rollup: &mut MaybeUninit<SiftSrcRollupC>,
) -> Result<bool, SiftError> {
    unsafe {
        unit_cx(r)?;
        f1_unit_rollup_impl(&r.unit, list, &*r.hcx, None, None, need, &mut r.rdict, rollup)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_split(r: &mut SiftF1IdxC) -> Result<(), SiftError> {
    unsafe { crate::scan::source::ops::sift_col_unit_split(&mut *r.cs, &r.unit) };
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_except(r: &mut SiftF1IdxC, leaf: c_int) -> Result<bool, SiftError> {
    unsafe { sift_pg_base::guard::result_out(false, |o| sift_rs_col_unit_except(&raw mut r.unit, leaf, o)) }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_keeps_except(r: &SiftF1IdxC, leaf: c_int) -> Result<bool, SiftError> {
    unsafe { sift_pg_base::guard::result_out(false, |o| sift_rs_col_unit_keeps_except(&r.unit, leaf, o)) }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_presence(
    r: &mut SiftF1IdxC,
    leaf: c_int,
    p: &mut core::mem::MaybeUninit<SiftSrcPresenceC>,
) -> Result<bool, SiftError> {
    unsafe {
        unit_cx(r)?;
        f1_unit_presence_impl(&r.unit, leaf, &*r.hcx, p)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_count(
    r: &SiftF1IdxC,
    leaf: c_int,
    op: c_int,
    c: &SiftColValueC,
    rows: &mut core::mem::MaybeUninit<u64>,
) -> Result<bool, SiftError> {
    unsafe {
        if r.sel.compact {
            return Ok(false);
        }
        host_out(false, |output, err| sift_rs_col_unit_seg_count(&r.unit, leaf, op, c, rows.as_mut_ptr(), output, err))
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_elem_count(
    r: &SiftF1IdxC,
    p: &SiftColPredC,
    rows: &mut core::mem::MaybeUninit<u64>,
) -> Result<bool, SiftError> {
    unsafe {
        if r.sel.compact {
            return Ok(false);
        }
        host_out(false, |output, err| sift_rs_col_unit_seg_elems(&r.unit, p, rows.as_mut_ptr(), output, err))
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_hist(
    r: &mut SiftF1IdxC,
    dim: c_int,
    h: &mut MaybeUninit<SiftSrcHistC>,
) -> Result<bool, SiftError> {
    unsafe { if r.sel.compact { Ok(false) } else { f1_seg_hist_impl(&r.unit, dim, None, h) } }
}
