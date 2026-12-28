//! Pure-Rust JSONB containment, strict jsonpath `@?` lowering, and NULL-test folding
//! decision logic (`src/agg/qual/contains.c`).

/// ColDef store/type constants matching `src/col/api/leaf.h`.
pub(crate) const COLS_INT: i32 = 1;
pub(crate) const COLS_F8: i32 = 3;
pub(crate) const COLS_STR: i32 = 4;

pub(crate) const COLT_BOOL: i32 = 1;
pub(crate) const COLT_INT2: i32 = 2;
pub(crate) const COLT_INT4: i32 = 3;
pub(crate) const COLT_INT8: i32 = 4;

/// Formats `name.k1.k2` for a JSONB leaf path; returns `None` if any key contains `.[]*#`.
pub fn format_leaf_path(name: &str, keys: &[&str]) -> Option<String> {
    let special = |k: &&str| {
        k.bytes()
            .any(|b| matches!(b, b'.' | b'[' | b']' | b'*' | b'#'))
    };
    (!keys.iter().any(special)).then(|| keys.iter().fold(name.to_owned(), |path, k| path + "." + k))
}

/// Checks whether `val` fits in an integer leaf of `col_type` (`INT2`, `INT4`, `INT8`).
#[inline]
pub const fn leaf_int_in_range(col_type: i32, val: i64) -> bool {
    let lim = match col_type {
        COLT_INT2 => i16::MAX as i64,
        COLT_INT4 => i32::MAX as i64,
        _ => i64::MAX,
    };
    val >= -lim - 1 && val <= lim
}

/// Whether a numeric scalar can use a float8 leaf exact-integer test (`|iv| <= 2^53`).
#[inline]
pub const fn float_int_eligible(
    containment: bool,
    is_table: bool,
    store: i32,
    doc_attno: i32,
    ixpr_vatt: i32,
    iv: i64,
) -> bool {
    const MAX_EXACT: i64 = 1i64 << 53;
    containment
        && !is_table
        && store == COLS_F8
        && doc_attno < ixpr_vatt
        && iv >= -MAX_EXACT
        && iv <= MAX_EXACT
}

/// Action to emit for one scalar JSONB value in `lower_scalar`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum ScalarLowerAction {
    Reject = 0,
    NullType = 1,
    StringText = 2,
    BoolText = 3,
    FloatIntMember = 4,
    IntHeld = 5,
}

#[derive(Debug)]
pub struct ClassifyScalarLowerArgs {
    pub jbv_kind: i32,
    pub store: i32,
    pub col_type: i32,
    pub containment: bool,
    pub is_table: bool,
    pub doc_attno: i32,
    pub ixpr_vatt: i32,
    pub num_int_ok: bool,
    pub num_iv: i64,
}
/// Decides how `lower_scalar` lowers `(jbv_kind, store, col_type)` into virtual-attribute tests.
/// `jbv_kind`: `0 = null, 1 = string, 2 = bool, 3 = numeric`.
pub const fn classify_scalar_lower(
    ClassifyScalarLowerArgs {
        jbv_kind,
        store,
        col_type,
        containment,
        is_table,
        doc_attno,
        ixpr_vatt,
        num_int_ok,
        num_iv,
    }: ClassifyScalarLowerArgs,
) -> ScalarLowerAction {
    let text_leaf = store == COLS_STR || (store == COLS_INT && col_type == COLT_BOOL);
    let int_leaf = store == COLS_INT && matches!(col_type, COLT_INT2 | COLT_INT4 | COLT_INT8);
    match jbv_kind {
        0 => ScalarLowerAction::NullType,
        1 => {
            if text_leaf {
                ScalarLowerAction::StringText
            } else {
                ScalarLowerAction::Reject
            }
        }
        2 => {
            if text_leaf {
                ScalarLowerAction::BoolText
            } else {
                ScalarLowerAction::Reject
            }
        }
        3 => {
            if num_int_ok
                && float_int_eligible(containment, is_table, store, doc_attno, ixpr_vatt, num_iv)
            {
                ScalarLowerAction::FloatIntMember
            } else if int_leaf && num_int_ok && leaf_int_in_range(col_type, num_iv) {
                ScalarLowerAction::IntHeld
            } else {
                ScalarLowerAction::Reject
            }
        }
        _ => ScalarLowerAction::Reject,
    }
}

/// One planned CASE WHEN arm for strict jsonpath `@?` lowering (`lower_path_exists`).
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub struct PathCaseArm {
    pub json_type: &'static str,
    /// `0` = constant bool `const_val`, `1` = text compare, `2` = int held not-null + compare.
    pub kind: i32,
    pub const_val: bool,
}

/// Plans all CASE arms for `lower_path_exists`; returns `None` if the leaf cannot decide the literal.
pub fn plan_path_exists_arms(
    lit_kind: u8,
    ne: bool,
    store: i32,
    col_type: i32,
    num_int_ok: bool,
    num_iv: i64,
) -> Option<Vec<PathCaseArm>> {
    const SCALARS: [&str; 4] = ["string", "number", "boolean", "null"];
    let text_leaf = store == COLS_STR || (store == COLS_INT && col_type == COLT_BOOL);
    let int_leaf = store == COLS_INT && matches!(col_type, COLT_INT2 | COLT_INT4 | COLT_INT8);
    let mut arms = Vec::with_capacity(6);
    match lit_kind {
        b'z' => {
            arms.push(PathCaseArm {
                json_type: "null",
                kind: 0,
                const_val: !ne,
            });
            arms.push(PathCaseArm {
                json_type: "array",
                kind: 0,
                const_val: ne,
            });
            arms.push(PathCaseArm {
                json_type: "object",
                kind: 0,
                const_val: ne,
            });
        }
        b's' | b'b' => {
            if !text_leaf {
                return None;
            }
            arms.push(PathCaseArm {
                json_type: if lit_kind == b's' {
                    "string"
                } else {
                    "boolean"
                },
                kind: 1,
                const_val: false,
            });
        }
        _ => {
            if !int_leaf || !num_int_ok || !leaf_int_in_range(col_type, num_iv) {
                return None;
            }
            arms.push(PathCaseArm {
                json_type: "number",
                kind: 2,
                const_val: false,
            });
            arms.push(PathCaseArm {
                json_type: "number",
                kind: 0,
                const_val: ne,
            });
        }
    }
    let own_type = match lit_kind {
        b's' => "string",
        b'n' => "number",
        b'b' => "boolean",
        _ => "null",
    };
    for &sc in &SCALARS {
        if sc != own_type {
            arms.push(PathCaseArm {
                json_type: sc,
                kind: 0,
                const_val: ne && (lit_kind == b'z' || sc == "null"),
            });
        }
    }
    Some(arms)
}

/// Fold action for `sift_agg_null_test_folded`.
#[derive(Copy, Clone, Debug, Eq, PartialEq)]
#[repr(i32)]
pub enum NullFoldAction {
    None = 0,
    ConstFalse = 1,
    ConstTrue = 2,
    CopyArg = 3,
    FlipNullTest = 4,
}

/// Decides how `sift_agg_null_test_folded` folds a `NullTest`, `BooleanTest`, or `NOT`.
/// `bt_type`: `-1` = not BooleanTest, `0=IS_TRUE, 1=IS_NOT_TRUE, 2=IS_FALSE, 3=IS_NOT_FALSE, 4=IS_UNKNOWN, 5=IS_NOT_UNKNOWN`.
#[inline]
pub const fn classify_null_test_fold(
    is_direct_notnull_var: bool,
    direct_is_not_null: bool,
    arg_is_nonrow_nulltest: bool,
    bt_type: i32,
    arg_discardable: bool,
) -> NullFoldAction {
    if is_direct_notnull_var {
        return if direct_is_not_null {
            NullFoldAction::ConstTrue
        } else {
            NullFoldAction::ConstFalse
        };
    }
    if !arg_is_nonrow_nulltest {
        return NullFoldAction::None;
    }
    match bt_type {
        0 | 3 => NullFoldAction::CopyArg,
        4 => {
            if arg_discardable {
                NullFoldAction::ConstFalse
            } else {
                NullFoldAction::None
            }
        }
        5 => {
            if arg_discardable {
                NullFoldAction::ConstTrue
            } else {
                NullFoldAction::None
            }
        }
        _ => NullFoldAction::FlipNullTest,
    }
}
