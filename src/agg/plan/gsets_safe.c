/*
 * agg/plan/gsets_safe.c - Soundness proofs for consumer-proven GROUPING SETS pruning:
 *   1. sift_gset_having_safe: verify HAVING has no volatile functions, SRFs, SubLinks/SubPlans, or WindowFuncs.
 *   2. sift_gset_strip_bounded_arith: replace provably non-raising bounded float8/numeric arithmetic over
 *      integer/count leaves (with NULLIF(..., 0) zero guards on division) with harmless typed NULL constants
 *      before running the generic raising check. Arbitrary float inputs and narrowing casts are NEVER stripped.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "utils/builtins.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/numeric.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "core/float4.h"

#define GSET_ARITH_MAX_ABS 1e100
#define GSET_ARITH_MIN_NZ  1e-100

typedef struct ArithBound
{
	double		max_abs;
	double		min_nz;
	bool		nonzero;
} ArithBound;

static bool
having_disallowed_walker(Node *n, void *cx)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, WindowFunc))
		return true;
	return expression_tree_walker(n, having_disallowed_walker, cx);
}

bool
sift_gset_having_safe(const Query *q)
{
	if (q->havingQual == NULL)
		return true;
	return !contain_volatile_functions(q->havingQual) &&
		!expression_returns_set(q->havingQual) &&
		!having_disallowed_walker(q->havingQual, NULL);
}

static bool
widening_cast_fn(Oid fid)
{
	return fid == F_FLOAT8_INT2 || fid == F_FLOAT8_INT4 || fid == F_FLOAT8_INT8 ||
		fid == F_FLOAT8_FLOAT4 || fid == F_NUMERIC_INT2 || fid == F_NUMERIC_INT4 ||
		fid == F_NUMERIC_INT8 || fid == F_INT4_INT2 || fid == F_INT8_INT2 || fid == F_INT8_INT4;
}

static bool
const_finite_double(const Node *n, double *val)
{
	if (n == NULL)
		return false;
	check_stack_depth();
	while (IsA(n, RelabelType))
		n = (const Node *) sift_cast_const(RelabelType, n)->arg;
	if (IsA(n, Const))
	{
		const Const *c = sift_cast_const(Const, n);
		double		v;

		if (c->constisnull)
			return false;
		if (c->consttype == INT2OID)
			v = (double) DatumGetInt16(c->constvalue);
		else if (c->consttype == INT4OID)
			v = (double) DatumGetInt32(c->constvalue);
		else if (c->consttype == INT8OID)
			v = (double) DatumGetInt64(c->constvalue);
		else if (c->consttype == FLOAT4OID)
			v = sift_f4_datum_wide(c->constvalue);
		else if (c->consttype == FLOAT8OID)
			v = DatumGetFloat8(c->constvalue);
		else if (c->consttype == NUMERICOID)
		{
			Numeric		num = DatumGetNumeric(c->constvalue);

			if (numeric_is_nan(num) || numeric_is_inf(num))
				return false;
			v = DatumGetFloat8(DirectFunctionCall1(numeric_float8_no_overflow, c->constvalue));
		}
		else
			return false;
		if (isnan(v) || isinf(v) || fabs(v) > GSET_ARITH_MAX_ABS)
			return false;
		*val = v;
		return true;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *fe = sift_cast_const(FuncExpr, n);

		if (list_length(fe->args) == 1 && widening_cast_fn(fe->funcid))
			return const_finite_double((const Node *) linitial(fe->args), val);
	}
	return false;
}

static double
int_type_max_abs(Oid typid)
{
	if (typid == INT2OID)
		return 32768.0;
	if (typid == INT4OID)
		return 2147483648.0;
	if (typid == INT8OID)
		return 9223372036854775808.0;
	return 0.0;
}

static bool
int_eq_fn(Oid fn)
{
	return fn == F_INT2EQ || fn == F_INT4EQ || fn == F_INT8EQ ||
		fn == F_INT24EQ || fn == F_INT42EQ || fn == F_INT84EQ ||
		fn == F_INT48EQ || fn == F_INT28EQ || fn == F_INT82EQ;
}

static void
set_const_bound(ArithBound *out, double v)
{
	out->max_abs = fabs(v);
	out->min_nz = fabs(v);
	out->nonzero = (v != 0.0);
}

static const Node *
nullif_zero_arg(const Node *n, bool int_mode, Oid want_type)
{
	const NullIfExpr *ni = sift_cast_const(NullIfExpr, n);
	const Oid	fn = get_opcode(ni->opno);
	double		v;

	if (list_length(ni->args) != 2)
		return NULL;
	if (int_mode ? !int_eq_fn(fn) : fn != (want_type == FLOAT8OID ? F_FLOAT8EQ : F_NUMERIC_EQ))
		return NULL;
	if (!const_finite_double((const Node *) lsecond(ni->args), &v) || v != 0.0)
		return NULL;
	return (const Node *) linitial(ni->args);
}

static bool
bounded_int_expr(Query *q, const Node *n, ArithBound *out)
{
	Oid			typid;
	double		v;

	if (n == NULL)
		return false;
	check_stack_depth();
	while (IsA(n, RelabelType))
		n = (const Node *) sift_cast_const(RelabelType, n)->arg;
	typid = exprType(n);
	if (int_type_max_abs(typid) == 0.0)
		return false;
	if (const_finite_double(n, &v))
	{
		set_const_bound(out, v);
		return true;
	}
	if (IsA(n, Var) || IsA(n, Aggref))
	{
		if (IsA(n, Aggref))
		{
			const Aggref *a = sift_cast_const(Aggref, n);

			if (a->agglevelsup != 0 || agg_aggref_raises(a) ||
				agg_query_expr_may_raise(q, (Node *) list_make3(a->aggdirectargs, a->args, a->aggfilter)))
				return false;
		}
		out->max_abs = int_type_max_abs(typid);
		out->min_nz = 1.0;
		out->nonzero = false;
		return true;
	}
	if (IsA(n, NullIfExpr))
	{
		const Node *arg = nullif_zero_arg(n, true, typid);

		if (arg != NULL && bounded_int_expr(q, arg, out))
		{
			out->nonzero = true;
			return true;
		}
		return false;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *fe = sift_cast_const(FuncExpr, n);

		if (list_length(fe->args) == 1 &&
			(fe->funcid == F_INT4_INT2 || fe->funcid == F_INT8_INT2 || fe->funcid == F_INT8_INT4))
			return bounded_int_expr(q, (const Node *) linitial(fe->args), out);
	}
	return false;
}

static bool
int_to_real_cast_fn(Oid want_type, Oid fid)
{
	if (want_type == FLOAT8OID)
		return fid == F_FLOAT8_INT2 || fid == F_FLOAT8_INT4 || fid == F_FLOAT8_INT8;
	return fid == F_NUMERIC_INT2 || fid == F_NUMERIC_INT4 || fid == F_NUMERIC_INT8;
}

static bool
bounded_real_expr(Query *q, const Node *n, Oid want_type, ArithBound *out)
{
	const bool	is_f8 = (want_type == FLOAT8OID);
	double		v;

	if (n == NULL)
		return false;
	check_stack_depth();
	while (IsA(n, RelabelType))
		n = (const Node *) sift_cast_const(RelabelType, n)->arg;
	if (exprType(n) != want_type)
		return false;
	if (const_finite_double(n, &v))
	{
		set_const_bound(out, v);
		return true;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *fe = sift_cast_const(FuncExpr, n);

		return list_length(fe->args) == 1 && int_to_real_cast_fn(want_type, fe->funcid) &&
			bounded_int_expr(q, (const Node *) linitial(fe->args), out);
	}
	if (IsA(n, NullIfExpr))
	{
		const Node *arg = nullif_zero_arg(n, false, want_type);

		if (arg != NULL && bounded_real_expr(q, arg, want_type, out))
		{
			out->nonzero = true;
			return true;
		}
		return false;
	}
	if (IsA(n, OpExpr))
	{
		const OpExpr *op = sift_cast_const(OpExpr, n);
		const Oid	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
		const Oid	um_fn = is_f8 ? F_FLOAT8UM : F_NUMERIC_UMINUS;
		const Oid	pl_fn = is_f8 ? F_FLOAT8PL : F_NUMERIC_ADD;
		const Oid	mi_fn = is_f8 ? F_FLOAT8MI : F_NUMERIC_SUB;
		const Oid	mul_fn = is_f8 ? F_FLOAT8MUL : F_NUMERIC_MUL;
		const Oid	div_fn = is_f8 ? F_FLOAT8DIV : F_NUMERIC_DIV;
		ArithBound	a,
					b;

		if (fn == um_fn && list_length(op->args) == 1)
			return bounded_real_expr(q, (const Node *) linitial(op->args), want_type, out);
		if (list_length(op->args) != 2 ||
			!bounded_real_expr(q, (const Node *) linitial(op->args), want_type, &a) ||
			!bounded_real_expr(q, (const Node *) lsecond(op->args), want_type, &b))
			return false;
		if (fn == pl_fn || fn == mi_fn)
		{
			if (a.max_abs + b.max_abs > GSET_ARITH_MAX_ABS)
				return false;
			out->max_abs = a.max_abs + b.max_abs;
			out->min_nz = 0.0;
			out->nonzero = false;
			return true;
		}
		if (fn == mul_fn)
		{
			if (a.max_abs * b.max_abs > GSET_ARITH_MAX_ABS)
				return false;
			if (is_f8 && !(a.max_abs == 0.0 || b.max_abs == 0.0 ||
						   a.min_nz >= 1.0 || b.min_nz >= 1.0 ||
						   (a.min_nz > 0.0 && b.min_nz > 0.0 && a.min_nz * b.min_nz >= GSET_ARITH_MIN_NZ)))
				return false;
			out->max_abs = a.max_abs * b.max_abs;
			out->min_nz = (a.min_nz > 0.0 && b.min_nz > 0.0) ? a.min_nz * b.min_nz : 0.0;
			out->nonzero = a.nonzero && b.nonzero;
			return true;
		}
		if (fn == div_fn)
		{
			if (!b.nonzero || b.min_nz <= 0.0 || a.max_abs / b.min_nz > GSET_ARITH_MAX_ABS)
				return false;
			if (is_f8 && a.max_abs > 0.0 && !(a.min_nz > 0.0 && a.min_nz / b.max_abs >= GSET_ARITH_MIN_NZ))
				return false;
			out->max_abs = a.max_abs / b.min_nz;
			out->min_nz = (a.min_nz > 0.0 && b.max_abs > 0.0) ? a.min_nz / b.max_abs : 0.0;
			out->nonzero = a.nonzero;
			return true;
		}
	}
	return false;
}

static Node *
strip_bounded_arith_mutator(Node *n, Query *q)
{
	if (n == NULL)
		return NULL;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, OpExpr))
	{
		ArithBound	b;
		const Oid	typid = exprType(n);

		if ((typid == FLOAT8OID || typid == NUMERICOID) &&
			bounded_real_expr(q, n, typid, &b))
			return (Node *) makeNullConst(typid, -1, InvalidOid);
	}
	return expression_tree_mutator(n, strip_bounded_arith_mutator, q);
}

Node *
sift_gset_strip_bounded_arith(Query *q, Node *n)
{
	return strip_bounded_arith_mutator(n, q);
}
