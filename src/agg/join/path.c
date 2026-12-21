/*
 * agg/join/path.c - planning for Sift Hash Join
 * (INNER, LEFT, RIGHT, FULL, SEMI, ANTI; multi-column and expression keys; optional residual
 * ON clauses; automatic radix-partitioned Grace spill; composable SiftBatch producer & consumer;
 * DSM-coordinated Parallel Custom Scan).
 */
/* check-memory: allow-allocs allocations scale with columns and SIFT_VEC_LEN, not table rows */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/transam.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"

#include "agg/agg.h"
#include "agg/budget.h"
#include "agg/cscan.h"
#include "core/dispatch.h"
#include "core/catalog.h"
#include "agg/batch.h"
#include "agg/datum.h"
#include "agg/distinct/pg.h"
#include "agg/join/batch_agg.h"
#include "agg/join/batch_pipe.h"
#include "agg/join/grace.h"
#include "agg/join/pairs.h"
#include "agg/spill.h"
#include "agg/join/join.h"
#include "agg/join/par.h"
#include "agg/plan/int.h"
#include "agg/plan/shape.h"
#include "agg/plan_id.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/settings.h"
#include "agg/vexpr.h"
#include "core/memtrack.h"


/* ---- planner ---- */

static SiftShapeJoinType
shape_type(JoinType t)
{
	switch (t)
	{
		case JOIN_INNER:
			return SSJ_INNER;
		case JOIN_LEFT:
			return SSJ_LEFT;
		case JOIN_RIGHT:
			return SSJ_RIGHT;
		case JOIN_SEMI:
			return SSJ_SEMI;
		case JOIN_ANTI:
			return SSJ_ANTI;
		case JOIN_FULL:
			return SSJ_FULL;
		default:
			return SSJ_OTHER;
	}
}

static Oid
key_family(Oid t)
{
	switch (t)
	{
		case INT2OID:
		case INT4OID:
			return INT8OID;
		case FLOAT4OID:
			return FLOAT8OID;
		case VARCHAROID:
			return TEXTOID;
		default:
			return t;
	}
}

static bool
key_pair_ok(Oid l, Oid r, Oid collation)
{
	return sift_distinct_type_ok(l) && sift_distinct_type_ok(r) && key_family(l) == key_family(r) && sift_distinct_collation_ok(collation);
}

static bool
key_expr_ok(Node *n)
{
	return !contain_volatile_functions(n) && !checkExprHasSubLink(n);
}

/* Classify join restrictlist into hashable equi-keys, residual ON quals, and outer-join post-filter WHERE quals */
static void
classify(const RelOptInfo *joinrel, const RelOptInfo *outerrel, const RelOptInfo *innerrel, JoinType jointype,
		 const List *restrictlist, SiftJoinShape *shape, List **okeys, List **ikeys, List **resid, List **post)
{
	foreach_node(RestrictInfo, ri, (List *) restrictlist)
	{
		const OpExpr *op = (const OpExpr *) ri->clause;
		Node	   *l,
				   *r;

		/* Pushed-down clauses on outer/anti joins filter after matching & null-extension, never inside ON */
		if (IS_OUTER_JOIN(jointype) && RINFO_IS_PUSHED_DOWN(ri, joinrel->relids))
		{
			shape->nother++;
			*post = lappend(*post, ri->clause);
			continue;
		}
		if (!IsA(ri->clause, OpExpr) || list_length(op->args) != 2 || !OidIsValid(ri->hashjoinoperator) ||
			op->opno >= FirstNormalObjectId || ri->hashjoinoperator >= FirstNormalObjectId ||
			bms_is_empty(ri->left_relids) || bms_is_empty(ri->right_relids))
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		l = linitial(op->args);
		r = lsecond(op->args);
		if (bms_is_subset(ri->left_relids, innerrel->relids) && bms_is_subset(ri->right_relids, outerrel->relids))
		{
			Node	   *t = l;

			l = r;
			r = t;
		}
		else if (!bms_is_subset(ri->left_relids, outerrel->relids) || !bms_is_subset(ri->right_relids, innerrel->relids))
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		if (!key_expr_ok(l) || !key_expr_ok(r) || !key_pair_ok(exprType(l), exprType(r), op->inputcollid))
		{
			shape->nother++;
			*resid = lappend(*resid, ri->clause);
			continue;
		}
		*okeys = lappend(*okeys, l);
		*ikeys = lappend(*ikeys, r);
		shape->nequi++;
	}
}

static bool
resolvable(const RelOptInfo *joinrel, const Path *op, const Path *ip, SiftJoinType type,
		   const List *okeys, const List *ikeys, const List *resid, const List *post)
{
	const bool	allow_inner = type != SGJ_SEMI && type != SGJ_ANTI;

	if (list_length(op->pathtarget->exprs) > SIFT_PIPE_MAX_COLS ||
		list_length(ip->pathtarget->exprs) > SIFT_PIPE_MAX_COLS ||
		list_length(joinrel->reltarget->exprs) > SIFT_PIPE_MAX_COLS)
		return false;
	foreach_ptr(Expr, e, joinrel->reltarget->exprs)
	{
		const Var  *v = (const Var *) e;

		if (!IsA(e, Var) || v->varlevelsup != 0)
			return false;
		if (!sift_agg_target_has(op->pathtarget, v) && (!allow_inner || !sift_agg_target_has(ip->pathtarget, v)))
			return false;
	}
	foreach_ptr(Node, k, okeys)
		if (!sift_agg_join_expr_in_targets(k, op->pathtarget, NULL, false))
			return false;
	foreach_ptr(Node, k, ikeys)
		if (!sift_agg_join_expr_in_targets(k, ip->pathtarget, NULL, false))
			return false;
	foreach_ptr(Node, q, resid)
		if (!sift_agg_join_expr_in_targets(q, op->pathtarget, ip->pathtarget, true))
			return false;
	foreach_ptr(Node, q, post)
		if (!sift_agg_join_expr_in_targets(q, op->pathtarget, ip->pathtarget, allow_inner))
			return false;
	return true;
}

typedef struct JoinRemap
{
	const List *otlist;
	const List *itlist;
	bool		only_inner;
} JoinRemap;

static Node *
remap_join_vars(Node *n, JoinRemap *rm)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		int			r;

		if (!rm->only_inner && rm->otlist != NULL && (r = sift_agg_child_resno(rm->otlist, v)) > 0)
			return (Node *) makeVar(OUTER_VAR, r, v->vartype, v->vartypmod, v->varcollid, 0);
		if (rm->itlist != NULL && (r = sift_agg_child_resno(rm->itlist, v)) > 0)
			return (Node *) makeVar(INNER_VAR, r, v->vartype, v->vartypmod, v->varcollid, 0);
	}
	return expression_tree_mutator(n, remap_join_vars, rm);
}

static Plan *join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans);

const CustomPathMethods sift_agg_join_path_methods = {"Sift Hash Join", join_plan_path, NULL};

static bool
gathers_sift_groups(const Path *path)
{
	const Path *worker = NULL;

	if (IsA(path, SubqueryScanPath))
		path = ((const SubqueryScanPath *) path)->subpath;
	while (IsA(path, ProjectionPath))
		path = ((const ProjectionPath *) path)->subpath;
	if (IsA(path, GatherPath))
		worker = ((const GatherPath *) path)->subpath;
	else if (IsA(path, GatherMergePath))
		worker = ((const GatherMergePath *) path)->subpath;
	return worker != NULL && IsA(worker, CustomPath) && ((const CustomPath *) worker)->methods == &sift_agg_group_path_methods;
}

/* An independent aggregate has the same groups on every probe. Buffer them even when a one-row estimate makes a worker restart look free. */
void
sift_agg_materialize_inner(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	List	   *materialized = NIL;
	ListCell   *lc;
	bool		has_gather = false;

	if (!sift_nestloop_materialize_allowed(extra) || joinrel->pathlist == NIL)
		return;
	foreach_ptr(Path, ip, innerrel->pathlist)
		if (ip->param_info == NULL && gathers_sift_groups(ip))
		{
			has_gather = true;
			break;
		}
	if (!has_gather)
		return;
	foreach(lc, joinrel->pathlist)
	{
		Path	   *path = lfirst(lc);
		NestPath   *nest;
		Path	   *outer, *inner;
		JoinCostWorkspace cost;

		if (!IsA(path, NestPath))
			continue;
		nest = castNode(NestPath, path);
		outer = nest->jpath.outerjoinpath;
		inner = nest->jpath.innerjoinpath;
		if (nest->jpath.jointype != jointype || nest->jpath.inner_unique != extra->inner_unique ||
			outer->parent != outerrel || inner->parent != innerrel || inner->param_info != NULL || !gathers_sift_groups(inner))
			continue;
		nest = memcpy(palloc(sizeof(*nest)), nest, sizeof(*nest));
		inner = &sift_create_material_path(innerrel, inner)->path;
		nest->jpath.innerjoinpath = inner;
		sift_initial_cost_materialized_nestloop(root, &cost, jointype, outer, inner, extra);
		final_cost_nestloop(root, nest, &cost, extra);
		materialized = lappend(materialized, nest);
		joinrel->pathlist = foreach_delete_current(joinrel->pathlist, lc);
	}
	foreach_ptr(Path, path, materialized)
		add_path(joinrel, path);
	list_free(materialized);
}

static bool
direct_vec_child(const Path *p)
{
	while (p != NULL && IsA(p, ProjectionPath))
		p = ((const ProjectionPath *) p)->subpath;
	if (p != NULL && IsA(p, GatherPath))
		p = ((const GatherPath *) p)->subpath;
	return p != NULL && IsA(p, CustomPath) && sift_is_agg_path((const CustomPath *) p);
}

static CustomPath *
make_join_path(PlannerInfo *root, RelOptInfo *joinrel, const Path *op, const Path *ip, SiftJoinType type,
			   JoinType jointype, List *restrictlist, const SiftJoinShape *shape, List *okeys, List *ikeys, List *resid, List *post,
			   double build_bytes, double rows, bool parallel_aware, int parallel_workers)
{
	const double spilled = build_bytes > shape->hash_mem_bytes / 2
		? 1.0 - 1.0 / sift_spill_nparts(build_bytes, shape->hash_mem_bytes / 2) : 0.0;
	const double spill_build = seq_page_cost * spilled * (build_bytes / BLCKSZ);
	const double spill_probe = seq_page_cost * spilled * ((double) sift_shape_build_bytes(op->rows, op->pathtarget->width) / BLCKSZ);
	const bool	vec_child = direct_vec_child(op) || direct_vec_child(ip);
	const double cpu_f = (vec_child || spilled > 0.0) ? 0.65 : 2.5;
	const bool	dis_hj = !enable_hashjoin && (enable_mergejoin || enable_nestloop);
	const double dis = dis_hj ? disable_cost : 0.0;
	const double startup = dis + op->startup_cost + ip->total_cost +
		(cpu_tuple_cost * cpu_f + cpu_operator_cost * shape->nequi) * ip->rows + spill_build;
	CustomPath *cp = makeNode(CustomPath);

	cp->path.pathtype = T_CustomScan;
	cp->path.parent = joinrel;
	cp->path.pathtarget = joinrel->reltarget;
#if PG_VERSION_NUM >= 180000
	cp->path.disabled_nodes = op->disabled_nodes + ip->disabled_nodes + (dis_hj ? 1 : 0);
#endif
	cp->path.rows = clamp_row_est(rows);
	cp->path.startup_cost = startup;
	cp->path.total_cost = startup + (op->total_cost - op->startup_cost) +
		(cpu_tuple_cost * cpu_f + cpu_operator_cost * shape->nequi) * op->rows +
		cpu_tuple_cost * cpu_f * rows + spill_build + 2.0 * spill_probe;
	cp->path.parallel_aware = parallel_aware;
	cp->path.parallel_safe = joinrel->consider_parallel && op->parallel_safe && ip->parallel_safe;
	cp->path.parallel_workers = parallel_workers;
	cp->custom_paths = list_make2((Path *) op, (Path *) ip);
	cp->custom_private = lappend(lappend(list_make5(list_make3_int((int) type, (int) (uint32) (uint64) build_bytes,
																   (int) (uint32) ((uint64) build_bytes >> 32)),
													okeys, ikeys, resid, post),
										 makeInteger((int) jointype)),
								 restrictlist);
	cp->methods = &sift_agg_join_path_methods;
	return cp;
}

bool
sift_agg_join_path_info(const CustomPath *cp, JoinType *jointype, List **restrictlist)
{
	if (cp->methods != &sift_agg_join_path_methods || list_length(cp->custom_private) < 7 || cp->custom_paths == NIL)
		return false;
	*jointype = (JoinType) intVal(list_nth(cp->custom_private, 5));
	*restrictlist = (List *) list_nth(cp->custom_private, 6);
	return true;
}

void
sift_agg_join_paths(PlannerInfo *root, RelOptInfo *joinrel, RelOptInfo *outerrel, RelOptInfo *innerrel, JoinType jointype, JoinPathExtraData *extra)
{
	SiftJoinShape shape = {.type = shape_type(jointype),.hash_mem_bytes = sift_hash_budget()};
	List	   *okeys = NIL,
			   *ikeys = NIL,
			   *resid = NIL,
			   *post = NIL;
	const Path *op = outerrel->cheapest_total_path;
	const Path *ip = innerrel->cheapest_total_path;
	SiftJoinType type;
	double		build_bytes;

	SIFT_PLAN_COUNT(joins);
	if (shape.type == SSJ_OTHER || (extra->restrictlist == NIL && jointype != JOIN_FULL) ||
		(!sift_enable_agg || sift_planning_without_sift_agg) || root->parse->commandType != CMD_SELECT || root->rowMarks != NIL ||
		outerrel->lateral_relids != NULL || innerrel->lateral_relids != NULL ||
		op == NULL || ip == NULL || op->param_info != NULL || ip->param_info != NULL ||
		agg_query_has_rls(root) || root->qual_security_level > 0)
		return;
	if (!sift_agg_rels_have_index(root, joinrel->relids) &&
		!sift_agg_path_has_sift(root, op) && !sift_agg_path_has_sift(root, ip))
		return;
	shape.build_rows = ip->rows;
	shape.build_width = ip->pathtarget->width;
	classify(joinrel, outerrel, innerrel, jointype, extra->restrictlist, &shape, &okeys, &ikeys, &resid, &post);
	if (sift_shape_join(&shape, &type) != SSV_OK ||
		sift_agg_relids_have_volatile_rte(root, joinrel->relids) ||
		sift_agg_relids_have_volatile_quals(root, joinrel->relids) ||
		sift_agg_join_search_paths_raise(root, joinrel->relids, op, ip, extra->restrictlist))
		return;

	build_bytes = (double) sift_shape_build_bytes(ip->rows, ip->pathtarget->width);
	if (resolvable(joinrel, op, ip, type, okeys, ikeys, resid, post))
	{
		CustomPath *cp = make_join_path(root, joinrel, op, ip, type, jointype, extra->restrictlist, &shape, okeys, ikeys, resid, post,
										build_bytes, joinrel->rows, false, 0);

		sift_agg_force_price(&cp->path);
		add_path(joinrel, &cp->path);
	}

	/* Parallel-aware partial path when outer side has partial paths and join needs no cross-worker build unmatched sync */
	if (joinrel->consider_parallel && outerrel->partial_pathlist != NIL &&
		(type == SGJ_INNER || type == SGJ_LEFT || type == SGJ_SEMI || type == SGJ_ANTI))
	{
		const Path *pop = linitial(outerrel->partial_pathlist);
		const Path *pip = ip->parallel_safe ? ip : get_cheapest_parallel_safe_total_inner(innerrel->pathlist);

		if (pop != NULL && pip != NULL && !pip->parallel_aware && pop->param_info == NULL && pip->param_info == NULL &&
			pop->parallel_workers > 0 && resolvable(joinrel, pop, pip, type, okeys, ikeys, resid, post))
		{
			const double prows = joinrel->rows / Max(op->rows / Max(pop->rows, 1.0), 1.0);
			CustomPath *pcp = make_join_path(root, joinrel, pop, pip, type, jointype, extra->restrictlist, &shape, copyObject(okeys), copyObject(ikeys),
											 copyObject(resid), copyObject(post), build_bytes, prows, true, pop->parallel_workers);

			sift_agg_force_price(&pcp->path);
			add_partial_path(joinrel, &pcp->path);
		}
	}
}

static Plan *
join_plan_path(PlannerInfo *root, RelOptInfo *rel, CustomPath *best, List *tlist, List *clauses, List *custom_plans)
{
	CustomScan *cs = makeNode(CustomScan);
	const List *priv = best->custom_private;
	const Plan *op = linitial(custom_plans);
	const Plan *ip = lsecond(custom_plans);
	const List *head = linitial(priv);
	const List *okeys = lsecond(priv);
	const List *ikeys = lthird(priv);
	const List *resid_in = lfourth(priv);
	const List *post_in = list_nth(priv, 4);
	List	   *ints = list_make4_int(linitial_int(head), lsecond_int(head), lthird_int(head), list_length(okeys));
	List	   *oexprs = NIL;
	List	   *iexprs = NIL;
	List	   *resid_out = NIL;
	List	   *post_out = NIL;
	ListCell   *ol,
			   *il;

	forboth(ol, okeys, il, ikeys)
	{
		Node	   *ok = lfirst(ol);
		Node	   *ik = lfirst(il);
		const int	ores = IsA(ok, Var) ? sift_agg_child_resno(op->targetlist, (const Var *) ok) : 0;
		const int	ires = IsA(ik, Var) ? sift_agg_child_resno(ip->targetlist, (const Var *) ik) : 0;
		JoinRemap	orm = {.otlist = op->targetlist, .itlist = NULL, .only_inner = false};
		JoinRemap	irm = {.otlist = NULL, .itlist = ip->targetlist, .only_inner = true};

		ints = list_concat(ints, list_make4_int(ores, ires, (int) exprType(ok), (int) exprType(ik)));
		oexprs = lappend(oexprs, ores == 0 ? remap_join_vars(copyObject(ok), &orm) : NULL);
		iexprs = lappend(iexprs, ires == 0 ? remap_join_vars(copyObject(ik), &irm) : NULL);
	}
	ints = lappend_int(ints, list_length(tlist));
	foreach_node(TargetEntry, te, tlist)
	{
		const Var  *v = (const Var *) te->expr;
		const int	o = sift_agg_child_resno(op->targetlist, v);

		ints = list_concat(ints, o > 0 ? list_make2_int(0, o) : list_make2_int(1, sift_agg_child_resno(ip->targetlist, v)));
	}
	if (resid_in != NIL || post_in != NIL)
	{
		JoinRemap	rm = {.otlist = op->targetlist, .itlist = ip->targetlist, .only_inner = false};

		foreach_ptr(Node, q, resid_in)
			resid_out = lappend(resid_out, remap_join_vars(copyObject(q), &rm));
		foreach_ptr(Node, q, post_in)
			post_out = lappend(post_out, remap_join_vars(copyObject(q), &rm));
	}

	cs->scan.plan.targetlist = tlist;
	cs->scan.scanrelid = 0;
	cs->flags = best->flags;
	cs->custom_plans = custom_plans;
	cs->custom_scan_tlist = tlist;
	cs->custom_private = list_make5(ints, oexprs, iexprs, resid_out, post_out);
	cs->methods = &sift_agg_join_plan_methods;
	return &cs->scan.plan;
}

/* ---- executor ---- */
