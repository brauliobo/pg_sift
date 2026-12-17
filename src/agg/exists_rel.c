/*
 * agg/exists_rel.c - plain RTE_RELATION LEFT JOIN dimension builder for EXISTS subplans (agg/exists_plan.c).
 */
#include "postgres.h"

#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "optimizer/restrictinfo.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"

#include "agg/agg.h"
#include "agg/exists_plan.h"
#include "agg/expr/pg.h"
#include "agg/plan/ast.h"
#include "agg/plan/join.h"
#include "agg/refuse.h"
#include "agg/safety.h"

typedef struct RemapSingleCx
{
	Index		from;
	bool		ok;
} RemapSingleCx;

static Node *
remap_single_var_mutator(Node *n, RemapSingleCx *cx)
{
	if (n == NULL || !cx->ok)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		if (v->varlevelsup != 0 || v->varno != cx->from || v->varattno <= 0)
			return (cx->ok = false), NULL;
		v->varno = v->varnosyn = 1;
		v->varnullingrels = NULL;
		return (Node *) v;
	}
	if (IsA(n, Param))
	{
		if (((const Param *) n)->paramkind == PARAM_EXTERN)
			return copyObject(n);
		return (cx->ok = false), NULL;
	}
	if (IsA(n, SubPlan) || IsA(n, AlternativeSubPlan) || IsA(n, PlaceHolderVar))
		return (cx->ok = false), NULL;
	return expression_tree_mutator(n, remap_single_var_mutator, cx);
}

static bool
rel_key_side(PlannerInfo *root, Node *side, Relids srels, Index relid, const Var **kvar, const Node **kexpr)
{
	if (bms_membership(srels) != BMS_SINGLETON || bms_singleton_member(srels) != relid)
		return false;
	if (IsA(side, Var) && ((const Var *) side)->varno == relid &&
		((const Var *) side)->varlevelsup == 0 && ((const Var *) side)->varattno > 0)
	{
		*kvar = (const Var *) side;
		*kexpr = NULL;
		return true;
	}
	if (agg_node_may_raise(side) || contain_volatile_functions(side) ||
		!sift_agg_pgexpr_plan_ok(root, (const Expr *) side))
		return false;
	*kvar = makeVar(relid, InvalidAttrNumber, exprType(side), exprTypmod(side), exprCollation(side), 0);
	*kexpr = side;
	return true;
}

static bool
clause_has_later_dim(const SiftAggJoinShape *sh, const Node *clause, Index relid, int at)
{
	foreach_node(Var, v, pull_var_clause(unconstify(Node *, clause), PVC_RECURSE_PLACEHOLDERS))
	{
		const int	r = v->varno == relid ? at : sift_agg_join_role(sh, v);

		if (r == ROLE_NONE || r > at)
			return true;
	}
	return false;
}

static bool
add_rel_match_or_resid(const SiftAggJoinShape *sh, int at, Index relid, SiftAggJoinDim *jd, RestrictInfo *c, List **resid_out, bool is_left)
{
	if (agg_node_may_raise((Node *) c->clause) || contain_volatile_functions((Node *) c->clause))
		return false;
	if (!is_left && clause_has_later_dim(sh, (const Node *) c->clause, relid, at))
		return true;
	jd->on = lappend(jd->on, c);
	return true;
}

static bool
add_rel_equi_keys(PlannerInfo *root, SiftAggJoinShape *sh, int at, Index relid, Index sub_relid,
				  List *on_clauses, List **base_clauses, List **resid_out, bool is_left)
{
	SiftAggJoinDim *jd = &sh->dim[at];

	foreach_node(RestrictInfo, c, on_clauses)
	{
		const OpExpr *op;
		Node	   *a, *b, *probe;
		const Var  *kvar = NULL;
		const Node *kexpr = NULL;
		Oid			opno;
		int			role;
		Relids		c_rels = pull_varnos(root, (Node *) c->clause);
		Relids		a_rels, b_rels;

		if (bms_membership(c_rels) == BMS_SINGLETON && bms_singleton_member(c_rels) == relid &&
			!agg_node_may_raise((Node *) c->clause) && !contain_volatile_functions((Node *) c->clause))
		{
			/* Single-rel ON filter on the lookup table can be pushed into the lookup subquery. */
			Expr	   *remapped = copyObject(c->clause);
			List	   *vars = pull_var_clause((Node *) remapped, PVC_RECURSE_PLACEHOLDERS);

			foreach_node(Var, v, vars)
				v->varno = v->varnosyn = sub_relid;
			*base_clauses = lappend(*base_clauses, make_simple_restrictinfo(root, remapped));
			bms_free(c_rels);
			continue;
		}
		bms_free(c_rels);
		if (!IsA(c->clause, OpExpr))
		{
			if (add_rel_match_or_resid(sh, at, relid, jd, c, resid_out, is_left))
				continue;
			return false;
		}
		op = (const OpExpr *) c->clause;
		if (list_length(op->args) != 2 || op->opno >= FirstNormalObjectId || op->opretset ||
			!agg_coll_det(op->inputcollid) || !op_hashjoinable(op->opno, exprType(linitial(op->args))))
		{
			if (add_rel_match_or_resid(sh, at, relid, jd, c, resid_out, is_left))
				continue;
			return false;
		}
		a = linitial(op->args);
		b = lsecond(op->args);
		a_rels = pull_varnos(root, a);
		b_rels = pull_varnos(root, b);
		if (rel_key_side(root, a, a_rels, relid, &kvar, &kexpr))
		{
			probe = b;
			opno = op->opno;
		}
		else if (rel_key_side(root, b, b_rels, relid, &kvar, &kexpr))
		{
			probe = a;
			opno = get_commutator(op->opno);
		}
		else
		{
			bms_free(a_rels);
			bms_free(b_rels);
			if (add_rel_match_or_resid(sh, at, relid, jd, c, resid_out, is_left))
				continue;
			return false;
		}
		bms_free(a_rels);
		bms_free(b_rels);
		role = sift_agg_join_expr_role(sh, probe);
		if (!OidIsValid(opno) || role == ROLE_NONE || role >= at ||
			(!IsA(probe, Var) && !sift_agg_pgexpr_plan_ok(root, (const Expr *) probe)) ||
			!sift_agg_join_add_key_expr_mode(jd, probe, kvar, kexpr, opno, op->inputcollid, false))
		{
			if (add_rel_match_or_resid(sh, at, relid, jd, c, resid_out, is_left))
				continue;
			return false;
		}
	}
	return jd->nkeys > 0;
}

static Query *
build_rel_dim_query(const PlannerInfo *sub_home, const RelOptInfo *rel, const RangeTblEntry *rte, List *base_clauses)
{
	RangeTblEntry *qrte;
	Relation	tbl;
	TupleDesc	td;
	List	   *tlist = NIL, *qlist = NIL, *perms = NIL;
	Node	   *quals = NULL;

	for (int ci = 0; ci < list_length(base_clauses); ci++)
	{
		RestrictInfo *ri = list_nth_node(RestrictInfo, base_clauses, ci);
		RemapSingleCx cx = {.from = rel->relid, .ok = true};
		Node	   *q = remap_single_var_mutator((Node *) ri->clause, &cx);

		if (!cx.ok || q == NULL)
			return NULL;
		qlist = lappend(qlist, q);
	}
	if (qlist != NIL)
		quals = (Node *) make_ands_explicit(qlist);
	tbl = table_open(rte->relid, AccessShareLock);
	td = RelationGetDescr(tbl);
	for (int att = 1; att <= td->natts; att++)
	{
		Form_pg_attribute a = TupleDescAttr(td, att - 1);
		Expr	   *e = a->attisdropped ? (Expr *) makeNullConst(INT4OID, -1, InvalidOid) :
			(Expr *) makeVar(1, att, a->atttypid, a->atttypmod, a->attcollation, 0);

		tlist = lappend(tlist, makeTargetEntry(e, att, a->attisdropped ? NULL : pstrdup(NameStr(a->attname)), false));
	}
	table_close(tbl, NoLock);
	qrte = copyObject(unconstify(RangeTblEntry *, rte));
	qrte->inFromCl = true;
	qrte->perminfoindex = rte->perminfoindex > 0 ? 1 : 0;
	if (rte->perminfoindex > 0)
		perms = list_make1(copyObject(list_nth(sub_home->parse->rteperminfos, rte->perminfoindex - 1)));
	return sift_agg_single_rel_query(qrte, perms, quals, tlist);
}

bool
sift_agg_exists_plain_rel_dim(PlannerInfo *root, PlannerInfo *sub_home, RelOptInfo *rel, Index relid,
							  List *on_clauses, List *base_clauses, List **resid_out, SiftAggJoinShape *sh, int at, bool is_left, int ndims)
{
	SiftAggJoinDim *jd = &sh->dim[at];
	const RangeTblEntry *rte = planner_rt_fetch(rel->relid, sub_home);
	RangeTblEntry *rrte;
	Query	   *dq;
	PlannerInfo *sub;
	RelOptInfo *final, *dim;
	PathTarget *target;
	Path	   *subpath;
	SubqueryScanPath *sp;

	if (rte->rtekind != RTE_RELATION || rte->inh || rte->securityQuals != NIL ||
		rte->tablesample != NULL || contain_volatile_functions((Node *) base_clauses) ||
		!add_rel_equi_keys(root, sh, at, relid, rel->relid, on_clauses, &base_clauses, resid_out, is_left))
		return false;
	if ((dq = build_rel_dim_query(sub_home, rel, rte, base_clauses)) == NULL)
		return false;
	sub = sift_subquery_planner(root->glob, dq, root, rte->eref->aliasname);
	if (sub == NULL)
	{
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_CHILD_UNAVAIL, "plain relation lookup child has no plan");
		return false;
	}
	if (agg_planned_query_may_raise(sub))
	{
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JSON_ORDER, SAGG_RCAT_EVAL_ORDER, "plain relation lookup subquery may raise");
		return false;
	}
	final = fetch_upper_rel(sub, UPPERREL_FINAL, NULL);
	set_cheapest(final);
	if ((subpath = final->cheapest_total_path) == NULL)
	{
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_CHILD_UNAVAIL, "plain relation lookup child has no path");
		return false;
	}
	dim = makeNode(RelOptInfo);
	*dim = *rel;
	dim->relid = relid;
	dim->relids = bms_make_singleton(relid);
	dim->rtekind = RTE_SUBQUERY;
	dim->subroot = sub;
	dim->baserestrictinfo = NIL;
	dim->joininfo = NIL;
	target = create_empty_pathtarget();
	foreach_ptr(Node, n, rel->reltarget->exprs)
	{
		Var		   *col;

		if (!IsA(n, Var) || ((const Var *) n)->varattno <= 0)
			return false;
		col = copyObject((Var *) n);
		col->varno = col->varnosyn = relid;
		col->varnullingrels = NULL;
		add_new_column_to_pathtarget(target, (Expr *) col);
	}
	for (int k = 0; k < jd->nkeys; k++)
	{
		if (jd->kexpr[k] == NULL)
			add_new_column_to_pathtarget(target, (Expr *) copyObject(jd->key[k]));
		else
			foreach_node(Var, v, pull_var_clause(unconstify(Node *, jd->kexpr[k]), PVC_RECURSE_PLACEHOLDERS))
				if (v->varno == relid && v->varattno > 0)
					add_new_column_to_pathtarget(target, (Expr *) copyObject(v));
	}
	foreach_node(RestrictInfo, ri, jd->on)
		foreach_node(Var, v, pull_var_clause((Node *) ri->clause, PVC_RECURSE_PLACEHOLDERS))
			if (v->varno == relid && v->varattno > 0)
				add_new_column_to_pathtarget(target, (Expr *) copyObject(v));
	set_pathtarget_cost_width(root, target);
	dim->reltarget = target;
	sp = makeNode(SubqueryScanPath);
	sp->path.pathtype = T_SubqueryScan;
	sp->path.parent = dim;
	sp->path.pathtarget = target;
	sp->path.parallel_safe = subpath->parallel_safe;
	sp->subpath = subpath;
	sp->path.rows = subpath->rows;
	sp->path.startup_cost = subpath->startup_cost;
	sp->path.total_cost = subpath->total_cost + cpu_tuple_cost * subpath->rows;
	dim->rows = subpath->rows;
	dim->pathlist = list_make1(sp);
	dim->cheapest_startup_path = dim->cheapest_total_path = (Path *) sp;
	dim->cheapest_parameterized_paths = list_make1(sp);
	rrte = planner_rt_fetch(relid, root);
	rrte->rtekind = RTE_SUBQUERY;
	rrte->relid = InvalidOid;
	rrte->perminfoindex = 0;
	rrte->subquery = NULL;
	jd->rel = dim;
	jd->lateral = false;
	if (!sift_agg_dim_rel_ok(root, dim, ndims))
	{
		sift_agg_arm_refused_cat(SIFT_AGG_ARM_SINGLE, AGG_REFUSE_JOIN, SAGG_RCAT_BUDGET, "plain relation lookup dimension exceeds memory budget");
		return false;
	}
	return true;
}
