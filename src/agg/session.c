#include "postgres.h"

#include "catalog/pg_type_d.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/optimizer.h"

#include "agg/safety.h"
#include "agg/session.h"

static bool
session_value(Node *n, void *arg)
{
	if (n == NULL)
		return false;
	if (IsA(n, SQLValueFunction) || IsA(n, NextValueExpr))
		return true;
	if (IsA(n, CoerceViaIO))
	{
		const CoerceViaIO *c = (const CoerceViaIO *) n;

		if (!sift_agg_guc_independent_io_type(exprType((const Node *) c->arg)) ||
			!sift_agg_guc_independent_io_type(c->resulttype) || !agg_coll_det(c->resultcollid))
			return true;
	}
	if (IsA(n, FuncExpr))
	{
		const FuncExpr *f = (const FuncExpr *) n;

		if (f->funcresulttype == CSTRINGOID &&
			(list_length(f->args) != 1 || !sift_agg_guc_independent_io_type(exprType((const Node *) linitial(f->args)))))
			return true;
	}
	return expression_tree_walker(n, session_value, arg);
}

static bool
packed_expr_matches(Node *n, bool (*matches)(Node *))
{
	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_List:
			foreach_ptr(Node, item, (List *) n)
				if (packed_expr_matches(item, matches))
					return true;
			return false;
		case T_PartitionPruneInfo:
			return packed_expr_matches((Node *) ((const PartitionPruneInfo *) n)->prune_infos, matches);
		case T_PartitionedRelPruneInfo:
			{
				const PartitionedRelPruneInfo *pi = (const PartitionedRelPruneInfo *) n;

				return packed_expr_matches((Node *) pi->initial_pruning_steps, matches) ||
					packed_expr_matches((Node *) pi->exec_pruning_steps, matches);
			}
		case T_PartitionPruneStepOp:
			return packed_expr_matches((Node *) ((const PartitionPruneStepOp *) n)->exprs, matches);
		case T_PartitionPruneStepCombine:
		case T_Bitmapset:
		case T_IntList:
		case T_OidList:
		case T_XidList:
		case T_Integer:
		case T_Float:
		case T_String:
		case T_Boolean:
		case T_BitString:
			return false;
		default:
			return matches(n);
	}
}

static bool
expr_session_dependent(Node *n)
{
	return session_value(n, NULL) || contain_mutable_functions(n);
}

bool
sift_agg_session_dependent(Node *n)
{
	return packed_expr_matches(n, expr_session_dependent);
}

bool
sift_agg_packed_has_volatile(Node *n)
{
	return packed_expr_matches(n, contain_volatile_functions);
}
