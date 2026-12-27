#![forbid(unsafe_code)]

//! Format-neutral predicate vocabulary (`ColOp`, `ColPred`, `ColGroupPred`,
//! `ColTest`, `ArrQuery`, `ListLookupDecl`) mirroring `src/col/api/{source.h,predicate.h,lookup_decl.h}`.

use sift_host::SiftError;

use crate::schema::ColValue;

/// All 23 column predicate operators (`SiftColOp` in `src/col/api/source.h`).
#[repr(u8)]
#[derive(Copy, Clone, Debug, Eq, PartialEq, Hash)]
pub enum ColOp {
    Eq = 1,
    Ne = 2,
    Lt = 3,
    Le = 4,
    Gt = 5,
    Ge = 6,
    In = 7,
    NotIn = 8,
    IsNull = 9,
    NotNull = 10,
    Prefix = 11,
    Contains = 12,
    NotContains = 13,
    Suffix = 14,
    IContains = 15,
    Shape = 16,
    KeyExists = 17,
    JsonType = 18,
    IPrefix = 19,
    IEq = 20,
    IIn = 21,
    ArrOverlap = 22,
    ArrContains = 23,
}

impl ColOp {
    pub const COUNT: usize = 23;

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Eq),
            2 => Some(Self::Ne),
            3 => Some(Self::Lt),
            4 => Some(Self::Le),
            5 => Some(Self::Gt),
            6 => Some(Self::Ge),
            7 => Some(Self::In),
            8 => Some(Self::NotIn),
            9 => Some(Self::IsNull),
            10 => Some(Self::NotNull),
            11 => Some(Self::Prefix),
            12 => Some(Self::Contains),
            13 => Some(Self::NotContains),
            14 => Some(Self::Suffix),
            15 => Some(Self::IContains),
            16 => Some(Self::Shape),
            17 => Some(Self::KeyExists),
            18 => Some(Self::JsonType),
            19 => Some(Self::IPrefix),
            20 => Some(Self::IEq),
            21 => Some(Self::IIn),
            22 => Some(Self::ArrOverlap),
            23 => Some(Self::ArrContains),
            _ => None,
        }
    }
}

/// Predicate on one leaf (`SiftColPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColPred {
    pub col: usize,
    pub op: ColOp,
    pub vals: Vec<ColValue>,
    pub collid: u32,
    pub exc_pass: bool,
}

impl ColPred {
    pub fn new(col: usize, op: ColOp, vals: Vec<ColValue>) -> Self {
        Self {
            col,
            op,
            vals,
            collid: 0,
            exc_pass: false,
        }
    }

    pub fn is_null(col: usize) -> Self {
        Self::new(col, ColOp::IsNull, Vec::new())
    }
}

/// Same-element predicates on children of a `Group` leaf (`SiftColGroupPred`).
#[derive(Clone, Debug, PartialEq)]
pub struct ColGroupPred {
    pub group: usize,
    pub preds: Vec<ColPred>,
    pub negate: bool,
}

pub const SIFT_COLW_R_CONTAINS: u8 = 16;
pub const SIFT_COLW_N_SUB: u8 = 25;
pub const SIFT_COLW_R_EQ: u8 = 30;
pub const SIFT_COLW_N_EQ: u8 = 31;

/// Executable test compiled from a [`ColPred`] against a leaf and optional segment dictionary (`SiftCTestKind`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum ColTestKind {
    None,
    NonNull,
    Range,
    NRange,
    Lut,
    IsNull,
    NotNull,
    Set,
    NSet,
    Strs,
}

/// List-lookup declaration (`SiftListLookupDecl` in `src/col/api/predicate.h`).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ListLookupDecl {
    pub list_path: String,
    pub fk: String,
    pub schema: [Option<String>; 2],
    pub relation: [Option<String>; 2],
    pub entity_pk: Option<String>,
    pub entity_attr: Option<String>,
    pub lk_attr: Option<String>,
    pub key: [Option<String>; 2],
    pub raw: [Option<String>; 2],
    pub out: [Option<String>; 2],
    pub where_clause: Option<String>,
    pub bypass: Option<String>,
}

/// Parses a `list_path.fk -> table(key)` lookup spec fragment.
pub fn parse_list_lookup_decl(spec: &str) -> Result<ListLookupDecl, SiftError> {
    let s = spec.trim();
    let Some((lhs, rhs)) = s.split_once("->") else {
        return Err(SiftError::InvalidParam {
            msg: format!("invalid list lookup declaration \"{s}\": missing '->'"),
        });
    };
    let lhs = lhs.trim();
    let (list_path, fk) = lhs
        .rsplit_once('.')
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid list lookup left-hand side \"{lhs}\": expected list_path.fk"),
        })?;
    let rhs = rhs.trim();
    let (tbl_part, rest) = rhs.split_once('(').ok_or_else(|| SiftError::InvalidParam {
        msg: format!("invalid list lookup target \"{rhs}\": missing '(key)'"),
    })?;
    let key = rest
        .strip_suffix(')')
        .ok_or_else(|| SiftError::InvalidParam {
            msg: format!("invalid list lookup target \"{rhs}\": missing ')'"),
        })?
        .trim();
    let (schema0, rel0) = match tbl_part.trim().split_once('.') {
        Some((sc, rel)) => (Some(sc.trim().to_owned()), rel.trim().to_owned()),
        None => (None, tbl_part.trim().to_owned()),
    };
    if list_path.trim().is_empty() || fk.trim().is_empty() || rel0.is_empty() || key.is_empty() {
        return Err(SiftError::InvalidParam {
            msg: format!("incomplete list lookup declaration \"{s}\""),
        });
    }
    Ok(ListLookupDecl {
        list_path: list_path.trim().to_owned(),
        fk: fk.trim().to_owned(),
        schema: [schema0, None],
        relation: [Some(rel0), None],
        key: [Some(key.to_owned()), None],
        ..ListLookupDecl::default()
    })
}
