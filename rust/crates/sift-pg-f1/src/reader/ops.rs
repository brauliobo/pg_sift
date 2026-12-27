use super::*;
use crate::common::host_out;
use sift_pg_base::host_result;

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_read(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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
            let m = w.n as usize;
            let codes = buf.data as *mut u32;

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
            let mut v: SiftColVecC = core::mem::zeroed();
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_dict_match(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_filter_text(
    impl_ptr: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }
        let handled = host_out(false, |output, err| {
            sift_rs_col_unit_filter_inline_text(&r.unit, leaf, op, c, negate, bits, output, err)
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_filter_types(
    impl_ptr: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let l = &*(*r.lay).leaf.add(leaf as usize);
        let k =
            srcsel_filter_types_impl(&r.sel, r.cs, &r.unit, leaf, l.typid, l.astext, types, bits)?;

        *known = k;
        *out = sift_srcsel_rows_left(bits, (*unit).nrow as u32);

        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_rows(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    out: *mut c_int,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_zone(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let mut cz: SiftColZoneC = core::mem::zeroed();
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_unit_head(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_agg(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    agg: *mut SiftSrcUnitAggC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), leaf);
        let ok = f1_unit_agg_impl(&r.unit, leaf, def, &mut *agg)?;
        *out = ok;
        Ok(())
    }
}

fn unit_cx(r: &mut SiftF1IdxC) -> Result<*mut HostMemCtx, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_hist(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    need: *const SiftSrcRollupNeedC,
    h: *mut SiftSrcHistC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let def = &*crate::scan::source::ops::sift_col_def(r.cs.cast(), dim % SIFT_SRC_CAL);
        let ok = f1_unit_hist_impl(
            &r.unit,
            dim,
            def,
            hcx,
            ptr::null(),
            ptr::null(),
            &*need,
            &mut r.hdict,
            &mut *h,
        )?;
        *out = ok;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_rollup(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    out_r: *mut SiftSrcRollupC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let ok = f1_unit_rollup_impl(
            &r.unit,
            list,
            hcx,
            ptr::null(),
            ptr::null(),
            need,
            r.rdict.as_mut_ptr(),
            &mut *out_r,
        )?;
        *out = ok;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_split(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
) -> Result<(), SiftError> {
    // SAFETY: `impl_ptr` is valid.
    let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
    // SAFETY: `r.cs`, `r.unit` are valid.
    unsafe { col_unit_split_try(r.cs, &r.unit) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_except(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_col_unit_except(&raw mut (*(impl_ptr as *mut SiftF1IdxC)).unit, leaf, out) }?;
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_keeps_except(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_col_unit_keeps_except(&(*(impl_ptr as *const SiftF1IdxC)).unit, leaf, out) }?;
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_presence(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &mut *(impl_ptr as *mut SiftF1IdxC);
        let hcx = unit_cx(r)?;
        let has = f1_unit_presence_impl(&r.unit, leaf, hcx, p)?;
        *out = has;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_hll(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller provides valid pointers.
    unsafe { sift_rs_col_unit_hll(&(*(impl_ptr as *const SiftF1IdxC)).unit, leaf, blob, out) }?;
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_unit_bridge(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bridge: *const c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    unsafe {
        // SAFETY: caller provides valid pointers.
        sift_pg_base::host_result!(col_unit_bridge_may_try(
            &(*(impl_ptr as *const SiftF1IdxC)).unit,
            bridge,
            out
        ))
    }?;
    Ok(())
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_seg_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_seg_elem_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_idx_seg_range_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    range: *const c_void,
    cx: *mut HostMemCtx,
    rows: *mut u64,
    read: *mut *mut c_void,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let r = &*(impl_ptr as *const SiftF1IdxC);
        if r.sel.compact {
            *out = false;
            return Ok(());
        }

        sift_pg_base::host_result!(sift_rs_col_unit_seg_range(
            &r.unit,
            leaf,
            range.cast(),
            cx,
            rows,
            read,
            out
        ))?;
        Ok(())
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_idx_seg_hist(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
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
