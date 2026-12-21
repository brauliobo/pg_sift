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

typedef struct ProbedKey
{
	Oid			relid;
	int32		attnum;
} ProbedKey;

typedef struct ProbedCol
{
	ProbedKey	key;
	const PlannerInfo *first_root;
} ProbedCol;

static struct
{
	bool		active;
	get_relation_stats_hook_type prev_hook;
	HTAB	   *probed;
} probes;

static bool
rel_has_ordered_index_on(const RelOptInfo *rel, AttrNumber attnum)
{
	if (rel == NULL)
		return false;
	foreach_node(IndexOptInfo, idx, rel->indexlist)
		if (idx->sortopfamily != NULL && idx->indpred == NIL && idx->indexkeys[0] == attnum)
			return true;
	return false;
}

/*
 * get_actual_variable_range() re-descends the same ordered index for every inlined
 * UNION ALL arm. The first arm probes; later arms read pg_statistic through a copy
 * of the rel without indexes, so histogram and ndistinct estimates stay intact.
 */
static bool
probe_once_stats_hook(PlannerInfo *root, RangeTblEntry *rte, AttrNumber attnum, VariableStatData *vardata)
{
	if (probes.prev_hook != NULL && probes.prev_hook(root, rte, attnum, vardata))
		return true;
	if (rte->rtekind != RTE_RELATION || attnum <= 0 || !rel_has_ordered_index_on(vardata->rel, attnum))
		return false;
	const ProbedKey key = {rte->relid, attnum};
	bool		found;
	ProbedCol  *pc = hash_search(probes.probed, &key, HASH_ENTER, &found);

	if (!found)
		pc->first_root = root;
	if (pc->first_root == root)
		return false;

	RelOptInfo *shadow = palloc_object(RelOptInfo);

	*shadow = *vardata->rel;
	shadow->indexlist = NIL;
	vardata->rel = shadow;
	vardata->statsTuple = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(rte->relid),
										  Int16GetDatum(attnum), BoolGetDatum(rte->inh));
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
	probes.probed = hash_create("sift cte probed columns", 16,
								&(HASHCTL) {.keysize = sizeof(ProbedKey), .entrysize = sizeof(ProbedCol), .hcxt = CurrentMemoryContext},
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
}

