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

bool
sift_agg_session_dependent(Node *n)
{
	if (n == NULL)
		return false;
	switch (nodeTag(n))
	{
		case T_List:
			foreach_ptr(Node, item, (List *) n)
				if (sift_agg_session_dependent(item))
					return true;
			return false;
		case T_PartitionPruneInfo:
			return sift_agg_session_dependent((Node *) ((const PartitionPruneInfo *) n)->prune_infos);
		case T_PartitionedRelPruneInfo:
			{
				const PartitionedRelPruneInfo *pi = (const PartitionedRelPruneInfo *) n;

				return sift_agg_session_dependent((Node *) pi->initial_pruning_steps) ||
					sift_agg_session_dependent((Node *) pi->exec_pruning_steps);
			}
		case T_PartitionPruneStepOp:
			return sift_agg_session_dependent((Node *) ((const PartitionPruneStepOp *) n)->exprs);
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
			return session_value(n, NULL) || contain_mutable_functions(n);
	}
}
