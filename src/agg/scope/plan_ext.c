/*
 * agg/scope/plan_ext.c - extended JSONB/map measure matching for the scope aggregate planner:
 * accepts numeric/float8 casts over both SIFT_COLS_INT and SIFT_COLS_F8 leaves.
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/table.h"
#include "catalog/pg_constraint.h"
#include "catalog/pg_opfamily_d.h"
#include "catalog/pg_type_d.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "optimizer/tlist.h"
#include "parser/parsetree.h"
#include "rewrite/rewriteManip.h"
#include "utils/fmgroids.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/typcache.h"

#include "agg/cost/card.h"
#include "agg/safety.h"
#include "agg/scope/ext.h"
#include "col/api/rel.h"
#include "core/compat.h"

static bool
match_json_expr(const SiftAggRel *rel, const Expr *arg, SiftAggCol *measure, List **keys)
{
	*keys = NIL;
	if (sift_agg_json_read(rel, arg, measure) || sift_agg_json_map_member(rel, arg, measure, keys))
		return true;
	/* Retry numeric <-> float8 / int8 casts so numeric over F8 and float8 over INT map to their stored leaf */
	{
		const Node *bare = sift_agg_strip_relabel((Node *) arg);

		if (bare != NULL && IsA(bare, CoerceViaIO))
		{
			CoerceViaIO alt = *(const CoerceViaIO *) bare;

			if (alt.resulttype == NUMERICOID)
				alt.resulttype = FLOAT8OID;
			else if (alt.resulttype == FLOAT8OID)
				alt.resulttype = INT8OID;
			else
				return false;
			*keys = NIL;
			if (sift_agg_json_read(rel, (const Expr *) &alt, measure) ||
				sift_agg_json_map_member(rel, (const Expr *) &alt, measure, keys))
			{
				measure->typid = ((const CoerceViaIO *) bare)->resulttype;
				return true;
			}
		}
		else if (bare != NULL && IsA(bare, FuncExpr) && list_length(((const FuncExpr *) bare)->args) == 1)
		{
			FuncExpr	alt = *(const FuncExpr *) bare;

			if (alt.funcid == F_NUMERIC_JSONB)
			{
				alt.funcid = F_FLOAT8_JSONB;
				alt.funcresulttype = FLOAT8OID;
			}
			else if (alt.funcid == F_FLOAT8_JSONB)
			{
				alt.funcid = F_INT8_JSONB;
				alt.funcresulttype = INT8OID;
			}
			else
				return false;
			*keys = NIL;
			if (sift_agg_json_read(rel, (const Expr *) &alt, measure) ||
				sift_agg_json_map_member(rel, (const Expr *) &alt, measure, keys))
			{
				measure->typid = ((const FuncExpr *) bare)->funcresulttype;
				return true;
			}
		}
	}
	return false;
}

int
sift_agg_scope_measure_json(ScopePlan *p, const Expr *arg, bool *is_f8_leaf)
{
	SiftStoreSchema sch;
	SiftAggCol	measure;
	List	   *keys = NIL;
	SiftAggRel	rel = {.relid = p->fact->relid,.reloid = p->spec.relid,.index = p->index,.ops = p->ops,.numeric_paths = true};
	SiftColStore store;
	int			col,
				path;
	const char *key = NULL;

	if (is_f8_leaf != NULL)
		*is_f8_leaf = false;
	if (p->ops->jsonb == NULL || !p->ops->jsonb->exact_values)
		return -1;
	rel.int_casts = p->ops->jsonb->int_casts;
	if (p->index != NULL)
		rel.colrel = sift_col_rel(p->irel);
	else if (p->ops->schema(p->spec.relid, true, &sch))
		rel.table = &sch;
	else
		return -1;
	if (!match_json_expr(&rel, arg, &measure, &keys))
		return -1;
	store = sift_agg_rel_leaves(&rel)->cols[measure.jleaf - 1].store;
	if (measure.typid == FLOAT4OID)
	{
		if (store != SIFT_COLS_F4)
			return -1;
	}
	else if (measure.typid == NUMERICOID || measure.typid == FLOAT8OID)
	{
		if (store != SIFT_COLS_INT && store != SIFT_COLS_F8)
			return -1;
	}
	else if (store != SIFT_COLS_INT)
		return -1;
	if (is_f8_leaf != NULL)
		*is_f8_leaf = (store == SIFT_COLS_F8 || store == SIFT_COLS_F4);
	col = measure.attno;
	path = measure.jleaf;
	if (keys != NIL && sift_agg_rel_leaves(&rel)->cols[path - 1].parent >= 0)
		key = strVal(llast(keys));
	for (int m = 0; col > 0 && m < p->layout.nmeas; m++)
		if (p->layout.meas_col[m] == col && p->layout.meas_path[m] == path &&
			strcmp(p->layout.meas_key[m], key != NULL ? key : "") == 0)
		{
			if (key != NULL)
				p->spec.map_meas = lappend(p->spec.map_meas, list_make3(makeInteger(m), makeInteger(path), makeString(pstrdup(key))));
			return m;
		}
	return -1;
}

typedef struct DimOutCheck
{
	PlannerInfo *root;
	Index		relid;
	List	   *grp_exprs;
	Bitmapset  *grp_atts;
	bool		pk_in_group;
	bool		seen;
	bool		bad;
} DimOutCheck;

static Relids
base_expr_varnos(PlannerInfo *root, Node *n)
{
	Relids		vnos = pull_varnos(root, n);
	Relids		base = root != NULL ? bms_intersect(vnos, root->all_baserels) : bms_copy(vnos);

	bms_free(vnos);
	return base;
}

static Node *
strip_nullrels_walker(Node *n, void *ctx)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		Var		   *v = copyObject((Var *) n);

		v->varnullingrels = NULL;
		return (Node *) v;
	}
	return expression_tree_mutator(n, strip_nullrels_walker, ctx);
}

Node *
sift_agg_scope_strip_nullingrels(Node *n)
{
	return strip_nullrels_walker(copyObject(n), NULL);
}

static bool
expr_only_rel(PlannerInfo *root, Node *n, Index relid)
{
	Relids		vnos = base_expr_varnos(root, n);
	const bool	ok = bms_num_members(vnos) == 1 && bms_is_member(relid, vnos);

	bms_free(vnos);
	return ok;
}

static bool
collect_rel_atts_walker(Node *n, DimOutCheck *ctx)
{
	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varno == ctx->relid)
		{
			if (v->varlevelsup != 0 || v->varattno <= 0 || !bms_is_member(v->varattno, ctx->grp_atts))
			{
				ctx->bad = true;
				return true;
			}
		}
		return false;
	}
	return expression_tree_walker(n, collect_rel_atts_walker, ctx);
}

static bool
dim_out_walk(Node *n, DimOutCheck *ctx)
{
	if (n == NULL || ctx->bad)
		return ctx->bad;
	if (IsA(n, Aggref))
	{
		const Aggref *a = (const Aggref *) n;

		if (bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->args)) ||
			bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggorder)) ||
			bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggdistinct)))
		{
			ctx->bad = true;
			return true;
		}
		if (a->aggfilter != NULL && bms_is_member(ctx->relid, pull_varnos(NULL, (Node *) a->aggfilter)))
		{
			if (!expr_only_rel(ctx->root, (Node *) a->aggfilter, ctx->relid) ||
				!agg_node_quiet((Node *) a->aggfilter))
			{
				ctx->bad = true;
				return true;
			}
		}
		return false;
	}
	if (expr_only_rel(ctx->root, n, ctx->relid) && !IsA(n, List) && !IsA(n, TargetEntry))
	{
		if (!agg_node_quiet(n) || !agg_coll_det(exprCollation(n)))
		{
			ctx->bad = true;
			return true;
		}
		ctx->seen = true;
		if (list_member(ctx->grp_exprs, n) || ctx->pk_in_group)
			return false;
		if (collect_rel_atts_walker(n, ctx))
			return true;
		return false;
	}
	if (IsA(n, Var) && ((const Var *) n)->varno == ctx->relid)
	{
		ctx->bad = true;
		return true;
	}
	return expression_tree_walker(n, dim_out_walk, ctx);
}

bool
sift_agg_scope_expr_hashable_det(Node *g)
{
	const Node *bare = sift_agg_strip_relabel(g);
	TypeCacheEntry *tc;

	if (!agg_coll_det(exprCollation(g)))
		return false;
	if (IsA(bare, Var) && !agg_coll_det(((const Var *) bare)->varcollid))
		return false;
	tc = lookup_type_cache(exprType(g), TYPECACHE_EQ_OPR | TYPECACHE_HASH_PROC);
	return OidIsValid(tc->eq_opr) && OidIsValid(tc->hash_proc);
}

/* Check whether drel is unused in output, or used solely via safe deterministic hashable GROUP BY / functionally dependent outputs */
bool
sift_agg_scope_check_dim_output_usage(PlannerInfo *root, Index relid, RelOptInfo *out, GroupPathExtraData *extra,
									  AttrNumber pk_att, bool *used_out)
{
	DimOutCheck ctx = {.root = root,.relid = relid};

	*used_out = false;
	foreach_node(SortGroupClause, sgc, root->processed_groupClause)
	{
		Node	   *g = get_sortgroupclause_expr(sgc, root->parse->targetList);
		Relids		vnos = base_expr_varnos(root, g);
		const Node *bare;

		if (!bms_is_member(relid, vnos))
		{
			bms_free(vnos);
			continue;
		}
		if (bms_num_members(vnos) != 1 || !agg_node_quiet(g) || !sift_agg_scope_expr_hashable_det(g))
		{
			bms_free(vnos);
			return false;
		}
		bms_free(vnos);
		ctx.grp_exprs = lappend(ctx.grp_exprs, g);
		bare = sift_agg_strip_relabel(g);
		if (IsA(bare, Var) && ((const Var *) bare)->varattno == pk_att && ((const Var *) bare)->varlevelsup == 0)
			ctx.pk_in_group = true;
		if (IsA(bare, Var) && ((const Var *) bare)->varattno > 0 && ((const Var *) bare)->varlevelsup == 0)
			ctx.grp_atts = bms_add_member(ctx.grp_atts, ((const Var *) bare)->varattno);
	}
	dim_out_walk((Node *) out->reltarget->exprs, &ctx);
	if (extra != NULL && extra->havingQual != NULL)
		dim_out_walk(extra->havingQual, &ctx);
	foreach_ptr(Node, g, ctx.grp_exprs)
		dim_out_walk(g, &ctx);
	if (ctx.bad)
		return false;
	if (!ctx.seen && ctx.grp_exprs == NIL)
		return true;
	*used_out = true;
	return ctx.grp_exprs != NIL;
}

static Node *
null_var_mutator(Node *n, Index *relid)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var) && ((const Var *) n)->varno == *relid && ((const Var *) n)->varlevelsup == 0)
	{
		const Var  *v = (const Var *) n;

		return (Node *) makeNullConst(v->vartype, v->vartypmod, v->varcollid);
	}
	return expression_tree_mutator(n, null_var_mutator, relid);
}

Expr *
sift_agg_scope_null_expr(PlannerInfo *root, Index relid, const Expr *e)
{
	Node	   *out = null_var_mutator(copyObject((Node *) e), &relid);

	(void) root;
	fix_opfuncids(out);
	return (Expr *) out;
}

static bool
union_all_branch_ok(const Query *q, Node *n)
{
	if (n == NULL)
		return false;
	if (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *so = (const SetOperationStmt *) n;

		return so->op == SETOP_UNION && so->all && union_all_branch_ok(q, so->larg) && union_all_branch_ok(q, so->rarg);
	}
	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, q->rtable);
		const Query *sub = rte->rtekind == RTE_SUBQUERY ? rte->subquery : NULL;

		if (sub == NULL || rte->security_barrier || rte->securityQuals != NIL)
			return false;
		if (sub->setOperations != NULL)
			return sub->commandType == CMD_SELECT && sub->rowMarks == NIL && !sub->hasModifyingCTE &&
				!agg_query_reads_rls(sub) && !contain_volatile_functions((Node *) sub) &&
				!contain_vars_of_level((Node *) sub, 1) && union_all_branch_ok(sub, sub->setOperations);
		return sub->commandType == CMD_SELECT && sub->rowMarks == NIL && !sub->hasModifyingCTE &&
			!agg_query_reads_rls(sub) && !contain_volatile_functions((Node *) sub) &&
			!contain_vars_of_level((Node *) sub, 1) && !agg_cte_query_may_raise((Node *) sub);
	}
	return false;
}

static bool
union_all_query_ok(const Query *q)
{
	return q != NULL && q->commandType == CMD_SELECT && q->rowMarks == NIL && !q->hasModifyingCTE &&
		!q->hasRowSecurity && q->setOperations != NULL && q->sortClause == NIL &&
		q->limitCount == NULL && q->limitOffset == NULL && q->distinctClause == NIL &&
		!q->hasAggs && !q->hasWindowFuncs && !q->hasTargetSRFs &&
		!agg_query_reads_rls(q) && !contain_volatile_functions((Node *) q) &&
		!contain_vars_of_level((Node *) q, 1) && union_all_branch_ok(q, q->setOperations);
}

bool
sift_agg_scope_dim_rel_source_ok(PlannerInfo *root, RelOptInfo *drel, bool *is_union_all_out)
{
	RangeTblEntry *rte = planner_rt_fetch(drel->relid, root);

	*is_union_all_out = false;
	if (sift_agg_plain_table(rte))
		return true;
	if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL && !rte->security_barrier && rte->securityQuals == NIL)
	{
		if (!union_all_query_ok(rte->subquery))
			return false;
		if (drel->subroot != NULL)
		{
			if (agg_planned_query_may_raise(drel->subroot) || contain_volatile_functions((Node *) drel->subroot->parse))
				return false;
		}
		else if (rte->inh)
		{
			foreach_node(AppendRelInfo, app, root->append_rel_list)
			{
				RelOptInfo *child;

				if (app->parent_relid != drel->relid)
					continue;
				child = app->child_relid < root->simple_rel_array_size ? root->simple_rel_array[app->child_relid] : NULL;
				if (child == NULL)
					continue;
				if (!agg_rel_security_ok(root, child) ||
					agg_planned_rinfos_may_raise(root, child->baserestrictinfo) ||
					contain_volatile_functions((Node *) child->baserestrictinfo) ||
					contain_subplans((Node *) child->baserestrictinfo) ||
					contain_volatile_functions((Node *) child->reltarget->exprs) ||
					contain_subplans((Node *) child->reltarget->exprs) ||
					agg_planned_dim_may_raise(root, (Node *) child->reltarget->exprs))
					return false;
				if (child->subroot != NULL &&
					(agg_planned_query_may_raise(child->subroot) || agg_query_reads_rls(child->subroot->parse) ||
					 contain_volatile_functions((Node *) child->subroot->parse)))
					return false;
			}
		}
		else
			return false;
		*is_union_all_out = true;
		return true;
	}
	if (rte->rtekind == RTE_CTE && !rte->self_reference && rte->ctelevelsup == 0)
	{
		PlannerInfo *body = sift_agg_cte_root(root, rte);
		const CommonTableExpr *cte = NULL;

		foreach_node(CommonTableExpr, item, root->parse->cteList)
			if (strcmp(item->ctename, rte->ctename) == 0)
				cte = item;
		if (cte == NULL || cte->cterecursive || body == NULL || !union_all_query_ok(castNode(Query, cte->ctequery)) ||
			agg_planned_query_may_raise(body) || contain_volatile_functions((Node *) body->parse))
			return false;
		*is_union_all_out = true;
		return true;
	}
	return false;
}

static bool
is_int_oid_ext(Oid t)
{
	return t == INT2OID || t == INT4OID || t == INT8OID;
}

static bool
has_enforced_fk(PlannerInfo *root, RelOptInfo *fact, AttrNumber fk_att, RelOptInfo *drel, AttrNumber pk_att)
{
	const Oid	fact_oid = planner_rt_fetch(fact->relid, root)->relid;
	const Oid	drel_oid = planner_rt_fetch(drel->relid, root)->relid;
	Relation	fact_rel = table_open(fact_oid, AccessShareLock);
	bool		found = false;

	foreach_ptr(ForeignKeyCacheInfo, fk, RelationGetFKeyList(fact_rel))
	{
		HeapTuple	tup;
		Form_pg_constraint con;
		bool		ok;

		if (fk->conrelid != fact_oid || fk->confrelid != drel_oid ||
			fk->nkeys != 1 || fk->conkey[0] != fk_att || fk->confkey[0] != pk_att)
			continue;
		tup = SearchSysCache1(CONSTROID, ObjectIdGetDatum(fk->conoid));
		if (!HeapTupleIsValid(tup))
			continue;
		con = (Form_pg_constraint) GETSTRUCT(tup);
		ok = con->contype == CONSTRAINT_FOREIGN && con->convalidated && !con->condeferrable;
#if PG_VERSION_NUM >= 180000
		ok = ok && con->conenforced;
#endif
		ReleaseSysCache(tup);
		if (ok)
		{
			found = true;
			break;
		}
	}
	table_close(fact_rel, NoLock);
	return found;
}

bool
sift_agg_scope_facts_joininfo_ok(PlannerInfo *root, RelOptInfo *fact, Relids dim_relids)
{
	foreach_node(RestrictInfo, ri, fact->joininfo)
	{
		Relids		other = bms_del_member(bms_copy(ri->required_relids), fact->relid);
		int			drti;
		bool		matched = false;

		if (bms_num_members(other) != 1 || !bms_is_subset(other, dim_relids))
		{
			bms_free(other);
			return false;
		}
		drti = bms_singleton_member(other);
		bms_free(other);
		foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		{
			if (sj->jointype == JOIN_LEFT && bms_is_member(drti, sj->min_righthand) &&
				bms_equal(sj->syn_righthand, sj->min_righthand) &&
				bms_num_members(sj->min_righthand) == 1 &&
				!bms_is_member(sj->ojrelid, ri->required_relids))
			{
				matched = true;
				break;
			}
		}
		if (!matched)
			return false;
	}
	return true;
}

bool
sift_agg_scope_dim_join_edge(PlannerInfo *root, RelOptInfo *fact, RelOptInfo *drel,
							 bool *is_left_out, AttrNumber *pk_att, AttrNumber *fk_att,
							 Oid *pk_type, Oid *pk_index_out, bool check_unique, bool need_fk)
{
	const SpecialJoinInfo *left_sj = NULL;

	*is_left_out = false;
	*pk_index_out = InvalidOid;
	foreach_node(PlaceHolderInfo, ph, root->placeholder_list)
		if (bms_is_member(drel->relid, ph->ph_eval_at) || bms_is_member(drel->relid, ph->ph_var->phrels))
			return false;
	foreach_node(SpecialJoinInfo, sj, root->join_info_list)
		if (bms_is_member(drel->relid, sj->min_righthand) || bms_is_member(drel->relid, sj->syn_righthand))
		{
			if (sj->jointype != JOIN_LEFT || bms_num_members(sj->min_righthand) != 1 ||
				!bms_equal(sj->syn_righthand, sj->min_righthand) ||
				!bms_is_member(fact->relid, sj->syn_lefthand) || left_sj != NULL)
				return false;
			left_sj = sj;
		}
	if (left_sj != NULL)
	{
		const RestrictInfo *ri;
		const OpExpr *op;
		const Var  *a, *b, *dv, *fv;

		foreach_node(EquivalenceClass, ec, root->eq_classes)
		{
			Relids		ec_base = bms_intersect(ec->ec_relids, root->all_baserels);
			const bool	multi = bms_num_members(ec_base) > 1;

			bms_free(ec_base);
			if (bms_is_member(drel->relid, ec->ec_relids) && (multi || list_length(ec->ec_members) > 1))
				return false;
		}
		if (list_length(drel->joininfo) != 1)
			return false;
		ri = linitial_node(RestrictInfo, drel->joininfo);
		if (bms_is_member(left_sj->ojrelid, ri->required_relids) ||
			contain_volatile_functions((Node *) ri->clause) ||
			!IsA(ri->clause, OpExpr) || list_length(((const OpExpr *) ri->clause)->args) != 2)
			return false;
		op = (const OpExpr *) ri->clause;
		a = (const Var *) sift_agg_strip_relabel(linitial(op->args));
		b = (const Var *) sift_agg_strip_relabel(lsecond(op->args));
		if (!IsA(a, Var) || !IsA(b, Var) || a->varlevelsup != 0 || b->varlevelsup != 0 ||
			!bms_is_empty(a->varnullingrels) || !bms_is_empty(b->varnullingrels))
			return false;
		if (a->varno == drel->relid && b->varno == fact->relid)
			dv = a, fv = b;
		else if (b->varno == drel->relid && a->varno == fact->relid)
			dv = b, fv = a;
		else
			return false;
		if (!is_int_oid_ext(dv->vartype) || !is_int_oid_ext(fv->vartype) ||
			get_op_opfamily_strategy(op->opno, INTEGER_BTREE_FAM_OID) != BTEqualStrategyNumber ||
			!agg_coll_det(op->inputcollid))
			return false;
		*pk_att = dv->varattno;
		*fk_att = fv->varattno;
		*pk_type = dv->vartype;
		*is_left_out = true;
		if (!check_unique)
			return true;
		*pk_index_out = sift_agg_scope_unique_op_index(drel, *pk_att, op->opno);
		return OidIsValid(*pk_index_out);
	}
	if (drel->joininfo != NIL)
		return false;
	{
		int			ec_hits = 0;
		const EquivalenceClass *hit = NULL;

		foreach_node(EquivalenceClass, ec, root->eq_classes)
		{
			const Var  *dv = NULL;
			const Var  *fv = NULL;
			bool		touches_d = false;
			bool		bad = false;

			if (!bms_is_member(drel->relid, ec->ec_relids) || bms_num_members(ec->ec_relids) == 1)
				continue;
			if (ec->ec_has_volatile)
				return false;
			foreach_node(EquivalenceMember, em, ec->ec_members)
			{
				const Var  *v;

				if (em->em_is_const || em->em_is_child)
					continue;
				v = (const Var *) sift_agg_strip_relabel((Node *) em->em_expr);
				if (!IsA(v, Var) || v->varlevelsup != 0)
				{
					bad = true;
					break;
				}
				if (v->varno == drel->relid)
				{
					touches_d = true;
					if (dv != NULL)
						bad = true;
					dv = v;
				}
				else if (v->varno == fact->relid)
				{
					if (fv != NULL)
						bad = true;
					fv = v;
				}
				else
					bad = true;
			}
			if (!touches_d)
				continue;
			if (bad || dv == NULL || fv == NULL || !is_int_oid_ext(dv->vartype) || !is_int_oid_ext(fv->vartype))
				return false;
			*pk_att = dv->varattno;
			*fk_att = fv->varattno;
			*pk_type = dv->vartype;
			hit = ec;
			ec_hits++;
		}
		if (ec_hits != 1 || !sift_agg_scope_ec_equality(hit, *pk_type))
			return false;
		if (check_unique)
		{
			foreach_node(IndexOptInfo, ix, drel->indexlist)
				if (ix->unique && ix->immediate && !ix->hypothetical && ix->indpred == NIL &&
					ix->nkeycolumns == 1 && ix->indexkeys[0] == *pk_att &&
					list_member_oid(hit->ec_opfamilies, ix->opfamily[0]))
				{
					*pk_index_out = ix->indexoid;
					break;
				}
			if (!OidIsValid(*pk_index_out))
				return false;
		}
		if (need_fk && (drel->baserestrictinfo != NIL ||
						!bms_is_member(*fk_att, fact->notnullattnums) ||
						!has_enforced_fk(root, fact, *fk_att, drel, *pk_att)))
			return false;
		return true;
	}
}

static int
register_dim_out_expr(ScopePlan *p, int k, int d, Expr *e, bool is_group_key)
{
	ScopeDimJoin *join = &p->spec.dim_joins[k];
	int			slot;

	for (int i = 0; i < p->spec.ngroup_dims; i++)
		if (equal(p->spec.dim_groups[i].expr, e))
			return i;
	join->out_exprs = lappend(join->out_exprs, e);
	if (p->dim_rels[k].left)
		p->dim_null_exprs = lappend(p->dim_null_exprs, sift_agg_scope_null_expr(p->root, p->dim_rels[k].rel->relid, e));
	slot = sift_agg_scope_add_dim_group(p);
	if (is_group_key)
		p->spec.ngroup_key_dims++;
	p->spec.dim_groups[slot].dim = d;
	p->spec.dim_groups[slot].type = exprType((Node *) e);
	p->spec.dim_groups[slot].coll = exprCollation((Node *) e);
	p->spec.dim_groups[slot].join = k;
	p->spec.dim_groups[slot].attr = 1 + list_length(join->out_exprs);
	p->spec.dim_mask |= UINT32_C(1) << d;
	p->spec.dim_groups[slot].expr = e;
	if (slot == 0)
	{
		p->spec.group_dim = d;
		p->spec.group_dim_type = exprType((Node *) e);
		p->dim_group_expr = e;
	}
	return slot;
}

int
sift_agg_scope_dim_out_slot(ScopePlan *p, Node *n)
{
	Relids		vnos;
	Index		rid;

	if (p->ndim_rels == 0 || n == NULL)
		return -1;
	for (int i = 0; i < p->spec.ngroup_dims; i++)
		if (p->spec.dim_groups[i].join >= 0 && equal(p->spec.dim_groups[i].expr, n))
			return i;
	vnos = base_expr_varnos(p->root, n);
	if (bms_num_members(vnos) != 1)
	{
		bms_free(vnos);
		return -1;
	}
	rid = bms_singleton_member(vnos);
	bms_free(vnos);
	if (!agg_node_quiet(n) || !sift_agg_scope_expr_hashable_det(n))
		return -1;
	for (int k = 0; k < p->ndim_rels; k++)
	{
		if (p->dim_rels[k].rel->relid == rid)
		{
			Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_rels[k].fk_att};
			const int	col = sift_agg_scope_index_col(p, &fv);
			const int	d = col > 0 ? sift_agg_scope_find_layout_dim(p, col, 0, SIFT_SLDIM_INT) : -1;

			if (d < 0)
				return -1;
			return register_dim_out_expr(p, k, d, (Expr *) n, true);
		}
	}
	return -1;
}

typedef struct AddDimOutCtx
{
	ScopePlan  *p;
	bool		ok;
} AddDimOutCtx;

static bool
add_dim_out_walk(Node *n, AddDimOutCtx *ctx)
{
	Relids		vnos;

	if (n == NULL || !ctx->ok || IsA(n, Aggref))
		return false;
	for (int i = 0; i < ctx->p->spec.ngroup_dims; i++)
		if (equal(ctx->p->spec.dim_groups[i].expr, n))
			return false;
	vnos = base_expr_varnos(ctx->p->root, n);
	if (bms_num_members(vnos) == 1 && !IsA(n, List) && !IsA(n, TargetEntry))
	{
		const Index rid = bms_singleton_member(vnos);

		for (int k = 0; k < ctx->p->ndim_rels; k++)
			if (ctx->p->dim_rels[k].rel->relid == rid)
			{
				Var			fv = {.xpr.type = T_Var,.varno = ctx->p->fact->relid,.varattno = ctx->p->dim_rels[k].fk_att};
				const int	col = sift_agg_scope_index_col(ctx->p, &fv);
				const int	d = col > 0 ? sift_agg_scope_find_layout_dim(ctx->p, col, 0, SIFT_SLDIM_INT) : -1;

				bms_free(vnos);
				if (d < 0 || !agg_node_quiet(n) ||
					register_dim_out_expr(ctx->p, k, d, (Expr *) n, false) < 0)
					ctx->ok = false;
				return false;
			}
	}
	bms_free(vnos);
	return expression_tree_walker(n, add_dim_out_walk, ctx);
}

bool
sift_agg_scope_add_dim_out_exprs(ScopePlan *p, RelOptInfo *out, GroupPathExtraData *extra)
{
	AddDimOutCtx ctx = {.p = p,.ok = true};

	if (p->ndim_rels == 0)
		return true;
	add_dim_out_walk((Node *) out->reltarget->exprs, &ctx);
	if (extra != NULL && extra->havingQual != NULL)
		add_dim_out_walk(extra->havingQual, &ctx);
	return ctx.ok;
}

int
sift_agg_scope_topk_dim_expr(ScopePlan *p, const Expr *e, bool *dim_needed)
{
	Relids		vnos;
	Index		rid;

	if (p->ndim_rels == 0 || e == NULL)
		return -1;
	vnos = base_expr_varnos(p->root, (Node *) e);
	if (bms_num_members(vnos) != 1)
	{
		bms_free(vnos);
		return -1;
	}
	rid = bms_singleton_member(vnos);
	bms_free(vnos);
	if (contain_volatile_functions((Node *) e) || contain_subplans((Node *) e) ||
		agg_planned_dim_may_raise(p->root, (Node *) e))
		return -1;
	for (int k = 0; k < p->ndim_rels; k++)
	{
		if (p->dim_rels[k].rel->relid == rid)
		{
			Expr	   *rew = (Expr *) sift_agg_scope_strip_nullingrels((Node *) e);
			int			idx = list_length(p->spec.topk_dim_exprs);

			ChangeVarNodes((Node *) rew, rid, 1, 0);
			fix_opfuncids((Node *) rew);
			dim_needed[k] = true;
			p->spec.topk_dim_exprs = lappend(p->spec.topk_dim_exprs, list_make2(makeInteger(k), rew));
			return scope_col_slot(SCOPE_COL_TOPK_DIM, idx);
		}
	}
	return -1;
}

void
sift_agg_scope_topk_collect_quals(ScopePlan *p, const bool *dim_needed)
{
	for (int k = 0; k < p->ndim_rels; k++)
	{
		List	   *quals = NIL;

		if (!dim_needed[k])
			continue;
		foreach_node(RestrictInfo, ri, p->dim_rels[k].rel->baserestrictinfo)
		{
			Expr	   *q = copyObject(ri->clause);

			ChangeVarNodes((Node *) q, p->dim_rels[k].rel->relid, 1, 0);
			fix_opfuncids((Node *) q);
			quals = lappend(quals, q);
		}
		p->spec.topk_dims[k].quals = quals;
	}
}

bool
sift_agg_scope_topk_find_dims(ScopePlan *p, Relids brels, const PathTarget *target)
{
	int			r = -1;
	Relids		dim_relids = NULL;

	(void) target;
	p->ndim_rels = 0;
	p->dim_rels = palloc_array(ScopeDimRel, bms_num_members(brels) - 2);
	while ((r = bms_next_member(brels, r)) >= 0)
	{
		RelOptInfo *dr = p->root->simple_rel_array[r];
		AttrNumber	pk_att = InvalidAttrNumber, fk_att = InvalidAttrNumber;
		Oid			pk_type = InvalidOid, pk_index = InvalidOid;
		bool		is_left = false;
		int			k;

		if ((Index) r == p->fact->relid || (Index) r == p->pairs->relid)
			continue;
		if (dr == NULL || dr->reloptkind != RELOPT_BASEREL || dr->lateral_relids != NULL ||
			!sift_agg_plain_table(planner_rt_fetch(dr->relid, p->root)) ||
			!agg_rel_security_ok(p->root, dr))
		{
			bms_free(dim_relids);
			return false;
		}
		foreach_node(RestrictInfo, ri, dr->baserestrictinfo)
			if (!agg_node_alone((Node *) ri->clause) || agg_planned_dim_may_raise(p->root, (Node *) ri->clause))
			{
				bms_free(dim_relids);
				return false;
			}
		if (!sift_agg_scope_dim_join_edge(p->root, p->fact, dr, &is_left, &pk_att, &fk_att, &pk_type, &pk_index, true, true))
		{
			bms_free(dim_relids);
			return false;
		}
		k = p->ndim_rels++;
		p->dim_rels[k] = (ScopeDimRel) {.rel = dr,.pk_att = pk_att,.fk_att = fk_att,.pk_type = pk_type,.pk_index = pk_index,.left = is_left};
		dim_relids = bms_add_member(dim_relids, dr->relid);
	}
	if (!sift_agg_scope_facts_joininfo_ok(p->root, p->fact, dim_relids))
	{
		bms_free(dim_relids);
		return false;
	}
	bms_free(dim_relids);
	return true;
}

/* Compile FILTER (WHERE <predicate on joined dim rel>) into SCOPE_FCLAUSE_DIM_JOIN_FLT */
bool
sift_agg_scope_compile_dim_join_filter(ScopePlan *p, const Node *filter, int *fclause_out)
{
	Relids		frels;
	Index		rid;

	if (p->ndim_rels == 0 || filter == NULL || exprType(filter) != BOOLOID)
		return false;
	frels = base_expr_varnos(p->root, (Node *) filter);
	if (bms_num_members(frels) != 1 || !agg_node_quiet((Node *) filter))
	{
		bms_free(frels);
		return false;
	}
	rid = bms_singleton_member(frels);
	bms_free(frels);
	for (int k = 0; k < p->ndim_rels; k++)
	{
		if (p->dim_rels[k].rel->relid == rid)
		{
			Var			fv = {.xpr.type = T_Var,.varno = p->fact->relid,.varattno = p->dim_rels[k].fk_att};
			const int	col = sift_agg_scope_index_col(p, &fv);
			int			d = -1,
						slot = 0;

			for (int i = 0; col > 0 && i < p->layout.ndims; i++)
				if (p->layout.dims[i].col == col && p->layout.dims[i].path == 0 && p->layout.dims[i].kind == SIFT_SLDIM_INT)
				{
					d = i;
					break;
				}
			if (d < 0 || list_length(p->spec.join_filter_refs) >= 0x7FFF)
				return false;
			foreach_ptr(Expr, e, p->spec.dim_joins[k].filter_exprs)
			{
				if (equal(e, filter))
					break;
				slot++;
			}
			if (slot == p->spec.dim_joins[k].nfilters)
			{
				p->spec.dim_joins[k].filter_exprs = lappend(p->spec.dim_joins[k].filter_exprs, copyObjectImpl(filter));
				p->spec.dim_joins[k].nfilters++;
				if (p->dim_rels[k].left)
					p->dim_flt_null_exprs = lappend(p->dim_flt_null_exprs, sift_agg_scope_null_expr(p->root, rid, (const Expr *) filter));
			}
			p->spec.dim_mask |= UINT32_C(1) << d;
			{
				int			ref_idx = 0;

				foreach_ptr(List, ref, p->spec.join_filter_refs)
				{
					if (linitial_int(ref) == k && lsecond_int(ref) == slot)
						break;
					ref_idx++;
				}
				if (ref_idx == list_length(p->spec.join_filter_refs))
					p->spec.join_filter_refs = lappend(p->spec.join_filter_refs, list_make2_int(k, slot));
				*fclause_out = SCOPE_FCLAUSE_DIM_MAKE(SCOPE_FCLAUSE_DIM_JOIN_FLT, d, 0, ref_idx);
			}
			return true;
		}
	}
	return false;
}
