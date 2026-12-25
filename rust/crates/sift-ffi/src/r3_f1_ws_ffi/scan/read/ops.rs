use super::*;
use crate::st_try;
use sift_abi::col::SIFT_COLK_GROUP;
use sift_abi::ffi::CItemPointerData;

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read_idx(
    unit: *const SiftColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let arena = src_field((*cu).src, CS_OFF_ARENA);
        match read_idx_impl(cu, col, idx, m, arena, false, vec, err) {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let arena = src_field((*cu).src, CS_OFF_ARENA);
        match read_sel_impl(cu, col, sel, arena, false, vec, err) {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// `unit` must be a valid `SiftColUnit`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_lazy_dict(unit: *const SiftColUnitC, on: bool) {
    // SAFETY: Caller supplies a valid `unit`.
    unsafe {
        (*((*unit).priv_ptr as *mut ColUnitC)).dict_lazy = on;
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_dict_match(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    lut: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<bool, SiftStatus> {
            if (*cu).seg.is_null() || unit_inline_impl(cu, col, err)? {
                return Ok(false);
            }
            let mut d = ptr::null_mut();
            check_status(r3_c_cseg_dict_search_try((*cu).seg, col, op, &mut d, err))?;
            if (op as u32) != SIFT_COLOP_EQ {
                check_status(r3_c_cdict_match_try(d, op, c, lut, err))?;
            } else {
                let code = r3_c_cdict_find(d, (*c).v as *const c_char, (*c).len);
                if code >= 0 {
                    *lut.add((code >> 6) as usize) |= 1u64 << (code & 63);
                }
            }
            Ok(true)
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_filter_inline_text(
    unit: *const SiftColUnitC,
    col: c_int,
    op: c_int,
    c: *const SiftColValueC,
    negate: bool,
    bits: *mut u64,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<bool, SiftStatus> {
            if (*cu).seg.is_null() || !unit_inline_impl(cu, col, err)? {
                return Ok(false);
            }
            let mut ch = core::mem::zeroed::<SiftCChunkC>();
            if !unit_chunk_raw_impl(cu, col, &mut ch, err)?
                || ch.enc != SIFT_COLENC_ISTR
                || ch.n != (*cu).v.nrows
            {
                return Ok(false);
            }
            check_status(r3_c_filter_inline_text_pg_try(
                &ch, op, c, negate, bits, err,
            ))?;
            Ok(true)
        })();
        match res {
            Ok(v) => {
                *out = v;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read_text(
    unit: *const SiftColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<(), SiftStatus> {
            let m = if !sel.is_null() {
                (*sel).count
            } else {
                (*cu).v.nrows
            };
            let lazy = !(*cu).seg.is_null()
                && !unit_inline_impl(cu, col, err)?
                && r3_c_cseg_dict_lazy((*cu).seg, col, m);
            let arena = src_field((*cu).src, CS_OFF_ARENA);
            let mut vo_p = ptr::null_mut();
            check_status(r3_b_alloc_zero_in_try(
                arena,
                (m as usize + 1) * size_of::<u64>(),
                &mut vo_p,
                err,
            ))?;
            let vo = vo_p as *mut u64;
            let mut c = core::mem::zeroed::<SiftColVecC>();
            read_sel_impl(cu, col, sel, arena, lazy, &mut c, err)?;
            let mut sb_buf = ptr::null_mut();
            let mut sb_len = 0usize;
            let mut sb_cap = 0usize;
            let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY];
            for k in 0..m {
                let mut s = EMPTY_CSTR.as_ptr() as *const c_char;
                let mut slen = 0u32;
                if !(!c.nulls.is_null() && bit_test(c.nulls, k)) {
                    let code = *c.codes.add(k as usize);
                    if lazy {
                        check_status(r3_c_cseg_dict_get_try(
                            (*cu).seg,
                            col,
                            code,
                            &mut slen,
                            buf.as_mut_ptr() as *mut c_char,
                            &mut s,
                            err,
                        ))?;
                    } else {
                        let d = &*c.dict;
                        let o0 = *d.off.add(code as usize);
                        let o1 = *d.off.add(code as usize + 1);
                        s = d.bytes.add(o0 as usize);
                        slen = o1 - o0;
                    }
                }
                check_status(r3_c_sb_append_try(
                    arena,
                    &mut sb_buf,
                    &mut sb_len,
                    &mut sb_cap,
                    s,
                    slen,
                    err,
                ))?;
                *vo.add(k as usize + 1) = sb_len as u64;
            }
            *vec = c;
            (*vec).store = SIFT_COLS_VAR as c_int;
            (*vec).codes = ptr::null();
            (*vec).dict = ptr::null();
            (*vec).voff = vo;
            (*vec).vbytes = if sb_buf.is_null() {
                EMPTY_CSTR.as_ptr() as *const c_char
            } else {
                sb_buf
            };
            Ok(())
        })();
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_leaf_windowed(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let def = &*(*schema).cols.add(col as usize);
        if (*cu).seg.is_null() || def.parent >= 0 {
            *out = false;
            return SiftStatus::Ok;
        }
        let ok = match def.store {
            SIFT_COLS_INT | SIFT_COLS_F4 | SIFT_COLS_F8 => true,
            SIFT_COLS_STR => match unit_inline_impl(cu, col, err) {
                Ok(inl) => !inl,
                Err(s) => return s,
            },
            _ => false,
        };
        *out = ok;
        SiftStatus::Ok
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read_rows(
    unit: *const SiftColUnitC,
    col: c_int,
    lo: u32,
    m: u32,
    vec: *mut SiftColVecC,
    cx: *mut HostMemCtx,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let mut idx_p = ptr::null_mut();
        st_try!(r3_b_palloc_try(
            (m as usize).max(1) * size_of::<u32>(),
            &mut idx_p,
            err
        ));
        let idx = idx_p as *mut u32;
        for k in 0..m {
            *idx.add(k as usize) = lo + k;
        }
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let store = (*(*schema).cols.add(col as usize)).store;
        let res = if store == SIFT_COLS_STR && r3_c_cseg_dict_inplace((*cu).seg, col) {
            read_strs_inplace(cu, col, idx, m, cx, vec, err)
        } else {
            read_idx_impl(cu, col, idx, m, cx, false, vec, err)
        };
        let _ = r3_b_pfree_try(idx_p, err);
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_lane_n(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let parent = (*(*schema).cols.add(col as usize)).parent as c_int;
        if parent < 0 {
            *out = (*cu).v.nrows;
            return SiftStatus::Ok;
        }
        match ensure_group(cu, parent, err) {
            Ok(g) => {
                *out = (*g).nelems;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_read_lane(
    unit: *const SiftColUnitC,
    col: c_int,
    lane: c_int,
    dst: *mut c_void,
    isnull: *mut u8,
    info: *mut SiftColLaneInfoC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let res = (|| -> Result<(), SiftStatus> {
            let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
            let def = &*(*schema).cols.add(col as usize);
            let n = if def.parent < 0 {
                (*cu).v.nrows
            } else {
                (*ensure_group(cu, def.parent as c_int, err)?).nelems
            };
            ptr::write_bytes(info, 0, 1);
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
                return Err(r3_c_invariant_fail_try(
                    c"sift_col: leaf cannot be read as lane".as_ptr(),
                    err,
                ));
            }
            if lane == SIFT_COLL_CODE {
                let mut lazy_ok = false;
                if !(*cu).seg.is_null() && !unit_inline_impl(cu, col, err)? {
                    check_status(r3_c_cseg_dict_view_lazy_try(
                        (*cu).seg,
                        col,
                        &mut (*info).dict,
                        &mut lazy_ok,
                        err,
                    ))?;
                }
                if lazy_ok {
                    (*info).dict.id = dict_id_impl(cu, col);
                } else {
                    let dict = unit_dict_impl(cu, col, err)?;
                    r3_c_cdict_view(dict, dict_id_impl(cu, col), &mut (*info).dict);
                }
            }
            let mut nulls: *const u64 = ptr::null();
            let mut c = core::mem::zeroed::<SiftCChunkC>();
            if def.kind == SIFT_COLK_GROUP {
                let g = ensure_group(cu, col, err)?;
                ptr::copy_nonoverlapping((*g).counts, dst as *mut u32, n as usize);
                nulls = (*g).nulls;
                (*info).ovf = !(*g).ovf.is_null();
            } else if !unit_chunk_impl(cu, col, &mut c, err)? {
                let elem_sz = match lane {
                    SIFT_COLL_I32 | SIFT_COLL_CODE => 4usize,
                    _ => 8usize,
                };
                ptr::write_bytes(dst as *mut u8, 0, n as usize * elem_sz);
                if !isnull.is_null() {
                    ptr::write_bytes(isnull, 1, n as usize);
                }
                (*info).nulls = !isnull.is_null();
            } else {
                if c.n != n {
                    return Err(r3_c_damage_corrupt_try(
                        c"chunk value count mismatch".as_ptr(),
                        err,
                    ));
                }
                check_status(r3_c_cchunk_decode_lane_try(
                    &c,
                    lane,
                    (*info).dict.n,
                    dst,
                    err,
                ))?;
                (*src_cnt((*cu).src)).bytes_decoded += c.paylen as u64;
                nulls = c.nulls;
                (*info).ovf = !c.ovf.is_null();
            }
            if !nulls.is_null() && !isnull.is_null() {
                r3_c_bits_to_flags(nulls, n, isnull);
                (*info).nulls = true;
            }
            Ok(())
        })();
        match res {
            Ok(()) => SiftStatus::Ok,
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
pub unsafe extern "C" fn sift_rs_col_group_offsets(
    unit: *const SiftColUnitC,
    col: c_int,
    out: *mut *const u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        if (*(*schema).cols.add(col as usize)).kind != SIFT_COLK_GROUP {
            *out = ptr::null();
            return SiftStatus::Ok;
        }
        match ensure_group(cu, col, err) {
            Ok(g) => {
                *out = (*g).eoff;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_col_unit_ref(
    unit: *const SiftColUnitC,
    seg: *mut *mut c_void,
    u: *mut u32,
) -> bool {
    // SAFETY: Caller supplies valid pointers.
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

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_row_tids(
    unit: *const SiftColUnitC,
    ords: *const u32,
    n: u32,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let mut kp = ptr::null_mut();
        st_try!(r3_b_palloc_try(
            (n as usize).max(1) * size_of::<u64>(),
            &mut kp,
            err
        ));
        let keys = kp as *mut u64;
        let st2 = r3_c_cunit_row_keys_try(&(*cu).v, (*cu).sb, ords, n, keys, err);
        if st2 == SiftStatus::Ok {
            for k in 0..n as usize {
                key_to_tid(*keys.add(k), &mut *tids.add(k));
            }
        }
        let _ = r3_b_pfree_try(kp, err);
        st2
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_tids(
    unit: *const SiftColUnitC,
    sel: *const SiftColSelC,
    tids: *mut CItemPointerData,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let cu = (*unit).priv_ptr as *mut ColUnitC;
        let nw = (*sel).n.div_ceil(64);
        if (*cu).keys.is_null() && (*sel).count <= (*sel).n / 4 {
            let mut op = ptr::null_mut();
            st_try!(r3_b_palloc_try(
                ((*sel).count as usize).max(1) * size_of::<u32>(),
                &mut op,
                err,
            ));
            let ords = op as *mut u32;
            let mut k = 0u32;
            for w in 0..nw {
                let mut x = *(*sel).bits.add(w as usize);
                while x != 0 {
                    *ords.add(k as usize) = w * 64 + x.trailing_zeros();
                    k += 1;
                    x &= x - 1;
                }
            }
            let st2 = sift_rs_col_row_tids(unit, ords, k, tids, err);
            let _ = r3_b_pfree_try(op, err);
            return st2;
        }
        let keys = match unit_keys_impl(cu, err) {
            Ok(k) => k,
            Err(s) => return s,
        };
        let mut k = 0usize;
        for w in 0..nw {
            let mut x = *(*sel).bits.add(w as usize);
            while x != 0 {
                let r = (w * 64 + x.trailing_zeros()) as usize;
                key_to_tid(*keys.add(r), &mut *tids.add(k));
                k += 1;
                x &= x - 1;
            }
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

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_index(
    unit: *const SiftColUnitC,
    out: *mut *mut SiftColUnitIndexC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let v = &(*((*unit).priv_ptr as *const ColUnitC)).v;
        if v.keyed {
            *out = ptr::null_mut();
            return SiftStatus::Ok;
        }
        let mut sparse = 0usize;
        for p in 0..v.npages {
            sparse += r3_c_cunit_page_sparse_len(v, p) as usize;
        }
        let res = (|| -> Result<*mut SiftColUnitIndexC, SiftStatus> {
            let mut ix_p = ptr::null_mut();
            let mut rs_p = ptr::null_mut();
            let mut mo_p = ptr::null_mut();
            let mut sp_p = ptr::null_mut();
            check_status(r3_b_palloc_try(
                size_of::<SiftColUnitIndexC>(),
                &mut ix_p,
                err,
            ))?;
            let rs_bytes = (v.npages as usize + 1) * size_of::<u32>();
            let mo_bytes = (v.npages as usize).max(1) * size_of::<u16>();
            check_status(r3_b_palloc_try(rs_bytes, &mut rs_p, err))?;
            check_status(r3_b_palloc_try(mo_bytes, &mut mo_p, err))?;
            check_status(r3_b_palloc_try(sparse.max(1), &mut sp_p, err))?;
            let ix = ix_p as *mut SiftColUnitIndexC;
            (*ix).v = *v;
            ptr::copy_nonoverlapping(v.rowstart as *const u8, rs_p as *mut u8, rs_bytes);
            if v.npages > 0 {
                ptr::copy_nonoverlapping(
                    v.maxoff as *const u8,
                    mo_p as *mut u8,
                    v.npages as usize * size_of::<u16>(),
                );
            }
            if sparse > 0 {
                ptr::copy_nonoverlapping(v.sparse, sp_p as *mut u8, sparse);
            }
            (*ix).v.rowstart = rs_p as *const u32;
            (*ix).v.maxoff = mo_p as *const u16;
            (*ix).v.sparse = sp_p as *const u8;
            Ok(ix)
        })();
        match res {
            Ok(ix) => {
                *out = ix;
                SiftStatus::Ok
            }
            Err(s) => s,
        }
    }
}

/// # Safety
/// Pointers must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_col_unit_index_find(
    ix: *const SiftColUnitIndexC,
    sb: u32,
    key: u64,
    out: *mut u32,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: Caller supplies valid pointers.
    unsafe {
        let mut row = 0u32;
        let mut found = 0u32;
        st_try!(r3_c_cunit_find_rows_try(
            &(*ix).v,
            sb,
            &key,
            1,
            &mut row,
            &mut found,
            err
        ));
        *out = if found != 0 { row } else { u32::MAX };
        SiftStatus::Ok
    }
}
