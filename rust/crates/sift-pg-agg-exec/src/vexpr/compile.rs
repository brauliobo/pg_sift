use crate::abi::vec::{SVEC_BOOL, SVEC_DATUM, SVEC_F64, SVEC_I32, SVEC_I64, SVEC_NUM64, SVEC_NUM128, SVEC_STRVIEW};
use crate::vexpr::types::{
    CSiftVecOp, CSiftVecOpImm, CSiftVexprNode, CSiftVexprProg, SIFT_VEXPR_MAX_MASKS, SIFT_VEXPR_MAX_OPS,
    SIFT_VEXPR_MAX_REGS, SVX_ABS, SVX_ADD, SVX_AND, SVX_BOOL_CONST, SVX_CASE, SVX_CAST, SVX_CMP, SVX_COALESCE, SVX_COL,
    SVX_CONST, SVX_DATE_TRUNC, SVX_DIV, SVX_EXTRACT, SVX_IN, SVX_IS_NOT_NULL, SVX_IS_NULL, SVX_JSONB_TEXT, SVX_MASK_IN,
    SVX_MOD, SVX_MUL, SVX_NEG, SVX_NOT, SVX_NULL, SVX_OR, SVX_STR_CONCAT, SVX_STR_MATCH, SVX_STR_SUBSTR, SVX_STR_UNARY,
    SVX_SUB, Ti, VEXPR_ABS, VEXPR_ACT_AND, VEXPR_ACT_ANDN, VEXPR_ACT_COPY, VEXPR_ACT_NOTFALSE, VEXPR_ACT_NOTVALID,
    VEXPR_ACT_UNKNOWN, VEXPR_ADD, VEXPR_BLEND, VEXPR_CAST, VEXPR_CMP, VEXPR_COPY, VEXPR_DATE_TRUNC, VEXPR_DIV,
    VEXPR_EXTRACT, VEXPR_FLAG_CONST_B, VEXPR_FLAG_DISTINCT, VEXPR_FLAG_EXPLICIT_TZ, VEXPR_FLAG_FLOAT4, VEXPR_FLAG_INT2,
    VEXPR_FLAG_NOT_IN, VEXPR_FLAG_STRICT, VEXPR_IN, VEXPR_INIT_NULL, VEXPR_IS_NULL, VEXPR_JSONB_TEXT, VEXPR_LOAD_COL,
    VEXPR_LOAD_CONST, VEXPR_LOAD_NULL, VEXPR_MASK_AND, VEXPR_MASK_BLEND, VEXPR_MASK_CMP, VEXPR_MASK_CONST,
    VEXPR_MASK_IN, VEXPR_MASK_ISNULL, VEXPR_MASK_NOT, VEXPR_MASK_OR, VEXPR_MASK_UNKNOWN, VEXPR_MAX_DEPTH, VEXPR_MOD,
    VEXPR_MUL, VEXPR_NEG, VEXPR_RESCALE, VEXPR_SKIP_IF_EMPTY, VEXPR_STR_CONCAT, VEXPR_STR_MATCH, VEXPR_STR_SUBSTR,
    VEXPR_STR_UNARY, VEXPR_SUB, VexprNode, arity_ok, is_bool_node, is_numeric, limit_get, op_of, set_imm, ti_finite,
    ti_of, unify,
};
use core::ffi::c_int;
use sift_abi::agg::{SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT};
struct Comp<'a> {
    p: &'a mut CSiftVexprProg,
    nregs: i32,
    nmasks: i32,
    depth: i32,
    fail: bool,
}
#[inline]
const fn reverse_cmp(op: i32) -> i32 {
    match op {
        SCMP_LT => SCMP_GT,
        SCMP_LE => SCMP_GE,
        SCMP_GT => SCMP_LT,
        SCMP_GE => SCMP_LE,
        _ => op,
    }
}
#[inline]
fn fits_imm(n: &CSiftVexprNode, tn: &Ti, target: &Ti) -> bool {
    n.kind == SVX_CONST
        && tn.ty == target.ty
        && (!is_numeric(tn.ty) || tn.scale == target.scale)
        && target.ty != SVEC_NUM128
        && target.ty != SVEC_DATUM
        && target.ty != SVEC_STRVIEW
        && (target.ty != SVEC_I32 || (n.i64_val >= i64::from(i32::MIN) && n.i64_val <= i64::from(i32::MAX)))
}
#[inline]
const fn orders_infinity(t: &Ti, tc: &Ti) -> bool {
    !t.inf || (t.ty == tc.ty && t.scale == tc.scale)
}
impl Comp<'_> {
    fn emit(&mut self, op: CSiftVecOp) -> i32 {
        if i64::from(self.p.n_ops) >= limit_get(c"vexpr_ops", SIFT_VEXPR_MAX_OPS as i64) {
            self.fail = true;
            return 0;
        }
        let ty = u32::from(op.r#type);
        let to = u32::from(op.type_to);
        self.p.wide |= ty == SVEC_NUM128
            || to == SVEC_NUM128
            || ty == SVEC_STRVIEW
            || to == SVEC_STRVIEW
            || ty == SVEC_DATUM
            || to == SVEC_DATUM
            || op.op >= VEXPR_STR_UNARY
            || (op.flags & (VEXPR_FLAG_INT2 | VEXPR_FLAG_FLOAT4 | VEXPR_FLAG_EXPLICIT_TZ)) != 0;
        let idx = self.p.n_ops as usize;
        self.p.ops[idx] = op;
        self.p.n_ops += 1;
        idx as i32
    }
    fn alloc_slot(cur: &mut i32, peak: &mut u8, fail: &mut bool, limit: i64, max: usize) -> i32 {
        if i64::from(*cur) >= limit {
            *fail = true;
            return (max - 1) as i32;
        }
        let id = *cur;
        *cur += 1;
        *peak = (*peak).max(*cur as u8);
        id
    }
    fn reg_alloc(&mut self) -> i32 {
        let lim = limit_get(c"vexpr_regs", SIFT_VEXPR_MAX_REGS as i64);
        Self::alloc_slot(&mut self.nregs, &mut self.p.n_regs, &mut self.fail, lim, SIFT_VEXPR_MAX_REGS)
    }
    fn mask_alloc(&mut self) -> i32 {
        let lim = limit_get(c"vexpr_masks", SIFT_VEXPR_MAX_MASKS as i64);
        Self::alloc_slot(&mut self.nmasks, &mut self.p.n_masks, &mut self.fail, lim, SIFT_VEXPR_MAX_MASKS)
    }
    fn patch_skip(&mut self, at: i32) {
        self.p.ops[at as usize].aux = i32::from(self.p.n_ops) - at - 1;
    }
    fn skip_on(&mut self, slot: i32) -> i32 {
        let mut o = op_of(VEXPR_SKIP_IF_EMPTY, SVEC_I64, 0);
        o.a = slot as u8;
        self.emit(o)
    }
    fn emit_act(&mut self, code: u8, ty: u32, dst: i32, a: i32, b: i32, act: i32) {
        let mut o = op_of(code, ty, act);
        o.dst = dst as u8;
        o.a = a as u8;
        o.b = b as u8;
        self.emit(o);
    }
    fn emit_mask_blend(&mut self, dst: i32, a: i32, mask: i32, act: i32) {
        let mut o = op_of(VEXPR_MASK_BLEND, SVEC_I64, act);
        o.dst = dst as u8;
        o.a = a as u8;
        o.c = mask as u8;
        self.emit(o);
    }
    fn emit_cast(&mut self, reg: i32, from: u32, to: u32, sf: i32, st: i32, act: i32) {
        let mut o = op_of(VEXPR_CAST, from, act);
        o.type_to = to as u8;
        o.dst = reg as u8;
        o.a = reg as u8;
        o.scale = st as i16;
        o.aux = sf;
        self.emit(o);
    }
    fn coerce(&mut self, reg: i32, from: &Ti, to: &Ti, act: i32) {
        let scale = if is_numeric(from.ty) { from.scale } else { 0 };
        let mut ty = from.ty;
        if ty == to.ty && (!is_numeric(ty) || from.scale == to.scale) {
            return;
        }
        if to.ty == SVEC_F64 || !is_numeric(to.ty) {
            self.emit_cast(reg, from.ty, to.ty, scale, 0, act);
            return;
        }
        if ty != to.ty {
            if ty == SVEC_I64 && to.ty == SVEC_NUM64 {
                self.fail = true;
            }
            self.emit_cast(reg, ty, to.ty, scale, scale, act);
            ty = to.ty;
        }
        if to.scale > scale {
            let mut o = op_of(VEXPR_RESCALE, ty, act);
            o.dst = reg as u8;
            o.a = reg as u8;
            o.aux = to.scale - scale;
            o.scale = to.scale as i16;
            self.emit(o);
        }
    }
    fn fail_reg(&mut self) -> i32 {
        self.fail = true;
        self.reg_alloc()
    }
    fn fail_mask(&mut self) -> i32 {
        self.fail = true;
        self.mask_alloc()
    }
    fn ti_or_fail(&mut self, n: Option<VexprNode<'_>>) -> Ti {
        n.and_then(|a| ti_of(a, 0)).unwrap_or_else(|| {
            self.fail = true;
            Ti::default()
        })
    }
    fn blend_branch(&mut self, arg: Option<VexprNode<'_>>, tc: &Ti, d: i32, mask: i32) {
        let ta = self.ti_or_fail(arg);
        let src = self.comp_val(arg, mask);
        self.coerce(src, &ta, tc, mask);
        let mut o = op_of(VEXPR_BLEND, tc.ty, mask);
        o.dst = d as u8;
        o.a = src as u8;
        o.c = mask as u8;
        self.emit(o);
    }
    fn comp_arith(&mut self, n: VexprNode<'_>, act: i32) -> i32 {
        let code = match n.kind {
            SVX_ADD => VEXPR_ADD,
            SVX_SUB => VEXPR_SUB,
            SVX_MUL => VEXPR_MUL,
            SVX_DIV => VEXPR_DIV,
            SVX_MOD => VEXPR_MOD,
            SVX_NEG => VEXPR_NEG,
            _ => VEXPR_ABS,
        };
        let unary = n.nargs == 1;
        let Some(mut x) = n.arg(0) else { return self.fail_reg() };
        let mut y = if unary { None } else { n.arg(1) };
        if let Some(ref mut y_node) = y
            && matches!(n.kind, SVX_ADD | SVX_MUL)
            && x.kind == SVX_CONST
            && y_node.kind != SVX_CONST
        {
            core::mem::swap(&mut x, y_node);
        }
        let (Some(res), Some(tx)) = (ti_of(n, 0), ti_of(x, 0)) else { return self.fail_reg() };
        let ty_opt = match y {
            Some(yn) => match ti_of(yn, 0) {
                Some(v) => Some(v),
                None => return self.fail_reg(),
            },
            None => None,
        };
        let mut tc = if unary {
            tx
        } else {
            let Some(u) = unify(&tx, &ty_opt.unwrap_or_default(), n.kind != SVX_MUL) else { return self.fail_reg() };
            u
        };
        if is_numeric(tc.ty) {
            tc.ty = res.ty;
        }
        let target_for = |own: &Ti| {
            let mut t = tc;
            if n.kind == SVX_MUL && is_numeric(tc.ty) {
                t.scale = if is_numeric(own.ty) { own.scale } else { 0 };
            }
            t
        };
        let (ox, oy) = (target_for(&tx), if unary { target_for(&tx) } else { target_for(&ty_opt.unwrap_or_default()) });
        let mut o = op_of(code, tc.ty, act);
        o.flags = n.flags & (VEXPR_FLAG_INT2 | VEXPR_FLAG_FLOAT4);
        o.scale = res.scale as i16;
        let d = self.comp_val(Some(x), act);
        self.coerce(d, &tx, &ox, act);
        o.dst = d as u8;
        o.a = d as u8;
        if let (Some(y_node), Some(ty_info)) = (y, ty_opt) {
            if fits_imm(&y_node, &ty_info, &oy) {
                o.flags |= VEXPR_FLAG_CONST_B;
                set_imm(&mut o, &y_node, oy.ty);
            } else {
                let b_reg = self.comp_val(Some(y_node), act);
                o.b = b_reg as u8;
                self.coerce(b_reg, &ty_info, &oy, act);
                self.nregs = d + 1;
            }
        }
        self.emit(o);
        d
    }
    fn comp_coalesce(&mut self, n: VexprNode<'_>, act: i32, tc: &Ti) -> i32 {
        let a0 = n.arg(0);
        let d = self.comp_val(a0, act);
        let m0 = self.nmasks;
        let ta = self.ti_or_fail(a0);
        self.coerce(d, &ta, tc, act);
        self.nregs = d + 1;
        for i in 1..n.nargs as usize {
            let m2 = self.mask_alloc();
            self.emit_act(VEXPR_ACT_NOTVALID, tc.ty, m2, act, d, act);
            let sk = self.skip_on(m2);
            if i == 1 {
                let mut o = op_of(VEXPR_COPY, tc.ty, act);
                o.dst = d as u8;
                o.a = d as u8;
                o.scale = tc.scale as i16;
                self.emit(o);
            }
            self.blend_branch(n.arg(i), tc, d, m2);
            self.patch_skip(sk);
            self.nregs = d + 1;
            self.nmasks = m0;
        }
        d
    }
    fn comp_case(&mut self, n: VexprNode<'_>, act: i32, tc: &Ti) -> i32 {
        let d = self.reg_alloc();
        let m0 = self.nmasks;
        let rem = self.mask_alloc();
        let mut o = op_of(VEXPR_INIT_NULL, tc.ty, act);
        o.dst = d as u8;
        o.scale = tc.scale as i16;
        self.emit(o);
        self.emit_act(VEXPR_ACT_COPY, SVEC_I64, rem, act, 0, act);
        for k in 0..n.aux {
            let sk0 = if k != 0 { self.skip_on(rem) } else { -1 };
            let cond = self.comp_bool(n.arg((2 * k) as usize), rem);
            let br = self.mask_alloc();
            self.emit_act(VEXPR_ACT_AND, SVEC_I64, br, rem, cond, act);
            let sk = self.skip_on(br);
            self.blend_branch(n.arg((2 * k + 1) as usize), tc, d, br);
            self.emit_act(VEXPR_ACT_ANDN, SVEC_I64, rem, rem, br, act);
            self.patch_skip(sk);
            if sk0 >= 0 {
                self.patch_skip(sk0);
            }
            self.nregs = d + 1;
            self.nmasks = rem + 1;
        }
        if n.flag {
            let sk = self.skip_on(rem);
            self.blend_branch(n.arg((2 * n.aux) as usize), tc, d, rem);
            self.patch_skip(sk);
        }
        self.nregs = d + 1;
        self.nmasks = m0;
        d
    }
    fn comp_val_node(&mut self, n: VexprNode<'_>, act: i32) -> i32 {
        let Some(t) = ti_of(n, 0) else { return self.fail_reg() };
        if !arity_ok(&n) {
            return self.fail_reg();
        }
        match n.kind {
            SVX_COL | SVX_CONST | SVX_NULL => {
                let d = self.reg_alloc();
                let code = match n.kind {
                    SVX_COL => VEXPR_LOAD_COL,
                    SVX_CONST => VEXPR_LOAD_CONST,
                    _ => VEXPR_LOAD_NULL,
                };
                let mut o = op_of(code, n.r#type, act);
                o.dst = d as u8;
                o.aux = n.aux;
                if n.kind == SVX_CONST {
                    set_imm(&mut o, &n, n.r#type);
                }
                o.scale = t.scale as i16;
                self.emit(o);
                d
            }
            SVX_CAST => {
                let a0 = n.arg(0);
                let d = self.comp_val(a0, act);
                let from = self.ti_or_fail(a0);
                self.coerce(d, &from, &t, act);
                d
            }
            SVX_ADD | SVX_SUB | SVX_MUL | SVX_DIV | SVX_MOD | SVX_NEG | SVX_ABS => self.comp_arith(n, act),
            SVX_COALESCE => self.comp_coalesce(n, act, &t),
            SVX_CASE => self.comp_case(n, act, &t),
            SVX_DATE_TRUNC | SVX_EXTRACT => {
                let a0 = n.arg(0);
                let d = self.comp_val(a0, act);
                let Some(ta) = a0.and_then(|a| ti_of(a, 0)) else {
                    self.fail = true;
                    return d;
                };
                let mut o = op_of(if n.kind == SVX_DATE_TRUNC { VEXPR_DATE_TRUNC } else { VEXPR_EXTRACT }, ta.ty, act);
                o.type_to = t.ty as u8;
                o.scale = t.scale as i16;
                o.dst = d as u8;
                o.a = d as u8;
                o.aux = n.aux;
                o.zone = n.zone;
                o.flags = n.flags & VEXPR_FLAG_EXPLICIT_TZ;
                self.emit(o);
                d
            }
            SVX_STR_UNARY | SVX_STR_SUBSTR | SVX_STR_CONCAT | SVX_JSONB_TEXT => {
                let d = self.comp_val(n.arg(0), act);
                let code = match n.kind {
                    SVX_STR_UNARY => VEXPR_STR_UNARY,
                    SVX_STR_SUBSTR => VEXPR_STR_SUBSTR,
                    SVX_STR_CONCAT => VEXPR_STR_CONCAT,
                    _ => VEXPR_JSONB_TEXT,
                };
                let mut o = op_of(code, SVEC_STRVIEW, act);
                o.dst = d as u8;
                o.a = d as u8;
                o.aux = n.aux;
                o.collid = n.collid;
                if n.kind == SVX_STR_CONCAT && n.flag {
                    o.flags = VEXPR_FLAG_STRICT;
                }
                if n.nargs >= 2 {
                    o.b = self.comp_val(n.arg(1), act) as u8;
                }
                if n.nargs == 3 {
                    o.c = self.comp_val(n.arg(2), act) as u8;
                    o.aux = 1;
                }
                self.nregs = d + 1;
                self.emit(o);
                d
            }
            _ => self.fail_reg(),
        }
    }
    fn comp_val(&mut self, n: Option<VexprNode<'_>>, act: i32) -> i32 {
        let Some(node) = n.filter(|_| !self.fail && self.depth < VEXPR_MAX_DEPTH) else {
            return self.fail_reg();
        };
        self.depth += 1;
        let d = self.comp_val_node(node, act);
        self.depth -= 1;
        d
    }
    fn comp_cmp(&mut self, n: VexprNode<'_>, act: i32) -> i32 {
        let (Some(mut x), Some(mut y)) = (n.arg(0), n.arg(1)) else { return self.fail_mask() };
        let mut cmp = n.aux;
        let d0 = self.nregs;
        if x.kind == SVX_CONST && y.kind != SVX_CONST {
            core::mem::swap(&mut x, &mut y);
            cmp = reverse_cmp(cmp);
        }
        let (Some(tx), Some(ty)) = (ti_of(x, 0), ti_of(y, 0)) else { return self.fail_mask() };
        let Some(tc) = unify(&tx, &ty, true) else { return self.fail_mask() };
        if !orders_infinity(&tx, &tc) || !orders_infinity(&ty, &tc) {
            return self.fail_mask();
        }
        let mut o = op_of(VEXPR_CMP, tc.ty, act);
        o.flags = if n.flag { VEXPR_FLAG_DISTINCT } else { 0 };
        o.collid = n.collid;
        let dx = self.comp_val(Some(x), act);
        self.coerce(dx, &tx, &tc, act);
        o.a = dx as u8;
        if fits_imm(&y, &ty, &tc) || (tc.ty == SVEC_STRVIEW && y.kind == SVX_CONST) {
            o.flags |= VEXPR_FLAG_CONST_B;
            set_imm(&mut o, &y, tc.ty);
        } else {
            let dy = self.comp_val(Some(y), act);
            o.b = dy as u8;
            self.coerce(dy, &ty, &tc, act);
        }
        self.nregs = d0;
        let ms = self.mask_alloc();
        o.dst = ms as u8;
        o.aux = cmp;
        self.emit(o);
        ms
    }
    fn comp_bool_case(&mut self, n: VexprNode<'_>, act: i32) -> i32 {
        let res = self.mask_alloc();
        let rem = self.mask_alloc();
        self.emit_act(VEXPR_MASK_UNKNOWN, SVEC_I64, res, 0, 0, act);
        self.emit_act(VEXPR_ACT_COPY, SVEC_I64, rem, act, 0, act);
        for k in 0..n.aux {
            let sk0 = if k != 0 { self.skip_on(rem) } else { -1 };
            let cond = self.comp_bool(n.arg((2 * k) as usize), rem);
            let br = self.mask_alloc();
            self.emit_act(VEXPR_ACT_AND, SVEC_I64, br, rem, cond, act);
            let sk = self.skip_on(br);
            let val = self.comp_bool(n.arg((2 * k + 1) as usize), br);
            self.emit_mask_blend(res, val, br, act);
            self.emit_act(VEXPR_ACT_ANDN, SVEC_I64, rem, rem, br, act);
            self.patch_skip(sk);
            if sk0 >= 0 {
                self.patch_skip(sk0);
            }
            self.nmasks = rem + 1;
        }
        if n.flag {
            let sk = self.skip_on(rem);
            let val = self.comp_bool(n.arg((2 * n.aux) as usize), rem);
            self.emit_mask_blend(res, val, rem, act);
            self.patch_skip(sk);
        }
        self.nmasks = res + 1;
        res
    }
    fn comp_bool_node(&mut self, n: VexprNode<'_>, act: i32) -> i32 {
        if !arity_ok(&n) {
            return self.fail_mask();
        }
        match n.kind {
            SVX_CMP => {
                if n.arg(0).is_none_or(|a0| a0.r#type != SVEC_BOOL) {
                    return self.comp_cmp(n, act);
                }
                let ms = self.comp_bool(n.arg(0), act);
                let mut o = op_of(VEXPR_MASK_CMP, SVEC_BOOL, act);
                o.dst = ms as u8;
                o.a = ms as u8;
                o.b = self.comp_bool(n.arg(1), act) as u8;
                o.flags = if n.flag { VEXPR_FLAG_DISTINCT } else { 0 };
                o.aux = n.aux;
                self.emit(o);
                self.nmasks = ms + 1;
                ms
            }
            SVX_STR_MATCH => {
                let mut o = op_of(VEXPR_STR_MATCH, SVEC_STRVIEW, act);
                let reg = self.comp_val(n.arg(0), act);
                o.a = reg as u8;
                self.nregs = reg;
                let ms = self.mask_alloc();
                o.dst = ms as u8;
                o.imm = CSiftVecOpImm { ext: n.ext };
                o.collid = n.collid;
                o.flags = n.flags;
                self.emit(o);
                ms
            }
            SVX_IN => {
                let Some(t) = n.arg(0).and_then(|a0| ti_of(a0, 0)).filter(|t| orders_infinity(t, t)) else {
                    return self.fail_mask();
                };
                let mut o = op_of(VEXPR_IN, t.ty, act);
                let reg = self.comp_val(n.arg(0), act);
                o.a = reg as u8;
                self.nregs = reg;
                let ms = self.mask_alloc();
                o.dst = ms as u8;
                o.imm = CSiftVecOpImm { set: n.set };
                o.flags = if n.flag { VEXPR_FLAG_NOT_IN } else { 0 };
                self.emit(o);
                ms
            }
            SVX_AND | SVX_OR => {
                let is_and = n.kind == SVX_AND;
                let ms = self.comp_bool(n.arg(0), act);
                let mact = self.mask_alloc();
                let act_op =
                    if is_and { if n.flag { VEXPR_ACT_AND } else { VEXPR_ACT_NOTFALSE } } else { VEXPR_ACT_ANDN };
                self.emit_act(act_op, SVEC_I64, mact, act, ms, act);
                let sk = self.skip_on(mact);
                let _ = self.comp_bool(n.arg(1), mact);
                self.emit_act(if is_and { VEXPR_MASK_AND } else { VEXPR_MASK_OR }, SVEC_I64, ms, ms, mact + 1, act);
                self.patch_skip(sk);
                self.nmasks = ms + 1;
                ms
            }
            SVX_NOT => {
                let ms = self.comp_bool(n.arg(0), act);
                self.emit_act(VEXPR_MASK_NOT, SVEC_I64, ms, ms, 0, act);
                ms
            }
            SVX_IS_NULL | SVX_IS_NOT_NULL => {
                let a0 = n.arg(0);
                let b = a0.is_some_and(|a| is_bool_node(&a));
                let src = if b { self.comp_bool(a0, act) } else { self.comp_val(a0, act) };
                if !b {
                    self.nregs = src;
                }
                let ms = if b { src } else { self.mask_alloc() };
                let mut o = op_of(if b { VEXPR_MASK_ISNULL } else { VEXPR_IS_NULL }, SVEC_I64, act);
                o.dst = ms as u8;
                o.a = src as u8;
                o.aux = i32::from(n.kind == SVX_IS_NOT_NULL);
                self.emit(o);
                ms
            }
            SVX_MASK_IN | SVX_BOOL_CONST => {
                let ms = self.mask_alloc();
                let mut o = op_of(if n.kind == SVX_MASK_IN { VEXPR_MASK_IN } else { VEXPR_MASK_CONST }, SVEC_I64, act);
                o.dst = ms as u8;
                o.aux = if n.kind == SVX_MASK_IN {
                    n.aux
                } else if n.aux != 0 {
                    -1
                } else {
                    i32::from(n.flag)
                };
                self.emit(o);
                ms
            }
            SVX_CASE | SVX_COALESCE => {
                if n.r#type != SVEC_BOOL {
                    return self.fail_mask();
                }
                if n.kind == SVX_CASE {
                    return self.comp_bool_case(n, act);
                }
                let res = self.comp_bool(n.arg(0), act);
                self.nmasks = res + 1;
                for i in 1..n.nargs as usize {
                    let mact = self.mask_alloc();
                    self.emit_act(VEXPR_ACT_UNKNOWN, SVEC_I64, mact, act, res, act);
                    let sk = self.skip_on(mact);
                    let val = self.comp_bool(n.arg(i), mact);
                    self.emit_mask_blend(res, val, mact, act);
                    self.patch_skip(sk);
                    self.nmasks = res + 1;
                }
                res
            }
            _ => self.fail_mask(),
        }
    }
    fn comp_bool(&mut self, n: Option<VexprNode<'_>>, act: i32) -> i32 {
        let Some(node) = n.filter(|_| !self.fail && self.depth < VEXPR_MAX_DEPTH) else {
            return self.fail_mask();
        };
        self.depth += 1;
        let ms = self.comp_bool_node(node, act);
        self.depth -= 1;
        ms
    }
}
pub fn sift_vexpr_value_type(node: VexprNode<'_>) -> Option<(u32, c_int)> {
    let t = ti_of(node, 0)?;
    orders_infinity(&t, &t).then_some((t.ty, t.scale))
}
pub unsafe extern "C" fn sift_vexpr_compile(root: *const CSiftVexprNode, out: *mut CSiftVexprProg) -> bool {
    // SAFETY: caller passes valid `root` tree and writable `out` program buffer.
    let (Some(root_node), Some(prog)) = (unsafe { VexprNode::from_raw(root) }, unsafe {
        if out.is_null() {
            None
        } else {
            sift_pg_base::guard::opt_slice_mut(out.cast::<u8>(), size_of::<CSiftVexprProg>()).fill(0);
            Some(&mut *out)
        }
    }) else {
        return false;
    };
    prog.n_masks = 1;
    prog.out_is_bool = is_bool_node(&root_node);
    let t = if prog.out_is_bool {
        Ti { ty: SVEC_BOOL, scale: 0, bound: 0.0, inf: false }
    } else {
        let Some(ft) = ti_finite(root_node, 0) else {
            return false;
        };
        ft
    };
    let mut c = Comp { p: prog, nregs: 0, nmasks: 1, depth: 0, fail: false };
    let out_slot = if c.p.out_is_bool { c.comp_bool(Some(root_node), 0) } else { c.comp_val(Some(root_node), 0) };
    let failed = c.fail;
    prog.out = out_slot as u8;
    prog.out_type = t.ty;
    prog.out_scale = t.scale as i16;
    !failed
}
