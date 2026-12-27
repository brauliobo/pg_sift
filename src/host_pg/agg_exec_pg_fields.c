#include "postgres.h"
#include "nodes/pathnodes.h"

extern void sift_fields_from_expr(const FromExpr *node, uint64 *out);

void
sift_fields_from_expr(const FromExpr *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->fromlist);
	out[1] = (uint64) (uintptr_t) (node->quals);
}

extern void sift_fields_join_expr(const JoinExpr *node, uint64 *out);

void
sift_fields_join_expr(const JoinExpr *node, uint64 *out)
{
	out[0] = (uint64) node->jointype;
	out[1] = (uint64) (uintptr_t) (node->larg);
	out[2] = (uint64) (uintptr_t) (node->rarg);
	out[3] = (uint64) (uintptr_t) (node->quals);
}

extern void sift_fields_array_expr(const ArrayExpr *node, uint64 *out);

void
sift_fields_array_expr(const ArrayExpr *node, uint64 *out)
{
	out[0] = node->multidims;
}

extern void sift_fields_subscript(const SubscriptingRef *node, uint64 *out);

void
sift_fields_subscript(const SubscriptingRef *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->refassgnexpr);
	out[1] = node->refcontainertype;
}

extern void sift_fields_json_predicate(const JsonIsPredicate *node, uint64 *out);

void
sift_fields_json_predicate(const JsonIsPredicate *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->expr);
}

extern void sift_fields_current_date(const SQLValueFunction *node, uint64 *out);

void
sift_fields_current_date(const SQLValueFunction *node, uint64 *out)
{
	out[0] = (node->op == SVFOP_CURRENT_DATE);
}

extern void sift_fields_set_columns(const SetOperationStmt *node, uint64 *out);

void
sift_fields_set_columns(const SetOperationStmt *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->colTypes);
	out[1] = (uint64) (uintptr_t) (node->groupClauses);
	out[2] = (uint64) (uintptr_t) (node->larg);
	out[3] = (uint64) (uintptr_t) (node->rarg);
}

extern void sift_fields_window_clause(const WindowClause *node, uint64 *out);

void
sift_fields_window_clause(const WindowClause *node, uint64 *out)
{
	out[0] = (uint64) (uint32) node->frameOptions;
	out[1] = (uint64) (uintptr_t) (node->startOffset);
	out[2] = (uint64) (uintptr_t) (node->endOffset);
	out[3] = (uint64) (uintptr_t) (node->partitionClause);
	out[4] = (uint64) (uintptr_t) (node->orderClause);
}

extern void sift_fields_sort_group(const SortGroupClause *node, uint64 *out);

void
sift_fields_sort_group(const SortGroupClause *node, uint64 *out)
{
	out[0] = node->sortop;
	out[1] = node->eqop;
}

extern void sift_fields_aggregate(const Aggref *node, uint64 *out);

void
sift_fields_aggregate(const Aggref *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->aggdirectargs);
	out[1] = (uint64) (uintptr_t) (node->aggorder);
	out[2] = (uint64) (uintptr_t) (node->aggdistinct);
	out[3] = (uint64) (uintptr_t) (node->args);
}

extern void sift_fields_window_func(const WindowFunc *node, uint64 *out);

void
sift_fields_window_func(const WindowFunc *node, uint64 *out)
{
	out[0] = node->winfnoid;
	out[1] = node->winstar;
	out[2] = (uint64) (uintptr_t) (node->args);
}

extern void sift_fields_row_compare(const RowCompareExpr *node, uint64 *out);

void
sift_fields_row_compare(const RowCompareExpr *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->opnos);
	out[1] = (uint64) (uintptr_t) (node->opfamilies);
	out[2] = (uint64) (uintptr_t) (node->inputcollids);
	out[3] = (uint64) (uintptr_t) (node->largs);
	out[4] = (uint64) (uintptr_t) (node->rargs);
}

extern void sift_fields_min_max(const MinMaxExpr *node, uint64 *out);

void
sift_fields_min_max(const MinMaxExpr *node, uint64 *out)
{
	out[0] = node->minmaxtype;
	out[1] = node->inputcollid;
	out[2] = (uint64) (uintptr_t) (node->args);
}

extern void sift_fields_subplan(const SubPlan *node, uint64 *out);

void
sift_fields_subplan(const SubPlan *node, uint64 *out)
{
	out[0] = (uint64) (uint32) node->plan_id;
	out[1] = (uint64) node->subLinkType;
	out[2] = node->firstColType;
	out[3] = node->useHashTable;
	out[4] = (uint64) (uintptr_t) (node->testexpr);
	out[5] = (uint64) (uintptr_t) (node->parParam);
	out[6] = (uint64) (uintptr_t) (node->args);
	out[7] = (uint64) (uintptr_t) (node->setParam);
}

extern void sift_fields_cte(const CommonTableExpr *node, uint64 *out);

void
sift_fields_cte(const CommonTableExpr *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->ctename);
	out[1] = node->cterecursive;
	out[2] = (uint64) (uintptr_t) (node->ctequery);
}

extern void sift_fields_range_function(const RangeTblFunction *node, uint64 *out);

void
sift_fields_range_function(const RangeTblFunction *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->funcexpr);
}

extern void sift_fields_rte(const RangeTblEntry *node, uint64 *out);

void
sift_fields_rte(const RangeTblEntry *node, uint64 *out)
{
	out[0] = node->rtekind;
	out[1] = node->relid;
	out[2] = (uint64) node->security_barrier |
			 ((uint64) node->self_reference << 1) |
			 ((uint64) node->inh << 2) |
			 ((uint64) (node->securityQuals != NIL) << 3) |
			 ((uint64) (node->tablesample != NULL) << 4) |
			 ((uint64) (uint8) node->relkind << 8) |
			 ((uint64) node->funcordinality << 16);
	out[3] = node->perminfoindex;
	out[4] = (uint64) (uintptr_t) (node->functions);
	out[5] = (uint64) (uintptr_t) (node->values_lists);
	out[6] = (uint64) (uintptr_t) (node->ctename);
	out[7] = node->ctelevelsup;
}

extern void sift_query_fields(const Query *node, uint64 *out);

void
sift_query_fields(const Query *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->cteList);
	out[1] = (uint64) (uintptr_t) (node->rtable);
	out[2] = (uint64) (uintptr_t) (node->rteperminfos);
	out[3] = (uint64) (uintptr_t) (node->jointree);
	out[4] = (uint64) (uintptr_t) (node->setOperations);
	out[5] = (uint64) (uintptr_t) (node->havingQual);
	out[6] = (uint64) (uintptr_t) (node->limitOffset);
	out[7] = (uint64) node->hasRowSecurity |
			 ((uint64) node->hasModifyingCTE << 1) |
			 ((uint64) (node->utilityStmt != NULL) << 2) |
			 ((uint64) (node->rowMarks != NIL) << 3) |
			 ((uint64) (node->commandType == CMD_SELECT) << 4);
}

extern void sift_fields_planner(const PlannerInfo *node, uint64 *out);

void
sift_fields_planner(const PlannerInfo *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->parent_root);
	out[1] = (uint64) (uintptr_t) (node->parse);
	out[2] = (uint64) (uintptr_t) (node->glob);
	out[3] = (uint64) (uintptr_t) (node->init_plans);
	out[4] = (uint64) (uintptr_t) (node->append_rel_list);
	out[5] = node->qual_security_level;
	out[6] = (uint64) (uintptr_t) (node->simple_rel_array);
	out[7] = (uint64) node->simple_rel_array_size;
}

extern void sift_fields_global(const PlannerGlobal *node, uint64 *out);

void
sift_fields_global(const PlannerGlobal *node, uint64 *out)
{
	out[0] = (uint64) (uintptr_t) (node->subroots);
}

extern void sift_fields_append_rel(const AppendRelInfo *node, uint64 *out);

void
sift_fields_append_rel(const AppendRelInfo *node, uint64 *out)
{
	out[0] = node->parent_relid;
	out[1] = node->child_relid;
}

extern void sift_fields_index(const IndexOptInfo *node, uint64 *out);

void
sift_fields_index(const IndexOptInfo *node, uint64 *out)
{
	out[0] = node->hypothetical;
	out[1] = (uint64) (uintptr_t) (node->indpred);
	out[2] = node->predOK;
	out[3] = (uint64) node->ncolumns;
	out[4] = (uint64) (uintptr_t) (node->indexkeys);
}

extern void sift_fields_relation(RelOptInfo *node, uint64 *out);

void
sift_fields_relation(RelOptInfo *node, uint64 *out)
{
	out[0] = node->reloptkind;
	out[1] = IS_DUMMY_REL(node);
	out[2] = (uint64) (uintptr_t) (node->subroot);
	out[3] = node->rtekind;
	out[4] = (uint64) (uintptr_t) (node->baserestrictinfo);
	out[5] = (uint64) (uintptr_t) (node->joininfo);
}

extern void sift_fields_restriction(const RestrictInfo *node, uint64 *out);

void
sift_fields_restriction(const RestrictInfo *node, uint64 *out)
{
	out[0] = node->security_level;
	out[1] = (uint64) (uintptr_t) (node->orclause);
	out[2] = (uint64) (uintptr_t) (node->clause);
}

extern void sift_fields_set_operation(const SetOperationStmt *node, uint64 *out);

void
sift_fields_set_operation(const SetOperationStmt *node, uint64 *out)
{
	out[0] = (uint64) node->op;
	out[1] = node->all;
	out[2] = (uint64) (uintptr_t) (node->larg);
}
