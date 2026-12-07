/*
 * agg/join/pairs.c - the expressions of a statement over the pairs of a join (agg/join/pairs.h).
 */
#include "postgres.h"

#include "catalog/pg_am_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/paths.h"
#include "optimizer/placeholder.h"
#include "core/store/ops.h"

#include "agg/exists_plan.h"
#include "agg/expr/pg.h"
#include "agg/join/pairs.h"
#include "agg/plan/qual.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/sort_raises.h"
#include "agg/unnest/exists.h"
#include "agg/unnest/jsonb.h"
#include "core/compat.h"

typedef struct PairCtx
{
	AggPlan	   *p;
	int			in_sub;			/* below a sub-plan the evaluator may run (its parameters are its own or of an InitPlan) */
	int			in_short;		/* below a short-circuiting operand (CASE/COALESCE/OR/AND/MinMax): never promote raising JSON reads to rcol */
	bool		ok;
} PairCtx;

/* a column the pairs carry: a column of the fact table, of the element or of a dimension, what the index holds of an expression of the fact table (jsonb_exists(doc, 'k') of an expression column),
 * or the flag of a test of the row (INDEX_VAR) */
static bool
pair_source(AggPlan *p, Node *n, SiftAggCol *out)
{
	const Var  *v = (const Var *) n;

	if (sift_agg_placeholder_below_join(n))
		return sift_agg_pg_derived_col(p, (Expr *) n, false, out);
	if (IsA(n, Var) && v->varno == INDEX_VAR)
	{
		*out = (SiftAggCol) {.attno = v->varattno,.typid = BOOLOID};
		return sift_agg_col_is_flag(out) && v->varattno - SIFT_AGG_XFLAG_VATT < p->xseed->ntests;
	}
	if (p->elem_rel != NULL && bms_equal(pull_varnos(p->root, n), p->elem_rel->relids))
		return sift_agg_unnest_column(p, (const Expr *) n, out);
	if (!IsA(n, Var))
		return bms_equal(pull_varnos(p->root, n), p->rel->relids) && sift_agg_read_of(p, (const Expr *) n, false, out) && out->src == SAGG_SRC_ATTR;
	if (v->varlevelsup != 0)
		return false;
	return sift_agg_plan_read_column(p, (const Expr *) v, true, out) || sift_agg_plan_doc_column(p, (const Expr *) v, out);
}

/* the place of the column n is among the columns of the pairs, which it is added to when new; -1 when the pairs cannot carry it */
static int
pair_col(AggPlan *p, Node *n)
{
	SiftAggExt  *x = p->xseed;
	int			i;

	for (i = 0; i < x->nrcol; i++)
		if (equal(p->pair_src[i], n))
			return i;
	if (i == SIFT_AGG_RESID_COLS || !pair_source(p, n, &x->rcol[i]))
		return -1;
	p->pair_src[i] = n;
	x->nrcol++;
	return i;
}

/* a copy of n whose Vars name no outer join that nulls them */
static Node *
unnulled(Node *n, void *cx)
{
	if (n != NULL && IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		return (Node *) v;
	}
	return expression_tree_mutator(n, unnulled, cx);
}

/* n as the column of the pairs it is (a Var without the outer joins that null it, which the pairs carry as NULLs, or a call the index holds), or NULL when it is none */
static Node *
pair_column(PairCtx *c, Node *n)
{
	Node	   *src = unnulled(n, NULL);
	Var		   *nv;
	int			i;

	if (!IsA(src, Var) && !sift_agg_placeholder_below_join(src) && (!(IsA(src, FuncExpr) || IsA(src, OpExpr) || IsA(src, CoerceViaIO)) || !contain_var_clause(src)))
		return NULL;
	if (c->in_short > 0 && !IsA(src, Var) && !sift_agg_placeholder_below_join(src) && agg_node_may_raise(src))
		return NULL;
	if ((i = pair_col(c->p, src)) < 0)
		return NULL;
	nv = makeVar(1, (AttrNumber) (i + 1), c->p->xseed->rcol[i].typid, exprTypmod(n), exprCollation(n), 0);
	nv->varnosyn = 1;
	nv->varattnosyn = nv->varattno;
	return (Node *) nv;
}

static Node *
pair_var(Node *n, PairCtx *c)
{
	Node	   *nv;

	if (n == NULL || !c->ok)
		return n;
	if (IsA(n, SubPlan) && sift_agg_pgexpr_plan_ok(c->p->root, (Expr *) n))
	{
		Node	   *out;

		c->in_sub++;
		out = expression_tree_mutator(n, pair_var, c);
		c->in_sub--;
		return out;
	}
	if (IsA(n, Param) && c->in_sub > 0)
		return n;
	if (IsA(n, PlaceHolderVar) && sift_agg_placeholder_is_expr(c->p->root, (PlaceHolderVar *) n))
		return pair_var((Node *) ((PlaceHolderVar *) n)->phexpr, c);
	if (sift_agg_placeholder_below_join(n) && (nv = pair_column(c, n)) != NULL)
		return nv;
	if (IsA(n, PlaceHolderVar) || IsA(n, Param) || IsA(n, SubLink) || IsA(n, SubPlan) || IsA(n, Aggref) || IsA(n, WindowFunc))
	{
		c->ok = false;
		return n;
	}
	if (IsA(n, NullTest) && !((const NullTest *) n)->argisrow)
	{
		int			att;
		Var		   *present = sift_agg_doc_present_var(c->p, ((const NullTest *) n)->arg, &att);

		if (present != NULL)
		{
			NullTest   *nt = copyObject((NullTest *) n);

			nt->arg = (Expr *) present;
			return pair_var((Node *) nt, c);
		}
	}
	if ((nv = pair_column(c, n)) != NULL)
		return nv;
	if (IsA(n, CaseExpr))
	{
		CaseExpr   *cx = makeNode(CaseExpr);
		List	   *args = NIL;

		*cx = *(const CaseExpr *) n;
		cx->arg = (Expr *) pair_var((Node *) cx->arg, c);
		c->in_short++;
		foreach_node(CaseWhen, w, cx->args)
		{
			CaseWhen   *nw = makeNode(CaseWhen);

			*nw = *w;
			if (cx->arg == NULL && foreach_current_index(w) == 0)
			{
				c->in_short--;
				nw->expr = (Expr *) pair_var((Node *) w->expr, c);
				c->in_short++;
			}
			else
				nw->expr = (Expr *) pair_var((Node *) w->expr, c);
			nw->result = (Expr *) pair_var((Node *) w->result, c);
			args = lappend(args, nw);
		}
		cx->args = args;
		cx->defresult = (Expr *) pair_var((Node *) cx->defresult, c);
		c->in_short--;
		return (Node *) cx;
	}
	if (IsA(n, CoalesceExpr) || IsA(n, MinMaxExpr))
	{
		Node	   *out;

		c->in_short++;
		out = expression_tree_mutator(n, pair_var, c);
		c->in_short--;
		return out;
	}
	if (is_andclause(n) || is_orclause(n))
	{
		BoolExpr   *bx = makeNode(BoolExpr);
		List	   *args = NIL;

		*bx = *(const BoolExpr *) n;
		foreach_ptr(Node, a, bx->args)
		{
			if (foreach_current_index(a) == 1)
				c->in_short++;
			args = lappend(args, pair_var(a, c));
		}
		if (list_length(bx->args) > 1)
			c->in_short--;
		bx->args = args;
		return (Node *) bx;
	}
	if (!IsA(n, Var))
		return expression_tree_mutator(n, pair_var, c);
	c->ok = false;
	return n;
}

/* the expression is NULL when its columns are: strict all through, or NULLIF of such an expression and of b that gives a value */
static bool
null_on_null(Node *e)
{
	if (IsA(e, NullIfExpr))
	{
		Node	   *rhs = lsecond(((NullIfExpr *) e)->args);

		return null_on_null(linitial(((NullIfExpr *) e)->args)) && !agg_node_nonstrict(rhs);
	}
	return agg_node_null_on_null(e);
}

/* what reads no column and cannot raise: eval_const_expressions folded every such immutable expression into a Const */
static bool
column_free_safe(Node *n)
{
	if (n != NULL && IsA(n, RelabelType))
		return column_free_safe((Node *) ((RelabelType *) n)->arg);
	if (n != NULL && IsA(n, List))
	{
		bool		safe = true;

		foreach_ptr(Node, e, (List *) n)
			safe &= column_free_safe(e);
		return safe;
	}
	return n == NULL || IsA(n, Const) || (IsA(n, Param) && ((Param *) n)->paramkind == PARAM_EXTERN);
}

/* a part of the expression that reads no column and may raise: PostgreSQL evaluates it on a row with no match, before the strict function over it sees a NULL argument */
static bool
raises_without_columns(Node *n, void *cx)
{
	return n != NULL && (contain_var_clause(n) ? expression_tree_walker(n, raises_without_columns, cx) : !column_free_safe(n));
}

bool
sift_agg_placeholder_is_expr(PlannerInfo *root, PlaceHolderVar *phv)
{
	Node	   *e = (Node *) phv->phexpr;
	const Relids vars = pull_varnos(root, e);

	return phv->phlevelsup == 0 && !bms_is_empty(vars) && bms_is_subset(vars, find_placeholder_info(root, phv)->ph_eval_at) && null_on_null(e) &&
		!raises_without_columns(e, NULL) && !contain_volatile_functions(e) && !contain_subplans(e);
}

Node *
sift_agg_pair_expr(AggPlan *p, Node *e)
{
	PairCtx		c = {.p = p,.ok = true};
	Node	   *out = pair_var(sift_agg_plan_unnest_keys(p) ? (Node *) sift_agg_plan_json_vars(p, (Expr *) e, false) : e, &c);

	return c.ok ? out : NULL;
}

static bool
opaque_placeholder(Node *n, void *context)
{
	PlannerInfo *root = (PlannerInfo *) context;

	return n != NULL && ((IsA(n, PlaceHolderVar) && !sift_agg_placeholder_is_expr(root, (PlaceHolderVar *) n)) || expression_tree_walker(n, opaque_placeholder, context));
}

/*
 * a placeholder other than a strict expression (sift_agg_placeholder_is_expr) in a condition of the join or of a relation, or in a class of equal expressions a condition made (not the
 * order of a key): the keys and conditions of the pairs read columns, the other placeholders are the output's (sift_agg_placeholder_values)
 */
bool
sift_agg_join_placeholder_in_quals(PlannerInfo *root, Relids base)
{
	int			r = -1;

	if (root->placeholder_list == NIL)
		return false;
	while ((r = bms_next_member(base, r)) >= 0)
	{
		const RelOptInfo *rel = root->simple_rel_array[r];

		if (rel == NULL)
			continue;
		foreach_node(RestrictInfo, ri, list_concat_copy(rel->baserestrictinfo, rel->joininfo))
			if (opaque_placeholder((Node *) ri->clause, root))
				return true;
	}
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		foreach_node(EquivalenceMember, em, ec->ec_members)
			if (ec->ec_sources != NIL && opaque_placeholder((Node *) em->em_expr, root))
				return true;
	return false;
}

/* the conditions of a join as the pairs test them: in the order of PostgreSQL's join filter, the cheapest first (order_qual_clauses) */
static bool
seed_conditions(AggPlan *p, List *quals, List **out)
{
	foreach_node(RestrictInfo, ri, sift_agg_quals_in_order(p->root, quals))
	{
		Node	   *e;

		if (contain_volatile_functions((Node *) ri->clause) || (e = sift_agg_pair_expr(p, (Node *) ri->clause)) == NULL)
			return false;
		*out = lappend(*out, e);
	}
	return true;
}

/* the result of the CASE of a split as the flag of its test; NULL when the plan has no test of it */
static Node *
split_result(const AggPlan *p, const SiftAggExistsSplit *sx, const Const *value)
{
	const int	flag = sift_agg_unnest_split_flag(p, sx->sp, value);

	return flag < 0 ? NULL : (Node *) makeVar(INDEX_VAR, SIFT_AGG_XFLAG_VATT + flag, BOOLOID, -1, InvalidOid, 0);
}

/* the condition of the pairs a split is: its CASE over the flags of its tests */
static bool
seed_split(AggPlan *p, const SiftAggExistsSplit *sx)
{
	CaseExpr   *cx = copyObject(unconstify(CaseExpr *, sx->cx));
	Node	   *e;

	cx->casetype = BOOLOID;
	cx->casecollid = InvalidOid;
	foreach_node(CaseWhen, w, cx->args)
		if ((w->result = (Expr *) split_result(p, sx, (const Const *) w->result)) == NULL)
			return false;
	if ((cx->defresult = (Expr *) split_result(p, sx, sift_agg_exists_split_else(sx))) == NULL || (e = sift_agg_pair_expr(p, (Node *) cx)) == NULL)
		return false;
	p->xseed->resid = lappend(p->xseed->resid, e);
	return true;
}

/* the join a condition of the join no key says is tested at: 1 + the last dimension it reads (0: none), after them all when it reads the lateral relation (the element and its lookups) */
static int
cond_level(const SiftAggJoinShape *sh, const RestrictInfo *ri, Relids lateral)
{
	int			level = 0;

	for (int d = 0; d < sh->nd; d++)
		if (bms_overlap(ri->clause_relids, sh->dim[d].rels))
			level = d + 1;
	return bms_overlap(ri->clause_relids, lateral) ? sh->nd + 1 : level;
}

/*
 * the conditions of the join no key says, in PostgreSQL's order: each at the join of the last dimension it reads, before the next is probed, and those that read the lateral relation
 * after the function, which runs as late as it can; under the RIGHT or FULL join of a dimension the lateral relation is joined first, and they are all tested above both
 */
static bool
seed_join_conditions(AggPlan *p, const SiftAggJoinShape *sh)
{
	Relids		lateral = sh->elem != NULL ? bms_add_member(bms_copy(sh->elem_nest), sh->elem->relid) : NULL;
	bool		ok = true;

	for (int d = 0; d < sh->nd; d++)
		if (sift_star_preserves_dim(sh->dim[d].mode))
			return seed_conditions(p, sh->resid, &p->xseed->resid);
	for (int level = 0; ok && level <= sh->nd + 1; level++)
	{
		List	   *at = NIL;

		foreach_node(RestrictInfo, ri, sh->resid)
			if (cond_level(sh, ri, lateral) == level)
				at = lappend(at, ri);
		ok = seed_conditions(p, at, &p->xseed->resid);
	}
	return ok;
}

bool
sift_agg_join_seed_resid(AggPlan *p, const SiftAggJoinShape *sh)
{
	if (!seed_join_conditions(p, sh))
		return false;
	foreach_ptr(SiftAggExistsSplit, sx, sh->splits)
		if (!seed_split(p, sx))
			return false;
	for (int d = 0; d < sh->nd; d++)
		if (!seed_conditions(p, sh->dim[d].on, &p->xseed->on[d]))
			return false;
	return true;
}

/* the input of a path that reads every row of it (a Limit or a Memoize does not), or NULL */
Path *
sift_agg_join_whole_input(Path *p)
{
	if (sift_is_sorted_unique_path(p))
		return ((SiftSortedUniquePath *) p)->subpath;
	switch (nodeTag(p))
	{
		case T_AggPath: return ((AggPath *) p)->subpath;
		case T_GroupPath: return ((GroupPath *) p)->subpath;
		case T_GroupingSetsPath: return ((GroupingSetsPath *) p)->subpath;
		case T_WindowAggPath: return ((WindowAggPath *) p)->subpath;
		case T_SortPath: return ((SortPath *) p)->subpath;
		case T_IncrementalSortPath: return ((IncrementalSortPath *) p)->spath.subpath;
		case T_ProjectionPath: return ((ProjectionPath *) p)->subpath;
		case T_ProjectSetPath: return ((ProjectSetPath *) p)->subpath;
		case T_MaterialPath: return ((MaterialPath *) p)->subpath;
		case T_UniquePath: return ((UniquePath *) p)->subpath;
		case T_GatherPath: return ((GatherPath *) p)->subpath;
		case T_GatherMergePath: return ((GatherMergePath *) p)->subpath;
		default: return NULL;
	}
}

/* True iff p or any descendant path in the current query level is a CustomPath (SubqueryScanPath is a leaf scan of an independent subroot). */
bool
sift_agg_join_has_custom_path(const Path *p)
{
	const Path *in;

	if (p == NULL)
		return false;
	if (IsA(p, CustomPath))
		return true;
	if ((in = sift_agg_join_whole_input(unconstify(Path *, p))) != NULL)
		return sift_agg_join_has_custom_path(in);
	if (IsA(p, LimitPath))
		return sift_agg_join_has_custom_path(((const LimitPath *) p)->subpath);
	if (IsA(p, MemoizePath))
		return sift_agg_join_has_custom_path(((const MemoizePath *) p)->subpath);
	if (IsA(p, LockRowsPath))
		return sift_agg_join_has_custom_path(((const LockRowsPath *) p)->subpath);
	if (IsA(p, ModifyTablePath))
		return sift_agg_join_has_custom_path(((const ModifyTablePath *) p)->subpath);
	if (IsA(p, SetOpPath))
	{
		const SetOpPath *sp = (const SetOpPath *) p;

#if PG_VERSION_NUM >= 180000
		return sift_agg_join_has_custom_path(sp->leftpath) || sift_agg_join_has_custom_path(sp->rightpath);
#else
		return sift_agg_join_has_custom_path(sp->subpath);
#endif
	}
	if (IsA(p, RecursiveUnionPath))
	{
		const RecursiveUnionPath *rp = (const RecursiveUnionPath *) p;

		return sift_agg_join_has_custom_path(rp->leftpath) || sift_agg_join_has_custom_path(rp->rightpath);
	}
	if (IsA(p, NestPath) || IsA(p, HashPath) || IsA(p, MergePath))
	{
		const JoinPath *jp = (const JoinPath *) p;

		return sift_agg_join_has_custom_path(jp->outerjoinpath) || sift_agg_join_has_custom_path(jp->innerjoinpath);
	}
	if (IsA(p, AppendPath) || IsA(p, MergeAppendPath))
	{
		foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((const AppendPath *) p)->subpaths : ((const MergeAppendPath *) p)->subpaths)
			if (sift_agg_join_has_custom_path(sub))
				return true;
		return false;
	}
	return false;
}

bool
sift_agg_join_target_raises(PlannerInfo *root, const PathTarget *pt)
{
	return pt != NULL && pt->exprs != NIL && agg_planned_expr_may_raise(root, (Node *) pt->exprs);
}

static bool
path_tree_raises(PlannerInfo *root, const Path *p)
{
	if (p == NULL)
		return false;
	if ((p->param_info != NULL && agg_planned_rinfos_may_raise(root, p->param_info->ppi_clauses)) ||
		sift_agg_join_target_raises(root, p->pathtarget))
		return true;
	switch (nodeTag(p))
	{
		case T_NestPath:
		case T_HashPath:
		case T_MergePath:
			{
				const JoinPath *jp = (const JoinPath *) p;

				return agg_planned_rinfos_may_raise(root, jp->joinrestrictinfo) ||
					path_tree_raises(root, jp->outerjoinpath) || path_tree_raises(root, jp->innerjoinpath);
			}
		case T_AppendPath:
		case T_MergeAppendPath:
			foreach_ptr(Path, sub, IsA(p, AppendPath) ? ((const AppendPath *) p)->subpaths : ((const MergeAppendPath *) p)->subpaths)
				if (path_tree_raises(root, sub))
					return true;
			return false;
		case T_AggPath:
			return path_tree_raises(root, ((const AggPath *) p)->subpath);
		case T_GroupPath:
			return path_tree_raises(root, ((const GroupPath *) p)->subpath);
		case T_GroupingSetsPath:
			return path_tree_raises(root, ((const GroupingSetsPath *) p)->subpath);
		case T_WindowAggPath:
			return path_tree_raises(root, ((const WindowAggPath *) p)->subpath);
		case T_SortPath:
			return path_tree_raises(root, ((const SortPath *) p)->subpath);
		case T_IncrementalSortPath:
			return path_tree_raises(root, ((const IncrementalSortPath *) p)->spath.subpath);
		case T_ProjectionPath:
			return path_tree_raises(root, ((const ProjectionPath *) p)->subpath);
		case T_ProjectSetPath:
			return path_tree_raises(root, ((const ProjectSetPath *) p)->subpath);
		case T_MaterialPath:
			return path_tree_raises(root, ((const MaterialPath *) p)->subpath);
		case T_UniquePath:
			return path_tree_raises(root, ((const UniquePath *) p)->subpath);
		case T_GatherPath:
			return path_tree_raises(root, ((const GatherPath *) p)->subpath);
		case T_GatherMergePath:
			return path_tree_raises(root, ((const GatherMergePath *) p)->subpath);
		case T_LimitPath:
			return path_tree_raises(root, ((const LimitPath *) p)->subpath);
		case T_MemoizePath:
			return path_tree_raises(root, ((const MemoizePath *) p)->subpath);
		default:
			return false;
	}
}

bool
sift_agg_join_path_raises(PlannerInfo *root, const Path *p, const List *joinquals)
{
	Relids		rels;
	bool		raises;

	if (agg_planned_rinfos_may_raise(root, joinquals))
		return true;
	if (p == NULL)
		return false;
	rels = bms_copy(IS_OTHER_REL(p->parent) ? p->parent->top_parent_relids : p->parent->relids);
	raises = sift_agg_join_dim_quals_raise(root, rels) || path_tree_raises(root, p);
	bms_free(rels);
	return raises;
}

bool
sift_agg_join_need_block(PlannerInfo *root)
{
	const Query *q = root->parse;

	return q->limitCount != NULL || root->tuple_fraction > 0.0 ||
		q->hasWindowFuncs || q->hasTargetSRFs || agg_query_sorts_raise(q) ||
		(q->havingQual != NULL && agg_planned_expr_may_raise(root, q->havingQual)) ||
		agg_planned_expr_may_raise(root, (Node *) q->targetList);
}

bool
sift_agg_join_whole_input_block(PlannerInfo *root, const Path *p, bool need_block)
{
	if (IsA(p, SortPath))
		return agg_query_sorts_raise(root->parse) ||
			sift_agg_join_target_raises(root, ((const SortPath *) p)->subpath->pathtarget);
	if (IsA(p, AggPath))
	{
		const AggPath *ap = (const AggPath *) p;
		const bool	self_raises = agg_query_aggs_may_raise(root->parse) ||
			agg_sort_raises(root->parse->groupClause, root->parse->targetList) ||
			sift_agg_join_target_raises(root, ap->subpath->pathtarget);

		return ((ap->aggstrategy == AGG_HASHED || ap->aggstrategy == AGG_PLAIN) && !self_raises) ? false : need_block || self_raises;
	}
#if PG_VERSION_NUM < 190000
	if (IsA(p, UniquePath) && ((const UniquePath *) p)->umethod == UNIQUE_PATH_HASH)
		return agg_query_sorts_raise(root->parse) || sift_agg_join_target_raises(root, ((const UniquePath *) p)->subpath->pathtarget);
#endif
	if (IsA(p, ProjectionPath))
		return need_block || sift_agg_join_target_raises(root, p->pathtarget);
	return need_block;
}

bool
sift_agg_join_subquery_blocking(PlannerInfo *root, const Path *p)
{
	const Path *sub;
	PlannerInfo *subroot = p->parent != NULL ? p->parent->subroot : NULL;

	if (!IsA(p, SubqueryScanPath) || subroot == NULL ||
		agg_planned_rinfos_may_raise(root, p->parent->baserestrictinfo) ||
		sift_agg_join_target_raises(root, p->pathtarget))
		return false;
	sub = ((const SubqueryScanPath *) p)->subpath;
	while (sub != NULL && IsA(sub, ProjectionPath))
	{
		if (sift_agg_join_target_raises(subroot, sub->pathtarget))
			return false;
		sub = ((const ProjectionPath *) sub)->subpath;
	}
	if (sub != NULL && IsA(sub, LimitPath))
	{
		const LimitPath *lp = (const LimitPath *) sub;

		if (agg_planned_expr_may_raise(subroot, lp->limitOffset) ||
			agg_planned_expr_may_raise(subroot, lp->limitCount))
			return false;
		sub = lp->subpath;
	}
	return sub != NULL &&
		(IsA(sub, SortPath) ||
		 (IsA(sub, CustomPath) &&
		  (((const CustomPath *) sub)->methods == &sift_agg_group_path_methods ||
		   ((const CustomPath *) sub)->methods == &sift_agg_topn_path_methods ||
		   ((const CustomPath *) sub)->methods == &sift_agg_two_path_methods)));
}

static bool
btree_leading_bound(PlannerInfo *root, RelOptInfo *rel, const IndexOptInfo *ix, int k)
{
	Bitmapset  *atts = NULL;

	if (ix->relam != BTREE_AM_OID || k == 0)
		return true;
	foreach_node(RestrictInfo, ri, rel->baserestrictinfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &atts);
	foreach_node(RestrictInfo, ri, rel->joininfo)
		pull_varattnos((Node *) ri->clause, rel->relid, &atts);
	foreach_node(EquivalenceClass, ec, root->eq_classes)
		if (bms_overlap(ec->ec_relids, rel->relids) && (ec->ec_has_const || bms_membership(ec->ec_relids) == BMS_MULTIPLE))
			foreach_node(EquivalenceMember, em, ec->ec_members)
				if (bms_overlap(em->em_relids, rel->relids))
					pull_varattnos((Node *) em->em_expr, rel->relid, &atts);
	for (int c = 0; c < k; c++)
		if (ix->indexkeys[c] > 0 && !bms_is_member(ix->indexkeys[c] - FirstLowInvalidHeapAttributeNumber, atts))
		{
			bms_free(atts);
			return false;
		}
	bms_free(atts);
	return true;
}

bool
sift_agg_join_rel_index_key(PlannerInfo *root, RelOptInfo *rel, Node *e)
{
	bool		key = false;

	if (rel->indexlist != NIL && rel->reloptkind == RELOPT_OTHER_MEMBER_REL)
		e = adjust_appendrel_attrs_multilevel(root, e, rel, rel->top_parent);
	foreach_node(IndexOptInfo, ix, rel->indexlist)
	{
		if (sift_store_ops_may_own(ix->relam, false))
			continue;
		for (int k = 0; !key && k < ix->nkeycolumns; k++)
			key = match_index_to_operand(e, k, ix) && btree_leading_bound(root, rel, ix, k);
	}
	return key;
}
