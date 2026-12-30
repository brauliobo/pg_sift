use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{CSiftBytes, CSiftStrView};
use crate::c::sift_host_free;
use crate::distinct::key;
use crate::distinct::key::sift_dkey_reset;
use crate::filter::eval::{CSiftInSet, CSiftPredValue};
use crate::host::{
    sift_col_decimal_to_w128, vx_ext_arith_f32, vx_ext_arith_i16, vx_ext_load_str_col,
    vx_ext_load_str_const,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::eval::{
    CSiftVexprCtx, CSiftVexprIn, CSiftVexprOut, VX_ACT_CALENDAR, VX_ACT_DONE, VX_ACT_EXT_ARITH_F32,
    VX_ACT_EXT_ARITH_I16, VX_ACT_EXT_LOAD_STR_COL, VX_ACT_EXT_LOAD_STR_CONST, VX_ACT_RAISE_FAIL,
    VX_ACT_REFUSE_NAN, begin, new_context, sift_rs_vexpr_cmp_finish, sift_rs_vexpr_ctx_free_mem,
    sift_rs_vexpr_finish_out, sift_rs_vexpr_step,
};
use crate::vexpr::types::{CSiftVexprProg, VEXPR_DATE_TRUNC, VEXPR_FLAG_CONST_B};
use crate::views::{VecView, VecViewMut};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SVEC_I32;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    NUMERICOID, OIDOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_f1_col::wide_codec::SIFT_W128_OK;
use sift_host::SiftError;
use sift_ht::hash::canon_f64_bits;
use sift_vec::{VEC_LEN, VEC_WORDS};
sift_pg_base::pg_extern! {
    fn sift_distinct_varlena(d: u64, trim: bool, data: *mut *mut core::ffi::c_char, copy: *mut *mut c_void) -> u32;
    fn sift_distinct_wire(d: u64, data: *mut *mut core::ffi::c_char, len: *mut u32) -> *mut c_void;
    fn sift_distinct_decimal(d: u64, text: *mut *mut c_char) -> c_int;
    fn sift_vector_arithmetic(req: *mut VexprExtReq);
    fn sift_vector_cast(req: *mut VexprExtReq);
    fn sift_vector_numeric(req: *mut VexprExtReq);
    fn sift_vector_string(req: *mut VexprExtReq);
    fn sift_vector_run(req: *mut VexprExtReq);
}
use crate::common::{ERRCODE_DATETIME_RANGE, ERRCODE_DIV_ZERO, ERRCODE_SUBSTRING, pg_run_void};
use crate::pipe::pg_exec::{vcal_date_to_ts_impl, vcal_date_trunc_impl, vcal_extract_impl};
pub unsafe fn sift_dkey_null_res(k: *mut CSiftBytes) -> Result<(), SiftError> {
    // SAFETY: caller passes a valid initialized `CSiftBytes`.
    unsafe { key::append(&mut *k, &[0]) }
}
pub unsafe extern "C" fn sift_dkey_null(k: *mut CSiftBytes) {
    pg_run_void(|| unsafe { sift_dkey_null_res(k) });
}
pub unsafe fn sift_dkey_i64(k: *mut CSiftBytes, v: i64) {
    unsafe { pg_run_void(|| key::integer(&mut *k, v)) };
}
pub extern "C" fn sift_distinct_numeric_wire(d: u64) -> *mut c_void {
    let mut out = ptr::null_mut();
    pg_run_void(|| {
        let (mut data, mut len) = (ptr::null_mut(), 0);
        out = unsafe { c_try(|| sift_distinct_wire(d, &mut data, &mut len))? };
        Ok(())
    });
    out
}
unsafe fn dkey_varlena_inner(
    k: *mut CSiftBytes,
    d: u64,
    trim_blanks: bool,
) -> Result<(), SiftError> {
    let mut data = ptr::null_mut();
    let mut copy = ptr::null_mut();
    let len = unsafe { c_try(|| sift_distinct_varlena(d, trim_blanks, &mut data, &mut copy))? };
    let res = unsafe { key::bytes(&mut *k, data.cast(), len) };
    if !copy.is_null() {
        unsafe { sift_host_free(copy) };
    }
    res
}
unsafe fn dkey_datum_inner(k: *mut CSiftBytes, typid: u32, d: u64) -> Result<(), SiftError> {
    unsafe {
        if typid == UUIDOID {
            return key::fixed16(&mut *k, &*(d as *const [u8; 16]));
        }
        if typid == BYTEAOID {
            return dkey_varlena_inner(k, d, false);
        }
        if typid != NUMERICOID {
            return Err(SiftError::invariant(format!(
                "count distinct: a key from a datum of type {typid}"
            )));
        }
        let (mut data, mut len) = (ptr::null_mut(), 0);
        let wire = c_try(|| sift_distinct_wire(d, &mut data, &mut len))?;
        let res = key::bytes(&mut *k, data.cast(), len);
        sift_host_free(wire);
        res
    }
}
pub unsafe fn sift_dkey_vec(k: *mut CSiftBytes, v: *const CSiftVec, row: u32, slab: *const c_char) {
    pg_run_void(|| unsafe {
        if key::vector(&mut *k, &*v, row, slab)? {
            let r = row as usize;
            let d = VecView::with_len(&*v, r + 1).u64s()[r];
            dkey_datum_inner(k, (*v).typid, d)?;
        }
        Ok(())
    });
}
pub unsafe fn sift_distinct_row_key_res(
    k: *mut CSiftBytes,
    ncols: c_int,
    typids: *const u32,
    values: *const u64,
    nulls: *const bool,
) -> Result<(), SiftError> {
    // SAFETY: caller passes valid `k` and arrays of length `ncols`.
    unsafe {
        sift_dkey_reset(&mut *k);
        let n = ncols.max(0) as usize;
        let nulls_s = crate::guard::opt_slice(nulls, n);
        let vals_s = crate::guard::opt_slice(values, n);
        let tids_s = crate::guard::opt_slice(typids, n);
        for c in 0..n {
            if nulls_s[c] {
                key::append(&mut *k, &[0])?;
                continue;
            }
            let d = vals_s[c];
            let ty = tids_s[c];
            match ty {
                BOOLOID => key::integer(&mut *k, i64::from(d != 0))?,
                INT2OID => key::integer(&mut *k, i64::from(d as i16))?,
                INT4OID | DATEOID => key::integer(&mut *k, i64::from(d as i32))?,
                OIDOID => key::integer(&mut *k, i64::from(d as u32))?,
                INT8OID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    key::integer(&mut *k, d as i64)?
                }
                FLOAT4OID => key::integer(
                    &mut *k,
                    canon_f64_bits(crate::host::sift_f4_datum_wide(d as usize)) as i64,
                )?,
                FLOAT8OID => key::integer(&mut *k, canon_f64_bits(f64::from_bits(d)) as i64)?,
                TEXTOID | VARCHAROID | BYTEAOID => dkey_varlena_inner(k, d, false)?,
                BPCHAROID => dkey_varlena_inner(k, d, true)?,
                UUIDOID => key::bytes(&mut *k, (d as *const u8).cast(), 16)?,
                NUMERICOID => dkey_datum_inner(k, NUMERICOID, d)?,
                _ => {
                    return Err(SiftError::unsupported(
                        format!("count distinct: no exact key for type {ty}"),
                        "Plan the query without Sift Aggregate (SET sift.enable_agg = off).",
                    ));
                }
            }
        }
        Ok(())
    }
}
pub unsafe extern "C" fn sift_distinct_row_key(
    k: *mut CSiftBytes,
    ncols: c_int,
    typids: *const u32,
    values: *const u64,
    nulls: *const bool,
) {
    pg_run_void(|| unsafe { sift_distinct_row_key_res(k, ncols, typids, values, nulls) });
}
use sift_pg_base::abi::consts::SPK_INT;
pub unsafe extern "C" fn sift_in_set_add_numeric(set: *mut CSiftInSet, num: u64, scale: c_int) {
    pg_run_void(|| unsafe {
        let s = &mut *set;
        let mut text = ptr::null_mut();
        let kind = c_try(|| sift_distinct_decimal(num, &mut text))?;
        match kind {
            1 => s.has_nan = true,
            2 | 3 => {
                let neg = kind == 3;
                let slot = s.values.add(s.n as usize);
                s.n += 1;
                if s.kind == SPK_INT {
                    *slot = CSiftPredValue {
                        i: if neg { i64::MIN } else { i64::MAX },
                    };
                } else {
                    let w = if neg { i128::MIN } else { i128::MAX };
                    *slot = CSiftPredValue {
                        wide_raw: [w as u64, (w >> 64) as u64],
                    };
                }
            }
            _ => {
                let mut raw_w128 = crate::shared::table_col_ktab::SiftW128C { lo: 0, hi: 0 };
                let st = sift_col_decimal_to_w128(text, scale, &mut raw_w128);
                sift_host_free(text);
                let value = i128::from(raw_w128.lo) | (i128::from(raw_w128.hi) << 64);
                let ok = st == SIFT_W128_OK
                    && if s.kind == SPK_INT {
                        value > i128::from(i64::MIN) && value < i128::from(i64::MAX)
                    } else {
                        value > i128::MIN && value < i128::MAX
                    };
                if ok {
                    let slot = s.values.add(s.n as usize);
                    s.n += 1;
                    if s.kind == SPK_INT {
                        *slot = CSiftPredValue { i: value as i64 };
                    } else {
                        *slot = CSiftPredValue {
                            wide_raw: [value as u64, (value >> 64) as u64],
                        };
                    }
                }
            }
        }
        Ok(())
    });
}
const E_TSRANGE: u8 = 7;
const E_DATERANGE: u8 = 8;
#[repr(C)]
struct VexprExtReq {
    cxt: *mut sift_abi::HostMemCtx,
    batch_cxt: *mut *mut HostMemCtx,
    d: *mut c_void,
    valid: *mut u64,
    src_a: *const c_void,
    src_b: *const c_void,
    reg_a: *const c_void,
    reg_b: *const c_void,
    regs: *mut c_void,
    own: *mut bool,
    valid_all: *mut c_void,
    bufs: *mut u8,
    scratch: *mut u8,
    reg_bytes: usize,
    op: *const sift_abi::PgNode,
    act_v: *const u64,
    dst_v: *mut u64,
    dst_k: *mut u64,
    chk: *const u64,
    fail: *mut c_void,
    act: u32,
    n: u16,
}
fn sqlstate_err(sqlstate: u32, msg: &str) -> SiftError {
    SiftError::new(sift_host::SiftErrorKind::HostSqlState {
        sqlstate,
        msg: msg.into(),
        detail: String::new(),
        hint: String::new(),
    })
}
fn vexpr_fail_to_err(fail: &crate::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    match fail.kind {
        0 => Err(SiftError::range("smallint out of range")),
        1 => Err(SiftError::range("integer out of range")),
        2 => Err(SiftError::range("bigint out of range")),
        3 => Err(sqlstate_err(ERRCODE_DIV_ZERO, "division by zero")),
        7 => Err(sqlstate_err(
            ERRCODE_DATETIME_RANGE,
            "timestamp out of range",
        )),
        8 => Err(sqlstate_err(
            ERRCODE_DATETIME_RANGE,
            "date out of range for timestamp",
        )),
        9 => Err(sqlstate_err(
            ERRCODE_SUBSTRING,
            "negative substring length not allowed",
        )),
        _ => crate::pipe::callbacks::vexpr_raise_special(fail),
    }
}
pub unsafe extern "C" fn sift_vexpr_ctx_new(cxt: *mut HostMemCtx) -> *mut CSiftVexprCtx {
    crate::common::pg_run(ptr::null_mut(), || unsafe { new_context(cxt) })
}
pub unsafe extern "C" fn sift_vexpr_ctx_free(c: *mut CSiftVexprCtx) {
    pg_run_void(|| unsafe {
        if !(*c).batch_cxt.is_null() {
            sift_pg_base::pg::mcxt::host_mcxt_delete((*c).batch_cxt)?;
        }
        sift_rs_vexpr_ctx_free_mem(c);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_vexpr_eval(
    c: *mut CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    in_data: *const CSiftVexprIn,
    active: *const u64,
    n: u16,
    out: *mut CSiftVexprOut,
) {
    pg_run_void(|| unsafe {
        if !(*c).batch_cxt.is_null() {
            sift_pg_base::pg::mcxt::host_mcxt_reset((*c).batch_cxt)?;
        }
        let mut run = begin(&mut *c, &*prog, active, n)?;
        loop {
            let act = sift_rs_vexpr_step(c, &*prog, &*in_data, &mut run);
            if act == VX_ACT_DONE {
                break;
            }
            if act == VX_ACT_RAISE_FAIL {
                return vexpr_fail_to_err(&run.fail);
            }
            if act == VX_ACT_REFUSE_NAN {
                return Err(SiftError::unsupported(
                    "a numeric NaN cannot be computed by the vectorized expressions",
                    "Run the statement with sift.enable_agg = off.",
                ));
            }
            let op = &(*prog).ops[usize::from(run.pc) - 1];
            let d = &mut (*c).regs[usize::from((*op).dst)];
            match act {
                VX_ACT_EXT_ARITH_I16 => {
                    vx_ext_arith_i16(
                        d.data.cast::<i32>(),
                        run.src_a.data.cast::<i32>(),
                        run.src_b.data.cast::<i32>(),
                        (*op).imm.imm_i64 as i32,
                        ((*op).flags & VEXPR_FLAG_CONST_B) != 0,
                        u32::from((*op).op),
                        run.chk.as_ptr(),
                        n,
                        &mut run.fail,
                    );
                }
                VX_ACT_EXT_ARITH_F32 => {
                    vx_ext_arith_f32(
                        d.data.cast::<f64>(),
                        run.src_a.data.cast::<f64>(),
                        run.src_b.data.cast::<f64>(),
                        (*op).imm.imm_f64,
                        ((*op).flags & VEXPR_FLAG_CONST_B) != 0,
                        u32::from((*op).op),
                        run.chk.as_ptr(),
                        n,
                        &mut run.fail,
                    );
                }
                VX_ACT_EXT_LOAD_STR_COL => vx_ext_load_str_col(d, &run.src_a, n),
                VX_ACT_EXT_LOAD_STR_CONST => {
                    vx_ext_load_str_const(d, (*op).imm.ext.cast::<CSiftStrView>(), n)
                }
                VX_ACT_CALENDAR => {
                    let trunc = (*op).op == VEXPR_DATE_TRUNC;
                    let is_date = u32::from((*op).r#type) == SVEC_I32;
                    let zone = (*op)
                        .zone
                        .cast::<crate::shared::sys::root_zoneoff::ZoneOff>();
                    if trunc {
                        let mut ts = [0i64; VEC_LEN];
                        let src = if is_date {
                            let row = vcal_date_to_ts_impl(
                                ts.as_mut_ptr(),
                                run.cal_src.cast::<i32>(),
                                n,
                                zone,
                                run.chk.as_ptr(),
                            );
                            if row >= 0 && row < run.fail.row {
                                run.fail.row = row;
                                run.fail.kind = E_DATERANGE;
                            }
                            ts.as_ptr()
                        } else {
                            run.cal_src.cast::<i64>()
                        };
                        let row = vcal_date_trunc_impl(
                            d.data.cast::<i64>(),
                            src,
                            n,
                            c_int::from((*op).aux),
                            zone,
                            run.chk.as_ptr(),
                        );
                        if row >= 0 && row < run.fail.row {
                            run.fail.row = row;
                            run.fail.kind = E_TSRANGE;
                        }
                    } else {
                        let mut special = [0u64; VEC_WORDS];
                        vcal_extract_impl(
                            d.data.cast(),
                            run.cal_src,
                            is_date,
                            n,
                            c_int::from((*op).aux),
                            zone,
                            run.chk.as_ptr(),
                            special.as_mut_ptr(),
                        );
                        if let Some(dv) = VecViewMut::with_len(d, usize::from(n)).valid_mut() {
                            for (dst_w, &sp_w) in dv.iter_mut().zip(&special).take(run.nw) {
                                *dst_w &= !sp_w;
                            }
                        }
                    }
                }
                _ => {
                    let b_reg = if ((*op).flags & VEXPR_FLAG_CONST_B) != 0 {
                        usize::from((*op).a)
                    } else {
                        usize::from((*op).b)
                    };
                    let mut req = VexprExtReq {
                        cxt: (*c).cxt.cast(),
                        batch_cxt: (&raw mut (*c).batch_cxt as *mut *mut c_void).cast(),
                        d: (&raw mut (*c).regs[usize::from((*op).dst)]).cast(),
                        valid: (*c).valid[usize::from((*op).dst)].as_mut_ptr(),
                        src_a: (&raw const run.src_a).cast(),
                        src_b: (&raw const run.src_b).cast(),
                        reg_a: (&raw const (*c).regs[usize::from((*op).a)]).cast(),
                        reg_b: (&raw const (*c).regs[b_reg]).cast(),
                        regs: (*c).regs.as_mut_ptr().cast(),
                        own: (*c).own.as_mut_ptr(),
                        valid_all: (*c).valid.as_mut_ptr().cast(),
                        bufs: (*c).bufs,
                        scratch: (*c).scratch,
                        reg_bytes: (*c).reg_bytes,
                        op: ((op as *const crate::vexpr::types::CSiftVecOp).cast::<u8>()).cast(),
                        act_v: (*c).m[usize::from((*op).act)].v.as_ptr(),
                        dst_v: (*c).m[usize::from((*op).dst)].v.as_mut_ptr(),
                        dst_k: (*c).m[usize::from((*op).dst)].k.as_mut_ptr(),
                        chk: run.chk.as_ptr(),
                        fail: (&raw mut run.fail).cast(),
                        act,
                        n,
                    };
                    c_try(|| match act {
                        5 => sift_vector_arithmetic(&mut req),
                        6 => sift_vector_cast(&mut req),
                        7 => sift_vector_numeric(&mut req),
                        8 => sift_vector_string(&mut req),
                        _ => sift_vector_run(&mut req),
                    })?;
                    if act == 7 || act == 8 {
                        sift_rs_vexpr_cmp_finish(&mut *c, &*op, &run);
                    }
                }
            }
        }
        sift_rs_vexpr_finish_out(&*c, &*prog, out);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_vexpr_filter(
    c: *mut CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    in_data: *const CSiftVexprIn,
    active: *mut u64,
    n: u16,
) -> u16 {
    let mut out = CSiftVexprOut {
        is_bool: false,
        vec: ptr::null(),
        true_bits: ptr::null(),
        known_bits: ptr::null(),
    };
    unsafe {
        sift_vexpr_eval(c, prog, in_data, active.cast_const(), n, &mut out);
        let nw = usize::from(n).div_ceil(64);
        let act = crate::guard::opt_slice_mut(active, nw);
        let tbits = crate::guard::opt_slice(out.true_bits, nw);
        let mut left = 0u32;
        for (a_w, &t_w) in act.iter_mut().zip(tbits) {
            let word = *a_w & t_w;
            *a_w = word;
            left += word.count_ones();
        }
        left as u16
    }
}
