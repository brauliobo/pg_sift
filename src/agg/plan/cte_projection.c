#include "postgres.h"

#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"

#include "agg/plan/cte_read_int.h"

typedef struct ProjectionScope
{
	Query	   *query;
	const struct ProjectionScope *parent;
} ProjectionScope;

typedef struct ProjectionWalk
{
	const Query *owner;
	const CommonTableExpr *cte;
	const ProjectionScope *scope;
	AttrNumber	column;
	bool		predicate;
	const RangeTblRef *spine;
} ProjectionWalk;

static bool projection_walk(Node *n, ProjectionWalk *w);

static const ProjectionScope *
ancestor(const ProjectionScope *scope, Index levels)
{
	while (levels-- > 0 && scope != NULL)
		scope = scope->parent;
	return scope;
}

static bool
projection_column(RangeTblEntry *rte, AttrNumber column, ProjectionWalk *w);

static bool
setop_column(Node *n, AttrNumber column, ProjectionWalk *w)
{
	if (IsA(n, RangeTblRef))
		return projection_column(rt_fetch(castNode(RangeTblRef, n)->rtindex, w->scope->query->rtable), column, w);

	SetOperationStmt *s = castNode(SetOperationStmt, n);

	check_stack_depth();
	return setop_column(s->larg, column, w) || setop_column(s->rarg, column, w);
}

static bool
projection_column(RangeTblEntry *rte, AttrNumber column, ProjectionWalk *w)
{
	const ProjectionScope *scope = w->scope;
	Query	   *sub = NULL;
	List	   *aliases = NIL;

	switch (rte->rtekind)
	{
		case RTE_CTE:
			if (rte->self_reference)
				return false;
			scope = ancestor(scope, rte->ctelevelsup);
			if (scope == NULL)
				return false;
			if (scope->query == w->owner && strcmp(rte->ctename, w->cte->ctename) == 0)
				return column == InvalidAttrNumber || column == w->column;
			foreach_node(CommonTableExpr, cte, scope->query->cteList)
				if (strcmp(rte->ctename, cte->ctename) == 0 && !cte->cterecursive &&
					IsA(cte->ctequery, Query))
				{
					sub = castNode(Query, cte->ctequery);
					break;
				}
			break;
		case RTE_SUBQUERY:
			sub = rte->subquery;
			break;
		case RTE_JOIN:
			aliases = rte->joinaliasvars;
			break;
#if PG_VERSION_NUM >= 180000
		case RTE_GROUP:
			aliases = rte->groupexprs;
			break;
#endif
		default:
			return false;
	}
	if (aliases != NIL)
		return projection_walk(column == InvalidAttrNumber ? (Node *) aliases :
							   list_nth(aliases, column - 1), w);
	if (sub == NULL)
		return false;

	ProjectionScope child = {.query = sub, .parent = scope};
	ProjectionWalk source = *w;

	source.scope = &child;
	if (sub->setOperations != NULL)
		return setop_column(sub->setOperations, column, &source);
	if (column == InvalidAttrNumber)
	{
		foreach_node(TargetEntry, te, sub->targetList)
			if (!te->resjunk && projection_walk((Node *) te->expr, &source))
				return true;
		return false;
	}

	TargetEntry *te = get_tle_by_resno(sub->targetList, column);

	return te != NULL && projection_walk((Node *) te->expr, &source);
}

static bool
predicate_reads_column(Node *n, ProjectionWalk *w)
{
	ProjectionWalk predicate = *w;

	predicate.predicate = true;
	return projection_walk(n, &predicate);
}

static bool
join_quals_read_column(JoinExpr *j, ProjectionWalk *w)
{
	if (w->spine == NULL || w->scope->parent != NULL)
		return predicate_reads_column(j->quals, w);

	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		if (!predicate_reads_column(c, w))
			continue;

		const List *args = castNode(OpExpr, c)->args;
		const Var  *left = linitial_node(Var, args);

		if (left->varno != (Index) w->spine->rtindex)
			left = lsecond_node(Var, args);
		if (!sift_cte_left_column_nonconstant(w->scope->query, w->spine, left->varattno))
			return true;
	}
	return false;
}

static bool
projection_walk(Node *n, ProjectionWalk *w)
{
	if (n == NULL)
		return false;
	check_stack_depth();
	if (IsA(n, Query))
	{
		Query	   *q = castNode(Query, n);
		ProjectionScope scope = {.query = q, .parent = w->scope};
		ProjectionWalk query = *w;

		if (n == w->cte->ctequery)
			return false;
		query.scope = &scope;
		return predicate_reads_column(q->havingQual, &query) ||
			query_tree_walker(q, projection_walk, &query,
							  QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES);
	}
	if (IsA(n, Var))
	{
		const Var  *v = castNode(Var, n);
		ProjectionWalk source = *w;

		if (!w->predicate || v->varattno < 0)
			return false;
		source.scope = ancestor(w->scope, v->varlevelsup);
		return source.scope != NULL &&
			projection_column(rt_fetch(v->varno, source.scope->query->rtable), v->varattno, &source);
	}
	if (IsA(n, RangeTblEntry))
	{
		RangeTblEntry *rte = castNode(RangeTblEntry, n);

		if (rte->securityQuals != NIL || rte->tablesample != NULL)
			return true;
		if (rte->rtekind == RTE_SUBQUERY)
			return rte->lateral ? predicate_reads_column((Node *) rte->subquery, w) :
				projection_walk((Node *) rte->subquery, w);
		return rte->lateral && (predicate_reads_column((Node *) rte->functions, w) ||
								predicate_reads_column((Node *) rte->values_lists, w) ||
								predicate_reads_column((Node *) rte->tablefunc, w));
	}
	if (IsA(n, FromExpr))
	{
		FromExpr   *f = castNode(FromExpr, n);

		return predicate_reads_column(f->quals, w) || projection_walk((Node *) f->fromlist, w);
	}
	if (IsA(n, JoinExpr))
	{
		JoinExpr   *j = castNode(JoinExpr, n);

		return join_quals_read_column(j, w) ||
			projection_walk(j->larg, w) || projection_walk(j->rarg, w);
	}
	return expression_tree_walker(n, projection_walk, w);
}

static bool
inner_join_tree(const Node *n)
{
	if (IsA(n, RangeTblRef))
		return true;
	if (!IsA(n, JoinExpr))
		return false;

	const JoinExpr *j = castNode(JoinExpr, n);

	check_stack_depth();
	return j->jointype == JOIN_INNER && inner_join_tree(j->larg) && inner_join_tree(j->rarg);
}

static const RangeTblRef *
projection_spine(Query *top)
{
	const FromExpr *from = top->jointree;

	if (from == NULL || from->quals != NULL || top->havingQual != NULL || list_length(from->fromlist) != 1 ||
		!IsA(linitial(from->fromlist), JoinExpr))
		return NULL;
	List	   *stack = list_make1(top);
	const RangeTblRef *leaf = sift_cte_spine_series_leaf(top, stack, linitial(from->fromlist));

	list_free(stack);
	return leaf;
}

bool
sift_cte_projects_after_join(Query *top, const Query *owner, const CommonTableExpr *cte, AttrNumber column)
{
	const Query *body = castNode(Query, cte->ctequery);
	const FromExpr *from = body->jointree;
	ProjectionWalk w = {.owner = owner, .cte = cte, .column = column};

	if (body->hasAggs || body->hasSubLinks || body->hasTargetSRFs || body->hasWindowFuncs || body->groupClause != NIL ||
		body->havingQual != NULL || from == NULL || from->quals != NULL || list_length(from->fromlist) != 1 ||
		!IsA(linitial(from->fromlist), JoinExpr) || !inner_join_tree(linitial(from->fromlist)))
		return false;
	w.spine = projection_spine(top);
	return !projection_walk((Node *) top, &w);
}
