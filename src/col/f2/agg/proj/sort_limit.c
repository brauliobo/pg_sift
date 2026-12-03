/*
 * col/f2/agg/proj/sort_limit.c - the rows LIMIT and OFFSET ask a Sift Projection Scan for (col/f2/agg/proj/sort_limit.h).
 */
#include "postgres.h"

#include <limits.h>

#include "common/int.h"
#include "executor/executor.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"

#include "col/f2/agg/proj/sort_limit.h"

static int
limit_rows(int64 n, int64 off)
{
	int64		rows;

	if (n == 0)
		return 0;
	return n > 0 && off >= 0 && !pg_add_s64_overflow(n, off, &rows) && rows <= INT_MAX ? (int) rows : -1;
}

static int64
const_or(const Node *e, int64 otherwise)
{
	return e != NULL && IsA(e, Const) && !((const Const *) e)->constisnull ? DatumGetInt64(((const Const *) e)->constvalue) : otherwise;
}

bool
sift_agg_sort_bound_fixed(const Node *e)
{
	return e == NULL || (!contain_var_clause((Node *) e) && !contain_volatile_functions((Node *) e) && !contain_subplans((Node *) e));
}

int
sift_agg_sort_plan_limit(PlannerInfo *root, const Query *q, int64 guess)
{
	Node	   *count = estimate_expression_value(root, q->limitCount);
	Node	   *offset = q->limitOffset != NULL ? estimate_expression_value(root, q->limitOffset) : NULL;

	return limit_rows(const_or(count, guess), const_or(offset, 0));
}

int
sift_agg_sort_exec_limit(Node *limit_expr, Node *offset_expr, ExprContext *econtext)
{
	bool		null;
	int64		n;
	Datum		v;

	if (limit_expr == NULL)
		return -1;
	v = ExecEvalExprSwitchContext(ExecInitExpr((Expr *) limit_expr, NULL), econtext, &null);
	if (null)
		return -1;
	n = DatumGetInt64(v);
	v = ExecEvalExprSwitchContext(ExecInitExpr((Expr *) offset_expr, NULL), econtext, &null);
	return limit_rows(n, null ? 0 : DatumGetInt64(v));
}
