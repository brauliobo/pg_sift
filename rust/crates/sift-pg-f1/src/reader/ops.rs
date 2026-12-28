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
            ptr::copy_nonoverlapping(w.codes, codes, m);
            ptr::copy_nonoverlapping(w.isnull, buf.isnull, m);
            ptr::write_bytes(codes.add(m), 0, SIFT_SRC_PAD);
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
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        host_result!(sift_rs_col_unit_dict_match(
            &(*(impl_ptr as *const SiftF1IdxC)).unit,
            leaf,
            op,
            c,
            lut,
            out
        ))
    }?;
    Ok(())
}
pub(crate) struct SiftRsF1IdxFilterTextArgs {
    pub(crate) impl_ptr: *mut SiftF1IdxC,
    pub(crate) unit: *const SiftSrcUnitC,
    pub(crate) leaf: c_int,
    pub(crate) op: c_int,
    pub(crate) c: *const SiftColValueC,
    pub(crate) negate: bool,
    pub(crate) bits: *mut u64,
    pub(crate) left: *mut bool,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn sift_rs_f1_idx_filter_text(
    SiftRsF1IdxFilterTextArgs {
        impl_ptr,
        unit,
        leaf,
        op,
        c,
        negate,
        bits,
        left,
        out,
    }: SiftRsF1IdxFilterTextArgs,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }
        let handled = host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(SiftRsColUnitFilterInlineTextArgs {
                unit: &r.unit,
                col: leaf,
                op,
                c,
                negate,
                bits,
                out: output,
                err,
            })
        })?;
        if !handled {
            *out = false;
            return Ok(());
        }
        *left = sift_srcsel_rows_left(bits, (*unit).nrow as u32);
        *out = true;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_filter_types(
    impl_ptr: *mut SiftF1IdxC,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let l = &*(*r.lay).leaf.add(leaf as usize);
        let k = srcsel_filter_types_impl(SrcselFilterTypesImplArgs {
            a: &r.sel,
            cs: r.cs,
            cu: &r.unit,
            col: leaf,
            typid: l.typid,
            astext: l.astext,
            types,
            bits,
        })?;
        *known = k;
        *out = sift_srcsel_rows_left(bits, (*unit).nrow as u32);
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rows(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    out: *mut c_int,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let res = if r.sel.compact {
            -1
        } else {
            f1_unit_rows_impl(&mut r.unit)?
        };
        *out = res;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_zone(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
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
    out_ent: *mut SiftCHeadEntC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let ok = if r.sel.compact {
            false
        } else {
            f1_unit_head_impl(&r.unit, leaf, desc, want, out_ent)?
        };
        *out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_agg(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    agg: &mut SiftSrcUnitAggC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
        let ok = f1_unit_agg_impl(&r.unit, leaf, def, &mut *agg)?;
        *out = ok;
        Ok(())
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
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), dim % SIFT_SRC_CAL);
        let ok = f1_unit_hist_impl(F1UnitHistImplArgs {
            unit: &r.unit,
            col: dim,
            def,
            mcxt: hcx,
            col_of_leaf: ptr::null(),
            leaf_of_col: ptr::null(),
            need: &*need,
            hdict: &mut r.hdict,
            h: &mut *h,
        })?;
        *out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_rollup(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    out_r: *mut SiftSrcRollupC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let ok = f1_unit_rollup_impl(F1UnitRollupImplArgs {
            unit: &r.unit,
            list,
            mcxt: hcx,
            col_of_leaf: ptr::null(),
            leaf_of_col: ptr::null(),
            need,
            rdict: r.rdict.as_mut_ptr(),
            r: &mut *out_r,
        })?;
        *out = ok;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_split(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        col_unit_split_try(r.cs, &r.unit)
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_except(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_col_unit_except(&raw mut (*(impl_ptr as *mut SiftF1IdxC)).unit, leaf, out) }?;
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_keeps_except(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_col_unit_keeps_except(&(*(impl_ptr as *const SiftF1IdxC)).unit, leaf, out) }?;
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_presence(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let has = f1_unit_presence_impl(&r.unit, leaf, hcx, p)?;
        *out = has;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_hll(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe { sift_rs_col_unit_hll(&(*(impl_ptr as *const SiftF1IdxC)).unit, leaf, blob, out) }?;
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_idx_unit_bridge(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    bridge: *const c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        sift_pg_base::host_result!(col_unit_bridge_may_try(
            &(*(impl_ptr as *const SiftF1IdxC)).unit,
            bridge,
            out
        ))
    }?;
    Ok(())
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_count(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }
        host_result!(sift_rs_col_unit_seg_count(&r.unit, leaf, op, c, rows, out))?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_elem_count(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }
        host_result!(sift_rs_col_unit_seg_elems(&r.unit, p, rows, out))?;
        Ok(())
    }
}
pub(crate) struct SiftRsF1IdxSegRangeCountArgs {
    pub(crate) impl_ptr: *mut SiftF1IdxC,
    pub(crate) _unit: *const SiftSrcUnitC,
    pub(crate) leaf: c_int,
    pub(crate) range: *const c_void,
    pub(crate) cx: *mut HostMemCtx,
    pub(crate) rows: *mut u64,
    pub(crate) read: *mut *mut c_void,
    pub(crate) out: *mut bool,
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_range_count(
    SiftRsF1IdxSegRangeCountArgs {
        impl_ptr,
        _unit,
        leaf,
        range,
        cx,
        rows,
        read,
        out,
    }: SiftRsF1IdxSegRangeCountArgs,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }
        sift_pg_base::guard::call_host(|__err| {
            sift_rs_col_unit_seg_range(SiftRsColUnitSegRangeArgs {
                unit: &r.unit,
                col: leaf,
                r: range.cast(),
                cx,
                rows,
                read_bms: read,
                out,
                err: __err,
            })
        })?;
        Ok(())
    }
}
pub(crate) unsafe fn sift_rs_f1_idx_seg_hist(
    impl_ptr: *mut SiftF1IdxC,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let ok = if r.sel.compact {
            false
        } else {
            f1_seg_hist_impl(&r.unit, dim, ptr::null(), &mut *h)?
        };
        *out = ok;
        Ok(())
    }
}
