#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "access/xact.h"
#include "optimizer/optimizer.h"
#include "parser/parsetree.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "agg/plan/part.h"
#include "agg/refuse.h"
#include "agg/scope/scope.h"
#include "core/catalog.h"
#include "core/derived.h"

static bool
null_predicate(const Node *n)
{
	return IsA(n, NullTest) && ((const NullTest *) n)->nulltesttype == IS_NULL && !((const NullTest *) n)->argisrow && IsA(((const NullTest *) n)->arg, Var);
}

static Oid
scope_table_oid(const ScopePlan *p)
{
	return planner_rt_fetch(p->leaf == NULL ? p->fact->relid : p->leaf->relid, p->root)->relid;
}

void
sift_agg_scope_open(ScopePlan *p)
{
	const Oid	relid = p->index == NULL ? scope_table_oid(p) : p->index->indexoid;
	SiftStoreSchema sch;

	if (p->index == NULL && p->table_opfamily == NULL && p->ops->schema(relid, true, &sch))
		p->table_opfamily = sch.att_opfamily;
	p->irel = relation_open(relid, AccessShareLock);
	p->summary = p->summary_index != NULL ? index_open(p->summary_index->indexoid, AccessShareLock) : NULL;
}

/* A table of the format whose summary is current: its own versions decide the rows, so nothing is asked of track_changes or of a stale flag */
bool
sift_agg_scope_table_usable(ScopePlan *p)
{
	const Oid	relid = scope_table_oid(p);
	Relation	rel;
	bool		ok;

	if ((p->ops = sift_store_ops_for_oid(relid, true)) == NULL || p->ops->scope != p->scope)
		return false;
	rel = table_open(relid, AccessShareLock);
	ok = p->scope->readable(rel);
	table_close(rel, NoLock);
	return ok;
}

/* An index of the format over every row of the facts whose summary is current */
bool
sift_agg_scope_index_usable(ScopePlan *p, const IndexOptInfo *ix)
{
	Relation	irel;
	bool		ok;

	if ((ix->indpred != NIL && !ix->predOK) || ix->hypothetical || !sift_store_ops_may_own(ix->relam, false) || (p->ops = sift_store_ops_for_oid(ix->indexoid, false)) == NULL || p->ops->scope != p->scope)
		return false;
	foreach_ptr(Node, pred, ix->indpred)
		if (!null_predicate(pred))
			return false;
	irel = index_open(ix->indexoid, AccessShareLock);
	ok = p->scope->readable(irel);
	index_close(irel, NoLock);
	return ok;
}

void
sift_agg_scope_close(ScopePlan *p)
{
	if (p->summary != NULL)
		index_close(p->summary, NoLock);
	relation_close(p->irel, NoLock);
}

int
sift_agg_scope_count(const ScopePlan *p)
{
	return p->summary != NULL ? 1 : p->scope->nscopes(p->irel);
}

static bool
refuse_scope_index(IndexOptInfo *ix, AggRefusal why)
{
	if (sift_agg_arms_noted())
	{
		SiftRefusalCandidate cand = {.indexoid = ix->indexoid, .amoid = ix->relam, .cube_ordinal = -1, .coverage = -1.0, .linked_ratio = -1.0};

		sift_agg_arm_candidate_refused("sift_scope", &cand, why, get_rel_name(ix->indexoid), false);
	}
	return false;
}

bool
sift_agg_scope_candidate(ScopePlan *p, RelOptInfo *rel, IndexOptInfo *ix)
{
	IndexOptInfo *base = ix;

	p->summary_index = NULL;
	if (ix->relam == sift_catalog()->scope_am)
	{
		Oid			oid;
		Relation	heap;
		Relation	base_rel;
		SiftScopeReadiness status;

		if (p->scope->derived_layout == NULL || ix->hypothetical)
			return false;
		if (ix->indpred != NIL && !ix->predOK)
			return refuse_scope_index(ix, AGG_REFUSE_PREDICATE);
		heap = table_open(scope_table_oid(p), AccessShareLock);
		oid = sift_derived_plan_base_oid(heap, ix->indexoid);
		table_close(heap, NoLock);
		if (!OidIsValid(oid))
			return refuse_scope_index(ix, AGG_REFUSE_DETACHED);
		base = NULL;
		if (oid != scope_table_oid(p))
		{
			foreach_node(IndexOptInfo, candidate, rel->indexlist)
				if (candidate->indexoid == oid && (candidate->indpred == NIL || candidate->predOK))
				{
					base = candidate;
					break;
				}
			if (base == NULL)
				return refuse_scope_index(ix, AGG_REFUSE_PREDICATE);
		}
		p->ops = sift_store_ops_for_oid(oid, base == NULL);
		if (p->ops == NULL || p->ops->scope != p->scope)
			return false;
		base_rel = relation_open(oid, AccessShareLock);
		if (p->scope->derived_readiness != NULL)
		{
			Relation	summary_rel = index_open(ix->indexoid, AccessShareLock);

			status = p->scope->derived_readiness(base_rel, summary_rel, GetActiveSnapshot());
			index_close(summary_rel, NoLock);
		}
		else
			status = p->scope->readiness(base_rel, GetActiveSnapshot());
		relation_close(base_rel, NoLock);
		switch (status)
		{
			case SIFT_SCOPE_READY:
				break;
			case SIFT_SCOPE_STALE:
				return refuse_scope_index(ix, AGG_REFUSE_STALE);
			case SIFT_SCOPE_SERIALIZABLE:
				return refuse_scope_index(ix, AGG_REFUSE_SERIALIZABLE);
			case SIFT_SCOPE_TRACKING_UNSEALED:
				return refuse_scope_index(ix, AGG_REFUSE_TRACKING_UNSEALED);
			case SIFT_SCOPE_SNAPSHOT:
				return refuse_scope_index(ix, AGG_REFUSE_SNAPSHOT);
			case SIFT_SCOPE_STAGED:
				return refuse_scope_index(ix, AGG_REFUSE_STAGED);
		}
		p->summary_index = p->leaf != NULL ? sift_agg_index_as_parent(p->root, p->leaf, p->fact->relid, ix) : ix;
		if (p->summary_index == NULL)
			return false;
	}
	else if (!sift_agg_scope_index_usable(p, ix))
		return false;
	p->leaf_index = base;
	p->index = base != NULL && p->leaf != NULL ? sift_agg_index_as_parent(p->root, p->leaf, p->fact->relid, base) : base;
	return base == NULL || p->index != NULL;
}
