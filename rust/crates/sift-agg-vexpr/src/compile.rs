//! Compiler from [`VexprNode`] expression ASTs to [`VexprProg`] bytecode for
//! the 16-register / 16-mask 3VL VM.
//!
//! Emits exact liveness masks (`ActAnd`, `ActAndNot`, `ActNotFalse`,
//! `ActNotValid`, `ActUnknown`) and `SkipIfEmpty` short-circuit jumps so
//! PostgreSQL's short-circuit and row-major error semantics are preserved.

use sift_host::SiftError;
use sift_vec::VecTag;

use crate::ir::{
    VEXPR_MAX_MASKS, VEXPR_MAX_OPS, VEXPR_MAX_REGS, VecImm, VecOp, VecOpCode, VexprNode, VexprProg,
    VopFlags,
};

struct Compiler {
    ops: Vec<VecOp>,
    reg_used: u16,
    mask_used: u16,
    max_regs: u8,
    max_masks: u8,
    wide: bool,
}

impl Compiler {
    fn new() -> Self {
        Self {
            ops: Vec::new(),
            reg_used: 0,
            // Mask slot 0 holds the incoming batch active mask.
            mask_used: 1,
            max_regs: 0,
            max_masks: 1,
            wide: false,
        }
    }

    fn alloc_reg(&mut self) -> Result<u8, SiftError> {
        for r in 0..VEXPR_MAX_REGS {
            if (self.reg_used & (1u16 << r)) == 0 {
                self.reg_used |= 1u16 << r;
                self.max_regs = self.max_regs.max((r + 1) as u8);
                return Ok(r as u8);
            }
        }
        Err(SiftError::limit(
            "vexpr exceeded 16 value registers",
            "Simplify the expression or fall back to PostgreSQL evaluation.",
        ))
    }

    fn free_reg(&mut self, r: u8) {
        self.reg_used &= !(1u16 << r);
    }

    fn alloc_mask(&mut self) -> Result<u8, SiftError> {
        for m in 0..VEXPR_MAX_MASKS {
            if (self.mask_used & (1u16 << m)) == 0 {
                self.mask_used |= 1u16 << m;
                self.max_masks = self.max_masks.max((m + 1) as u8);
                return Ok(m as u8);
            }
        }
        Err(SiftError::limit(
            "vexpr exceeded 16 mask slots",
            "Simplify nested boolean/CASE logic or fall back to PostgreSQL evaluation.",
        ))
    }

    fn free_mask(&mut self, m: u8) {
        if m != 0 {
            self.mask_used &= !(1u16 << m);
        }
    }

    fn emit(&mut self, op: VecOp) -> Result<usize, SiftError> {
        if self.ops.len() >= VEXPR_MAX_OPS {
            return Err(SiftError::limit(
                "vexpr exceeded 1024 bytecode operations",
                "Fall back to PostgreSQL expression evaluation.",
            ));
        }
        let idx = self.ops.len();
        self.ops.push(op);
        Ok(idx)
    }

    fn emit_skip_if_empty(&mut self, act_slot: u8) -> Result<usize, SiftError> {
        let mut op = VecOp::new(VecOpCode::SkipIfEmpty, act_slot);
        op.a = act_slot;
        self.emit(op)
    }

    fn patch_skip(&mut self, skip_idx: usize) {
        let dist = self.ops.len().saturating_sub(skip_idx + 1) as i32;
        self.ops[skip_idx].aux = dist;
    }

    fn note_ty(&mut self, ty: VecTag) {
        if matches!(ty, VecTag::Num128 | VecTag::Str) {
            self.wide = true;
        }
    }

    fn compile_val(&mut self, node: &VexprNode, act: u8) -> Result<u8, SiftError> {
        match node {
            VexprNode::Col {
                col_idx,
                ty,
                scale,
                flags,
            } => {
                self.note_ty(*ty);
                let dst = self.alloc_reg()?;
                let mut op = VecOp::new(VecOpCode::LoadCol, act);
                op.dst = dst;
                op.ty = *ty;
                op.scale = *scale;
                op.aux = *col_idx as i32;
                op.flags = *flags;
                self.emit(op)?;
                Ok(dst)
            }
            VexprNode::ConstI32(v) => {
                self.emit_const(VecTag::I32, 0, VecImm::I64(i64::from(*v)), act)
            }
            VexprNode::ConstI64(v) => self.emit_const(VecTag::I64, 0, VecImm::I64(*v), act),
            VexprNode::ConstF64(v) => self.emit_const(VecTag::F64, 0, VecImm::F64(*v), act),
            VexprNode::ConstNum64 { val, scale } => {
                self.emit_const(VecTag::Num64, *scale, VecImm::I64(*val), act)
            }
            VexprNode::ConstNum128 { val, scale } => {
                self.emit_const(VecTag::Num128, *scale, VecImm::I128(*val), act)
            }
            VexprNode::ConstStr(bytes) => {
                self.emit_const(VecTag::Str, 0, VecImm::Str(bytes.clone()), act)
            }
            VexprNode::Null { ty, scale } => {
                self.note_ty(*ty);
                let dst = self.alloc_reg()?;
                let mut op = VecOp::new(VecOpCode::LoadNull, act);
                op.dst = dst;
                op.ty = *ty;
                op.scale = *scale;
                self.emit(op)?;
                Ok(dst)
            }
            VexprNode::Cast {
                expr,
                ty_to,
                scale_to,
                zone,
                flags,
            } => {
                let (ty_from, scale_from) = expr.value_type();
                self.note_ty(ty_from);
                self.note_ty(*ty_to);
                let src = self.compile_val(expr, act)?;
                let mut op = VecOp::new(VecOpCode::Cast, act);
                op.dst = src;
                op.a = src;
                op.ty = ty_from;
                op.ty_to = *ty_to;
                op.scale = if *ty_to == VecTag::F64 {
                    scale_from
                } else {
                    *scale_to
                };
                op.aux = i32::from(*scale_to) - i32::from(scale_from);
                op.zone = zone.clone();
                op.flags = *flags;
                self.emit(op)?;
                Ok(src)
            }
            VexprNode::Unary {
                op: opcode,
                expr,
                ty,
                scale,
                flags,
            } => {
                self.note_ty(*ty);
                let a = self.compile_val(expr, act)?;
                let mut op = VecOp::new(*opcode, act);
                op.dst = a;
                op.a = a;
                op.ty = *ty;
                op.scale = *scale;
                op.flags = *flags;
                self.emit(op)?;
                Ok(a)
            }
            VexprNode::Binary {
                op: opcode,
                lhs,
                rhs,
                ty,
                scale,
                flags,
            } => {
                self.note_ty(*ty);
                let a = self.compile_val(lhs, act)?;
                let b = self.compile_val(rhs, act)?;
                let mut op = VecOp::new(*opcode, act);
                op.dst = a;
                op.a = a;
                op.b = b;
                op.ty = *ty;
                op.scale = *scale;
                op.flags = *flags;
                self.emit(op)?;
                self.free_reg(b);
                Ok(a)
            }
            VexprNode::Coalesce { args, ty, scale } => {
                self.compile_coalesce_val(args, *ty, *scale, act)
            }
            VexprNode::Case {
                whens,
                else_expr,
                ty,
                scale,
            } => self.compile_case_val(whens, else_expr.as_deref(), *ty, *scale, act),
            VexprNode::DateTrunc { unit, expr, zone } => {
                let a = self.compile_val(expr, act)?;
                let mut op = VecOp::new(VecOpCode::DateTrunc, act);
                op.dst = a;
                op.a = a;
                op.ty = VecTag::I64;
                op.aux = *unit as i32;
                op.zone = zone.clone();
                self.emit(op)?;
                Ok(a)
            }
            VexprNode::Extract {
                field,
                expr,
                is_date,
                zone,
            } => {
                let a = self.compile_val(expr, act)?;
                let ty_to = if field.is_wide(*is_date) {
                    VecTag::Num128
                } else {
                    VecTag::Num64
                };
                self.note_ty(ty_to);
                let mut op = VecOp::new(VecOpCode::Extract, act);
                op.dst = a;
                op.a = a;
                op.ty = if *is_date { VecTag::I32 } else { VecTag::I64 };
                op.ty_to = ty_to;
                op.scale = field.scale(*is_date);
                op.aux = *field as i32;
                op.zone = zone.clone();
                self.emit(op)?;
                Ok(a)
            }
            VexprNode::StrUnary { op: sop, expr } => {
                self.note_ty(VecTag::Str);
                let a = self.compile_val(expr, act)?;
                let mut op = VecOp::new(VecOpCode::StrUnary, act);
                op.dst = a;
                op.a = a;
                op.ty = VecTag::Str;
                op.aux = *sop as i32;
                self.emit(op)?;
                Ok(a)
            }
            VexprNode::StrSubstr { text, start, count } => {
                self.note_ty(VecTag::Str);
                let a = self.compile_val(text, act)?;
                let b = self.compile_val(start, act)?;
                let c = match count {
                    Some(cnt) => Some(self.compile_val(cnt, act)?),
                    None => None,
                };
                let mut op = VecOp::new(VecOpCode::StrSubstr, act);
                op.dst = a;
                op.a = a;
                op.b = b;
                op.c = c.unwrap_or(0);
                op.aux = i32::from(c.is_some());
                op.ty = VecTag::Str;
                self.emit(op)?;
                if let Some(cr) = c {
                    self.free_reg(cr);
                }
                self.free_reg(b);
                Ok(a)
            }
            VexprNode::StrConcat { lhs, rhs, strict } => {
                self.note_ty(VecTag::Str);
                let a = self.compile_val(lhs, act)?;
                let b = self.compile_val(rhs, act)?;
                let mut op = VecOp::new(VecOpCode::StrConcat, act);
                op.dst = a;
                op.a = a;
                op.b = b;
                op.ty = VecTag::Str;
                if *strict {
                    op.flags = op.flags.with(VopFlags::STRICT);
                }
                self.emit(op)?;
                self.free_reg(b);
                Ok(a)
            }
            VexprNode::JsonbText { doc, key } => {
                self.note_ty(VecTag::Str);
                let a = self.compile_val(doc, act)?;
                let b = self.compile_val(key, act)?;
                let mut op = VecOp::new(VecOpCode::JsonbText, act);
                op.dst = a;
                op.a = a;
                op.b = b;
                op.ty = VecTag::Str;
                self.emit(op)?;
                self.free_reg(b);
                Ok(a)
            }
            _ => Err(SiftError::InvalidParam {
                msg: "expected value expression node, got boolean node".to_owned(),
            }),
        }
    }

    fn emit_const(
        &mut self,
        ty: VecTag,
        scale: i16,
        imm: VecImm,
        act: u8,
    ) -> Result<u8, SiftError> {
        self.note_ty(ty);
        let dst = self.alloc_reg()?;
        let mut op = VecOp::new(VecOpCode::LoadConst, act);
        op.dst = dst;
        op.ty = ty;
        op.scale = scale;
        op.imm = imm;
        self.emit(op)?;
        Ok(dst)
    }

    fn emit_short_circuit_bool(
        &mut self,
        lhs: &VexprNode,
        rhs: &VexprNode,
        gate_op: VecOpCode,
        comb_op: VecOpCode,
        act: u8,
    ) -> Result<u8, SiftError> {
        let a = self.compile_bool(lhs, act)?;
        let rhs_act = self.alloc_mask()?;
        let mut gate = VecOp::new(gate_op, act);
        gate.dst = rhs_act;
        gate.a = act;
        gate.b = a;
        self.emit(gate)?;

        let skip = self.emit_skip_if_empty(rhs_act)?;
        let b = self.compile_bool(rhs, rhs_act)?;
        let mut comb = VecOp::new(comb_op, rhs_act);
        comb.dst = a;
        comb.a = a;
        comb.b = b;
        self.emit(comb)?;
        self.free_mask(b);
        self.patch_skip(skip);
        self.free_mask(rhs_act);
        Ok(a)
    }

    fn emit_blend(
        &mut self,
        is_bool: bool,
        dst: u8,
        src: u8,
        mask: u8,
        ty: VecTag,
        scale: i16,
    ) -> Result<(), SiftError> {
        let mut op = VecOp::new(
            if is_bool {
                VecOpCode::MaskBlend
            } else {
                VecOpCode::Blend
            },
            mask,
        );
        op.dst = dst;
        op.a = src;
        op.c = mask;
        op.ty = ty;
        op.scale = scale;
        self.emit(op)?;
        Ok(())
    }

    fn emit_coalesce_tail<F>(
        &mut self,
        rest: &[VexprNode],
        dst: u8,
        gate_op: VecOpCode,
        act: u8,
        mut emit_one: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(&mut Self, &VexprNode, u8) -> Result<(), SiftError>,
    {
        let rem = self.alloc_mask()?;
        for arg in rest {
            let mut g = VecOp::new(gate_op, act);
            g.dst = rem;
            g.a = act;
            g.b = dst;
            self.emit(g)?;
            let skip = self.emit_skip_if_empty(rem)?;
            emit_one(self, arg, rem)?;
            self.patch_skip(skip);
        }
        self.free_mask(rem);
        Ok(())
    }

    fn compile_coalesce_val(
        &mut self,
        args: &[VexprNode],
        ty: VecTag,
        scale: i16,
        act: u8,
    ) -> Result<u8, SiftError> {
        self.note_ty(ty);
        if args.is_empty() {
            return self.compile_val(&VexprNode::Null { ty, scale }, act);
        }
        let first = self.compile_val(&args[0], act)?;
        if args.len() == 1 {
            return Ok(first);
        }
        let dst = self.alloc_reg()?;
        let mut copy_op = VecOp::new(VecOpCode::Copy, act);
        copy_op.dst = dst;
        copy_op.a = first;
        copy_op.ty = ty;
        copy_op.scale = scale;
        self.emit(copy_op)?;
        self.free_reg(first);

        self.emit_coalesce_tail(
            &args[1..],
            dst,
            VecOpCode::ActNotValid,
            act,
            |c, arg, rem| {
                let v = c.compile_val(arg, rem)?;
                c.emit_blend(false, dst, v, rem, ty, scale)?;
                c.free_reg(v);
                Ok(())
            },
        )?;
        Ok(dst)
    }

    fn compile_case_branches<F>(
        &mut self,
        whens: &[(VexprNode, VexprNode)],
        else_expr: Option<&VexprNode>,
        act: u8,
        mut emit_branch: F,
    ) -> Result<(), SiftError>
    where
        F: FnMut(&mut Self, &VexprNode, u8) -> Result<(), SiftError>,
    {
        let rem = self.alloc_mask()?;
        let mut ac = VecOp::new(VecOpCode::ActCopy, act);
        ac.dst = rem;
        ac.a = act;
        self.emit(ac)?;

        let hit = self.alloc_mask()?;
        for (cond, then_expr) in whens {
            let skip_rem = self.emit_skip_if_empty(rem)?;
            let cm = self.compile_bool(cond, rem)?;
            let mut take = VecOp::new(VecOpCode::ActAnd, rem);
            take.dst = hit;
            take.a = rem;
            take.b = cm;
            self.emit(take)?;

            let skip_then = self.emit_skip_if_empty(hit)?;
            emit_branch(self, then_expr, hit)?;
            self.patch_skip(skip_then);

            let mut drop_taken = VecOp::new(VecOpCode::ActAndNot, rem);
            drop_taken.dst = rem;
            drop_taken.a = rem;
            drop_taken.b = hit;
            self.emit(drop_taken)?;
            self.free_mask(cm);
            self.patch_skip(skip_rem);
        }
        self.free_mask(hit);

        if let Some(el) = else_expr {
            let skip = self.emit_skip_if_empty(rem)?;
            emit_branch(self, el, rem)?;
            self.patch_skip(skip);
        }
        self.free_mask(rem);
        Ok(())
    }

    fn compile_case_val(
        &mut self,
        whens: &[(VexprNode, VexprNode)],
        else_expr: Option<&VexprNode>,
        ty: VecTag,
        scale: i16,
        act: u8,
    ) -> Result<u8, SiftError> {
        self.note_ty(ty);
        let dst = self.alloc_reg()?;
        let mut init = VecOp::new(VecOpCode::InitNull, act);
        init.dst = dst;
        init.ty = ty;
        init.scale = scale;
        self.emit(init)?;

        self.compile_case_branches(whens, else_expr, act, |c, expr, branch_act| {
            let v = c.compile_val(expr, branch_act)?;
            c.emit_blend(false, dst, v, branch_act, ty, scale)?;
            c.free_reg(v);
            Ok(())
        })?;
        Ok(dst)
    }

    fn compile_bool(&mut self, node: &VexprNode, act: u8) -> Result<u8, SiftError> {
        match node {
            VexprNode::BoolConst(val) => {
                let dst = self.alloc_mask()?;
                let mut op = VecOp::new(VecOpCode::MaskConst, act);
                op.dst = dst;
                op.aux = match val {
                    Some(true) => 1,
                    Some(false) => 0,
                    None => -1,
                };
                self.emit(op)?;
                Ok(dst)
            }
            VexprNode::MaskIn(idx) => {
                let dst = self.alloc_mask()?;
                let mut op = VecOp::new(VecOpCode::MaskIn, act);
                op.dst = dst;
                op.aux = *idx as i32;
                self.emit(op)?;
                Ok(dst)
            }
            VexprNode::Cmp {
                op: cmp_op,
                lhs,
                rhs,
                distinct,
            } => {
                let is_bool = lhs.is_bool() && rhs.is_bool();
                let (dst, a, b, ty) = if is_bool {
                    let a = self.compile_bool(lhs, act)?;
                    let b = self.compile_bool(rhs, act)?;
                    (a, a, b, VecTag::Bool)
                } else {
                    let (ty, _) = lhs.value_type();
                    let a = self.compile_val(lhs, act)?;
                    let b = self.compile_val(rhs, act)?;
                    (self.alloc_mask()?, a, b, ty)
                };
                let mut op = VecOp::new(
                    if is_bool {
                        VecOpCode::MaskCmp
                    } else {
                        VecOpCode::Cmp
                    },
                    act,
                );
                op.dst = dst;
                op.a = a;
                op.b = b;
                op.ty = ty;
                op.aux = *cmp_op as i32;
                if *distinct {
                    op.flags = op.flags.with(VopFlags::DISTINCT);
                }
                self.emit(op)?;
                if is_bool {
                    self.free_mask(b);
                } else {
                    self.free_reg(b);
                    self.free_reg(a);
                }
                Ok(dst)
            }
            VexprNode::In { expr, set, not_in } => {
                let (ty, _) = expr.value_type();
                let a = self.compile_val(expr, act)?;
                let dst = self.alloc_mask()?;
                let mut op = VecOp::new(VecOpCode::In, act);
                op.dst = dst;
                op.a = a;
                op.ty = ty;
                op.imm = VecImm::InSet(set.clone());
                if *not_in {
                    op.flags = op.flags.with(VopFlags::NOT_IN);
                }
                self.emit(op)?;
                self.free_reg(a);
                Ok(dst)
            }
            VexprNode::And {
                lhs,
                rhs,
                top_level,
            } => self.emit_short_circuit_bool(
                lhs,
                rhs,
                if *top_level {
                    VecOpCode::ActAnd
                } else {
                    VecOpCode::ActNotFalse
                },
                VecOpCode::MaskAnd,
                act,
            ),
            VexprNode::Or { lhs, rhs } => {
                self.emit_short_circuit_bool(lhs, rhs, VecOpCode::ActAndNot, VecOpCode::MaskOr, act)
            }
            VexprNode::Not(inner) => {
                let a = self.compile_bool(inner, act)?;
                let mut op = VecOp::new(VecOpCode::MaskNot, act);
                op.dst = a;
                op.a = a;
                self.emit(op)?;
                Ok(a)
            }
            VexprNode::IsNull { expr, negated } => {
                if expr.is_bool() {
                    let a = self.compile_bool(expr, act)?;
                    let mut op = VecOp::new(VecOpCode::MaskIsNull, act);
                    op.dst = a;
                    op.a = a;
                    op.aux = i32::from(*negated);
                    self.emit(op)?;
                    return Ok(a);
                }
                let (ty, _) = expr.value_type();
                let a = self.compile_val(expr, act)?;
                let dst = self.alloc_mask()?;
                let mut op = VecOp::new(VecOpCode::IsNull, act);
                op.dst = dst;
                op.a = a;
                op.ty = ty;
                op.aux = i32::from(*negated);
                self.emit(op)?;
                self.free_reg(a);
                Ok(dst)
            }
            VexprNode::StrMatch {
                expr,
                pattern,
                negate,
            } => {
                let a = self.compile_val(expr, act)?;
                let dst = self.alloc_mask()?;
                let mut op = VecOp::new(VecOpCode::StrMatch, act);
                op.dst = dst;
                op.a = a;
                op.ty = VecTag::Str;
                op.imm = VecImm::Like(pattern.clone());
                if *negate {
                    op.flags = op.flags.with(VopFlags::NEGATE);
                }
                self.emit(op)?;
                self.free_reg(a);
                Ok(dst)
            }
            VexprNode::Coalesce { args, .. } => self.compile_coalesce_bool(args, act),
            VexprNode::Case {
                whens, else_expr, ..
            } => self.compile_case_bool(whens, else_expr.as_deref(), act),
            _ => Err(SiftError::InvalidParam {
                msg: "expected boolean expression node, got value node".to_owned(),
            }),
        }
    }

    fn compile_coalesce_bool(&mut self, args: &[VexprNode], act: u8) -> Result<u8, SiftError> {
        if args.is_empty() {
            return self.compile_bool(&VexprNode::BoolConst(None), act);
        }
        let dst = self.compile_bool(&args[0], act)?;
        self.emit_coalesce_tail(
            &args[1..],
            dst,
            VecOpCode::ActUnknown,
            act,
            |c, arg, rem| {
                let b = c.compile_bool(arg, rem)?;
                c.emit_blend(true, dst, b, rem, VecTag::Bool, 0)?;
                c.free_mask(b);
                Ok(())
            },
        )?;
        Ok(dst)
    }

    fn compile_case_bool(
        &mut self,
        whens: &[(VexprNode, VexprNode)],
        else_expr: Option<&VexprNode>,
        act: u8,
    ) -> Result<u8, SiftError> {
        let dst = self.alloc_mask()?;
        let mut init = VecOp::new(VecOpCode::MaskUnknown, act);
        init.dst = dst;
        self.emit(init)?;

        self.compile_case_branches(whens, else_expr, act, |c, expr, branch_act| {
            let v = c.compile_bool(expr, branch_act)?;
            c.emit_blend(true, dst, v, branch_act, VecTag::Bool, 0)?;
            c.free_mask(v);
            Ok(())
        })?;
        Ok(dst)
    }
}

/// Compiles a [`VexprNode`] AST into a [`VexprProg`] ready for [`crate::vm::VexprCtx::eval`].
pub fn compile_vexpr(root: &VexprNode) -> Result<VexprProg, SiftError> {
    let mut c = Compiler::new();
    let out_is_bool = root.is_bool();
    let (out_type, out_scale) = root.value_type();
    let out = if out_is_bool {
        c.compile_bool(root, 0)?
    } else {
        c.compile_val(root, 0)?
    };
    Ok(VexprProg {
        ops: c.ops,
        n_regs: c.max_regs,
        n_masks: c.max_masks,
        out_is_bool,
        wide: c.wide,
        out,
        out_type,
        out_scale,
    })
}
