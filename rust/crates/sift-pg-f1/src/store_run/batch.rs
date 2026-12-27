//! Live C-ABI cutover for batch execution in `src/col/f1/store_ops.c`.

use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::{SIFT_VEC_LEN, SIFT_VEC_WORDS};
use sift_abi::pg::{
    BOOLOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, NAMEDATALEN, NAMEOID, NUMERICOID,
};
use sift_pg_base::host_result;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::abi::src::SiftF1SrcC;
use crate::abi::ws::{
    PG_ENUM_TYPE_KIND, SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SIFT_F1_JSON_NUM_MATCH,
    SIFT_F1_JSON_PRESENT, SIFT_F1_JSON_TYPE, SIFT_F1_JSON_VALUE, SIFT_SRC_DICT_ENTRY, SVEC_BOOL,
    SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, SiftAggBatchC,
    SiftAggGranCountsC, SiftSrcDictC, SiftSrcVecC, SiftStrViewC, agg_in_vec_fill,
    cstring_to_text_datum_try, cube_offer_try, delta_changes_try, delta_next_try, f4_datum,
    f8_datum, get_attname_try, get_base_type_try, get_typtype_try, numeric_datum_try,
    rd_pruned_try, rd_read_try, rd_split_try, rd_tids_try, rd_vet_needed_try, sift_r3_mcxt_reset,
    src_bridge_unit_try, src_fetch_row_try, src_fill_docs_try, src_filter_key_try,
    src_filter_types_try, src_put_f8_int_try, src_put_num_match_try, src_read_presence_try,
    src_read_types_try, src_text_pass_try, src_tid_narrow_try, srcdict_get_try, vexpr_filter_try,
};
use crate::common::err_from_buf;
use crate::common::pg_alloc_aligned as pg_alloc;
use crate::common::unsupported_err;
use crate::core::store_card::SiftSrcLeafC;
use crate::store_run::elem::SiftF1ElemsC;
use crate::store_run::elem::f1_elems_unit_impl;
use crate::store_run::elem::f1_src_fill_elems_impl;
use crate::store_run::member::f1_member_put_impl;
use crate::store_run::member::f1_member_unit_impl;
use crate::store_run::member::sift_f1_member_batch;

#[inline]
unsafe fn src_bit(bits: *const u64, r: u32) -> bool {
    // SAFETY: `bits` covers `r`.
    unsafe { (((*bits.add((r >> 6) as usize)) >> (r & 63)) & 1) != 0 }
}

#[inline]
unsafe fn src_int(data: *const c_void, vtype: c_int, r: u32) -> i64 {
    if vtype == SCV_I32 {
        // SAFETY: `data` holds `i32` entries.
        i64::from(unsafe { *(data as *const i32).add(r as usize) })
    } else {
        // SAFETY: `data` holds `i64` entries.
        unsafe { *(data as *const i64).add(r as usize) }
    }
}

unsafe fn types_pass(sp: *mut SiftF1SrcC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = sp.cast::<c_void>();
        let (ntypes, lay, bits) = ((*sp).ntypes as usize, (*sp).lay, (*sp).bits);
        let mut eb = SiftErrBuf::zeroed();
        for t in 0..ntypes {
            let tt = ptr::addr_of!((*sp).types[t]);
            let is_key = (*tt).key;
            let mut ok = false;
            let st = if is_key {
                src_filter_key_try(s, tt, bits, &mut ok, &mut eb)
            } else {
                src_filter_types_try(
                    s,
                    (*lay).leaf.add((*tt).leaf as usize),
                    (*tt).types,
                    bits,
                    &mut ok,
                    &mut eb,
                )
            };
            if !st.is_ok() {
                return Err(err_from_buf(st, &eb));
            }
            if !ok {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

unsafe fn unit_next(sp: *mut SiftF1SrcC) -> Result<bool, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = sp.cast::<c_void>();
        let (unit_cx, cube, rd, src, ncols, nread, nelem, unit_ptr, read_vec) = (
            (*sp).unit_cx,
            (*sp).cube,
            (*sp).rd,
            (*sp).src,
            (*sp).r#in.ncols as usize,
            (*sp).nread as usize,
            (*sp).nelem as usize,
            ptr::addr_of_mut!((*sp).unit),
            ptr::addr_of_mut!((*sp).read_vec).cast::<SiftSrcVecC>(),
        );

        loop {
            sift_r3_mcxt_reset(unit_cx);
            let has_next = delta_next_try(s)?;
            if !has_next {
                return Ok(false);
            }
            if !cube.is_null() {
                let handled = cube_offer_try(cube, rd, src, unit_ptr)?;
                if handled {
                    continue;
                }
            }
            let unit = *unit_ptr;
            if unit.nsu > 0 {
                rd_split_try(rd, src, unit_ptr)?;
                continue;
            }
            let bridge_ok = src_bridge_unit_try(s)?;
            if !bridge_ok {
                continue;
            }
            let nw = (unit.nrow as usize).div_ceil(64);
            let bits = delta_changes_try(s, unit.sb)?;
            let vet_unit = rd_vet_needed_try(rd, src, unit_ptr)?;

            (*sp).bits = bits;
            (*sp).vet_unit = vet_unit;

            if !types_pass(sp)? {
                continue;
            }
            let text_ok = src_text_pass_try(s)?;
            if !text_ok {
                continue;
            }
            let mut any_live = false;
            for w in 0..nw {
                if *bits.add(w) != 0 {
                    any_live = true;
                    break;
                }
            }
            if !any_live {
                continue;
            }
            for i in 0..ncols {
                let jk = (*sp).jkind[i];
                if jk == SIFT_F1_JSON_TYPE {
                    src_read_types_try(s, i as c_int)?;
                } else if jk == SIFT_F1_JSON_PRESENT {
                    src_read_presence_try(s, i as c_int)?;
                }
            }

            (*sp).units_read += 1;
            (*sp).rows_read += unit.nrow as u64;

            for k in 0..nread {
                sift_pg_base::host_result!(rd_read_try(
                    rd,
                    src,
                    unit_ptr,
                    (*sp).read_leaf[k],
                    read_vec.add(k)
                ))?;
            }
            for i in 0..ncols {
                let m = (*sp).col_mem[i];
                if !m.is_null() {
                    f1_member_unit_impl(&mut *m, read_vec)?;
                }
            }
            for a in 0..nelem {
                let el = (*sp).elem[a].elems as *mut SiftF1ElemsC;
                f1_elems_unit_impl(&mut *el, rd, src, &unit, bits, unit_cx)?;
            }
            (*sp).pos = 0;
            return Ok(true);
        }
    }
}

fn unit_take(sp: &mut SiftF1SrcC, cap: usize) -> usize {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (nrow, pos, bits) = (sp.unit.nrow as usize, sp.pos as usize, sp.bits);
    let nw = nrow.div_ceil(64);
    let mut k = 0usize;
    let start_w = pos >> 6;
    for w in start_w..nw {
        if k >= cap {
            break;
        }
        // SAFETY: `w < nw`.
        let mut word = unsafe { *bits.add(w) };
        if w == start_w {
            word &= u64::MAX << (pos & 63);
        }
        while word != 0 && k < cap {
            let bit = word.trailing_zeros() as usize;
            // SAFETY: `k < cap <= SIFT_VEC_LEN`.
            sp.ords[k] = (w * 64 + bit) as u32;
            k += 1;
            word &= word - 1;
        }
    }
    let next_pos = if k == cap {
        // SAFETY: `k > 0`.
        (sp.ords[k - 1] as usize) + 1
    } else {
        nrow
    };
    // SAFETY: writes `s->pos`.
    sp.pos = next_pos as c_int;
    k
}

pub(crate) fn srcdict_lookup(
    dict: &SiftSrcDictC,
    code: u32,
    buf: &mut [c_char; SIFT_SRC_DICT_ENTRY],
) -> Result<(*const c_char, u32), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        if !dict.off.is_null() {
            let o0 = *dict.off.add(code as usize) as usize;
            let o1 = *dict.off.add(code as usize + 1) as usize;
            return Ok((dict.bytes.add(o0), (o1 - o0) as u32));
        }
        let mut l = 0u32;
        let ptr_out = srcdict_get_try(dict, code, &mut l, buf.as_mut_ptr())?;
        Ok((ptr_out, l))
    }
}

unsafe fn src_vet_batch(base: *mut c_void, out: &mut SiftAggBatchC) -> Result<bool, SiftError> {
    let sp = base.cast::<SiftF1SrcC>();
    let mut ok = false;
    // SAFETY: calls `sift_rs_f1_src_vet` directly in Rust (zero C roundtrip).
    unsafe {
        crate::engine::misc_driver::sift_rs_f1_src_vet(
            base,
            c_int::from(out.n),
            (*sp).unit.nrow,
            (*sp).vet_from,
            (*sp).ords.as_ptr(),
            out.mask,
            (*sp).mask.as_mut_ptr(),
            &mut ok,
        )
    }?;
    unsafe { out.mask = (*sp).mask.as_ptr() };
    Ok(ok)
}

unsafe fn code_datum(
    batch_cx: *mut HostMemCtx,
    typid: u32,
    v: &SiftSrcVecC,
    r: u32,
    image: bool,
) -> Result<usize, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (code, dict) = (*(v.data as *const u32).add(r as usize), &*v.dict);
        let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
        let (p, len) = srcdict_lookup(dict, code, &mut buf)?;
        if image {
            let l = len as usize;
            let dst = pg_alloc(batch_cx, l.max(1), 8, false)? as *mut u8;
            if l > 0 {
                ptr::copy_nonoverlapping(p as *const u8, dst, l);
            }
            return Ok(dst as usize);
        }
        let base_typid = get_base_type_try(typid)?;
        if base_typid != NAMEOID {
            let out = cstring_to_text_datum_try(p, len)?;
            return Ok(out);
        }
        let name = pg_alloc(batch_cx, NAMEDATALEN, 8, true)? as *mut u8;
        let copy_len = (len as usize).min(NAMEDATALEN - 1);
        if copy_len > 0 {
            ptr::copy_nonoverlapping(p as *const u8, name, copy_len);
        }
        Ok(name as usize)
    }
}

fn datum_of(
    sp: &mut SiftF1SrcC,
    i: usize,
    l: &SiftSrcLeafC,
    v: &SiftSrcVecC,
    r: u32,
) -> Result<usize, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let (typid, is_table, batch_cx) = (sp.r#in.col[i].typid, sp.r#in.is_table, sp.batch_cx);
        if l.vtype == SCV_CODE {
            return code_datum(batch_cx, typid, v, r, l.wide || l.arrhead);
        }
        if typid == NUMERICOID {
            let is_nan = !v.ovf.is_null() && src_bit(v.ovf, r);
            let val = if is_nan {
                0
            } else {
                src_int(v.data, l.vtype, r)
            };
            let out = numeric_datum_try(l.scale, val, is_nan)?;
            return Ok(out);
        }
        match typid {
            BOOLOID => Ok(usize::from(src_int(v.data, l.vtype, r) != 0)),
            INT2OID => Ok(((src_int(v.data, l.vtype, r) as i16) as u16) as usize),
            INT4OID | DATEOID => Ok(((src_int(v.data, l.vtype, r) as i32) as u32) as usize),
            FLOAT4OID => {
                let f = if is_table && !v.ovf.is_null() && src_bit(v.ovf, r) {
                    f64::NAN
                } else {
                    *(v.data as *const f64).add(r as usize)
                };
                Ok(f4_datum(f))
            }
            FLOAT8OID => {
                let f = if is_table && !v.ovf.is_null() && src_bit(v.ovf, r) {
                    f64::NAN
                } else {
                    *(v.data as *const f64).add(r as usize)
                };
                Ok(f8_datum(f))
            }
            _ => {
                let tt = get_typtype_try(typid)?;
                let iv = src_int(v.data, l.vtype, r);
                if tt == PG_ENUM_TYPE_KIND {
                    Ok((iv as u32) as usize)
                } else {
                    Ok(iv as usize)
                }
            }
        }
    }
}

unsafe fn put_col(sp: *mut SiftF1SrcC, i: usize, r: u32, n: usize) -> Result<(), SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = sp.cast::<c_void>();
        let (read_slot, l_ptr, col_type, jkind, is_table, indexoid) = (
            (*sp).col_read[i] as usize,
            (*sp).col_leaf[i],
            (*sp).r#in.col[i].r#type,
            (*sp).jkind[i],
            (*sp).r#in.is_table,
            (*sp).r#in.indexoid,
        );
        if jkind == SIFT_F1_JSON_NUM_MATCH {
            src_put_num_match_try(s, i as c_int, r, n as c_int)?;
            return Ok(());
        }
        let v = &*ptr::addr_of!((*sp).read_vec[read_slot]);
        let l = &*l_ptr;
        let is_datum = (col_type as u32) == SVEC_DATUM;
        let ovf = !v.ovf.is_null() && src_bit(v.ovf, r);
        let keyed = ovf && jkind != 0;
        let float_nan = ovf && is_table && (l.typid == FLOAT4OID || l.typid == FLOAT8OID);
        let unheld = (keyed && jkind == SIFT_F1_JSON_VALUE) || float_nan;
        let nan = ovf && !keyed && !is_datum && !float_nan;
        let valid =
            (v.isnull.is_null() || *v.isnull.add(r as usize) == 0 || float_nan) && !keyed && !nan;

        if nan && !(l.typid == NUMERICOID && l.kind == SCL_SCALAR) {
            let attname = get_attname_try(indexoid, l.attno as i16)?;
            let nm = CStr::from_ptr(attname).to_string_lossy();
            return Err(unsupported_err(
                format!("column \"{nm}\" holds a value the stored form cannot hold"),
                "Run the statement with sift.enable_agg = off.",
            ));
        }
        if valid
            && jkind == SIFT_F1_JSON_VALUE
            && l.vtype == SCV_F64
            && (col_type as u32) == SVEC_I64
        {
            let fv = *(v.data as *const f64).add(r as usize);
            host_result!(src_put_f8_int_try(s, i as c_int, n as c_int, fv))?;
            return Ok(());
        }
        let w = n >> 6;
        let bit = 1u64 << (n & 63);
        if unheld {
            *(*sp).unheld[i].add(w) |= bit;
            (*sp).has_unheld[i] = true;
        }

        if valid {
            *(*sp).valid[i].add(w) |= bit;
        }
        if nan {
            *(*sp).nan[i].add(w) |= bit;
            (*sp).has_nan[i] = true;
        }
        let dp = (*sp).data[i];
        match col_type as u32 {
            SVEC_BOOL => {
                *(dp as *mut u8).add(n) = u8::from(valid && src_int(v.data, l.vtype, r) != 0);
            }
            SVEC_I32 => {
                *(dp as *mut i32).add(n) = if valid {
                    src_int(v.data, l.vtype, r) as i32
                } else {
                    0
                };
            }
            SVEC_I64 | SVEC_NUM64 => {
                *(dp as *mut i64).add(n) = if valid {
                    src_int(v.data, l.vtype, r)
                } else {
                    0
                };
            }
            SVEC_F64 => {
                *(dp as *mut f64).add(n) = if float_nan {
                    f64::NAN
                } else if valid {
                    *(v.data as *const f64).add(r as usize)
                } else {
                    0.0
                };
            }
            SVEC_STRVIEW => {
                let sv = (dp as *mut SiftStrViewC).add(n);
                if !valid {
                    ptr::write_bytes(sv, 0, 1);
                } else if !v.dict.is_null() {
                    let code = *(v.data as *const u32).add(r as usize);
                    crate::store_run::elem::f1_strview_impl(
                        (*sp).batch_cx,
                        &mut *sv,
                        &*v.dict,
                        code,
                    )?;
                } else {
                    let s: &[u8] = if src_int(v.data, SCV_I32, r) != 0 {
                        b"true"
                    } else {
                        b"false"
                    };
                    *sv = strview_inline(s);
                }
            }
            _ => {
                *(dp as *mut usize).add(n) = if valid {
                    datum_of(&mut *(sp), i, l, v, r)?
                } else {
                    0
                };
            }
        }

        Ok(())
    }
}

#[inline]
fn strview_inline(bytes: &[u8]) -> SiftStrViewC {
    let mut prefix = [0u8; 4];
    let mut u = [0u8; 8];
    let pfx = bytes.len().min(4);
    prefix[..pfx].copy_from_slice(&bytes[..pfx]);
    if bytes.len() > 4 {
        u[..bytes.len() - 4].copy_from_slice(&bytes[4..]);
    }
    SiftStrViewC {
        len: bytes.len() as u32,
        prefix,
        u,
    }
}

fn batch_start(sp: &mut SiftF1SrcC) {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    unsafe {
        let (batch_cx, ncols, nmasks) =
            (sp.batch_cx, sp.r#in.ncols as usize, sp.r#in.nmasks as usize);
        sift_r3_mcxt_reset(batch_cx);
        sp.has_raises = false;
        for i in 0..ncols {
            ptr::write_bytes(sp.valid[i], 0, SIFT_VEC_WORDS);
            ptr::write_bytes(sp.nan[i], 0, SIFT_VEC_WORDS);
            sp.has_nan[i] = false;
            sp.has_unheld[i] = false;
            let mp = sp.col_mem[i];
            if !mp.is_null() {
                sift_f1_member_batch(mp);
            }
            let up = sp.unheld[i];
            if !up.is_null() {
                ptr::write_bytes(up, 0, SIFT_VEC_WORDS);
            }
            let rp = sp.raises[i];
            if !rp.is_null() {
                ptr::write_bytes(rp, 0, SIFT_VEC_WORDS);
            }
        }
        for m in 0..nmasks {
            ptr::write_bytes(sp.mbits[m], 0, SIFT_VEC_WORDS);
            ptr::write_bytes(sp.mvalid[m], 0, SIFT_VEC_WORDS);
        }
    }
}

unsafe fn batch_fill(sp: *mut SiftF1SrcC) -> Result<usize, SiftError> {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        let s = sp.cast::<c_void>();
        batch_start(&mut *(sp));
        let (rd, src, batch_cx, ncols, nmasks, nelem, score_col, unit_ptr, ords, tids, has_raises) = {
            (*sp).vet_from = -1;
            (
                (*sp).rd,
                (*sp).src,
                (*sp).batch_cx,
                (*sp).r#in.ncols as usize,
                (*sp).r#in.nmasks as usize,
                (*sp).nelem,
                (*sp).score_col,
                ptr::addr_of!((*sp).unit),
                ptr::addr_of!((*sp).ords).cast::<u32>(),
                ptr::addr_of_mut!((*sp).tids).cast(),
                ptr::addr_of_mut!((*sp).has_raises),
            )
        };
        let mut n = 0usize;

        while n < SIFT_VEC_LEN {
            let mut in_unit = (*sp).in_unit;
            if !in_unit {
                in_unit = unit_next(sp)?;
                (*sp).in_unit = in_unit;
                if !in_unit {
                    break;
                }
            }
            let cap = SIFT_VEC_LEN - n;
            let k = unit_take(&mut *(sp), cap);
            rd_tids_try(rd, src, unit_ptr, ords, k as c_int, tids)?;
            for j in 0..k {
                let ord = (*sp).ords[j];
                let dst_n = n + j;
                for i in 0..ncols {
                    let (mp, jk, lp) = ((*sp).col_mem[i], (*sp).jkind[i], (*sp).col_leaf[i]);
                    if !mp.is_null() {
                        f1_member_put_impl(
                            &mut *mp,
                            batch_cx,
                            ord,
                            dst_n as u32,
                            (*sp).data[i],
                            (*sp).valid[i],
                            (*sp).raises[i],
                            has_raises,
                        )?;
                    } else if jk == SIFT_F1_JSON_TYPE {
                        const JT_NAMES: [Option<&[u8]>; 7] = [
                            Some(b"string"),
                            Some(b"number"),
                            Some(b"boolean"),
                            Some(b"object"),
                            Some(b"array"),
                            None,
                            Some(b"null"),
                        ];
                        {
                            let tag = *(*sp).jtag[i].add(ord as usize) as usize;
                            let sv = (*sp).data[i].cast::<SiftStrViewC>().add(dst_n);
                            if let Some(bytes) = JT_NAMES.get(tag).copied().flatten() {
                                *(*sp).valid[i].add(dst_n >> 6) |= 1u64 << (dst_n & 63);
                                *sv = strview_inline(bytes);
                            } else {
                                ptr::write_bytes(sv, 0, 1);
                            }
                        }
                    } else if jk == SIFT_F1_JSON_PRESENT {
                        *(*sp).valid[i].add(dst_n >> 6) |= 1u64 << (dst_n & 63);
                        *(*sp).data[i].cast::<i64>().add(dst_n) =
                            i64::from(*(*sp).jtag[i].add(ord as usize));
                    } else if (i as c_int) != score_col && !lp.is_null() {
                        put_col(sp, i, ord, dst_n)?;
                    }
                }
                for m in 0..nmasks {
                    {
                        let mr = (*sp).mask_read[m] as usize;
                        let ml = (*sp).mask_leaf[m];
                        let mv = &*ptr::addr_of!((*sp).read_vec[mr]);
                        let valid = mv.isnull.is_null() || *mv.isnull.add(ord as usize) == 0;
                        let mw = dst_n >> 6;
                        let mbit = 1u64 << (dst_n & 63);
                        if valid {
                            *(*sp).mvalid[m].add(mw) |= mbit;
                            if src_int(mv.data, (*ml).vtype, ord) != 0 {
                                *(*sp).mbits[m].add(mw) |= mbit;
                            }
                        }
                    }
                }

                let tid = (*sp).tids[j];
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                (*sp).tag[dst_n] = (blk << 16) | u64::from(tid.ip_posid);
            }
            n += k;
            let vet_unit = {
                (*sp).in_unit = k == cap;
                (*sp).vet_unit
            };
            if k > 0 && vet_unit {
                (*sp).vet_from = (n - k) as c_int;
                break;
            }
            if n > 0 && nelem > 0 {
                break;
            }
        }
        for i in 0..ncols {
            agg_in_vec_fill(s, i as c_int, n as u16);
        }
        Ok(n)
    }
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_next(
    base: *mut c_void,
    out: *mut SiftAggBatchC,
    got_out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    // SAFETY: caller upholds C-ABI pointer, alignment, and lifetime invariants.
    unsafe {
        {
            let _f = || {
                let sp = base as *mut SiftF1SrcC;
                let (ndocs, quals, bridge, tid_range, vec_ptr, masks_ptr, mask_ptr, tag_ptr) = (
                    (*sp).ndocs,
                    (*sp).quals as *const c_void,
                    (*sp).bridge,
                    (*sp).tid_range,
                    ptr::addr_of!((*sp).vec).cast::<c_void>(),
                    ptr::addr_of!((*sp).masks).cast(),
                    ptr::addr_of!((*sp).mask).cast::<u64>(),
                    ptr::addr_of!((*sp).tag).cast::<u64>(),
                );

                loop {
                    let n = batch_fill(sp)?;
                    if n == 0 {
                        *got_out = false;
                        return Ok(());
                    }
                    let docs_before_quals = ndocs > 0 && !quals.is_null();

                    *out = SiftAggBatchC {
                        n: n as u16,
                        col: vec_ptr,
                        masks: masks_ptr,
                        mask: ptr::null(),
                        tag: tag_ptr,
                        pad_40: 0,
                    };

                    if !bridge.is_null() {
                        let kept: c_int = sift_pg_base::guard::host_out(0, |output, eb| {
                            let sc = (*sp).score_col;
                            let (sdst, sval) = if sc >= 0 {
                                (
                                    (*sp).data[sc as usize].cast::<f64>(),
                                    (*sp).valid[sc as usize],
                                )
                            } else {
                                (ptr::null_mut(), ptr::null_mut())
                            };
                            crate::engine::misc_driver::sift_rs_f1_src_bridge_narrow(
                                base,
                                c_int::from((*out).n),
                                (*out).tag,
                                sc,
                                (*sp).score.as_ptr(),
                                sdst,
                                sval,
                                output,
                                eb,
                            )
                        })?;
                        if kept <= 0 {
                            continue;
                        }
                        (*out).mask = (*sp).kept.as_ptr();
                    }
                    let vet_from = (*sp).vet_from;
                    if docs_before_quals {
                        if vet_from >= 0 && !src_vet_batch(base, &mut *(out))? {
                            continue;
                        }
                        src_fill_docs_try(base, out)?;
                    }
                    if !quals.is_null() {
                        let kept = vexpr_filter_try(base, out)?;
                        if kept == 0 {
                            continue;
                        }
                        (*out).mask = mask_ptr;
                    }
                    if tid_range {
                        let ok = src_tid_narrow_try(base, out)?;
                        if !ok {
                            continue;
                        }
                    }
                    if !docs_before_quals && vet_from >= 0 && !src_vet_batch(base, &mut *(out))? {
                        continue;
                    }

                    crate::engine::misc_driver::sift_rs_f1_src_fill_heap(
                        base,
                        out.cast(),
                        !docs_before_quals,
                    )?;
                    f1_src_fill_elems_impl(base, &*out)?;
                    *got_out = true;
                    return Ok(());
                }
            };
            sift_pg_base::guard::run_ffi(err, _f)
        }
    }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[allow(clippy::too_many_arguments)]
pub(crate) unsafe fn sift_rs_f1_src_fetch(
    base: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
    out: *mut bool,
) -> Result<(), SiftError> {
    // SAFETY: fetches row and extracts requested attributes via `SIFT_HOST_TRY`.
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    unsafe { host_result!(src_fetch_row_try(base, tag, attnos, n, values, isnull, out)) }
}

/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
pub(crate) unsafe fn sift_rs_f1_granules(
    base: *mut c_void,
    out: *mut SiftAggGranCountsC,
) -> Result<(), SiftError> {
    let sp = base as *const SiftF1SrcC;
    // SAFETY: reads counters from `SiftF1Src` and adds to `out`.
    let (rd, src) = unsafe {
        let o = &mut *out;
        o.read += (*sp).units_read;
        o.pruned_search += (*sp).units_search;
        o.bridge_rows += (*sp).rows_bridge;
        o.rows += (*sp).rows_read;
        o.reread += (*sp).rows_reread;
        ((*sp).rd, (*sp).src)
    };
    // SAFETY: calls `rd->pruned` via `SIFT_HOST_TRY`.
    unsafe { rd_pruned_try(rd, src, out) }
}
