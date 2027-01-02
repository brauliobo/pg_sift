//! Reads PostgreSQL expressions into the planner's own form, and builds them back.

use core::ffi::{c_char, c_void};
use core::{ptr, slice};
use std::collections::HashMap;
use std::sync::Arc;

use sift_abi::hash::FxBuildHasher;
use sift_host::SiftError;
use sift_pg_base::guard::{opt_cstr_bytes, opt_slice};
use sift_pg_base::pg::borrow::{PgListRef, PgRef};
use sift_pg_base::pg::nodes::OperatorKind;
use sift_pg_base::pg::{McxtOps, McxtRef, PgError, guard};
use sift_pg_sys::Node;
use sift_pg_sys::pg::{self, NodeTag};
use sift_plan_ir::query::{
    Aggregate, ArgKey, BoolOp, BoolTest, Call, CallForm, CastForm, Column, ExprId, ExprType, Exprs, Facts, Kind,
    ParamKind, Value,
};

pub type NodeRef<'a> = PgRef<'a, Node>;
type FxMap<K, V> = HashMap<K, V, FxBuildHasher>;

/// Reads the expressions of one query level and keeps the node each of them came from.
#[derive(Debug)]
pub struct NodeReader<'a> {
    memory: McxtRef<'a>,
    sources: FxMap<ExprId, NodeRef<'a>>,
    others: Vec<NodeRef<'a>>,
    functions: FxMap<u32, c_char>,
    collations: FxMap<u32, bool>,
    casts: FxMap<(u32, u32), Facts>,
    operators: FxMap<u32, u32>,
}

impl<'a> NodeReader<'a> {
    /// `memory` gets the nodes and values that reading and building create.
    pub fn new(memory: McxtRef<'a>) -> Self {
        Self {
            memory,
            sources: HashMap::default(),
            others: Vec::new(),
            functions: HashMap::default(),
            collations: HashMap::default(),
            casts: HashMap::default(),
            operators: HashMap::default(),
        }
    }

    pub const fn memory(&self) -> McxtRef<'a> {
        self.memory
    }

    pub fn read(&mut self, exprs: &mut Exprs, node: NodeRef<'a>) -> Result<ExprId, PgError> {
        let ty = expr_type(node)?;
        let (kind, own) = match self.known(exprs, node)? {
            Some(known) => known,
            None => self.other(exprs, node)?,
        };
        let id = exprs.add(kind, ty, own);
        self.sources.entry(id).or_insert(node);
        Ok(id)
    }

    /// A node that equals `id`: the first one read, or one built from it.
    pub fn node(&mut self, exprs: &Exprs, id: ExprId) -> Result<NodeRef<'a>, PgError> {
        if let Some(&node) = self.sources.get(&id) {
            return Ok(node);
        }
        let node = match (exprs.kind(id), exprs.origin(id)) {
            (Kind::Const(value), _) => self.constant(value, exprs.ty(id))?,
            (kind, Some(origin)) => {
                let source = self.node(exprs, origin)?;
                let parts: Result<Vec<_>, _> = kind.children().into_iter().map(|part| self.node(exprs, part)).collect();
                self.with_parts(source, &parts?)?
            }
            _ => return Err(SiftError::invariant("an expression has no node to build it from").into()),
        };
        self.sources.insert(id, node);
        Ok(node)
    }

    /// The constant `id` evaluates to, `None` when the result is another kind of node.
    pub fn fold(&mut self, exprs: &mut Exprs, id: ExprId) -> Result<Option<ExprId>, PgError> {
        let ty = exprs.ty(id);
        let node = self.node(exprs, id)?;
        let folded = self.create(|| {
            // SAFETY: the node is a complete expression; both functions leave it unchanged.
            unsafe {
                let folded = pg::eval_const_expressions(ptr::null_mut(), node.as_ptr().cast::<pg::Node>());
                let value = match pg::IsA::<pg::Const>(folded.cast()) {
                    true => folded,
                    false => pg::evaluate_expr(folded.cast(), ty.oid, ty.typmod, ty.collation).cast(),
                };
                PgRef::from_raw(value.cast())
            }
        })?;
        let id = self.read(exprs, folded)?;
        Ok(exprs.as_const(id).map(|_| id))
    }

    /// SQL equality of two `jsonb` payloads.
    pub fn jsonb_equal(&self, a: &[u8], b: &[u8]) -> Result<bool, PgError> {
        // SAFETY: a payload with its header is a complete jsonb value.
        self.in_memory(|| unsafe {
            let [a, b] = [a, b].map(|payload| {
                pg::VARDATA_ANY(pg::DatumGetPointer::<u8>(stored(payload, -1)).cast()).cast_mut().cast()
            });
            pg::compareJsonbContainers(a, b) == 0
        })
    }

    fn known(&mut self, exprs: &mut Exprs, node: NodeRef<'a>) -> Result<Option<(Kind, Facts)>, PgError> {
        let plain = |kind| Ok(Some((kind, Facts::default())));
        if let Some(var) = node.cast::<pg::Var>() {
            let Ok(rel) = u32::try_from(var.varno()) else { return Ok(None) };
            let column = Column { rel, att: var.varattno() };
            return plain(Kind::Var {
                column,
                level: var.varlevelsup(),
                nulling: var.varnullingrels().iter().collect(),
            });
        }
        if let Some(constant) = node.cast::<pg::Const>() {
            return plain(Kind::Const(self.value(constant)?));
        }
        if let Some(param) = node.cast::<pg::Param>() {
            let kind = match param.paramkind() {
                pg::ParamKind::PARAM_EXTERN => ParamKind::Extern,
                pg::ParamKind::PARAM_EXEC => ParamKind::Exec,
                _ => return Ok(None),
            };
            return Ok(Some((Kind::Param { kind, id: param.paramid() }, Facts::PARAM)));
        }
        if let Some(func) = node.cast::<pg::FuncExpr>() {
            if func.funcvariadic() || func.funcretset() {
                return Ok(None);
            }
            let (function, input_collation) = (func.funcid(), func.inputcollid());
            let own =
                self.function(function)? | self.collation(input_collation)? | self.collation(func.funccollid())?;
            let args = self.list(exprs, func.args())?;
            return Ok(Some((
                Kind::Call(Call { form: CallForm::Function, function, operator: 0, input_collation, args }),
                own,
            )));
        }
        if let Some((kind, call)) = node.operator() {
            return if call.opretset() { Ok(None) } else { self.operator(exprs, kind, call).map(Some) };
        }
        if let Some(aggref) = node.cast::<pg::Aggref>() {
            return self.aggregate(exprs, aggref);
        }
        if let Some(expr) = node.cast::<pg::BoolExpr>() {
            let op = match expr.boolop() {
                pg::BoolExprType::AND_EXPR => BoolOp::And,
                pg::BoolExprType::OR_EXPR => BoolOp::Or,
                _ => BoolOp::Not,
            };
            return plain(Kind::Bool(op, self.list(exprs, expr.args())?));
        }
        if let Some(test) = node.cast::<pg::NullTest>() {
            let Some(arg) = self.part(exprs, test.arg())? else { return Ok(None) };
            return plain(Kind::NullTest {
                arg,
                is_null: test.nulltesttype() == pg::NullTestType::IS_NULL,
                row: test.argisrow(),
            });
        }
        if let Some(test) = node.cast::<pg::BooleanTest>() {
            let Some(arg) = self.part(exprs, test.arg())? else { return Ok(None) };
            let test = match test.booltesttype() {
                pg::BoolTestType::IS_TRUE => BoolTest::True,
                pg::BoolTestType::IS_NOT_TRUE => BoolTest::NotTrue,
                pg::BoolTestType::IS_FALSE => BoolTest::False,
                pg::BoolTestType::IS_NOT_FALSE => BoolTest::NotFalse,
                pg::BoolTestType::IS_UNKNOWN => BoolTest::Unknown,
                _ => BoolTest::NotUnknown,
            };
            return plain(Kind::BoolTest(arg, test));
        }
        if let Some(case) = node.cast::<pg::CaseExpr>() {
            let arg = self.part(exprs, case.arg())?;
            let mut whens = Vec::with_capacity(case.args().len());
            for when in case.args().iter().flatten().filter_map(PgRef::cast::<pg::CaseWhen>) {
                let (Some(expr), Some(result)) = (self.part(exprs, when.expr())?, self.part(exprs, when.result())?)
                else {
                    return Ok(None);
                };
                whens.push((expr, result));
            }
            let default = self.part(exprs, case.defresult())?;
            return Ok(Some((Kind::Case { arg, whens: whens.into(), default }, self.collation(case.casecollid())?)));
        }
        if node.cast::<pg::CaseTestExpr>().is_some() {
            return plain(Kind::CaseArg);
        }
        if let Some(coalesce) = node.cast::<pg::CoalesceExpr>() {
            let own = self.collation(coalesce.coalescecollid())?;
            return Ok(Some((Kind::Coalesce(self.list(exprs, coalesce.args())?), own)));
        }
        if let Some(cast) = node.cast::<pg::CoerceViaIO>() {
            let Some(arg) = self.part(exprs, cast.arg())? else { return Ok(None) };
            let form = match cast.coerceformat() {
                pg::CoercionForm::COERCE_EXPLICIT_CALL => CastForm::FunctionCall,
                _ => CastForm::Cast,
            };
            let own = self.io_cast(exprs.ty(arg).oid, cast.resulttype())? | self.collation(cast.resultcollid())?;
            return Ok(Some((Kind::IoCast(arg, form), own)));
        }
        if let Some(relabel) = node.cast::<pg::RelabelType>() {
            let Some(arg) = self.part(exprs, relabel.arg())? else { return Ok(None) };
            return Ok(Some((Kind::Relabel(arg), self.collation(relabel.resultcollid())?)));
        }
        Ok(None)
    }

    fn operator(
        &mut self,
        exprs: &mut Exprs,
        kind: OperatorKind,
        call: PgRef<'a, pg::OpExpr>,
    ) -> Result<(Kind, Facts), PgError> {
        let form = match kind {
            OperatorKind::Call => CallForm::Operator,
            OperatorKind::Distinct => CallForm::Distinct,
            OperatorKind::NullIf => CallForm::NullIf,
        };
        let (operator, input_collation) = (call.opno(), call.inputcollid());
        let function = match call.opfuncid() {
            0 => lookup(&mut self.operators, operator, pg::get_opcode)?.unwrap_or(0),
            function => function,
        };
        let own = self.function(function)? | self.collation(input_collation)? | self.collation(call.opcollid())?;
        let args = self.list(exprs, call.args())?;
        Ok((Kind::Call(Call { form, function, operator, input_collation, args }), own))
    }

    fn aggregate(
        &mut self,
        exprs: &mut Exprs,
        aggref: PgRef<'a, pg::Aggref>,
    ) -> Result<Option<(Kind, Facts)>, PgError> {
        if aggref.agglevelsup() != 0 || aggref.aggkind() != pg::AGGKIND_NORMAL {
            return Ok(None);
        }
        let entries: Vec<_> = aggref.args().iter().flatten().filter_map(PgRef::cast::<pg::TargetEntry>).collect();
        let keys = |list: PgListRef<'a, Node>| -> Option<Box<[ArgKey]>> {
            let key = |clause: PgRef<'_, pg::SortGroupClause>| {
                let arg = entries.iter().position(|entry| entry.ressortgroupref() == clause.tle_sort_group_ref())?;
                let (equality, less) = (clause.eqop(), clause.sortop());
                Some(ArgKey { arg: arg as u32, equality, less, nulls_first: clause.nulls_first() })
            };
            list.iter().map(|node| key(node?.cast()?)).collect()
        };
        let (Some(distinct), Some(order)) = (keys(aggref.aggdistinct()), keys(aggref.aggorder())) else {
            return Ok(None);
        };
        let args = entries.iter().filter_map(|entry| entry.expr()).map(|arg| self.read(exprs, arg));
        let args = args.collect::<Result<_, _>>()?;
        let filter = self.part(exprs, aggref.aggfilter())?;
        let (function, input_collation) = (aggref.aggfnoid(), aggref.inputcollid());
        let own = self.function(function)? | self.collation(input_collation)? | self.collation(aggref.aggcollid())?;
        let (star, variadic) = (aggref.aggstar(), aggref.aggvariadic());
        let aggregate = Aggregate { function, input_collation, args, distinct, order, filter, star, variadic };
        Ok(Some((Kind::Aggregate(aggregate), own | Facts::AGGREGATE)))
    }

    /// A node without a kind of its own. PostgreSQL answers for all of it, its parts included.
    fn other(&mut self, exprs: &mut Exprs, node: NodeRef<'a>) -> Result<(Kind, Facts), PgError> {
        let args = parts(node)?.into_iter().map(|part| self.read(exprs, part)).collect::<Result<_, _>>()?;
        let others = &self.others;
        // SAFETY: the nodes are complete expressions; the guard catches the errors.
        let (known, own, input, result) = guard(|| unsafe {
            let raw = node.as_ptr().cast::<pg::Node>();
            let facts = [
                (pg::contain_volatile_functions(raw), Facts::VOLATILE | Facts::NOT_IMMUTABLE),
                (pg::contain_mutable_functions(raw), Facts::NOT_IMMUTABLE),
                (pg::contain_subplans(raw), Facts::SUBPLAN),
                (pg::contain_aggs_of_level(raw, 0), Facts::AGGREGATE),
                (pg::contain_window_function(raw), Facts::WINDOW),
                (pg::expression_returns_set(raw), Facts::RETURNS_SET),
                (pg::IsA::<pg::Param>(raw.cast()), Facts::PARAM),
            ];
            let own = facts.iter().filter(|(holds, _)| *holds).fold(Facts::default(), |all, &(_, fact)| all | fact);
            let known = others.iter().position(|other| pg::equal(other.as_ptr().cast(), raw.cast()));
            (known, own, pg::exprInputCollation(raw), pg::exprCollation(raw))
        })?;
        let token = known.unwrap_or_else(|| {
            self.others.push(node);
            self.others.len() - 1
        });
        let own = own | self.collation(input)? | self.collation(result)?;
        Ok((Kind::Other { token: token as u32, args }, own))
    }

    fn part(&mut self, exprs: &mut Exprs, node: Option<NodeRef<'a>>) -> Result<Option<ExprId>, PgError> {
        node.map(|node| self.read(exprs, node)).transpose()
    }

    fn list(&mut self, exprs: &mut Exprs, list: PgListRef<'a, Node>) -> Result<Box<[ExprId]>, PgError> {
        list.iter().flatten().map(|node| self.read(exprs, node)).collect()
    }

    fn value(&self, constant: PgRef<'a, pg::Const>) -> Result<Value, PgError> {
        let Some(datum) = constant.value() else { return Ok(Value::Null) };
        let length = constant.constlen();
        if constant.constbyval() {
            return Ok(Value::Word(match length {
                1 => i64::from(datum as i8),
                2 => i64::from(datum as i16),
                4 => i64::from(datum as i32),
                _ => datum as i64,
            }));
        }
        // SAFETY: the constant points to a complete value of its declared length, which lives as long as
        // the node, and an unpacked copy lives as long as the memory of the reader.
        let bytes = self.in_memory(|| unsafe {
            let start: *mut pg::varlena = pg::DatumGetPointer(datum);
            match length {
                -1 => {
                    let plain = pg::pg_detoast_datum_packed(start).cast();
                    opt_slice(pg::VARDATA_ANY(plain).cast(), pg::VARSIZE_ANY_EXHDR(plain))
                }
                -2 => opt_cstr_bytes(start.cast()),
                _ => opt_slice(start.cast(), length as usize),
            }
        })?;
        Ok(Value::Bytes(Arc::from(bytes)))
    }

    fn constant(&self, value: &Value, ty: ExprType) -> Result<NodeRef<'a>, PgError> {
        // SAFETY: the value has the length that the catalog declares for its type.
        self.create(|| unsafe {
            let (mut length, mut by_value) = (0, false);
            pg::get_typlenbyval(ty.oid, &raw mut length, &raw mut by_value);
            let datum = match value {
                Value::Null => 0,
                Value::Word(word) => *word as pg::Datum,
                Value::Bytes(bytes) => stored(bytes, length),
            };
            PgRef::from_raw(
                pg::makeConst(ty.oid, ty.typmod, ty.collation, length.into(), datum, value.is_null(), by_value).cast(),
            )
        })
    }

    /// A copy of `source` with its parts exchanged, in the order [`Kind::children`] gives them.
    fn with_parts(&self, source: NodeRef<'a>, parts: &[NodeRef<'a>]) -> Result<NodeRef<'a>, PgError> {
        let mut rest = parts.iter();
        let rest = &raw mut rest;
        // SAFETY: the callback gets the iterator, which outlives the call.
        self.create(|| unsafe {
            PgRef::from_raw(
                pg::expression_tree_mutator_impl(source.as_ptr().cast(), Some(next_part), rest.cast()).cast(),
            )
        })
    }

    fn create(&self, make: impl FnOnce() -> Option<NodeRef<'a>>) -> Result<NodeRef<'a>, PgError> {
        let node = self.in_memory(make)?;
        // SAFETY: the node was made in memory that lives for 'a, or it is a part of one that does.
        node.ok_or_else(|| SiftError::invariant("PostgreSQL made no node").into())
    }

    fn in_memory<T>(&self, body: impl FnOnce() -> T) -> Result<T, PgError> {
        self.memory.switch(|| guard(body))
    }

    fn function(&mut self, function: u32) -> Result<Facts, PgError> {
        Ok(lookup(&mut self.functions, function, pg::func_volatile)?.map_or(Facts::default(), volatility))
    }

    fn collation(&mut self, collation: u32) -> Result<Facts, PgError> {
        let deterministic = lookup(&mut self.collations, collation, pg::get_collation_isdeterministic)?;
        Ok(if deterministic == Some(false) { Facts::NONDETERMINISTIC } else { Facts::default() })
    }

    /// Facts of the output function of `from` and the input function of `to`.
    fn io_cast(&mut self, from: u32, to: u32) -> Result<Facts, PgError> {
        if let Some(&facts) = self.casts.get(&(from, to)) {
            return Ok(facts);
        }
        // SAFETY: catalog lookups of numbers into locals; the guard catches the errors.
        let (output, input) = guard(|| unsafe {
            let (mut output, mut input, mut param, mut varlena) = (0, 0, 0, false);
            pg::getTypeOutputInfo(from, &raw mut output, &raw mut varlena);
            pg::getTypeInputInfo(to, &raw mut input, &raw mut param);
            (output, input)
        })?;
        let facts = self.function(output)? | self.function(input)?;
        self.casts.insert((from, to), facts);
        Ok(facts)
    }
}

/// What the catalog function `load` returns for `oid`. `None` for no object.
fn lookup<T: Copy>(
    known: &mut FxMap<u32, T>,
    oid: u32,
    load: unsafe extern "C-unwind" fn(u32) -> T,
) -> Result<Option<T>, PgError> {
    if oid == 0 {
        return Ok(None);
    }
    if let Some(&value) = known.get(&oid) {
        return Ok(Some(value));
    }
    // SAFETY: a catalog lookup of a number; the guard catches its errors.
    let value = guard(|| unsafe { load(oid) })?;
    known.insert(oid, value);
    Ok(Some(value))
}

fn volatility(class: c_char) -> Facts {
    match class {
        pg::PROVOLATILE_IMMUTABLE => Facts::default(),
        pg::PROVOLATILE_STABLE => Facts::NOT_IMMUTABLE,
        _ => Facts::VOLATILE | Facts::NOT_IMMUTABLE,
    }
}

fn expr_type(node: NodeRef<'_>) -> Result<ExprType, PgError> {
    // SAFETY: the node is a complete expression; the guard catches the error for one without a type.
    guard(|| unsafe {
        pg::check_stack_depth();
        let node = node.as_ptr().cast::<pg::Node>();
        ExprType { oid: pg::exprType(node), typmod: pg::exprTypmod(node), collation: pg::exprCollation(node) }
    })
}

/// Nodes between an expression and its parts.
const fn is_wrapper(tag: NodeTag) -> bool {
    matches!(
        tag,
        NodeTag::T_List
            | NodeTag::T_TargetEntry
            | NodeTag::T_CaseWhen
            | NodeTag::T_SortGroupClause
            | NodeTag::T_WindowFuncRunCondition
            | NodeTag::T_Query
    )
}

fn parts(node: NodeRef<'_>) -> Result<Vec<NodeRef<'_>>, PgError> {
    let mut parts = Vec::new();
    let found = &raw mut parts;
    // SAFETY: the callback gets the vector, which outlives the call and is not used elsewhere during it.
    guard(|| unsafe {
        pg::expression_tree_walker_impl(node.as_ptr().cast::<pg::Node>(), Some(add_part), found.cast())
    })?;
    Ok(parts)
}

/// # Safety
/// `parts` is the vector of [`parts`].
unsafe extern "C-unwind" fn add_part(node: *mut pg::Node, parts: *mut c_void) -> bool {
    // SAFETY: the walker passes null or a complete part of a borrowed expression.
    unsafe {
        let Some(part) = NodeRef::from_raw(node.cast()) else { return false };
        if is_wrapper(part.tag()) {
            return pg::expression_tree_walker_impl(node, Some(add_part), parts);
        }
        (*parts.cast::<Vec<NodeRef<'_>>>()).push(part);
        false
    }
}

/// # Safety
/// `parts` is the iterator of [`NodeReader::with_parts`].
unsafe extern "C-unwind" fn next_part(node: *mut pg::Node, parts: *mut c_void) -> *mut pg::Node {
    // SAFETY: the mutator passes null or a complete part of a borrowed expression.
    unsafe {
        let Some(part) = NodeRef::from_raw(node.cast()) else { return node };
        if is_wrapper(part.tag()) {
            return pg::expression_tree_mutator_impl(node, Some(next_part), parts);
        }
        (*parts.cast::<slice::Iter<'_, NodeRef<'_>>>()).next().map_or(node, |&part| part.as_ptr().cast::<pg::Node>())
    }
}

/// The stored form of a value passed by reference, in the current memory context.
///
/// # Safety
/// Raises an error when memory runs out: nothing with a destructor may be live.
fn stored(payload: &[u8], length: i16) -> pg::Datum {
    let header = if length == -1 { pg::VARHDRSZ as usize } else { 0 };
    let size = header + payload.len();
    // SAFETY: the allocation has room for the header, the payload and a final zero.
    unsafe {
        let start = pg::palloc((size + usize::from(length == -2)) as pg::Size).cast::<u8>();
        if length == -1 {
            pg::SET_VARSIZE(start.cast(), size);
        }
        start.add(header).copy_from_nonoverlapping(payload.as_ptr(), payload.len());
        if length == -2 {
            start.add(size).write(0);
        }
        pg::PointerGetDatum(start)
    }
}
