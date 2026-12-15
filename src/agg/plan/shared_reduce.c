/*
 * agg/plan/shared_reduce.c - analysis and entry point for fact-side shared reduction over UNION ALL (agg/plan/shared_reduce.h).
 */
#include "postgres.h"

#include "access/htup_details.h"
#include "access/relation.h"
#include "access/table.h"
#include "catalog/pg_aggregate_d.h"
#include "catalog/pg_index.h"
#include "catalog/pg_namespace_d.h"
#include "catalog/pg_type_d.h"
#include "miscadmin.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "agg/plan/ast.h"
#include "agg/plan/flat_rewrite.h"
#include "agg/plan/shared_reduce.h"
#include "agg/plan/shared_reduce_int.h"
#include "agg/settings.h"

static bool
plain_arm(const Query *a)
{
	return a->commandType == CMD_SELECT && a->setOperations == NULL && !a->hasAggs &&
		a->groupClause == NIL && a->groupingSets == NIL && a->havingQual == NULL &&
		!a->hasWindowFuncs && !a->hasTargetSRFs && a->distinctClause == NIL &&
		a->sortClause == NIL && a->limitCount == NULL && a->limitOffset == NULL &&
		a->rowMarks == NIL && a->cteList == NIL && a->jointree != NULL;
}

static bool
collect_union_arms(const Query *setop, const Node *n, List **refs)
{
	check_stack_depth();
	if (IsA(n, RangeTblRef))
	{
		const RangeTblEntry *rte = rt_fetch(((const RangeTblRef *) n)->rtindex, setop->rtable);

		if (rte->rtekind != RTE_SUBQUERY || !plain_arm(rte->subquery))
			return false;
		*refs = lappend(*refs, unconstify(Node *, n));
		return true;
	}
	if (IsA(n, SetOperationStmt))
	{
		const SetOperationStmt *op = (const SetOperationStmt *) n;

		return op->op == SETOP_UNION && op->all &&
			collect_union_arms(setop, op->larg, refs) &&
			collect_union_arms(setop, op->rarg, refs);
	}
	return false;
}

Node *
sift_shared_flatten_join_vars(Node *n, const List *rtable)
{
	if (n == NULL)
		return NULL;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno >= 1 && v->varno <= list_length(rtable))
		{
			const RangeTblEntry *rte = rt_fetch(v->varno, rtable);

			if (rte->rtekind == RTE_JOIN && rte->jointype == JOIN_INNER &&
				v->varattno >= 1 && v->varattno <= list_length(rte->joinaliasvars))
				return sift_shared_flatten_join_vars((Node *) copyObject(list_nth(rte->joinaliasvars, v->varattno - 1)), rtable);
		}
		return n;
	}
	return expression_tree_mutator(n, sift_shared_flatten_join_vars, (void *) rtable);
}

typedef struct VarRefCtx
{
	Index		rti;
	bool		found;
} VarRefCtx;

static bool
refs_rti_walker(Node *n, VarRefCtx *ctx)
{
	if (n == NULL || ctx->found)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup == 0 && v->varno == ctx->rti)
			ctx->found = true;
		return false;
	}
	return expression_tree_walker(n, refs_rti_walker, ctx);
}

static bool
node_refs_rti(Node *n, Index rti)
{
	VarRefCtx	ctx = {.rti = rti, .found = false};

	refs_rti_walker(n, &ctx);
	return ctx.found;
}

static bool
extract_equijoin_key(Node *quals, Index fact_rti, AttrNumber *key_attno, Expr **dim_key, Oid *eqop)
{
	const OpExpr *op;
	const Var  *lv,
			   *rv;
	Oid			fn;

	if (quals == NULL)
		return false;
	if (IsA(quals, List))
	{
		if (list_length((const List *) quals) != 1)
			return false;
		quals = linitial((const List *) quals);
	}
	if (!IsA(quals, OpExpr))
		return false;
	op = (const OpExpr *) quals;
	if (list_length(op->args) != 2 || !IsA(linitial(op->args), Var) || !IsA(lsecond(op->args), Var))
		return false;
	fn = OidIsValid(op->opfuncid) ? op->opfuncid : get_opcode(op->opno);
	if (!func_strict(fn))
		return false;
	lv = (const Var *) linitial(op->args);
	rv = (const Var *) lsecond(op->args);
	if (lv->varlevelsup != 0 || rv->varlevelsup != 0)
		return false;
	if (lv->varno == fact_rti && rv->varno != fact_rti)
	{
		*key_attno = lv->varattno;
		*dim_key = (Expr *) copyObject(rv);
		*eqop = op->opno;
		return true;
	}
	if (rv->varno == fact_rti && lv->varno != fact_rti)
	{
		Oid			comm = get_commutator(op->opno);

		if (!OidIsValid(comm))
			return false;
		*key_attno = rv->varattno;
		*dim_key = (Expr *) copyObject(lv);
		*eqop = comm;
		return true;
	}
	return false;
}

static bool
detach_fact_from_jointree(Node *node, Index fact_rti, Node **out_dim, AttrNumber *key_attno,
						  Expr **dim_key, Oid *eqop, bool *detached)
{
	if (IsA(node, RangeTblRef))
	{
		if (((const RangeTblRef *) node)->rtindex == fact_rti)
			return false;
		*out_dim = copyObject(node);
		return true;
	}
	if (!IsA(node, JoinExpr))
		return false;
	{
		JoinExpr   *j = (JoinExpr *) node;

		if (j->jointype == JOIN_INNER && !*detached)
		{
			Node	   *other = NULL;

			if (IsA(j->larg, RangeTblRef) && ((const RangeTblRef *) j->larg)->rtindex == fact_rti)
				other = j->rarg;
			else if (IsA(j->rarg, RangeTblRef) && ((const RangeTblRef *) j->rarg)->rtindex == fact_rti)
				other = j->larg;
			if (other != NULL && !node_refs_rti(other, fact_rti))
			{
				if (!extract_equijoin_key(j->quals, fact_rti, key_attno, dim_key, eqop))
					return false;
				*detached = true;
				*out_dim = copyObject(other);
				return true;
			}
		}
		if ((j->jointype == JOIN_LEFT || j->jointype == JOIN_INNER) &&
			!node_refs_rti(j->rarg, fact_rti) && !node_refs_rti(j->quals, fact_rti))
		{
			Node	   *sub = NULL;
			JoinExpr   *nj;

			if (!detach_fact_from_jointree(j->larg, fact_rti, &sub, key_attno, dim_key, eqop, detached) || !*detached)
				return false;
			nj = copyObject(j);
			nj->larg = sub;
			*out_dim = (Node *) nj;
			return true;
		}
	}
	return false;
}

static bool
rel_att_unique_notnull(Oid relid, AttrNumber attno)
{
	Relation	rel = table_open(relid, AccessShareLock);
	List	   *indexes;
	bool		ok = false;

	if (attno >= 1 && attno <= rel->rd_att->natts &&
		TupleDescAttr(rel->rd_att, attno - 1)->attnotnull)
	{
		indexes = RelationGetIndexList(rel);
		foreach_oid(idxoid, indexes)
		{
			HeapTuple	tp = SearchSysCache1(INDEXRELID, ObjectIdGetDatum(idxoid));

			if (HeapTupleIsValid(tp))
			{
				const Form_pg_index idx = (Form_pg_index) GETSTRUCT(tp);

				ok = idx->indisvalid && idx->indisready && idx->indisunique &&
					idx->indnatts == 1 && idx->indkey.values[0] == attno &&
					heap_attisnull(tp, Anum_pg_index_indpred, NULL) &&
					heap_attisnull(tp, Anum_pg_index_indexprs, NULL);
				ReleaseSysCache(tp);
				if (ok)
					break;
			}
		}
		list_free(indexes);
	}
	table_close(rel, AccessShareLock);
	return ok;
}

static TargetEntry *
nonjunk_nth(const List *tlist, AttrNumber attno)
{
	int			n = 0;

	foreach_node(TargetEntry, te, tlist)
	{
		if (te->resjunk)
			continue;
		if (++n == attno)
			return te;
	}
	return NULL;
}

static bool
trace_unique_for_key(const List *parents, const Query *cur, AttrNumber dist_att, AttrNumber key_att,
					 Oid *relid_out, int depth)
{
	const TargetEntry *td,
			   *tk;
	Node	   *ed,
			   *ek;
	const Var  *vd,
			   *vk;
	const RangeTblEntry *rte;

	if (depth > 8 || cur == NULL)
		return false;
	if (cur->setOperations != NULL)
	{
		List	   *refs = NIL;
		Oid			common = InvalidOid;

		if (!collect_union_arms(cur, cur->setOperations, &refs) || refs == NIL)
			return false;
		foreach_node(RangeTblRef, ref, refs)
		{
			const RangeTblEntry *arte = rt_fetch(ref->rtindex, cur->rtable);
			Oid			r = InvalidOid;

			if (!trace_unique_for_key(lappend(list_copy(parents), unconstify(Query *, cur)),
									  arte->subquery, dist_att, key_att, &r, depth + 1))
				return false;
			if (!OidIsValid(common))
				common = r;
			else if (common != r)
				return false;
		}
		*relid_out = common;
		return OidIsValid(common);
	}
	td = nonjunk_nth(cur->targetList, dist_att);
	tk = nonjunk_nth(cur->targetList, key_att);
	if (td == NULL || tk == NULL)
		return false;
	ed = sift_shared_flatten_join_vars((Node *) copyObject(td->expr), cur->rtable);
	ek = sift_shared_flatten_join_vars((Node *) copyObject(tk->expr), cur->rtable);
	if (!IsA(ed, Var) || !IsA(ek, Var))
		return false;
	vd = (const Var *) ed;
	vk = (const Var *) ek;
	if (vd->varlevelsup != 0 || vk->varlevelsup != 0 || vd->varno != vk->varno ||
		vd->varno < 1 || vd->varno > list_length(cur->rtable))
		return false;
	rte = rt_fetch(vd->varno, cur->rtable);
	if (rte->rtekind == RTE_RELATION)
	{
		if (!rel_att_unique_notnull(rte->relid, vd->varattno))
			return false;
		*relid_out = rte->relid;
		return true;
	}
	if (rte->rtekind == RTE_SUBQUERY)
		return trace_unique_for_key(lappend(list_copy(parents), unconstify(Query *, cur)),
									rte->subquery, vd->varattno, vk->varattno, relid_out, depth + 1);
	if (rte->rtekind == RTE_CTE && !rte->self_reference)
	{
		const int	level = list_length(parents) - (int) rte->ctelevelsup;

		if (level >= 0 && level <= list_length(parents))
		{
			const Query *owner = level == list_length(parents) ? cur : list_nth_node(Query, parents, level);

			foreach_node(CommonTableExpr, cte, owner->cteList)
				if (strcmp(cte->ctename, rte->ctename) == 0 && !cte->cterecursive && IsA(cte->ctequery, Query))
					return trace_unique_for_key(list_copy_head(parents, level),
												castNode(Query, cte->ctequery),
												vd->varattno, vk->varattno, relid_out, depth + 1);
		}
	}
	return false;
}

typedef struct FactColCheck
{
	const SharedReduce *sr;
	bool		ok;
} FactColCheck;

static bool
fact_col_walker(Node *n, FactColCheck *fc)
{
	if (n == NULL || !fc->ok)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;

		if (v->varlevelsup != 0 || v->varno != fc->sr->setop_rti ||
			v->varattno < 1 || v->varattno > fc->sr->ncols || !fc->sr->is_fact_col[v->varattno - 1])
			fc->ok = false;
		return false;
	}
	if (IsA(n, SubLink))
	{
		fc->ok = false;
		return false;
	}
	return expression_tree_walker(n, fact_col_walker, fc);
}

static bool
only_fact_cols(const SharedReduce *sr, Node *n)
{
	FactColCheck fc = {.sr = sr, .ok = true};

	fact_col_walker(n, &fc);
	return fc.ok;
}

static SharedAggKind
classify_agg(SharedReduce *sr, const Aggref *a, AttrNumber *dist_att)
{
	const char *name = get_func_name(a->aggfnoid);
	Oid			argtype = list_length(a->aggargtypes) == 1 ? linitial_oid(a->aggargtypes) : InvalidOid;

	*dist_att = 0;
	if (name == NULL || get_func_namespace(a->aggfnoid) != PG_CATALOG_NAMESPACE ||
		a->aggorder != NIL || a->aggdirectargs != NIL || a->aggkind != AGGKIND_NORMAL)
		return SR_NONE;
	if (!only_fact_cols(sr, (Node *) a->args) || !only_fact_cols(sr, (Node *) a->aggfilter))
		return SR_NONE;
	if (a->aggdistinct != NIL)
	{
		const Expr *arg;

		if (strcmp(name, "count") != 0 || list_length(a->args) != 1 || list_length(a->aggdistinct) != 1)
			return SR_NONE;
		arg = linitial_node(TargetEntry, a->args)->expr;
		if (!IsA(arg, Var))
			return SR_NONE;
		*dist_att = sr->fact_att_of[((const Var *) arg)->varattno - 1];
		if (*dist_att == sr->key_attno && a->aggfilter == NULL)
			return SR_DIST_KEY;
		{
			Oid			relid = InvalidOid;

			if (trace_unique_for_key(list_make1(sr->q), castNode(Query, sr->fact_cte->ctequery),
									 *dist_att, sr->key_attno, &relid, 0))
				return SR_DIST_UNIQUE;
		}
		return SR_NONE;
	}
	if (strcmp(name, "count") == 0)
		return SR_COUNT;
	if (strcmp(name, "min") == 0 || strcmp(name, "max") == 0)
		return SR_MINMAX;
	if (strcmp(name, "sum") == 0)
	{
		if (argtype == FLOAT4OID || argtype == FLOAT8OID)
			return sift_agg_exact_float ? SR_NONE : SR_SUM;
		if (argtype == INT2OID || argtype == INT4OID || argtype == INT8OID || argtype == NUMERICOID)
			return SR_SUM;
		return SR_NONE;
	}
	if (strcmp(name, "avg") == 0)
	{
		if (argtype == FLOAT4OID || argtype == FLOAT8OID)
			return sift_agg_exact_float ? SR_NONE : SR_AVG;
		if (argtype == INT2OID || argtype == INT4OID || argtype == INT8OID || argtype == NUMERICOID)
			return SR_AVG;
		return SR_NONE;
	}
	return SR_NONE;
}

static bool
collect_aggs_walker(Node *n, SharedReduce *sr)
{
	if (n == NULL || !sr->ok)
		return false;
	if (IsA(n, Aggref))
	{
		Aggref	   *a = (Aggref *) n;
		SharedAggItem *it;
		AttrNumber	datt = 0;
		SharedAggKind kind;

		foreach_ptr(SharedAggItem, ex, sr->aggs)
			if (equal(ex->orig, a))
				return false;
		kind = classify_agg(sr, a, &datt);
		if (kind == SR_NONE)
		{
			sr->ok = false;
			return false;
		}
		it = palloc0(sizeof(*it));
		it->orig = a;
		it->kind = kind;
		it->dist_fact_att = datt;
		sr->aggs = lappend(sr->aggs, it);
		return false;
	}
	return expression_tree_walker(n, collect_aggs_walker, sr);
}

static bool
analyze_shared_reduce(SharedReduce *sr)
{
	Query	   *q = sr->q;
	const RangeTblEntry *srte;
	List	   *refs = NIL;
	const SetOperationStmt *top;
	const char *fact_name = NULL;
	bool		any_dim = false;

	if (q->commandType != CMD_SELECT || !q->hasAggs || q->groupClause == NIL ||
		q->groupingSets != NIL || q->distinctClause != NIL || q->hasWindowFuncs ||
		q->hasTargetSRFs || q->setOperations != NULL || q->rowMarks != NIL ||
		q->hasSubLinks || q->jointree == NULL || q->jointree->quals != NULL ||
		list_length(q->jointree->fromlist) != 1 || !IsA(linitial(q->jointree->fromlist), RangeTblRef))
		return false;
	sr->setop_rti = ((const RangeTblRef *) linitial(q->jointree->fromlist))->rtindex;
	srte = rt_fetch(sr->setop_rti, q->rtable);
	if (srte->rtekind != RTE_SUBQUERY || srte->lateral || srte->security_barrier)
		return false;
	sr->setop = srte->subquery;
	if (sr->setop->setOperations == NULL || sr->setop->cteList != NIL ||
		sr->setop->sortClause != NIL || sr->setop->limitCount != NULL ||
		sr->setop->limitOffset != NULL || sr->setop->rowMarks != NIL)
		return false;
	if (!collect_union_arms(sr->setop, sr->setop->setOperations, &refs) || list_length(refs) < 2)
		return false;

	top = castNode(SetOperationStmt, sr->setop->setOperations);
	sr->narms = list_length(refs);
	sr->arms = palloc0_array(SharedArm, sr->narms);
	sr->ncols = list_length(top->colTypes);

	for (int i = 0; i < sr->narms; i++)
	{
		const RangeTblRef *ref = list_nth_node(RangeTblRef, refs, i);
		Query	   *arm = rt_fetch(ref->rtindex, sr->setop->rtable)->subquery;
		Index		frti = 0;

		if (contain_volatile_functions((Node *) arm) || arm->jointree->fromlist == NIL ||
			list_length(arm->jointree->fromlist) != 1)
			return false;
		for (int r = 1; r <= list_length(arm->rtable); r++)
		{
			const RangeTblEntry *arte = rt_fetch(r, arm->rtable);

			if (arte->rtekind == RTE_CTE && !arte->self_reference && arte->ctelevelsup == 2)
			{
				if (frti != 0)
					return false;
				frti = r;
				if (fact_name == NULL)
					fact_name = arte->ctename;
				else if (strcmp(fact_name, arte->ctename) != 0)
					return false;
			}
		}
		if (frti == 0)
			return false;
		sr->arms[i].ref_rti = ref->rtindex;
		sr->arms[i].orig = arm;
		sr->arms[i].fact_rti = frti;
	}
	if (fact_name == NULL)
		return false;

	sr->fact_cte_idx = -1;
	for (int c = 0; c < list_length(q->cteList); c++)
	{
		CommonTableExpr *cte = list_nth_node(CommonTableExpr, q->cteList, c);

		if (strcmp(cte->ctename, fact_name) == 0)
		{
			if (cte->cterecursive || cte->ctematerialized == CTEMaterializeAlways ||
				cte->cterefcount != sr->narms || !IsA(cte->ctequery, Query) ||
				contain_volatile_functions(cte->ctequery))
				return false;
			sr->fact_cte = cte;
			sr->fact_cte_idx = c;
			break;
		}
	}
	if (sr->fact_cte == NULL)
		return false;

	for (int i = 0; i < sr->narms; i++)
	{
		SharedArm  *sa = &sr->arms[i];
		Node	   *from;
		Node	   *quals;

		if (sa->orig->jointree == NULL || sa->orig->jointree->fromlist == NIL)
			return false;
		from = linitial(sa->orig->jointree->fromlist);
		quals = sift_shared_flatten_join_vars(copyObject(sa->orig->jointree->quals), sa->orig->rtable);

		if (node_refs_rti(quals, sa->fact_rti))
			return false;
		sa->dim_quals = quals;
		if (IsA(from, RangeTblRef) && ((const RangeTblRef *) from)->rtindex == sa->fact_rti)
			sa->has_dim = false;
		else
		{
			AttrNumber	katt = 0;
			bool		detached = false;

			if (!detach_fact_from_jointree(from, sa->fact_rti, &sa->dim_from, &katt,
										   &sa->dim_key, &sa->join_eqop, &detached) || !detached)
				return false;
			sa->has_dim = true;
			any_dim = true;
			if (sr->key_attno == 0)
				sr->key_attno = katt;
			else if (sr->key_attno != katt)
				return false;
		}
		foreach_node(TargetEntry, te, sa->orig->targetList)
			if (!te->resjunk)
				sa->cols = lappend(sa->cols, sift_shared_flatten_join_vars((Node *) copyObject(te->expr), sa->orig->rtable));
		if (list_length(sa->cols) != sr->ncols)
			return false;
	}
	if (!any_dim || sr->key_attno <= 0)
		return false;

	sr->is_fact_col = palloc0_array(bool, sr->ncols);
	sr->fact_att_of = palloc0_array(AttrNumber, sr->ncols);
	for (int c = 0; c < sr->ncols; c++)
	{
		bool		all_fact = true,
					no_fact = true;
		AttrNumber	fatt = 0;

		for (int i = 0; i < sr->narms; i++)
		{
			Node	   *e = list_nth(sr->arms[i].cols, c);
			const bool	refs = node_refs_rti(e, sr->arms[i].fact_rti);

			if (refs)
				no_fact = false;
			if (IsA(e, Var))
			{
				const Var  *v = (const Var *) e;

				if (v->varlevelsup == 0 && v->varno == sr->arms[i].fact_rti && bms_is_empty(v->varnullingrels))
				{
					if (fatt == 0)
						fatt = v->varattno;
					else if (fatt != v->varattno)
						all_fact = false;
					continue;
				}
			}
			all_fact = false;
		}
		if (all_fact && fatt > 0)
		{
			sr->is_fact_col[c] = true;
			sr->fact_att_of[c] = fatt;
		}
		else if (!no_fact)
			return false;
	}

	sr->fact_gcols = list_make1_int(sr->key_attno);
	foreach_node(SortGroupClause, sgc, q->groupClause)
	{
		const Node *ge = sift_agg_ungroup_expr(q, get_sortgroupclause_expr(sgc, q->targetList));
		const Var  *v;

		if (!IsA(ge, Var))
			return false;
		v = (const Var *) ge;
		if (v->varlevelsup != 0 || v->varno != sr->setop_rti || v->varattno < 1 || v->varattno > sr->ncols)
			return false;
		if (sr->is_fact_col[v->varattno - 1])
			sr->fact_gcols = list_append_unique_int(sr->fact_gcols, sr->fact_att_of[v->varattno - 1]);
		else
			sr->dim_gcols = list_append_unique_int(sr->dim_gcols, v->varattno);
	}

	sr->ok = true;
	collect_aggs_walker((Node *) q->targetList, sr);
	collect_aggs_walker(q->havingQual, sr);
	if (!sr->ok || sr->aggs == NIL)
		return false;
	return true;
}

static bool
shared_reduce_walk(Node *n, bool *changed)
{
	if (n == NULL)
		return false;
	CHECK_FOR_INTERRUPTS();
	if (IsA(n, RangeTblEntry))
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;
		SharedReduce sr = {.q = q};

		check_stack_depth();
		if (analyze_shared_reduce(&sr) && sift_shared_reduce_apply(&sr))
			*changed = true;
		query_tree_walker(q, shared_reduce_walk, changed, QTW_EXAMINE_RTES_BEFORE | QTW_IGNORE_JOINALIASES);
		return false;
	}
	return expression_tree_walker(n, shared_reduce_walk, changed);
}

bool
sift_agg_shared_fact_reduce(Query *q)
{
	bool		changed = false;

	shared_reduce_walk((Node *) q, &changed);
	return changed;
}
