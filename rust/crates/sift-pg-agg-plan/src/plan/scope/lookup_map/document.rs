//! Relations that list the members or the records of a document of the summarized table.

use crate::guard;
use crate::plan::consts::{
    F_JSONB_EACH_OID as F_JSONB_EACH, F_JSONB_EACH_TEXT_OID as F_JSONB_EACH_TEXT,
    F_JSONB_TO_RECORDSET_OID as F_JSONB_TO_RECORDSET,
};
use crate::plan::qual::jsonb::eval::document_keys;
use crate::plan::scope::dim_compose::pack_special_joins;
use crate::plan::scope::pg_leaf::p2u;
use sift_abi::ffi::CSiftColDef;
use sift_host::SiftError;
use sift_pg_base::pg::borrow::{PgRef, PgSet};
use sift_pg_base::pg::exprs;
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::tree::any_child;
use sift_pg_sys::Node;
use sift_pg_sys::pg::{
    ArrayExpr, Const, EquivalenceClass, FuncExpr, NodeTag, PlaceHolderInfo, PlannerInfo, RTEKind, RangeTblFunction,
    RelOptInfo, RelOptKind, RestrictInfo, Var,
};
use sift_scope_plan::join_graph::rel_sjs_isolated;
use sift_vec::scope_plan::cube_dim_engine::map_path_key_ok;

use crate::plan::qual::jsonb::F_JSONB_EXTRACT_PATH;
const F_JSONB_OBJECT_FIELD: u32 = 3478;

type Expr<'a> = PgRef<'a, Node>;
type Root<'a> = PgRef<'a, PlannerInfo>;
type Rel<'a> = PgRef<'a, RelOptInfo>;

/// A part of a document: its column and the keys that lead to the part.
#[derive(Debug)]
pub struct DocumentPath<'a> {
    pub column: PgRef<'a, Var>,
    pub keys: Vec<String>,
}

/// A relation made by one function call over a part of a document.
#[derive(Debug)]
pub struct DocumentRel<'a> {
    pub function: PgRef<'a, RangeTblFunction>,
    pub document: DocumentPath<'a>,
    /// The values are text and not documents.
    pub as_text: bool,
}

impl DocumentPath<'_> {
    /// The path of the columns that hold this part.
    pub fn stored_path(&self, columns: &[CSiftColDef], attno: i32, suffix: &str) -> Option<String> {
        let column = columns.iter().find(|column| i32::from(column.attno) == attno && !column.name.is_null())?;
        // SAFETY: the name of a column ends with a zero byte.
        let name = unsafe { guard::cstr_or_empty(column.name) };
        let parts = std::iter::once(name).chain(self.keys.iter().map(String::as_str)).collect::<Vec<_>>();
        Some(parts.join(".") + suffix)
    }
}

fn text_key(expr: Option<Expr<'_>>, object_only: bool) -> Result<Option<String>, SiftError> {
    let Some(constant) = expr.and_then(exprs::unrelabeled).and_then(PgRef::cast::<Const>) else { return Ok(None) };
    Ok(exprs::text(constant)?.filter(|key| map_path_key_ok(key.as_bytes(), object_only)))
}

fn path_keys(expr: Option<Expr<'_>>) -> Result<Option<Vec<String>>, SiftError> {
    let Some(expr) = expr.and_then(exprs::unrelabeled) else { return Ok(None) };
    if let Some(array) = expr.cast::<ArrayExpr>() {
        return array.elements().iter().map(|item| text_key(item, true)).collect();
    }
    let items = expr.cast::<Const>().map_or(Ok(None), exprs::text_items)?;
    let known = |key: Option<String>| key.filter(|key| map_path_key_ok(key.as_bytes(), true));
    Ok(items.and_then(|items| items.into_iter().map(known).collect()))
}

/// The part of a document that `expr` gives; `None` for another expression.
pub fn document_path<'a>(mut expr: Option<Expr<'a>>) -> Result<Option<DocumentPath<'a>>, SiftError> {
    let mut steps = Vec::new();
    let column = loop {
        let Some(node) = expr.and_then(exprs::unrelabeled) else { return Ok(None) };
        if let Some(column) = node.cast::<Var>() {
            break column;
        }
        if node.tag() == NodeTag::T_SubscriptingRef {
            let Some((column, keys)) = document_keys(node)? else { return Ok(None) };
            if !keys.iter().all(|key| map_path_key_ok(key.as_bytes(), true)) {
                return Ok(None);
            }
            steps.push(keys);
            break column;
        }
        let (function, args) = match (node.operator(), node.cast::<FuncExpr>()) {
            (Some((OperatorKind::Call, call)), _) => (exprs::function_of(call.opno(), call.opfuncid())?, call.args()),
            (_, Some(call)) => (call.funcid(), call.args()),
            _ => return Ok(None),
        };
        let keys = match function {
            _ if args.len() != 2 => None,
            F_JSONB_OBJECT_FIELD => text_key(args.get(1), false)?.map(|key| vec![key]),
            F_JSONB_EXTRACT_PATH => path_keys(args.get(1))?,
            _ => None,
        };
        let Some(keys) = keys else { return Ok(None) };
        steps.push(keys);
        expr = args.get(0);
    };
    let path = || DocumentPath { column, keys: steps.into_iter().rev().flatten().collect() };
    Ok((column.varlevelsup() == 0).then(path))
}

/// The function of a relation that is only its result.
pub fn single_function(root: Root<'_>, rti: u32) -> Option<(PgRef<'_, RangeTblFunction>, PgRef<'_, FuncExpr>)> {
    let entry = root.rte(rti)?;
    let functions = entry.functions();
    let plain = entry.rtekind() == RTEKind::RTE_FUNCTION
        && !entry.funcordinality()
        && entry.security_quals().is_empty()
        && functions.len() == 1;
    let function = functions.get(0).filter(|_| plain)?.cast::<RangeTblFunction>()?;
    Some((function, function.funcexpr()?.cast()?))
}

/// What `rel` lists of a document of one other relation: its records, or else its members.
/// With `joined`, other relations may refer to it.
pub fn document_rel<'a>(
    root: Root<'a>,
    rel: Rel<'a>,
    joined: bool,
    records: bool,
) -> Result<Option<DocumentRel<'a>>, SiftError> {
    let sources = rel.lateral_relids();
    if rel.reloptkind() != RelOptKind::RELOPT_BASEREL
        || !joined && (!rel.joininfo().is_empty() || rel.has_eclass_joins())
        || sources.iter().count() != 1
    {
        return Ok(None);
    }
    let Some((function, call)) = single_function(root, rel.relid()) else { return Ok(None) };
    let (names, types) = (function.funccolnames(), function.funccoltypes());
    let known = match call.funcid() {
        F_JSONB_TO_RECORDSET => records && !names.is_empty() && !types.is_empty(),
        F_JSONB_EACH | F_JSONB_EACH_TEXT => !records && types.is_empty(),
        _ => false,
    };
    if !known || call.args().len() != 1 {
        return Ok(None);
    }
    let document =
        document_path(call.args().get(0))?.filter(|document| sources.contains(document.column.varno() as u32));
    Ok(document.map(|document| DocumentRel { function, document, as_text: call.funcid() == F_JSONB_EACH_TEXT }))
}

/// Whether `expr` reads a column of the relation that `wanted` accepts.
pub fn reads_column(expr: Option<Expr<'_>>, rti: u32, wanted: fn(i16) -> bool) -> Result<bool, SiftError> {
    let Some(expr) = expr else { return Ok(false) };
    match expr.cast::<Var>() {
        Some(var) => Ok(var.varno() as u32 == rti && var.varlevelsup() == 0 && wanted(var.varattno())),
        None => any_child(expr, |part| reads_column(Some(part), rti, wanted)),
    }
}
pub fn reads_rel(expr: Option<Expr<'_>>, rti: u32) -> Result<bool, SiftError> {
    reads_column(expr, rti, |_| true)
}

pub fn has_placeholder(root: Root<'_>, rti: u32) -> bool {
    root.placeholder_list()
        .of::<PlaceHolderInfo>()
        .any(|info| info.ph_eval_at().contains(rti) || info.ph_var().is_some_and(|value| value.phrels().contains(rti)))
}

/// Whether no other relation of `rels` and no join depends on the rows of `rel`.
pub fn is_isolated(root: Root<'_>, rel: Rel<'_>, rels: PgSet<'_>) -> Result<bool, SiftError> {
    let rti = rel.relid();
    let (pool, joins) = pack_special_joins(p2u(root.join_info_list().as_ptr()))?;
    if has_placeholder(root, rti) || !rel_sjs_isolated(&pool, rti, &joins) {
        return Ok(false);
    }
    let mut classes = root.eq_classes().of::<EquivalenceClass>().filter(|class| class.ec_relids().contains(rti));
    if classes.any(|class| class.ec_broken() || class.ec_has_volatile() || class.ec_relids().iter().count() != 1) {
        return Ok(false);
    }
    for other in rels.iter().filter(|&other| other != rti).filter_map(|other| root.rel(other)) {
        for clauses in [other.baserestrictinfo(), other.joininfo()] {
            for clause in clauses.of::<RestrictInfo>() {
                if reads_rel(clause.clause(), rti)? {
                    return Ok(false);
                }
            }
        }
    }
    Ok(true)
}
