/* agg/vexpr.c - PostgreSQL expressions and qualifications compiled into a batch program. */
#include "postgres.h"

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_type_d.h"
#include "executor/nodeSubplan.h"
#include "fmgr.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "port/pg_bitutils.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/numeric.h"

#include "agg/filter/eval.h"
#include "agg/vexpr.h"
#include "agg/vexpr/ext.h"
#include "core/zoneoff.h"
#include "core/memtrack.h"
#include "core/store/ops.h"

bool
sift_agg_vec_type(Oid typid, int32 typmod, SiftAggInCol *out)
{
	*out = (SiftAggInCol) {.typid = typid};
	switch (typid)
	{
		case INT2OID:
		case INT4OID:
		case DATEOID:
			out->type = SVEC_I32;
			return true;
		case INT8OID:
		case TIMESTAMPOID:
		case TIMESTAMPTZOID:
			out->type = SVEC_I64;
			return true;
		case FLOAT4OID:
		case FLOAT8OID:
			out->type = SVEC_F64;
			return true;
		case NUMERICOID:
			if (typmod < (int32) VARHDRSZ)
				return false;
			out->prec = ((typmod - VARHDRSZ) >> 16) & 0xffff;
			out->scale = (int16) ((((typmod - VARHDRSZ) & 0x7ff) ^ 1024) - 1024);
			out->type = out->prec <= 18 ? SVEC_NUM64 : SVEC_NUM128;
			return out->prec >= 1 && out->prec <= 38 && out->scale >= 0 && out->scale <= out->prec;
		default:
			return false;
	}
}

void
sift_agg_input_init_info(SiftAggInput *in, const IndexOptInfo *ix)
{
	*in = (SiftAggInput) {.indexoid = ix->indexoid,.nkeys = ix->ncolumns};
	for (int i = 0; i < ix->ncolumns; i++)
		in->keys[i] = ix->indexkeys[i];
}

void
sift_agg_input_bind(SiftAggInput *in, EState *estate)
{
	in->estate = estate;
}

void
sift_agg_input_init_rel(SiftAggInput *in, Relation index)
{
	*in = (SiftAggInput) {.indexoid = RelationGetRelid(index),.nkeys = index->rd_index->indnatts};
	for (int i = 0; i < in->nkeys; i++)
		in->keys[i] = index->rd_index->indkey.values[i];
}

void
sift_agg_input_init_table(SiftAggInput *in, Relation tbl)
{
	*in = (SiftAggInput) {.indexoid = RelationGetRelid(tbl),.is_table = true,.nkeys = RelationGetDescr(tbl)->natts};
}

/* the 0-based column of the input that holds the table column attno (an expression column of an index holds none) */
static int
input_col(const SiftAggInput *in, AttrNumber attno)
{
	if (in->is_table)
		return attno > 0 && attno <= in->nkeys ? attno - 1 : -1;
	for (int i = 0; i < in->nkeys && attno > 0; i++)
		if (in->keys[i] == attno)
			return i;
	return -1;
}

int
sift_agg_input_attno(const SiftAggInput *in, int col)
{
	return in->is_table ? col : in->keys[col - 1];
}

/* a column of a domain holds the values of its base type */
static Oid
var_type(const Var *v)
{
	return getBaseType(v->vartype);
}

static int
input_add(SiftAggInput *in, const Var *v, SiftAggInCol col, SiftAggClass cls)
{
	const int	i = input_col(in, v->varattno);

	if (i < 0)
		return -1;
	col.attno = i + 1;
	for (int k = 0; k < in->ncols; k++)
		if (in->col[k].attno == col.attno)
			return k;
	if (in->ncols == SIFT_AGG_MAX_COLS || !sift_agg_input_holds(in, col.attno, cls))
		return -1;
	in->col[in->ncols] = col;
	return in->ncols++;
}

int
sift_agg_input_add_var(SiftAggInput *in, const Var *v)
{
	SiftAggInCol col;

	return sift_agg_vec_type(var_type(v), v->vartypmod, &col) ? input_add(in, v, col, sift_agg_class(var_type(v))) : -1;
}

int
sift_agg_input_add_text(SiftAggInput *in, const Var *v)
{
	const Oid	typid = var_type(v);

	return typid == TEXTOID || typid == VARCHAROID ? input_add(in, v, (SiftAggInCol) {.typid = typid,.type = SVEC_STRVIEW}, SAGG_C_TEXT) : -1;
}

/* the native vector of the values of a type (a numeric of at most 18 digits as its scaled integer), false for one whose values only datums hold exactly */
static bool
value_vec(Oid typid, int32 typmod, SiftAggInCol *col)
{
	const SiftAggClass cls = sift_agg_class(typid);

	if (sift_agg_vec_type(typid, typmod, col))
		return col->type != SVEC_NUM128;
	*col = (SiftAggInCol) {.typid = typid,.type = cls == SAGG_C_TEXT ? SVEC_STRVIEW : cls == SAGG_C_BOOL ? SVEC_BOOL : SVEC_F64};
	return cls == SAGG_C_TEXT || cls == SAGG_C_BOOL || cls == SAGG_C_F64;
}

int
sift_agg_input_add_value(SiftAggInput *in, const Var *v)
{
	const Oid	typid = var_type(v);
	SiftAggInCol col;
	const int	slot = value_vec(typid, v->vartypmod, &col) ? input_add(in, v, col, sift_agg_class(typid)) : -1;

	return slot >= 0 ? slot : input_add(in, v, (SiftAggInCol) {.typid = typid,.type = SVEC_DATUM,.scale = SIFT_AGG_SCALE_DATUM}, SAGG_C_DATUM);
}

typedef enum Domain
{
	DOM_NONE,
	DOM_INT,
	DOM_F64,
	DOM_NUM,
	DOM_DATE,
	DOM_TS,
	DOM_TSTZ,
	DOM_TEXT
} Domain;

static Domain
domain_of(Oid typid)
{
	switch (getBaseType(typid))
	{
		case INT2OID: case INT4OID: case INT8OID: return DOM_INT;
		case FLOAT4OID: case FLOAT8OID: return DOM_F64;
		case NUMERICOID: return DOM_NUM;
		case DATEOID: return DOM_DATE;
		case TIMESTAMPOID: return DOM_TS;
		case TIMESTAMPTZOID: return DOM_TSTZ;
		case TEXTOID: case VARCHAROID: return DOM_TEXT;
		default: return DOM_NONE;
	}
}

/* arithmetic on integer, float, and numeric domains (int2/float4 use dedicated overflow/rounding flags) */
static bool
arithmetic_ok(const Node *arg)
{
	const Domain d = domain_of(exprType(arg));

	return d == DOM_INT || d == DOM_F64 || d == DOM_NUM;
}

typedef struct Comp
{
	MemoryContext cxt;			/* the nodes: dropped when the compile ends */
	MemoryContext keep;			/* what the program keeps: the zone and the keys of the input */
	Index		relid;
	ParamListInfo params;
	SiftAggInput *in;
	SiftVexprNode *case_arg;
	ZoneOff    *zone;
	int			nbounds;
	SiftAggBound bound[SIFT_AGG_MAX_BOUNDS];
	int			ninsets;
	SiftAggInSet inset[SIFT_AGG_MAX_INSETS];
	int			nsets;
	SiftAggRangeSet set[SIFT_AGG_MAX_SETS];
} Comp;

static SiftVexprNode *conv(Comp *c, const Node *e);

static SiftVexprNode *
node_new(Comp *c, SiftVexprKind kind, SiftVecType type)
{
	SiftVexprNode *n = MemoryContextAllocZero(c->cxt, sizeof(SiftVexprNode));

	n->kind = kind;
	n->type = type;
	return n;
}

/* a node over arguments, NULL when one of them is */
static SiftVexprNode *
node_args(Comp *c, SiftVexprKind kind, SiftVecType type, int nargs, SiftVexprNode *const *args)
{
	SiftVexprNode *n;

	if (nargs > SIFT_VEXPR_MAX_ARGS)
		return NULL;
	n = node_new(c, kind, type);
	for (int i = 0; i < nargs; i++)
		if ((n->args[n->nargs++] = args[i]) == NULL)
			return NULL;
	return n;
}

static SiftVexprNode *
node_args2(Comp *c, SiftVexprKind kind, SiftVecType type, SiftVexprNode *a, SiftVexprNode *b)
{
	SiftVexprNode *const args[] = {a, b};

	return node_args(c, kind, type, 2, args);
}

static bool
is_bool(const SiftVexprNode *n)
{
	return n != NULL && n->type == SVEC_BOOL;
}

static ZoneOff *
zone_of(Comp *c)
{
	if (c->zone == NULL)
		c->zone = zone_open(c->keep, session_timezone);
	return c->zone;
}

static SiftVexprNode *
mask_node(Comp *c, AttrNumber attno, const char *key)
{
	SiftAggInput *in = c->in;
	const int	i = input_col(in, attno);
	SiftVexprNode *n;
	int			m;

	if (i < 0 || !sift_agg_input_holds(in, i + 1, key == NULL ? SAGG_C_BOOL : SAGG_C_NONE))
		return NULL;
	for (m = 0; m < in->nmasks; m++)
		if (in->mask[m].attno == i + 1 && (in->mask[m].key == NULL) == (key == NULL) && (key == NULL || strcmp(in->mask[m].key, key) == 0))
			break;
	if (m == in->nmasks)
	{
		if (m == SIFT_AGG_MAX_MASKS)
			return NULL;
		in->mask[m] = (SiftAggInMask) {.attno = i + 1,.key = key == NULL ? NULL : MemoryContextStrdup(c->keep, key)};
		in->nmasks++;
	}
	n = node_new(c, SVX_MASK_IN, SVEC_BOOL);
	n->aux = m;
	return n;
}

static SiftVexprNode *
numeric_datum(Comp *c, Datum value, bool isnull)
{
	SiftVexprNode *n = node_new(c, isnull ? SVX_NULL : SVX_CONST, SVEC_DATUM);

	if (!isnull)
	{
		MemoryContext old = MemoryContextSwitchTo(c->keep);

		n->value = datumCopy(value, false, -1);
		MemoryContextSwitchTo(old);
	}
	return n;
}

static SiftVexprNode *
numeric_const(Comp *c, Datum value, bool isnull, int32 typmod)
{
	SiftAggInCol t;
	SiftVexprNode *n;
	Numeric		num;
	bool		bad = false;
	int			scale;
	int64		pow10 = 1;

	if (isnull)
	{
		if (!sift_agg_vec_type(NUMERICOID, typmod, &t))
			return numeric_datum(c, value, true);
		n = node_new(c, SVX_NULL, t.type);
		n->scale = t.scale;
		return n;
	}
	num = DatumGetNumeric(value);
	if (numeric_is_nan(num) || numeric_is_inf(num))
		return numeric_datum(c, value, false);
	scale = DatumGetInt32(DirectFunctionCall1(numeric_scale, value));
	if (scale < 0 || scale > 18)
		return numeric_datum(c, value, false);
	for (int i = 0; i < scale; i++)
		pow10 *= 10;
	n = node_new(c, SVX_CONST, SVEC_NUM64);
	n->i64 = sift_numeric_int8(sift_numeric_mul(num, int64_to_numeric(pow10), &bad), &bad);
	n->scale = (int16) scale;
	return bad ? numeric_datum(c, value, false) : n;
}

static SiftVexprNode *
const_node(Comp *c, Oid typid, int32 typmod, Datum value, bool isnull)
{
	SiftAggInCol t;
	SiftVexprNode *n;

	if (typid == BOOLOID)
	{
		n = node_new(c, SVX_BOOL_CONST, SVEC_BOOL);
		n->aux = isnull;
		n->flag = !isnull && DatumGetBool(value);
		return n;
	}
	if (typid == NUMERICOID)
		return numeric_const(c, value, isnull, typmod);
	if (typid == TEXTOID || typid == VARCHAROID)
	{
		if (isnull)
			return node_new(c, SVX_NULL, SVEC_STRVIEW);
		n = node_new(c, SVX_CONST, SVEC_STRVIEW);
		n->ext = vx_ext_str_const(c->keep, value);
		return n;
	}
	if (!sift_agg_vec_type(typid, -1, &t))
		return NULL;
	if (isnull)
		return node_new(c, SVX_NULL, t.type);
	n = node_new(c, SVX_CONST, t.type);
	switch (typid)
	{
		case INT2OID:
			n->i64 = DatumGetInt16(value);
			break;
		case INT4OID:
		case DATEOID:
			n->i64 = DatumGetInt32(value);
			break;
		case FLOAT4OID:
			n->f64 = DatumGetFloat4(value);
			break;
		case FLOAT8OID:
			n->f64 = DatumGetFloat8(value);
			break;
		default:
			n->i64 = DatumGetInt64(value);
	}
	return n;
}

/* numeric parameters (both external $n and InitPlan/LATERAL PARAM_EXEC) may hold NaN, Infinity, or any scale at execution time: always SVEC_DATUM for plan/exec invariance */
static SiftVexprNode *
param_const(Comp *c, const Param *p, Datum value, bool isnull)
{
	if (getBaseType(p->paramtype) == NUMERICOID)
		return numeric_datum(c, value, isnull);
	return const_node(c, p->paramtype, p->paramtypmod, value, isnull);
}

/* the value of a PARAM_EXEC of this execution (a sub-select that has not run yet runs now); before it a NULL of its type stands for it */
static SiftVexprNode *
exec_param_node(Comp *c, const Param *p)
{
	EState	   *estate = c->in->estate;
	ParamExecData *prm;

	if (estate == NULL || estate->es_param_exec_vals == NULL)
		return param_const(c, p, (Datum) 0, true);
	prm = &estate->es_param_exec_vals[p->paramid];
	if (prm->execPlan != NULL)
		ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(estate));
	return param_const(c, p, prm->value, prm->isnull);
}

/* the value this execution gives $n; before it (the path being made) a NULL of its type stands for it */
static SiftVexprNode *
param_node(Comp *c, const Param *p)
{
	Datum		value;
	bool		isnull;

	if (p->paramkind == PARAM_EXEC)
		return exec_param_node(c, p);
	if (p->paramkind != PARAM_EXTERN)
		return NULL;
	if (c->params == NULL)
		return param_const(c, p, (Datum) 0, true);
	if (!sift_agg_param_value(c->params, p, &value, &isnull))
		return NULL;
	return param_const(c, p, value, isnull);
}

static SiftVexprNode *
var_node(Comp *c, const Var *v)
{
	SiftVexprNode *n;
	int			slot;

	if (v->varno != c->relid || v->varlevelsup != 0 || v->varattno <= 0)
		return NULL;
	if (v->vartype == BOOLOID)
		return mask_node(c, v->varattno, NULL);
	slot = sift_agg_input_add_var(c->in, v);
	if (slot < 0 && (var_type(v) == TEXTOID || var_type(v) == VARCHAROID))
		slot = sift_agg_input_add_text(c->in, v);
	if (slot < 0 && (var_type(v) == NUMERICOID || var_type(v) == JSONBOID))
		slot = sift_agg_input_add_value(c->in, v);
	if (slot < 0)
		return NULL;
	n = node_new(c, SVX_COL, c->in->col[slot].type);
	n->aux = slot;
	n->scale = c->in->col[slot].scale;
	n->prec = c->in->col[slot].prec;
	return n;
}

static bool
text_const(const Node *e, char **out)
{
	const Const *k = (const Const *) e;

	if (e == NULL || !IsA(e, Const) || k->constisnull || (k->consttype != TEXTOID))
		return false;
	*out = TextDatumGetCString(k->constvalue);
	return true;
}

static SiftVexprNode *
jsonb_exists_node(Comp *c, List *args)
{
	const Var  *doc;
	char	   *key;

	if (list_length(args) != 2 || !IsA(linitial(args), Var))
		return NULL;
	doc = linitial(args);
	if (doc->vartype != JSONBOID || doc->varno != c->relid || doc->varlevelsup != 0 || doc->varattno <= 0 || !text_const(lsecond(args), &key))
		return NULL;
	return mask_node(c, doc->varattno, key);
}

bool
sift_agg_cmp_op_of(const char *name, int *op)
{
	static const struct
	{
		const char *name;
		SiftCmpOp	op;
	}			ops[] = {{"=", SCMP_EQ}, {"<>", SCMP_NE}, {"<", SCMP_LT}, {"<=", SCMP_LE}, {">", SCMP_GT}, {">=", SCMP_GE}};

	for (int i = 0; i < lengthof(ops); i++)
		if (strcmp(name, ops[i].name) == 0)
		{
			*op = ops[i].op;
			return true;
		}
	return false;
}

static SiftVexprNode *
conv_cb(void *comp, const Node *e)
{
	return conv((Comp *) comp, e);
}

static SiftVexprNode *
binary_node(Comp *c, const char *name, const OpExpr *op, const Node *l, const Node *r, bool distinct)
{
	SiftVexprNode *a,
			   *b,
			   *n;
	int			cmp;
	const Oid	lt = getBaseType(exprType(l));
	const Domain dl = domain_of(lt);

	if (lt != BOOLOID && (dl == DOM_NONE || dl != domain_of(exprType(r))))
		return NULL;
	if (!sift_agg_cmp_op_of(name, &cmp) && !(arithmetic_ok(l) && arithmetic_ok(r) && strlen(name) == 1 && strchr(dl == DOM_INT ? "+-*/%" : "+-*/", name[0])))
		return NULL;
	if ((a = conv(c, l)) == NULL || (b = conv(c, r)) == NULL)
		return NULL;
	if (dl == DOM_NUM && (a->type == SVEC_DATUM || b->type == SVEC_DATUM))
	{
		const Node *la = l,
				   *ra = r;

		while (IsA(la, RelabelType))
			la = (const Node *) ((const RelabelType *) la)->arg;
		while (IsA(ra, RelabelType))
			ra = (const Node *) ((const RelabelType *) ra)->arg;
		if (IsA(la, Const))
			a = numeric_datum(c, ((const Const *) la)->constvalue, ((const Const *) la)->constisnull);
		if (IsA(ra, Const))
			b = numeric_datum(c, ((const Const *) ra)->constvalue, ((const Const *) ra)->constisnull);
	}
	if (sift_agg_cmp_op_of(name, &cmp))
	{
		if (is_bool(a) != is_bool(b) || (is_bool(a) && cmp != SCMP_EQ && cmp != SCMP_NE))
			return NULL;
		n = node_args2(c, SVX_CMP, SVEC_BOOL, a, b);
		if (n != NULL)
		{
			n->aux = cmp;
			n->flag = distinct;
			n->collid = dl == DOM_TEXT ? op->inputcollid : InvalidOid;
		}
		return n;
	}
	n = node_args2(c, name[0] == '+' ? SVX_ADD : name[0] == '-' ? SVX_SUB : name[0] == '*' ? SVX_MUL : name[0] == '/' ? SVX_DIV : SVX_MOD, a->type, a, b);
	if (n != NULL)
	{
		Oid			rt = getBaseType(op->opresulttype);

		if (rt == INT2OID)
			n->flags |= VOP_FLAG_INT2;
		else if (rt == FLOAT4OID)
			n->flags |= VOP_FLAG_FLOAT4;
	}
	return n;
}

static SiftVexprNode *
op_node(Comp *c, const OpExpr *op)
{
	const char *name;
	SiftVexprNode *a;

	if (get_func_namespace(get_opcode(op->opno)) != PG_CATALOG_NAMESPACE || (name = get_opname(op->opno)) == NULL)
		return NULL;
	if (strcmp(name, "?") == 0)
		return jsonb_exists_node(c, op->args);
	if (list_length(op->args) == 2)
	{
		SiftVexprAstCtx ac = {.cxt = c->cxt,.keep = c->keep,.comp = c,.conv_fn = conv_cb};

		if ((a = vx_ext_op_node(&ac, op, name)) != NULL)
			return a;
		return binary_node(c, name, op, linitial(op->args), lsecond(op->args), IsA(op, DistinctExpr));
	}
	if (list_length(op->args) != 1 || strcmp(name, "-") != 0 || !arithmetic_ok(linitial(op->args)) || (a = conv(c, linitial(op->args))) == NULL)
		return NULL;
	a = node_args(c, SVX_NEG, a->type, 1, &a);
	if (a != NULL && getBaseType(op->opresulttype) == INT2OID)
		a->flags |= VOP_FLAG_INT2;
	return a;
}

static SiftVexprNode *
bool_node(Comp *c, const BoolExpr *be)
{
	SiftVexprNode *acc = NULL;

	foreach_ptr(Node, arg, be->args)
	{
		SiftVexprNode *x = conv(c, arg);

		if (!is_bool(x))
			return NULL;
		if (be->boolop == NOT_EXPR)
			return node_args(c, SVX_NOT, SVEC_BOOL, 1, &x);
		acc = acc == NULL ? x : node_args2(c, be->boolop == AND_EXPR ? SVX_AND : SVX_OR, SVEC_BOOL, acc, x);
		if (acc == NULL)
			return NULL;
	}
	return acc;
}

static SiftVexprNode *
case_node(Comp *c, const CaseExpr *ce)
{
	SiftVexprNode *args[SIFT_VEXPR_MAX_ARGS];
	int			n = 0;

	SiftVexprNode *arg = ce->arg == NULL ? NULL : conv(c, (Node *) ce->arg);
	SiftVexprNode *outer = c->case_arg;

	if ((ce->arg != NULL && arg == NULL) || 2 * list_length(ce->args) + 1 > SIFT_VEXPR_MAX_ARGS)
		return NULL;
	foreach_node(CaseWhen, w, ce->args)
	{
		c->case_arg = arg;
		args[n++] = conv(c, (Node *) w->expr);
		c->case_arg = outer;
		args[n++] = conv(c, (Node *) w->result);
		if (!is_bool(args[n - 2]))
			return NULL;
	}
	if (ce->defresult != NULL)
		args[n++] = conv(c, (Node *) ce->defresult);
	{
		SiftVexprNode *r = node_args(c, SVX_CASE, n > 1 && args[1] != NULL ? args[1]->type : SVEC_I64, n, args);

		if (r != NULL)
		{
			r->aux = list_length(ce->args);
			r->flag = ce->defresult != NULL;
		}
		return r;
	}
}

static SiftVexprNode *
coalesce_node(Comp *c, const CoalesceExpr *ce)
{
	SiftVexprNode *args[SIFT_VEXPR_MAX_ARGS];
	int			n = 0;

	if (list_length(ce->args) < 2 || list_length(ce->args) > SIFT_VEXPR_MAX_ARGS)
		return NULL;
	foreach_ptr(Node, arg, ce->args)
		args[n++] = conv(c, arg);
	return node_args(c, SVX_COALESCE, args[0] != NULL ? args[0]->type : SVEC_I64, n, args);
}

/* the date a timestamp or timestamptz is made of by the implicit coercion of a date: date_trunc has no date form, so PostgreSQL reads the date as a timestamptz */
static Node *
date_coerced(Node *e)
{
	const FuncExpr *f = (const FuncExpr *) e;
	const char *name;

	if (!IsA(e, FuncExpr) || list_length(f->args) != 1 || get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE || (name = get_func_name(f->funcid)) == NULL ||
		(strcmp(name, "timestamptz") != 0 && strcmp(name, "timestamp") != 0) || exprType(linitial(f->args)) != DATEOID)
		return NULL;
	return linitial(f->args);
}

static bool
unit_of(const char *s, int *unit)
{
	return vx_ext_unit_of(s, unit);
}

static bool
field_of(const char *s, int *field)
{
	return vx_ext_field_of(s, field);
}

Datum
sift_agg_numeric_from_i128(SiftI128 v, int scale)
{
	return vx_ext_numeric_from_i128(v, scale);
}

/* date_trunc(unit, ts [, tz]) and extract(field, ts): the zone is explicit, session, or none; date_trunc of a date is that of its midnight */
static SiftVexprNode *
calendar_node(Comp *c, List *args, bool trunc)
{
	char	   *word,
			   *tz;
	const bool	has_tz = trunc && list_length(args) == 3 && text_const(lthird(args), &tz);
	bool		utc = false;
	ZoneOff    *exp_zone = NULL;
	int			which;
	Domain		d;
	Node	   *src;
	SiftVexprNode *a,
			   *n;

	if ((!has_tz && list_length(args) != 2) || !text_const(linitial(args), &word) || (trunc ? !unit_of(word, &which) : !field_of(word, &which)))
		return NULL;
	if (has_tz)
	{
		if (pg_strcasecmp(tz, "UTC") == 0)
			utc = true;
		else
		{
			pg_tz	   *tzp = pg_tzset(tz);

			if (tzp == NULL)
				return NULL;
			if (zone_is_utc(tzp))
				utc = true;
			else
				exp_zone = zone_open(c->keep, tzp);
		}
	}
	d = domain_of(exprType(lsecond(args)));
	src = trunc && !has_tz ? date_coerced(lsecond(args)) : NULL;
	if (!(d == DOM_TS || d == DOM_TSTZ || (!trunc && d == DOM_DATE)) || (a = conv(c, src != NULL ? src : lsecond(args))) == NULL)
		return NULL;
	n = node_args(c, trunc ? SVX_DATE_TRUNC : SVX_EXTRACT, trunc ? SVEC_I64 : SVEC_NUM64, 1, &a);
	n->aux = which;
	if (exp_zone != NULL)
	{
		n->zone = exp_zone;
		n->flags |= VOP_FLAG_EXPLICIT_TZ;
	}
	else
		n->zone = d == DOM_TSTZ && !utc ? zone_of(c) : NULL;
	return n;
}

static SiftVexprNode *
cast_node(Comp *c, SiftVecType to, int scale, SiftVexprNode *a)
{
	SiftVexprNode *n = node_args(c, SVX_CAST, to, 1, &a);

	if (n != NULL)
	{
		n->scale = (int16) scale;
		n->aux = to == SVEC_F64;
	}
	return n;
}

static SiftVexprNode *
any_node(Comp *c, const ScalarArrayOpExpr *sa)
{
	const Oid	eq = sa->useOr ? sa->opno : get_negator(sa->opno);
	const char *name = get_opname(eq);
	const Node *left = linitial(sa->args);
	const Const *arr = lsecond(sa->args);
	const Domain d = domain_of(exprType(left));
	SiftVexprNode *x,
			   *out;
	SiftInSet  *set;
	SiftVecType xt;
	int			xs;

	if (name == NULL || strcmp(name, "=") != 0 || !IsA(arr, Const) || d == DOM_NONE || d == DOM_TEXT ||
		get_func_namespace(get_opcode(eq)) != PG_CATALOG_NAMESPACE || (x = conv(c, left)) == NULL || !sift_vexpr_value_type(x, &xt, &xs))
		return NULL;
	const Oid	elt = get_element_type(arr->consttype);
	Datum	   *el;
	bool	   *nulls;
	int			n = 0;

	if (d != domain_of(elt) || (d == DOM_NUM && xt != SVEC_NUM64 && xt != SVEC_NUM128 && xt != SVEC_DATUM))
		return NULL;
	if (!arr->constisnull)
	{
		ArrayType  *a = DatumGetArrayTypeP(arr->constvalue);

		if ((Size) ArrayGetNItems(ARR_NDIM(a), ARR_DIMS(a)) > MaxAllocSize / sizeof(*set->values))
			return NULL;
		sift_agg_array_elems(a, &el, &nulls, &n);
	}
	set = MemoryContextAllocZero(c->keep, sizeof(*set));
	set->has_null = arr->constisnull;
	set->empty = !arr->constisnull && n == 0;
	set->kind = d == DOM_F64 ? SPK_F64 : d != DOM_NUM || xt == SVEC_NUM64 ? SPK_INT : xt == SVEC_NUM128 ? SPK_WIDE : SPK_NUM;
	set->values = MemoryContextAlloc(c->keep, Max(n, 1) * sizeof(*set->values));
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
		{
			set->has_null = true;
			continue;
		}
		if (d == DOM_NUM && set->kind != SPK_NUM)
		{
			sift_w128	value;
			char	   *text;

			if (numeric_is_nan(DatumGetNumeric(el[i])))
			{
				set->has_nan = true;
				continue;
			}
			text = DatumGetCString(DirectFunctionCall1(numeric_out, el[i]));
			const SiftW128Status status = sift_col_decimal_to_w128(text, xs, &value);

			pfree(text);
			if (status == SIFT_W128_OK && (set->kind == SPK_WIDE || (value >= PG_INT64_MIN && value <= PG_INT64_MAX)))
				set->values[set->n++] = set->kind == SPK_INT ? (SiftPredValue) {.i = (int64) value} : (SiftPredValue) {.wide = value};
			continue;
		}
		const SiftVexprNode *k = d == DOM_NUM ? numeric_datum(c, el[i], false) : const_node(c, elt, -1, el[i], false);

		set->has_nan |= d == DOM_NUM && numeric_is_nan(DatumGetNumeric(k->value));
		set->values[set->n++] = d == DOM_F64 ? (SiftPredValue) {.f = k->f64} :
			d == DOM_NUM ? (SiftPredValue) {.num = k->value} : (SiftPredValue) {.i = k->i64};
	}
	sift_in_set_build(set, c->keep);
	out = node_args(c, SVX_IN, SVEC_BOOL, 1, &x);
	out->set = set;
	out->flag = !sa->useOr;
	return out;
}

static SiftVexprNode *
func_node(Comp *c, const FuncExpr *f)
{
	char	   *name;
	SiftVexprNode *a;
	Domain		d;

	if (get_func_namespace(f->funcid) != PG_CATALOG_NAMESPACE || (name = get_func_name(f->funcid)) == NULL)
		return NULL;
	if (strcmp(name, "jsonb_exists") == 0)
		return jsonb_exists_node(c, f->args);
	if (strcmp(name, "date_trunc") == 0 || strcmp(name, "extract") == 0)
		return calendar_node(c, f->args, name[0] == 'd');
	{
		SiftVexprAstCtx ac = {.cxt = c->cxt,.keep = c->keep,.comp = c,.conv_fn = conv_cb};

		if ((a = vx_ext_func_node(&ac, f, name)) != NULL)
			return a;
	}
	if (list_length(f->args) != 1)
		return NULL;
	d = domain_of(exprType(linitial(f->args)));
	if (strcmp(name, "abs") == 0 && arithmetic_ok(linitial(f->args)))
	{
		if ((a = conv(c, linitial(f->args))) == NULL)
			return NULL;
		a = node_args(c, SVX_ABS, a->type, 1, &a);
		if (a != NULL && getBaseType(f->funcresulttype) == INT2OID)
			a->flags |= VOP_FLAG_INT2;
		return a;
	}
	if ((d != DOM_INT && !(d == DOM_NUM && strcmp(name, "float8") == 0) && !(d == DOM_F64 && strcmp(name, "float8") == 0)) || (a = conv(c, linitial(f->args))) == NULL)
		return NULL;
	if (strcmp(name, "int4") == 0 && a->type == SVEC_I32)
		return a;
	if (strcmp(name, "int8") == 0 && a->type == SVEC_I32)
		return cast_node(c, SVEC_I64, 0, a);
	if (strcmp(name, "float8") == 0)
		return a->type == SVEC_F64 ? a : cast_node(c, SVEC_F64, 0, a);
	if (strcmp(name, "numeric") == 0 && exprType(linitial(f->args)) != INT2OID)
		return cast_node(c, a->type == SVEC_I32 ? SVEC_NUM64 : SVEC_NUM128, 0, a);
	return NULL;
}

static SiftVexprNode *
conv(Comp *c, const Node *e)
{
	SiftVexprNode *a;

	if (e == NULL)
		return NULL;
	check_stack_depth();
	switch (nodeTag(e))
	{
		case T_RestrictInfo:
			return conv(c, (Node *) ((const RestrictInfo *) e)->clause);
		case T_Var:
			return var_node(c, (const Var *) e);
		case T_Const:
			return const_node(c, ((const Const *) e)->consttype, ((const Const *) e)->consttypmod, ((const Const *) e)->constvalue, ((const Const *) e)->constisnull);
		case T_Param:
			return param_node(c, (const Param *) e);
		case T_RelabelType:
			return domain_of(exprType(e)) == domain_of(exprType((Node *) ((const RelabelType *) e)->arg)) ? conv(c, (Node *) ((const RelabelType *) e)->arg) : NULL;
		case T_CaseTestExpr:
			return c->case_arg;
		case T_DistinctExpr:
		case T_OpExpr:
			return op_node(c, (const OpExpr *) e);
		case T_ScalarArrayOpExpr:
			return any_node(c, (const ScalarArrayOpExpr *) e);
		case T_FuncExpr:
			return func_node(c, (const FuncExpr *) e);
		case T_BoolExpr:
			return bool_node(c, (const BoolExpr *) e);
		case T_NullTest:
			if (((const NullTest *) e)->argisrow || (a = conv(c, (Node *) ((const NullTest *) e)->arg)) == NULL)
				return NULL;
			return node_args(c, ((const NullTest *) e)->nulltesttype == IS_NULL ? SVX_IS_NULL : SVX_IS_NOT_NULL, SVEC_BOOL, 1, &a);
		case T_CaseExpr:
			return case_node(c, (const CaseExpr *) e);
		case T_CoalesceExpr:
			return coalesce_node(c, (const CoalesceExpr *) e);
		default:
			return NULL;
	}
}

static bool
finish(Comp *c, SiftVexprNode *root, SiftAggVexpr *out)
{
	bool		ok;

	*out = (SiftAggVexpr) {.zone = c->zone,.nbounds = c->nbounds,.ninsets = c->ninsets,.nsets = c->nsets};
	memcpy(out->bound, c->bound, sizeof(out->bound));
	memcpy(out->inset, c->inset, sizeof(out->inset));
	memcpy(out->set, c->set, sizeof(out->set));
	ok = (root != NULL || c->ninsets > 0) && (root == NULL || sift_vexpr_compile(root, &out->prog));
	MemoryContextDelete(c->cxt);
	return ok;
}

static Comp
comp_start(MemoryContext keep, Index relid, ParamListInfo params, SiftAggInput *in)
{
	return (Comp) {.cxt = AllocSetContextCreate(CurrentMemoryContext, "sift agg vexpr nodes", ALLOCSET_SMALL_SIZES),.keep = keep,.relid = relid,.params = params,.in = in};
}

bool
sift_agg_vexpr_compile(MemoryContext cxt, const Node *e, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out)
{
	Comp		c = comp_start(cxt, relid, params, in);

	return finish(&c, conv(&c, e), out);
}

bool
sift_agg_vexpr_quals(MemoryContext cxt, const List *clauses, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggVexpr *out)
{
	Comp		c = comp_start(cxt, relid, params, in);
	SiftVexprNode *root = NULL;

	foreach_ptr(Node, clause, (List *) clauses)
	{
		SiftVexprNode *x;

		sift_agg_bounds_of(clause, c.relid, c.params, c.in, &c.nbounds, c.bound);
		if (c.nsets < SIFT_AGG_MAX_SETS && (sift_agg_or_ranges_of(cxt, clause, c.relid, c.params, c.in, &c.set[c.nsets]) ||
										   sift_agg_null_range_of(cxt, clause, c.relid, c.params, c.in, &c.set[c.nsets])))
			c.nsets++;
		if (c.ninsets < SIFT_AGG_MAX_INSETS && sift_agg_inset_of(cxt, clause, c.relid, c.params, c.in, &c.inset[c.ninsets]))
		{
			c.ninsets++;
			continue;
		}
		x = conv(&c, clause);
		if (!is_bool(x))
		{
			c.ninsets = 0;
			return finish(&c, NULL, out);
		}
		root = root == NULL ? x : node_args2(&c, SVX_AND, SVEC_BOOL, root, x);
	}
	if (root == NULL && clauses == NIL)
	{
		*out = (SiftAggVexpr) {0};
		MemoryContextDelete(c.cxt);
		return true;
	}
	return finish(&c, root, out) && (root == NULL || out->prog.out_is_bool);
}

uint16
sift_agg_vexpr_filter(SiftVexprCtx *ctx, const SiftAggVexpr *quals, const SiftAggBatch *b, uint64 *out)
{
	const int	words = (b->n + 63) / 64;
	uint16		left = 0;

	for (int w = b->mask == out ? words : 0; w < SIFT_VEC_WORDS; w++)
		out[w] = 0;
	if (b->mask != NULL && b->mask != out)
		memcpy(out, b->mask, words * sizeof(uint64));
	else if (b->mask == NULL)
		for (int i = 0; i < b->n; i++)
			out[i / 64] |= UINT64_C(1) << (i % 64);
	if (quals != NULL && quals->prog.n_ops > 0)
	{
		const SiftVexprIn in = {.cols = b->col,.masks = b->masks};

		left = sift_vexpr_filter(ctx, &quals->prog, &in, out, b->n);
	}
	else
		for (int w = 0; w < words; w++)
			left += pg_popcount64(out[w]);
	for (int i = 0; quals != NULL && i < quals->ninsets; i++)
		left = sift_agg_inset_filter(&quals->inset[i], &b->col[quals->inset[i].slot], b->n, out, left);
	return left;
}
