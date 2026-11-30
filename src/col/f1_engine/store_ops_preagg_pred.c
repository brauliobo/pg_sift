/*
 * col/f1_engine/store_ops_preagg_pred.c - the tests of a statement as the pre-aggregates of a Format 1 unit decide them (col/f1_engine/store_ops_preagg_pred.h): on the zone of a leaf, on a group of
 * the histogram of its dimension, on a calendar cell of a date or timestamp leaf. An OR of ANDs of the tests of one leaf is decided as a whole: inside one of its ranges a row passes, outside all of
 * them it does not.
 */
/* check-memory: allow-allocs every array here follows the tests of one statement, not the rows of the table */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "datatype/timestamp.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/array.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/varlena.h"

#include "agg/expr/pg.h"

#include "col/f1/preagg/preagg.h"
#include "col/f1/store_ops.h"
#include "col/f1_engine/store_ops_cal.h"
#include "col/f1_engine/store_ops_preagg_pred.h"

static bool
int_like(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

/* a constant of the type of the column, or of another integer width, is the integer the unit stores for it */
static bool
comparable(Oid vartype, Oid consttype)
{
	return (int_like(vartype) && int_like(consttype)) || (vartype == consttype && (vartype == DATEOID || vartype == TIMESTAMPOID || vartype == TIMESTAMPTZOID || vartype == BOOLOID));
}

static int64
datum_int(Oid type, Datum d)
{
	switch (type)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
		case DATEOID:
			return DatumGetInt32(d);
		case BOOLOID:
			return DatumGetBool(d);
		default:
			return DatumGetInt64(d);
	}
}

static SiftF1CmpOp
cmp_op(Oid opno)
{
	static const char *const names[] = {"<", "<=", "=", ">=", ">", "<>"};
	const char *name = get_opname(opno);

	for (int i = 0; name != NULL && i < lengthof(names); i++)
		if (strcmp(name, names[i]) == 0)
			return (SiftF1CmpOp) (i + 1);
	return 0;
}

/* The leaf of a column of the heap a clause tests; NULL for a virtual attribute (a leaf of a document, SIFT_AGG_JLEAF_VATT and up), which no cube has as a dimension */
static const SiftSrcLeaf *
qual_leaf(Relation host, const SiftSrcLayout *lay, int heap_att)
{
	if (host->rd_index == NULL)
		return heap_att <= RelationGetNumberOfAttributes(host) ? sift_f1_att_leaf(lay, heap_att) : NULL;
	for (int i = 0; i < host->rd_index->indnatts; i++)
		if (host->rd_index->indkey.values[i] == heap_att)
			return sift_f1_att_leaf(lay, i + 1);
	return NULL;
}

/*
 * The leaf of the column IS NULL tests: a column of the heap, or the value of a key of a document (its `->>` text or a cast of it), NULL on the rows where the leaf is when the zone of the unit
 * says it holds every value (a value the leaf cannot hold is no NULL, and its cast may raise)
 */
static const SiftSrcLeaf *
null_leaf(Relation host, const SiftSrcLayout *lay, int att)
{
	if (sift_agg_vatt_is_json(att))
		return sift_agg_vatt_is_type(att) || sift_agg_vatt_is_held(att) || sift_agg_vatt_is_member(att) ? NULL : sift_f1_att_leaf(lay, SIFT_AGG_JLEAF_VATT + sift_agg_vatt_leaf(att));
	return qual_leaf(host, lay, att);
}

static const Var *
heap_var(const Node *n)
{
	const Var  *v = (const Var *) n;

	return n != NULL && IsA(n, Var) && v->varno == 1 && v->varlevelsup == 0 && v->varattno > 0 ? v : NULL;
}

static bool
set_of(const Const *k, Oid vartype, SiftF1Pred *p)
{
	ArrayType  *arr = DatumGetArrayTypeP(k->constvalue);
	const Oid	elem = ARR_ELEMTYPE(arr);
	int16		len;
	bool		byval;
	char		align;
	Datum	   *vals;
	bool	   *nulls;
	int			n;

	if (k->constisnull || !comparable(vartype, elem))
		return false;
	get_typlenbyvalalign(elem, &len, &byval, &align);
	deconstruct_array(arr, elem, len, byval, align, &vals, &nulls, &n);
	p->set = palloc(Max(n, 1) * sizeof(int64));
	for (int i = 0; i < n; i++)
		if (!nulls[i])
			p->set[p->n++] = datum_int(elem, vals[i]);
	return true;
}

/* A string leaf a clause tests by its strings: = and <> by their bytes under a deterministic collation, the order of a comparison by the collation */
static bool
str_test(const SiftSrcLeaf *l, Oid vartype, Oid consttype, Oid collid, SiftF1CmpOp op)
{
	return sift_f1_leaf_plain(l) && l->vtype == SCV_CODE && !l->astext && vartype == TEXTOID && consttype == TEXTOID && OidIsValid(collid) &&
		((op != SF1O_EQ && op != SF1O_NE) || get_collation_isdeterministic(collid));
}

static bool
str_set_of(const Const *k, SiftF1Pred *p)
{
	Datum	   *vals;
	bool	   *nulls;
	int			n;

	deconstruct_array_builtin(DatumGetArrayTypeP(k->constvalue), TEXTOID, &vals, &nulls, &n);
	p->str = palloc(Max(n, 1) * sizeof(text *));
	for (int i = 0; i < n; i++)
		if (!nulls[i])
			p->str[p->n++] = DatumGetTextPP(vals[i]);
	return true;
}

/* The test a clause of the statement makes on one leaf, in the terms the zone of a unit or the groups of a histogram decide; false for any other clause */
static bool
leaf_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p)
{
	const Var  *var;
	const SiftSrcLeaf *l;

	*p = (SiftF1Pred) {0};
	if (IsA(clause, NullTest))
	{
		const NullTest *nt = (const NullTest *) clause;

		if (nt->argisrow || (var = heap_var((const Node *) nt->arg)) == NULL || (l = null_leaf(host, lay, var->varattno)) == NULL || l->wide || l->lossy)
			return false;
		*p = (SiftF1Pred) {.kind = nt->nulltesttype == IS_NULL ? SF1P_NULL : SF1P_NOTNULL,.leaf = l->id};
		return true;
	}
	if (IsA(clause, OpExpr) && list_length(((const OpExpr *) clause)->args) == 2)
	{
		const OpExpr *op = (const OpExpr *) clause;
		const Const *k = (const Const *) lsecond(op->args);

		if ((var = heap_var(linitial(op->args))) == NULL || !IsA(k, Const) || k->constisnull || (p->op = cmp_op(op->opno)) == 0 ||
			(l = qual_leaf(host, lay, var->varattno)) == NULL)
			return false;
		p->kind = SF1P_CMP;
		p->leaf = l->id;
		if (str_test(l, var->vartype, k->consttype, op->inputcollid, p->op))
		{
			p->collid = op->inputcollid;
			p->str = palloc(sizeof(text *));
			p->str[p->n++] = DatumGetTextPP(k->constvalue);
			return true;
		}
		if (!comparable(var->vartype, k->consttype) || !sift_f1_leaf_int(l))
			return false;
		p->val = datum_int(k->consttype, k->constvalue);
		return true;
	}
	if (IsA(clause, ScalarArrayOpExpr))
	{
		const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;
		const Const *k = (const Const *) lsecond(sa->args);

		if (!sa->useOr || cmp_op(sa->opno) != SF1O_EQ || list_length(sa->args) != 2 || (var = heap_var(linitial(sa->args))) == NULL || !IsA(k, Const) || k->constisnull ||
			(l = qual_leaf(host, lay, var->varattno)) == NULL)
			return false;
		p->kind = SF1P_ANY;
		p->leaf = l->id;
		if (str_test(l, var->vartype, get_element_type(k->consttype), sa->inputcollid, SF1O_EQ))
			return str_set_of(k, p);
		return sift_f1_leaf_int(l) && set_of(k, var->vartype, p);
	}
	return false;
}

/* A test of one date or timestamp leaf through calendar calls, which its groups and the cells of a grain it keeps its value over decide */
static bool
cal_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p)
{
	List	   *vars;
	const Var  *var;
	const SiftSrcLeaf *l;

	if (!sift_agg_pgexpr_vars((const Expr *) clause, 1, 0, &vars) || list_length(vars) != 1 || (var = heap_var(linitial(vars))) == NULL ||
		(l = qual_leaf(host, lay, var->varattno)) == NULL || !sift_f1_leaf_int(l))
		return false;
	*p = (SiftF1Pred) {.kind = SF1P_CAL,.leaf = l->id,.cal = sift_f1_cal_test_of(clause, vars, l->typid)};
	return p->cal != NULL;
}

/* ---- what the zone of a unit says of a test ---- */

static bool
in_set(const SiftF1Pred *p, int64 v)
{
	for (int i = 0; i < p->n; i++)
		if (p->set[i] == v)
			return true;
	return false;
}

static SiftF1Verdict
cmp_verdict(const SiftF1Pred *p, const SiftSrcUnitAgg *z)
{
	const int64 v = p->val;
	bool		none = false,
				all = false;

	switch (p->op)
	{
		case SF1O_LT:
			none = z->min >= v;
			all = z->max < v;
			break;
		case SF1O_LE:
			none = z->min > v;
			all = z->max <= v;
			break;
		case SF1O_EQ:
			none = v < z->min || v > z->max;
			all = z->min == z->max && z->min == v;
			break;
		case SF1O_GE:
			none = z->max < v;
			all = z->min >= v;
			break;
		case SF1O_GT:
			none = z->max <= v;
			all = z->min > v;
			break;
		case SF1O_NE:
			none = z->min == z->max && z->min == v;
			all = v < z->min || v > z->max;
			break;
	}
	return none ? SF1V_NONE : all && z->nnull == 0 ? SF1V_ALL : SF1V_SOME;
}

static SiftF1Verdict
any_verdict(const SiftF1Pred *p, const SiftSrcUnitAgg *z)
{
	bool		none = true;

	for (int i = 0; i < p->n; i++)
		none &= p->set[i] < z->min || p->set[i] > z->max;
	return none ? SF1V_NONE : z->nnull == 0 && z->min == z->max && in_set(p, z->min) ? SF1V_ALL : SF1V_SOME;
}

static SiftF1Verdict
leaf_verdict(const SiftF1Pred *p, const SiftSrcUnitAgg *z)
{
	if (p->kind == SF1P_CAL)
		return SF1V_SOME;
	if (p->kind == SF1P_NULL)
		return z->nnull == 0 ? SF1V_NONE : z->nnull == z->nvals && !z->overflow ? SF1V_ALL : SF1V_SOME;
	if (p->kind == SF1P_NOTNULL)
		return z->nnull == 0 ? SF1V_ALL : z->nnull == z->nvals && !z->overflow ? SF1V_NONE : SF1V_SOME;
	if (z->nnull == z->nvals)
		return SF1V_NONE;
	if (!z->has_minmax || p->str != NULL)
		return SF1V_SOME;
	return p->kind == SF1P_CMP ? cmp_verdict(p, z) : any_verdict(p, z);
}

/* Whether the string of a group is one of the strings of a test */
static bool
str_in(const SiftF1Pred *p, const SiftSrcHist *h, uint32 r)
{
	const SiftSrcDict *d = h->dict;
	const uint32 len = d->off[h->key[r] + 1] - d->off[h->key[r]];

	for (int i = 0; i < p->n; i++)
		if (VARSIZE_ANY_EXHDR(p->str[i]) == len && memcmp(VARDATA_ANY(p->str[i]), d->bytes + d->off[h->key[r]], len) == 0)
			return true;
	return false;
}

/* Whether a value that compares c (< 0, 0, > 0) to the value of the test passes its operator */
static bool
cmp_holds(SiftF1CmpOp op, int c)
{
	switch (op)
	{
		case SF1O_LT:
			return c < 0;
		case SF1O_LE:
			return c <= 0;
		case SF1O_EQ:
			return c == 0;
		case SF1O_GE:
			return c >= 0;
		case SF1O_GT:
			return c > 0;
		case SF1O_NE:
			return c != 0;
	}
	return false;
}

/* The order of the string of group r against the string of the test, by its collation */
static int
str_order(const SiftF1Pred *p, const SiftSrcHist *h, uint32 r)
{
	const SiftSrcDict *d = h->dict;

	return varstr_cmp(d->bytes + d->off[h->key[r]], (int) (d->off[h->key[r] + 1] - d->off[h->key[r]]), VARDATA_ANY(p->str[0]), (int) VARSIZE_ANY_EXHDR(p->str[0]), p->collid);
}

static bool
leaf_passes(const SiftF1Pred *p, const SiftSrcHist *h, uint32 r)
{
	if (p->kind == SF1P_CAL)
		return sift_f1_cal_test_passes(p->cal, h, r);
	if (h->has_null && r == h->ngroups - 1)
		return p->kind == SF1P_NULL;
	if (p->kind == SF1P_NULL || p->kind == SF1P_NOTNULL)
		return p->kind == SF1P_NOTNULL;
	if (p->str != NULL && (p->kind == SF1P_ANY || p->op == SF1O_EQ || p->op == SF1O_NE))
		return str_in(p, h, r) == (p->kind == SF1P_ANY || p->op == SF1O_EQ);
	if (p->str != NULL)
		return cmp_holds(p->op, str_order(p, h, r));
	if (p->kind == SF1P_ANY)
		return in_set(p, h->key[r]);
	return cmp_holds(p->op, (h->key[r] > p->val) - (h->key[r] < p->val));
}


/* the tests of a disjunct of an OR: an AND of tests of the leaf, or one */
static bool
and_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p)
{
	const List *args;

	if (!is_andclause(clause))
		return leaf_pred_of(host, lay, clause, p);
	args = ((const BoolExpr *) clause)->args;
	*p = (SiftF1Pred) {.kind = SF1P_AND,.kid = palloc0(list_length(args) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, arg, args)
		if (!leaf_pred_of(host, lay, arg, &p->kid[p->n++]) || p->kid[p->n - 1].leaf != p->kid[0].leaf)
			return false;
	p->leaf = p->kid[0].leaf;
	return true;
}

bool
sift_f1_pred_of(Relation host, const SiftSrcLayout *lay, const Node *clause, SiftF1Pred *p)
{
	const List *args;

	if (IsA(clause, RestrictInfo))
		clause = (const Node *) ((const RestrictInfo *) clause)->clause;
	if (!is_orclause(clause))
		return leaf_pred_of(host, lay, clause, p) || cal_pred_of(host, lay, clause, p);
	args = ((const BoolExpr *) clause)->args;
	*p = (SiftF1Pred) {.kind = SF1P_OR,.kid = palloc0(list_length(args) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, arg, args)
		if (!and_of(host, lay, arg, &p->kid[p->n++]) || p->kid[p->n - 1].leaf != p->kid[0].leaf)
			return false;
	p->leaf = p->kid[0].leaf;
	return true;
}

SiftF1Verdict
sift_f1_pred_verdict(const SiftF1Pred *p, const SiftSrcUnitAgg *z)
{
	SiftF1Verdict v = p->kind == SF1P_AND ? SF1V_ALL : SF1V_NONE;

	if (p->kind != SF1P_AND && p->kind != SF1P_OR)
		return leaf_verdict(p, z);
	for (int i = 0; i < p->n; i++)
	{
		const SiftF1Verdict k = sift_f1_pred_verdict(&p->kid[i], z);

		v = p->kind == SF1P_AND ? Min(v, k) : Max(v, k);
	}
	return v;
}

bool
sift_f1_pred_passes(const SiftF1Pred *p, const SiftSrcHist *h, uint32 r)
{
	if (p->kind != SF1P_AND && p->kind != SF1P_OR)
		return leaf_passes(p, h, r);
	for (int i = 0; i < p->n; i++)
		if (sift_f1_pred_passes(&p->kid[i], h, r) == (p->kind == SF1P_OR))
			return p->kind == SF1P_OR;
	return p->kind == SF1P_AND;
}

/* the first day of the cell after the one that starts on day (days since 2000-01-01) */
static int64
next_cell(int grain, int64 day)
{
	return grain == SIFT_CAL_DAY ? day + 1 : sift_cpagg_cal_cell(grain, day + (grain == SIFT_CAL_MONTH ? 31 : 366));
}

SiftF1Verdict
sift_f1_pred_cell(const SiftF1Pred *p, Oid typid, const SiftSrcHist *h, uint32 r)
{
	const int64 unit = typid == DATEOID ? 1 : USECS_PER_DAY;
	const SiftSrcUnitAgg z = {.nvals = h->count[r],.has_minmax = true,.min = h->key[r] * unit,.max = next_cell(h->grain, h->key[r]) * unit - 1};

	if (p->kind == SF1P_CAL)
		return sift_f1_cal_test_cell(p->cal, h, r);
	return sift_f1_pred_verdict(p, &z);
}

struct SiftF1ZoneTests
{
	int			n;
	SiftF1Pred *pred;
};

SiftF1ZoneTests *
sift_f1_zone_tests(Relation host, const SiftSrcLayout *lay, const List *quals)
{
	SiftF1ZoneTests *t = palloc(sizeof(SiftF1ZoneTests));

	*t = (SiftF1ZoneTests) {.pred = palloc0(Max(list_length(quals), 1) * sizeof(SiftF1Pred))};
	foreach_ptr(Node, q, quals)
		if (!sift_f1_pred_of(host, lay, q, &t->pred[t->n++]))
			return NULL;
	return t;
}

int
sift_f1_zone_tests_net(const SiftF1ZoneTests *t, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	int			except = -1;

	for (int i = 0; i < t->n; i++)
	{
		SiftSrcUnitAgg z;
		SiftF1Verdict v;

		if (!rd->unit_agg(src, unit, t->pred[i].leaf, &z) || z.nvals != unit->nrow)
			return SIFT_F1_ZONE_READ;
		if ((v = sift_f1_pred_verdict(&t->pred[i], &z)) == SF1V_ALL)
			continue;
		if (v == SF1V_NONE || except >= 0 || t->pred[i].kind != SF1P_NULL)
			return SIFT_F1_ZONE_READ;
		except = t->pred[i].leaf;
	}
	return except;
}

bool
sift_f1_zone_tests_keep_except(const SiftF1ZoneTests *t, const SiftF1ReaderOps *rd, void *src, const SiftSrcUnit *unit)
{
	for (int i = 0; i < t->n && rd->unit_keeps_except != NULL; i++)
		if (t->pred[i].kind == SF1P_NULL && rd->unit_keeps_except(src, unit, t->pred[i].leaf))
			return true;
	return false;
}
