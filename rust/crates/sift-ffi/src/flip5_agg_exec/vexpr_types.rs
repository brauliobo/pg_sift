//! C-ABI types, opcodes, and type-inference (`ti_of`) for `src/agg/vexpr/vexpr.h`.

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use crate::agg_exec_f2_ffi::{
    SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW,
};
use crate::agg_plan_ffi::cal::vcal_extract_scale;
use crate::c_host::sift_host_limit_get;

pub const SIFT_VEXPR_MAX_REGS: usize = 16;
pub const SIFT_VEXPR_MAX_MASKS: usize = 16;
pub const SIFT_VEXPR_MAX_OPS: usize = 1024;
pub const SIFT_VEXPR_MAX_ARGS: usize = 255;

pub(crate) const MAX_DEPTH: i32 = 64;
pub(crate) const LIM_NUM64: f64 = 9.2e18;
pub(crate) const LIM_NUM128: f64 = 1.6e38;
pub(crate) const LIM_TO_F64: f64 = 1e15;
pub(crate) const MAX_F64_SCALE: i32 = 22;

pub(crate) const SVX_COL: u32 = 0;
pub(crate) const SVX_CONST: u32 = 1;
pub(crate) const SVX_NULL: u32 = 2;
pub(crate) const SVX_CAST: u32 = 3;
pub(crate) const SVX_ADD: u32 = 4;
pub(crate) const SVX_SUB: u32 = 5;
pub(crate) const SVX_MUL: u32 = 6;
pub(crate) const SVX_DIV: u32 = 7;
pub(crate) const SVX_MOD: u32 = 8;
pub(crate) const SVX_NEG: u32 = 9;
pub(crate) const SVX_ABS: u32 = 10;
pub(crate) const SVX_CMP: u32 = 11;
pub(crate) const SVX_IN: u32 = 12;
pub(crate) const SVX_AND: u32 = 13;
pub(crate) const SVX_OR: u32 = 14;
pub(crate) const SVX_NOT: u32 = 15;
pub(crate) const SVX_IS_NULL: u32 = 16;
pub(crate) const SVX_IS_NOT_NULL: u32 = 17;
pub(crate) const SVX_MASK_IN: u32 = 18;
pub(crate) const SVX_BOOL_CONST: u32 = 19;
pub(crate) const SVX_COALESCE: u32 = 20;
pub(crate) const SVX_CASE: u32 = 21;
pub(crate) const SVX_DATE_TRUNC: u32 = 22;
pub(crate) const SVX_EXTRACT: u32 = 23;
pub(crate) const SVX_STR_UNARY: u32 = 24;
pub(crate) const SVX_STR_SUBSTR: u32 = 25;
pub(crate) const SVX_STR_CONCAT: u32 = 26;
pub(crate) const SVX_JSONB_TEXT: u32 = 27;
pub(crate) const SVX_STR_MATCH: u32 = 28;

pub const VOP_LOAD_COL: u8 = 0;
pub const VOP_LOAD_CONST: u8 = 1;
pub const VOP_LOAD_NULL: u8 = 2;
pub const VOP_CAST: u8 = 3;
pub const VOP_ADD: u8 = 4;
pub const VOP_SUB: u8 = 5;
pub const VOP_MUL: u8 = 6;
pub const VOP_DIV: u8 = 7;
pub const VOP_NEG: u8 = 8;
pub const VOP_ABS: u8 = 9;
pub const VOP_CMP: u8 = 10;
pub const VOP_IS_NULL: u8 = 11;
pub const VOP_MASK_AND: u8 = 12;
pub const VOP_MASK_OR: u8 = 13;
pub const VOP_MASK_NOT: u8 = 14;
pub const VOP_MASK_IN: u8 = 15;
pub const VOP_MASK_CONST: u8 = 16;
pub const VOP_INIT_NULL: u8 = 17;
pub const VOP_COPY: u8 = 18;
pub const VOP_BLEND: u8 = 19;
pub const VOP_ACT_COPY: u8 = 20;
pub const VOP_ACT_AND: u8 = 21;
pub const VOP_ACT_ANDN: u8 = 22;
pub const VOP_ACT_NOTFALSE: u8 = 23;
pub const VOP_ACT_NOTVALID: u8 = 24;
pub const VOP_SKIP_IF_EMPTY: u8 = 25;
pub const VOP_RESCALE: u8 = 26;
pub const VOP_DATE_TRUNC: u8 = 27;
pub const VOP_EXTRACT: u8 = 28;
pub const VOP_MASK_BLEND: u8 = 29;
pub const VOP_MASK_UNKNOWN: u8 = 30;
pub const VOP_MASK_ISNULL: u8 = 31;
pub const VOP_ACT_UNKNOWN: u8 = 32;
pub const VOP_MOD: u8 = 33;
pub const VOP_IN: u8 = 34;
pub const VOP_MASK_CMP: u8 = 35;
pub const VOP_STR_UNARY: u8 = 36;
pub const VOP_STR_SUBSTR: u8 = 37;
pub const VOP_STR_CONCAT: u8 = 38;
pub const VOP_JSONB_TEXT: u8 = 39;
pub const VOP_STR_MATCH: u8 = 40;

pub const VOP_FLAG_CONST_B: u16 = 1;
pub const VOP_FLAG_DISTINCT: u16 = 2;
pub const VOP_FLAG_NOT_IN: u16 = 4;
pub const VOP_FLAG_INT2: u16 = 8;
pub const VOP_FLAG_FLOAT4: u16 = 16;
pub const VOP_FLAG_STRICT: u16 = 32;
pub const VOP_FLAG_EXPLICIT_TZ: u16 = 512;

const SVU_SECOND: i32 = 0;
const SVU_YEAR: i32 = 7;
const SVF_YEAR: i32 = 0;
const SVF_HOUR: i32 = 7;
const SVF_MINUTE: i32 = 8;
const SVF_EPOCH: i32 = 9;

/// C-ABI mirror of `SiftVexprNode` (`src/agg/vexpr/vexpr.h`, size 2120, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprNode {
    pub kind: u32,
    pub r#type: u32,
    pub scale: i16,
    pub prec: u8,
    pub aux: i32,
    pub i64_val: i64,
    pub f64_val: f64,
    pub flag: bool,
    pub flags: u16,
    pub collid: u32,
    pub zone: *mut c_void,
    pub set: *const c_void,
    pub ext: *const c_void,
    pub value: usize,
    pub nargs: u16,
    pub args: [*const CSiftVexprNode; SIFT_VEXPR_MAX_ARGS],
}

/// Immediate union of `SiftVecOp` (`src/agg/vexpr/vexpr.h`).
#[repr(C)]
#[derive(Copy, Clone)]
pub union CSiftVecOpImm {
    pub imm_i64: i64,
    pub imm_f64: f64,
    pub set: *const c_void,
    pub ext: *const c_void,
    pub value: usize,
}

impl core::fmt::Debug for CSiftVecOpImm {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        // SAFETY: debug formatting reads raw 64-bit representation.
        let v = unsafe { self.imm_i64 };
        write!(f, "CSiftVecOpImm({v})")
    }
}

/// C-ABI mirror of `SiftVecOp` (`src/agg/vexpr/vexpr.h`, size 40, align 8).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVecOp {
    pub op: u8,
    pub r#type: u8,
    pub type_to: u8,
    pub dst: u8,
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub act: u8,
    pub flags: u16,
    pub scale: i16,
    pub aux: i32,
    pub collid: u32,
    pub zone: *mut c_void,
    pub imm: CSiftVecOpImm,
}

/// C-ABI mirror of `SiftVexprProg` (`src/agg/vexpr/vexpr.h`, size 40976).
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CSiftVexprProg {
    pub ops: [CSiftVecOp; SIFT_VEXPR_MAX_OPS],
    pub n_ops: u16,
    pub n_regs: u8,
    pub n_masks: u8,
    pub out_is_bool: bool,
    pub wide: bool,
    pub out: u8,
    pub out_type: u32,
    pub out_scale: i16,
}

#[derive(Copy, Clone, Default)]
pub(crate) struct Ti {
    pub ty: u32,
    pub scale: i32,
    pub bound: f64,
    pub inf: bool,
}

#[inline]
pub(crate) const fn is_int(t: u32) -> bool {
    t == SVEC_I32 || t == SVEC_I64
}

#[inline]
pub(crate) const fn is_numeric(t: u32) -> bool {
    t == SVEC_NUM64 || t == SVEC_NUM128
}

#[inline]
pub(crate) const fn is_bool_node(n: &CSiftVexprNode) -> bool {
    match n.kind {
        SVX_CMP | SVX_IN | SVX_AND | SVX_OR | SVX_NOT | SVX_IS_NULL | SVX_IS_NOT_NULL
        | SVX_MASK_IN | SVX_BOOL_CONST | SVX_STR_MATCH => true,
        SVX_COALESCE | SVX_CASE => n.r#type == SVEC_BOOL,
        _ => false,
    }
}

#[inline]
pub(crate) fn limit_get(name: &'static [u8], def: i64) -> i64 {
    // SAFETY: `name` is a NUL-terminated static byte slice.
    unsafe { sift_host_limit_get(name.as_ptr().cast(), def) }
}

pub(crate) fn arity_ok(n: &CSiftVexprNode) -> bool {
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

#[inline]
fn pow10_d(e: i32) -> f64 {
    let mut p = 1.0f64;
    for _ in 0..e {
        p *= 10.0;
    }
    p
}

#[inline]
fn bound_at(t: &Ti, scale: i32) -> f64 {
    t.bound * pow10_d(scale - t.scale)
}

#[inline]
fn numeric_type(bound: f64) -> u32 {
    if bound <= LIM_NUM64 {
        SVEC_NUM64
    } else {
        SVEC_NUM128
    }
}

pub(crate) fn unify(a: &Ti, b: &Ti, rescale: bool) -> Option<Ti> {
    let mut out = Ti::default();
    if a.ty == SVEC_STRVIEW || b.ty == SVEC_STRVIEW {
        return (a.ty == b.ty).then_some(Ti {
            ty: SVEC_STRVIEW,
            ..out
        });
    }
    if a.ty == SVEC_DATUM || b.ty == SVEC_DATUM {
        let o = if a.ty == SVEC_DATUM { b } else { a };
        return (o.ty == SVEC_DATUM || is_numeric(o.ty) || is_int(o.ty)).then_some(Ti {
            ty: SVEC_DATUM,
            ..out
        });
    }
    if a.ty == SVEC_F64 || b.ty == SVEC_F64 {
        let o = if a.ty == SVEC_F64 { b } else { a };
        if is_numeric(o.ty) && (o.bound > LIM_TO_F64 || o.scale > MAX_F64_SCALE) {
            return None;
        }
        return Some(Ti {
            ty: SVEC_F64,
            ..out
        });
    }
    if is_numeric(a.ty) || is_numeric(b.ty) {
        let sa = if is_numeric(a.ty) { a.scale } else { 0 };
        let sb = if is_numeric(b.ty) { b.scale } else { 0 };
        out.scale = if rescale { sa.max(sb) } else { 0 };
        out.bound = if rescale {
            (a.bound * pow10_d(out.scale - sa)).max(b.bound * pow10_d(out.scale - sb))
        } else {
            a.bound.max(b.bound)
        };
        if out.bound > LIM_NUM128 {
            return None;
        }
        out.ty = numeric_type(out.bound);
        return Some(out);
    }
    if !is_int(a.ty) || !is_int(b.ty) {
        return None;
    }
    out.ty = if a.ty == SVEC_I64 || b.ty == SVEC_I64 {
        SVEC_I64
    } else {
        SVEC_I32
    };
    out.bound = a.bound.max(b.bound);
    Some(out)
}

pub(crate) unsafe fn ti_finite(n: *const CSiftVexprNode, depth: i32) -> Option<Ti> {
    // SAFETY: `n` is a valid AST node pointer.
    let t = unsafe { ti_of(n, depth) }?;
    if t.inf { None } else { Some(t) }
}

pub(crate) unsafe fn ti_of(n_ptr: *const CSiftVexprNode, depth: i32) -> Option<Ti> {
    if n_ptr.is_null() || depth > MAX_DEPTH {
        return None;
    }
    // SAFETY: `n_ptr` is non-null and valid.
    let n = unsafe { &*n_ptr };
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
            } else if n.r#type != SVEC_F64 && n.r#type != SVEC_DATUM && n.r#type != SVEC_STRVIEW {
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
            // SAFETY: `arity_ok` verified `args[0]` is non-null.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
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
                        || (is_numeric(x.ty) && x.bound <= LIM_TO_F64 && x.scale <= MAX_F64_SCALE));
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
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
            // SAFETY: `args[1]` is valid.
            let y = unsafe { ti_finite(n.args[1], depth + 1) }?;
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
            // SAFETY: `args[0]` is valid.
            t = unsafe { ti_finite(n.args[0], depth + 1) }?;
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
            let mut scale_seen = -1i32;
            let mut same_scale = true;
            for i in 0..nval {
                let idx = if n.kind == SVX_COALESCE {
                    i as usize
                } else if i < n.aux {
                    (2 * i + 1) as usize
                } else {
                    (2 * n.aux) as usize
                };
                // SAFETY: `args[idx]` is valid.
                let x = unsafe { ti_finite(n.args[idx], depth + 1) }?;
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
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_of(n.args[0], depth + 1) }?;
            if (x.ty != SVEC_I64 && x.ty != SVEC_I32) || n.aux < SVU_SECOND || n.aux > SVU_YEAR {
                return None;
            }
            Some(Ti {
                ty: SVEC_I64,
                bound: 9.3e18,
                ..t
            })
        }
        SVX_EXTRACT => {
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_of(n.args[0], depth + 1) }?;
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
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
            (x.ty == SVEC_STRVIEW).then_some(Ti {
                ty: SVEC_STRVIEW,
                ..t
            })
        }
        SVX_STR_SUBSTR => {
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
            // SAFETY: `args[1]` is valid.
            let y = unsafe { ti_finite(n.args[1], depth + 1) }?;
            if x.ty != SVEC_STRVIEW || y.ty != SVEC_I32 {
                return None;
            }
            if n.nargs == 3 {
                // SAFETY: `args[2]` is valid.
                let z = unsafe { ti_finite(n.args[2], depth + 1) }?;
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
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
            // SAFETY: `args[1]` is valid.
            let y = unsafe { ti_finite(n.args[1], depth + 1) }?;
            (x.ty == SVEC_STRVIEW && y.ty == SVEC_STRVIEW).then_some(Ti {
                ty: SVEC_STRVIEW,
                ..t
            })
        }
        SVX_JSONB_TEXT => {
            // SAFETY: `args[0]` is valid.
            let x = unsafe { ti_finite(n.args[0], depth + 1) }?;
            // SAFETY: `args[1]` is valid.
            let y = unsafe { ti_finite(n.args[1], depth + 1) }?;
            (x.ty == SVEC_DATUM && y.ty == SVEC_STRVIEW).then_some(Ti {
                ty: SVEC_STRVIEW,
                ..t
            })
        }
        _ => None,
    }
}

#[inline]
pub(crate) const fn op_of(code: u8, ty: u32, act: i32) -> CSiftVecOp {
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
pub(crate) fn set_imm(o: &mut CSiftVecOp, n: &CSiftVexprNode, ty: u32) {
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
