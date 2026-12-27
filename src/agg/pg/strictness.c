#include "postgres.h"
#include "agg/pg/strictness.h"
#include "optimizer/clauses.h"

bool
sift_pg_expr_nonstrict(Node *expr)
{
	return contain_nonstrict_functions(expr);
}
