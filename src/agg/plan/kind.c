/*
 * agg/plan/kind.c - which aggregate of a query the aggregate engine runs, and over which types
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_namespace_d.h"
#include "catalog/pg_aggregate.h"
#include "catalog/pg_proc.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/optimizer.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"

#include "agg/engine.h"
#include "agg/ext.h"
#include "agg/plan/int.h"
#include "agg/settings.h"
#include "agg/argext/argext.h"
#include "agg/argext/sql.h"
#include "agg/distinct/distinct.h"
#include "core/float4.h"

static bool
float_special_factor(Node *n)
{
	const Const *c = (const Const *) n;
	double		x;

	if (!IsA(n, Const))
		return !contain_var_clause(n);
	if (c->constisnull)
		return false;
	x = c->consttype == FLOAT4OID ? sift_f4_datum_wide(c->constvalue) : DatumGetFloat8(c->constvalue);
	return !isfinite(x) || x == 0;
}

/* The binned sum canonicalizes NaN, and decoding rows in index order cannot preserve PostgreSQL's NaN bits. */
bool
sift_agg_float_factor_sum(const Aggref *a)
{
	const OpExpr *op;
	Oid			func;

	if (a->aggfnoid != F_SUM_FLOAT4 && a->aggfnoid != F_SUM_FLOAT8)
		return false;
	op = (const OpExpr *) linitial_node(TargetEntry, a->args)->expr;
	if (!IsA(op, OpExpr))
		return false;
	func = get_opcode(op->opno);
	return (func == F_FLOAT4MUL || func == F_FLOAT8MUL || func == F_FLOAT48MUL || func == F_FLOAT84MUL) &&
		(float_special_factor(linitial(op->args)) || float_special_factor(lsecond(op->args)));
}

/* Builtin integer MIN/MAX(DISTINCT x) with builtin equality/order is idempotent: duplicates cannot change the extremum or its representation. */
static bool
distinct_int_extrema(const Aggref *a, SiftAggKind *kind)
{
	Oid			typid;
	Oid			eq;
	Oid			lt;
	SiftAggKind k;
	const TargetEntry *te;
	const SortGroupClause *sgc;

	if (a->aggstar || list_length(a->args) != 1 || list_length(a->aggargtypes) != 1 || list_length(a->aggdistinct) != 1)
		return false;
	switch (a->aggfnoid)
	{
		case F_MIN_INT2: typid = INT2OID; eq = F_INT2EQ; lt = F_INT2LT; k = SAGG_MIN; break;
		case F_MIN_INT4: typid = INT4OID; eq = F_INT4EQ; lt = F_INT4LT; k = SAGG_MIN; break;
		case F_MIN_INT8: typid = INT8OID; eq = F_INT8EQ; lt = F_INT8LT; k = SAGG_MIN; break;
		case F_MAX_INT2: typid = INT2OID; eq = F_INT2EQ; lt = F_INT2LT; k = SAGG_MAX; break;
		case F_MAX_INT4: typid = INT4OID; eq = F_INT4EQ; lt = F_INT4LT; k = SAGG_MAX; break;
		case F_MAX_INT8: typid = INT8OID; eq = F_INT8EQ; lt = F_INT8LT; k = SAGG_MAX; break;
		default: return false;
	}
	te = linitial_node(TargetEntry, a->args);
	sgc = linitial_node(SortGroupClause, a->aggdistinct);
	if (a->aggtype != typid || linitial_oid(a->aggargtypes) != typid || exprType((const Node *) te->expr) != typid ||
		te->ressortgroupref == 0 || sgc->tleSortGroupRef != te->ressortgroupref ||
		!OidIsValid(sgc->eqop) || get_opcode(sgc->eqop) != eq ||
		(OidIsValid(sgc->sortop) && get_opcode(sgc->sortop) != lt))
		return false;
	*kind = k;
	return true;
}

bool
sift_agg_agg_kind(const Aggref *a, SiftAggKind *kind)
{
	const char *name = get_func_name(a->aggfnoid);
	const bool	catalog = get_func_namespace(a->aggfnoid) == PG_CATALOG_NAMESPACE;
	const int	argdir = sift_argext_aggref_dir(a);

	if (argdir >= 0)
	{
		*kind = argdir == SIFT_ARG_MAX ? SAGG_ARG_MAX : SAGG_ARG_MIN;
		return a->aggfilter == NULL;
	}
	if (!catalog || name == NULL || a->aggfilter != NULL || a->aggorder != NIL || a->aggkind != AGGKIND_NORMAL || a->aggvariadic || sift_agg_float_factor_sum(a))
		return false;
	if (strcmp(name, "count") == 0)
		*kind = a->aggstar ? SAGG_COUNT_STAR : a->aggdistinct != NIL ? SAGG_COUNT_DISTINCT : SAGG_COUNT;
	else if (strcmp(name, "sum") == 0)
		*kind = a->aggdistinct != NIL ? SAGG_SUM_DISTINCT : SAGG_SUM;
	else if (strcmp(name, "avg") == 0)
		*kind = a->aggdistinct != NIL ? SAGG_AVG_DISTINCT : SAGG_AVG;
	else if (a->aggdistinct != NIL)
		return distinct_int_extrema(a, kind);
	else if (strcmp(name, "min") == 0)
		*kind = SAGG_MIN;
	else if (strcmp(name, "max") == 0)
		*kind = SAGG_MAX;
	else if (list_length(a->aggargtypes) != 1 || !sift_agg_ext_kind(name, linitial_oid(a->aggargtypes), kind))
		return false;
	return true;
}

static const Const *
string_agg_delimiter(const Aggref *a)
{
	if (a->aggfnoid != F_STRING_AGG_TEXT_TEXT || a->aggdistinct != NIL || a->aggorder != NIL)
		return NULL;
	const Expr *sep = ((const TargetEntry *) lsecond(a->args))->expr;

	return IsA(sep, Const) ? (const Const *) sep : NULL;
}

bool
sift_agg_agg_kind_with_constant(const Aggref *a, SiftAggCall *g)
{
	const Const *sep = string_agg_delimiter(a);

	if (sep != NULL)
	{
		g->kind = SAGG_STRING_AGG;
		g->sep = sep->constisnull ? NULL : DatumGetTextPP(sep->constvalue);
		return true;
	}
	return false;
}

bool
sift_agg_kind_takes(SiftAggKind kind, Oid typid)
{
	const SiftAggClass cls = sift_agg_class(typid);

	switch (kind)
	{
		case SAGG_COUNT:
			return cls != SAGG_C_NONE;
		case SAGG_COUNT_DISTINCT:
			return cls != SAGG_C_NONE || sift_dkey_datum_type(typid);
		case SAGG_SUM:
		case SAGG_SUM_DISTINCT:
			return typid != FLOAT4OID && (cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64);
		case SAGG_AVG:
		case SAGG_AVG_DISTINCT:
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64;
		case SAGG_MIN:
		case SAGG_MAX:
			return cls == SAGG_C_I32 || cls == SAGG_C_I64 || cls == SAGG_C_F64 || cls == SAGG_C_TEXT;
		case SAGG_STDDEV_POP:
		case SAGG_STDDEV_SAMP:
		case SAGG_VAR_POP:
		case SAGG_VAR_SAMP:
			return cls == SAGG_C_F64;
		case SAGG_BOOL_OR:
		case SAGG_BOOL_AND:
			return cls == SAGG_C_BOOL;
		case SAGG_STRING_AGG:
			return typid == TEXTOID;
		case SAGG_ARG_MAX:
		case SAGG_ARG_MIN:
			return sift_agg_arg_val_type(typid);
		case SAGG_COUNT_ROWS:
			return typid != NUMERICOID && (cls == SAGG_C_I32 || cls == SAGG_C_I64);
		default:
			return true;
	}
}

bool
sift_agg_kind_takes_col(const SiftAggCall *a, bool check_path_avg)
{
	if (a->arg.jleaf > 0 && a->arg.typid == NUMERICOID)
		return a->kind >= SAGG_COUNT && a->kind <= SAGG_MAX;
	if (a->arg.jleaf > 0 && a->arg.typid == FLOAT4OID && a->kind == SAGG_SUM)
		return !sift_agg_exact_float;
	return (check_path_avg || !sift_agg_path_avg_needs_check(a)) && sift_agg_kind_takes(a->kind, a->arg.typid);
}
