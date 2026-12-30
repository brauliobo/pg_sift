use crate::abi::vec::{
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::c::sift_host_limit_get;
pub use crate::consts::{
    SVF_EPOCH, SVU_YEAR, SVX_ABS, SVX_ADD, SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_CAST, SVX_CMP,
    SVX_COALESCE, SVX_COL, SVX_CONST, SVX_DATE_TRUNC, SVX_DIV, SVX_EXTRACT, SVX_IS_NOT_NULL,
    SVX_IS_NULL, SVX_MASK_IN, SVX_MOD, SVX_MUL, SVX_NEG, SVX_NOT, SVX_NULL, SVX_OR, SVX_SUB,
};
use crate::host::vcal_extract_scale;
use core::mem::{offset_of, size_of};
use core::ptr;
pub use sift_agg_vexpr::type_rules::{
    LIM_NUM64, LIM_NUM128, LIM_TO_F64, MAX_DEPTH, MAX_F64_SCALE, SIFT_VEXPR_MAX_REGS, SVX_IN,
    SVX_JSONB_TEXT, SVX_STR_CONCAT, SVX_STR_MATCH, SVX_STR_SUBSTR, SVX_STR_UNARY, Ti, VEXPR_ABS,
    VEXPR_ACT_AND, VEXPR_ACT_ANDN, VEXPR_ACT_COPY, VEXPR_ACT_NOTFALSE, VEXPR_ACT_NOTVALID,
    VEXPR_ACT_UNKNOWN, VEXPR_ADD, VEXPR_BLEND, VEXPR_CAST, VEXPR_CMP, VEXPR_COPY, VEXPR_DATE_TRUNC,
    VEXPR_DIV, VEXPR_EXTRACT, VEXPR_FLAG_CONST_B, VEXPR_FLAG_DISTINCT, VEXPR_FLAG_EXPLICIT_TZ,
    VEXPR_FLAG_FLOAT4, VEXPR_FLAG_INT2, VEXPR_FLAG_NOT_IN, VEXPR_FLAG_STRICT, VEXPR_IN,
    VEXPR_INIT_NULL, VEXPR_IS_NULL, VEXPR_JSONB_TEXT, VEXPR_LOAD_COL, VEXPR_LOAD_CONST,
    VEXPR_LOAD_NULL, VEXPR_MASK_AND, VEXPR_MASK_BLEND, VEXPR_MASK_CMP, VEXPR_MASK_CONST,
    VEXPR_MASK_IN, VEXPR_MASK_ISNULL, VEXPR_MASK_NOT, VEXPR_MASK_OR, VEXPR_MASK_UNKNOWN, VEXPR_MOD,
    VEXPR_MUL, VEXPR_NEG, VEXPR_RESCALE, VEXPR_SKIP_IF_EMPTY, VEXPR_STR_CONCAT, VEXPR_STR_MATCH,
    VEXPR_STR_SUBSTR, VEXPR_STR_UNARY, VEXPR_SUB, bound_at, is_int, is_numeric, numeric_type,
    pow10_d, unify,
};
pub use sift_pg_base::abi::agg_types::{
    CSiftVecOp, CSiftVecOpImm, CSiftVexprNode, CSiftVexprProg, SIFT_VEXPR_MAX_ARGS,
    SIFT_VEXPR_MAX_MASKS, SIFT_VEXPR_MAX_OPS,
};
const SVU_SECOND: i32 = 0;
const SVF_YEAR: i32 = 0;
const SVF_HOUR: i32 = 7;
const SVF_MINUTE: i32 = 8;
#[inline]
pub const fn is_bool_node(n: &CSiftVexprNode) -> bool {
    match n.kind {
        SVX_CMP | SVX_IN | SVX_AND | SVX_OR | SVX_NOT | SVX_IS_NULL | SVX_IS_NOT_NULL
        | SVX_MASK_IN | SVX_BOOL_CONST | SVX_STR_MATCH => true,
        SVX_COALESCE | SVX_CASE => n.r#type == SVEC_BOOL,
        _ => false,
    }
}
#[inline]
pub fn limit_get(name: &'static [u8], def: i64) -> i64 {
    unsafe { sift_host_limit_get(name.as_ptr().cast(), def) }
}
pub fn arity_ok(n: &CSiftVexprNode) -> bool {
    let (min, max) = match n.kind {
        SVX_CAST | SVX_NEG | SVX_ABS | SVX_NOT | SVX_IS_NULL | SVX_IS_NOT_NULL | SVX_DATE_TRUNC
        | SVX_EXTRACT | SVX_IN | SVX_STR_UNARY | SVX_STR_MATCH => (1, 1),
        SVX_ADD | SVX_SUB | SVX_MUL | SVX_DIV | SVX_MOD | SVX_CMP | SVX_AND | SVX_OR
        | SVX_STR_CONCAT | SVX_JSONB_TEXT => (2, 2),
        SVX_STR_SUBSTR => (2, 3),
        SVX_COALESCE => (2, SIFT_VEXPR_MAX_ARGS as i32),
        SVX_CASE => {
            let max_args = limit_get(b"vexpr_args\0", SIFT_VEXPR_MAX_ARGS as i64) / 2;
            if n.aux < 1 || i64::from(n.aux) > max_args {
                return false;
            }
            let exact = 2 * n.aux + i32::from(n.flag);
            (exact, exact)
        }
        _ => return true,
    };
    let na = i32::from(n.nargs);
    if na < min || na > max {
        return false;
    }
    n.args[..n.nargs as usize].iter().all(|p| !p.is_null())
}
pub unsafe fn ti_finite(n: *const CSiftVexprNode, depth: i32) -> Option<Ti> {
    let t = unsafe { ti_of(n, depth) }?;
    if t.inf { None } else { Some(t) }
}
pub unsafe fn ti_of(n_ptr: *const CSiftVexprNode, depth: i32) -> Option<Ti> {
    unsafe {
        if n_ptr.is_null() || depth > MAX_DEPTH {
            return None;
        }
        let n = &*n_ptr;
        if !arity_ok(n) {
            return None;
        }
        let mut t = Ti::default();
        match n.kind {
            SVX_COL | SVX_CONST | SVX_NULL => {
                t.ty = n.r#type;
                if n.r#type == SVEC_I32 {
                    t.bound = 2_147_483_648.0;
                } else if n.r#type == SVEC_I64 {
                    t.bound = 9.3e18;
                } else if is_numeric(n.r#type) {
                    t.scale = i32::from(n.scale);
                    t.bound = if n.kind == SVX_COL {
                        let d = if n.prec != 0 {
                            i32::from(n.prec)
                        } else if n.r#type == SVEC_NUM64 {
                            18
                        } else {
                            38
                        };
                        pow10_d(d)
                    } else {
                        (n.i64_val as f64).abs() + 1.0
                    };
                    if (n.kind == SVX_COL && n.r#type == SVEC_NUM64 && n.prec > 18)
                        || n.scale < 0
                        || n.scale > 38
                        || t.bound > LIM_NUM128
                    {
                        return None;
                    }
                } else if n.r#type != SVEC_F64 && n.r#type != SVEC_DATUM && n.r#type != SVEC_STRVIEW
                {
                    return None;
                }
                if n.kind == SVX_CONST
                    && n.r#type == SVEC_I32
                    && (n.i64_val < i64::from(i32::MIN) || n.i64_val > i64::from(i32::MAX))
                {
                    return None;
                }
                Some(t)
            }
            SVX_CAST => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                t.ty = n.r#type;
                if n.r#type == SVEC_I64 {
                    return (x.ty == SVEC_I32).then_some(Ti {
                        bound: x.bound,
                        ..t
                    });
                }
                if n.r#type == SVEC_F64 {
                    let ok = x.ty != SVEC_F64
                        && (is_int(x.ty)
                            || (is_numeric(x.ty)
                                && x.bound <= LIM_TO_F64
                                && x.scale <= MAX_F64_SCALE));
                    return ok.then_some(t);
                }
                if n.r#type == SVEC_DATUM {
                    return (is_int(x.ty) || is_numeric(x.ty)).then_some(t);
                }
                if is_numeric(n.r#type) && (is_int(x.ty) || is_numeric(x.ty)) {
                    let from = if is_numeric(x.ty) { x.scale } else { 0 };
                    t.scale = i32::from(n.scale);
                    t.bound = x.bound * pow10_d(t.scale - from);
                    let ok = t.scale >= from
                        && t.scale <= 38
                        && t.bound <= LIM_NUM128
                        && !(n.r#type == SVEC_NUM64 && t.bound > LIM_NUM64);
                    return ok.then_some(t);
                }
                None
            }
            SVX_ADD | SVX_SUB | SVX_MUL | SVX_DIV | SVX_MOD => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                let y = (ti_finite(n.args[1], depth + 1))?;
                t = unify(&x, &y, n.kind != SVX_MUL)?;
                if t.ty == SVEC_STRVIEW {
                    return None;
                }
                if t.ty == SVEC_DATUM {
                    return matches!(n.kind, SVX_ADD | SVX_SUB | SVX_MUL).then_some(t);
                }
                if is_numeric(t.ty) {
                    if matches!(n.kind, SVX_DIV | SVX_MOD) {
                        return None;
                    }
                    let sx = if is_numeric(x.ty) { x.scale } else { 0 };
                    let sy = if is_numeric(y.ty) { y.scale } else { 0 };
                    if n.kind == SVX_MUL {
                        t.scale = sx + sy;
                        t.bound = x.bound * y.bound;
                    } else {
                        t.bound = bound_at(&x, t.scale) + bound_at(&y, t.scale);
                    }
                    if t.scale > 38 || t.bound > LIM_NUM128 {
                        return None;
                    }
                    t.ty = numeric_type(t.bound);
                }
                Some(t)
            }
            SVX_NEG | SVX_ABS => {
                t = (ti_finite(n.args[0], depth + 1))?;
                if is_numeric(t.ty) {
                    t.ty = numeric_type(t.bound);
                }
                (t.ty != SVEC_BOOL && t.ty != SVEC_STRVIEW).then_some(t)
            }
            SVX_COALESCE | SVX_CASE => {
                let nval = if n.kind == SVX_COALESCE {
                    i32::from(n.nargs)
                } else {
                    n.aux + i32::from(n.flag)
                };
                let (mut scale_seen, mut same_scale) = (-1i32, true);
                for i in 0..nval {
                    let idx = if n.kind == SVX_COALESCE {
                        i as usize
                    } else if i < n.aux {
                        (2 * i + 1) as usize
                    } else {
                        (2 * n.aux) as usize
                    };
                    let x = (ti_finite(n.args[idx], depth + 1))?;
                    t = if i == 0 { x } else { unify(&t, &x, true)? };
                    let xs = if is_numeric(x.ty) { x.scale } else { 0 };
                    if scale_seen < 0 {
                        scale_seen = xs;
                    }
                    same_scale &= xs == scale_seen;
                }
                (t.ty != SVEC_BOOL && (!is_numeric(t.ty) || same_scale)).then_some(t)
            }
            SVX_DATE_TRUNC => {
                let x = (ti_of(n.args[0], depth + 1))?;
                if (x.ty != SVEC_I64 && x.ty != SVEC_I32) || n.aux < SVU_SECOND || n.aux > SVU_YEAR
                {
                    return None;
                }
                Some(Ti {
                    ty: SVEC_I64,
                    bound: 9.3e18,
                    ..t
                })
            }
            SVX_EXTRACT => {
                let x = (ti_of(n.args[0], depth + 1))?;
                if (x.ty != SVEC_I64 && x.ty != SVEC_I32)
                    || n.aux < SVF_YEAR
                    || n.aux > SVF_EPOCH
                    || (x.ty == SVEC_I32 && (n.aux == SVF_HOUR || n.aux == SVF_MINUTE))
                {
                    return None;
                }
                let is_date = x.ty == SVEC_I32;
                let wide = n.aux == SVF_EPOCH && !is_date;
                t.ty = if wide { SVEC_NUM128 } else { SVEC_NUM64 };
                t.scale = vcal_extract_scale(n.aux, is_date);
                t.bound = if wide { 1e19 } else { 1e18 };
                t.inf = n.aux == SVF_YEAR || n.aux == SVF_EPOCH;
                Some(t)
            }
            SVX_STR_UNARY => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                (x.ty == SVEC_STRVIEW).then_some(Ti {
                    ty: SVEC_STRVIEW,
                    ..t
                })
            }
            SVX_STR_SUBSTR => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                let y = (ti_finite(n.args[1], depth + 1))?;
                if x.ty != SVEC_STRVIEW || y.ty != SVEC_I32 {
                    return None;
                }
                if n.nargs == 3 {
                    let z = (ti_finite(n.args[2], depth + 1))?;
                    if z.ty != SVEC_I32 {
                        return None;
                    }
                }
                Some(Ti {
                    ty: SVEC_STRVIEW,
                    ..t
                })
            }
            SVX_STR_CONCAT => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                let y = (ti_finite(n.args[1], depth + 1))?;
                (x.ty == SVEC_STRVIEW && y.ty == SVEC_STRVIEW).then_some(Ti {
                    ty: SVEC_STRVIEW,
                    ..t
                })
            }
            SVX_JSONB_TEXT => {
                let x = (ti_finite(n.args[0], depth + 1))?;
                let y = (ti_finite(n.args[1], depth + 1))?;
                (x.ty == SVEC_DATUM && y.ty == SVEC_STRVIEW).then_some(Ti {
                    ty: SVEC_STRVIEW,
                    ..t
                })
            }
            _ => None,
        }
    }
}
#[inline]
pub const fn op_of(code: u8, ty: u32, act: i32) -> CSiftVecOp {
    CSiftVecOp {
        op: code,
        r#type: ty as u8,
        type_to: 0,
        dst: 0,
        a: 0,
        b: 0,
        c: 0,
        act: act as u8,
        flags: 0,
        scale: 0,
        aux: 0,
        collid: 0,
        zone: ptr::null_mut(),
        imm: CSiftVecOpImm { imm_i64: 0 },
    }
}
#[inline]
pub fn set_imm(o: &mut CSiftVecOp, n: &CSiftVexprNode, ty: u32) {
    o.imm = if ty == SVEC_F64 {
        CSiftVecOpImm { imm_f64: n.f64_val }
    } else if ty == SVEC_DATUM {
        CSiftVecOpImm { value: n.value }
    } else if ty == SVEC_STRVIEW {
        CSiftVecOpImm { ext: n.ext }
    } else {
        CSiftVecOpImm { imm_i64: n.i64_val }
    };
}
const _: () = {
    assert!(size_of::<CSiftVexprNode>() == 2120);
    assert!(offset_of!(CSiftVexprNode, nargs) == 72);
    assert!(offset_of!(CSiftVexprNode, args) == 80);
    assert!(size_of::<CSiftVecOp>() == 40);
    assert!(offset_of!(CSiftVecOp, zone) == 24);
    assert!(offset_of!(CSiftVecOp, imm) == 32);
    assert!(size_of::<CSiftVexprProg>() == 40976);
    assert!(offset_of!(CSiftVexprProg, n_ops) == 40960);
    assert!(offset_of!(CSiftVexprProg, out_type) == 40968);
};
