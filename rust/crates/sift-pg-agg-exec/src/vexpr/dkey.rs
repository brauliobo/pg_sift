use crate::abi::pg_leaves::c_try;
use crate::abi::vec::{CSiftBytes, CSiftStrView};
use crate::c::sift_host_free;
use crate::distinct::key;
use crate::distinct::key::sift_dkey_reset;
use crate::filter::eval::{CSiftInSet, CSiftPredValue};
use crate::host::{
    sift_col_decimal_to_w128, vx_ext_arith_f32, vx_ext_arith_i16, vx_ext_load_str_col, vx_ext_load_str_const,
};
use crate::shared::exec_abi_vec::CSiftVec;
use crate::vexpr::eval::{
    CSiftVexprCtx, CSiftVexprIn, CSiftVexprOut, VX_ACT_CALENDAR, VX_ACT_DONE, VX_ACT_EXT_ARITH_F32,
    VX_ACT_EXT_ARITH_I16, VX_ACT_EXT_LOAD_STR_COL, VX_ACT_EXT_LOAD_STR_CONST, VX_ACT_RAISE_FAIL, VX_ACT_REFUSE_NAN,
    VexprExtReq, VexprInput, new_context, sift_rs_vexpr_ctx_free_mem,
};
use crate::vexpr::types::{CSiftVexprProg, VEXPR_DATE_TRUNC, VEXPR_FLAG_CONST_B};
use crate::views::{VecView, VecViewMut};
use core::ffi::{c_char, c_int, c_void};
use core::ptr;
use sift_abi::HostMemCtx;
use sift_abi::agg::SVEC_I32;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID, NUMERICOID, OIDOID,
    TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_f1_col::wide_codec::SIFT_W128_OK;
use sift_host::SiftError;
use sift_ht::hash::canon_f64_bits;
use sift_pg_base::pg::{McxtOps, McxtRef};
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
use crate::pipe::pg_exec::{CalExtractSrc, vcal_date_to_ts_impl, vcal_date_trunc_impl, vcal_extract_impl};
pub unsafe fn sift_dkey_null_res(k: &mut CSiftBytes) -> Result<(), SiftError> {
    // SAFETY: caller passes a valid initialized `CSiftBytes`.
    unsafe { key::append(k, &[0]) }
}
pub(crate) unsafe fn sift_dkey_i64(k: &mut CSiftBytes, v: i64) {
    pg_run_void(|| key::integer(k, v));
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
unsafe fn dkey_varlena_inner(k: &mut CSiftBytes, d: u64, trim_blanks: bool) -> Result<(), SiftError> {
    let mut data = ptr::null_mut();
    let mut copy = ptr::null_mut();
    // SAFETY: `d` is a PostgreSQL varlena datum; `copy` is freed if allocated.
    unsafe {
        let len = c_try(|| sift_distinct_varlena(d, trim_blanks, &mut data, &mut copy))?;
        let res = key::bytes(k, data.cast(), len);
        if !copy.is_null() {
            sift_host_free(copy);
        }
        res
    }
}
unsafe fn dkey_datum_inner(k: &mut CSiftBytes, typid: u32, d: u64) -> Result<(), SiftError> {
    // SAFETY: `d` is a valid PostgreSQL datum of type `typid`.
    unsafe {
        match typid {
            BOOLOID => key::integer(k, i64::from(d != 0)),
            INT2OID => key::integer(k, i64::from(d as i16)),
            INT4OID | DATEOID => key::integer(k, i64::from(d as i32)),
            OIDOID => key::integer(k, i64::from(d as u32)),
            INT8OID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => key::integer(k, d as i64),
            FLOAT4OID => key::integer(k, canon_f64_bits(crate::host::sift_f4_datum_wide(d as usize)) as i64),
            FLOAT8OID => key::integer(k, canon_f64_bits(f64::from_bits(d)) as i64),
            TEXTOID | VARCHAROID | BYTEAOID => dkey_varlena_inner(k, d, false),
            BPCHAROID => dkey_varlena_inner(k, d, true),
            UUIDOID => key::fixed16(k, &*(d as *const [u8; 16])),
            NUMERICOID => {
                let (mut data, mut len) = (ptr::null_mut(), 0);
                let wire = c_try(|| sift_distinct_wire(d, &mut data, &mut len))?;
                let res = key::bytes(k, data.cast(), len);
                sift_host_free(wire);
                res
            }
            _ => Err(SiftError::unsupported(
                format!("count distinct: no exact key for type {typid}"),
                "Plan the query without Sift Aggregate (SET sift.enable_agg = off).",
            )),
        }
    }
}
pub(crate) unsafe fn sift_dkey_vec(k: &mut CSiftBytes, v: &CSiftVec, row: u16) -> Result<(), SiftError> {
    unsafe {
        if key::vector(k, v, u32::from(row), ptr::null())? {
            let r = usize::from(row);
            dkey_datum_inner(k, v.typid, VecView::with_len(v, r + 1).u64s()[r])?;
        }
        Ok(())
    }
}
pub unsafe fn sift_distinct_row_key_res(
    k: &mut CSiftBytes,
    typids: &[u32],
    values: &[u64],
    nulls: &[bool],
) -> Result<(), SiftError> {
    sift_dkey_reset(k);
    for (c, &typid) in typids.iter().enumerate() {
        if nulls[c] {
            unsafe { sift_dkey_null_res(k)? };
        } else {
            unsafe { dkey_datum_inner(k, typid, values[c])? };
        }
    }
    Ok(())
}
use sift_pg_base::abi::consts::SPK_INT;
pub unsafe extern "C" fn sift_in_set_add_numeric(set: Option<&mut CSiftInSet>, num: u64, scale: c_int) {
    let Some(s) = set else { return };
    pg_run_void(|| unsafe {
        let mut push_val = |value: i128| {
            let slot = &mut *s.values.add(s.n as usize);
            s.n += 1;
            *slot = if s.kind == SPK_INT {
                CSiftPredValue { i: value as i64 }
            } else {
                CSiftPredValue { wide_raw: [value as u64, (value >> 64) as u64] }
            };
        };
        let mut text = ptr::null_mut();
        let kind = c_try(|| sift_distinct_decimal(num, &mut text))?;
        match kind {
            1 => s.has_nan = true,
            2 | 3 => {
                let neg = kind == 3;
                let v = if s.kind == SPK_INT {
                    i128::from(if neg { i64::MIN } else { i64::MAX })
                } else if neg {
                    i128::MIN
                } else {
                    i128::MAX
                };
                push_val(v);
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
                    push_val(value);
                }
            }
        }
        Ok(())
    });
}
const E_TSRANGE: u8 = 7;
const E_DATERANGE: u8 = 8;
fn sqlstate_err(sqlstate: u32, msg: &str) -> SiftError {
    SiftError::host_sqlstate(sqlstate, msg)
}
unsafe fn vexpr_fail_to_err(fail: &crate::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    match fail.kind {
        0 => Err(SiftError::range("smallint out of range")),
        1 => Err(SiftError::range("integer out of range")),
        2 => Err(SiftError::range("bigint out of range")),
        3 => Err(sqlstate_err(ERRCODE_DIV_ZERO, "division by zero")),
        7 => Err(sqlstate_err(ERRCODE_DATETIME_RANGE, "timestamp out of range")),
        8 => Err(sqlstate_err(ERRCODE_DATETIME_RANGE, "date out of range for timestamp")),
        9 => Err(sqlstate_err(ERRCODE_SUBSTRING, "negative substring length not allowed")),
        // SAFETY: caller guarantees `fail.host` is a live `ErrorData` when `fail.kind` is a host error.
        _ => unsafe { crate::pipe::callbacks::vexpr_raise_special(fail) },
    }
}
pub unsafe extern "C" fn sift_vexpr_ctx_new(cxt: *mut HostMemCtx) -> *mut CSiftVexprCtx {
    crate::common::pg_run(ptr::null_mut(), || new_context(unsafe { McxtRef::from_raw(cxt) }))
}
pub unsafe extern "C" fn sift_vexpr_ctx_free(c: *mut CSiftVexprCtx) {
    pg_run_void(|| unsafe {
        let Some(ctx) = c.as_mut() else {
            return Ok(());
        };
        if !ctx.batch_cxt().is_null() {
            sift_pg_base::pg::mcxt::host_mcxt_delete(ctx.batch_cxt())?;
        }
        sift_rs_vexpr_ctx_free_mem(ctx);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_vexpr_eval(
    c: Option<&mut CSiftVexprCtx>,
    prog: Option<&CSiftVexprProg>,
    in_data: *const CSiftVexprIn,
    active: *const u64,
    n: u16,
    out: Option<&mut CSiftVexprOut>,
) {
    let (Some(c), Some(prog_r), Some(out_r)) = (c, prog, out) else { return };
    pg_run_void(|| unsafe {
        let in_r = VexprInput::from_raw(in_data)?;
        c.reset_batch_cxt()?;
        let active_s = crate::guard::opt_slice(active, usize::from(n).div_ceil(64));
        let mut run = c.begin(prog_r, active_s, n)?;
        loop {
            let act = c.step(prog_r, &in_r, &mut run)?;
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
            let op = &prog_r.ops[usize::from(run.pc) - 1];
            match act {
                VX_ACT_EXT_ARITH_I16 => {
                    let d = c.reg_mut(usize::from(op.dst));
                    vx_ext_arith_i16(
                        d.data_mut_ptr().cast::<i32>(),
                        run.src_a.data_mut_ptr().cast::<i32>(),
                        run.src_b.data_mut_ptr().cast::<i32>(),
                        op.imm.imm_i64 as i32,
                        (op.flags & VEXPR_FLAG_CONST_B) != 0,
                        u32::from(op.op),
                        run.chk.as_ptr(),
                        n,
                        &mut run.fail,
                    );
                }
                VX_ACT_EXT_ARITH_F32 => {
                    let d = c.reg_mut(usize::from(op.dst));
                    vx_ext_arith_f32(
                        d.data_mut_ptr().cast::<f64>(),
                        run.src_a.data_mut_ptr().cast::<f64>(),
                        run.src_b.data_mut_ptr().cast::<f64>(),
                        op.imm.imm_f64,
                        (op.flags & VEXPR_FLAG_CONST_B) != 0,
                        u32::from(op.op),
                        run.chk.as_ptr(),
                        n,
                        &mut run.fail,
                    );
                }
                VX_ACT_EXT_LOAD_STR_COL => vx_ext_load_str_col(c.reg_mut(usize::from(op.dst)), &run.src_a, n),
                VX_ACT_EXT_LOAD_STR_CONST => {
                    vx_ext_load_str_const(c.reg_mut(usize::from(op.dst)), &*op.imm.ext.cast::<CSiftStrView>(), n)
                }
                VX_ACT_CALENDAR => {
                    let d = c.reg_mut(usize::from(op.dst));
                    let trunc = op.op == VEXPR_DATE_TRUNC;
                    let is_date = u32::from(op.r#type) == SVEC_I32;
                    let count = usize::from(n);
                    let mut zone = op.zone.cast::<crate::shared::sys::root_zoneoff::ZoneOff>().as_mut();
                    let chk = &run.chk[..count.div_ceil(64)];
                    let input = VecView::with_len(&run.src_a, count);
                    if trunc {
                        let mut ts = [0i64; VEC_LEN];
                        let src = if is_date {
                            let dates = input.i32s();
                            let row = vcal_date_to_ts_impl(&mut ts[..count], dates, zone.as_deref_mut(), chk);
                            if row >= 0 && row < run.fail.row {
                                run.fail.row = row;
                                run.fail.kind = E_DATERANGE;
                            }
                            &ts[..count]
                        } else {
                            input.i64s()
                        };
                        let mut output = VecViewMut::with_len(d, count);
                        let dst = output.i64s_mut();
                        let row = vcal_date_trunc_impl(dst, src, c_int::from(op.aux), zone, chk);
                        if row >= 0 && row < run.fail.row {
                            run.fail.row = row;
                            run.fail.kind = E_TSRANGE;
                        }
                    } else {
                        let mut special = [0u64; VEC_WORDS];
                        let src =
                            if is_date { CalExtractSrc::Date(input.i32s()) } else { CalExtractSrc::Ts(input.i64s()) };
                        vcal_extract_impl(d, src, c_int::from(op.aux), zone, chk, &mut special);
                        if let Some(dv) = VecViewMut::with_len(d, count).valid_mut() {
                            for (dst_w, &sp_w) in dv.iter_mut().zip(&special).take(run.nw) {
                                *dst_w &= !sp_w;
                            }
                        }
                    }
                }
                _ => {
                    let mut req = c.build_ext_req(op, &mut run, act, n);
                    c_try(|| match act {
                        5 => sift_vector_arithmetic(&mut req),
                        6 => sift_vector_cast(&mut req),
                        7 => sift_vector_numeric(&mut req),
                        8 => sift_vector_string(&mut req),
                        _ => sift_vector_run(&mut req),
                    })?;
                    if act == 7 || act == 8 {
                        c.cmp_finish(op, &run);
                    }
                }
            }
        }
        c.finish_out(prog_r, out_r);
        Ok(())
    });
}
pub unsafe extern "C" fn sift_vexpr_filter(
    c: Option<&mut CSiftVexprCtx>,
    prog: Option<&CSiftVexprProg>,
    in_data: *const CSiftVexprIn,
    active: *mut u64,
    n: u16,
) -> u16 {
    let mut out = CSiftVexprOut { is_bool: false, vec: ptr::null(), true_bits: ptr::null(), known_bits: ptr::null() };
    unsafe {
        sift_vexpr_eval(c, prog, in_data, active.cast_const(), n, Some(&mut out));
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
