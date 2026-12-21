/*
 * col/f2/agg/scope/dim_set.c - the arrays of `dim = ANY(set)` and `dim <> ALL(set)` (SDFLT_IN_SET, agg/scope/dim_set.c), evaluated once per read of the summary: an INT dim's values
 * sorted, a DICT dim's the codes of its dictionary (a value it does not hold is a cell of unseen values only). SQL's three values: no NULL dim value is ANY or ALL but of an empty set
 * for ALL, and a NULL in the set (or a NULL set) leaves no row of ALL.
 */
/* check-memory: allow-allocs one sorted array per filter of the statement, bounded by the array it names */
#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "fmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"

#include "col/f2/agg/scope/int.h"
#include "col/f2/agg/scope/topn_ext.h"
#include "core/cmp.h"

static bool
set_value(Oid elem, Datum d, const SiftF2Scope *sc, int64 *out)
{
	switch (elem)
	{
		case INT2OID:
			*out = DatumGetInt16(d);
			return true;
		case INT4OID:
			*out = DatumGetInt32(d);
			return true;
		case INT8OID:
			*out = DatumGetInt64(d);
			return true;
		default:
			{
				const text *t = DatumGetTextPP(d);

				*out = sift_scope_dict_find(&sc->meta, VARDATA_ANY(t), (uint32) VARSIZE_ANY_EXHDR(t));
				return *out >= 0;
			}
	}
}

static void
prepare_set(ExprState *es, ExprContext *ec, const SiftF2Scope *sc, SiftScopeDimSet *set)
{
	bool		isnull;
	const Datum arr = ExecEvalExprSwitchContext(es, ec, &isnull);
	ArrayType  *a;
	Datum	   *elems;
	bool	   *nulls;
	int			n,
				u = 0;
	int16		typlen;
	bool		byval;
	char		align;

	set->has_null = isnull;
	if (isnull)
		return;
	a = DatumGetArrayTypeP(arr);
	get_typlenbyvalalign(ARR_ELEMTYPE(a), &typlen, &byval, &align);
	deconstruct_array(a, ARR_ELEMTYPE(a), typlen, byval, align, &elems, &nulls, &n);
	set->vals = palloc(Max(n, 1) * sizeof(int64));
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
			set->has_null = true;
		else if (set_value(ARR_ELEMTYPE(a), elems[i], sc, &set->vals[set->n]))
			set->n++;
		else
			set->missing = true;
	}
	qsort(set->vals, set->n, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < set->n; i++)
		if (u == 0 || set->vals[u - 1] != set->vals[i])
			set->vals[u++] = set->vals[i];
	set->n = u;
	set->empty = n == 0;
}

typedef struct FuncSetTarget
{
	const char *p;
	uint32		len;
} FuncSetTarget;

static int
cmp_func_set_target(const void *a, const void *b)
{
	const FuncSetTarget *x = (const FuncSetTarget *) a;
	const FuncSetTarget *y = (const FuncSetTarget *) b;

	if (x->len != y->len)
		return x->len < y->len ? -1 : 1;
	return x->len == 0 ? 0 : memcmp(x->p, y->p, x->len);
}

static void
prepare_func_set(ExprState *es, ExprContext *ec, const SiftF2Scope *sc, Oid funcid, Oid collid, SiftScopeDimSet *set)
{
	bool		isnull;
	const Datum arr = ExecEvalExprSwitchContext(es, ec, &isnull);
	ArrayType  *a;
	Datum	   *elems;
	bool	   *nulls;
	int			n,
				ntargets = 0;
	int16		typlen;
	bool		byval;
	char		align;
	FuncSetTarget *targets;
	uint32		ndict;
	FmgrInfo	flinfo;

	set->has_null = isnull;
	if (isnull)
		return;
	a = DatumGetArrayTypeP(arr);
	get_typlenbyvalalign(ARR_ELEMTYPE(a), &typlen, &byval, &align);
	deconstruct_array(a, ARR_ELEMTYPE(a), typlen, byval, align, &elems, &nulls, &n);
	set->empty = (n == 0);
	if (n == 0)
		return;
	targets = palloc(n * sizeof(FuncSetTarget));
	for (int i = 0; i < n; i++)
	{
		if (nulls[i])
			set->has_null = true;
		else
		{
			const text *t = DatumGetTextPP(elems[i]);

			targets[ntargets].p = VARDATA_ANY(t);
			targets[ntargets].len = (uint32) VARSIZE_ANY_EXHDR(t);
			ntargets++;
		}
	}
	if (ntargets == 0)
	{
		pfree(targets);
		return;
	}
	qsort(targets, ntargets, sizeof(FuncSetTarget), cmp_func_set_target);
	set->missing = true;
	ndict = sift_scope_dict_count(&sc->meta);
	set->vals = palloc(Max(ndict, 1) * sizeof(int64));
	fmgr_info_cxt(funcid, &flinfo, CurrentMemoryContext);
	for (uint32 code = 0; code < ndict; code++)
	{
		char	   *owned = NULL;
		uint32		len = 0;
		const char *s = sift_scope_dict_get(&sc->meta, code, &len, &owned);
		text	   *arg_t;
		LOCAL_FCINFO(fcinfo, 1);
		Datum		res;

		if (s == NULL)
			continue;
		arg_t = cstring_to_text_with_len(s, (int) len);
		if (owned != NULL)
			pfree(owned);
		InitFunctionCallInfoData(*fcinfo, &flinfo, 1, collid, NULL, NULL);
		fcinfo->args[0].value = PointerGetDatum(arg_t);
		fcinfo->args[0].isnull = false;
		res = FunctionCallInvoke(fcinfo);
		pfree(arg_t);
		if (fcinfo->isnull)
			continue;
		{
			const text *rt = DatumGetTextPP(res);
			const FuncSetTarget key = {
				.p = VARDATA_ANY(rt),
				.len = (uint32) VARSIZE_ANY_EXHDR(rt)
			};

			if (bsearch(&key, targets, ntargets, sizeof(FuncSetTarget), cmp_func_set_target) != NULL)
				set->vals[set->n++] = (int64) code;
		}
	}
	pfree(targets);
}

void
sift_f2_scope_dim_sets_prepare(CustomScanState *css, const ScopeSpec *sp, const SiftF2Scope *sc, SiftScopeDimExec *dx)
{
	const List *exprs = ((CustomScan *) css->ss.ps.plan)->custom_exprs;
	SiftScopeInputLayout layout;

	sift_agg_scope_input_layout(sp, -1, list_length(exprs), &layout);
	for (int f = 0; f < sp->ndim_filters; f++)
		if (sp->dim_filters[f].op == SDFLT_IN_SET)
		{
			const ScopeDimFilter *flt = &sp->dim_filters[f];
			const int	idx = (int) flt->ival;
			ExprState  *es;

			SIFT_INVARIANT(idx >= 0 && idx < layout.expr_dim_sets.n, "scope dim_set index %d out of range %d", idx, layout.expr_dim_sets.n);
			es = ExecInitExpr(list_nth(exprs, layout.expr_dim_sets.at + idx), &css->ss.ps);
			if (OidIsValid(flt->funcid))
				prepare_func_set(es, css->ss.ps.ps_ExprContext, sc, flt->funcid, flt->collid, &dx->filters[f].set);
			else
				prepare_set(es, css->ss.ps.ps_ExprContext, sc, &dx->filters[f].set);
		}
}

void
sift_f2_scope_dim_set_init_preds(const SiftColPred *pr, const SiftF2Scope *sc, bool is_str, SiftScopeDimSet *out)
{
	int			u = 0;

	*out = (SiftScopeDimSet) {.empty = pr->nvals == 0};
	if (pr->nvals <= 0)
		return;
	out->vals = palloc(pr->nvals * sizeof(int64));
	for (int k = 0; k < pr->nvals; k++)
	{
		int64		code;

		if (is_str)
		{
			code = sift_scope_dict_find(&sc->meta, pr->vals[k].v.s, (uint32) pr->vals[k].len);
			if (code < 0)
			{
				out->missing = true;
				continue;
			}
		}
		else
			code = pr->vals[k].v.i;
		out->vals[out->n++] = code;
	}
	qsort(out->vals, out->n, sizeof(int64), sift_cmp_i64);
	for (int i = 0; i < out->n; i++)
		if (u == 0 || out->vals[u - 1] != out->vals[i])
			out->vals[u++] = out->vals[i];
	out->n = u;
}

bool
sift_f2_scope_dim_set_match(const SiftScopeDimSet *set, bool neg, SiftScopeDimKind kind, int64 v, bool *inexact)
{
	if (neg && set->empty && !set->has_null)
		return true;
	if (v == (kind == SIFT_SDIM_DICT ? SIFT_SCOPE_DIM_DICT_NULL : SIFT_SCOPE_DIM_NULL) || (neg && set->has_null))
		return false;
	if (kind == SIFT_SDIM_DICT && v == SIFT_SCOPE_DIM_DICT_UNSEEN && set->missing)
	{
		*inexact = true;
		return false;
	}
	return sift_f2_scope_sorted_has_i64(set->vals, set->n, v) != neg;
}
