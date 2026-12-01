/*
 * agg/inset/inset.c - `column = ANY (array)` as a set of integers (agg/vexpr.h), for the arrays the machine's program cannot hold: external parameters and constants of more than a dozen values.
 */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "executor/nodeSubplan.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/array.h"
#include "utils/lsyscache.h"

#include "agg/vexpr.h"

typedef enum ArrayRes
{
	ARR_BAD,
	ARR_UNBOUND,
	ARR_NULL,
	ARR_VAL
} ArrayRes;

static bool
int_class(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
column_type(Oid t)
{
	return int_class(t) || t == DATEOID || t == TIMESTAMPOID || t == TIMESTAMPTZOID;
}

static int64
as_int(Oid t, Datum d)
{
	return t == INT2OID ? DatumGetInt16(d) : t == INT4OID || t == DATEOID ? DatumGetInt32(d) : DatumGetInt64(d);
}

static int
cmp_int64(const void *a, const void *b)
{
	const int64 x = *(const int64 *) a,
				y = *(const int64 *) b;

	return x < y ? -1 : x > y;
}

/* the array a constant or this execution's parameter holds */
static ArrayRes
array_of(const Node *e, ParamListInfo params, EState *estate, Datum *value)
{
	bool		isnull;

	if (IsA(e, Const))
	{
		*value = ((const Const *) e)->constvalue;
		return ((const Const *) e)->constisnull ? ARR_NULL : ARR_VAL;
	}
	if (!IsA(e, Param))
		return ARR_BAD;
	{
		const Param *p = (const Param *) e;

		if (p->paramkind == PARAM_EXTERN)
		{
			if (params == NULL)
				return ARR_UNBOUND;
			if (!sift_agg_param_value(params, p, value, &isnull))
				return ARR_BAD;
			return isnull ? ARR_NULL : ARR_VAL;
		}
		if (p->paramkind == PARAM_EXEC)
		{
			ParamExecData *prm;

			if (estate == NULL)
				return ARR_UNBOUND;
			if (estate->es_param_exec_vals == NULL)
				return ARR_BAD;
			prm = &estate->es_param_exec_vals[p->paramid];
			if (prm->execPlan != NULL)
				ExecSetParamPlan(prm->execPlan, GetPerTupleExprContext(estate));
			*value = prm->value;
			return prm->isnull ? ARR_NULL : ARR_VAL;
		}
		return ARR_BAD;
	}
}

void
sift_agg_array_elems(ArrayType *a, Datum **elems, bool **nulls, int *n)
{
	int16		len;
	bool		byval;
	char		align;

	get_typlenbyvalalign(ARR_ELEMTYPE(a), &len, &byval, &align);
	deconstruct_array(a, ARR_ELEMTYPE(a), len, byval, align, elems, nulls, n);
}

bool
sift_agg_array_ints(MemoryContext keep, const Node *arr, Oid vartype, ParamListInfo params, EState *estate, bool allow_unbound,
					const int64 **vals, int *n)
{
	Datum		d;
	ArrayType  *a;
	Oid			t;
	Datum	   *el;
	bool	   *nulls;
	int			cnt,
				out = 0;
	int64	   *v;
	MemoryContext old;
	ArrayRes	res;

	if (!OidIsValid(get_element_type(exprType(arr))) || !column_type(vartype))
		return false;
	t = get_element_type(exprType(arr));
	if (!column_type(t) || (t != vartype && !(int_class(t) && int_class(vartype))))
		return false;
	res = array_of(arr, params, estate, &d);
	if (res != ARR_VAL)
	{
		*vals = NULL;
		*n = 0;
		return res == ARR_NULL || (res == ARR_UNBOUND && allow_unbound);
	}
	a = DatumGetArrayTypeP(d);
	sift_agg_array_elems(a, &el, &nulls, &cnt);
	old = MemoryContextSwitchTo(keep);
	v = palloc(Max(cnt, 1) * sizeof(int64));
	MemoryContextSwitchTo(old);
	for (int i = 0; i < cnt; i++)
		if (!nulls[i])
			v[out++] = as_int(t, el[i]);
	pfree(el);
	pfree(nulls);
	if ((Pointer) a != DatumGetPointer(d))
		pfree(a);
	qsort(v, out, sizeof(int64), cmp_int64);
	cnt = 0;
	for (int i = 0; i < out; i++)
		if (cnt == 0 || v[i] != v[cnt - 1])
			v[cnt++] = v[i];
	*vals = v;
	*n = cnt;
	return true;
}

bool
sift_agg_inset_of(MemoryContext keep, const Node *clause, Index relid, ParamListInfo params, SiftAggInput *in, SiftAggInSet *out)
{
	const ScalarArrayOpExpr *sa = (const ScalarArrayOpExpr *) clause;
	const char *name;
	const Var  *var;
	const int64 *vals;
	int			n;

	if (IsA(clause, RestrictInfo))
		sa = (const ScalarArrayOpExpr *) ((const RestrictInfo *) clause)->clause;
	if (!IsA(sa, ScalarArrayOpExpr) || !sa->useOr || list_length(sa->args) != 2 || (name = get_opname(sa->opno)) == NULL || strcmp(name, "=") != 0)
		return false;
	var = linitial(sa->args);
	if (!IsA(var, Var) || var->varno != relid || var->varlevelsup != 0 || var->varattno <= 0 ||
		!sift_agg_array_ints(keep, lsecond(sa->args), var->vartype, params, in->estate, true, &vals, &n))
		return false;
	if ((out->slot = sift_agg_input_add_var(in, var)) < 0)
		return false;
	out->vals = vals;
	out->n = n;
	sift_agg_inset_index(keep, out);
	return true;
}
