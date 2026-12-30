use super::*;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::ffi::CItemPointerData;
use sift_pg_base::zero::FromZeros;
pub(crate) unsafe fn sift_rs_col_read_idx(
    unit: *const SiftColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    vec: *mut SiftColVecC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let arena = (*(*cu).src).arena;
        result_to_status(err, read_idx_impl(cu, col, idx, m, arena, false, vec))
    }
}
pub unsafe extern "C" fn sift_rs_col_read(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let arena = (*(*cu).src).arena;
        result_to_status(err, read_sel_impl(cu, col, sel, arena, false, vec))
    }
}
pub unsafe fn sift_col_unit_lazy_dict(unit: &SiftColUnitC, on: bool) {
    unsafe { (*((*unit).priv_ptr as *mut ColUnitC)).dict_lazy = on };
}
pub unsafe fn sift_rs_col_unit_dict_match(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        status_out(
            (|| -> Result<bool, SiftError> {
                if (*cu).seg.is_null() || unit_inline_impl(cu, col)? {
                    return Ok(false);
                }
                let mut d = ptr::null_mut();
                host_result!(cseg_dict_search_try((*cu).seg, col, op, &mut d))?;
                if (op as u32) != SIFT_COL_CMP_EQ {
                    host_result!(cdict_match_try(d, op, c, lut))?;
                } else {
                    let code = if !(*d).look.is_null() {
                        let mut c_out = -1i64;
                        crate::seg::dict_search_exports::sift_rs_look_find(
                            (*d).look,
                            (*c).v as *const c_char,
                            (*c).len,
                            &mut c_out,
                        )?;
                        c_out
                    } else {
                        crate::table::col::dict::sift_cdict_find(
                            d,
                            (*c).v as *const c_char,
                            (*c).len,
                        )
                    };
                    if code >= 0 {
                        *lut.add((code >> 6) as usize) |= 1u64 << (code & 63);
                    }
                }
                Ok(true)
            })(),
            out,
            err,
        )
    }
}
#[allow(clippy::too_many_arguments)]
pub unsafe fn sift_rs_col_unit_filter_inline_text(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        status_out(
            (|| -> Result<bool, SiftError> {
                if (*cu).seg.is_null() || !unit_inline_impl(cu, col)? {
                    return Ok(false);
                }
                let mut ch = <SiftCChunkC as FromZeros>::new_zeroed();
                if !unit_chunk_raw_impl(cu, col, &mut ch)?
                    || ch.enc != SIFT_COLENC_ISTR
                    || ch.n != (*cu).v.nrows
                {
                    return Ok(false);
                }
                host_result!(filter_inline_text_pg_try(&ch, op, c, negate, bits))?;
                Ok(true)
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_read_text(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        result_to_status(
            err,
            (|| -> Result<(), SiftError> {
                let m = if !sel.is_null() {
                    (*sel).count
                } else {
                    (*cu).v.nrows
                };
                let lazy = !(*cu).seg.is_null()
                    && !unit_inline_impl(cu, col)?
                    && cseg_dict_lazy((*cu).seg, col, m);
                let arena = (*(*cu).src).arena;
                let vo = alloc_zero_in_typed::<u64>(arena, m as usize + 1)?;
                let mut c = <SiftColVecC as FromZeros>::new_zeroed();
                read_sel_impl(cu, col, sel, arena, lazy, &mut c)?;
                let (mut sb_buf, mut sb_len, mut sb_cap) = (ptr::null_mut(), 0usize, 0usize);
                let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY as usize];
                for k in 0..m {
                    let (mut s, mut slen) = (EMPTY_CSTR.as_ptr() as *const c_char, 0u32);
                    if !(!c.nulls.is_null() && bit_test(c.nulls, k)) {
                        let code = *c.codes.add(k as usize);
                        if lazy {
                            cseg_dict_get_try(
                                (*cu).seg,
                                col,
                                code,
                                &mut slen,
                                buf.as_mut_ptr() as *mut c_char,
                                &mut s,
                            )?;
                        } else {
                            let d = &*c.dict;
                            let o0 = *d.off.add(code as usize);
                            let o1 = *d.off.add(code as usize + 1);
                            s = d.bytes.add(o0 as usize);
                            slen = o1 - o0;
                        }
                    }
                    host_result!(sb_append_try(
                        arena,
                        &mut sb_buf,
                        &mut sb_len,
                        &mut sb_cap,
                        s,
                        slen
                    ))?;
                    *vo.add(k as usize + 1) = sb_len as u64;
                }
                *vec = c;
                (*vec).store = i32::from(SIFT_COLS_VAR);
                (*vec).codes = ptr::null();
                (*vec).dict = ptr::null();
                (*vec).voff = vo;
                (*vec).vbytes = if sb_buf.is_null() {
                    EMPTY_CSTR.as_ptr() as *const c_char
                } else {
                    sb_buf
                };
                Ok(())
            })(),
        )
    }
}
pub unsafe fn sift_rs_col_leaf_windowed(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut bool,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        status_out(
            (|| -> Result<bool, SiftError> {
                let cu = (*unit).priv_ptr as *mut ColUnitC;
                let schema: *const SiftColSchema = (*(*cu).src).schema;
                let def = &*(*schema).cols.add(col as usize);
                if (*cu).seg.is_null() || def.parent >= 0 {
                    return Ok(false);
                }
                match def.store {
                    SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8 => Ok(true),
                    SIFT_COLS_STR => Ok(!unit_inline_impl(cu, col)?),
                    _ => Ok(false),
                }
            })(),
            out,
            err,
        )
    }
}
pub unsafe fn sift_rs_col_read_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    lo: u32,
    m: u32,
    vec: *mut SiftColVecC,
    cx: *mut HostMemCtx,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        result_to_status(
            err,
            (|| -> Result<(), SiftError> {
                let cu = (*unit).priv_ptr as *mut ColUnitC;
                let idx = palloc_typed::<u32>((m as usize).max(1))?;
                for k in 0..m {
                    *idx.add(k as usize) = lo + k;
                }
                let schema: *const SiftColSchema = (*(*cu).src).schema;
                let store = (*(*schema).cols.add(col as usize)).store;
                let res = if store == SIFT_COLS_STR && cseg_dict_inplace((*cu).seg, col) {
                    read_strs_inplace(cu, col, idx, m, cx, vec)
                } else {
                    read_idx_impl(cu, col, idx, m, cx, false, vec)
                };
                pg_free(idx);
                res
            })(),
        )
    }
}
pub unsafe fn sift_rs_col_lane_n(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = (*(*cu).src).schema;
        let parent = i32::from((*(*schema).cols.add(col as usize)).parent);
        if parent < 0 {
            *out = (*cu).v.nrows;
            return SiftStatus::Ok;
        }
        status_out(ensure_group(cu, parent).map(|g| (*g).nelems), out, err)
    }
}
pub(crate) unsafe fn sift_rs_col_read_lane(
    unit: *const SiftColUnitC,
    col: c_int,
    lane: c_int,
    dst: *mut u8,
    isnull: *mut u8,
    info: &mut SiftColLaneInfoC,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        result_to_status(
            err,
            (|| -> Result<(), SiftError> {
                let schema: *const SiftColSchema = (*(*cu).src).schema;
                let def = &*(*schema).cols.add(col as usize);
                let n = if def.parent < 0 {
                    (*cu).v.nrows
                } else {
                    (*ensure_group(cu, i32::from(def.parent))?).nelems
                };
                sift_pg_base::zero::zero_slice(info, 1);
                (*info).n = n;
                let fits = if def.kind == SIFT_COLK_GROUP {
                    lane == SIFT_COLL_I32
                } else {
                    match def.store {
                        SIFT_COLS_INT => lane == SIFT_COLL_I32 || lane == SIFT_COLL_I64,
                        SIFT_COLS_F4 | SIFT_COLS_F8 => lane == SIFT_COLL_F64,
                        SIFT_COLS_STR => lane == SIFT_COLL_CODE,
                        _ => false,
                    }
                };
                if !fits {
                    return Err(host_fail(|eb| {
                        invariant_fail_try(c"sift_col: leaf cannot be read as lane".as_ptr(), eb)
                    }));
                }
                if lane == SIFT_COLL_CODE {
                    let mut lazy_ok = false;
                    if !(*cu).seg.is_null() && !unit_inline_impl(cu, col)? {
                        cseg_dict_view_lazy_try((*cu).seg, col, &mut (*info).dict, &mut lazy_ok)?;
                    }
                    if lazy_ok {
                        (*info).dict.id = dict_id_impl(cu, col);
                    } else {
                        let dict = unit_dict_impl(cu, col)?;
                        crate::table::col::dict::sift_cdict_view(
                            dict,
                            dict_id_impl(cu, col),
                            &raw mut (*info).dict,
                        );
                    }
                }
                let mut nulls: *const u64 = ptr::null();
                let mut c = <SiftCChunkC as FromZeros>::new_zeroed();
                if def.kind == SIFT_COLK_GROUP {
                    let g = ensure_group(cu, col)?;
                    sift_pg_base::guard::copy_opt((*g).counts, dst as *mut u32, n as usize);
                    nulls = (*g).nulls;
                    (*info).ovf = !(*g).ovf.is_null();
                } else if !unit_chunk_impl(cu, col, &mut c)? {
                    let elem_sz = match lane {
                        SIFT_COLL_I32 | SIFT_COLL_CODE => 4usize,
                        _ => 8usize,
                    };
                    sift_pg_base::zero::zero_slice(dst, n as usize * elem_sz);
                    if !isnull.is_null() {
                        sift_pg_base::zero::fill_bytes(isnull, 1, n as usize);
                    }
                    (*info).nulls = !isnull.is_null();
                } else {
                    if c.n != n {
                        return Err(host_fail(|eb| {
                            damage_corrupt_try(c"chunk value count mismatch".as_ptr(), eb)
                        }));
                    }
                    host_result!(cchunk_decode_lane_try(&c, lane, (*info).dict.n, dst))?;
                    (*(*cu).src).cnt.bytes_decoded += c.paylen as u64;
                    nulls = c.nulls;
                    (*info).ovf = !c.ovf.is_null();
                }
                if !nulls.is_null() && !isnull.is_null() {
                    bits_to_flags(nulls, n, isnull);
                    (*info).nulls = true;
                }
                Ok(())
            })(),
        )
    }
}
pub unsafe fn sift_rs_col_group_offsets(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut *const u32,
    err: &mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = (*(*cu).src).schema;
        if (*(*schema).cols.add(col as usize)).kind != SIFT_COLK_GROUP {
            *out = ptr::null();
            return SiftStatus::Ok;
        }
        status_out(
            ensure_group(cu, col).map(|g| (*g).eoff as *const u32),
            out,
            err,
        )
    }
}
pub unsafe fn sift_col_unit_ref(
    unit: *const SiftColUnitC,
    seg: *mut *mut sift_pg_col::host::types::SiftColSegmentC,
    u: &mut u32,
) -> bool {
    unsafe {
        let cu = (*unit).priv_ptr as *const ColUnitC;
        if (*cu).seg.is_null() {
            return false;
        }
        *seg = (*cu).seg;
        *u = (*cu).u;
        true
    }
}
pub unsafe fn sift_rs_col_row_tids(
    unit: *const SiftColUnitC,
    ords: *const u32,
    n: u32,
    tids: *mut CItemPointerData,
) -> Result<(), SiftError> {
    unsafe {
        let cu = (*unit).priv_ptr.cast::<ColUnitC>();
        let keys = sift_pg_base::pg::mem::alloc_typed::<u64>(n as usize, false)?;
        let result = host_result!(crate::core::unit_read::sift_rs_cunit_row_keys(
            &raw const (*cu).v,
            (*cu).sb,
            ords,
            n,
            keys
        ));
        if result.is_ok() {
            for (i, &key) in crate::guard::opt_slice(keys, n as usize).iter().enumerate() {
                tids.add(i).write(key_to_tid(key));
            }
        }
        pg_free(keys);
        result
    }
}
pub unsafe extern "C" fn sift_rs_col_tids(
    unit: *const SiftColUnitC,
    sel: *const SiftColSelC,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let (bits, n, count) = ((*sel).bits, (*sel).n, (*sel).count);
        let rows = || {
            crate::guard::opt_slice(bits, n.div_ceil(64) as usize)
                .iter()
                .enumerate()
                .flat_map(|(w, &word)| {
                    core::iter::successors((word != 0).then_some(word), |&x| {
                        let next = x & (x - 1);
                        (next != 0).then_some(next)
                    })
                    .map(move |x| w as u32 * 64 + x.trailing_zeros())
                })
        };
        if (*cu).keys.is_null() && count <= n / 4 {
            let ords = match palloc_typed::<u32>(count as usize) {
                Ok(ords) => ords,
                Err(e) => return crate::guard::write_error(err, &e),
            };
            let mut k = 0;
            for row in rows() {
                ords.add(k).write(row);
                k += 1;
            }
            let result = sift_rs_col_row_tids(unit, ords, k as u32, tids);
            pg_free(ords);
            return result_to_status(err, result);
        }
        let keys = match unit_keys_impl(cu) {
            Ok(v) => v,
            Err(e) => return crate::guard::write_error(err, &e),
        };
        for (i, row) in rows().enumerate() {
            tids.add(i).write(key_to_tid(keys.add(row as usize).read()));
        }
        SiftStatus::Ok
    }
}
/// C-ABI mirror of `SiftColUnitIndex`.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct SiftColUnitIndexC {
    pub v: SiftCUnitViewC,
}
pub(crate) unsafe fn sift_rs_col_unit_index(
    unit: *const SiftColUnitC,
) -> Result<*mut SiftColUnitIndexC, SiftError> {
    unsafe {
        let mut v = (*(*unit).priv_ptr.cast::<ColUnitC>()).v;
        if v.keyed {
            return Ok(ptr::null_mut());
        }
        let sparse = (0..v.npages)
            .map(|p| crate::core::unit_read::sift_cunit_page_sparse_len(&v, p) as usize)
            .sum::<usize>();
        let pages = v.npages as usize;
        let ix = palloc_typed::<SiftColUnitIndexC>(1)?;
        let rowstart = palloc_typed::<u32>(pages + 1)?;
        let maxoff = palloc_typed::<u16>(pages.max(1))?;
        let bytes = palloc_typed::<u8>(sparse.max(1))?;
        crate::guard::copy_opt(v.rowstart, rowstart, pages + 1);
        crate::guard::copy_opt(v.maxoff, maxoff, pages);
        crate::guard::copy_opt(v.sparse, bytes, sparse);
        v.rowstart = rowstart;
        v.maxoff = maxoff;
        v.sparse = bytes;
        ix.write(SiftColUnitIndexC { v });
        Ok(ix)
    }
}
/// The row of `key` in the indexed unit, `u32::MAX` when it holds none.
pub unsafe fn sift_rs_col_unit_index_find(ix: *const SiftColUnitIndexC, sb: u32, key: u64) -> u32 {
    let mut row = [0u32; 1];
    let found =
        unsafe { crate::core::unit_read::sift_cunit_find_rows(&(*ix).v, sb, &[key], 1, &mut row) };
    if found != 0 { row[0] } else { u32::MAX }
}
