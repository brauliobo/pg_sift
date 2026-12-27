//! Pure-Rust JSONPath filter CNF compiler, 3-valued JSON atom expansion, scalar dedup,
//! and float8 row-recheck kernel (`src/agg/unnest/path.c`).

use sift_abi::agg::{SCMP_EQ, SCMP_GE, SCMP_GT, SCMP_LE, SCMP_LT, SCMP_NE};
use sift_abi::pg::{BOOLOID, FLOAT8OID, INT2OID, INT4OID, INT8OID, TEXTOID};

/// Maximum CNF clauses and terms per clause (`src/agg/unnest/path.c`).
pub(crate) const PATH_CNF_CLAUSES: usize = 32;
pub(crate) const PATH_CNF_TERMS: usize = 16;

/// Element kind codes (`src/agg/vec.h`).
pub const ELEM_KIND_ABSENT: i32 = 0;
pub const ELEM_KIND_VALUE: i32 = 1;
pub const ELEM_KIND_JNULL: i32 = 7;

/// Flat AST node kinds for `filter_cnf`.
pub const PNODE_NOT: u8 = 1;
pub const PNODE_AND: u8 = 2;
pub const PNODE_OR: u8 = 3;
pub const PNODE_ATOM: u8 = 4;

/// Flat AST node representing a jsonpath filter expression.
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PathExprNode {
    pub lhs: u16,
    pub rhs: u16,
    pub kind: u8,
    pub _pad: u8,
}

/// Pre-resolved metadata for one comparison atom `@.key op literal`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
pub struct PathAtomSpec {
    pub num_int_val: i64,
    pub num_f8_val: f64,
    pub member_type: u32,
    pub op: i32,
    pub vcol: i32,
    pub kcol: i32,
    /// `'z'` (null), `'s'` (string), `'b'` (bool), `'n'` (number), or `0` (unsupported).
    pub lit_kind: u8,
    pub astext: bool,
    pub text_unambiguous: bool,
    pub num_int_ok: bool,
    pub num_f8_ok: bool,
    pub _pad: [u8; 3],
}

/// One atomic predicate inside a CNF OR-clause.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, Eq, PartialEq)]
pub struct PathPredTerm {
    pub col: i32,
    pub typid: u32,
    pub op: i32,
    /// `ELEM_KIND_*` when `is_kind`, or source atom index when `!is_kind`.
    pub arg: i32,
    /// `true`: `kcol = kind_code` (INT8OID); `false`: `vcol <op> atom[atom_idx].lit`.
    pub is_kind: bool,
    pub _pad: [u8; 3],
}

/// Negates a `SiftCmpOp` (`negate_op` in `src/agg/unnest/path.c`).
#[inline]
#[must_use]
pub const fn negate_cmp_op(op: i32) -> i32 {
    match op {
        SCMP_EQ => SCMP_NE,
        SCMP_LT => SCMP_GE,
        SCMP_LE => SCMP_GT,
        SCMP_GT => SCMP_LE,
        SCMP_GE => SCMP_LT,
        _ => SCMP_EQ,
    }
}

/// Commutes a `SiftCmpOp` (`commute_op` in `src/agg/unnest/path.c`).
#[inline]
#[must_use]
pub const fn commute_cmp_op(op: i32) -> i32 {
    match op {
        SCMP_NE => SCMP_NE,
        SCMP_LT => SCMP_GT,
        SCMP_LE => SCMP_GE,
        SCMP_GT => SCMP_LT,
        SCMP_GE => SCMP_LE,
        _ => SCMP_EQ,
    }
}

/// Checks whether integer `iv` fits in `INT2OID`, `INT4OID`, or `INT8OID`.
#[inline]
#[must_use]
pub const fn int_fits_oid(typid: u32, iv: i64) -> bool {
    match typid {
        INT8OID => true,
        INT4OID => iv >= (i32::MIN as i64) && iv <= (i32::MAX as i64),
        INT2OID => iv >= (i16::MIN as i64) && iv <= (i16::MAX as i64),
        _ => false,
    }
}

/// Checks whether a literal fits the leaf type and operator (`lit_fits` in `path.c`).
#[inline]
#[must_use]
pub(crate) fn lit_fits_leaf(atom: &PathAtomSpec, neg: bool) -> bool {
    if atom.member_type == 0 {
        return false;
    }
    let eq_only = atom.op == SCMP_EQ || atom.op == SCMP_NE;
    match atom.lit_kind {
        b'z' => eq_only,
        b's' => {
            atom.member_type == TEXTOID
                && if atom.astext {
                    atom.op == SCMP_EQ && !neg && atom.text_unambiguous
                } else {
                    eq_only
                }
        }
        b'b' => atom.member_type == BOOLOID && eq_only,
        b'n' => {
            if atom.member_type == FLOAT8OID {
                atom.num_f8_ok && atom.num_f8_val.is_finite()
            } else {
                atom.num_int_ok && int_fits_oid(atom.member_type, atom.num_int_val)
            }
        }
        _ => false,
    }
}

#[inline]
const fn kind_term(kcol: i32, kind: i32) -> PathPredTerm {
    PathPredTerm {
        col: kcol,
        typid: INT8OID,
        op: SCMP_EQ,
        arg: kind,
        is_kind: true,
        _pad: [0; 3],
    }
}

#[inline]
const fn val_term(vcol: i32, typid: u32, op: i32, atom_idx: usize) -> PathPredTerm {
    PathPredTerm {
        col: vcol,
        typid,
        op,
        arg: atom_idx as i32,
        is_kind: false,
        _pad: [0; 3],
    }
}

/// Expands one atom `@.key op literal` (optionally negated) into its 3-valued OR-clause
/// (`atom_clause` in `src/agg/unnest/path.c`).
#[must_use]
pub fn expand_atom_clause(
    atom: &PathAtomSpec,
    atom_idx: usize,
    neg: bool,
) -> Option<Vec<PathPredTerm>> {
    if !lit_fits_leaf(atom, neg) || atom.vcol < 0 || atom.kcol < 0 {
        return None;
    }
    let vcol = atom.vcol;
    let kcol = atom.kcol;
    let ty = atom.member_type;
    if atom.lit_kind == b'z' {
        return Some(if atom.op == SCMP_EQ {
            if neg {
                vec![
                    kind_term(kcol, ELEM_KIND_ABSENT),
                    kind_term(kcol, ELEM_KIND_VALUE),
                ]
            } else {
                vec![kind_term(kcol, ELEM_KIND_JNULL)]
            }
        } else if neg {
            vec![
                kind_term(kcol, ELEM_KIND_ABSENT),
                kind_term(kcol, ELEM_KIND_JNULL),
            ]
        } else {
            vec![kind_term(kcol, ELEM_KIND_VALUE)]
        });
    }
    if atom.op == SCMP_NE {
        return Some(if neg {
            vec![
                kind_term(kcol, ELEM_KIND_ABSENT),
                val_term(vcol, ty, SCMP_EQ, atom_idx),
            ]
        } else {
            vec![
                val_term(vcol, ty, SCMP_NE, atom_idx),
                kind_term(kcol, ELEM_KIND_JNULL),
            ]
        });
    }
    if !neg {
        Some(vec![val_term(vcol, ty, atom.op, atom_idx)])
    } else {
        Some(vec![
            kind_term(kcol, ELEM_KIND_ABSENT),
            kind_term(kcol, ELEM_KIND_JNULL),
            val_term(vcol, ty, negate_cmp_op(atom.op), atom_idx),
        ])
    }
}

fn or_product(a: &[Vec<PathPredTerm>], b: &[Vec<PathPredTerm>]) -> Option<Vec<Vec<PathPredTerm>>> {
    let mut out = Vec::with_capacity(a.len().saturating_mul(b.len()).min(PATH_CNF_CLAUSES));
    for ca in a {
        for cb in b {
            if out.len() == PATH_CNF_CLAUSES || ca.len() + cb.len() > PATH_CNF_TERMS {
                return None;
            }
            let mut merged = Vec::with_capacity(ca.len() + cb.len());
            merged.extend_from_slice(ca);
            merged.extend_from_slice(cb);
            out.push(merged);
        }
    }
    Some(out)
}

fn compile_cnf_rec(
    nodes: &[PathExprNode],
    atoms: &[PathAtomSpec],
    idx: usize,
    neg: bool,
    strict: bool,
    depth: usize,
) -> Option<Vec<Vec<PathPredTerm>>> {
    if depth > 64 || idx >= nodes.len() {
        return None;
    }
    let n = nodes[idx];
    match n.kind {
        PNODE_NOT => {
            if strict {
                return None;
            }
            compile_cnf_rec(nodes, atoms, n.lhs as usize, !neg, strict, depth + 1)
        }
        PNODE_AND | PNODE_OR => {
            let mut a = compile_cnf_rec(nodes, atoms, n.lhs as usize, neg, strict, depth + 1)?;
            let b = compile_cnf_rec(nodes, atoms, n.rhs as usize, neg, strict, depth + 1)?;
            let is_and = (n.kind == PNODE_AND) != neg;
            if is_and {
                if a.len() + b.len() > PATH_CNF_CLAUSES {
                    return None;
                }
                a.extend(b);
                Some(a)
            } else {
                or_product(&a, &b)
            }
        }
        PNODE_ATOM => {
            let atom_idx = n.lhs as usize;
            let atom = atoms.get(atom_idx)?;
            let clause = expand_atom_clause(atom, atom_idx, neg)?;
            Some(vec![clause])
        }
        _ => None,
    }
}

/// Compiles a flat jsonpath filter AST into CNF (`filter_cnf` in `src/agg/unnest/path.c`).
#[must_use]
pub fn compile_path_filter_cnf(
    nodes: &[PathExprNode],
    atoms: &[PathAtomSpec],
    root_idx: usize,
    strict: bool,
) -> Option<Vec<Vec<PathPredTerm>>> {
    compile_cnf_rec(nodes, atoms, root_idx, false, strict, 0)
}

/// Deduplicates and range-validates an integer containment array (`int_parts` in `path.c`).
#[must_use]
pub fn validate_int_pattern(vals: &[i64], member_type: u32, max_parts: usize) -> Option<Vec<i64>> {
    if vals.is_empty() || !matches!(member_type, INT2OID | INT4OID | INT8OID) {
        return None;
    }
    let mut out = Vec::with_capacity(vals.len().min(max_parts));
    for &v in vals {
        if !int_fits_oid(member_type, v) {
            return None;
        }
        if !out.contains(&v) {
            if out.len() >= max_parts {
                return None;
            }
            out.push(v);
        }
    }
    Some(out)
}

/// Clears any row bit in `held` whose elements `[offsets[row]..offsets[row+1])` contain
/// a valid float8 value equal to `bound` (`sift_agg_unnest_path_recheck_rows` in `path.c`).
pub fn path_recheck_rows(
    held: &mut [u64],
    nrows: u32,
    values: &[f64],
    valid: &[u64],
    offsets: &[u32],
    bound: f64,
) {
    let nwords = (nrows as usize).div_ceil(64).min(held.len());
    for (w, word) in held.iter_mut().enumerate().take(nwords) {
        let mut bits = *word;
        while bits != 0 {
            let bit = bits.trailing_zeros();
            bits &= bits - 1;
            let row = w * 64 + (bit as usize);
            if row + 1 >= offsets.len() {
                continue;
            }
            let start = offsets[row] as usize;
            let end = (offsets[row + 1] as usize).min(values.len());
            for (e, &val) in values.iter().enumerate().take(end).skip(start) {
                let vw = valid.get(e >> 6).copied().unwrap_or(0);
                if ((vw >> (e & 63)) & 1) != 0 && val == bound {
                    *word &= !(1u64 << bit);
                    break;
                }
            }
        }
    }
}
