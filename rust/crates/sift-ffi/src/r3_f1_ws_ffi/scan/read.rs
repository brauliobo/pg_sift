//! `src/col/f1/scan/read.c` live Rust implementation.

use crate::r3_f1_ws_ffi::scan::source::src_field;
use core::ffi::{c_char, c_int, c_void};
use core::mem::size_of;
use core::ptr;
use sift_abi::col::SIFT_COLS_F4;
use sift_abi::col::SIFT_COLS_F8;
use sift_abi::col::SIFT_COLS_INT;
use sift_abi::col::SIFT_COLS_STR;
use sift_abi::col::SIFT_COLS_VAR;
use sift_abi::ffi::CItemPointerData;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};

use crate::am_table_ffi::col_api::SiftColSchema;
use crate::am_table_ffi::f1_dict::{SiftColDictC, SiftColValueC};
use crate::flip2_f1::{SiftCChunkC, SiftCUnitViewC};
use crate::r3_f1_ws_ffi::abi::{SiftColLaneInfoC, SiftColSelC, SiftColUnitC, SiftColVecC};
use crate::r3_f1_ws_ffi::reader_unit::col_f8_from_key;
use crate::r3_f1_ws_ffi::scan::unit::{
    col_nwords, dict_id_impl, unit_chunk_impl, unit_chunk_raw_impl, unit_chunk_sel_impl,
    unit_dict_impl, unit_inline_impl,
};
use crate::r3_f1_ws_ffi::scan::{
    CS_OFF_ARENA, CS_OFF_CNT, CS_OFF_SCHEMA, ColGroupC, ColUnitC, SIFT_COLENC_ISTR,
    SiftColCountersFullC, alloc_in_try as r3_b_alloc_in_try,
    alloc_zero_in_try as r3_b_alloc_zero_in_try, bit_set, bit_test, check_status,
    palloc_try as r3_b_palloc_try, pfree_try as r3_b_pfree_try, r3_c_bits_to_flags,
    r3_c_bits_to_idx, r3_c_cchunk_decode_lane_try, r3_c_cchunk_decode_try, r3_c_cchunk_strs_try,
    r3_c_ccodes_below_try, r3_c_cdict_find, r3_c_cdict_match_try, r3_c_cdict_view,
    r3_c_cseg_dict_get_try, r3_c_cseg_dict_inplace, r3_c_cseg_dict_lazy, r3_c_cseg_dict_search_try,
    r3_c_cseg_dict_view_lazy_try, r3_c_cunit_find_rows_try, r3_c_cunit_keys_try,
    r3_c_cunit_page_sparse_len, r3_c_cunit_row_keys_try, r3_c_filter_inline_text_pg_try,
    r3_c_read_fail_hook_try, r3_c_unit_group_pg_try, set_ones,
};

const SIFT_COLL_I32: c_int = 0;
const SIFT_COLL_I64: c_int = 1;
const SIFT_COLL_F64: c_int = 2;
const SIFT_COLL_CODE: c_int = 3;
use sift_abi::col::SIFT_COLOP_EQ;
const SIFT_COL_PAD: usize = 64;
const SIFT_COL_IDXPAD: usize = 16;
const SIFT_COL_DICT_MAX_ENTRY: usize = 255;

static EMPTY_CSTR: [u8; 1] = [0];

unsafe extern "C" {
    fn r3_c_damage_corrupt_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn r3_c_invariant_fail_try(msg: *const c_char, err: *mut SiftErrBuf) -> SiftStatus;
    fn r3_c_sb_append_try(
        cx: *mut HostMemCtx,
        buf: *mut *mut c_char,
        len: *mut usize,
        cap: *mut usize,
        s: *const c_char,
        slen: u32,
        err: *mut SiftErrBuf,
    ) -> SiftStatus;
}

#[inline]
unsafe fn src_cnt(src: *mut c_void) -> *mut SiftColCountersFullC {
    // SAFETY: Caller guarantees `src` is valid.
    unsafe { (src as *mut u8).add(CS_OFF_CNT) as *mut SiftColCountersFullC }
}

#[inline]
fn key_to_tid(k: u64, tid: &mut CItemPointerData) {
    let blk = (k >> 16) as u32;
    let off = (k & 0xFFFF) as u16;
    tid.bi_hi = (blk >> 16) as u16;
    tid.bi_lo = (blk & 0xFFFF) as u16;
    tid.ip_posid = off;
}

unsafe fn gather_bits(
    cx: *mut HostMemCtx,
    src: *const u64,
    idx: *const u32,
    m: u32,
    err: *mut SiftErrBuf,
) -> Result<*mut u64, SiftStatus> {
    // SAFETY: `src` and `idx` cover `m` entries.
    unsafe {
        let mut p = ptr::null_mut();
        check_status(r3_b_alloc_zero_in_try(
            cx,
            col_nwords(m) * size_of::<u64>(),
            &mut p,
            err,
        ))?;
        let out = p as *mut u64;
        let mut any = false;
        for k in 0..m {
            if bit_test(src, *idx.add(k as usize)) {
                bit_set(out, k);
                any = true;
            }
        }
        Ok(if any { out } else { ptr::null_mut() })
    }
}

unsafe fn read_strs(
    arena: *mut HostMemCtx,
    c: *const SiftCChunkC,
    idx: *const u32,
    m: u32,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `vec` is valid.
    unsafe {
        let mut vo_p = ptr::null_mut();
        check_status(r3_b_alloc_zero_in_try(
            arena,
            (m as usize + 1) * size_of::<u64>(),
            &mut vo_p,
            err,
        ))?;
        let vo = vo_p as *mut u64;
        (*vec).voff = vo;
        (*vec).vbytes = EMPTY_CSTR.as_ptr() as *const c_char;
        if c.is_null() {
            return Ok(());
        }
        let mut off = ptr::null_mut();
        let mut bytes = ptr::null_mut();
        check_status(r3_c_cchunk_strs_try(c, arena, &mut off, &mut bytes, err))?;
        for k in 0..m as usize {
            let len = if !idx.is_null() {
                let r = *idx.add(k) as usize;
                *off.add(r + 1) - *off.add(r)
            } else {
                *off.add(k + 1) - *off.add(k)
            };
            *vo.add(k + 1) = *vo.add(k) + len as u64;
        }
        (*vec).vbytes = bytes;
        if idx.is_null() {
            return Ok(());
        }
        let mut dst_p = ptr::null_mut();
        check_status(r3_b_alloc_in_try(
            arena,
            *vo.add(m as usize) as usize + 1,
            &mut dst_p,
            err,
        ))?;
        let dst = dst_p as *mut u8;
        for k in 0..m as usize {
            let r = *idx.add(k) as usize;
            let len = (*vo.add(k + 1) - *vo.add(k)) as usize;
            if len > 0 {
                ptr::copy_nonoverlapping(
                    (bytes as *const u8).add(*off.add(r) as usize),
                    dst.add(*vo.add(k) as usize),
                    len,
                );
            }
        }
        (*vec).vbytes = dst as *const c_char;
        Ok(())
    }
}

unsafe fn read_positions(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    total: u32,
    arena: *mut HostMemCtx,
    codes_only: bool,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `cu` and `vec` are valid.
    unsafe {
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let def = &*(*schema).cols.add(col as usize);
        let mut keys_p = ptr::null_mut();
        check_status(r3_b_alloc_zero_in_try(
            arena,
            (m as usize + SIFT_COL_PAD / 8) * size_of::<i64>(),
            &mut keys_p,
            err,
        ))?;
        let keys = keys_p as *mut i64;
        let mut c = core::mem::zeroed::<SiftCChunkC>();
        let present = unit_chunk_sel_impl(cu, col, idx, m, &mut c, err)?;
        (*vec).store = def.store as c_int;
        (*vec).n = m;
        check_status(r3_c_read_fail_hook_try(col, err))?;
        if !present {
            let mut nulls_p = ptr::null_mut();
            check_status(r3_b_alloc_zero_in_try(
                arena,
                col_nwords(m) * size_of::<u64>(),
                &mut nulls_p,
                err,
            ))?;
            set_ones(nulls_p as *mut u64, m);
            (*vec).nulls = nulls_p as *const u64;
        } else {
            if c.n != total {
                return Err(r3_c_damage_corrupt_try(
                    c"chunk value count mismatch".as_ptr(),
                    err,
                ));
            }
            check_status(r3_c_cchunk_decode_try(&c, idx, m, keys, err))?;
            (*src_cnt((*cu).src)).bytes_decoded += c.paylen as u64;
            (*vec).nulls = if c.nulls.is_null() {
                ptr::null()
            } else if !idx.is_null() {
                gather_bits(arena, c.nulls, idx, m, err)?
            } else {
                c.nulls
            };
            (*vec).ovf = if c.ovf.is_null() {
                ptr::null()
            } else if !idx.is_null() {
                gather_bits(arena, c.ovf, idx, m, err)?
            } else {
                c.ovf
            };
        }
        match def.store {
            SIFT_COLS_INT => (*vec).i = keys,
            SIFT_COLS_F4 | SIFT_COLS_F8 => {
                let f = crate::r3_f1_ws_ffi::alloc_in_typed::<f64>(arena, m as usize + 1, err)?;
                for k in 0..m as usize {
                    *f.add(k) = col_f8_from_key(*keys.add(k));
                }
                (*vec).f = f;
            }
            SIFT_COLS_STR => {
                let codes = crate::r3_f1_ws_ffi::alloc_in_typed::<u32>(arena, m as usize + 1, err)?;
                for k in 0..m as usize {
                    *codes.add(k) = *keys.add(k) as u32;
                }
                (*vec).codes = codes;
                if !codes_only {
                    let d = crate::r3_f1_ws_ffi::alloc_in_typed::<SiftColDictC>(arena, 1, err)?;
                    let mut lazy_ok = false;
                    if (*cu).dict_lazy && !(*cu).seg.is_null() && !unit_inline_impl(cu, col, err)? {
                        check_status(r3_c_cseg_dict_view_lazy_try(
                            (*cu).seg,
                            col,
                            d,
                            &mut lazy_ok,
                            err,
                        ))?;
                    }
                    if lazy_ok {
                        (*d).id = dict_id_impl(cu, col);
                    } else {
                        let raw_d = if !(*cu).istr.is_null()
                            && !(*(*cu).istr.add(col as usize)).dict.is_null()
                        {
                            (*(*cu).istr.add(col as usize)).dict
                        } else {
                            unit_dict_impl(cu, col, err)?
                        };
                        r3_c_cdict_view(raw_d, dict_id_impl(cu, col), d);
                    }
                    check_status(r3_c_ccodes_below_try(codes, m, (*d).n + 1, err))?;
                    (*vec).dict = d;
                }
            }
            SIFT_COLS_VAR => read_strs(
                arena,
                if present { &c } else { ptr::null() },
                idx,
                m,
                vec,
                err,
            )?,
            _ => {
                return Err(r3_c_invariant_fail_try(
                    c"sift_col: storage class cannot be read yet".as_ptr(),
                    err,
                ));
            }
        }
        Ok(())
    }
}

unsafe fn sel_positions(
    cu: *mut ColUnitC,
    sel: *const SiftColSelC,
    err: *mut SiftErrBuf,
) -> Result<*const u32, SiftStatus> {
    // SAFETY: `cu` and `sel` are valid.
    unsafe {
        let sc = &mut (*cu).selc;
        let same = !sc.idx.is_null()
            && sc.n == (*sel).n
            && sc.count == (*sel).count
            && core::slice::from_raw_parts(sc.bits, (*sel).nwords as usize)
                == core::slice::from_raw_parts((*sel).bits, (*sel).nwords as usize);
        if !same {
            let arena = src_field((*cu).src, CS_OFF_ARENA);
            sc.gen_id += 1;
            sc.n = (*sel).n;
            sc.count = (*sel).count;
            let bbytes = (*sel).nwords as usize * size_of::<u64>();
            let mut bp = ptr::null_mut();
            check_status(r3_b_alloc_in_try(arena, bbytes, &mut bp, err))?;
            ptr::copy_nonoverlapping((*sel).bits as *const u8, bp as *mut u8, bbytes);
            sc.bits = bp as *mut u64;
            let mut ip = ptr::null_mut();
            check_status(r3_b_alloc_in_try(
                arena,
                ((*sel).count as usize + SIFT_COL_IDXPAD) * size_of::<u32>(),
                &mut ip,
                err,
            ))?;
            sc.idx = ip as *mut u32;
            r3_c_bits_to_idx((*sel).bits, (*sel).nwords, 0, sc.idx);
        }
        Ok(sc.idx)
    }
}

unsafe fn group_expand(
    arena: *mut HostMemCtx,
    g: *const ColGroupC,
    idx: *const u32,
    m: u32,
    offsets: &mut *mut u32,
    pos: &mut *mut u32,
    nelems: &mut u32,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `g` and `idx` are valid.
    unsafe {
        let mut ne = 0u32;
        for k in 0..m as usize {
            ne += *(*g).counts.add(*idx.add(k) as usize);
        }
        let off_arr = crate::r3_f1_ws_ffi::alloc_in_typed::<u32>(arena, m as usize + 1, err)?;
        let pos_arr = crate::r3_f1_ws_ffi::alloc_in_typed::<u32>(arena, ne as usize + 1, err)?;
        ne = 0;
        for k in 0..m as usize {
            *off_arr.add(k) = ne;
            let r = *idx.add(k) as usize;
            for e in *(*g).eoff.add(r)..*(*g).eoff.add(r + 1) {
                *pos_arr.add(ne as usize) = e;
                ne += 1;
            }
        }
        *off_arr.add(m as usize) = ne;
        *offsets = off_arr;
        *pos = pos_arr;
        *nelems = ne;
        Ok(())
    }
}

unsafe fn ensure_group(
    cu: *mut ColUnitC,
    group: c_int,
    err: *mut SiftErrBuf,
) -> Result<*mut ColGroupC, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        let g = (*cu).grp.add(group as usize);
        if !(*g).ready {
            check_status(r3_c_unit_group_pg_try(cu, group, err))?;
        }
        Ok(g)
    }
}

unsafe fn read_idx_impl(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    arena: *mut HostMemCtx,
    codes_only: bool,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `cu` and `vec` are valid.
    unsafe {
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let parent = (*(*schema).cols.add(col as usize)).parent as c_int;
        ptr::write_bytes(vec, 0, 1);
        if parent < 0 {
            return read_positions(cu, col, idx, m, (*cu).v.nrows, arena, codes_only, vec, err);
        }
        let g = ensure_group(cu, parent, err)?;
        let (pos, ne, offsets) = if idx.is_null() {
            (ptr::null(), (*g).nelems, (*g).eoff as *const u32)
        } else {
            let (mut offsets, mut pos, mut ne) = (ptr::null_mut(), ptr::null_mut(), 0u32);
            group_expand(
                src_field((*cu).src, CS_OFF_ARENA),
                g,
                idx,
                m,
                &mut offsets,
                &mut pos,
                &mut ne,
                err,
            )?;
            (pos as *const u32, ne, offsets as *const u32)
        };
        read_positions(cu, col, pos, ne, (*g).nelems, arena, codes_only, vec, err)?;
        (*vec).offsets = offsets;
        (*vec).nrows = m;
        Ok(())
    }
}

unsafe fn read_sel_impl(
    cu: *mut ColUnitC,
    col: c_int,
    sel: *const SiftColSelC,
    arena: *mut HostMemCtx,
    codes_only: bool,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `cu` and `vec` are valid.
    unsafe {
        let schema: *const SiftColSchema = src_field((*cu).src, CS_OFF_SCHEMA);
        let parent = (*(*schema).cols.add(col as usize)).parent as c_int;
        let idx = if !sel.is_null() {
            sel_positions(cu, sel, err)?
        } else {
            ptr::null()
        };
        let m = if !sel.is_null() {
            (*sel).count
        } else {
            (*cu).v.nrows
        };
        if !idx.is_null() && parent >= 0 {
            let g = ensure_group(cu, parent, err)?;
            ptr::write_bytes(vec, 0, 1);
            if (*g).selgen != (*cu).selc.gen_id {
                group_expand(
                    src_field((*cu).src, CS_OFF_ARENA),
                    g,
                    idx,
                    m,
                    &mut (*g).seloff,
                    &mut (*g).selpos,
                    &mut (*g).selne,
                    err,
                )?;
                (*g).selgen = (*cu).selc.gen_id;
            }
            read_positions(
                cu,
                col,
                (*g).selpos,
                (*g).selne,
                (*g).nelems,
                arena,
                codes_only,
                vec,
                err,
            )?;
            (*vec).offsets = (*g).seloff;
            (*vec).nrows = m;
            return Ok(());
        }
        read_idx_impl(cu, col, idx, m, arena, codes_only, vec, err)
    }
}

unsafe fn unit_keys_impl(cu: *mut ColUnitC, err: *mut SiftErrBuf) -> Result<*mut u64, SiftStatus> {
    // SAFETY: `cu` is valid.
    unsafe {
        if (*cu).keys.is_null() {
            let mut p = ptr::null_mut();
            check_status(r3_b_alloc_in_try(
                src_field((*cu).src, CS_OFF_ARENA),
                ((*cu).v.nrows as usize + 1) * size_of::<u64>(),
                &mut p,
                err,
            ))?;
            (*cu).keys = p as *mut u64;
            check_status(r3_c_cunit_keys_try(&(*cu).v, (*cu).sb, (*cu).keys, err))?;
        }
        Ok((*cu).keys)
    }
}

unsafe fn read_strs_inplace(
    cu: *mut ColUnitC,
    col: c_int,
    idx: *const u32,
    m: u32,
    cx: *mut HostMemCtx,
    vec: *mut SiftColVecC,
    err: *mut SiftErrBuf,
) -> Result<(), SiftStatus> {
    // SAFETY: `cu`, `idx`, `vec` are valid.
    unsafe {
        let mut ord_p = ptr::null_mut();
        check_status(r3_b_palloc_try(
            (m as usize).max(1) * size_of::<u64>(),
            &mut ord_p,
            err,
        ))?;
        let order = ord_p as *mut u64;
        let body = (|| -> Result<(), SiftStatus> {
            read_idx_impl(cu, col, idx, m, cx, true, vec, err)?;
            let codes = (*vec).codes as *mut u32;
            let mut n = 0usize;
            for k in 0..m {
                if !(!(*vec).nulls.is_null() && bit_test((*vec).nulls, k)) {
                    *order.add(n) = ((*codes.add(k as usize) as u64) << 32) | (k as u64);
                    n += 1;
                }
            }
            core::slice::from_raw_parts_mut(order, n).sort_unstable();
            let mut off_p = ptr::null_mut();
            check_status(r3_b_alloc_in_try(
                cx,
                (n + 1) * size_of::<u32>(),
                &mut off_p,
                err,
            ))?;
            let off = off_p as *mut u32;
            let mut sb_buf = ptr::null_mut();
            let mut sb_len = 0usize;
            let mut sb_cap = 0usize;
            let mut d = 0u32;
            let mut buf = [0u8; SIFT_COL_DICT_MAX_ENTRY];
            for i in 0..n {
                let cur = *order.add(i);
                if i == 0 || (cur >> 32) != (*order.add(i - 1) >> 32) {
                    let mut slen = 0u32;
                    let mut s = ptr::null();
                    check_status(r3_c_cseg_dict_get_try(
                        (*cu).seg,
                        col,
                        (cur >> 32) as u32,
                        &mut slen,
                        buf.as_mut_ptr() as *mut c_char,
                        &mut s,
                        err,
                    ))?;
                    *off.add(d as usize) = sb_len as u32;
                    d += 1;
                    check_status(r3_c_sb_append_try(
                        cx,
                        &mut sb_buf,
                        &mut sb_len,
                        &mut sb_cap,
                        s,
                        slen,
                        err,
                    ))?;
                }
                *codes.add(cur as u32 as usize) = d - 1;
            }
            *off.add(d as usize) = sb_len as u32;
            let dict = crate::r3_f1_ws_ffi::alloc_zero_in_typed::<SiftColDictC>(cx, 1, err)?;
            (*dict).n = d;
            (*dict).off = off;
            (*dict).bytes = if sb_buf.is_null() {
                EMPTY_CSTR.as_ptr() as *const c_char
            } else {
                sb_buf
            };
            (*vec).dict = dict;
            Ok(())
        })();
        let _ = r3_b_pfree_try(ord_p, err);
        body
    }
}

pub(crate) mod ops;
pub use ops::*;
