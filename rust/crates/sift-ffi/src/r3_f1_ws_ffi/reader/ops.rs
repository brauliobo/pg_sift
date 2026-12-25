use super::*;

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_read(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    vec: *mut SiftSrcVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `vec` are valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        let mut lane_n: u32 = 0;
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `lane_n`, `eb` are valid.
            unsafe { r3_a_col_lane_n_try(&r.unit, leaf, &mut lane_n, eb) }
        })?;
        let idx = leaf as usize;
        // SAFETY: `r.buf[idx]` is valid.
        let b = unsafe { &mut *r.buf.add(idx) };
        // SAFETY: `r.cxt`, `b` are valid.
        unsafe { srcsel_leaf_buf_impl(r.cxt, b, lane_n as usize)? };
        let buf = SiftSrcBufC {
            data: b.data,
            isnull: b.isnull,
            ovf: b.ovf,
        };
        // SAFETY: `r` is valid.
        if unsafe { idx_is_wide(r, leaf) } {
            // SAFETY: builds wide dictionary and copies codes.
            let w = unsafe { &*wide_unit(r, leaf)? };
            let m = w.n as usize;
            let codes = buf.data as *mut u32;
            // SAFETY: `codes` and `buf.isnull` hold `m + SIFT_SRC_PAD` slots.
            unsafe {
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
            }
        } else if r.sel.compact {
            // SAFETY: zero-init `SiftColVecC`.
            let mut v: SiftColVecC = unsafe { core::mem::zeroed() };
            // SAFETY: toggles lazy dict around read.
            unsafe { r3_a_col_unit_lazy_dict(&r.unit, true) };
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            let read_res = unsafe { srcsel_read_impl(&r.sel, &r.unit, leaf, &mut v) };
            // SAFETY: always restore lazy_dict to false.
            unsafe { r3_a_col_unit_lazy_dict(&r.unit, false) };
            read_res?;
            // SAFETY: `r.lay.leaf[idx]` and `r.dict[idx]` are valid.
            unsafe {
                srcsel_fill_impl(
                    &r.sel,
                    &*(*r.lay).leaf.add(idx),
                    &v,
                    &buf,
                    r.dict.add(idx),
                    &mut *vec,
                )?;
            }
        } else {
            // SAFETY: `r.lay.leaf[idx]` and `r.dict[idx]` are valid.
            unsafe {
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
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_dict_match(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: caller provides valid pointers.
            unsafe {
                r3_a_col_unit_dict_match_try(
                    &(*(impl_ptr as *const SiftF1IdxC)).unit,
                    leaf,
                    op,
                    c,
                    lut,
                    out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_idx_filter_text(
    impl_ptr: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    left: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        if r.sel.compact {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        let mut handled = false;
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `c`, `bits`, `handled`, `eb` are valid.
            unsafe {
                r3_a_col_unit_filter_inline_text_try(
                    &r.unit,
                    leaf,
                    op,
                    c,
                    negate,
                    bits,
                    &mut handled,
                    eb,
                )
            }
        })?;
        if !handled {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        // SAFETY: `unit`, `bits`, `left`, `out` are valid.
        unsafe {
            *left = sift_srcsel_rows_left(bits, (*unit).nrow as u32);
            *out = true;
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_idx_filter_types(
    impl_ptr: *mut c_void,
    unit: *const SiftSrcUnitC,
    leaf: c_int,
    types: u32,
    bits: *mut u64,
    known: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr`, `unit`, `bits`, `known`, `out` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: `r.lay.leaf[leaf]` is valid.
        let l = unsafe { &*(*r.lay).leaf.add(leaf as usize) };
        // SAFETY: `r.sel`, `r.cs`, `r.unit`, `bits` are valid.
        let k = unsafe {
            srcsel_filter_types_impl(&r.sel, r.cs, &r.unit, leaf, l.typid, l.astext, types, bits)?
        };
        // SAFETY: `known`, `out`, `unit`, `bits` are valid.
        unsafe {
            *known = k;
            *out = sift_srcsel_rows_left(bits, (*unit).nrow as u32);
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_rows(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    out: *mut c_int,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `out` are valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        let res = if r.sel.compact {
            -1
        } else {
            // SAFETY: `r.unit` is valid.
            unsafe { f1_unit_rows_impl(&mut r.unit)? }
        };
        // SAFETY: `out` is valid.
        unsafe { *out = res };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_zone(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    z: *mut SiftSrcZoneC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `z` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: zero-init `SiftColZoneC`.
        let mut cz: SiftColZoneC = unsafe { core::mem::zeroed() };
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `cz`, `eb` are valid.
            unsafe { r3_a_col_zone_try(&r.unit, leaf, &mut cz, eb) }
        })?;
        // SAFETY: `z` is valid writable memory.
        unsafe {
            *z = SiftSrcZoneC {
                min: cz.min,
                max: cz.max,
                nvals: cz.nvals,
                nnull: cz.nnull,
                inexact: cz.has_ovf || cz.inline_vals || r.unit.in_wbuf,
            };
        }
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_head(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    desc: bool,
    want: u32,
    out_ent: *mut SiftCHeadEntC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        let ok = if r.sel.compact {
            false
        } else {
            // SAFETY: `r.unit`, `out_ent` are valid.
            unsafe { f1_unit_head_impl(&r.unit, leaf, desc, want, out_ent)? }
        };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_agg(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    agg: *mut SiftSrcUnitAggC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr`, `agg`, `out` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        // SAFETY: `r.cs` is valid.
        let def = unsafe { &*r3_a_col_def(r.cs, leaf) };
        // SAFETY: `r.unit`, `def`, `agg` are valid.
        let ok = unsafe { f1_unit_agg_impl(&r.unit, leaf, def, &mut *agg)? };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

unsafe fn unit_cx(r: &mut SiftF1IdxC) -> Result<*mut HostMemCtx, SiftError> {
    if r.hcx.is_null() {
        crate::guard::host_try(|eb| {
            // SAFETY: `r.cxt` is valid.
            unsafe { r3_a_allocset_create(r.cxt, c"sift f1 histogram".as_ptr(), &mut r.hcx, eb) }
        })?;
    }
    // SAFETY: `r.hcx` is non-null.
    unsafe { sift_r3_mcxt_reset(r.hcx) };
    Ok(r.hcx)
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_hist(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    need: *const SiftSrcRollupNeedC,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr`, `need`, `h`, `out` are valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        // SAFETY: `r` is valid.
        let hcx = unsafe { unit_cx(r)? };
        // SAFETY: `r.cs` is valid.
        let def = unsafe { &*r3_a_col_def(r.cs, dim % SIFT_SRC_CAL) };
        // SAFETY: all pointers valid.
        let ok = unsafe {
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
            )?
        };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_rollup(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    list: c_int,
    need: *const SiftSrcRollupNeedC,
    out_r: *mut SiftSrcRollupC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr`, `out_r`, `out` are valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        // SAFETY: `r` is valid.
        let hcx = unsafe { unit_cx(r)? };
        // SAFETY: all pointers valid.
        let ok = unsafe {
            f1_unit_rollup_impl(
                &r.unit,
                list,
                hcx,
                ptr::null(),
                ptr::null(),
                need,
                r.rdict.as_mut_ptr(),
                &mut *out_r,
            )?
        };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_split(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        crate::guard::host_try(|eb| {
            // SAFETY: `r.cs`, `r.unit`, `eb` are valid.
            unsafe { r3_a_col_unit_split_try(r.cs, &r.unit, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_except(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: caller provides valid pointers.
            unsafe {
                r3_a_col_unit_except_try(&(*(impl_ptr as *const SiftF1IdxC)).unit, leaf, out, eb)
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_keeps_except(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: caller provides valid pointers.
            unsafe {
                r3_a_col_unit_keeps_except_try(
                    &(*(impl_ptr as *const SiftF1IdxC)).unit,
                    leaf,
                    out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_presence(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    p: *mut SiftSrcPresenceC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &mut *(impl_ptr as *mut SiftF1IdxC) };
        // SAFETY: `r` is valid.
        let hcx = unsafe { unit_cx(r)? };
        // SAFETY: `r.unit`, `hcx`, `p` are valid.
        let has = unsafe { f1_unit_presence_impl(&r.unit, leaf, hcx, p)? };
        // SAFETY: `out` is valid.
        unsafe { *out = has };
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_hll(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    blob: *mut *const u8,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: caller provides valid pointers.
            unsafe {
                r3_a_col_unit_hll_try(
                    &(*(impl_ptr as *const SiftF1IdxC)).unit,
                    leaf,
                    blob,
                    out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_unit_bridge(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    bridge: *const c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        crate::guard::host_try(|eb| {
            // SAFETY: caller provides valid pointers.
            unsafe {
                r3_a_col_unit_bridge_may_try(
                    &(*(impl_ptr as *const SiftF1IdxC)).unit,
                    bridge,
                    out,
                    eb,
                )
            }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_seg_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    op: c_int,
    c: *const SiftColValueC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        if r.sel.compact {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `c`, `rows`, `out`, `eb` are valid.
            unsafe { r3_a_col_unit_seg_count_try(&r.unit, leaf, op, c, rows, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_seg_elem_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    p: *const SiftColPredC,
    rows: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        if r.sel.compact {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `p`, `rows`, `out`, `eb` are valid.
            unsafe { r3_a_col_unit_seg_elems_try(&r.unit, p, rows, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_idx_seg_range_count(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    leaf: c_int,
    range: *const c_void,
    cx: *mut HostMemCtx,
    rows: *mut u64,
    read: *mut *mut c_void,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` is valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        if r.sel.compact {
            // SAFETY: `out` is valid.
            unsafe { *out = false };
            return Ok(());
        }
        crate::guard::host_try(|eb| {
            // SAFETY: `r.unit`, `range`, `cx`, `rows`, `read`, `out`, `eb` are valid.
            unsafe { r3_a_col_unit_seg_range_try(&r.unit, leaf, range, cx, rows, read, out, eb) }
        })?;
        Ok(())
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_idx_seg_hist(
    impl_ptr: *mut c_void,
    _unit: *const SiftSrcUnitC,
    dim: c_int,
    h: *mut SiftSrcHistC,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: `impl_ptr` and `h` are valid.
        let r = unsafe { &*(impl_ptr as *const SiftF1IdxC) };
        let ok = if r.sel.compact {
            false
        } else {
            // SAFETY: `r.unit`, `h` are valid.
            unsafe { f1_seg_hist_impl(&r.unit, dim, ptr::null(), &mut *h)? }
        };
        // SAFETY: `out` is valid.
        unsafe { *out = ok };
        Ok(())
    })
}
