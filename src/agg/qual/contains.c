/*
 * agg/qual/contains.c - jsonb containment and equality as tests of the leaves of the paths of a document of an index of format major 2 or of a sift_table (agg/qual/contains.h).
 *
 * doc @> '{"k": 1, "o": {"s": "x"}}' holds exactly where every scalar member of the constant is the value at its path: a string or a boolean is a leaf of that JSON type whose `->>` text is the
 * literal's, an integer is the one an integer leaf holds (the leaf holds every JSON number equal to an integer of its range, 3.0 as 3, and no other), a null is a leaf of type null. A leaf has a
 * value only where every key of its path is a member of an object, so the tests also say that the document is one. NOT (doc @> ..) is false for a SQL NULL document and the complement for the others.
 */
/* check-memory: allow-allocs every list here follows the quals of one statement, not the rows of the table */
#include "postgres.h"

#include "access/stratnum.h"
#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_opfamily_d.h"
#include "lib/stringinfo.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/jsonpath.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"

#include "agg/jsonpath.h"
#include "agg/qual/contains.h"
#include "agg/safety.h"
#include "col/col.h"
#include "col/am.h"
#include "core/compat.h"

typedef struct Lower
{
	const SiftAggRel *rel;
	const Var  *doc;
	int			att;			/* the column of the index, or the attribute of the table, the document is */
	List	   *tests;
} Lower;

static const Expr *
strip(const Expr *e)
{
	while (e != NULL && IsA(e, RelabelType))
		e = ((const RelabelType *) e)->arg;
	return e;
}

static const Jsonb *
jsonb_const(const Expr *e)
{
	const Const *c = (const Const *) strip(e);

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == JSONBOID ? DatumGetJsonbP(c->constvalue) : NULL;
}

/* the shredder's text of the path of a leaf below the attribute name: name.k1.k2; NULL for a key no path names */
static char *
path_text(const char *name, const List *path)
{
	StringInfoData b;

	initStringInfo(&b);
	appendStringInfoString(&b, name);
	foreach_node(String, k, path)
	{
		if (strpbrk(strVal(k), ".[]*#") != NULL)
			return NULL;
		appendStringInfo(&b, ".%s", strVal(k));
	}
	return b.data;
}

/* the scalar leaf of one value a row at the path of the document (-1: none) */
static int
path_leaf(const Lower *l, const List *path)
{
	const SiftColSchema *sch = sift_agg_rel_leaves(l->rel);

	for (int c = 0; c < sch->ncols; c++)
	{
		const SiftColDef *d = &sch->cols[c];
		const char *text = d->attno == l->att && d->name != NULL && d->kind == SIFT_COLK_SCALAR && d->parent < 0 && sift_col_def_has_kinds(d) ? path_text(d->name, path) : NULL;

		if (text != NULL && strcmp(d->path, text) == 0)
			return c;
	}
	return -1;
}

static Var *
vatt(const Lower *l, int base, int leaf, Oid typid)
{
	return makeVar(l->rel->relid, base + leaf, typid, -1, typid == TEXTOID ? C_COLLATION_OID : InvalidOid, 0);
}

static Expr *
equals(Var *v, Datum value)
{
	const Oid	opno = v->vartype == TEXTOID ? TextEqualOperator : get_opfamily_member(INTEGER_BTREE_FAM_OID, INT8OID, INT8OID, BTEqualStrategyNumber);
	OpExpr	   *e = (OpExpr *) make_opclause(opno, BOOLOID, false, (Expr *) v, (Expr *) makeConst(v->vartype, -1, v->varcollid, v->vartype == TEXTOID ? -1 : 8, value, false,
																									 v->vartype != TEXTOID), InvalidOid, v->varcollid);

	set_opfuncid(e);
	return (Expr *) e;
}

static void
type_test(Lower *l, int leaf, const char *type)
{
	l->tests = lappend(l->tests, equals(vatt(l, SIFT_AGG_JTYPE_VATT, leaf, TEXTOID), CStringGetTextDatum(type)));
}

/* an integer of the range of the integer leaf d */
static bool
leaf_int(const SiftColDef *d, Numeric num, int64 *out)
{
	bool		err = false;
	const int64 lim = d->type == SIFT_COLT_INT2 ? PG_INT16_MAX : d->type == SIFT_COLT_INT4 ? PG_INT32_MAX : PG_INT64_MAX;

	*out = sift_numeric_int8(num, &err);
	return !err && *out >= -lim - 1 && *out <= lim && DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum(num), NumericGetDatum(int64_to_numeric(*out))));
}

/* the value at the path is the scalar v */
static Expr *
numeric_member_test(const Lower *l, const List *path, const JsonbValue *v)
{
	Expr	   *member = (Expr *) copyObject(l->doc);

	foreach_node(String, key, path)
	{
		Const	   *name = makeConst(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, CStringGetTextDatum(strVal(key)), false, false);

		member = (Expr *) makeFuncExpr(F_JSONB_OBJECT_FIELD, JSONBOID, list_make2(member, name), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
	}
	return (Expr *) makeFuncExpr(F_JSONB_EQ, BOOLOID,
		list_make2(member, makeConst(JSONBOID, -1, InvalidOid, -1, JsonbPGetDatum(JsonbValueToJsonb(unconstify(JsonbValue *, v))), false, false)),
		InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL);
}

/*
 * an integer below 2^53 that the float8 leaf d holds of the member at the path is exactly the member's number (col/shred/dec.c): the test of its value, which the member the scan reads
 * decides (numeric_member_match), for a top-level path or the member of a map
 */
static bool
float_int_test(Lower *l, const List *path, const SiftColDef *d, const JsonbValue *v, bool containment)
{
	int64		iv;

	if (!containment || l->rel->table != NULL || d->store != SIFT_COLS_F8 || l->doc->varattno >= SIFT_AGG_IXPR_VATT ||
		!leaf_int(d, v->val.numeric, &iv) || iv < -(INT64CONST(1) << 53) || iv > (INT64CONST(1) << 53))
		return false;
	l->tests = lappend(l->tests, numeric_member_test(l, path, v));
	return true;
}

/* the leaf of the values of the map whose member the path names (doc.a.* for doc -> 'a' -> 'k'), -1: none */
static int
map_value_leaf(const Lower *l, const List *path)
{
	const int	leaf = l->rel->ops->jsonb->member_leaf(l->rel->reloid, l->att, path);

	return leaf >= 0 && sift_agg_rel_leaves(l->rel)->cols[leaf].parent >= 0 ? leaf : -1;
}

static bool
lower_scalar(Lower *l, const List *path, const JsonbValue *v, bool containment)
{
	const int	leaf = path_leaf(l, path);
	const SiftColDef *d = leaf >= 0 ? &sift_agg_rel_leaves(l->rel)->cols[leaf] : NULL;
	const bool	text_leaf = d != NULL && (d->store == SIFT_COLS_STR || (d->store == SIFT_COLS_INT && d->type == SIFT_COLT_BOOL));
	int			map;
	int64		iv;

	if (d == NULL)
		return v->type == jbvNumeric && (map = map_value_leaf(l, path)) >= 0 && float_int_test(l, path, &sift_agg_rel_leaves(l->rel)->cols[map], v, containment);
	switch (v->type)
	{
		case jbvNull:
			type_test(l, leaf, "null");
			return true;
		case jbvString:
		case jbvBool:
			if (!text_leaf)
				return false;
			type_test(l, leaf, v->type == jbvString ? "string" : "boolean");
			l->tests = lappend(l->tests, equals(vatt(l, SIFT_AGG_JTEXT_VATT, leaf, TEXTOID), v->type == jbvString ?
												PointerGetDatum(cstring_to_text_with_len(v->val.string.val, v->val.string.len)) : CStringGetTextDatum(v->val.boolean ? "true" : "false")));
			return true;
		case jbvNumeric:
			if (float_int_test(l, path, d, v, containment))
				return true;
			if (d->store != SIFT_COLS_INT || (d->type != SIFT_COLT_INT2 && d->type != SIFT_COLT_INT4 && d->type != SIFT_COLT_INT8) || !leaf_int(d, v->val.numeric, &iv))
				return false;
			l->tests = lappend(l->tests, equals(vatt(l, SIFT_AGG_JHELD_VATT, leaf, INT8OID), Int64GetDatum(iv)));
			return true;
		default:
			return false;
	}
}

/* every member of the object obj is contained by the value at its path below path: an empty object or an array is no test of the leaves */
static bool
lower_object(Lower *l, const List *path, JsonbContainer *obj)
{
	JsonbIterator *it = JsonbIteratorInit(obj);
	JsonbValue	k,
				v;

	if (JsonContainerSize(obj) == 0 || JsonbIteratorNext(&it, &k, true) != WJB_BEGIN_OBJECT)
		return false;
	while (JsonbIteratorNext(&it, &k, true) == WJB_KEY)
	{
		List	   *at = lappend(list_copy(path), makeString(pnstrdup(k.val.string.val, k.val.string.len)));

		(void) JsonbIteratorNext(&it, &v, true);
		if (v.type == jbvBinary ? !JsonContainerIsObject(v.val.binary.data) || !lower_object(l, at, v.val.binary.data) : !lower_scalar(l, at, &v, true))
			return false;
	}
	return true;
}

/* the document of the index that e is, or the chain of keys of one below it */
static bool
doc_path(Lower *l, const Expr *e, List **path)
{
	const Var  *doc = sift_agg_doc_chain(e, path);

	l->doc = doc;
	return doc != NULL && sift_agg_json_doc_att(l->rel, (const Expr *) doc, &l->att);
}

/* lhs @> rhs, lhs being the document or a path below it, rhs a constant object */
static bool
lower_contains(Lower *l, const Expr *lhs, const Expr *rhs)
{
	const Jsonb *c = jsonb_const(rhs);
	List	   *path;

	return c != NULL && JsonContainerIsObject(&c->root) && doc_path(l, lhs, &path) && lower_object(l, path, (JsonbContainer *) &c->root);
}

/* chain = constant (or commuted), chain a path of at least one key below the document and the constant a scalar */
static bool
lower_equal(Lower *l, const OpExpr *op)
{
	const Expr *lhs = linitial(op->args),
			   *rhs = lsecond(op->args);
	JsonbValue	v;
	List	   *path;

	if (jsonb_const(lhs) != NULL)
	{
		lhs = lsecond(op->args);
		rhs = linitial(op->args);
	}
	return jsonb_const(rhs) != NULL && JsonbExtractScalar((JsonbContainer *) &jsonb_const(rhs)->root, &v) && doc_path(l, lhs, &path) && path != NIL && lower_scalar(l, path, &v, false);
}

static bool
lower_positive(Lower *l, const Expr *clause)
{
	const OpExpr *op = (const OpExpr *) strip(clause);

	if (!IsA(op, OpExpr) || list_length(op->args) != 2)
		return false;
	switch (get_opcode(op->opno))
	{
		case F_JSONB_CONTAINS:
			return lower_contains(l, linitial(op->args), lsecond(op->args));
		case F_JSONB_CONTAINED:
			return lower_contains(l, lsecond(op->args), linitial(op->args));
		case F_JSONB_EQ:
			return lower_equal(l, op);
		default:
			return false;
	}
}

/* the presence leaf of the document, NULL where it is SQL NULL, which a scan reads as a column wherever the test is; the document itself when the index has none */
static Expr *
doc_present(const Lower *l, const Var *doc)
{
	const SiftColSchema *sch = sift_agg_rel_leaves(l->rel);

	for (int c = 0; c < sch->ncols; c++)
		if (sch->cols[c].attno == l->att && sift_col_def_is_present(&sch->cols[c]))
			return (Expr *) vatt(l, SIFT_AGG_JHELD_VATT, c, INT8OID);
	return (Expr *) copyObject(doc);
}

/* (doc @> c) IS NOT TRUE: the tests not all true (a test of a missing key, or of a SQL NULL document, is NULL) */
static bool
lower_none(Lower *l, const Expr *clause)
{
	BooleanTest *none = makeNode(BooleanTest);

	if (!lower_positive(l, clause))
		return false;
	*none = (BooleanTest) {.xpr.type = T_BooleanTest,.arg = make_ands_explicit(l->tests),.booltesttype = IS_NOT_TRUE,.location = -1};
	l->tests = list_make1(none);
	return true;
}

/* NOT (doc @> c), or (doc @> c) IS FALSE: doc IS NOT NULL and the tests not all true */
static bool
lower_negated(Lower *l, const Expr *clause)
{
	const OpExpr *op = (const OpExpr *) strip(clause);
	const Oid	fid = IsA(op, OpExpr) && list_length(op->args) == 2 ? get_opcode(op->opno) : InvalidOid;
	const Expr *lhs = fid == F_JSONB_CONTAINED ? strip(lsecond(op->args)) : fid == F_JSONB_CONTAINS ? strip(linitial(op->args)) : NULL;
	NullTest   *nt;

	if (lhs == NULL || !IsA(lhs, Var) || !lower_none(l, clause))
		return false;
	if (bms_is_member(((const Var *) lhs)->varattno, l->rel->notnull))
		return true;
	nt = makeNode(NullTest);
	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = doc_present(l, (const Var *) lhs),.nulltesttype = IS_NOT_NULL,.location = -1};
	l->tests = lappend(l->tests, nt);
	return true;
}

/* ---------------------------------------------------------------------------
 * doc @? 'strict $.k1..kn ? (@ == literal)' (or !=) and jsonb_path_exists(doc, .., silent => true), read for their truth
 *
 * In strict mode the path names a value only where the document and every key before the last are objects (else an error that @? and silent make NULL): exactly the rows whose leaf of
 * k1..kn holds a value. The filter compares it with the literal: of one JSON type by value, of two types it holds only for != with a null on one side (an array or an object compares only with a
 * null). The leaves decide every row: the JSON type, the text of a string or a boolean, the integer of an integer leaf (a number it does not hold is no integer of its range: never equal to a literal of that range).
 * A lax path unwraps the arrays of a document the leaves do not see, and an order of numbers needs the number a leaf may not hold: both stay PostgreSQL's.
 * ------------------------------------------------------------------------- */

typedef struct PathTest
{
	List	   *keys;
	bool		ne;
	Lit			lit;
} PathTest;

static bool
is_current(JsonPathItem *v)
{
	return v->type == jpiCurrent && !jspHasNext(v);
}

/* the keys and the literal of a strict path $.k1..kn ? (@ == literal), != or the literal first, n >= 1 */
static bool
path_test(const JsonPath *jp, const Jsonb *vars, PathTest *t)
{
	JsonPathItem v,
				next,
				cmp,
				lhs,
				rhs;
	bool		more;

	if (jp->header & JSONPATH_LAX)
		return false;
	jspInit(&v, unconstify(JsonPath *, jp));
	t->keys = NIL;
	while ((more = jspGetNext(&v, &next)) && next.type == jpiKey)
	{
		int32		len;
		const char *key = jspGetString(&next, &len);

		t->keys = lappend(t->keys, makeString(pnstrdup(key, len)));
		v = next;
	}
	if (!more || v.type == jpiRoot || next.type != jpiFilter || jspHasNext(&next))
		return false;
	jspGetArg(&next, &cmp);
	if (cmp.type != jpiEqual && cmp.type != jpiNotEqual)
		return false;
	t->ne = cmp.type == jpiNotEqual;
	jspGetLeftArg(&cmp, &lhs);
	jspGetRightArg(&cmp, &rhs);
	return (is_current(&lhs) && jsonpath_lit(&rhs, vars, &t->lit)) || (is_current(&rhs) && jsonpath_lit(&lhs, vars, &t->lit));
}

static bool
const_true(const Node *n)
{
	n = strip_relabel(unconstify(Node *, n));
	return IsA(n, Const) && !((const Const *) n)->constisnull && DatumGetBool(((const Const *) n)->constvalue);
}

/* the document, the path constant and the vars constant of @? or of a silent jsonb_path_exists (NULL: not one this file lowers) */
static const JsonPath *
path_call(const Expr *e, const Expr **doc, const Jsonb **vars)
{
	const List *args = IsA(e, OpExpr) ? ((const OpExpr *) e)->args : IsA(e, FuncExpr) ? ((const FuncExpr *) e)->args : NIL;
	const Oid	fid = IsA(e, OpExpr) ? get_opcode(((const OpExpr *) e)->opno) : IsA(e, FuncExpr) ? ((const FuncExpr *) e)->funcid : InvalidOid;
	const Const *path;
	bool		ok = true;

	if (!((fid == F_JSONB_PATH_EXISTS_OPR && list_length(args) == 2) || (fid == F_JSONB_PATH_EXISTS && list_length(args) == 4 && const_true(lfourth(args)))))
		return NULL;
	*vars = list_length(args) == 4 ? jsonpath_vars(lthird(args), &ok) : NULL;
	path = (const Const *) strip(lsecond(args));
	*doc = linitial(args);
	return ok && IsA(path, Const) && !path->constisnull ? DatumGetJsonPathP(path->constvalue) : NULL;
}

static Expr *
not_null(Expr *e)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = e,.nulltesttype = IS_NOT_NULL,.location = -1};
	return (Expr *) nt;
}

/* v <> value, or v = value */
static Expr *
compare(Var *v, bool ne, Datum value)
{
	OpExpr	   *e = (OpExpr *) equals(v, value);

	if (ne)
	{
		e->opno = get_negator(e->opno);
		e->opfuncid = InvalidOid;
		set_opfuncid(e);
	}
	return (Expr *) e;
}

typedef struct PathCase
{
	Lower	   *l;
	int			leaf;
	CaseExpr   *c;
} PathCase;

static void
arm(PathCase *pc, const char *type, Expr *cond, Expr *result)
{
	CaseWhen   *w = makeNode(CaseWhen);
	Expr	   *is_type = equals(vatt(pc->l, SIFT_AGG_JTYPE_VATT, pc->leaf, TEXTOID), CStringGetTextDatum(type));

	w->expr = cond == NULL ? is_type : make_andclause(list_make2(is_type, cond));
	w->result = result;
	w->location = -1;
	pc->c->args = lappend(pc->c->args, w);
}

/* the arms of the literal's own type: false when the leaf does not hold values of that type exactly */
static bool
own_arms(PathCase *pc, const PathTest *t)
{
	const SiftColDef *d = &sift_agg_rel_leaves(pc->l->rel)->cols[pc->leaf];
	const bool	text_leaf = d->store == SIFT_COLS_STR || (d->store == SIFT_COLS_INT && d->type == SIFT_COLT_BOOL);
	const bool	int_leaf = d->store == SIFT_COLS_INT && (d->type == SIFT_COLT_INT2 || d->type == SIFT_COLT_INT4 || d->type == SIFT_COLT_INT8);
	int64		iv;

	switch (t->lit.kind)
	{
		case 'z':
			arm(pc, "null", NULL, (Expr *) makeBoolConst(!t->ne, false));
			arm(pc, "array", NULL, (Expr *) makeBoolConst(t->ne, false));
			arm(pc, "object", NULL, (Expr *) makeBoolConst(t->ne, false));
			return true;
		case 's':
		case 'b':
			if (!text_leaf)
				return false;
			arm(pc, t->lit.kind == 's' ? "string" : "boolean", NULL, compare(vatt(pc->l, SIFT_AGG_JTEXT_VATT, pc->leaf, TEXTOID), t->ne, t->lit.kind == 's' ?
												  PointerGetDatum(cstring_to_text_with_len(t->lit.s, t->lit.len)) : CStringGetTextDatum(t->lit.b ? "true" : "false")));
			return true;
		default:
			if (!int_leaf || !leaf_int(d, t->lit.num, &iv))
				return false;
			{
				Var		   *held = vatt(pc->l, SIFT_AGG_JHELD_VATT, pc->leaf, INT8OID);

				arm(pc, "number", not_null((Expr *) copyObject(held)), compare(held, t->ne, Int64GetDatum(iv)));
				arm(pc, "number", NULL, (Expr *) makeBoolConst(t->ne, false));
			}
			return true;
	}
}

static const char *
lit_type(char kind)
{
	return kind == 's' ? "string" : kind == 'n' ? "number" : kind == 'b' ? "boolean" : "null";
}

/* CASE on the JSON type of the leaf: of the literal's type the comparison, of another scalar type whether it is != with a null, no value NULL */
static bool
lower_path_exists(Lower *l, const Expr *e)
{
	static const char *const scalars[] = {"string", "number", "boolean", "null"};
	const Expr *doc;
	const Jsonb *vars;
	const JsonPath *jp = path_call(e, &doc, &vars);
	PathTest	t;
	List	   *path;
	PathCase	pc = {.l = l};

	if (jp == NULL || !path_test(jp, vars, &t) || !doc_path(l, doc, &path) || (pc.leaf = path_leaf(l, list_concat(path, t.keys))) < 0)
		return false;
	pc.c = makeNode(CaseExpr);
	pc.c->casetype = BOOLOID;
	pc.c->defresult = (Expr *) makeBoolConst(false, true);
	pc.c->location = -1;
	if (!own_arms(&pc, &t))
		return false;
	for (int i = 0; i < lengthof(scalars); i++)
		if (strcmp(scalars[i], lit_type(t.lit.kind)) != 0)
			arm(&pc, scalars[i], NULL, (Expr *) makeBoolConst(t.ne && (t.lit.kind == 'z' || strcmp(scalars[i], "null") == 0), false));
	l->tests = list_make1(pc.c);
	return true;
}

/* the containment, its NOT, or IS TRUE, IS FALSE or IS NOT TRUE of it */
static bool
lower_clause(Lower *l, const Expr *clause)
{
	const Expr *e = strip(clause);
	const BooleanTest *bt = IsA(e, BooleanTest) ? (const BooleanTest *) e : NULL;

	if (is_notclause(e))
		return lower_negated(l, get_notclausearg(e));
	if (bt == NULL)
		return lower_path_exists(l, e) || lower_positive(l, e);
	switch (bt->booltesttype)
	{
		case IS_TRUE:
			return lower_path_exists(l, strip(bt->arg)) || lower_positive(l, bt->arg);
		case IS_FALSE:
			return lower_negated(l, bt->arg);
		case IS_NOT_TRUE:
			return lower_none(l, bt->arg);
		default:
			return false;
	}
}

List *
sift_agg_contains_quals(const SiftAggRel *rel, const Expr *clause)
{
	Lower		l = {.rel = rel};

	if (sift_agg_rel_leaves(rel) == NULL || !sift_agg_values_exact(rel) || !rel->ops->jsonb->exact_values)
		return NIL;
	return lower_clause(&l, clause) ? l.tests : NIL;
}

/* An expression a fold may drop unevaluated: PostgreSQL evaluates it for each row, and it raises nothing, calls nothing volatile and starts no sub-plan */
static bool
discardable(Node *n)
{
	return !agg_node_may_raise(n) && !contain_volatile_functions(n) && !contain_subplans(n);
}

Node *
sift_agg_null_test_folded(const SiftAggRel *rel, const Node *n)
{
	const NullTest *nt = IsA(n, NullTest) ? (const NullTest *) n : NULL;
	const BooleanTest *bt = IsA(n, BooleanTest) ? (const BooleanTest *) n : NULL;
	const Expr *arg = bt != NULL ? bt->arg : is_notclause(n) ? get_notclausearg(n) : NULL;
	NullTest   *flip;

	if (nt != NULL && !nt->argisrow && IsA(nt->arg, Var) && ((const Var *) nt->arg)->varno == rel->relid && ((const Var *) nt->arg)->varlevelsup == 0 &&
		bms_is_empty(((const Var *) nt->arg)->varnullingrels) && bms_is_member(((const Var *) nt->arg)->varattno, rel->notnull))
		return (Node *) makeBoolConst(nt->nulltesttype == IS_NOT_NULL, false);
	if (arg == NULL || !IsA(arg, NullTest) || ((const NullTest *) arg)->argisrow)
		return NULL;
	if (bt != NULL && (bt->booltesttype == IS_TRUE || bt->booltesttype == IS_NOT_FALSE))
		return copyObject((Node *) arg);
	if (bt != NULL && (bt->booltesttype == IS_UNKNOWN || bt->booltesttype == IS_NOT_UNKNOWN))
		return discardable((Node *) ((const NullTest *) arg)->arg) ? (Node *) makeBoolConst(bt->booltesttype == IS_NOT_UNKNOWN, false) : NULL;
	flip = copyObject((NullTest *) arg);
	flip->nulltesttype = flip->nulltesttype == IS_NULL ? IS_NOT_NULL : IS_NULL;
	return (Node *) flip;
}

bool
sift_agg_json_payload_member(const char *payload, uint32 len, const List *keys, MemoryContext cx, const char **out, uint32 *outlen)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	Jsonb	   *jb = memcpy(palloc(len), payload, len);

	foreach_node(String, k, keys)
	{
		JsonbValue	key = {.type = jbvString,.val.string = {.val = strVal(k),.len = strlen(strVal(k))}};
		JsonbValue *v = JB_ROOT_IS_OBJECT(jb) ? findJsonbValueFromContainer(&jb->root, JB_FOBJECT, &key) : NULL;

		jb = v != NULL ? JsonbValueToJsonb(v) : NULL;
		if (jb == NULL)
			break;
	}
	MemoryContextSwitchTo(old);
	*out = (const char *) jb;
	*outlen = jb != NULL ? VARSIZE(jb) : 0;
	return jb != NULL;
}
