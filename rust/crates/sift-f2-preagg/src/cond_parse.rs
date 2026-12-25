//! Which predicate comparisons a conditional state stream can be keyed by.

use sift_abi::col::{SIFT_COLS_F4, SIFT_COLS_F8, SIFT_COLS_INT, SIFT_COLT_NUMERIC, SIFT_COLT_TEXT};

use crate::cond_stream::{CondOp, CondValKind, SIFT_PREAGG_COND_STR_MAX};

/// A parse-tree or plan constant, whichever produced it.
#[derive(Copy, Clone, Debug)]
pub enum Literal<'a> {
    Int(i64),
    Bool(bool),
    Temporal(i64),
    Numeral { text: &'a str, value: f64 },
    Float(f64),
    Text(&'a [u8]),
}

#[derive(Debug, Eq, PartialEq)]
pub struct TermValue<'a> {
    pub kind: CondValKind,
    pub num: i64,
    pub text: &'a [u8],
}

const fn number<'a>(kind: CondValKind, num: i64) -> Option<TermValue<'a>> {
    Some(TermValue {
        kind,
        num,
        text: &[],
    })
}

fn integer<'a>(lit: Literal<'a>) -> Option<TermValue<'a>> {
    let v = match lit {
        Literal::Int(v) | Literal::Temporal(v) => v,
        Literal::Bool(b) => i64::from(b),
        Literal::Numeral { text, .. } => text.trim_start().parse().ok()?,
        Literal::Float(_) | Literal::Text(_) => return None,
    };
    number(CondValKind::I64, v)
}

fn floating<'a>(lit: Literal<'a>) -> Option<TermValue<'a>> {
    let v = match lit {
        Literal::Int(v) => v as f64,
        Literal::Float(v) | Literal::Numeral { value: v, .. } => v,
        Literal::Bool(_) | Literal::Temporal(_) | Literal::Text(_) => return None,
    };
    (!v.is_nan())
        .then(|| number(CondValKind::F64, v.to_bits() as i64))
        .flatten()
}

/// The stored form of `lit` compared with a column of storage `store` and type `ty`.
#[must_use]
pub fn term_value(store: u8, ty: u8, lit: Literal<'_>) -> Option<TermValue<'_>> {
    if store == SIFT_COLS_INT && ty != SIFT_COLT_NUMERIC {
        return integer(lit);
    }
    if store == SIFT_COLS_F4 || store == SIFT_COLS_F8 {
        return floating(lit);
    }
    match lit {
        Literal::Text(text) if ty == SIFT_COLT_TEXT && text.len() <= SIFT_PREAGG_COND_STR_MAX => {
            Some(TermValue {
                kind: CondValKind::Str,
                num: 0,
                text,
            })
        }
        _ => None,
    }
}

/// The comparison an operator name stands for, with its sides swapped when `flipped`.
#[must_use]
pub fn comparison(name: &[u8], flipped: bool) -> Option<CondOp> {
    let op = match name {
        b"=" => CondOp::Eq,
        b"<>" | b"!=" => CondOp::Ne,
        b"<" => CondOp::Lt,
        b"<=" => CondOp::Le,
        b">" => CondOp::Gt,
        b">=" => CondOp::Ge,
        _ => return None,
    };
    Some(match op {
        CondOp::Lt if flipped => CondOp::Gt,
        CondOp::Le if flipped => CondOp::Ge,
        CondOp::Gt if flipped => CondOp::Lt,
        CondOp::Ge if flipped => CondOp::Le,
        other => other,
    })
}
