/*
 * agg/plan/cte_policy.c - CTE materialization and deferred-baseline policy checks (agg/plan/cte_policy.h).
 */
#include "postgres.h"

#include "access/table.h"
#include "catalog/index.h"
#include "catalog/pg_index.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/pathnodes.h"
#include "optimizer/clauses.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/acl.h"
#include "utils/rel.h"
#include "utils/syscache.h"

#include "agg/agg.h"
#include "agg/plan/ast.h"
#include "agg/plan/cte_policy.h"
#include "agg/plan/cte_read.h"
#include "agg/plan/cte_read_int.h"
#include "agg/plan/cte_scope.h"
#include "agg/scope/scope.h"
#include "agg/source_rel.h"
#include "core/compat.h"

typedef struct DimCteUse
{
	int			copies;
	bool		has_target;
	bool		has_other_scan;
	bool		has_lateral;
	bool		solo;
} DimCteUse;

typedef struct DimCteWalk
{
	const CommonTableExpr *target;
	List	   *target_relids;
	List	   *stack;
	List	   *seen_ctes;
	List	   *seen_uses;
} DimCteWalk;

static void
merge_dim_cte_use(DimCteUse *dst, const DimCteUse *src)
{
	if (!src->has_target)
		return;
	dst->copies = Min(dst->copies + src->copies, CTE_MAX_COPIES + 1);
	dst->has_target = true;
	dst->has_other_scan |= src->has_other_scan;
	dst->has_lateral |= src->has_lateral;
	dst->solo |= src->solo;
}

static DimCteUse
dim_cte_query_use(Query *q, DimCteWalk *w)
{
	DimCteUse	u = {0};
	bool		local_other_scan = false;
	bool		local_lateral = false;
	int			local_target_refs = 0;

	if (q == NULL)
		return u;
	check_stack_depth();
	w->stack = lcons(q, w->stack);
	foreach_node(RangeTblEntry, rte, q->rtable)
	{
		if (rte->rtekind == RTE_RELATION)
		{
			if (!list_member_oid(w->target_relids, rte->relid) && sift_agg_rel_scannable(rte->relid))
				local_other_scan = true;
		}
		else if (rte->rtekind == RTE_FUNCTION)
		{
			if (rte->lateral)
				local_lateral = true;
		}
		else if (rte->rtekind == RTE_SUBQUERY && rte->subquery != NULL)
		{
			DimCteUse	sub;

			if (rte->lateral)
				local_lateral = true;
			sub = dim_cte_query_use(rte->subquery, w);
			merge_dim_cte_use(&u, &sub);
		}
		else if (rte->rtekind == RTE_CTE && !rte->self_reference &&
				 rte->ctelevelsup < (Index) list_length(w->stack))
		{
			const Query *owner = list_nth_node(Query, w->stack, rte->ctelevelsup);

			foreach_node(CommonTableExpr, cte, owner->cteList)
			{
				if (strcmp(cte->ctename, rte->ctename) != 0)
					continue;
				if (cte == w->target)
					local_target_refs++;
				else if (!cte->cterecursive && IsA(cte->ctequery, Query))
				{
					DimCteUse	sub = {0};
					int			idx = -1;

					foreach_ptr(CommonTableExpr, seen, w->seen_ctes)
						if (seen == cte)
						{
							idx = foreach_current_index(seen);
							break;
						}
					if (idx >= 0)
						sub = *(const DimCteUse *) list_nth(w->seen_uses, idx);
					else
					{
						List	   *saved_stack = w->stack;
						DimCteUse  *cached;

						w->stack = list_copy_tail(saved_stack, rte->ctelevelsup);
						sub = dim_cte_query_use(castNode(Query, cte->ctequery), w);
						list_free(w->stack);
						w->stack = saved_stack;
						cached = palloc(sizeof(DimCteUse));
						*cached = sub;
						w->seen_ctes = lappend(w->seen_ctes, cte);
						w->seen_uses = lappend(w->seen_uses, cached);
					}
					merge_dim_cte_use(&u, &sub);
				}
				break;
			}
		}
	}
	w->stack = list_delete_first(w->stack);
	if (local_target_refs > 0)
	{
		u.copies = Min(u.copies + local_target_refs, CTE_MAX_COPIES + 1);
		u.has_target = true;
		if (local_other_scan)
			u.has_other_scan = true;
		else
			u.solo = true;
	}
	if (u.has_target)
	{
		u.has_other_scan |= local_other_scan;
		u.has_lateral |= local_lateral;
	}
	return u;
}

bool
sift_cte_keep_shared_non_scope_dim(const CommonTableExpr *cte, const CteRead *read, const CteWalk *w)
{
	const Query *body = castNode(Query, cte->ctequery);
	List	   *relids = NIL;
	int			nrels = 0;
	DimCteWalk	dw = {.target = cte};
	DimCteUse	use;

	if (w->scope_only || cte->cterecursive || cte->ctematerialized != CTEMaterializeDefault ||
		read->raises || read->raises_below ||
		body->commandType != CMD_SELECT || body->rowMarks != NIL || body->setOperations != NULL ||
		body->hasAggs || body->groupClause != NIL || body->groupingSets != NIL || body->havingQual != NULL ||
		body->hasWindowFuncs || body->hasTargetSRFs || body->limitCount != NULL || body->limitOffset != NULL ||
		contain_volatile_functions((Node *) body))
		return false;
	foreach_node(RangeTblEntry, rte, body->rtable)
	{
		if (rte->rtekind == RTE_RELATION)
		{
			nrels++;
			relids = list_append_unique_oid(relids, rte->relid);
		}
		else if (rte->rtekind != RTE_JOIN)
		{
			list_free(relids);
			return false;
		}
	}
	if (nrels < 2)
	{
		list_free(relids);
		return false;
	}
	dw.target_relids = relids;
	use = dim_cte_query_use(w->top, &dw);
	list_free(relids);
	list_free(dw.seen_ctes);
	list_free_deep(dw.seen_uses);
	return use.has_target && !use.solo && use.has_other_scan && use.has_lateral && use.copies >= 2;
}

typedef struct FactQualCheck
{
	Oid			fact_oid;
	List	   *queries;
	Bitmapset  *attnos;
} FactQualCheck;

static bool
collect_fact_qual_vars(Node *n, FactQualCheck *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, Var))
	{
		const Var  *v = (const Var *) n;
		const int	depth = list_length(c->queries);

		if (v->varattno > 0 && (int) v->varlevelsup < depth)
		{
			const Query *q = (const Query *) list_nth(c->queries, depth - 1 - v->varlevelsup);

			if (v->varno > 0 && v->varno <= (Index) list_length(q->rtable))
			{
				const RangeTblEntry *rte = rt_fetch(v->varno, q->rtable);

				if (rte->rtekind == RTE_RELATION && rte->relid == c->fact_oid)
					c->attnos = bms_add_member(c->attnos, v->varattno);
			}
		}
		return false;
	}
	return expression_tree_walker(n, collect_fact_qual_vars, c);
}

static bool
walk_fact_quals(Node *n, FactQualCheck *c)
{
	if (n == NULL)
		return false;
	if (IsA(n, Query))
	{
		Query	   *q = (Query *) n;

		c->queries = lappend(c->queries, q);
		query_tree_walker(q, walk_fact_quals, c, 0);
		c->queries = list_delete_last(c->queries);
		return false;
	}
	if (IsA(n, FromExpr))
	{
		const FromExpr *f = (const FromExpr *) n;

		collect_fact_qual_vars(f->quals, c);
		return walk_fact_quals((Node *) f->fromlist, c);
	}
	if (IsA(n, JoinExpr))
	{
		const JoinExpr *j = (const JoinExpr *) n;

		collect_fact_qual_vars(j->quals, c);
		walk_fact_quals(j->larg, c);
		return walk_fact_quals(j->rarg, c);
	}
	if (IsA(n, RangeTblRef))
		return false;
	return expression_tree_walker(n, walk_fact_quals, c);
}

typedef struct FactRelCollect
{
	const PlannedStmt *stmt;
	List	   *oids;
} FactRelCollect;

static bool
collect_agg_fact_oids(const Plan *p, const void *arg)
{
	FactRelCollect *c = unconstify(FactRelCollect *, (const FactRelCollect *) arg);

	if (IsA(p, CustomScan))
	{
		const CustomScan *cs = (const CustomScan *) p;

		if (sift_has_agg_spec(cs))
		{
			const SiftAggSpec *spec = sift_agg_spec_unpack(cs->custom_private, NULL);

			if (OidIsValid(spec->relid))
				c->oids = list_append_unique_oid(c->oids, IndexGetRelation(spec->relid, false));
		}
		else if (sift_is_scope_scan(cs) && cs->custom_private != NIL)
		{
			const List *scopes = (const List *) linitial(cs->custom_private);

			foreach_ptr(List, scope, scopes)
			{
				const Oid	oid = sift_agg_scope_spec_unpack(scope)->relid;

				if (OidIsValid(oid))
					c->oids = list_append_unique_oid(c->oids, IndexGetRelation(oid, false));
			}
		}
		else if (cs->scan.scanrelid > 0 && sift_is_agg_scan_excl_join_filter(cs) &&
				 cs->scan.scanrelid <= (Index) list_length(c->stmt->rtable))
		{
			const RangeTblEntry *rte = rt_fetch(cs->scan.scanrelid, c->stmt->rtable);

			if (rte->rtekind == RTE_RELATION)
				c->oids = list_append_unique_oid(c->oids, rte->relid);
		}
	}
	return false;
}

typedef struct ShadowRel
{
	const PlannerInfo *root;
	const RelOptInfo *rel;
	RelOptInfo *shadow;
	struct ShadowRel *next;
} ShadowRel;

typedef struct ProbedRel
{
	Oid			relid;
	const RelOptInfo *first_rel;
	ShadowRel  *shadows;
} ProbedRel;

static struct
{
	bool		active;
	get_relation_stats_hook_type prev_hook;
	HTAB	   *probed;
	MemoryContext mcxt;
	const VariableStatData *subquery_vardata;
	const PlannerInfo *subquery_root;
} probes;

static const RelOptInfo *
rel_for_rte(const PlannerInfo *root, const RangeTblEntry *rte)
{
	if (root == NULL || root->simple_rte_array == NULL || root->simple_rel_array == NULL)
		return NULL;
	for (int rti = 1; rti < root->simple_rel_array_size; rti++)
	{
		const RangeTblEntry *entry = root->simple_rte_array[rti];
		const RelOptInfo *rel = root->simple_rel_array[rti];

		if (entry == NULL || rel == NULL)
			continue;
		if (entry == rte)
			return rel;
	}
	return NULL;
}

static bool
rel_has_ordered_index(const RelOptInfo *rel)
{
	if (rel == NULL)
		return false;
	foreach_node(IndexOptInfo, idx, rel->indexlist)
		if (idx->sortopfamily != NULL && idx->indpred == NIL)
			return true;
	return false;
}

static RelOptInfo *
shadow_rel_for(ProbedRel *pr, const PlannerInfo *root, const RelOptInfo *rel)
{
	for (ShadowRel *s = pr->shadows; s != NULL; s = s->next)
		if (s->root == root && s->rel == rel)
		{
			/*
			 * Refresh mutable planner fields (notably rel->rows, populated
			 * after the first examine_variable() call inside
			 * set_baserel_size_estimates()) while keeping the same shadow
			 * pointer and stripped indexlist.
			 */
			List	   *indexlist = s->shadow->indexlist;

			*s->shadow = *rel;
			s->shadow->indexlist = indexlist;
			return s->shadow;
		}

	MemoryContext old = MemoryContextSwitchTo(probes.mcxt);
	RelOptInfo *shadow = palloc_object(RelOptInfo);

	*shadow = *rel;
	shadow->indexlist = NIL;
	foreach_node(IndexOptInfo, idx, rel->indexlist)
		if (idx->unique && idx->nkeycolumns == 1 && idx->indpred == NIL)
		{
			IndexOptInfo *u = palloc_object(IndexOptInfo);
			int		   *key = palloc_object(int);

			*u = *idx;
			*key = idx->indexkeys[0];
			u->indexkeys = key;
			u->sortopfamily = NULL;
			u->hypothetical = true;
			shadow->indexlist = lappend(shadow->indexlist, u);
		}
	ShadowRel  *entry = palloc_object(ShadowRel);

	entry->root = root;
	entry->rel = rel;
	entry->shadow = shadow;
	entry->next = pr->shadows;
	pr->shadows = entry;
	MemoryContextSwitchTo(old);
	return shadow;
}

/*
 * get_actual_variable_range() re-descends the same ordered index for every inlined
 * UNION ALL arm. The first RelOptInfo probes normally; later RelOptInfos of the same
 * relation share one shadow RelOptInfo across all their columns (preserving single-column
 * unique indexes with sortopfamily cleared) so RelOptInfo-identity checks in
 * estimate_num_groups() stay intact without re-descending ordered indexes.
 *
 * Callers like brincostestimate() pass an uninitialized VariableStatData as an
 * out-parameter, so resolve the RelOptInfo from root rather than reading vardata->rel.
 * When examine_simple_variable() recurses from an outer RTE_SUBQUERY / RTE_CTE into
 * its subroot, vardata->rel must remain the outer query's RelOptInfo (whose indexlist
 * is already NIL); overwriting it with a subroot shadow breaks get_actual_variable_range()
 * in the outer root.
 */
static bool
probe_once_stats_hook(PlannerInfo *root, RangeTblEntry *rte, AttrNumber attnum, VariableStatData *vardata)
{
	if (probes.prev_hook != NULL && probes.prev_hook(root, rte, attnum, vardata))
		return true;
	if ((rte->rtekind == RTE_SUBQUERY && !rte->inh) ||
		(rte->rtekind == RTE_CTE && !rte->self_reference))
	{
		probes.subquery_vardata = vardata;
		probes.subquery_root = root;
		return false;
	}
	bool		from_subquery = (vardata == probes.subquery_vardata && root != probes.subquery_root);

	probes.subquery_vardata = NULL;
	probes.subquery_root = NULL;
	if (from_subquery || rte->rtekind != RTE_RELATION || attnum <= 0)
		return false;
	const RelOptInfo *rel = rel_for_rte(root, rte);

	if (!rel_has_ordered_index(rel))
		return false;
	bool		found;
	ProbedRel  *pr = hash_search(probes.probed, &rte->relid, HASH_ENTER, &found);

	if (!found)
	{
		pr->first_rel = rel;
		pr->shadows = NULL;
	}
	if (pr->first_rel == rel)
		return false;

	if (vardata->rel == rel)
		vardata->rel = shadow_rel_for(pr, root, rel);
	vardata->statsTuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid),
										  Int16GetDatum(attnum), BoolGetDatum(rte->inh));
	vardata->freefunc = NULL;
	vardata->acl_ok = false;
	if (!HeapTupleIsValid(vardata->statsTuple))
		return true;
	vardata->freefunc = ReleaseSysCache;
	vardata->acl_ok = rte->securityQuals == NIL &&
		(pg_class_aclcheck(rte->relid, GetUserId(), ACL_SELECT) == ACLCHECK_OK ||
		 pg_attribute_aclcheck(rte->relid, attnum, GetUserId(), ACL_SELECT) == ACLCHECK_OK);
	return true;
}

bool
sift_cte_probe_once_begin(void)
{
	if (probes.active)
		return false;
	probes.active = true;
	probes.prev_hook = get_relation_stats_hook;
	probes.mcxt = CurrentMemoryContext;
	probes.subquery_vardata = NULL;
	probes.subquery_root = NULL;
	probes.probed = hash_create("sift cte probed columns", 16,
								&(HASHCTL) {.keysize = sizeof(Oid), .entrysize = sizeof(ProbedRel), .hcxt = CurrentMemoryContext},
								HASH_ELEM | HASH_BLOBS | HASH_CONTEXT);
	get_relation_stats_hook = probe_once_stats_hook;
	return true;
}

bool
sift_cte_probe_once_open(void)
{
	return probes.active;
}

void
sift_cte_probe_once_end(bool opened_before)
{
	if (opened_before || !probes.active)
		return;
	get_relation_stats_hook = probes.prev_hook;
	probes.active = false;
	probes.probed = NULL;
	probes.mcxt = NULL;
	probes.subquery_vardata = NULL;
	probes.subquery_root = NULL;
}

bool
sift_cte_fact_has_competing_index(const PlannedStmt *stmt, const Query *parse)
{
	FactRelCollect fc = {.stmt = stmt, .oids = NIL};
	bool		competing = false;

	sift_agg_stmt_has_node(stmt, collect_agg_fact_oids, &fc);
	if (fc.oids == NIL)
		return true;
	foreach_oid(relid, fc.oids)
	{
		Relation	rel = table_open(relid, AccessShareLock);
		List	   *indexes = RelationGetIndexList(rel);
		FactQualCheck qc = {.fact_oid = relid, .queries = NIL, .attnos = NULL};
		bool		checked_quals = false;

		foreach_oid(idxoid, indexes)
		{
			Relation	ir = index_open(idxoid, AccessShareLock);

			if (ir->rd_index->indisvalid && ir->rd_rel->relam < FirstNormalObjectId &&
				ir->rd_index->indnatts > 0)
			{
				const AttrNumber lead = ir->rd_index->indkey.values[0];

				if (lead == 0)
					competing = true;
				else
				{
					if (!checked_quals)
					{
						walk_fact_quals((Node *) unconstify(Query *, parse), &qc);
						checked_quals = true;
					}
					if (bms_is_member(lead, qc.attnos))
						competing = true;
				}
			}
			index_close(ir, NoLock);
			if (competing)
				break;
		}
		bms_free(qc.attnos);
		list_free(indexes);
		table_close(rel, NoLock);
		if (competing)
			break;
	}
	list_free(fc.oids);
	return competing;
}
