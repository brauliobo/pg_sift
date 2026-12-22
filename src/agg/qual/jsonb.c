/*
 * agg/qual/jsonb.c - the keys of the jsonb documents of an index of format major 2 as the aggregate scan of Sift Aggregate reads them: the leaf of a top-level key (col/f2/rel.c) says on which rows
 * `doc ? 'k'` holds and of which JSON type the value is (jsonb_typeof), and holds the value of the rows that are of its type; the other rows keep their value as the payload of an exception.
 */
/* check-memory: allow-allocs every array here follows the quals of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "catalog/namespace.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/jsonb.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"

#include "agg/agg.h"
#include "agg/ht/ht.h"
#include "agg/engine.h"
#include "agg/qual/contains.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/unnest/jsonb.h"
#include "col/am.h"
#include "core/errctx.h"
#include "core/int_key.h"

static inline const Expr *strip(const Expr *e) { while (e && IsA(e, RelabelType)) e = ((const RelabelType *) e)->arg; return e; }
static inline Oid func_of(const Expr *e) { return IsA(e, OpExpr) ? get_opcode(((const OpExpr *) e)->opno) : IsA(e, FuncExpr) ? ((const FuncExpr *) e)->funcid : InvalidOid; }
static inline List *args_of(const Expr *e) { return IsA(e, OpExpr) ? ((const OpExpr *) e)->args : IsA(e, FuncExpr) ? ((const FuncExpr *) e)->args : NIL; }

static const char *
text_const(const Expr *e)
{
	const Const *c = (const Const *) strip(e);

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == TEXTOID ? TextDatumGetCString(c->constvalue) : NULL;
}

const SiftColSchema *
sift_agg_rel_leaves(const SiftAggRel *rel)
{
	return rel->table != NULL ? rel->table->leaves : rel->colrel != NULL ? rel->colrel->schema : NULL;
}

/* The column of the index (1-based) that holds the jsonb attribute e is, or the expression column of the index e stands for (SIFT_AGG_IXPR_VATT), and is shredded; of a table, the attribute that has the leaves of declared paths */
static bool
doc_of(const SiftAggRel *rel, const Expr *e, int *att)
{
	const Var  *v = (const Var *) strip(e);

	if (v == NULL || !IsA(v, Var) || v->varno != rel->relid || v->varlevelsup != 0 || v->vartype != JSONBOID)
		return false;
	if (rel->table != NULL)
	{
		*att = v->varattno;
		return v->varattno > 0 && v->varattno <= rel->table->natts && rel->table->att_nleaves[v->varattno] > 1;
	}
	*att = v->varattno - SIFT_AGG_IXPR_VATT;
	if (*att > 0 && *att <= rel->index->ncolumns)
		return rel->colrel->json[*att];
	for (int i = 0; i < rel->index->ncolumns; i++)
		if (rel->index->indexkeys[i] == v->varattno)
		{
			*att = i + 1;
			return rel->colrel->json[i + 1];
		}
	return false;
}

bool
sift_agg_json_doc_att(const SiftAggRel *rel, const Expr *e, int *att)
{
	return doc_of(rel, e, att);
}

/* the leaf of the format of the relation at the path of the document attribute att (-1: none) */
static int
path_leaf(const SiftAggRel *rel, int att, const List *path)
{
	const SiftJsonbOps *jsonb = rel->ops != NULL ? rel->ops->jsonb : NULL;

	return jsonb == NULL ? -1 : jsonb->key_leaf(rel->table != NULL ? rel->reloid : rel->index->indexoid, rel->table != NULL, att, path);
}

/* the leaf of the format of the relation that keeps whether the key is on the rows of the document attribute att (-1: none keeps it) */
static int
key_leaf(const SiftAggRel *rel, int att, const char *key)
{
	return path_leaf(rel, att, list_make1(makeString(pstrdup(key))));
}

/* the format tests whether the key is on a document with the leaf of the key; the leaves of a sift_table keep no presence of their key (a document that is no object and holds it) */
static bool
exists_leaf(const SiftAggRel *rel, int att, const char *key)
{
	return rel->table == NULL && rel->ops != NULL && rel->ops->jsonb != NULL && rel->ops->jsonb->key_exists && key_leaf(rel, att, key) >= 0;
}

/* the empty path '{}' of a #>> */
static bool
empty_path(const Expr *e)
{
	const Const *c = (const Const *) strip(e);

	return c != NULL && IsA(c, Const) && !c->constisnull && c->consttype == TEXTARRAYOID && ARR_NDIM(DatumGetArrayTypeP(c->constvalue)) == 0;
}

/* the one key of a path of one element: '{k}' of #> and #>>, or the k of the variadic path of jsonb_extract_path(doc, 'k') and jsonb_extract_path_text(doc, 'k') */
static const char *
path_key(const Expr *e)
{
	const Expr *a = strip(e);
	const Const *c = (const Const *) a;
	Datum	   *el;
	bool	   *nl;
	int			n;

	if (a != NULL && IsA(a, ArrayExpr) && list_length(((const ArrayExpr *) a)->elements) == 1)
		return text_const(linitial(((const ArrayExpr *) a)->elements));
	if (a == NULL || !IsA(a, Const) || c->constisnull || c->consttype != TEXTARRAYOID || ARR_NDIM(DatumGetArrayTypeP(c->constvalue)) != 1)
		return NULL;
	deconstruct_array_builtin(DatumGetArrayTypeP(c->constvalue), TEXTOID, &el, &nl, &n);
	return n == 1 && !nl[0] ? TextDatumGetCString(el[0]) : NULL;
}

/* a key that a path or a subscript reads as the key of an object whatever the document is: one an array would read as the index of an element is not */
static bool
object_key(const char *key)
{
	return key != NULL && strchr(" +-0123456789", key[strspn(key, " \t\n\r\v\f")]) == NULL;
}

/* doc -> 'k' as a call with a path of one key: jsonb_extract_path(doc, 'k') or doc #> '{k}' (as_text false), jsonb_extract_path_text(doc, 'k') or doc #>> '{k}' (as_text true) */
static bool
path_member(const Expr *e, bool as_text, const Var **doc, const char **key)
{
	const List *args = e != NULL ? args_of(e) : NIL;

	if (e == NULL || func_of(e) != (as_text ? F_JSONB_EXTRACT_PATH_TEXT : F_JSONB_EXTRACT_PATH) || list_length(args) != 2 || !object_key(*key = path_key(lsecond(args))))
		return false;
	*doc = (const Var *) strip(linitial(args));
	return *doc != NULL && IsA(*doc, Var);
}

/* the keys of doc['k1']['k2'].. that reads the members of objects (doc -> 'k1' -> 'k2'), NIL for any other subscript */
static List *
subscript_keys(const Expr *e)
{
	const SubscriptingRef *sr = (const SubscriptingRef *) e;
	List	   *keys = NIL;

	if (sr->refcontainertype != JSONBOID || sr->refassgnexpr != NULL || sr->reflowerindexpr != NIL)
		return NIL;
	foreach_ptr(Expr, k, sr->refupperindexpr)
	{
		const char *key = text_const(k);

		if (!object_key(key))
			return NIL;
		keys = lappend(keys, makeString(pstrdup(key)));
	}
	return keys;
}

bool
sift_agg_json_member(const Expr *e, bool as_text, const Var **doc, const char **key)
{
	const List *args;

	e = strip(e);
	if (path_member(e, as_text, doc, key))
		return true;
	if (as_text && e != NULL && func_of(e) == F_JSONB_EXTRACT_PATH_TEXT && list_length(args_of(e)) == 2 && empty_path(lsecond(args_of(e))))
	{
		e = strip(linitial(args_of(e)));
		as_text = false;
	}
	if (e != NULL && IsA(e, SubscriptingRef))
	{
		List	   *keys = subscript_keys(e);

		*doc = (const Var *) strip(((const SubscriptingRef *) e)->refexpr);
		*key = list_length(keys) == 1 ? strVal(linitial(keys)) : NULL;
		return !as_text && *key != NULL && IsA(*doc, Var);
	}
	args = e != NULL ? args_of(e) : NIL;
	if (e == NULL || func_of(e) != (as_text ? F_JSONB_OBJECT_FIELD_TEXT : F_JSONB_OBJECT_FIELD) || list_length(args) != 2)
		return false;
	*doc = (const Var *) strip(linitial(args));
	*key = text_const(lsecond(args));
	return *doc != NULL && IsA(*doc, Var) && *key != NULL;
}

/*
 * doc -> 'k' or doc['k'] (as_text false), doc ->> 'k' or its #>> '{}' (as_text true) of such a document, and the leaf of its key (-1: none keeps it); as text, also
 * doc -> 'k1' .. ->> 'kn' and the leaf of its path (*key is not set)
 */
static int
field_leaf(const SiftAggRel *rel, const Expr *e, bool as_text, int *att, const char **key)
{
	const Var  *doc;
	List	   *path = NIL;

	if (!sift_agg_json_member(e, as_text, &doc, key) &&
		(!as_text || (doc = sift_agg_doc_chain(e, &path)) == NULL || list_length(path) < 2 || exprType((const Node *) e) != TEXTOID))
		return -1;
	if (!doc_of(rel, (const Expr *) doc, att))
		return -1;
	return path != NIL ? path_leaf(rel, *att, path) : key_leaf(rel, *att, *key);
}

/* e is a link of a chain over a document (*link): `->` or `->>`, or jsonb_extract_path(doc, ..) and its text; the constant object key it reads (NULL: none) */
static const char *
chain_link(const Expr *e, bool *link)
{
	const Oid	fn = func_of(e);
	const char *key;

	*link = list_length(args_of(e)) == 2 && (fn == F_JSONB_OBJECT_FIELD || fn == F_JSONB_OBJECT_FIELD_TEXT || fn == F_JSONB_EXTRACT_PATH || fn == F_JSONB_EXTRACT_PATH_TEXT);
	if (!*link)
		return NULL;
	if (fn == F_JSONB_OBJECT_FIELD || fn == F_JSONB_OBJECT_FIELD_TEXT)
		return text_const(lsecond(args_of(e)));
	key = path_key(lsecond(args_of(e)));
	return object_key(key) ? key : NULL;
}

const Var *
sift_agg_doc_chain(const Expr *e, List **path)
{
	*path = NIL;
	for (e = strip(e); e != NULL; e = strip(e))
	{
		bool		link;
		const char *key;

		if (IsA(e, SubscriptingRef))
		{
			List	   *keys = subscript_keys(e);

			if (keys == NIL)
				return NULL;
			*path = list_concat(keys, *path);
			e = ((const SubscriptingRef *) e)->refexpr;
			continue;
		}
		key = chain_link(e, &link);
		if (!link)
			break;
		if (key == NULL)
			return NULL;
		*path = lcons(makeString(pstrdup(key)), *path);
		e = linitial(args_of(e));
	}
	return e != NULL && IsA(e, Var) && ((const Var *) e)->vartype == JSONBOID ? (const Var *) e : NULL;
}

static bool
scalar_leaf(const SiftAggRel *rel, int leaf)
{
	return leaf >= 0 && sift_agg_rel_leaves(rel)->cols[leaf].kind == SIFT_COLK_SCALAR;
}

static uint32
type_bit(const char *name)
{
	static const struct
	{
		const char *name;
		uint8		tag;
	}			types[] = {{"string", SIFT_COLTAG_STRING}, {"number", SIFT_COLTAG_NUMBER}, {"boolean", SIFT_COLTAG_BOOLEAN}, {"object", SIFT_COLTAG_OBJECT},
	{"array", SIFT_COLTAG_ARRAY}, {"null", SIFT_COLTAG_JNULL}};

	for (int i = 0; i < lengthof(types); i++)
		if (strcmp(types[i].name, name) == 0)
			return (uint32) 1 << types[i].tag;
	return 0;
}

/* jsonb_typeof(..) = 'type' or = ANY (ARRAY['type', ..]), or IS NOT NULL of it (any type: the key is there): the call and the set of types */
static bool
typeof_test(const Expr *clause, const Expr **call, uint32 *mask)
{
	*mask = 0;
	if (IsA(clause, NullTest) && ((const NullTest *) clause)->nulltesttype == IS_NOT_NULL && !((const NullTest *) clause)->argisrow)
	{
		*call = strip(((const NullTest *) clause)->arg);
		*mask = type_bit("string") | type_bit("number") | type_bit("boolean") | type_bit("object") | type_bit("array") | type_bit("null");
		return true;
	}
	if (IsA(clause, OpExpr) && get_opcode(((const OpExpr *) clause)->opno) == F_TEXTEQ && list_length(((const OpExpr *) clause)->args) == 2 &&
		agg_coll_det(((const OpExpr *) clause)->inputcollid))
	{
		const OpExpr *op = (const OpExpr *) clause;
		const char *name = text_const(lsecond(op->args));

		*call = name != NULL ? strip(linitial(op->args)) : strip(lsecond(op->args));
		if (name == NULL)
			name = text_const(linitial(op->args));
		if (name == NULL)
			return false;
		*mask = type_bit(name);
		return true;
	}
	if (IsA(clause, ScalarArrayOpExpr) && ((const ScalarArrayOpExpr *) clause)->useOr && get_opcode(((const ScalarArrayOpExpr *) clause)->opno) == F_TEXTEQ &&
		agg_coll_det(((const ScalarArrayOpExpr *) clause)->inputcollid))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;
		const Const *arr = (const Const *) strip(lsecond(sa->args));
		Datum	   *el;
		bool	   *nl;
		int			n;

		if (!IsA(arr, Const) || arr->constisnull || ARR_ELEMTYPE(DatumGetArrayTypeP(arr->constvalue)) != TEXTOID)
			return false;
		deconstruct_array_builtin(DatumGetArrayTypeP(arr->constvalue), TEXTOID, &el, &nl, &n);
		for (int i = 0; i < n; i++)
			if (!nl[i])
				*mask |= type_bit(TextDatumGetCString(el[i]));
		*call = strip(linitial(sa->args));
		return true;
	}
	return false;
}

static List *
qual_of(int kind, int att, const char *key, uint32 mask)
{
	return list_make4(makeInteger(kind), makeInteger(att), makeString(pstrdup(key)), makeInteger((int) mask));
}

List *
sift_agg_json_qual(const SiftAggRel *rel, const Expr *clause)
{
	const Expr *call;
	const char *key;
	uint32		mask;
	int			att;

	clause = strip(clause);
	if (func_of(clause) == F_JSONB_EXISTS && list_length(args_of(clause)) == 2)
	{
		key = text_const(lsecond(args_of(clause)));
		if (key != NULL && doc_of(rel, linitial(args_of(clause)), &att) && exists_leaf(rel, att, key))
			return qual_of(JQ_EXISTS, att, key, 0);
		return NIL;
	}
	if (typeof_test(clause, &call, &mask) && func_of(call) == F_JSONB_TYPEOF && list_length(args_of(call)) == 1)
	{
		const int	leaf = field_leaf(rel, linitial(args_of(call)), false, &att, &key);

		if (scalar_leaf(rel, leaf))
			return qual_of(JQ_TYPE, att, key, mask);
	}
	return NIL;
}

typedef struct VarsCtx
{
	const SiftAggRel *rel;
	bool		values;
	bool		truth;			/* the expression is read for its truth alone: a NULL is as false */
	SiftAggMemberVatt member;
	void	   *arg;
	bool		presence;		/* only the presence of keys and the members of maps: the scan of an unnest reads no other virtual column of a document */
	bool		guarded;		/* inside a conditional CASE/COALESCE branch: keep raising casts in the expression rather than eagerly shredding them */
	Bitmapset  *unguarded_members;	/* member vatts already emitted unguarded in this expression */
} VarsCtx;

/* the column of whether the document doc has the key (SIFT_AGG_JPRES_VATT + its leaf), of a format that reads it; InvalidAttrNumber: none */
static int
presence_vatt(const SiftAggRel *rel, const Expr *doc, const char *key)
{
	int			att;

	if (rel->ops == NULL || rel->ops->jsonb == NULL || !rel->ops->jsonb->key_presence || key == NULL || !doc_of(rel, doc, &att) || !exists_leaf(rel, att, key))
		return InvalidAttrNumber;
	return SIFT_AGG_JPRES_VATT + key_leaf(rel, att, key);
}

int
sift_agg_json_presence(const SiftAggRel *rel, const Expr *clause)
{
	clause = strip(clause);
	if (func_of(clause) != F_JSONB_EXISTS || list_length(args_of(clause)) != 2)
		return InvalidAttrNumber;
	return presence_vatt(rel, linitial(args_of(clause)), text_const(lsecond(args_of(clause))));
}

/* the non-NULL keys of the text[] constant of ?| and ?&: *empty is true when empty or all-NULL */
static bool
array_keys(const Expr *e, List **keys, bool *empty)
{
	const Const *c = (const Const *) strip(e);
	Datum	   *el;
	bool	   *nl;
	int			n;

	*keys = NIL;
	*empty = false;
	if (c == NULL || !IsA(c, Const) || c->constisnull || c->consttype != TEXTARRAYOID)
		return false;
	deconstruct_array_builtin(DatumGetArrayTypeP(c->constvalue), TEXTOID, &el, &nl, &n);
	for (int i = 0; i < n; i++)
		if (!nl[i])
			*keys = lappend(*keys, TextDatumGetCString(el[i]));
	*empty = (*keys == NIL);
	return true;
}

/* `doc ? 'k'`, `doc ?| keys` and `doc ?& keys` as presence columns (use_member false) or map member tests (use_member true); NULL: none */
static Node *
presence_of(const VarsCtx *ctx, const Expr *e, bool use_member, const Var **doc)
{
	const Oid	fn = func_of(e = strip(e));
	List	   *keys = NIL, *tests = NIL;
	bool		empty = false;
	int			att;

	*doc = list_length(args_of(e)) == 2 ? (const Var *) strip(linitial(args_of(e))) : NULL;
	if ((use_member ? (fn != F_JSONB_EXISTS_ANY && fn != F_JSONB_EXISTS_ALL) : (fn != F_JSONB_EXISTS && fn != F_JSONB_EXISTS_ANY && fn != F_JSONB_EXISTS_ALL)) ||
		*doc == NULL || !IsA(*doc, Var))
		return NULL;
	if (fn == F_JSONB_EXISTS)
		keys = list_make1((void *) text_const(lsecond(args_of(e))));
	else if (!array_keys(lsecond(args_of(e)), &keys, &empty))
		return NULL;
	if (empty)
		return !use_member && ctx->rel->table == NULL && ctx->rel->ops != NULL && ctx->rel->ops->jsonb != NULL && ctx->rel->ops->jsonb->key_presence &&
			doc_of(ctx->rel, (const Expr *) *doc, &att) ? makeBoolConst(fn == F_JSONB_EXISTS_ALL, false) : NULL;
	foreach_ptr(const char, key, keys)
	{
		Oid			typid = BOOLOID;
		Expr	   *f = use_member ? (Expr *) makeFuncExpr(F_JSONB_EXISTS, BOOLOID, list_make2((Expr *) *doc,
			(Expr *) makeConst(TEXTOID, -1, DEFAULT_COLLATION_OID, -1, CStringGetTextDatum(key), false, false)), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL) : NULL;
		const int	vatt = use_member ? ctx->member(ctx->arg, f, &typid) : presence_vatt(ctx->rel, (const Expr *) *doc, key);

		if (vatt == InvalidAttrNumber || typid != BOOLOID)
			return NULL;
		tests = lappend(tests, makeVar(ctx->rel->relid, vatt, BOOLOID, -1, InvalidOid, 0));
	}
	return list_length(tests) == 1 ? linitial(tests) : (Node *) (fn == F_JSONB_EXISTS_ANY ? make_orclause(tests) : make_andclause(tests));
}

static Expr *
doc_null_test(const Var *doc, NullTestType type)
{
	NullTest   *nt = makeNode(NullTest);

	*nt = (NullTest) {.xpr.type = T_NullTest,.arg = (Expr *) copyObject(doc),.nulltesttype = type,.location = -1};
	return (Expr *) nt;
}

static Node *
presence_test(const VarsCtx *ctx, const Node *n)
{
	const BooleanTest *bt = IsA(n, BooleanTest) ? (const BooleanTest *) n : NULL;
	const bool	negated = is_notclause(n);
	const Var  *doc;
	Node	   *pres = presence_of(ctx, bt != NULL ? bt->arg : negated ? get_notclausearg(n) : (const Expr *) n, false, &doc);
	const bool	nullable = pres != NULL && !bms_is_member(doc->varattno, ctx->rel->notnull);

	if (pres == NULL)
		return NULL;
	if (IsA(pres, Const))
	{
		const bool	val = DatumGetBool(((const Const *) pres)->constvalue);
		const bool	keep_null = bt != NULL && (bt->booltesttype == IS_NOT_TRUE || bt->booltesttype == IS_NOT_FALSE);
		const bool	want = bt == NULL ? (negated ? !val : val) : (bt->booltesttype == IS_TRUE || bt->booltesttype == IS_NOT_FALSE) ? val : !val;

		if (!ctx->truth || (bt != NULL && (bt->booltesttype == IS_UNKNOWN || bt->booltesttype == IS_NOT_UNKNOWN)))
			return NULL;
		return (!nullable || want == keep_null) ? (Node *) makeBoolConst(want, false) : (Node *) doc_null_test(doc, keep_null ? IS_NULL : IS_NOT_NULL);
	}
	if (bt == NULL && !negated)
		return !nullable || ctx->truth ? pres : NULL;
	if (!nullable || !ctx->truth || (bt != NULL && bt->booltesttype != IS_FALSE && bt->booltesttype != IS_NOT_FALSE))
		return NULL;
	return bt != NULL && bt->booltesttype == IS_NOT_FALSE ?
		(Node *) make_orclause(list_make2(pres, doc_null_test(doc, IS_NULL))) :
		(Node *) make_andclause(list_make2(make_notclause((Expr *) pres), doc_null_test(doc, IS_NOT_NULL)));
}

/* the format reads the values of the keys of a document as the heap does, or the scan runs alone, where a value no leaf holds is refused */
bool
sift_agg_values_exact(const SiftAggRel *rel)
{
	return rel->ops != NULL && rel->ops->jsonb != NULL;
}

/* the integers of a leaf of the type are integers of the cast's type */
bool
sift_agg_json_group(const SiftAggRel *rel, const Expr *e, SiftAggCol *out)
{
	const char *key;
	int			att;
	const int	leaf = field_leaf(rel, e, false, &att, &key);
	const SiftColDef *d = scalar_leaf(rel, leaf) ? &sift_agg_rel_leaves(rel)->cols[leaf] : NULL;

	if (d == NULL || !rel->ops->jsonb->exact_values || d->store != SIFT_COLS_STR || !sift_col_def_has_kinds(d) || (d->flags & SIFT_COLD_ASTEXT))
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = JSONBOID,.jleaf = leaf + 1};
	return true;
}

static bool
int_leaf_fits(const SiftColDef *d, Oid typid)
{
	const int	width = typid == INT2OID ? SIFT_COLT_INT2 : typid == INT4OID ? SIFT_COLT_INT4 : SIFT_COLT_INT8;

	return d->store == SIFT_COLS_INT && d->type >= SIFT_COLT_INT2 && d->type <= width;
}

/*
 * The leaf holds what the column reads: the strings of a text key, the numbers of a float8 key, the booleans of a bool key, the integers of an integer key (the writer keeps a number whose text is
 * no integer, 3.0, aside); the `->>` text of a boolean and the bool cast are read only by a format whose scan reads the other values from the exceptions of their rows (a value of
 * another JSON type is one), as `->>` gives them, and the integer casts where the plan reads them so (SiftAggRel.int_casts)
 */
static bool
leaf_reads(const SiftAggRel *rel, int leaf, Oid typid)
{
	const SiftColDef *d = &sift_agg_rel_leaves(rel)->cols[leaf];
	const bool	exact = rel->ops->jsonb->exact_values;
	const bool	bool_leaf = d->store == SIFT_COLS_INT && d->type == SIFT_COLT_BOOL && exact;

	switch (typid)
	{
		case FLOAT4OID:
			return d->store == SIFT_COLS_F4;
		case FLOAT8OID:
			return d->store == SIFT_COLS_F8;
		case BOOLOID:
			return bool_leaf;
		case NUMERICOID:
			return rel->numeric_paths && rel->int_casts && int_leaf_fits(d, INT8OID);
		case INT2OID:
		case INT4OID:
		case INT8OID:
			return rel->int_casts && int_leaf_fits(d, typid);
		default:
			return d->store == SIFT_COLS_STR || bool_leaf;
	}
}

bool
sift_agg_json_read(const SiftAggRel *rel, const Expr *e, SiftAggCol *out)
{
	const Expr *text = strip(e);
	const char *key;
	int			att,
				leaf;
	Oid			typid = TEXTOID;

	if (text != NULL && IsA(text, CoerceViaIO))
	{
		typid = ((const CoerceViaIO *) text)->resulttype;
		if (typid != FLOAT4OID && typid != FLOAT8OID && typid != NUMERICOID && typid != BOOLOID && !sift_oid_is_int(typid))
			return false;
		text = strip(((const CoerceViaIO *) text)->arg);
	}
	leaf = field_leaf(rel, text, true, &att, &key);
	if (!scalar_leaf(rel, leaf) || !sift_agg_values_exact(rel) || !leaf_reads(rel, leaf, typid))
		return false;
	*out = (SiftAggCol) {.attno = att,.typid = typid,.jleaf = leaf + 1,.jint = sift_oid_is_int(typid) || typid == NUMERICOID};
	return true;
}

/*
 * e reads a member of a document: its `->>` text, the float8 of that text, or the cast of its jsonb to float8, an integer or bool (a JSON null casts to NULL from PostgreSQL 18 on, where it
 * raised before, which the leaf does not tell). The document, the keys from it, the type and whether it is the cast of the jsonb; NULL: e is no such read
 */
static const Var *
member_read(const Expr *e, List **path, Oid *typid, bool *jsonb_cast)
{
	const Expr *x = strip(e);

	*jsonb_cast = x != NULL && IsA(x, FuncExpr) && list_length(args_of(x)) == 1 &&
		(func_of(x) == F_FLOAT4_JSONB || func_of(x) == F_FLOAT8_JSONB || func_of(x) == F_NUMERIC_JSONB || func_of(x) == F_INT2_JSONB || func_of(x) == F_INT4_JSONB || func_of(x) == F_INT8_JSONB || func_of(x) == F_BOOL_JSONB);
	if (*jsonb_cast && !SIFT_JSON_NULL_CAST_RAISES)
	{
		*typid = ((const FuncExpr *) x)->funcresulttype;
		return sift_agg_doc_chain(linitial(args_of(x)), path);
	}
	*typid = TEXTOID;
	if (x != NULL && func_of(x) == F_JSONB_EXISTS && list_length(args_of(x)) == 2)
	{
		const Expr *doc = strip(linitial(args_of(x)));
		const char *key = text_const(lsecond(args_of(x)));

		if (!IsA(doc, Var) || key == NULL)
			return NULL;
		*path = list_make1(makeString(pstrdup(key)));
		*typid = BOOLOID;
		return (const Var *) doc;
	}
	if (x != NULL && func_of(x) == F_JSONB_OBJECT_FIELD)
		*typid = JSONBOID;
	if (x != NULL && IsA(x, CoerceViaIO))
	{
		*typid = ((const CoerceViaIO *) x)->resulttype;
		if (*typid != FLOAT4OID && *typid != FLOAT8OID && *typid != NUMERICOID && !sift_oid_is_int(*typid))
			return NULL;
		x = ((const CoerceViaIO *) x)->arg;
	}
	return x != NULL && (IsA(x, OpExpr) || IsA(x, FuncExpr)) && (exprType((const Node *) x) == TEXTOID || *typid == JSONBOID) ? sift_agg_doc_chain(x, path) : NULL;
}

/* the leaf of a member holds what the read converts (text, float8, a wide enough integer, bool); a format without exact values casts the jsonb of a top-level leaf of its type alone (path_casts) */
static bool
member_leaf_reads(const SiftAggRel *rel, int leaf, Oid typid, bool jsonb_cast)
{
	const SiftColDef *d = &sift_agg_rel_leaves(rel)->cols[leaf];
	const bool	f8 = typid == FLOAT8OID || (sift_oid_is_int(typid) && d->store == SIFT_COLS_F8);
	const bool	cast = !jsonb_cast || rel->ops->jsonb->exact_values || (rel->ops->jsonb->path_casts && (d->parent < 0 ? f8 == (d->store == SIFT_COLS_F8) : f8 && d->store == SIFT_COLS_F8));

	if (typid == JSONBOID || (typid == BOOLOID && !jsonb_cast))
		return d->parent >= 0 && rel->ops->jsonb->exact_values;
	if (typid == TEXTOID && d->parent >= 0 && d->store != SIFT_COLS_INT && rel->ops->jsonb->exact_values)
		return true;
	if (typid == BOOLOID || typid == TEXTOID)
		return cast && (typid == BOOLOID ? d->store == SIFT_COLS_INT && d->type == SIFT_COLT_BOOL : d->store == SIFT_COLS_STR);
	if (typid == FLOAT4OID || typid == NUMERICOID)
		return cast && leaf_reads(rel, leaf, typid);
	return cast && (d->store == SIFT_COLS_F8 || (sift_oid_is_int(typid) && int_leaf_fits(d, typid)));
}

static bool
numeric_member_match(const SiftAggRel *rel, const Expr *e, SiftAggCol *out, List **path)
{
	const List *args = e != NULL ? args_of(e) : NIL;
	const Const *rhs = list_length(args) == 2 ? lsecond(args) : NULL;
	JsonbValue val;
	const Var  *doc;
	const SiftColDef *d;
	int			att;
	int			leaf;
	bool		err = false;
	int64		num;

	if (rel->table != NULL || e == NULL || func_of(e) != F_JSONB_EQ ||
		rhs == NULL || !IsA(rhs, Const) || rhs->constisnull || rhs->consttype != JSONBOID ||
		!JsonbExtractScalar(&DatumGetJsonbP(rhs->constvalue)->root, &val) || val.type != jbvNumeric)
		return false;
	doc = sift_agg_doc_chain(linitial(args), path);
	if (doc == NULL || *path == NIL || doc->varattno >= SIFT_AGG_IXPR_VATT || !doc_of(rel, (const Expr *) doc, &att) ||
		(leaf = rel->ops->jsonb->member_leaf(rel->reloid, att, *path)) < 0)
		return false;
	d = &sift_agg_rel_leaves(rel)->cols[leaf];
	num = sift_numeric_int8(val.val.numeric, &err);
	if (d->store != SIFT_COLS_F8 || d->kind != SIFT_COLK_SCALAR || err ||
		num < -(INT64CONST(1) << 53) || num > (INT64CONST(1) << 53) ||
		!DatumGetBool(DirectFunctionCall2(numeric_eq, NumericGetDatum(val.val.numeric), NumericGetDatum(int64_to_numeric(num)))))
		return false;
	*path = lappend(*path, makeConst(INT8OID, -1, InvalidOid, sizeof(int64), Int64GetDatum(num), false, FLOAT8PASSBYVAL));
	*out = (SiftAggCol) {.attno = att,.typid = BOOLOID,.jleaf = leaf + 1};
	return true;
}

bool
sift_agg_json_map_member(const SiftAggRel *rel, const Expr *e, SiftAggCol *out, List **path)
{
	const Var  *doc = NULL;
	const SiftJsonbOps *jsonb = rel->ops != NULL ? rel->ops->jsonb : NULL;
	Oid			typid;
	bool		jsonb_cast;
	int			att,
				leaf;

	if (jsonb != NULL && numeric_member_match(rel, e, out, path))
		return true;
	if (jsonb == NULL || jsonb->member_leaf == NULL || (doc = member_read(e, path, &typid, &jsonb_cast)) == NULL || *path == NIL || !doc_of(rel, (const Expr *) doc, &att) ||
		(leaf = jsonb->member_leaf(rel->reloid, att, *path)) < 0 || !member_leaf_reads(rel, leaf, typid, jsonb_cast))
		return false;
	const SiftColDef *d = &sift_agg_rel_leaves(rel)->cols[leaf];
	const bool text_int = sift_oid_is_int(typid) && !jsonb_cast;
	const bool map_int = rel->table == NULL && jsonb->exact_values && d->parent >= 0 && d->store == SIFT_COLS_INT;

	if (text_int && (doc->varattno >= SIFT_AGG_IXPR_VATT ||
					 (!map_int && ((!jsonb->exact_values && !jsonb->path_casts) || (rel->table != NULL && jsonb->exact_values) || d->store != SIFT_COLS_F8 || d->parent >= 0))))
		return false;
	if (d->parent < 0 && !jsonb_cast && !text_int)
		*path = NIL;
	*out = (SiftAggCol) {.attno = att,.typid = typid,.jleaf = leaf + 1,.jsonb_cast = jsonb_cast,.jint = typid == NUMERICOID};
	return true;
}

/* jsonb_typeof(doc -> 'key') of a shredded scalar key: the leaf of the key (-1: the expression is no such call) */
static int
typeof_leaf(const SiftAggRel *rel, const Node *n)
{
	const Expr *e = strip((const Expr *) n);
	const char *key;
	int			att,
				leaf;

	if (e == NULL || !IsA(e, FuncExpr) || func_of(e) != F_JSONB_TYPEOF || list_length(args_of(e)) != 1)
		return -1;
	leaf = field_leaf(rel, linitial(args_of(e)), false, &att, &key);
	return scalar_leaf(rel, leaf) && sift_agg_values_exact(rel) ? leaf : -1;
}

/* The virtual attribute of what n reads of a shredded scalar key (the type, the `->>` text of a text leaf, its float8 cast of a float8 leaf), InvalidAttrNumber for any other expression */
static int
read_vatt(const SiftAggRel *rel, const Node *n, bool values, Oid *typid)
{
	SiftAggCol	col;
	int			leaf;

	if ((leaf = typeof_leaf(rel, n)) >= 0)
	{
		*typid = TEXTOID;
		return SIFT_AGG_JTYPE_VATT + leaf;
	}
	if (!values || !sift_agg_json_read(rel, (const Expr *) n, &col))
		return InvalidAttrNumber;
	*typid = col.typid;
	return sift_agg_col_input_attno(&col);
}

static Node *
map_contains(const VarsCtx *ctx, const Expr *e)
{
	const Const *pat;
	const Expr *doc;
	Jsonb	   *jb;
	JsonbIterator *it;
	JsonbValue	key,
				value;
	List	   *tests = NIL;

	if (ctx->member == NULL || e == NULL || func_of(e) != F_JSONB_CONTAINS || list_length(args_of(e)) != 2)
		return NULL;
	doc = strip(linitial(args_of(e)));
	pat = lsecond(args_of(e));
	if (!IsA(doc, Var) || !IsA(pat, Const) || pat->constisnull)
		return NULL;
	jb = DatumGetJsonbP(pat->constvalue);
	if (!JB_ROOT_IS_OBJECT(jb) || JB_ROOT_COUNT(jb) == 0)
		return NULL;
	it = JsonbIteratorInit(&jb->root);
	(void) JsonbIteratorNext(&it, &key, true);
	while (JsonbIteratorNext(&it, &key, true) == WJB_KEY)
	{
		Expr	   *t;
		Oid			typid;
		int			att;

		(void) JsonbIteratorNext(&it, &value, true);
		if (value.type == jbvBinary)
			return NULL;
		t = make_opclause(OpernameGetOprid(list_make2(makeString("pg_catalog"), makeString("->")), JSONBOID, TEXTOID), JSONBOID, false,
			(Expr *) doc, (Expr *) makeConst(TEXTOID, -1, InvalidOid, -1, PointerGetDatum(cstring_to_text_with_len(key.val.string.val, key.val.string.len)), false, false),
			InvalidOid, InvalidOid);
		if ((att = ctx->member(ctx->arg, t, &typid)) == InvalidAttrNumber || typid != JSONBOID)
			return NULL;
		tests = lappend(tests, makeFuncExpr(F_JSONB_EQ, BOOLOID, list_make2(makeVar(ctx->rel->relid, att, JSONBOID, -1, InvalidOid, 0),
			makeConst(JSONBOID, -1, InvalidOid, -1, JsonbPGetDatum(JsonbValueToJsonb(&value)), false, false)), InvalidOid, InvalidOid, COERCE_EXPLICIT_CALL));
	}
	return (Node *) make_ands_explicit(tests);
}

static bool
unhandled_map_cast(const SiftAggRel *rel, const Node *n)
{
	const FuncExpr *f = (const FuncExpr *) n;
	const Expr *arg = IsA(n, CoerceViaIO) ? ((const CoerceViaIO *) n)->arg :
		IsA(n, FuncExpr) && f->funcformat != COERCE_EXPLICIT_CALL && list_length(f->args) == 1 ? linitial(f->args) : NULL;
	SiftAggCol	col;
	List	   *path;

	if (arg == NULL || !sift_agg_json_map_member(rel, arg, &col, &path))
		return false;
	return col.typid == JSONBOID || (col.typid == TEXTOID && path != NIL && sift_agg_rel_leaves(rel)->cols[col.jleaf - 1].store != SIFT_COLS_STR);
}

static Node *
vars_mutator(Node *n, VarsCtx *ctx)
{
	Oid			typid;
	int			vatt;
	const bool	truth = ctx->truth;
	Node	   *out;
	List	   *tests;

	if (n == NULL)
		return NULL;
	if ((!ctx->presence && (vatt = read_vatt(ctx->rel, n, ctx->values, &typid)) != InvalidAttrNumber &&
		 (!ctx->guarded || !sift_agg_vatt_raises(vatt) || typid != BOOLOID)) ||
		(ctx->values && ctx->member != NULL && (vatt = ctx->member(ctx->arg, (const Expr *) n, &typid)) != InvalidAttrNumber &&
		 (!ctx->guarded || !sift_agg_vatt_is_member(vatt) || typid == TEXTOID || typid == JSONBOID ||
		  bms_is_member(vatt - SIFT_AGG_JMEMBER_VATT, ctx->unguarded_members))))
	{ if (!ctx->guarded && sift_agg_vatt_is_member(vatt)) ctx->unguarded_members = bms_add_member(ctx->unguarded_members, vatt - SIFT_AGG_JMEMBER_VATT); return (Node *) makeVar(ctx->rel->relid, vatt, typid, -1, exprCollation(n), 0); }
	if (unhandled_map_cast(ctx->rel, n))
		return copyObject(n);
	if ((out = sift_agg_null_test_folded(ctx->rel, n)) != NULL)
		return vars_mutator(out, ctx);
	/* read for its truth, X IS TRUE is X and X IS FALSE is NOT X (pushed below its AND and OR): a NULL X is as false in each */
	if (ctx->truth && IsA(n, BooleanTest) && (((const BooleanTest *) n)->booltesttype == IS_TRUE || ((const BooleanTest *) n)->booltesttype == IS_FALSE))
		return vars_mutator(((const BooleanTest *) n)->booltesttype == IS_TRUE ? (Node *) ((const BooleanTest *) n)->arg : negate_clause(copyObject((Node *) ((const BooleanTest *) n)->arg)), ctx);
	if ((out = presence_test(ctx, n)) != NULL)
		return out;
	if (!ctx->presence && ctx->values && ctx->member != NULL && (out = presence_of(ctx, (const Expr *) n, true, &(const Var *){NULL})) != NULL)
		return out;
	if (ctx->truth && !ctx->presence)
	{
		if ((tests = sift_agg_contains_quals(ctx->rel, (const Expr *) n)) != NIL)
			return (Node *) make_ands_explicit(tests);
		if ((out = map_contains(ctx, (const Expr *) n)) != NULL)
			return out;
	}
	if (IsA(n, CaseExpr))
	{
		CaseExpr   *c = copyObject((CaseExpr *) n);
		const bool	was_guarded = ctx->guarded;
		List	   *args = NIL;
		ctx->truth = false;
		if (c->arg != NULL) c->arg = (Expr *) vars_mutator((Node *) c->arg, ctx);
		foreach_node(CaseWhen, w, c->args)
		{
			CaseWhen   *nw = palloc(sizeof(CaseWhen));
			const PlaceHolderVar *phv = c->arg == NULL && foreach_current_index(w) == 0 && IsA(w->expr, PlaceHolderVar) ? (const PlaceHolderVar *) w->expr : NULL;
			/* below_join(phv, TRUE) from placeholder.c is always true on fact rows; only unmatched preserved-dim rows see NULL */
			const bool	present_guard = phv != NULL && bms_is_empty(phv->phnullingrels) && IsA(phv->phexpr, Const) && ((const Const *) phv->phexpr)->consttype == BOOLOID && !((const Const *) phv->phexpr)->constisnull && DatumGetBool(((const Const *) phv->phexpr)->constvalue);
			*nw = *w;
			ctx->guarded = was_guarded || c->arg != NULL || foreach_current_index(w) > 0;
			ctx->truth = c->arg == NULL;
			nw->expr = (Expr *) vars_mutator((Node *) w->expr, ctx);
			ctx->guarded = present_guard ? was_guarded : true; ctx->truth = false;
			nw->result = (Expr *) vars_mutator((Node *) w->result, ctx);
			args = lappend(args, nw);
		}
		c->args = args;
		ctx->guarded = true; ctx->truth = false;
		c->defresult = (Expr *) vars_mutator((Node *) c->defresult, ctx);
		ctx->guarded = was_guarded; ctx->truth = truth;
		return (Node *) c;
	}
	if (IsA(n, CoalesceExpr))
	{
		CoalesceExpr *c = copyObject((CoalesceExpr *) n);
		const bool	was_guarded = ctx->guarded;
		List	   *args = NIL;
		ctx->truth = false;
		foreach_ptr(Node, arg, c->args)
		{ ctx->guarded = was_guarded || foreach_current_index(arg) > 0; args = lappend(args, vars_mutator(arg, ctx)); }
		c->args = args; ctx->guarded = was_guarded; ctx->truth = truth;
		return (Node *) c;
	}
	ctx->truth = (truth && (IsA(n, List) || is_andclause(n) || is_orclause(n))) ||
		(IsA(n, BooleanTest) && (((const BooleanTest *) n)->booltesttype == IS_TRUE || ((const BooleanTest *) n)->booltesttype == IS_NOT_TRUE));
	out = expression_tree_mutator(n, vars_mutator, ctx);
	ctx->truth = truth;
	return out;
}

Expr *
sift_agg_json_vars(const SiftAggRel *rel, const Expr *e, bool values, bool truth, SiftAggMemberVatt member, void *arg)
{
	VarsCtx		ctx = {rel, values, truth, member, arg};
	Expr	   *out = (Expr *) vars_mutator((Node *) e, &ctx);
	bms_free(ctx.unguarded_members);
	return out;
}

bool
sift_agg_json_type_col(const SiftAggRel *rel, const Var *v, SiftAggCol *out)
{
	const int	leaf = sift_agg_vatt_leaf(v->varattno);
	const SiftColSchema *leaves = sift_agg_rel_leaves(rel);
	const bool	held = leaves != NULL && leaf < leaves->ncols;

	if (held)
		*out = sift_agg_vatt_col(v->varattno, leaves->cols[leaf].attno, v->vartype, 0);
	return held;
}

typedef struct JsonLeaves
{
	Bitmapset  *value;			/* the leaves the statement reads a value of that raises for some JSON value (the float8 and the bool casts) */
	Bitmapset  *type;			/* the leaves it reads the JSON type of, anywhere but in a scan key */
} JsonLeaves;

/* the presence of a key is no test of a type: a row that has not the key has no value to read either; a read that raises for no value (the `->>` text, the integer a leaf holds) clashes with none */
static void
note_col(JsonLeaves *j, const SiftAggCol *c)
{
	if (c->jleaf > 0 && c->jmember == 0 && c->jtype && c->typid != BOOLOID)
		j->type = bms_add_member(j->type, c->jleaf - 1);
	else if (c->jleaf > 0 && c->jmember == 0 && !c->jtype && (c->typid == FLOAT8OID || c->typid == FLOAT4OID || c->typid == BOOLOID || c->jint))
		j->value = bms_add_member(j->value, c->jleaf - 1);
}

static void
note_vatt(JsonLeaves *j, int attno)
{
	if (sift_agg_vatt_is_type(attno) && !sift_agg_vatt_is_presence(attno))
		j->type = bms_add_member(j->type, sift_agg_vatt_leaf(attno));
	else if (sift_agg_vatt_raises(attno) && !sift_agg_vatt_is_member(attno))
		j->value = bms_add_member(j->value, sift_agg_vatt_leaf(attno));
}

static bool
note_vars(Node *n, JsonLeaves *j)
{
	if (n != NULL && IsA(n, Var) && sift_agg_vatt_is_json(((const Var *) n)->varattno))
		note_vatt(j, ((const Var *) n)->varattno);
	return n != NULL && expression_tree_walker(n, note_vars, j);
}

/*
 * PostgreSQL does not read the value of a row a test of its type leaves out (`FILTER (WHERE jsonb_typeof(d -> 'k') = 'number')` over `(d ->> 'k')::float8`), and the leaf cannot hold the strings among its
 * numbers: a statement that reads both the type and the value of one key in the batches would raise for a row the heap skips. Only the scan keys of the type test (SiftAggSpec.jsonqual) drop those rows first.
 */
bool
sift_agg_json_type_clash(const SiftAggSpec *s)
{
	JsonLeaves	j = {0};

	for (int i = 0; i < s->nkeys; i++)
		note_col(&j, &s->key[i]);
	for (int a = 0; a < s->naggs; a++)
	{
		note_col(&j, &s->agg[a].arg);
		note_col(&j, &s->agg[a].arg2);
		for (int c = 0; c < s->agg[a].nxcols; c++)
			note_col(&j, &s->agg[a].xcol[c]);
	}
	for (int f = 0; f < s->nfcols; f++)
		note_col(&j, &s->fcol[f]);
	for (int d = 0; d < s->nderive; d++)
		note_col(&j, &s->derive[d].src);
	foreach_ptr(List, item, s->pgexpr)
		for (int i = 1; i < list_length(lsecond(item)); i += SIFT_AGG_PGX_INTS)
			if (sift_agg_vatt_is_json(list_nth_int(lsecond(item), i)))
				note_vatt(&j, list_nth_int(lsecond(item), i));
	foreach_ptr(Node, clause, s->vqual)
		note_vars(clause, &j);
	return bms_overlap(j.value, j.type);
}

/*
 * The text of a number, a boolean or a document is what `->>` gives for such a value, which the leaf of a text key does not hold (it holds the strings, and a value of another type is an exception
 * the leaf reads as NULL): a comparison with a constant that no such value can be the text of is decided by the leaf alone.
 */
bool
sift_agg_json_text_unambiguous(const char *s)
{
	return s[0] != '\0' && strchr("0123456789+-.{[", s[0]) == NULL && strcmp(s, "true") != 0 && strcmp(s, "false") != 0 && strcmp(s, "null") != 0 &&
		pg_strcasecmp(s, "nan") != 0 && pg_strcasecmp(s, "infinity") != 0;
}

Expr *
sift_agg_json_text_qual(const SiftAggRel *rel, const OpExpr *op)
{
	const Expr *l;
	const Const *c;
	SiftAggCol	col;
	OpExpr	   *q;

	if (list_length(op->args) != 2 || get_opcode(op->opno) != F_TEXTEQ || !sift_text_bytes_equal(op->inputcollid))
		return NULL;
	l = strip(linitial(op->args));
	c = (const Const *) strip(lsecond(op->args));
	if (c != NULL && IsA(l, Const) && !IsA(c, Const))
	{
		const Expr *t = l;
		l = (const Expr *) c;
		c = (const Const *) t;
	}
	if (c == NULL || !IsA(c, Const) || c->constisnull || c->consttype != TEXTOID || !sift_agg_json_text_unambiguous(TextDatumGetCString(c->constvalue)) || !sift_agg_json_read(rel, l, &col) || col.typid != TEXTOID)
		return NULL;
	q = copyObject((OpExpr *) op);
	q->args = list_make2(makeVar(INDEX_VAR, SIFT_AGG_JTEXT_VATT + col.jleaf - 1, TEXTOID, -1, op->inputcollid, 0), copyObject((Node *) c));
	return (Expr *) q;
}

void
sift_agg_json_append_scankeys(List *jsonqual, Oid reloid, bool is_table, ScanKey keys, int *nkeys)
{
	const SiftJsonbOps *ops;

	if (jsonqual == NIL)
		return;
	ops = sift_store_ops_require(reloid, is_table)->jsonb;
	foreach_ptr(List, q, jsonqual)
	{
		const char *key = intVal(linitial(q)) == JQ_LENGTH ? NULL : strVal(lthird(q));
		const int	att = intVal(lsecond(q));
		const int	leaf = key == NULL ? intVal(lthird(q)) : ops->key_leaf(reloid, is_table, att, list_make1(makeString(pstrdup(key))));

		SIFT_INVARIANT(leaf >= 0, "the key of a jsonb qual of the aggregate scan is a leaf of the relation");
		keys[(*nkeys)++] = key == NULL ? sift_agg_json_length_key(q) : intVal(linitial(q)) == JQ_EXISTS ?
			(ScanKeyData) {.sk_attno = att,.sk_strategy = COL_STRAT_JSONB_EXISTS,.sk_argument = CStringGetTextDatum(key)} :
			(ScanKeyData) {.sk_attno = att,.sk_strategy = COL_STRAT_JSONB_TYPE,.sk_argument = Int64GetDatum(COL_JSON_TYPE_ARG(leaf, (uint32) intVal(lfourth(q))))};
	}
}
