#![forbid(unsafe_code)]

//! Predicate extraction from PostgreSQL `ScanKey` and planner clause IRs into
//! `sift_col_api::{ColPred, ColGroupPred}` (`src/col/am/{preds.h,preds.c}`).

mod helpers;

pub use helpers::{
    DATEVAL_NOBEGIN, DATEVAL_NOEND, LikeShape, SIFT_LIKE_INFIX_MIN, USECS_PER_DAY, XTimeOutcome,
    classify_like, is_int_pair, is_xtime_pair, like_escape, like_longest_run, like_prefix,
    shape_op, strategy_to_col_op, translate_xtime_bound,
};

use std::collections::HashMap;

use sift_col_api::{
    COL_STRAT_ARRAY_OVERLAP, COL_STRAT_JSONB_EXISTS, COL_STRAT_JSONB_LENGTH, COL_STRAT_JSONB_TYPE,
    ColDef, ColGroupPred, ColOp, ColPred, ColSchema, ColStore, ColType, ColValue, SIFT_COLD_LOSSY,
    SIFT_COLD_NOIMAGE,
};

use helpers::{compile_like_pred, scale_numeric_to_i64, scan_arg_to_col_value};

/// B-tree and `sift_col` extended scan strategy numbers (`preds.h`).
pub const BT_LT_STRATEGY: u16 = 1;
pub const BT_LE_STRATEGY: u16 = 2;
pub const BT_EQ_STRATEGY: u16 = 3;
pub const BT_GE_STRATEGY: u16 = 4;
pub const BT_GT_STRATEGY: u16 = 5;
pub const COL_STRAT_NE: u16 = 6;
pub const COL_STRAT_LIKE: u16 = 7;
pub const COL_STRAT_STARTS_WITH: u16 = 8;
pub const COL_STRAT_NOT_LIKE: u16 = 9;
pub const COL_STRAT_RANGE_FIRST: u16 = 10;
pub const COL_STRAT_RANGE_LAST: u16 = 18;
pub const COL_STRAT_NET_FIRST: u16 = 21;
pub const COL_STRAT_NET_LAST: u16 = 25;
pub const COL_STRAT_ILIKE: u16 = 26;
pub const COL_STRAT_IEQ: u16 = 27;
pub const COL_STRAT_ARR_CONTAINS: u16 = 28;

/// PostgreSQL `ScanKey` flags mirrored for pure-Rust translation (`access/skey.h`).
pub const SK_ISNULL: u32 = 0x0001;
pub const SK_SEARCHARRAY: u32 = 0x0020;
pub const SK_SEARCHNULL: u32 = 0x0040;
pub const SK_SEARCHNOTNULL: u32 = 0x0080;

/// Typed scan key constant argument.
#[derive(Clone, Debug, PartialEq)]
pub enum ScanArg {
    Null,
    Int(i64),
    Float(f64),
    Bool(bool),
    Bytes(Vec<u8>),
    Text(String),
    BpChar {
        text: String,
        width: i32,
    },
    Uuid([u8; 16]),
    Numeric {
        unscaled: i128,
        scale: u8,
        is_nan: bool,
    },
    Date(i32),
    Timestamp(i64),
    Timestamptz(i64),
    Array(Vec<Option<ScanArg>>),
    JsonbTypeMask {
        leaf: usize,
        mask: u32,
    },
    JsonbLength {
        leaf: usize,
        strategy: u16,
        length: i32,
    },
    ShapePayload(Vec<u8>),
}

/// Pure-Rust representation of one PostgreSQL `ScanKeyData`.
#[derive(Clone, Debug, PartialEq)]
pub struct ScanKeyIr {
    pub attno: i16,
    pub strategy: u16,
    pub flags: u32,
    pub col_type: ColType,
    pub arg_type: ColType,
    pub collation_id: u32,
    pub collation_deterministic: bool,
    pub typmod_held: bool,
    pub arg: ScanArg,
}

impl ScanKeyIr {
    pub fn scalar(attno: i16, strategy: u16, col_type: ColType, arg: ScanArg) -> Self {
        Self {
            attno,
            strategy,
            flags: 0,
            col_type,
            arg_type: col_type,
            collation_id: 0,
            collation_deterministic: true,
            typmod_held: true,
            arg,
        }
    }

    pub fn is_null(attno: i16, col_type: ColType) -> Self {
        Self {
            flags: SK_SEARCHNULL,
            ..Self::scalar(attno, BT_EQ_STRATEGY, col_type, ScanArg::Null)
        }
    }

    pub fn not_null(attno: i16, col_type: ColType) -> Self {
        Self {
            flags: SK_SEARCHNOTNULL,
            ..Self::scalar(attno, BT_EQ_STRATEGY, col_type, ScanArg::Null)
        }
    }
}

/// Higher-level planner clause IR covering all 23 `ColOp`s, LIKE/ILIKE,
/// JSONB paths, and `ColGroupPred` element groups.
#[derive(Clone, Debug, PartialEq)]
pub enum PlannerClauseIr {
    ScanKey(ScanKeyIr),
    Direct(ColPred),
    Like {
        attno: i16,
        pattern: String,
        case_insensitive: bool,
        negated: bool,
    },
    JsonbPath {
        attno: i16,
        path: String,
        op: ColOp,
        vals: Vec<ColValue>,
    },
    Group {
        group_leaf: usize,
        clauses: Vec<PlannerClauseIr>,
        negate: bool,
    },
}

/// Context passed to predicate compilation (`ColKeys` in `preds.h`).
#[derive(Clone, Debug)]
pub struct ColKeysContext<'a> {
    pub schema: &'a ColSchema,
    pub att_first_leaf: Vec<usize>,
    pub bare_bytea: bool,
    pub whole_jsonb: bool,
    pub infix: bool,
    pub utf8_or_single_byte: bool,
    pub jsonb_key_leaves: HashMap<(i16, String), usize>,
}

impl<'a> ColKeysContext<'a> {
    pub fn from_schema(schema: &'a ColSchema) -> Self {
        let max_att = schema
            .cols
            .iter()
            .map(|c| c.attno.max(0) as usize)
            .max()
            .unwrap_or(0);
        let mut att_first_leaf = vec![usize::MAX; max_att + 1];
        let mut jsonb_key_leaves = HashMap::new();
        for (idx, def) in schema.cols.iter().enumerate() {
            if def.attno > 0 {
                let a = def.attno as usize;
                if att_first_leaf[a] == usize::MAX {
                    att_first_leaf[a] = idx;
                }
                if !def.path.is_empty() {
                    jsonb_key_leaves.insert((def.attno, def.path.clone()), idx);
                    if let Some((_, key)) = def.path.rsplit_once('.') {
                        jsonb_key_leaves
                            .entry((def.attno, key.to_owned()))
                            .or_insert(idx);
                    }
                }
            }
        }
        Self {
            schema,
            att_first_leaf,
            bare_bytea: false,
            whole_jsonb: false,
            infix: false,
            utf8_or_single_byte: true,
            jsonb_key_leaves,
        }
    }

    pub fn first_leaf(&self, attno: i16) -> Option<usize> {
        if attno <= 0 {
            return None;
        }
        self.att_first_leaf
            .get(attno as usize)
            .copied()
            .filter(|&id| id < self.schema.ncols())
    }
}

/// Result of compiling scan keys / planner clauses (`sift_col_key_preds`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CompiledPreds {
    pub preds: Vec<ColPred>,
    pub group_preds: Vec<ColGroupPred>,
    pub recheck: bool,
    pub unsatisfiable: bool,
}

/// Compiles a slice of [`PlannerClauseIr`] clauses into [`CompiledPreds`].
pub fn compile_clauses(ctx: &ColKeysContext<'_>, clauses: &[PlannerClauseIr]) -> CompiledPreds {
    let mut out = CompiledPreds::default();
    for clause in clauses {
        if out.unsatisfiable {
            break;
        }
        compile_one_clause(ctx, clause, &mut out);
    }
    if !out.unsatisfiable && !narrow_lists(ctx.schema, &mut out.preds) {
        out.unsatisfiable = true;
        out.preds.clear();
    }
    out
}

/// Compiles raw [`ScanKeyIr`] keys directly into [`CompiledPreds`] (`sift_col_key_preds`).
pub fn compile_scan_keys(ctx: &ColKeysContext<'_>, keys: &[ScanKeyIr]) -> CompiledPreds {
    let clauses: Vec<PlannerClauseIr> =
        keys.iter().cloned().map(PlannerClauseIr::ScanKey).collect();
    compile_clauses(ctx, &clauses)
}

fn compile_one_clause(ctx: &ColKeysContext<'_>, clause: &PlannerClauseIr, out: &mut CompiledPreds) {
    match clause {
        PlannerClauseIr::Direct(pred) => {
            if pred.col < ctx.schema.ncols() {
                out.preds.push(pred.clone());
            } else {
                out.recheck = true;
            }
        }
        PlannerClauseIr::Like {
            attno,
            pattern,
            case_insensitive,
            negated,
        } => {
            let Some(leaf) = ctx.first_leaf(*attno) else {
                out.recheck = true;
                return;
            };
            compile_like_pred(
                leaf,
                pattern.as_bytes(),
                *case_insensitive,
                *negated,
                ctx.infix,
                ctx.utf8_or_single_byte,
                out,
            );
        }
        PlannerClauseIr::JsonbPath {
            attno,
            path,
            op,
            vals,
        } => {
            if let Some(&leaf) = ctx.jsonb_key_leaves.get(&(*attno, path.clone())) {
                out.preds.push(ColPred::new(leaf, *op, vals.clone()));
            } else {
                out.recheck = true;
            }
        }
        PlannerClauseIr::Group {
            group_leaf,
            clauses: sub,
            negate,
        } => {
            let sub_res = compile_clauses(ctx, sub);
            out.recheck |= sub_res.recheck;
            if sub_res.unsatisfiable && !negate {
                out.unsatisfiable = true;
                return;
            }
            out.group_preds.push(ColGroupPred {
                group: *group_leaf,
                preds: sub_res.preds,
                negate: *negate,
            });
        }
        PlannerClauseIr::ScanKey(key) => compile_scan_key(ctx, key, out),
    }
}

fn compile_scan_key(ctx: &ColKeysContext<'_>, key: &ScanKeyIr, out: &mut CompiledPreds) {
    if key.strategy == COL_STRAT_JSONB_EXISTS {
        if (key.flags & SK_ISNULL) != 0 {
            out.unsatisfiable = true;
            return;
        }
        let ScanArg::Text(key_name) = &key.arg else {
            out.recheck = true;
            return;
        };
        if let Some(&leaf) = ctx.jsonb_key_leaves.get(&(key.attno, key_name.clone())) {
            out.preds
                .push(ColPred::new(leaf, ColOp::KeyExists, Vec::new()));
        } else {
            out.recheck = true;
        }
        return;
    }
    if key.strategy == COL_STRAT_JSONB_TYPE {
        if let ScanArg::JsonbTypeMask { leaf, mask } = key.arg {
            out.preds.push(ColPred::new(
                leaf,
                ColOp::JsonType,
                vec![ColValue::int(i64::from(mask))],
            ));
        } else {
            out.recheck = true;
        }
        return;
    }
    if key.strategy == COL_STRAT_JSONB_LENGTH {
        if let ScanArg::JsonbLength {
            leaf,
            strategy,
            length,
        } = key.arg
            && let Some(op) = strategy_to_col_op(strategy)
        {
            let mut pred = ColPred::new(leaf, op, vec![ColValue::int(i64::from(length))]);
            pred.exc_pass = true;
            out.preds.push(pred);
            return;
        }
        out.recheck = true;
        return;
    }

    let Some(mut leaf) = ctx.first_leaf(key.attno) else {
        out.recheck = true;
        return;
    };
    let def = &ctx.schema.cols[leaf];

    if key.col_type == ColType::Jsonb
        && !ctx.whole_jsonb
        && !def.path.is_empty()
        && (key.flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) != 0
    {
        let present_leaf = ctx
            .schema
            .cols
            .iter()
            .enumerate()
            .skip(leaf)
            .take_while(|(_, d)| d.attno == key.attno)
            .find(|(_, d)| d.is_present())
            .map(|(idx, _)| idx);
        if let Some(pl) = present_leaf {
            let op = if (key.flags & SK_SEARCHNULL) != 0 {
                ColOp::IsNull
            } else {
                ColOp::NotNull
            };
            out.preds.push(ColPred::new(pl, op, Vec::new()));
        } else {
            out.recheck = true;
        }
        return;
    }

    if (def.flags & SIFT_COLD_NOIMAGE) != 0 {
        leaf += 1;
        if leaf >= ctx.schema.ncols() {
            out.recheck = true;
            return;
        }
        if (key.flags & (SK_SEARCHNULL | SK_SEARCHNOTNULL)) == 0 {
            push_fallback_not_null(leaf, out);
            return;
        }
    }

    if (key.flags & SK_SEARCHNULL) != 0 {
        out.preds.push(ColPred::is_null(leaf));
        return;
    }
    if (key.flags & SK_SEARCHNOTNULL) != 0 {
        out.preds.push(ColPred::not_null(leaf));
        return;
    }
    if (key.flags & SK_ISNULL) != 0 {
        out.unsatisfiable = true;
        return;
    }

    let def = &ctx.schema.cols[leaf];
    if matches!(
        key.strategy,
        COL_STRAT_ARRAY_OVERLAP | COL_STRAT_ARR_CONTAINS
    ) {
        let op = if key.strategy == COL_STRAT_ARRAY_OVERLAP {
            ColOp::ArrOverlap
        } else {
            ColOp::ArrContains
        };
        if let ScanArg::Array(elems) = &key.arg {
            let vals: Vec<ColValue> = elems
                .iter()
                .filter_map(|e| e.as_ref().and_then(scan_arg_to_col_value))
                .collect();
            out.preds.push(ColPred::new(leaf, op, vals));
        } else {
            push_fallback_not_null(leaf, out);
        }
        return;
    }

    if (key.col_type == ColType::Bytea && !ctx.bare_bytea) || !leaf_decides(def, key) {
        push_fallback_not_null(leaf, out);
        return;
    }

    if def.shape_kind() != 0 {
        if key.strategy == COL_STRAT_NE || (key.flags & SK_SEARCHARRAY) != 0 {
            push_fallback_not_null(leaf, out);
            return;
        }
        if shape_op(def, key.strategy) != 0
            && let ScanArg::ShapePayload(payload) = &key.arg
        {
            out.preds.push(ColPred::new(
                leaf,
                ColOp::Shape,
                vec![ColValue::bytes(payload.clone())],
            ));
            return;
        }
        push_fallback_not_null(leaf, out);
        return;
    }

    if (COL_STRAT_RANGE_FIRST..=COL_STRAT_NET_LAST).contains(&key.strategy) && def.shape_kind() == 0
    {
        push_fallback_not_null(leaf, out);
        return;
    }

    if def.col_type == ColType::Numeric {
        compile_numeric_key(def, leaf, key, out);
        return;
    }

    if (key.flags & SK_SEARCHARRAY) != 0 {
        compile_array_key(leaf, key, out);
        return;
    }

    match translate_xtime_bound(key.col_type, key.arg_type, &key.arg, key.strategy) {
        XTimeOutcome::Unsatisfiable => {
            out.unsatisfiable = true;
            return;
        }
        XTimeOutcome::Inexact => {
            push_fallback_not_null(leaf, out);
            return;
        }
        XTimeOutcome::Exact { strategy, value } => {
            if let Some(op) = strategy_to_col_op(strategy) {
                out.preds
                    .push(ColPred::new(leaf, op, vec![ColValue::int(value)]));
            } else {
                push_fallback_not_null(leaf, out);
            }
            return;
        }
        XTimeOutcome::NotCrossTime => {}
    }

    let Some(val) = scan_arg_to_col_value(&key.arg) else {
        push_fallback_not_null(leaf, out);
        return;
    };

    if matches!(
        key.strategy,
        COL_STRAT_LIKE | COL_STRAT_STARTS_WITH | COL_STRAT_ILIKE
    ) {
        let Some(bytes) = val.as_bytes() else {
            push_fallback_not_null(leaf, out);
            return;
        };
        if key.strategy == COL_STRAT_STARTS_WITH {
            let mut pred = ColPred::new(leaf, ColOp::Prefix, vec![ColValue::bytes(bytes)]);
            pred.collid = key.collation_id;
            out.preds.push(pred);
        } else {
            compile_like_pred(
                leaf,
                bytes,
                key.strategy == COL_STRAT_ILIKE,
                false,
                ctx.infix,
                ctx.utf8_or_single_byte,
                out,
            );
        }
        return;
    }
    if key.strategy == COL_STRAT_NOT_LIKE {
        let Some(bytes) = val.as_bytes() else {
            push_fallback_not_null(leaf, out);
            return;
        };
        compile_like_pred(
            leaf,
            bytes,
            false,
            true,
            ctx.infix,
            ctx.utf8_or_single_byte,
            out,
        );
        return;
    }
    if key.strategy == COL_STRAT_IEQ {
        let mut pred = ColPred::new(leaf, ColOp::IEq, vec![val]);
        pred.collid = key.collation_id;
        out.preds.push(pred);
        return;
    }

    if let Some(op) = strategy_to_col_op(key.strategy) {
        let mut pred = ColPred::new(leaf, op, vec![val]);
        if def.store == ColStore::Str {
            pred.collid = key.collation_id;
        }
        out.preds.push(pred);
    } else {
        push_fallback_not_null(leaf, out);
    }
}

fn compile_numeric_key(def: &ColDef, leaf: usize, key: &ScanKeyIr, out: &mut CompiledPreds) {
    if key.strategy == COL_STRAT_NE {
        push_fallback_not_null(leaf, out);
        return;
    }
    if (key.flags & SK_SEARCHARRAY) != 0 {
        if key.strategy != BT_EQ_STRATEGY {
            push_fallback_not_null(leaf, out);
            return;
        }
        let Some(vals) = collect_array_vals(&key.arg, leaf, out, |item| {
            let ScanArg::Numeric {
                unscaled,
                scale,
                is_nan,
            } = item
            else {
                return ElemConvert::Fallback;
            };
            if *is_nan {
                return ElemConvert::Fallback;
            }
            let Some((down, up)) = scale_numeric_to_i64(*unscaled, *scale, def.scale) else {
                return ElemConvert::Fallback;
            };
            if down != up {
                return if key.typmod_held {
                    ElemConvert::Skip
                } else {
                    ElemConvert::Fallback
                };
            }
            ElemConvert::Value(ColValue::int(down))
        }) else {
            return;
        };
        if vals.is_empty() {
            out.unsatisfiable = true;
        } else {
            out.preds.push(ColPred::new(leaf, ColOp::In, vals));
        }
        return;
    }

    let ScanArg::Numeric {
        unscaled,
        scale,
        is_nan,
    } = key.arg
    else {
        push_fallback_not_null(leaf, out);
        return;
    };
    if is_nan {
        push_fallback_not_null(leaf, out);
        return;
    }
    let Some((down, up)) = scale_numeric_to_i64(unscaled, scale, def.scale) else {
        push_fallback_not_null(leaf, out);
        return;
    };
    if key.strategy == BT_EQ_STRATEGY && down != up {
        if key.typmod_held {
            out.unsatisfiable = true;
        } else {
            push_fallback_not_null(leaf, out);
        }
        return;
    }
    let chosen = match key.strategy {
        BT_GT_STRATEGY | BT_LE_STRATEGY | BT_EQ_STRATEGY => down,
        _ => up,
    };
    if let Some(op) = strategy_to_col_op(key.strategy) {
        out.preds
            .push(ColPred::new(leaf, op, vec![ColValue::int(chosen)]));
    } else {
        push_fallback_not_null(leaf, out);
    }
}

fn compile_array_key(leaf: usize, key: &ScanKeyIr, out: &mut CompiledPreds) {
    if key.strategy > BT_GT_STRATEGY || is_xtime_pair(key.col_type, key.arg_type) {
        push_fallback_not_null(leaf, out);
        return;
    }
    let Some(mut vals) = collect_array_vals(&key.arg, leaf, out, |item| {
        let Some(v) = scan_arg_to_col_value(item) else {
            return ElemConvert::Fallback;
        };
        if v.as_f64().is_some_and(f64::is_nan) {
            return ElemConvert::Fallback;
        }
        ElemConvert::Value(v)
    }) else {
        return;
    };
    if vals.is_empty() {
        out.unsatisfiable = true;
        return;
    }
    if key.strategy == BT_EQ_STRATEGY {
        out.preds.push(ColPred::new(leaf, ColOp::In, vals));
        return;
    }
    let pick_max = matches!(key.strategy, BT_LT_STRATEGY | BT_LE_STRATEGY);
    let mut best = 0usize;
    for j in 1..vals.len() {
        let better = match (vals[j].as_f64(), vals[best].as_f64()) {
            (Some(a), Some(b)) => {
                if pick_max {
                    a > b
                } else {
                    a < b
                }
            }
            _ => match (vals[j].as_i64(), vals[best].as_i64()) {
                (Some(a), Some(b)) => {
                    if pick_max {
                        a > b
                    } else {
                        a < b
                    }
                }
                _ => false,
            },
        };
        if better {
            best = j;
        }
    }
    if let Some(op) = strategy_to_col_op(key.strategy) {
        out.preds
            .push(ColPred::new(leaf, op, vec![vals.swap_remove(best)]));
    } else {
        push_fallback_not_null(leaf, out);
    }
}

fn leaf_decides(def: &ColDef, key: &ScanKeyIr) -> bool {
    if key.col_type == ColType::Numeric {
        return !def.is_wide() && def.store == ColStore::Int;
    }
    if (def.flags & SIFT_COLD_LOSSY) != 0 {
        return false;
    }
    if matches!(key.col_type, ColType::Text) && !key.collation_deterministic {
        return false;
    }
    true
}

pub(super) fn push_fallback_not_null(leaf: usize, out: &mut CompiledPreds) {
    out.preds.push(ColPred::not_null(leaf));
    out.recheck = true;
}

/// Intersects `Eq`/`In` lists and range bounds on the same leaf (`narrow_lists` in `preds.c`).
fn narrow_lists(schema: &ColSchema, preds: &mut [ColPred]) -> bool {
    let n = preds.len();
    for i in 0..n {
        if !matches!(preds[i].op, ColOp::Eq | ColOp::In) || preds[i].col >= schema.ncols() {
            continue;
        }
        let col = preds[i].col;
        let def = &schema.cols[col];
        let is_bytes = matches!(def.col_type, ColType::Text | ColType::Uuid | ColType::Bytea);
        let mut kept = preds[i].vals.clone();
        for (j, other) in preds.iter().enumerate() {
            if i == j || other.col != col {
                continue;
            }
            if matches!(other.op, ColOp::Eq | ColOp::In) {
                kept.retain(|a| other.vals.iter().any(|b| same_const(is_bytes, a, b)));
            } else if other.op.is_bound()
                && other.vals.len() == 1
                && !is_bytes
                && let Some(bound_val) = other.vals[0].as_i64()
            {
                kept.retain(|a| {
                    a.as_i64().is_none_or(|v| match other.op {
                        ColOp::Lt => v < bound_val,
                        ColOp::Le => v <= bound_val,
                        ColOp::Gt => v > bound_val,
                        ColOp::Ge => v >= bound_val,
                        _ => true,
                    })
                });
            }
            if kept.is_empty() {
                return false;
            }
        }
        preds[i].vals = kept;
    }
    true
}

fn same_const(is_bytes: bool, a: &ColValue, b: &ColValue) -> bool {
    if is_bytes {
        a.as_bytes() == b.as_bytes()
    } else {
        a.as_i64() == b.as_i64() && a.as_i64().is_some()
    }
}

enum ElemConvert {
    Value(ColValue),
    Skip,
    Fallback,
}

fn collect_array_vals(
    arg: &ScanArg,
    leaf: usize,
    out: &mut CompiledPreds,
    mut convert: impl FnMut(&ScanArg) -> ElemConvert,
) -> Option<Vec<ColValue>> {
    let ScanArg::Array(elems) = arg else {
        push_fallback_not_null(leaf, out);
        return None;
    };
    let mut vals = Vec::new();
    for elem in elems {
        let Some(item) = elem else { continue };
        match convert(item) {
            ElemConvert::Value(v) => vals.push(v),
            ElemConvert::Skip => {}
            ElemConvert::Fallback => {
                push_fallback_not_null(leaf, out);
                return None;
            }
        }
    }
    Some(vals)
}
