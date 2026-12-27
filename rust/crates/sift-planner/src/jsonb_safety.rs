//! JSONB cast raise-ordering safety proof (`src/agg/jsonb_order.c`,
//! `src/agg/jsonb_check.c`).
//!
//! Proves that no JSONB cast (`(doc ->> 'k')::float8/int4/bool`) can raise on a
//! row that PostgreSQL's cost-then-position WHERE evaluation would drop first,
//! accounting for `PgRuntimeCaps.json_null_cast_raises` (PG 17 vs PG 18+).

use std::collections::BTreeSet;
use std::sync::Arc;

use sift_plan_ir::{
    BoolOpKind, ConstVal, ExprId, ExprIr, ExprKind, ExprProps, JsonbQualKind, QueryIr,
    RefusalRecord, RefusalSlug, StoreIndexSnapshot, match_jsonb_extract, normalize_quals, pg_oid,
    strip_relabel,
};

/// Outcome of JSONB safety analysis.
#[derive(Clone, PartialEq, Debug)]
pub(crate) enum JsonbSafetyVerdict {
    Safe,
    Unsafe(Box<RefusalRecord>),
}

/// Identifies a `(rti, attno, key)` cast target whose conversion may raise.
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd, Hash, Debug)]
struct JsonbCastRef {
    rti: u32,
    attno: i16,
    key: String,
    target_typid: u32,
    is_jsonb_direct_cast: bool,
}

/// Verifies JSONB cast raise-ordering safety across `WHERE`, `GROUP BY`,
/// `HAVING`, and target expressions.
pub(crate) fn check_jsonb_safety(
    ir: &QueryIr,
    fact_rti: u32,
    store: &StoreIndexSnapshot,
) -> JsonbSafetyVerdict {
    let norm = normalize_quals(ir);

    // Collect keys guarded by `jsonb_typeof(doc -> 'k') = '<type>'` or `doc ? 'k'` in WHERE.
    let mut typeof_guards: Vec<(u32, i16, Arc<str>, String)> = Vec::new();
    let mut presence_guards: BTreeSet<(u32, i16, String)> = BTreeSet::new();

    for jq in &norm.jsonb_quals {
        match jq.kind {
            JsonbQualKind::TypeEq => {
                if let Some(ConstVal::Text(t)) = &jq.rhs {
                    typeof_guards.push((jq.rti, jq.attno, Arc::clone(&jq.key), t.to_string()));
                }
            }
            JsonbQualKind::KeyExists => {
                presence_guards.insert((jq.rti, jq.attno, jq.key.to_string()));
            }
            _ => {}
        }
    }

    // Check PG's `WHERE` evaluation order: sort quals by (eval_cost, position).
    let mut ordered_quals: Vec<(usize, f64, u32)> = ir
        .quals
        .iter()
        .enumerate()
        .filter(|(_, q)| !q.is_join_clause)
        .map(|(i, q)| {
            let cost = ir.expr(q.expr).map_or(0.0, |e| e.eval_cost_per_tuple);
            (i, cost, q.position)
        })
        .collect();
    sift_host::sort::sort_by(&mut ordered_quals[..], &mut |a, b| {
        a.1.total_cmp(&b.1).then_with(|| a.2.cmp(&b.2))
    });

    let mut non_raising_where_seen = false;
    let mut where_always_casts: BTreeSet<JsonbCastRef> = BTreeSet::new();

    for &(qidx, _, _) in &ordered_quals {
        let q = &ir.quals[qidx];
        let mut all_casts = Vec::new();
        collect_jsonb_casts(&ir.exprs, q.expr, &mut all_casts);
        let mut always_casts = Vec::new();
        collect_always_evaluated_casts(&ir.exprs, q.expr, &mut always_casts);

        if all_casts.is_empty() {
            non_raising_where_seen = true;
            continue;
        }

        // Check every cast in this WHERE clause.
        for c in &all_casts {
            if c.rti != fact_rti {
                continue;
            }
            let guarded_by_type =
                is_type_guarded(c, &typeof_guards, ir.pg_caps.json_null_cast_raises);
            let guarded_by_presence = presence_guards.contains(&(c.rti, c.attno, c.key.clone()))
                && !ir.pg_caps.json_null_cast_raises;

            if guarded_by_type {
                continue;
            }

            // If this cast is only reached under a short-circuiting construct (CASE / COALESCE / OR / AND-right)
            // and is not guarded by type, converting it eagerly on every row violates PG eval order.
            let is_always = always_casts.contains(c);
            if !is_always && !guarded_by_presence {
                return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                    "single",
                    RefusalSlug::JsonOrder,
                    format!(
                        "JSONB cast on key '{}' sits behind a short-circuiting expression",
                        c.key
                    ),
                )));
            }

            // If a non-raising WHERE qual runs before this cast in PG's (cost, position) order
            // and the store cannot defer raising until after batch quals, refuse with JsonOrder.
            if non_raising_where_seen && !store.caps.jsonb_raise_after_quals {
                return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                    "single",
                    RefusalSlug::JsonOrder,
                    format!(
                        "JSONB cast on key '{}' would run before a cheaper WHERE qual",
                        c.key
                    ),
                )));
            }

            // PG17 raises on casting JSON `null` (`(doc -> 'k')::float8`), whereas PG18+ returns NULL.
            if c.is_jsonb_direct_cast && ir.pg_caps.json_null_cast_raises && !guarded_by_type {
                return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                    "single",
                    RefusalSlug::JsonOrder,
                    format!(
                        "PG 17 JSON null cast on key '{}' may raise without a jsonb_typeof guard",
                        c.key
                    ),
                )));
            }
        }

        for c in always_casts {
            where_always_casts.insert(c);
        }
    }

    // Check casts in SELECT targets, GROUP BY, and HAVING.
    let mut upper_casts = Vec::new();
    for t in &ir.targets {
        collect_jsonb_casts(&ir.exprs, t.expr, &mut upper_casts);
    }
    for g in &ir.group_clause {
        if let Some(eid) = g.expr {
            collect_jsonb_casts(&ir.exprs, eid, &mut upper_casts);
        }
    }
    for &hq in &ir.having_quals {
        if let Some(q) = ir.qual(hq) {
            collect_jsonb_casts(&ir.exprs, q.expr, &mut upper_casts);
        }
    }

    for c in &upper_casts {
        if c.rti != fact_rti {
            continue;
        }
        let guarded_by_type = is_type_guarded(c, &typeof_guards, ir.pg_caps.json_null_cast_raises);
        if guarded_by_type {
            continue;
        }
        // PG 17 direct JSONB cast (`(doc -> 'k')::float8`) raises on JSON `null` even when the key exists.
        if c.is_jsonb_direct_cast && ir.pg_caps.json_null_cast_raises {
            return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                "single",
                RefusalSlug::JsonOrder,
                format!(
                    "PG 17 direct JSONB cast on key '{}' can raise on JSON null; guard with jsonb_typeof",
                    c.key
                ),
            )));
        }
        // If there are WHERE predicates dropping rows and the cast is not already guaranteed
        // to run in WHERE and the store doesn't defer raising past batch quals, refuse.
        if !ir.quals.is_empty()
            && !where_always_casts.contains(c)
            && !store.caps.jsonb_raise_after_quals
        {
            return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                "single",
                RefusalSlug::JsonOrder,
                format!(
                    "JSONB cast on key '{}' in target/GROUP BY could raise on rows dropped by WHERE",
                    c.key
                ),
            )));
        }
    }

    // Check type+value conflict on a shredded leaf outside WHERE (`RefusalSlug::Jsonb`).
    for t in &ir.targets {
        if expr_reads_jsonb_typeof(&ir.exprs, t.expr) && !upper_casts.is_empty() {
            let mut guarded_keys: BTreeSet<&str> = BTreeSet::new();
            for (_, _, k, _) in &typeof_guards {
                guarded_keys.insert(k.as_ref());
            }
            for c in &upper_casts {
                if !guarded_keys.contains(c.key.as_str())
                    && store.schema.has_shredded_key(c.attno, &c.key)
                {
                    return JsonbSafetyVerdict::Unsafe(Box::new(RefusalRecord::new(
                        "single",
                        RefusalSlug::Jsonb,
                        format!(
                            "query reads both jsonb_typeof and cast value of shredded key '{}' outside WHERE",
                            c.key
                        ),
                    )));
                }
            }
        }
    }

    JsonbSafetyVerdict::Safe
}

fn is_type_guarded(
    c: &JsonbCastRef,
    typeof_guards: &[(u32, i16, Arc<str>, String)],
    json_null_cast_raises: bool,
) -> bool {
    let expected = match c.target_typid {
        pg_oid::INT2
        | pg_oid::INT4
        | pg_oid::INT8
        | pg_oid::FLOAT4
        | pg_oid::FLOAT8
        | pg_oid::NUMERIC => "number",
        pg_oid::BOOL => "boolean",
        _ => return !json_null_cast_raises,
    };
    typeof_guards.iter().any(|(rti, attno, key, ty)| {
        *rti == c.rti && *attno == c.attno && key.as_ref() == c.key.as_str() && ty == expected
    })
}

fn is_raising_cast_target(typid: u32) -> bool {
    matches!(
        typid,
        pg_oid::INT2
            | pg_oid::INT4
            | pg_oid::INT8
            | pg_oid::FLOAT4
            | pg_oid::FLOAT8
            | pg_oid::NUMERIC
            | pg_oid::BOOL
            | pg_oid::DATE
            | pg_oid::TIMESTAMP
            | pg_oid::TIMESTAMPTZ
            | pg_oid::UUID
    )
}

fn extract_cast_ref(exprs: &[ExprIr], id: ExprId) -> Option<JsonbCastRef> {
    let e = exprs.get(strip_relabel(exprs, id).0 as usize)?;
    let ExprKind::Cast {
        arg, target_typid, ..
    } = e.kind
    else {
        return None;
    };
    if !is_raising_cast_target(target_typid) && !e.props.contains(ExprProps::MAY_RAISE) {
        return None;
    }
    let (rti, attno, key, is_text) = match_jsonb_extract(exprs, arg)?;
    Some(JsonbCastRef {
        rti,
        attno,
        key: key.to_string(),
        target_typid,
        is_jsonb_direct_cast: !is_text,
    })
}

fn collect_jsonb_casts(exprs: &[ExprIr], root: ExprId, out: &mut Vec<JsonbCastRef>) {
    let mut stack = vec![root];
    let mut steps = 0usize;
    let limit = exprs.len().saturating_mul(4).max(64);
    while let Some(id) = stack.pop() {
        if steps >= limit {
            break;
        }
        steps += 1;
        if let Some(c) = extract_cast_ref(exprs, id)
            && !out.contains(&c)
        {
            out.push(c);
        }
        let Some(e) = exprs.get(id.0 as usize) else {
            continue;
        };
        push_children(&e.kind, &mut stack);
    }
}

/// Walks only operands PostgreSQL evaluates unconditionally on every row
/// (`always_reads` in `src/agg/jsonb_order.c`).
fn collect_always_evaluated_casts(exprs: &[ExprIr], root: ExprId, out: &mut Vec<JsonbCastRef>) {
    let inner = strip_relabel(exprs, root);
    if let Some(c) = extract_cast_ref(exprs, inner)
        && !out.contains(&c)
    {
        out.push(c);
    }
    let Some(e) = exprs.get(inner.0 as usize) else {
        return;
    };
    let short_circuits = e.props.contains(ExprProps::SHORT_CIRCUITS);
    match &e.kind {
        ExprKind::BoolOp { op, args }
            if short_circuits || matches!(op, BoolOpKind::And | BoolOpKind::Or) =>
        {
            if let Some(&first) = args.first() {
                collect_always_evaluated_casts(exprs, first, out);
            }
        }
        ExprKind::Coalesce { args } => {
            if let Some(&first) = args.first() {
                collect_always_evaluated_casts(exprs, first, out);
            }
        }
        ExprKind::Case { arg, whens, .. } => {
            if let Some(a) = arg {
                collect_always_evaluated_casts(exprs, *a, out);
            } else if let Some(&(w0, _)) = whens.first() {
                collect_always_evaluated_casts(exprs, w0, out);
            }
        }
        ExprKind::RowCompare { largs, rargs, .. } => {
            if let Some(&l0) = largs.first() {
                collect_always_evaluated_casts(exprs, l0, out);
            }
            if let Some(&r0) = rargs.first() {
                collect_always_evaluated_casts(exprs, r0, out);
            }
        }
        other if !short_circuits => {
            let mut kids = Vec::new();
            push_children(other, &mut kids);
            for k in kids {
                collect_always_evaluated_casts(exprs, k, out);
            }
        }
        _ => {}
    }
}

fn expr_reads_jsonb_typeof(exprs: &[ExprIr], root: ExprId) -> bool {
    let mut stack = vec![root];
    let mut steps = 0usize;
    let limit = exprs.len().saturating_mul(4).max(64);
    while let Some(id) = stack.pop() {
        if steps >= limit {
            break;
        }
        steps += 1;
        let Some(e) = exprs.get(id.0 as usize) else {
            continue;
        };
        if matches!(
            e.kind,
            ExprKind::Func {
                builtin: sift_plan_ir::BuiltinFunc::JsonbTypeof,
                ..
            }
        ) {
            return true;
        }
        push_children(&e.kind, &mut stack);
    }
    false
}

pub(crate) fn push_children(kind: &ExprKind, stack: &mut Vec<ExprId>) {
    let push_opt = |id: &Option<ExprId>, dst: &mut Vec<ExprId>| {
        if let Some(v) = id {
            dst.push(*v);
        }
    };
    match kind {
        ExprKind::Relabel { arg } | ExprKind::NullTest { arg, .. } | ExprKind::Cast { arg, .. } => {
            stack.push(*arg);
        }
        ExprKind::PlaceHolderVar { inner, .. } => stack.push(*inner),
        ExprKind::Op { args, .. }
        | ExprKind::Func { args, .. }
        | ExprKind::BoolOp { args, .. }
        | ExprKind::Coalesce { args }
        | ExprKind::Row { args } => stack.extend_from_slice(args),
        ExprKind::ScalarArrayOp { lhs, rhs, .. } => stack.extend_from_slice(&[*lhs, *rhs]),
        ExprKind::AggRef { args, filter, .. } | ExprKind::WindowFunc { args, filter, .. } => {
            stack.extend_from_slice(args);
            push_opt(filter, stack);
        }
        ExprKind::Case {
            arg,
            whens,
            default,
        } => {
            push_opt(arg, stack);
            for &(w, r) in whens {
                stack.extend_from_slice(&[w, r]);
            }
            push_opt(default, stack);
        }
        ExprKind::RowCompare { largs, rargs, .. } => {
            stack.extend_from_slice(largs);
            stack.extend_from_slice(rargs);
        }
        ExprKind::SubLink { testexpr, .. } => push_opt(testexpr, stack),
        ExprKind::Var { .. }
        | ExprKind::Const(_)
        | ExprKind::Param { .. }
        | ExprKind::Opaque { .. } => {}
    }
}
