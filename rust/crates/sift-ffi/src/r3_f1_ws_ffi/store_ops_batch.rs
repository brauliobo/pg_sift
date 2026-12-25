//! Live C-ABI cutover for batch execution in `src/col/f1/store_ops.c`.

use crate::guard::host_try;
use core::ffi::{CStr, c_char, c_int, c_void};
use core::ptr;
use sift_abi::agg::SIFT_VEC_LEN;
use sift_abi::agg::SIFT_VEC_WORDS;
use sift_abi::pg::BOOLOID;
use sift_abi::pg::DATEOID;
use sift_abi::pg::FLOAT4OID;
use sift_abi::pg::FLOAT8OID;
use sift_abi::pg::INT2OID;
use sift_abi::pg::INT4OID;
use sift_abi::pg::NAMEDATALEN;
use sift_abi::pg::NAMEOID;
use sift_abi::pg::NUMERICOID;

use sift_abi::{HostMemCtx, SiftErrBuf, SiftStatus};
use sift_host::SiftError;

use crate::ffi_guard;
use crate::flip2_f1::store_card::SiftSrcLeafC;
use crate::r3_f1_ws_ffi::abi::{
    SCL_SCALAR, SCV_CODE, SCV_F64, SCV_I32, SIFT_F1_JSON_NUM_MATCH, SIFT_F1_JSON_PRESENT,
    SIFT_F1_JSON_TYPE, SIFT_F1_JSON_VALUE, SIFT_SRC_DICT_ENTRY, SVEC_BOOL, SVEC_DATUM, SVEC_F64,
    SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_STRVIEW, SiftAggBatchC, SiftAggGranCountsC, SiftSrcDictC,
    SiftSrcVecC, SiftStrViewC, TYPTYPE_ENUM, r3_a_agg_in_vec_fill, r3_a_cstring_to_text_datum_try,
    r3_a_cube_offer_try, r3_a_delta_changes_try, r3_a_delta_next_try, r3_a_f4_datum, r3_a_f8_datum,
    r3_a_get_attname_try, r3_a_get_base_type_try, r3_a_get_typtype_try, r3_a_numeric_datum_try,
    r3_a_rd_pruned_try, r3_a_rd_read_try, r3_a_rd_split_try, r3_a_rd_tids_try,
    r3_a_rd_vet_needed_try, r3_a_src_bridge_unit_try, r3_a_src_fetch_row_try,
    r3_a_src_fill_docs_try, r3_a_src_filter_key_try, r3_a_src_filter_types_try,
    r3_a_src_put_f8_int_try, r3_a_src_put_num_match_try, r3_a_src_read_presence_try,
    r3_a_src_read_types_try, r3_a_src_text_pass_try, r3_a_src_tid_narrow_try, r3_a_srcdict_get_try,
    r3_a_vexpr_filter_try, sift_r3_mcxt_reset,
};
use crate::r3_f1_ws_ffi::abi_src::SiftF1SrcC;
use crate::r3_f1_ws_ffi::store_ops_elem::{
    SiftF1ElemsC, f1_elems_unit_impl, f1_src_fill_elems_impl,
};
use crate::r3_f1_ws_ffi::store_ops_member::{
    f1_member_put_impl, f1_member_unit_impl, sift_f1_member_batch,
};
use crate::r3_f1_ws_ffi::{err_from_buf, pg_alloc, unsupported_err};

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
    let s = sp.cast::<c_void>();
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (ntypes, lay, bits) = unsafe { ((*sp).ntypes as usize, (*sp).lay, (*sp).bits) };
    let mut eb = SiftErrBuf::zeroed();
    for t in 0..ntypes {
        // SAFETY: `t < ntypes <= SIFT_F1_MAX_TYPE_TESTS`.
        let tt = unsafe { ptr::addr_of!((*sp).types[t]) };
        // SAFETY: `tt` points to a valid `SiftF1TypeTestC`.
        let is_key = unsafe { (*tt).key };
        let mut ok = false;
        let st = if is_key {
            // SAFETY: `s`, `tt`, `bits`, `eb` are valid.
            unsafe { r3_a_src_filter_key_try(s, tt, bits, &mut ok, &mut eb) }
        } else {
            // SAFETY: `lay.leaf[tt.leaf]` is valid.
            unsafe {
                r3_a_src_filter_types_try(
                    s,
                    (*lay).leaf.add((*tt).leaf as usize),
                    (*tt).types,
                    bits,
                    &mut ok,
                    &mut eb,
                )
            }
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

unsafe fn unit_next(sp: *mut SiftF1SrcC) -> Result<bool, SiftError> {
    let s = sp.cast::<c_void>();
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (unit_cx, cube, rd, src, ncols, nread, nelem, unit_ptr, read_vec) = unsafe {
        (
            (*sp).unit_cx,
            (*sp).cube,
            (*sp).rd,
            (*sp).src,
            (*sp).r#in.ncols as usize,
            (*sp).nread as usize,
            (*sp).nelem as usize,
            ptr::addr_of_mut!((*sp).unit),
            ptr::addr_of_mut!((*sp).read_vec).cast::<SiftSrcVecC>(),
        )
    };

    loop {
        // SAFETY: resets per-unit MemoryContext.
        unsafe { sift_r3_mcxt_reset(unit_cx) };
        let mut has_next = false;
        crate::guard::host_try(|eb| {
            // SAFETY: advances delta reader via `SIFT_HOST_TRY`.
            unsafe { r3_a_delta_next_try(s, &mut has_next, eb) }
        })?;
        if !has_next {
            return Ok(false);
        }
        if !cube.is_null() {
            let mut handled = false;
            crate::guard::host_try(|eb| {
                // SAFETY: offers unit to cube sink via `SIFT_HOST_TRY`.
                unsafe { r3_a_cube_offer_try(cube, rd, src, unit_ptr, &mut handled, eb) }
            })?;
            if handled {
                continue;
            }
        }
        // SAFETY: reads `s->unit`.
        let unit = unsafe { *unit_ptr };
        if unit.nsu > 0 {
            crate::guard::host_try(|eb| {
                // SAFETY: splits superunit via `SIFT_HOST_TRY`.
                unsafe { r3_a_rd_split_try(rd, src, unit_ptr, eb) }
            })?;
            continue;
        }
        let mut bridge_ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: checks bridge unit pruning via `SIFT_HOST_TRY`.
            unsafe { r3_a_src_bridge_unit_try(s, &mut bridge_ok, eb) }
        })?;
        if !bridge_ok {
            continue;
        }
        let nw = (unit.nrow as usize).div_ceil(64);
        let mut bits: *mut u64 = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: reads delta liveness bits via `SIFT_HOST_TRY`.
            unsafe { r3_a_delta_changes_try(s, unit.sb, &mut bits, eb) }
        })?;
        let mut vet_unit = false;
        crate::guard::host_try(|eb| {
            // SAFETY: checks `rd->vet_needed` via `SIFT_HOST_TRY`.
            unsafe { r3_a_rd_vet_needed_try(rd, src, unit_ptr, &mut vet_unit, eb) }
        })?;
        // SAFETY: `sp` points to a valid `SiftF1Src`.
        unsafe {
            (*sp).bits = bits;
            (*sp).vet_unit = vet_unit;
        }
        // SAFETY: applies type tests.
        if !unsafe { types_pass(sp)? } {
            continue;
        }
        let mut text_ok = false;
        crate::guard::host_try(|eb| {
            // SAFETY: applies text filter via `SIFT_HOST_TRY`.
            unsafe { r3_a_src_text_pass_try(s, &mut text_ok, eb) }
        })?;
        if !text_ok {
            continue;
        }
        let mut any_live = false;
        for w in 0..nw {
            // SAFETY: `bits` holds `nw` words.
            if unsafe { *bits.add(w) } != 0 {
                any_live = true;
                break;
            }
        }
        if !any_live {
            continue;
        }
        for i in 0..ncols {
            // SAFETY: `i < ncols <= SIFT_AGG_MAX_COLS`.
            let jk = unsafe { (*sp).jkind[i] };
            if jk == SIFT_F1_JSON_TYPE {
                crate::guard::host_try(|eb| {
                    // SAFETY: reads JSON types via `SIFT_HOST_TRY`.
                    unsafe { r3_a_src_read_types_try(s, i as c_int, eb) }
                })?;
            } else if jk == SIFT_F1_JSON_PRESENT {
                crate::guard::host_try(|eb| {
                    // SAFETY: reads JSON presence via `SIFT_HOST_TRY`.
                    unsafe { r3_a_src_read_presence_try(s, i as c_int, eb) }
                })?;
            }
        }
        // SAFETY: updates `units_read` and `rows_read`.
        unsafe {
            (*sp).units_read += 1;
            (*sp).rows_read += unit.nrow as u64;
        }
        for k in 0..nread {
            crate::guard::host_try(|eb| {
                // SAFETY: reads leaf `read_leaf[k]` into `read_vec[k]`.
                unsafe {
                    r3_a_rd_read_try(rd, src, unit_ptr, (*sp).read_leaf[k], read_vec.add(k), eb)
                }
            })?;
        }
        for i in 0..ncols {
            // SAFETY: `col_mem[i]` is null or valid `SiftF1MemberC*`.
            let m = unsafe { (*sp).col_mem[i] };
            if !m.is_null() {
                // SAFETY: updates member for current unit.
                unsafe { f1_member_unit_impl(&mut *m, read_vec)? };
            }
        }
        for a in 0..nelem {
            // SAFETY: updates shredded array reader for current unit.
            unsafe {
                let el = (*sp).elem[a].elems as *mut SiftF1ElemsC;
                f1_elems_unit_impl(&mut *el, rd, src, &unit, bits, unit_cx)?;
            }
        }
        // SAFETY: resets `s->pos = 0`.
        unsafe { (*sp).pos = 0 };
        return Ok(true);
    }
}

unsafe fn unit_take(sp: *mut SiftF1SrcC, cap: usize) -> usize {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    let (nrow, pos, bits) = unsafe { ((*sp).unit.nrow as usize, (*sp).pos as usize, (*sp).bits) };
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
            unsafe { (*sp).ords[k] = (w * 64 + bit) as u32 };
            k += 1;
            word &= word - 1;
        }
    }
    let next_pos = if k == cap {
        // SAFETY: `k > 0`.
        unsafe { ((*sp).ords[k - 1] as usize) + 1 }
    } else {
        nrow
    };
    // SAFETY: writes `s->pos`.
    unsafe { (*sp).pos = next_pos as c_int };
    k
}

pub(crate) unsafe fn srcdict_lookup(
    dict: &SiftSrcDictC,
    code: u32,
    buf: &mut [c_char; SIFT_SRC_DICT_ENTRY],
) -> Result<(*const c_char, u32), SiftError> {
    if !dict.off.is_null() {
        // SAFETY: `dict.off` has `dict.n + 1` entries.
        unsafe {
            let o0 = *dict.off.add(code as usize) as usize;
            let o1 = *dict.off.add(code as usize + 1) as usize;
            return Ok((dict.bytes.add(o0), (o1 - o0) as u32));
        }
    }
    let mut l = 0u32;
    let mut ptr_out = ptr::null();
    // SAFETY: `dict`, `buf`, `eb` are valid.
    host_try(|eb| unsafe {
        r3_a_srcdict_get_try(dict, code, &mut l, buf.as_mut_ptr(), &mut ptr_out, eb)
    })?;
    Ok((ptr_out, l))
}

unsafe fn src_vet_batch(base: *mut c_void, out: *mut SiftAggBatchC) -> Result<bool, SiftError> {
    let sp = base.cast::<SiftF1SrcC>();
    let mut ok = false;
    // SAFETY: calls `sift_rs_f1_src_vet` directly in Rust (zero C roundtrip).
    host_try(|eb| unsafe {
        crate::r3_f1_bm_ffi::f1_engine::misc_driver::sift_rs_f1_src_vet(
            base,
            c_int::from((*out).n),
            (*sp).unit.nrow,
            (*sp).vet_from,
            (*sp).ords.as_ptr(),
            (*out).mask,
            (*sp).mask.as_mut_ptr(),
            &mut ok,
            eb,
        )
    })?;
    unsafe { (*out).mask = (*sp).mask.as_ptr() };
    Ok(ok)
}

unsafe fn code_datum(
    batch_cx: *mut HostMemCtx,
    typid: u32,
    v: &SiftSrcVecC,
    r: u32,
    image: bool,
) -> Result<usize, SiftError> {
    // SAFETY: `v.data` holds `u32` codes and `v.dict` is valid.
    let code = unsafe { *(v.data as *const u32).add(r as usize) };
    // SAFETY: `v.dict` is valid.
    let dict = unsafe { &*v.dict };
    let mut buf: [c_char; SIFT_SRC_DICT_ENTRY] = [0; SIFT_SRC_DICT_ENTRY];
    // SAFETY: `dict` and `code` are valid.
    let (p, len) = unsafe { srcdict_lookup(dict, code, &mut buf)? };
    if image {
        let l = len as usize;
        // SAFETY: allocates in `batch_cx` and copies `l` bytes.
        let dst = unsafe { pg_alloc(batch_cx, l.max(1), 8, false)? } as *mut u8;
        if l > 0 {
            // SAFETY: `p` is valid for `l` bytes.
            unsafe { ptr::copy_nonoverlapping(p as *const u8, dst, l) };
        }
        return Ok(dst as usize);
    }
    let mut base_typid = 0u32;
    crate::guard::host_try(|eb| {
        // SAFETY: queries `getBaseType` via `SIFT_HOST_TRY`.
        unsafe { r3_a_get_base_type_try(typid, &mut base_typid, eb) }
    })?;
    if base_typid != NAMEOID {
        let mut out = 0usize;
        crate::guard::host_try(|eb| {
            // SAFETY: allocates PG text datum via `SIFT_HOST_TRY`.
            unsafe { r3_a_cstring_to_text_datum_try(p, len, &mut out, eb) }
        })?;
        return Ok(out);
    }
    // SAFETY: allocates `NameData` in `batch_cx`.
    let name = unsafe { pg_alloc(batch_cx, NAMEDATALEN, 8, true)? } as *mut u8;
    let copy_len = (len as usize).min(NAMEDATALEN - 1);
    if copy_len > 0 {
        // SAFETY: `p` is valid for `copy_len` bytes.
        unsafe { ptr::copy_nonoverlapping(p as *const u8, name, copy_len) };
    }
    Ok(name as usize)
}

unsafe fn datum_of(
    sp: *mut SiftF1SrcC,
    i: usize,
    l: &SiftSrcLeafC,
    v: &SiftSrcVecC,
    r: u32,
) -> Result<usize, SiftError> {
    // SAFETY: `sp` points to a valid `SiftF1Src` and `i < SIFT_AGG_MAX_COLS`.
    let (typid, is_table, batch_cx) =
        unsafe { ((*sp).r#in.col[i].typid, (*sp).r#in.is_table, (*sp).batch_cx) };
    if l.vtype == SCV_CODE {
        // SAFETY: `v` and `batch_cx` are valid.
        return unsafe { code_datum(batch_cx, typid, v, r, l.wide || l.arrhead) };
    }
    if typid == NUMERICOID {
        // SAFETY: `v.ovf` is null or covers `r`.
        let is_nan = !v.ovf.is_null() && unsafe { src_bit(v.ovf, r) };
        // SAFETY: `v.data` covers `r`.
        let val = if is_nan {
            0
        } else {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { src_int(v.data, l.vtype, r) }
        };
        let mut out = 0usize;
        crate::guard::host_try(|eb| {
            // SAFETY: constructs PG Numeric datum via `SIFT_HOST_TRY`.
            unsafe { r3_a_numeric_datum_try(l.scale, val, is_nan, &mut out, eb) }
        })?;
        return Ok(out);
    }
    match typid {
        BOOLOID => {
            // SAFETY: `v.data` covers `r`.
            Ok(usize::from(unsafe { src_int(v.data, l.vtype, r) } != 0))
        }
        INT2OID => {
            // SAFETY: `v.data` covers `r`.
            Ok(((unsafe { src_int(v.data, l.vtype, r) } as i16) as u16) as usize)
        }
        INT4OID | DATEOID => {
            // SAFETY: `v.data` covers `r`.
            Ok(((unsafe { src_int(v.data, l.vtype, r) } as i32) as u32) as usize)
        }
        FLOAT4OID => {
            // SAFETY: `v.ovf` and `v.data` cover `r`.
            let f = if is_table && !v.ovf.is_null() && unsafe { src_bit(v.ovf, r) } {
                f64::NAN
            } else {
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                unsafe { *(v.data as *const f64).add(r as usize) }
            };
            // SAFETY: pure conversion.
            Ok(unsafe { r3_a_f4_datum(f) })
        }
        FLOAT8OID => {
            // SAFETY: `v.ovf` and `v.data` cover `r`.
            let f = if is_table && !v.ovf.is_null() && unsafe { src_bit(v.ovf, r) } {
                f64::NAN
            } else {
                // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
                unsafe { *(v.data as *const f64).add(r as usize) }
            };
            // SAFETY: pure conversion.
            Ok(unsafe { r3_a_f8_datum(f) })
        }
        _ => {
            let mut tt: c_char = 0;
            crate::guard::host_try(|eb| {
                // SAFETY: queries `get_typtype` via `SIFT_HOST_TRY`.
                unsafe { r3_a_get_typtype_try(typid, &mut tt, eb) }
            })?;
            // SAFETY: `v.data` covers `r`.
            let iv = unsafe { src_int(v.data, l.vtype, r) };
            if tt == TYPTYPE_ENUM {
                Ok((iv as u32) as usize)
            } else {
                Ok(iv as usize)
            }
        }
    }
}

unsafe fn put_col(sp: *mut SiftF1SrcC, i: usize, r: u32, n: usize) -> Result<(), SiftError> {
    let s = sp.cast::<c_void>();
    // SAFETY: `sp` points to a valid `SiftF1Src` and `i < SIFT_AGG_MAX_COLS`.
    let (read_slot, l_ptr, col_type, jkind, is_table, indexoid) = unsafe {
        (
            (*sp).col_read[i] as usize,
            (*sp).col_leaf[i],
            (*sp).r#in.col[i].r#type,
            (*sp).jkind[i],
            (*sp).r#in.is_table,
            (*sp).r#in.indexoid,
        )
    };
    if jkind == SIFT_F1_JSON_NUM_MATCH {
        crate::guard::host_try(|eb| {
            // SAFETY: delegates num_match via `SIFT_HOST_TRY`.
            unsafe { r3_a_src_put_num_match_try(s, i as c_int, r, n as c_int, eb) }
        })?;
        return Ok(());
    }
    // SAFETY: `read_slot` indexes `sp->read_vec` and `l_ptr` is non-null.
    let v = unsafe { &*ptr::addr_of!((*sp).read_vec[read_slot]) };
    // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
    let l = unsafe { &*l_ptr };
    let is_datum = (col_type as u32) == SVEC_DATUM;
    // SAFETY: `v.ovf` is null or covers `r`.
    let ovf = !v.ovf.is_null() && unsafe { src_bit(v.ovf, r) };
    let keyed = ovf && jkind != 0;
    let float_nan = ovf && is_table && (l.typid == FLOAT4OID || l.typid == FLOAT8OID);
    let unheld = (keyed && jkind == SIFT_F1_JSON_VALUE) || float_nan;
    let nan = ovf && !keyed && !is_datum && !float_nan;
    // SAFETY: `v.isnull` is null or covers `r`.
    let valid = (v.isnull.is_null() || unsafe { *v.isnull.add(r as usize) } == 0 || float_nan)
        && !keyed
        && !nan;

    if nan && !(l.typid == NUMERICOID && l.kind == SCL_SCALAR) {
        let mut attname: *mut c_char = ptr::null_mut();
        crate::guard::host_try(|eb| {
            // SAFETY: queries `get_attname` via `SIFT_HOST_TRY`.
            unsafe { r3_a_get_attname_try(indexoid, l.attno as i16, &mut attname, eb) }
        })?;
        // SAFETY: `attname` is NUL-terminated.
        let nm = unsafe { CStr::from_ptr(attname).to_string_lossy() };
        return Err(unsupported_err(
            format!("column \"{nm}\" holds a value the stored form cannot hold"),
            "Run the statement with sift.enable_agg = off.",
        ));
    }
    if valid && jkind == SIFT_F1_JSON_VALUE && l.vtype == SCV_F64 && (col_type as u32) == SVEC_I64 {
        // SAFETY: `v.data` holds `f64` entries.
        let fv = unsafe { *(v.data as *const f64).add(r as usize) };
        crate::guard::host_try(|eb| {
            // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
            unsafe { r3_a_src_put_f8_int_try(s, i as c_int, n as c_int, fv, eb) }
        })?;
        return Ok(());
    }
    let w = n >> 6;
    let bit = 1u64 << (n & 63);
    if unheld {
        // SAFETY: `sp->unheld[i]` and `sp->has_unheld[i]` are valid.
        unsafe {
            *(*sp).unheld[i].add(w) |= bit;
            (*sp).has_unheld[i] = true;
        }
    }
    // SAFETY: updates `valid[i]`, `nan[i]`, `has_nan[i]`, and `data[i]`.
    unsafe {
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
                    crate::r3_f1_ws_ffi::store_ops_elem::f1_strview_impl(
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
                *(dp as *mut usize).add(n) = if valid { datum_of(sp, i, l, v, r)? } else { 0 };
            }
        }
    }
    Ok(())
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

unsafe fn batch_start(sp: *mut SiftF1SrcC) {
    // SAFETY: `sp` points to a valid `SiftF1Src`.
    unsafe {
        let (batch_cx, ncols, nmasks) = (
            (*sp).batch_cx,
            (*sp).r#in.ncols as usize,
            (*sp).r#in.nmasks as usize,
        );
        sift_r3_mcxt_reset(batch_cx);
        (*sp).has_raises = false;
        for i in 0..ncols {
            ptr::write_bytes((*sp).valid[i], 0, SIFT_VEC_WORDS);
            ptr::write_bytes((*sp).nan[i], 0, SIFT_VEC_WORDS);
            (*sp).has_nan[i] = false;
            (*sp).has_unheld[i] = false;
            let mp = (*sp).col_mem[i];
            if !mp.is_null() {
                sift_f1_member_batch(mp);
            }
            let up = (*sp).unheld[i];
            if !up.is_null() {
                ptr::write_bytes(up, 0, SIFT_VEC_WORDS);
            }
            let rp = (*sp).raises[i];
            if !rp.is_null() {
                ptr::write_bytes(rp, 0, SIFT_VEC_WORDS);
            }
        }
        for m in 0..nmasks {
            ptr::write_bytes((*sp).mbits[m], 0, SIFT_VEC_WORDS);
            ptr::write_bytes((*sp).mvalid[m], 0, SIFT_VEC_WORDS);
        }
    }
}

unsafe fn batch_fill(sp: *mut SiftF1SrcC) -> Result<usize, SiftError> {
    let s = sp.cast::<c_void>();
    // SAFETY: resets batch buffers.
    unsafe { batch_start(sp) };
    // SAFETY: sets `vet_from = -1` and reads loop invariants.
    let (rd, src, batch_cx, ncols, nmasks, nelem, score_col, unit_ptr, ords, tids, has_raises) = unsafe {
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
        // SAFETY: reads `sp->in_unit`.
        let mut in_unit = unsafe { (*sp).in_unit };
        if !in_unit {
            // SAFETY: fetches next unit.
            in_unit = unsafe { unit_next(sp)? };
            // SAFETY: writes `sp->in_unit`.
            unsafe { (*sp).in_unit = in_unit };
            if !in_unit {
                break;
            }
        }
        let cap = SIFT_VEC_LEN - n;
        // SAFETY: extracts up to `cap` ordinals into `sp->ords`.
        let k = unsafe { unit_take(sp, cap) };
        crate::guard::host_try(|eb| {
            // SAFETY: reads TIDs for the `k` ordinals.
            unsafe { r3_a_rd_tids_try(rd, src, unit_ptr, ords, k as c_int, tids, eb) }
        })?;
        for j in 0..k {
            // SAFETY: `ords[j]` is valid.
            let ord = unsafe { (*sp).ords[j] };
            let dst_n = n + j;
            for i in 0..ncols {
                // SAFETY: reads per-column descriptors.
                let (mp, jk, lp) = unsafe { ((*sp).col_mem[i], (*sp).jkind[i], (*sp).col_leaf[i]) };
                if !mp.is_null() {
                    // SAFETY: fills member value into batch slot `dst_n`.
                    unsafe {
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
                    }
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
                    // SAFETY: writes JSON type StrView directly into batch slot `dst_n`.
                    unsafe {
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
                    // SAFETY: writes JSON key presence directly into batch slot `dst_n`.
                    unsafe {
                        *(*sp).valid[i].add(dst_n >> 6) |= 1u64 << (dst_n & 63);
                        *(*sp).data[i].cast::<i64>().add(dst_n) =
                            i64::from(*(*sp).jtag[i].add(ord as usize));
                    }
                } else if (i as c_int) != score_col && !lp.is_null() {
                    // SAFETY: puts leaf value into batch slot `dst_n`.
                    unsafe { put_col(sp, i, ord, dst_n)? };
                }
            }
            for m in 0..nmasks {
                // SAFETY: puts mask value into `mbits[m]` / `mvalid[m]`.
                unsafe {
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
            // SAFETY: packs `ItemPointerData` into `tag[dst_n]`.
            unsafe {
                let tid = (*sp).tids[j];
                let blk = (u64::from(tid.bi_hi) << 16) | u64::from(tid.bi_lo);
                (*sp).tag[dst_n] = (blk << 16) | u64::from(tid.ip_posid);
            }
        }
        n += k;
        // SAFETY: updates `in_unit` and checks `vet_unit`.
        let vet_unit = unsafe {
            (*sp).in_unit = k == cap;
            (*sp).vet_unit
        };
        if k > 0 && vet_unit {
            // SAFETY: records `vet_from`.
            unsafe { (*sp).vet_from = (n - k) as c_int };
            break;
        }
        if n > 0 && nelem > 0 {
            break;
        }
    }
    for i in 0..ncols {
        // SAFETY: initializes `s->vec[i]`.
        unsafe { r3_a_agg_in_vec_fill(s, i as c_int, n as u16) };
    }
    Ok(n)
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
    ffi_guard!(err, {
        let sp = base as *mut SiftF1SrcC;
        // SAFETY: `sp` points to a valid `SiftF1Src`.
        let (ndocs, quals, bridge, tid_range, vec_ptr, masks_ptr, mask_ptr, tag_ptr) = unsafe {
            (
                (*sp).ndocs,
                (*sp).quals as *const c_void,
                (*sp).bridge,
                (*sp).tid_range,
                ptr::addr_of!((*sp).vec).cast::<c_void>(),
                ptr::addr_of!((*sp).masks).cast(),
                ptr::addr_of!((*sp).mask).cast::<u64>(),
                ptr::addr_of!((*sp).tag).cast::<u64>(),
            )
        };

        loop {
            // SAFETY: fills next batch from units.
            let n = unsafe { batch_fill(sp)? };
            if n == 0 {
                // SAFETY: `got_out` is valid.
                unsafe { *got_out = false };
                return Ok(());
            }
            let docs_before_quals = ndocs > 0 && !quals.is_null();
            // SAFETY: writes `out`.
            unsafe {
                *out = SiftAggBatchC {
                    n: n as u16,
                    col: vec_ptr,
                    masks: masks_ptr,
                    mask: ptr::null(),
                    tag: tag_ptr,
                    pad_40: 0,
                };
            }
            if !bridge.is_null() {
                let mut kept: c_int = 0;
                // SAFETY: calls `sift_rs_f1_src_bridge_narrow` directly in Rust.
                host_try(|eb| unsafe {
                    let sc = (*sp).score_col;
                    let (sdst, sval) = if sc >= 0 {
                        (
                            (*sp).data[sc as usize].cast::<f64>(),
                            (*sp).valid[sc as usize],
                        )
                    } else {
                        (ptr::null_mut(), ptr::null_mut())
                    };
                    crate::r3_f1_bm_ffi::f1_engine::misc_driver::sift_rs_f1_src_bridge_narrow(
                        base,
                        c_int::from((*out).n),
                        (*out).tag,
                        sc,
                        (*sp).score.as_ptr(),
                        sdst,
                        sval,
                        &mut kept,
                        eb,
                    )
                })?;
                if kept <= 0 {
                    continue;
                }
                unsafe { (*out).mask = (*sp).kept.as_ptr() };
            }
            // SAFETY: reads `sp->vet_from`.
            let vet_from = unsafe { (*sp).vet_from };
            if docs_before_quals {
                // SAFETY: vets batch when `vet_from >= 0`.
                if vet_from >= 0 && !unsafe { src_vet_batch(base, out)? } {
                    continue;
                }
                crate::guard::host_try(|eb| {
                    // SAFETY: fills jsonb docs via `SIFT_HOST_TRY`.
                    unsafe { r3_a_src_fill_docs_try(base, out, eb) }
                })?;
            }
            if !quals.is_null() {
                let mut kept: c_int = 0;
                crate::guard::host_try(|eb| {
                    // SAFETY: covers & evaluates vexpr quals via `SIFT_HOST_TRY`.
                    unsafe { r3_a_vexpr_filter_try(base, out, &mut kept, eb) }
                })?;
                if kept == 0 {
                    continue;
                }
                // SAFETY: sets `out->mask`.
                unsafe { (*out).mask = mask_ptr };
            }
            if tid_range {
                let mut ok = false;
                crate::guard::host_try(|eb| {
                    // SAFETY: narrows batch by TID range via `SIFT_HOST_TRY`.
                    unsafe { r3_a_src_tid_narrow_try(base, out, &mut ok, eb) }
                })?;
                if !ok {
                    continue;
                }
            }
            // SAFETY: vets batch when `vet_from >= 0`.
            if !docs_before_quals && vet_from >= 0 && !unsafe { src_vet_batch(base, out)? } {
                continue;
            }
            host_try(|eb| unsafe {
                crate::r3_f1_bm_ffi::f1_engine::misc_driver::sift_rs_f1_src_fill_heap(
                    base,
                    out.cast(),
                    !docs_before_quals,
                    eb,
                )
            })?;
            // SAFETY: fills shredded array elements.
            unsafe { f1_src_fill_elems_impl(base, &*out)? };
            // SAFETY: `got_out` is valid.
            unsafe { *got_out = true };
            return Ok(());
        }
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn sift_rs_f1_src_fetch(
    base: *mut c_void,
    tag: u64,
    attnos: *const i16,
    n: c_int,
    values: *mut usize,
    isnull: *mut bool,
    out: *mut bool,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
        // SAFETY: fetches row and extracts requested attributes via `SIFT_HOST_TRY`.
        // SAFETY: C-ABI pointer/struct invariants upheld by caller and host bridge.
        host_try(|eb| unsafe {
            r3_a_src_fetch_row_try(base, tag, attnos, n, values, isnull, out, eb)
        })
    })
}

/// C-ABI FFI entrypoint.
///
/// # Safety
/// Caller must pass valid C-ABI pointers per the corresponding header contract.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_rs_f1_granules(
    base: *mut c_void,
    out: *mut SiftAggGranCountsC,
    err: *mut SiftErrBuf,
) -> SiftStatus {
    ffi_guard!(err, {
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
        crate::guard::host_try(|eb| {
            // SAFETY: calls `rd->pruned` via `SIFT_HOST_TRY`.
            unsafe { r3_a_rd_pruned_try(rd, src, out, eb) }
        })?;
        Ok(())
    })
}
