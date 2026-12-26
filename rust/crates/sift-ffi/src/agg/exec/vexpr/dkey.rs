//! Direct Rust implementations of distinct key encoding (`sift_dkey_*`,
//! `sift_distinct_row_key`), `sift_in_set_add_numeric`, and vectorized expression VM
//! (`sift_vexpr_*`) replacing `src/host_pg/agg_exec_shells{,_ext}.c`.

use core::ffi::{c_char, c_int, c_void};
use core::mem::MaybeUninit;
use core::ptr;

use sift_abi::HostMemCtx;
use sift_abi::agg::SVEC_I32;
use sift_abi::pg::{
    BOOLOID, BPCHAROID, BYTEAOID, DATEOID, FLOAT4OID, FLOAT8OID, INT2OID, INT4OID, INT8OID,
    NUMERICOID, OIDOID, TEXTOID, TIMEOID, TIMESTAMPOID, TIMESTAMPTZOID, UUIDOID, VARCHAROID,
};
use sift_f1_col::wide_codec::SIFT_W128_OK;
use sift_host::SiftError;
use sift_vec::{VEC_LEN, VEC_WORDS};

use crate::agg::exec::abi::vec::CSiftBytes;
use crate::agg::exec::abi::vec::{CSiftStrView, CSiftVec};
use crate::agg::exec::distinct::key::{
    sift_dkey_reset, sift_rs_dkey_bytes, sift_rs_dkey_f64, sift_rs_dkey_i64, sift_rs_dkey_null,
    sift_rs_dkey_uuid16, sift_rs_dkey_vec,
};
use crate::agg::exec::filter::eval::{CSiftInSet, CSiftPredValue};
use crate::agg::exec::vexpr::eval::{
    CSiftVexprCtx, CSiftVexprIn, CSiftVexprOut, CSiftVexprRun, VX_ACT_CALENDAR, VX_ACT_DONE,
    VX_ACT_EXT_ARITH_F32, VX_ACT_EXT_ARITH_I16, VX_ACT_EXT_LOAD_STR_COL, VX_ACT_EXT_LOAD_STR_CONST,
    VX_ACT_RAISE_FAIL, VX_ACT_REFUSE_NAN, sift_rs_vexpr_begin, sift_rs_vexpr_cmp_finish,
    sift_rs_vexpr_ctx_free_mem, sift_rs_vexpr_ctx_new, sift_rs_vexpr_finish_out,
    sift_rs_vexpr_step,
};
use crate::agg::exec::vexpr::types::{CSiftVexprProg, VOP_DATE_TRUNC, VOP_FLAG_CONST_B};
use crate::c_host::sift_host_free;
use crate::flip2_f1::wide::sift_col_decimal_to_w128;
use crate::guard::host_try;
use crate::r3_apv_ffi::vexpr_ext::{
    vx_ext_arith_f32, vx_ext_arith_i16, vx_ext_load_str_col, vx_ext_load_str_const,
};
use crate::r3_f2_pc_ffi::pg_rs_call;

use crate::agg::exec::pipe::pg_exec::{
    vcal_date_to_ts_impl, vcal_date_trunc_impl, vcal_extract_impl,
};
use crate::agg::exec::vexpr::host::sift_text_bytes_equal;
use crate::{
    agg::exec::{
        abi::core_args::{
            CB_DETOAST_VARLENA, CB_MISC_LEAF, CB_NUMERIC_OP, CB_VEXPR_EXT_OP,
            CB_VEXPR_RAISE_SPECIAL, SiftCoreBArgs, cb_core,
        },
        common::{ERRCODE_DATETIME_RANGE, ERRCODE_DIV_ZERO, ERRCODE_SUBSTRING, pg_run_void},
    },
    pg::externs::{sift_host_pg_mcxt_delete, sift_host_pg_mcxt_reset},
};

// ============================================================================
// 6. Distinct key encoding (`agg/distinct/{key,pg}`)
// ============================================================================

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_null(k: *mut CSiftBytes) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dkey_null(k, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_i64(k: *mut CSiftBytes, v: i64) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dkey_i64(k, v, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_f64(k: *mut CSiftBytes, v: f64) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dkey_f64(k, v, eb)) };
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_bytes(k: *mut CSiftBytes, p: *const c_void, len: u32) {
    // SAFETY: runs under `pg_rs_call`.
    unsafe { pg_rs_call(ptr::null_mut(), |eb| sift_rs_dkey_bytes(k, p, len, eb)) };
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_distinct_collation_ok(collid: u32) -> bool {
    collid == 0 || sift_text_bytes_equal(collid)
}

#[unsafe(no_mangle)]
pub extern "C" fn sift_distinct_numeric_wire(d: u64) -> *mut c_void {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| {
        let mut a = SiftCoreBArgs {
            u0: d,
            b0: true,
            ..SiftCoreBArgs::default()
        };
        cb_core(CB_NUMERIC_OP, &mut a)?;
        out = a.p0;
        Ok(())
    });
    out
}

unsafe fn dkey_varlena_inner(
    k: *mut CSiftBytes,
    d: u64,
    trim_blanks: bool,
) -> Result<(), SiftError> {
    let mut a = SiftCoreBArgs {
        u0: d,
        b0: trim_blanks,
        ..SiftCoreBArgs::default()
    };
    cb_core(CB_DETOAST_VARLENA, &mut a)?;
    let res = host_try(|e| unsafe { sift_rs_dkey_bytes(k, a.p0, a.u0 as u32, e) });
    if !a.p1.is_null() {
        // SAFETY: `a.p1` is a freshly detoasted copy.
        unsafe { sift_host_free(a.p1) };
    }
    res
}

unsafe fn dkey_datum_inner(k: *mut CSiftBytes, typid: u32, d: u64) -> Result<(), SiftError> {
    if typid == UUIDOID {
        let mut a = SiftCoreBArgs {
            u0: d,
            u1: 0,
            ..SiftCoreBArgs::default()
        };
        cb_core(CB_MISC_LEAF, &mut a)?;
        return host_try(|e| unsafe { sift_rs_dkey_uuid16(k, a.p0.cast::<u8>(), e) });
    }
    if typid == BYTEAOID {
        return unsafe { dkey_varlena_inner(k, d, false) };
    }
    if typid != NUMERICOID {
        return Err(SiftError::Invariant {
            msg: format!("count distinct: a key from a datum of type {typid}"),
        });
    }
    let mut a = SiftCoreBArgs {
        u0: d,
        b0: true,
        ..SiftCoreBArgs::default()
    };
    cb_core(CB_NUMERIC_OP, &mut a)?;
    let res = host_try(|e| unsafe { sift_rs_dkey_bytes(k, a.p1, a.u0 as u32, e) });
    // SAFETY: `a.p0` was allocated by `numeric_send`.
    unsafe { sift_host_free(a.p0) };
    res
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_datum(k: *mut CSiftBytes, typid: u32, d: u64) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe { dkey_datum_inner(k, typid, d) });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_dkey_vec(
    k: *mut CSiftBytes,
    v: *const CSiftVec,
    row: u32,
    slab: *const c_char,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let mut need_datum = false;
        host_try(|e| sift_rs_dkey_vec(k, v, row, slab, &mut need_datum, e))?;
        if need_datum {
            let d = *(*v).data.cast::<u64>().add(row as usize);
            dkey_datum_inner(k, (*v).typid, d)?;
        }
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_distinct_row_key(
    k: *mut CSiftBytes,
    ncols: c_int,
    typids: *const u32,
    values: *const u64,
    nulls: *const bool,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        sift_dkey_reset(k);
        let n = ncols.max(0) as usize;
        for c in 0..n {
            if *nulls.add(c) {
                host_try(|e| sift_rs_dkey_null(k, e))?;
                continue;
            }
            let d = *values.add(c);
            let ty = *typids.add(c);
            match ty {
                BOOLOID => host_try(|e| sift_rs_dkey_i64(k, i64::from(d != 0), e))?,
                INT2OID => host_try(|e| sift_rs_dkey_i64(k, i64::from(d as i16), e))?,
                INT4OID | DATEOID => host_try(|e| sift_rs_dkey_i64(k, i64::from(d as i32), e))?,
                OIDOID => host_try(|e| sift_rs_dkey_i64(k, i64::from(d as u32), e))?,
                INT8OID | TIMEOID | TIMESTAMPOID | TIMESTAMPTZOID => {
                    host_try(|e| sift_rs_dkey_i64(k, d as i64, e))?
                }
                FLOAT4OID => {
                    let mut a = SiftCoreBArgs {
                        u0: d,
                        u1: 1,
                        ..SiftCoreBArgs::default()
                    };
                    cb_core(CB_MISC_LEAF, &mut a)?;
                    host_try(|e| sift_rs_dkey_f64(k, a.d0, e))?;
                }
                FLOAT8OID => host_try(|e| sift_rs_dkey_f64(k, f64::from_bits(d), e))?,
                TEXTOID | VARCHAROID | BYTEAOID => dkey_varlena_inner(k, d, false)?,
                BPCHAROID => dkey_varlena_inner(k, d, true)?,
                UUIDOID => {
                    let mut a = SiftCoreBArgs {
                        u0: d,
                        u1: 0,
                        ..SiftCoreBArgs::default()
                    };
                    cb_core(CB_MISC_LEAF, &mut a)?;
                    host_try(|e| sift_rs_dkey_bytes(k, a.p0, 16, e))?;
                }
                NUMERICOID => dkey_datum_inner(k, NUMERICOID, d)?,
                _ => {
                    return Err(SiftError::Unsupported {
                        msg: format!("count distinct: no exact key for type {ty}"),
                        detail: String::new(),
                        hint: "Plan the query without Sift Aggregate (SET sift.enable_agg = off)."
                            .into(),
                    });
                }
            }
        }
        Ok(())
    });
}

// ============================================================================
// 7. Filter IN-set numeric addition (`agg/filter/eval.h`)
// ============================================================================

use crate::abi::consts::SPK_INT;

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_in_set_add_numeric(set: *mut CSiftInSet, num: u64, scale: c_int) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        let s = &mut *set;
        let mut a = SiftCoreBArgs {
            u0: num,
            b0: false,
            ..SiftCoreBArgs::default()
        };
        cb_core(CB_NUMERIC_OP, &mut a)?;
        match a.i0 {
            1 => s.has_nan = true,
            2 | 3 => {
                let neg = a.i0 == 3;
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
                let text = a.p0.cast::<c_char>();
                let mut raw_w128 = crate::flip2_f1::wide::SiftW128C { lo: 0, hi: 0 };
                let st = sift_col_decimal_to_w128(text, scale, &mut raw_w128);
                sift_host_free(text.cast::<c_void>());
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

// ============================================================================
// 8. Vectorized expression VM (`agg/vexpr/vexpr.h`)
// ============================================================================

const E_TSRANGE: u8 = 7;
const E_DATERANGE: u8 = 8;

/// Flat pointer bundle for `CB_VEXPR_EXT_OP` (avoids mirroring `SiftVexprCtx`/`VMaskRs`/`VexprRunC` in C).
#[repr(C)]
struct VexprExtReq {
    cxt: *mut c_void,
    batch_cxt: *mut *mut c_void,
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
    op: *const c_void,
    act_v: *const u64,
    dst_v: *mut u64,
    dst_k: *mut u64,
    chk: *const u64,
    fail: *mut c_void,
    act: u32,
    n: u16,
}

fn sqlstate_err(sqlstate: u32, msg: &str) -> SiftError {
    SiftError::HostSqlState {
        sqlstate,
        msg: msg.into(),
        detail: String::new(),
        hint: String::new(),
    }
}

fn vexpr_fail_to_err(fail: &crate::agg::exec::vexpr::kern::CVexprFail) -> Result<(), SiftError> {
    match fail.kind {
        0 => Err(SiftError::Range {
            msg: "smallint out of range".into(),
        }),
        1 => Err(SiftError::Range {
            msg: "integer out of range".into(),
        }),
        2 => Err(SiftError::Range {
            msg: "bigint out of range".into(),
        }),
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
        _ => {
            let mut a = SiftCoreBArgs {
                p0: fail.host,
                u0: u64::from(fail.kind),
                ..SiftCoreBArgs::default()
            };
            cb_core(CB_VEXPR_RAISE_SPECIAL, &mut a)
        }
    }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vexpr_ctx_new(cxt: *mut HostMemCtx) -> *mut CSiftVexprCtx {
    let mut out = ptr::null_mut();
    // SAFETY: runs under `pg_rs_call`.
    unsafe {
        pg_rs_call(ptr::null_mut(), |eb| {
            sift_rs_vexpr_ctx_new(cxt, &mut out, eb)
        });
    }
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vexpr_ctx_free(c: *mut CSiftVexprCtx) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if !(*c).batch_cxt.is_null() {
            host_try(|e| sift_host_pg_mcxt_delete((*c).batch_cxt, e))?;
        }
        sift_rs_vexpr_ctx_free_mem(c);
        Ok(())
    });
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn sift_vexpr_eval(
    c: *mut CSiftVexprCtx,
    prog: *const CSiftVexprProg,
    in_data: *const CSiftVexprIn,
    active: *const u64,
    n: u16,
    out: *mut CSiftVexprOut,
) {
    // SAFETY: runs under `pg_rs_call`.
    pg_run_void(|| unsafe {
        if !(*c).batch_cxt.is_null() {
            host_try(|e| sift_host_pg_mcxt_reset((*c).batch_cxt, e))?;
        }
        let mut run = MaybeUninit::<CSiftVexprRun>::zeroed();
        host_try(|e| sift_rs_vexpr_begin(c, prog, active, n, run.as_mut_ptr(), e))?;
        let mut run = run.assume_init();
        loop {
            let act = sift_rs_vexpr_step(c, prog, in_data, &mut run);
            if act == VX_ACT_DONE {
                break;
            }
            if act == VX_ACT_RAISE_FAIL {
                return vexpr_fail_to_err(&run.fail);
            }
            if act == VX_ACT_REFUSE_NAN {
                return Err(SiftError::Unsupported {
                    msg: "a numeric NaN cannot be computed by the vectorized expressions".into(),
                    detail: String::new(),
                    hint: "Run the statement with sift.enable_agg = off.".into(),
                });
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
                        ((*op).flags & VOP_FLAG_CONST_B) != 0,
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
                        ((*op).flags & VOP_FLAG_CONST_B) != 0,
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
                    let trunc = (*op).op == VOP_DATE_TRUNC;
                    let is_date = u32::from((*op).r#type) == SVEC_I32;
                    let zone = (*op)
                        .zone
                        .cast::<crate::flip7_core_root::zoneoff::ZoneOff>();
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
                            d.data,
                            run.cal_src,
                            is_date,
                            n,
                            c_int::from((*op).aux),
                            zone,
                            run.chk.as_ptr(),
                            special.as_mut_ptr(),
                        );
                        for (w, &sp_w) in special.iter().enumerate().take(run.nw) {
                            *d.valid.add(w) &= !sp_w;
                        }
                    }
                }
                _ => {
                    let b_reg = if ((*op).flags & VOP_FLAG_CONST_B) != 0 {
                        usize::from((*op).a)
                    } else {
                        usize::from((*op).b)
                    };
                    let mut req = VexprExtReq {
                        cxt: (*c).cxt.cast::<c_void>(),
                        batch_cxt: &raw mut (*c).batch_cxt as *mut *mut c_void,
                        d: (&raw mut (*c).regs[usize::from((*op).dst)]).cast::<c_void>(),
                        valid: (*c).valid[usize::from((*op).dst)].as_mut_ptr(),
                        src_a: (&raw const run.src_a).cast::<c_void>(),
                        src_b: (&raw const run.src_b).cast::<c_void>(),
                        reg_a: (&raw const (*c).regs[usize::from((*op).a)]).cast::<c_void>(),
                        reg_b: (&raw const (*c).regs[b_reg]).cast::<c_void>(),
                        regs: (*c).regs.as_mut_ptr().cast::<c_void>(),
                        own: (*c).own.as_mut_ptr(),
                        valid_all: (*c).valid.as_mut_ptr().cast::<c_void>(),
                        bufs: (*c).bufs,
                        scratch: (*c).scratch,
                        reg_bytes: (*c).reg_bytes,
                        op: (op as *const crate::agg::exec::vexpr::types::CSiftVecOp)
                            .cast::<c_void>(),
                        act_v: (*c).m[usize::from((*op).act)].v.as_ptr(),
                        dst_v: (*c).m[usize::from((*op).dst)].v.as_mut_ptr(),
                        dst_k: (*c).m[usize::from((*op).dst)].k.as_mut_ptr(),
                        chk: run.chk.as_ptr(),
                        fail: (&raw mut run.fail).cast::<c_void>(),
                        act,
                        n,
                    };
                    let mut a = SiftCoreBArgs {
                        p0: (&raw mut req).cast::<c_void>(),
                        ..SiftCoreBArgs::default()
                    };
                    cb_core(CB_VEXPR_EXT_OP, &mut a)?;
                    if act == 7 || act == 8 {
                        sift_rs_vexpr_cmp_finish(c, op, &run);
                    }
                }
            }
        }
        sift_rs_vexpr_finish_out(c, prog, out);
        Ok(())
    });
}

#[unsafe(no_mangle)]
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
    // SAFETY: evaluates `prog` and ANDs `out.true_bits` into `active`.
    unsafe {
        sift_vexpr_eval(c, prog, in_data, active.cast_const(), n, &mut out);
        let nw = usize::from(n).div_ceil(64);
        let mut left = 0u32;
        for w in 0..nw {
            let word = *active.add(w) & *out.true_bits.add(w);
            *active.add(w) = word;
            left += word.count_ones();
        }
        left as u16
    }
}
