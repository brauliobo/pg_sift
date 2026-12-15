/*
 * agg/two/spine.c - the input of the outer aggregate of a two-level aggregate (agg/two/two.h): the FROM item of the arms alone, or joined to outer dimension relations by inner joins,
 * arms-preserving LEFT JOINs, or a single preserved spine (a VALUES list, a series, a small table or a join of them) LEFT JOIN arms, on equalities (=, IS NOT DISTINCT FROM).
 */
/* check-memory: allow-allocs the lists follow the outer dimensions and equalities of one statement */
#include "postgres.h"

#include "access/nbtree.h"
#include "access/transam.h"
#include "catalog/pg_proc.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/budget.h"
#include "agg/join/join.h"
#include "agg/plan/join.h"
#include "agg/safety.h"
#include "agg/two/plan_int.h"
#include "core/compat.h"

int
sift_two_side(const TwoPlan *t, Node *e)
{
	int			side = -1;

	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
	{
		int			s = -2;

		if (v->varlevelsup == 0 && v->varattno > 0)
		{
			if (v->varno == t->srti)
				s = 0;
			else
				for (int d = 0; d < t->ndims; d++)
					if (bms_is_member(v->varno, t->dim[d].rels))
					{
						s = d + 1;
						break;
					}
		}
		if (s == -2 || (side >= 0 && s != side))
			return -1;
		side = s;
	}
	return side < 0 ? 0 : side;
}

/* 0 if all Vars belong to arms or dims < dim_idx; 1 if all belong to dim[dim_idx]; -1 if mixed or unknown */
static int
step_side(const TwoPlan *t, int dim_idx, Node *e)
{
	int			side = -1;

	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
	{
		int			s = -2;

		if (v->varlevelsup == 0 && v->varattno > 0)
		{
			if (bms_is_member(v->varno, t->dim[dim_idx].rels))
				s = 1;
			else if (v->varno == t->srti)
				s = 0;
			else
				for (int d = 0; d < dim_idx; d++)
					if (bms_is_member(v->varno, t->dim[d].rels))
					{
						s = 0;
						break;
					}
		}
		if (s == -2 || (side >= 0 && s != side))
			return -1;
		side = s;
	}
	return side < 0 ? 0 : side;
}

static bool
in_step_rels(const TwoPlan *t, int dim_idx, Node *e)
{
	if (sift_two_has_phv(e, NULL))
		return false;
	foreach_node(Var, v, pull_var_clause(e, PVC_RECURSE_AGGREGATES | PVC_RECURSE_WINDOWFUNCS | PVC_RECURSE_PLACEHOLDERS))
		if (v->varlevelsup != 0 || v->varattno <= 0 ||
			(v->varno != t->srti && sift_two_side(t, (Node *) v) - 1 > dim_idx) ||
			sift_two_side(t, (Node *) v) < 0)
			return false;
	return !contain_agg_clause(e) && !contain_subplans(e) && !agg_node_has_exec_param(e) &&
		!contain_volatile_functions(e) && !contain_window_function(e);
}

/* a sub-select the outer statement reads alone: the FROM item of arms */
static bool
arms_rel(PlannerInfo *root, RelOptInfo *rel)
{
	return rel->reloptkind == RELOPT_BASEREL && planner_rt_fetch(rel->relid, root)->rtekind == RTE_SUBQUERY && rel->lateral_relids == NULL && !IS_DUMMY_REL(rel);
}

/* an equality of the join at step dim_idx: `cell_or_earlier = dim` or `IS NOT DISTINCT FROM` of an operator that hashes, no volatile function */
static bool
dim_pair(TwoPlan *t, int dim_idx, const RestrictInfo *ri)
{
	Node	   *c = (Node *) ri->clause;
	bool		null_safe = is_notclause(c) && IsA(get_notclausearg((Expr *) c), DistinctExpr);
	const OpExpr *op = null_safe ? (const OpExpr *) get_notclausearg((Expr *) c) : IsA(c, OpExpr) ? (const OpExpr *) c : NULL;
	Node	   *l,
			   *r;
	int			ls,
				rs;
	TwoDim	   *d = &t->dim[dim_idx];

	if (op == NULL || list_length(op->args) != 2 || !agg_node_alone(c) ||
		!op_hashjoinable(op->opno, exprType(linitial(op->args))))
		return false;
	l = sift_two_phvs(linitial(op->args), t);
	r = sift_two_phvs(lsecond(op->args), t);
	if (sift_two_has_phv(l, NULL) || sift_two_has_phv(r, NULL))
		return false;
	ls = step_side(t, dim_idx, l);
	rs = step_side(t, dim_idx, r);
	if (ls < 0 || rs < 0 || ls == rs || pull_var_clause(l, PVC_RECURSE_PLACEHOLDERS) == NIL || pull_var_clause(r, PVC_RECURSE_PLACEHOLDERS) == NIL)
		return false;
	d->cell_keys = lappend(d->cell_keys, ls == 0 ? l : r);
	d->spine_keys = lappend(d->spine_keys, ls == 0 ? r : l);
	d->ops = lappend_oid(d->ops, ls == 0 ? op->opno : get_commutator(op->opno));
	d->colls = lappend_oid(d->colls, op->inputcollid);
	d->null_safe = lappend_int(d->null_safe, null_safe);
	return OidIsValid(llast_oid(d->ops));
}

typedef struct JoinStep
{
	List	   *restrictlist;
	RelOptInfo *dim;
	TwoDimKind	kind;
} JoinStep;

static const Path *
strip_proj(const Path *p)
{
	while (IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	return p;
}

static bool
is_unique_dim(const Path *p)
{
	while (p != NULL)
	{
		if (IsA(p, UniquePath))
			return true;
		if (IsA(p, ProjectionPath))
			p = ((const ProjectionPath *) p)->subpath;
		else if (IsA(p, MaterialPath))
			p = ((const MaterialPath *) p)->subpath;
		else if (IsA(p, SortPath))
			p = ((const SortPath *) p)->subpath;
		else
			break;
	}
	return false;
}

static bool
decompose_join(const TwoPlan *t, const Path *p, List **steps)
{
	const Path *outer, *inner;
	List	   *restrictlist;
	JoinType	jointype;
	bool		in_outer,
				in_inner;
	const Path *arms_child,
			   *dim_child;
	TwoDimKind	kind;
	JoinStep   *step;

	check_stack_depth();
	p = strip_proj(p);
	if (p->parent == t->rel)
		return true;
	if (IsA(p, CustomPath))
	{
		const CustomPath *cp = (const CustomPath *) p;

		if (!sift_agg_join_path_info(cp, &jointype, &restrictlist))
			return false;
		outer = linitial(cp->custom_paths);
		inner = lsecond(cp->custom_paths);
	}
	else if (IsA(p, NestPath) || IsA(p, MergePath) || IsA(p, HashPath))
	{
		const JoinPath *jp = (const JoinPath *) p;

		jointype = jp->jointype;
		restrictlist = jp->joinrestrictinfo;
		outer = jp->outerjoinpath;
		inner = jp->innerjoinpath;
	}
	else
		return false;
	in_outer = bms_is_subset(t->rel->relids, outer->parent->relids);
	in_inner = bms_is_subset(t->rel->relids, inner->parent->relids);
	if (in_outer == in_inner)
		return false;
	arms_child = in_outer ? outer : inner;
	dim_child = in_outer ? inner : outer;
	if (jointype == JOIN_INNER)
		kind = is_unique_dim(dim_child) ? TWO_DIM_SEMI : TWO_DIM_INNER;
	else if ((jointype == JOIN_LEFT && in_outer) || (jointype == JOIN_RIGHT && in_inner))
		kind = TWO_DIM_LEFT;
	else if (strip_proj(arms_child)->parent == t->rel &&
			 ((jointype == JOIN_LEFT && in_inner) || (jointype == JOIN_RIGHT && in_outer)))
		kind = TWO_DIM_SPINE_LEFT;
	else if ((jointype == JOIN_SEMI && in_outer)
#if PG_VERSION_NUM >= 180000
			 || (jointype == JOIN_RIGHT_SEMI && in_inner)
#endif
		)
		kind = TWO_DIM_SEMI;
	else if ((jointype == JOIN_ANTI && in_outer) || (jointype == JOIN_RIGHT_ANTI && in_inner))
		kind = TWO_DIM_ANTI;
	else
		return false;
	step = palloc(sizeof(*step));
	*step = (JoinStep) {.restrictlist = restrictlist,.dim = dim_child->parent,.kind = kind};
	*steps = lcons(step, *steps);
	return decompose_join(t, arms_child, steps);
}

static bool
dim_join(TwoPlan *t, int dim_idx, const List *restrictlist)
{
	TwoDim	   *d = &t->dim[dim_idx];

	foreach_node(RestrictInfo, ri, (List *) restrictlist)
	{
		const bool	post = d->kind != TWO_DIM_INNER && d->kind != TWO_DIM_SEMI && ri->is_pushed_down;
		Node	   *e;

		if (!post && dim_pair(t, dim_idx, ri))
			continue;
		e = sift_two_phvs((Node *) ri->clause, t);
		if (!in_step_rels(t, dim_idx, e))
			return false;
		if (post)
			t->post_quals = lappend(t->post_quals, e);
		else
			d->match_quals = lappend(d->match_quals, e);
	}
	return d->cell_keys != NIL;
}

static bool
try_join_path(TwoPlan *t, const Path *p)
{
	List	   *steps = NIL;
	int			attrs = 0;
	double		total_bytes = 0;

	if (!decompose_join(t, p, &steps) || steps == NIL)
		return false;
	t->ndims = list_length(steps);
	t->dim = palloc0_array(TwoDim, t->ndims);
	t->post_quals = NIL;
	foreach_ptr(JoinStep, step, steps)
	{
		const int	d = foreach_current_index(step);
		TwoDim	   *dim = &t->dim[d];

		dim->rel = step->dim;
		dim->rels = sift_agg_plan_base_relids(t->root, dim->rel);
		dim->path = dim->rel->cheapest_total_path;
		dim->kind = step->kind;
		if (dim->path == NULL || dim->path->param_info != NULL || dim->rel->lateral_relids != NULL)
			return false;
		attrs += list_length(dim->path->pathtarget->exprs);
		total_bytes += dim->path->rows * (dim->path->pathtarget->width + 64);
		if (attrs > PG_INT16_MAX || total_bytes > (double) sift_hash_budget() || !dim_join(t, d, step->restrictlist))
			return false;
	}
	return true;
}

List *
sift_two_candidates(PlannerInfo *root, RelOptInfo *input)
{
	List	   *cands = NIL;
	Relids		base;
	int			i = -1;

	if (input->reloptkind == RELOPT_BASEREL)
		return arms_rel(root, input) ? list_make1(input) : NIL;
	if (input->reloptkind != RELOPT_JOINREL)
		return NIL;
	base = sift_agg_plan_base_relids(root, input);
	while ((i = bms_next_member(base, i)) >= 0)
	{
		RelOptInfo *rel = find_base_rel(root, i);
		const RangeTblEntry *rte = planner_rt_fetch(i, root);

		if (arms_rel(root, rel) &&
			(rte->inh || rte->subquery->hasAggs || rte->subquery->groupClause != NIL))
			cands = lappend(cands, rel);
	}
	return cands;
}

bool
sift_two_from(TwoPlan *t, RelOptInfo *cand)
{
	TwoPlan		best = {0};
	Cost		best_dim_cost = -1;

	t->rel = cand;
	t->srti = cand->relid;
	if (t->input->reloptkind == RELOPT_BASEREL)
		return true;
	foreach_ptr(Path, p, t->input->pathlist)
	{
		TwoPlan		trial = *t;

		if (try_join_path(&trial, p))
		{
			Cost		dcost = 0;

			for (int d = 0; d < trial.ndims; d++)
				dcost += trial.dim[d].path->total_cost;
			if (best_dim_cost < 0 || dcost < best_dim_cost)
			{
				best = trial;
				best_dim_cost = dcost;
			}
		}
	}
	if (best_dim_cost < 0)
		return false;
	*t = best;
	return true;
}

typedef struct DimSlotMap
{
	Relids		rels;
	List	   *tlist;
	int			offset;
} DimSlotMap;

typedef struct DimVarCtx
{
	int			ndims;
	const DimSlotMap *map;
	int			outer_dim;		/* index of dim mapped to OUTER_VAR, -1 = all dims using combined offsets */
	bool		earlier_inner;	/* when outer_dim >= 0, map dims < outer_dim to INNER_VAR with combined offsets */
} DimVarCtx;

static Node *
dim_vars_mutator(Node *n, DimVarCtx *ctx)
{
	const Var  *vn;

	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && (vn = (const Var *) n)->varlevelsup == 0 && vn->varattno > 0)
	{
		for (int d = 0; d < ctx->ndims; d++)
		{
			if (!bms_is_member(vn->varno, ctx->map[d].rels))
				continue;
			if (ctx->outer_dim >= 0 && d != ctx->outer_dim && !(ctx->earlier_inner && d < ctx->outer_dim))
				continue;
			foreach_node(TargetEntry, te, ctx->map[d].tlist)
			{
				const Node *e = (const Node *) te->expr;

				while (IsA(e, PlaceHolderVar))
					e = (const Node *) ((const PlaceHolderVar *) e)->phexpr;
				if (IsA(e, Var) && ((const Var *) e)->varno == vn->varno && ((const Var *) e)->varattno == vn->varattno)
				{
					Var		   *v = copyObject((Var *) vn);
					const bool	local = ctx->outer_dim >= 0 && d == ctx->outer_dim;

					v->varno = local ? OUTER_VAR : (ctx->outer_dim >= 0 ? INNER_VAR : OUTER_VAR);
					v->varattno = (local ? 0 : ctx->map[d].offset) + te->resno;
					v->varnullingrels = NULL;
					return (Node *) v;
				}
			}
		}
	}
	return expression_tree_mutator(n, dim_vars_mutator, ctx);
}

static Relids
intlist_to_relids(const List *il)
{
	Relids		r = NULL;

	foreach_int(i, il)
		r = bms_add_member(r, i);
	return r;
}

List *
sift_two_pack_dims(List *dims_raw, int narms, List *custom_plans, List **inputs)
{
	List	   *raw_list;
	Node	   *post;
	DimSlotMap *map;
	int			ndims,
				offset = 0;
	List	   *packed = NIL;
	DimVarCtx	all_ctx;

	if (dims_raw == NIL)
		return NIL;
	raw_list = linitial(dims_raw);
	post = lsecond(dims_raw);
	ndims = list_length(raw_list);
	map = palloc_array(DimSlotMap, ndims);
	for (int d = 0; d < ndims; d++)
	{
		List	   *entry = list_nth(raw_list, d);
		Plan	   *dp = (Plan *) list_nth(custom_plans, narms + d);

		map[d].rels = intlist_to_relids(lsecond(entry));
		map[d].tlist = dp->targetlist;
		map[d].offset = offset;
		offset += list_length(dp->targetlist);
	}
	all_ctx = (DimVarCtx) {.ndims = ndims,.map = map,.outer_dim = -1,.earlier_inner = false};
	*inputs = (List *) dim_vars_mutator((Node *) *inputs, &all_ctx);
	post = dim_vars_mutator(post, &all_ctx);
	for (int d = 0; d < ndims; d++)
	{
		List	   *entry = list_nth(raw_list, d);
		List	   *ops = list_nth(entry, 4);
		DimVarCtx	cell_ctx = {.ndims = ndims,.map = map,.outer_dim = -1,.earlier_inner = false};
		DimVarCtx	dim_ctx = {.ndims = ndims,.map = map,.outer_dim = d,.earlier_inner = false};
		DimVarCtx	match_ctx = {.ndims = ndims,.map = map,.outer_dim = d,.earlier_inner = true};

		packed = lappend(packed, list_make4(linitial(entry),
											dim_vars_mutator(lthird(entry), &cell_ctx),
											dim_vars_mutator(lfourth(entry), &dim_ctx),
											list_make4(linitial(ops), lsecond(ops), lthird(ops),
													   dim_vars_mutator(lfourth(ops), &match_ctx))));
	}
	return list_make2(packed, post);
}

static bool
op_parallel_safe(Oid op)
{
	const Oid	fn = get_opcode(op);

	return OidIsValid(fn) && func_parallel(fn) == PROPARALLEL_SAFE;
}

/* a sort operator of the groups and the btree support its sort calls: the comparison proc, and the sort support proc where the family has one */
static bool
sort_op_parallel_safe(Oid op)
{
	Oid			opfamily,
				opcintype,
				cmp,
				support;
	SiftCmpStrategy cmptype;

	if (!op_parallel_safe(op) || !get_ordering_op_properties(op, &opfamily, &opcintype, &cmptype))
		return false;
	cmp = get_opfamily_proc(opfamily, opcintype, opcintype, BTORDER_PROC);
	support = get_opfamily_proc(opfamily, opcintype, opcintype, BTSORTSUPPORT_PROC);
	return OidIsValid(cmp) && func_parallel(cmp) == PROPARALLEL_SAFE && (!OidIsValid(support) || func_parallel(support) == PROPARALLEL_SAFE);
}

/* the equalities of the dim joins and their hash functions, and the sort operators of the groups, which the node calls by Oid */
static bool
ops_parallel_safe(const TwoPlan *t)
{
	for (int d = 0; d < t->ndims; d++)
		foreach_oid(op, t->dim[d].ops)
		{
			Oid			lhs,
						rhs;

			if (!op_parallel_safe(op) || !get_op_hash_functions(op, &lhs, &rhs) || func_parallel(lhs) != PROPARALLEL_SAFE ||
				func_parallel(rhs) != PROPARALLEL_SAFE)
				return false;
		}
	if (t->sorted)
		foreach_ptr(List, s, t->sort)
			if (!sort_op_parallel_safe((Oid) lsecond_int(s)))
				return false;
	return true;
}

bool
sift_two_outer_parallel_safe(const TwoPlan *t, RelOptInfo *output_rel, List *having)
{
	PlannerInfo *root = t->root;

	if (!root->glob->parallelModeOK || !is_parallel_safe(root, (Node *) t->inputs) || !is_parallel_safe(root, (Node *) having) ||
		!is_parallel_safe(root, (Node *) output_rel->reltarget->exprs) || !is_parallel_safe(root, (Node *) t->post_quals) || !ops_parallel_safe(t))
		return false;
	for (int d = 0; d < t->ndims; d++)
		if (!is_parallel_safe(root, (Node *) list_make3(t->dim[d].cell_keys, t->dim[d].spine_keys, t->dim[d].match_quals)))
			return false;
	return true;
}
