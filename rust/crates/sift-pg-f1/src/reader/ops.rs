use super::*;
use crate::common::host_out;
use sift_pg_base::host_result;
pub(crate) unsafe fn sift_rs_f1_idx_read(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let lane_n: u32 = host_out(0, |output, err| {
            sift_rs_col_lane_n(&r.unit, leaf, output, err)
        })?;
        let idx = leaf as usize;
        let b = &mut *r.buf.add(idx);
        srcsel_leaf_buf_impl(r.cxt, b, lane_n as usize)?;
        let buf = SiftSrcBufC {
            data: b.data,
            isnull: b.isnull,
            ovf: b.ovf,
        };
        if idx_is_wide(r, leaf) {
            let w = &*wide_unit(r, leaf)?;
            let (m, codes) = (w.n as usize, buf.data as *mut u32);
            sift_pg_base::guard::copy_opt(w.codes, codes, m);
            sift_pg_base::guard::copy_opt(w.isnull, buf.isnull, m);
            sift_pg_base::zero::zero_slice(codes.add(m), SIFT_SRC_PAD);
            *vec = SiftSrcVecC {
                data: codes.cast(),
                isnull: if w.has_null { buf.isnull } else { ptr::null() },
                dict: r.dict.add(idx),
                n: m as i64,
                ovf: ptr::null(),
                eoff: ptr::null(),
            };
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
                r.dict.add(idx),
                &mut *vec,
            )?;
        } else {
            srcsel_read_lane_impl(
                &r.sel,
                &r.unit,
                leaf,
                &*(*r.lay).leaf.add(idx),
                &buf,
                r.dict.add(idx),
                &mut *vec,
            )?;
        }
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_dict_match(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        host_out(false, |output, err| {
            sift_rs_col_unit_dict_match(&(*impl_ptr).unit, leaf, op, c, lut, output, err)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_filter_text(
    impl_ptr: *mut SiftF1IdxC,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            return Ok(false);
        }
        let handled = host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(&r.unit, leaf, op, c, negate, bits, output, err)
        })?;
        if !handled {
            return Ok(false);
        }
        *left = sift_srcsel_rows_left(bits, (*unit).nrow as u32);
        Ok(true)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_filter_types(
    impl_ptr: *mut SiftF1IdxC,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        let l = &*(*r.lay).leaf.add(leaf as usize);
        *known =
            srcsel_filter_types_impl(&r.sel, r.cs, &r.unit, leaf, l.typid, l.astext, types, bits)?;
        Ok(sift_srcsel_rows_left(bits, (*unit).nrow as u32))
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rows(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
) -> Result<c_int, SiftError> {
    unsafe {
        let r = &mut *impl_ptr;
        if r.sel.compact {
            Ok(-1)
        } else {
            f1_unit_rows_impl(&mut r.unit)
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_zone(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*impl_ptr;
        let mut cz = SiftColZoneC::default();
        host_result!(sift_rs_col_zone(&r.unit, leaf, &mut cz))?;
        *z = SiftSrcZoneC {
            min: cz.min,
            max: cz.max,
            nvals: cz.nvals,
            nnull: cz.nnull,
            inexact: cz.has_ovf || cz.inline_vals || r.unit.in_wbuf,
        };
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_head(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    desc: bool,
    want: u32,
    ent: *mut SiftCHeadEntC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            Ok(false)
        } else {
            f1_unit_head_impl(&r.unit, leaf, desc, want, ent)
        }
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_agg(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    agg: &mut SiftSrcUnitAggC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
        f1_unit_agg_impl(&r.unit, leaf, def, agg)
    }
}
fn unit_cx(r: &mut SiftF1IdxC) -> Result<*mut HostMemCtx, SiftError> {
    unsafe {
        if r.hcx.is_null() {
            sift_pg_base::host_result!(allocset_create(
                r.cxt,
                c"sift f1 histogram".as_ptr(),
                &mut r.hcx
            ))?;
        }
        sift_r3_mcxt_reset(r.hcx);
        Ok(r.hcx)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_hist(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    need: *const SiftSrcRollupNeedC,
    h: *mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &mut *impl_ptr;
        let hcx = unit_cx(r)?;
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), dim % SIFT_SRC_CAL);
        f1_unit_hist_impl(
            &r.unit,
            dim,
            def,
            hcx,
            ptr::null(),
            ptr::null(),
            &*need,
            &mut r.hdict,
            &mut *h,
        )
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rollup(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    rollup: *mut SiftSrcRollupC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &mut *impl_ptr;
        let hcx = unit_cx(r)?;
        f1_unit_rollup_impl(
            &r.unit,
            list,
            hcx,
            ptr::null(),
            ptr::null(),
            need,
            r.rdict.as_mut_ptr(),
            &mut *rollup,
        )
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_split(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*impl_ptr;
        col_unit_split_try(r.cs, &r.unit)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_except(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::result_out(false, |o| {
            sift_rs_col_unit_except(&raw mut (*impl_ptr).unit, leaf, o)
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_keeps_except(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::result_out(false, |o| {
            sift_rs_col_unit_keeps_except(&(*impl_ptr).unit, leaf, o)
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_presence(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &mut *impl_ptr;
        let hcx = unit_cx(r)?;
        f1_unit_presence_impl(&r.unit, leaf, hcx, p)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_hll(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
) -> Result<bool, SiftError> {
    unsafe {
        sift_pg_base::guard::result_out(false, |o| {
            sift_rs_col_unit_hll(&(*impl_ptr).unit, leaf, blob, o)
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_bridge(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    bridge: *const c_void,
) -> Result<bool, SiftError> {
    Ok(unsafe { col_unit_bridge_may_try(&(*impl_ptr).unit, bridge) })
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_count(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            return Ok(false);
        }
        host_out(false, |output, err| {
            sift_rs_col_unit_seg_count(&r.unit, leaf, op, c, rows, output, err)
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_elem_count(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            return Ok(false);
        }
        host_out(false, |output, err| {
            sift_rs_col_unit_seg_elems(&r.unit, p, rows, output, err)
        })
    }
}
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_seg_range_count(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    range: *const c_void,
    cx: *mut HostMemCtx,
    rows: *mut u64,
    read: *mut *mut c_void,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            return Ok(false);
        }
        host_out(false, |output, err| {
            sift_rs_col_unit_seg_range(&r.unit, leaf, range.cast(), cx, rows, read, output, err)
        })
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_hist(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    h: *mut SiftSrcHistC,
) -> Result<bool, SiftError> {
    unsafe {
        let r = &*impl_ptr;
        if r.sel.compact {
            Ok(false)
        } else {
            f1_seg_hist_impl(&r.unit, dim, ptr::null(), &mut *h)
        }
    }
}
