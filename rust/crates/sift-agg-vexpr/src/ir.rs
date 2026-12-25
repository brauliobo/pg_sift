//! Intermediate representation (`VexprNode`, `VecOp`, `VexprProg`) for the
//! 16-register / 16-mask 3VL expression virtual machine.
//!
//! Mirrors `src/agg/vexpr/vexpr.h`.

use sift_shred::LikePattern;
use sift_vec::{InSet, PredOp, VecTag};

use crate::cal::{VxField, VxUnit, ZoneOff};

/// Maximum value registers in a `VexprCtx` (`SIFT_VEXPR_MAX_REGS`).
pub const VEXPR_MAX_REGS: usize = 16;
/// Maximum 3VL boolean/liveness mask slots (`SIFT_VEXPR_MAX_MASKS`).
pub const VEXPR_MAX_MASKS: usize = 16;
/// Maximum operations per compiled program (`SIFT_VEXPR_MAX_OPS`).
pub const VEXPR_MAX_OPS: usize = 1024;
/// Maximum arguments per multi-arg node (`SIFT_VEXPR_MAX_ARGS`).
pub const VEXPR_MAX_ARGS: usize = 255;

/// Bitflags modifying a [`VecOp`] (`VOP_FLAG_*` in `src/agg/vexpr/vexpr.h`).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Hash)]
pub struct VopFlags(pub u16);

impl VopFlags {
    pub const NONE: Self = Self(0);
    pub const CONST_B: u16 = 1;
    pub const DISTINCT: u16 = 2;
    pub const NOT_IN: u16 = 4;
    pub const INT2: u16 = 8;
    pub const FLOAT4: u16 = 16;
    pub const STRICT: u16 = 32;
    pub const NEGATE: u16 = 64;
    pub const ICASE: u16 = 128;
    pub const REGEX: u16 = 256;
    pub const EXPLICIT_TZ: u16 = 512;

    #[inline]
    pub const fn contains(self, bit: u16) -> bool {
        (self.0 & bit) != 0
    }

    #[inline]
    pub const fn with(self, bit: u16) -> Self {
        Self(self.0 | bit)
    }
}

/// Opcode executed by the 3VL register VM (`SiftVecOpCode`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum VecOpCode {
    LoadCol = 0,
    LoadConst = 1,
    LoadNull = 2,
    Cast = 3,
    Add = 4,
    Sub = 5,
    Mul = 6,
    Div = 7,
    Mod = 8,
    Neg = 9,
    Abs = 10,
    Cmp = 11,
    In = 12,
    IsNull = 13,
    MaskAnd = 14,
    MaskOr = 15,
    MaskNot = 16,
    MaskIn = 17,
    MaskConst = 18,
    MaskCmp = 19,
    MaskIsNull = 20,
    MaskUnknown = 21,
    MaskBlend = 22,
    InitNull = 23,
    Copy = 24,
    Blend = 25,
    ActCopy = 26,
    ActAnd = 27,
    ActAndNot = 28,
    ActNotFalse = 29,
    ActNotValid = 30,
    ActUnknown = 31,
    SkipIfEmpty = 32,
    Rescale = 33,
    DateTrunc = 34,
    Extract = 35,
    StrUnary = 36,
    StrSubstr = 37,
    StrConcat = 38,
    JsonbText = 39,
    StrMatch = 40,
}

/// Immediate operand carried by a [`VecOp`].
#[derive(Clone, Debug)]
pub enum VecImm {
    None,
    I64(i64),
    I128(i128),
    F64(f64),
    Str(Vec<u8>),
    InSet(InSet),
    Like(LikePattern),
}

/// Single instruction in a compiled [`VexprProg`].
#[derive(Clone, Debug)]
pub struct VecOp {
    pub op: VecOpCode,
    pub ty: VecTag,
    pub ty_to: VecTag,
    pub dst: u8,
    pub a: u8,
    pub b: u8,
    pub c: u8,
    pub act: u8,
    pub flags: VopFlags,
    pub scale: i16,
    pub aux: i32,
    pub imm: VecImm,
    pub zone: Option<ZoneOff>,
}

impl VecOp {
    pub fn new(op: VecOpCode, act: u8) -> Self {
        Self {
            op,
            ty: VecTag::I64,
            ty_to: VecTag::I64,
            dst: 0,
            a: 0,
            b: 0,
            c: 0,
            act,
            flags: VopFlags::NONE,
            scale: 0,
            aux: 0,
            imm: VecImm::None,
            zone: None,
        }
    }
}

/// Compiled 3VL register VM program (`SiftVexprProg`).
#[derive(Clone, Debug)]
pub struct VexprProg {
    pub ops: Vec<VecOp>,
    pub n_regs: u8,
    pub n_masks: u8,
    pub out_is_bool: bool,
    pub wide: bool,
    pub out: u8,
    pub out_type: VecTag,
    pub out_scale: i16,
}

/// Unary string transformation (`SVX_STR_UNARY`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum StrUnaryOp {
    Lower = 0,
    Upper = 1,
}

/// High-level expression AST compiled into a [`VexprProg`] by [`crate::compile::compile_vexpr`].
#[derive(Clone, Debug)]
pub enum VexprNode {
    Col {
        col_idx: usize,
        ty: VecTag,
        scale: i16,
        flags: VopFlags,
    },
    ConstI32(i32),
    ConstI64(i64),
    ConstF64(f64),
    ConstNum64 {
        val: i64,
        scale: i16,
    },
    ConstNum128 {
        val: i128,
        scale: i16,
    },
    ConstStr(Vec<u8>),
    Null {
        ty: VecTag,
        scale: i16,
    },
    BoolConst(Option<bool>),
    MaskIn(usize),
    Cast {
        expr: Box<Self>,
        ty_to: VecTag,
        scale_to: i16,
        zone: Option<ZoneOff>,
        flags: VopFlags,
    },
    Binary {
        op: VecOpCode,
        lhs: Box<Self>,
        rhs: Box<Self>,
        ty: VecTag,
        scale: i16,
        flags: VopFlags,
    },
    Unary {
        op: VecOpCode,
        expr: Box<Self>,
        ty: VecTag,
        scale: i16,
        flags: VopFlags,
    },
    Cmp {
        op: PredOp,
        lhs: Box<Self>,
        rhs: Box<Self>,
        distinct: bool,
    },
    In {
        expr: Box<Self>,
        set: InSet,
        not_in: bool,
    },
    And {
        lhs: Box<Self>,
        rhs: Box<Self>,
        /// Top-level WHERE conjunction: drops both FALSE and NULL (`ActAnd`).
        top_level: bool,
    },
    Or {
        lhs: Box<Self>,
        rhs: Box<Self>,
    },
    Not(Box<Self>),
    IsNull {
        expr: Box<Self>,
        negated: bool,
    },
    Coalesce {
        args: Vec<Self>,
        ty: VecTag,
        scale: i16,
    },
    Case {
        whens: Vec<(Self, Self)>,
        else_expr: Option<Box<Self>>,
        ty: VecTag,
        scale: i16,
    },
    DateTrunc {
        unit: VxUnit,
        expr: Box<Self>,
        zone: Option<ZoneOff>,
    },
    Extract {
        field: VxField,
        expr: Box<Self>,
        is_date: bool,
        zone: Option<ZoneOff>,
    },
    StrUnary {
        op: StrUnaryOp,
        expr: Box<Self>,
    },
    StrSubstr {
        text: Box<Self>,
        start: Box<Self>,
        count: Option<Box<Self>>,
    },
    StrConcat {
        lhs: Box<Self>,
        rhs: Box<Self>,
        strict: bool,
    },
    JsonbText {
        doc: Box<Self>,
        key: Box<Self>,
    },
    StrMatch {
        expr: Box<Self>,
        pattern: LikePattern,
        negate: bool,
    },
}

impl VexprNode {
    /// Returns `true` if this AST node evaluates to a 3VL boolean mask slot.
    pub fn is_bool(&self) -> bool {
        matches!(
            self,
            Self::BoolConst(_)
                | Self::MaskIn(_)
                | Self::Cmp { .. }
                | Self::In { .. }
                | Self::And { .. }
                | Self::Or { .. }
                | Self::Not(_)
                | Self::IsNull { .. }
                | Self::StrMatch { .. }
        ) || matches!(
            self,
            Self::Coalesce {
                ty: VecTag::Bool,
                ..
            } | Self::Case {
                ty: VecTag::Bool,
                ..
            }
        )
    }

    /// Infers `(VecTag, scale)` for a value expression node.
    pub fn value_type(&self) -> (VecTag, i16) {
        match self {
            Self::Col { ty, scale, .. }
            | Self::Null { ty, scale }
            | Self::Binary { ty, scale, .. }
            | Self::Unary { ty, scale, .. }
            | Self::Coalesce { ty, scale, .. }
            | Self::Case { ty, scale, .. } => (*ty, *scale),
            Self::ConstI32(_) => (VecTag::I32, 0),
            Self::ConstI64(_) | Self::DateTrunc { .. } => (VecTag::I64, 0),
            Self::ConstF64(_) => (VecTag::F64, 0),
            Self::ConstNum64 { scale, .. } => (VecTag::Num64, *scale),
            Self::ConstNum128 { scale, .. } => (VecTag::Num128, *scale),
            Self::ConstStr(_)
            | Self::StrUnary { .. }
            | Self::StrSubstr { .. }
            | Self::StrConcat { .. }
            | Self::JsonbText { .. } => (VecTag::Str, 0),
            Self::Cast {
                ty_to, scale_to, ..
            } => (*ty_to, *scale_to),
            Self::Extract { field, is_date, .. } => {
                let ty = if field.is_wide(*is_date) {
                    VecTag::Num128
                } else {
                    VecTag::Num64
                };
                (ty, field.scale(*is_date))
            }
            Self::BoolConst(_)
            | Self::MaskIn(_)
            | Self::Cmp { .. }
            | Self::In { .. }
            | Self::And { .. }
            | Self::Or { .. }
            | Self::Not(_)
            | Self::IsNull { .. }
            | Self::StrMatch { .. } => (VecTag::Bool, 0),
        }
    }
}
