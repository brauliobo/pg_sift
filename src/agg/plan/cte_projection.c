#include "postgres.h"

#include "access/transam.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "nodes/plannodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/prep.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_hoist.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/safety.h"
#include "core/steps.h"

typedef struct ProjectionScope
{
	Query	   *query;
	const struct ProjectionScope *parent;
} ProjectionScope;

typedef struct ProjectionWalk
{
	Query	   *top;
	const Query *owner;
	const CommonTableExpr *cte;
	Index		leaf_rti;
	const ProjectionScope *scope;
	AttrNumber	column;
	bool		predicate;
	bool		nulling_join;
	const Bitmapset *lrels, *rrels;
	const Bitmapset *spine;
} ProjectionWalk;

static bool projection_walk(Node *n, ProjectionWalk *w);
static Bitmapset *projection_spine(const ProjectionScope *scope);

static const ProjectionScope *
ancestor(const ProjectionScope *scope, Index levels)
{
	while (levels-- > 0 && scope != NULL)
		scope = scope->parent;
	return scope;
}

static List *
projection_stack(const ProjectionScope *scope)
{
	List	   *stack = NIL;

	for (; scope != NULL; scope = scope->parent)
		stack = lappend(stack, scope->query);
	return stack;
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
				return w->leaf_rti != 0;
			scope = ancestor(scope, rte->ctelevelsup);
			if (scope == NULL)
				return w->leaf_rti != 0;
			if (w->cte != NULL && scope->query == w->owner && strcmp(rte->ctename, w->cte->ctename) == 0)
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
		case RTE_RELATION:
		case RTE_FUNCTION:
		case RTE_TABLEFUNC:
		case RTE_VALUES:
		case RTE_RESULT:
		case RTE_NAMEDTUPLESTORE:
			return false;
		default:
			return w->leaf_rti != 0;
	}
	if (aliases != NIL)
		return column > list_length(aliases) ? w->leaf_rti != 0 :
			projection_walk(column == InvalidAttrNumber ? (Node *) aliases : list_nth(aliases, column - 1), w);
	if (sub == NULL)
		return w->leaf_rti != 0;

	ProjectionScope child = {.query = sub, .parent = scope};
	ProjectionWalk source = *w;

	source.scope = &child;
	source.spine = NULL;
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

	return te == NULL ? w->leaf_rti != 0 : projection_walk((Node *) te->expr, &source);
}

static bool
predicate_reads_column(Node *n, ProjectionWalk *w)
{
	ProjectionWalk predicate = *w;

	predicate.predicate = true;
	return projection_walk(n, &predicate);
}

static bool
spine_column_filtered(const ProjectionWalk *w, const Var *v)
{
	ProjectionWalk filter = {
		.top = w->top,
		.owner = w->scope->query,
		.leaf_rti = v->varno,
		.column = v->varattno,
	};

	return projection_walk((Node *) w->top, &filter);
}

static bool
var_nulled_by_join(const Var *v, const ProjectionWalk *w)
{
	const ProjectionScope *scope = ancestor(w->scope, v->varlevelsup);

	return scope != NULL && scope->query == w->owner && bms_is_member(w->leaf_rti, v->varnullingrels);
}

static bool
full_join_may_reduce(const JoinExpr *j, const ProjectionWalk *w)
{
	/* Reduction can turn match conditions into input restrictions. */
	Relids		lrels = get_relids_in_jointree(j->larg, true, true);
	Relids		rrels = get_relids_in_jointree(j->rarg, true, true);
	ProjectionWalk filter = {
		.top = w->top,
		.owner = w->scope->query,
		.leaf_rti = (Index) j->rtindex,
		.nulling_join = true,
		.lrels = lrels,
		.rrels = rrels,
	};
	bool		reduces = projection_walk((Node *) w->top, &filter);

	bms_free(lrels);
	bms_free(rrels);
	return reduces;
}

static const OpExpr *
join_eq_op(const Node *c)
{
	const bool	ns = is_notclause(c);
	const Node *inner = ns ? (const Node *) get_notclausearg((Expr *) unconstify(Node *, c)) : c;

	return (ns ? IsA(inner, DistinctExpr) : IsA(inner, OpExpr)) ? (const OpExpr *) inner : NULL;
}

static bool
join_quals_read_column(JoinExpr *j, ProjectionWalk *w)
{
	if (w->leaf_rti != 0)
	{
		if (w->scope->query == w->owner && (!w->nulling_join || j->rtindex == (int) w->leaf_rti))
			return false;
		if (!w->nulling_join && j->jointype == JOIN_FULL)
			return predicate_reads_column(j->quals, w) && full_join_may_reduce(j, w);
	}
	if (w->nulling_join || w->spine == NULL || j->jointype != JOIN_LEFT)
		return predicate_reads_column(j->quals, w);

	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		const OpExpr *op;
		const List *args;
		const Var  *left;
		List	   *stack;
		bool		nonconstant;

		if (!predicate_reads_column(c, w))
			continue;
		if ((op = join_eq_op(c)) == NULL)
			return true;
		args = op->args;
		left = linitial_node(Var, args);
		if (!bms_is_member(left->varno, w->spine))
			left = lsecond_node(Var, args);
		stack = projection_stack(w->scope);
		nonconstant = sift_cte_left_column_nonconstant(w->scope->query, stack, left);
		list_free(stack);
		if (!nonconstant || (w->scope->parent != NULL && spine_column_filtered(w, left)))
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
		Bitmapset  *spine;
		bool		reads;

		if (w->cte != NULL && n == w->cte->ctequery)
			return false;
		query.scope = &scope;
		spine = w->cte != NULL ? projection_spine(&scope) : NULL;
		query.spine = spine;
		reads = predicate_reads_column(q->havingQual, &query) ||
			query_tree_walker(q, projection_walk, &query,
							  QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES | QTW_IGNORE_RT_SUBQUERIES);
		bms_free(spine);
		return reads;
	}
	if (IsA(n, Var))
	{
		const Var  *v = castNode(Var, n);
		ProjectionWalk source = *w;

		if (!w->predicate)
			return false;
		if (w->nulling_join && var_nulled_by_join(v, w))
			return true;
		if (v->varattno < 0)
			return false;
		source.scope = ancestor(w->scope, v->varlevelsup);
		if (source.scope == NULL)
			return w->leaf_rti != 0;
		if (!w->nulling_join && source.scope->query == w->owner && v->varno == w->leaf_rti)
			return v->varattno == InvalidAttrNumber || v->varattno == w->column;
		return projection_column(rt_fetch(v->varno, source.scope->query->rtable), v->varattno, &source);
	}
	if (w->nulling_join && IsA(n, CoalesceExpr))
	{
		const List *args = castNode(CoalesceExpr, n)->args;

		if (list_length(args) == 2 && IsA(linitial(args), Var) && IsA(lsecond(args), Var))
		{
			const Var  *a = linitial_node(Var, args);
			const Var  *b = lsecond_node(Var, args);

			/* Null-extended Vars keep COALESCE intact through PostgreSQL's simplifier. */
			if (var_nulled_by_join(a, w) && var_nulled_by_join(b, w) &&
				((bms_is_member(a->varno, w->lrels) && bms_is_member(b->varno, w->rrels)) ||
				 (bms_is_member(a->varno, w->rrels) && bms_is_member(b->varno, w->lrels))))
				return false;
		}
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
	if (w->leaf_rti != 0 && IsA(n, SetOperationStmt) && castNode(SetOperationStmt, n)->op != SETOP_UNION)
	{
		ProjectionWalk predicate = *w;

		predicate.predicate = true;
		return setop_column(n, InvalidAttrNumber, &predicate);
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

	const JoinExpr *j = sift_cast_const(JoinExpr, n);

	check_stack_depth();
	return j->jointype == JOIN_INNER && inner_join_tree(j->larg) && inner_join_tree(j->rarg);
}

static bool
projection_sources(const Query *q, const List *stack, const Node *n, bool cross, Bitmapset **sources)
{
	if (IsA(n, RangeTblRef))
	{
		const Index rti = sift_cast_const(RangeTblRef, n)->rtindex;

		if (!sift_cte_projection_source(q, stack, rti, cross))
			return false;
		*sources = bms_add_member(*sources, rti);
		return true;
	}
	if (!IsA(n, JoinExpr))
		return false;

	const JoinExpr *j = sift_cast_const(JoinExpr, n);
	Index		r;
	check_stack_depth();
	if (j->jointype == JOIN_INNER && j->quals == NULL)
		return projection_sources(q, stack, j->larg, true, sources) &&
			projection_sources(q, stack, j->rarg, true, sources);
	if (cross || j->jointype != JOIN_LEFT ||
		(!sift_cte_right_grouped_barrier(q, stack, j->rarg) &&
		 (!IsA(j->rarg, RangeTblRef) || rt_fetch(castNode(RangeTblRef, j->rarg)->rtindex, q->rtable)->lateral)) ||
		!projection_sources(q, stack, j->larg, cross, sources))
		return false;
	r = castNode(RangeTblRef, j->rarg)->rtindex;
	foreach_ptr(Node, c, make_ands_implicit((Expr *) j->quals))
	{
		const OpExpr *op = join_eq_op(c);
		const Var  *a, *b;

		if (op == NULL || op->opno >= FirstNormalObjectId || list_length(op->args) != 2 ||
			!IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Var) ||
			!op_hashjoinable(op->opno, exprType(linitial(op->args))))
			return false;
		a = linitial_node(Var, op->args);
		b = lsecond_node(Var, op->args);
		if (a->varlevelsup != 0 || b->varlevelsup != 0 || a->varattno <= 0 || b->varattno <= 0 ||
			!((b->varno == r && bms_is_member(a->varno, *sources)) ||
			  (a->varno == r && bms_is_member(b->varno, *sources))))
			return false;
	}
	return true;
}

static Bitmapset *
projection_spine(const ProjectionScope *scope)
{
	const Query *q = scope->query;
	const FromExpr *from = q->jointree;

	if (from == NULL || from->quals != NULL || q->havingQual != NULL || list_length(from->fromlist) != 1 ||
		!IsA(linitial(from->fromlist), JoinExpr))
		return NULL;
	List	   *stack = projection_stack(scope);
	Bitmapset  *sources = NULL;
	bool		ok = projection_sources(q, stack, linitial(from->fromlist), false, &sources);

	list_free(stack);
	if (!ok)
	{
		bms_free(sources);
		return NULL;
	}
	return sources;
}

bool
sift_cte_projects_after_join(Query *top, const Query *owner, const CommonTableExpr *cte, AttrNumber column)
{
	const Query *body = castNode(Query, cte->ctequery);
	const FromExpr *from = body->jointree;
	ProjectionWalk w = {.top = top, .owner = owner, .cte = cte, .column = column};

	if (body->hasAggs || body->hasTargetSRFs || body->hasWindowFuncs || body->groupClause != NIL ||
		body->groupingSets != NIL || body->havingQual != NULL || body->setOperations != NULL || body->distinctClause != NIL ||
		body->limitCount != NULL || body->limitOffset != NULL || from == NULL || list_length(from->fromlist) != 1 ||
		(body->hasSubLinks && checkExprHasSubLink((Node *) from)) ||
		!inner_join_tree(linitial(from->fromlist)))
		return false;
	return !projection_walk((Node *) top, &w);
}

/* Match PostgreSQL's removal of unused subquery outputs before testing whether a ranking filter can raise. */
static void
prune_unused_subquery_outputs(Query *q)
{
	Index		rti = 0;

	check_stack_depth();
	CHECK_FOR_INTERRUPTS();
	if (q->setOperations != NULL)
		return;
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		Query	   *sub = rte->subquery;
		Bitmapset  *read;
		bool		all;

		rti++;
		if (rte->rtekind != RTE_SUBQUERY || rte->security_barrier || sub->setOperations != NULL ||
			(sub->distinctClause != NIL && !sub->hasDistinctOn))
			continue;
		read = sift_cte_cols_read(q, rti, true, NULL, &all);
		if (!all)
			foreach_node(TargetEntry, te, sub->targetList)
				if (!te->resjunk && !sift_cte_kept(te, false, read) && !IsA(te->expr, Const) &&
					!contain_volatile_functions((Node *) te->expr) && !expression_returns_set((Node *) te->expr))
					te->expr = (Expr *) makeNullConst(exprType((Node *) te->expr), exprTypmod((Node *) te->expr), exprCollation((Node *) te->expr));
		bms_free(read);
		prune_unused_subquery_outputs(sub);
	}
}

static CommonTableExpr *
materialized_filter(const ProjectionScope *scope, const RangeTblEntry *rte)
{
	if (rte->rtekind != RTE_CTE || rte->self_reference || (scope = ancestor(scope, rte->ctelevelsup)) == NULL)
		return NULL;
	foreach_node(CommonTableExpr, cte, scope->query->cteList)
		if (cte->ctematerialized == CTEMaterializeAlways && !cte->cterecursive && strcmp(rte->ctename, cte->ctename) == 0 &&
			sift_cte_has_agg_or_window(castNode(Query, cte->ctequery)))
			return cte;
	return NULL;
}

typedef struct FilterProjectionWalk
{
	const ProjectionScope *scope;
	List	   *materialized;
	bool		prune_outputs;
} FilterProjectionWalk;

static void
keep_materialized_filter(FilterProjectionWalk *w, CommonTableExpr *cte)
{
	if (!list_member_ptr(w->materialized, cte))
	{
		if (w->prune_outputs)
			prune_unused_subquery_outputs(castNode(Query, cte->ctequery));
		w->materialized = lappend(w->materialized, cte);
	}
}

static void
keep_bounded_join_inputs(FilterProjectionWalk *w, const JoinExpr *join)
{
	if (join->jointype != JOIN_INNER || join->quals == NULL)
		return;
	const Node *sides[] = {join->larg, join->rarg};

	for (int i = 0; i < lengthof(sides); i++)
		if (IsA(sides[i], RangeTblRef))
		{
			const Index rti = sift_cast_const(RangeTblRef, sides[i])->rtindex;
			CommonTableExpr *cte = materialized_filter(w->scope, rt_fetch(rti, w->scope->query->rtable));

			if (cte != NULL && castNode(Query, cte->ctequery)->limitCount != NULL)
				keep_materialized_filter(w, cte);
		}
}

static bool
filter_projection_walk(Node *n, FilterProjectionWalk *w)
{
	if (n == NULL)
		return false;
	SIFT_SKIP_CONST_LIST(n, false);
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, SubLink) && ((SubLink *) n)->subLinkType == ANY_SUBLINK)
	{
		Query	   *sub = castNode(Query, ((SubLink *) n)->subselect);
		ProjectionScope scope = {.query = sub,.parent = w->scope};
		const FromExpr *from = sub->jointree;
		CommonTableExpr *cte = from != NULL && list_length(from->fromlist) == 1 && IsA(linitial(from->fromlist), RangeTblRef)
			? materialized_filter(&scope, rt_fetch(linitial_node(RangeTblRef, from->fromlist)->rtindex, sub->rtable)) : NULL;

		if (cte != NULL)
			keep_materialized_filter(w, cte);
		else if (w->prune_outputs && sift_cte_has_agg_or_window(sub))
			prune_unused_subquery_outputs(sub);
	}
	if (IsA(n, JoinExpr))
		keep_bounded_join_inputs(w, castNode(JoinExpr, n));
	if (IsA(n, Query))
	{
		ProjectionScope scope = {.query = (Query *) n,.parent = w->scope};

		check_stack_depth();
		w->scope = &scope;
		query_tree_walker((Query *) n, filter_projection_walk, w, QTW_IGNORE_JOINALIASES);
		w->scope = scope.parent;
		return false;
	}
	return expression_tree_walker(n, filter_projection_walk, w);
}

List *
sift_cte_prepare_filters(Query *q, bool prune_outputs)
{
	FilterProjectionWalk w = {.prune_outputs = prune_outputs};

	filter_projection_walk((Node *) q, &w);
	return w.materialized;
}

typedef struct MatCteReadersWalk
{
	const Query *owner;
	const CommonTableExpr *cte;
	const ProjectionScope *scope;
	Bitmapset  *read;
	int			readers;
	bool		all;
} MatCteReadersWalk;

static bool
mat_cte_readers_walk(Node *n, MatCteReadersWalk *w)
{
	if (n == NULL || w->all)
		return w->all;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		ProjectionScope scope = {.query = q, .parent = w->scope};
		Index		rti = 0;

		check_stack_depth();
		foreach_node(RangeTblEntry, rte, q->rtable)
		{
			const ProjectionScope *target;

			rti++;
			if (rte->rtekind != RTE_CTE || rte->self_reference)
				continue;
			target = ancestor(&scope, rte->ctelevelsup);
			if (target == NULL || target->query != w->owner || strcmp(rte->ctename, w->cte->ctename) != 0)
				continue;
			w->readers++;
			{
				bool		reader_all = false;
				Bitmapset  *cols = sift_cte_cols_read(q, rti, true, NULL, &reader_all);

				w->all |= reader_all;
				w->read = bms_add_members(w->read, cols);
				bms_free(cols);
				if (w->all)
					return true;
			}
		}
		w->scope = &scope;
		if (q->hasSubLinks)
			query_tree_walker(q, mat_cte_readers_walk, w, QTW_IGNORE_JOINALIASES);
		else
		{
			bool		seen_self = q != w->owner;

			SIFT_LINEAR_WALK(cte_w, list_length(q->cteList));
			foreach_node(CommonTableExpr, cte, q->cteList)
			{
				SIFT_WALK_STEP(cte_w);
				if (!seen_self)
				{
					seen_self = cte == w->cte;
					continue;
				}
				if (mat_cte_readers_walk(cte->ctequery, w))
					break;
			}
			if (!w->all)
			{
				SIFT_LINEAR_WALK(rte_w, list_length(q->rtable));
				foreach_node(RangeTblEntry, rte, q->rtable)
				{
					SIFT_WALK_STEP(rte_w);
					if (rte->rtekind == RTE_SUBQUERY && mat_cte_readers_walk((Node *) rte->subquery, w))
						break;
				}
			}
		}
		w->scope = scope.parent;
		return w->all;
	}
	return expression_tree_walker(n, mat_cte_readers_walk, w);
}

static bool
mat_cte_body_prunable(const Query *body)
{
	if (body->commandType != CMD_SELECT || body->setOperations != NULL || body->distinctClause != NIL ||
		body->rowMarks != NIL || body->hasTargetSRFs || body->hasModifyingCTE || body->hasRowSecurity)
		return false;
	foreach_node(RangeTblEntry, rte, body->rtable)
		if (rte->security_barrier || rte->securityQuals != NIL)
			return false;
	return true;
}

typedef struct PruneMatCtesWalk
{
	const Query *root;
	int			rls_state;		/* 0 = unchecked, 1 = no rls, -1 = has rls */
	bool		pruned;
} PruneMatCtesWalk;

static bool
prune_materialized_ctes_walk(Node *n, PruneMatCtesWalk *pw)
{
	if (n == NULL || pw->rls_state < 0)
		return pw->rls_state < 0;
	CHECK_FOR_INTERRUPTS();
	SIFT_SKIP_CONST_LIST(n, false);
	if (IsA(n, Query))
	{
		Query	   *owner = (Query *) n;

		check_stack_depth();
		SIFT_LINEAR_WALK(cte_w, list_length(owner->cteList));
		foreach_node(CommonTableExpr, cte, owner->cteList)
		{
			Query	   *body;
			MatCteReadersWalk rw = {.owner = owner, .cte = cte};
			bool		has_candidate = false;

			SIFT_WALK_STEP(cte_w);
			if (cte->cterecursive || !IsA(cte->ctequery, Query) ||
				cte->ctematerialized == CTEMaterializeNever ||
				(cte->ctematerialized != CTEMaterializeAlways && cte->cterefcount <= 1))
				continue;
			body = castNode(Query, cte->ctequery);
			if (!mat_cte_body_prunable(body))
				continue;
			SIFT_LINEAR_WALK(cand_w, list_length(body->targetList));
			foreach_node(TargetEntry, te, body->targetList)
			{
				SIFT_WALK_STEP(cand_w);
				if (!te->resjunk && te->ressortgroupref == 0 && !IsA(te->expr, Const))
				{
					has_candidate = true;
					break;
				}
			}
			if (!has_candidate)
				continue;
			mat_cte_readers_walk((Node *) owner, &rw);
			if (rw.readers > 0 && !rw.all)
			{
				SIFT_LINEAR_WALK(te_w, list_length(body->targetList));
				foreach_node(TargetEntry, te, body->targetList)
				{
					SIFT_WALK_STEP(te_w);
					if (te->resjunk || te->ressortgroupref != 0 || bms_is_member(te->resno, rw.read) ||
						IsA(te->expr, Const) ||
						!agg_node_quiet((Node *) te->expr) ||
						agg_unplanned_node_may_raise((Node *) te->expr) ||
						expression_returns_set((Node *) te->expr) ||
						checkExprHasSubLink((Node *) te->expr) ||
						contain_agg_clause((Node *) te->expr) ||
						contain_window_function((Node *) te->expr))
						continue;
					if (pw->rls_state == 0)
						pw->rls_state = agg_query_reads_rls(pw->root) ? -1 : 1;
					if (pw->rls_state < 0)
						break;
					te->expr = (Expr *) makeNullConst(exprType((Node *) te->expr),
													  exprTypmod((Node *) te->expr),
													  exprCollation((Node *) te->expr));
					pw->pruned = true;
				}
			}
			bms_free(rw.read);
			if (pw->rls_state < 0)
				return true;
		}
		if (owner->hasSubLinks)
			return query_tree_walker(owner, prune_materialized_ctes_walk, pw, QTW_IGNORE_JOINALIASES);
		SIFT_LINEAR_WALK(sub_cte_w, list_length(owner->cteList));
		foreach_node(CommonTableExpr, cte, owner->cteList)
		{
			SIFT_WALK_STEP(sub_cte_w);
			if (prune_materialized_ctes_walk(cte->ctequery, pw))
				return true;
		}
		SIFT_LINEAR_WALK(sub_rte_w, list_length(owner->rtable));
		foreach_node(RangeTblEntry, rte, owner->rtable)
		{
			SIFT_WALK_STEP(sub_rte_w);
			if (rte->rtekind == RTE_SUBQUERY && prune_materialized_ctes_walk((Node *) rte->subquery, pw))
				return true;
		}
		return false;
	}
	return expression_tree_walker(n, prune_materialized_ctes_walk, pw);
}

bool
sift_cte_prune_materialized_outputs(Query *q)
{
	PruneMatCtesWalk pw = {.root = q};

	if (q == NULL)
		return false;
	prune_materialized_ctes_walk((Node *) q, &pw);
	return pw.pruned;
}
