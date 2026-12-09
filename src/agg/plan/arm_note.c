/*
 * agg/plan/arm_note.c - for EXPLAIN (SIFT), what the price of a path of the aggregate was made of (agg/refuse.h sift_agg_arm_cost_note): the index, the granules and rows the scan reads, the
 * share of the rows the join keeps by the lead key, the share of the granules it reads, and why the scope route of its join keeps every granule
 */
#include "postgres.h"

#include <math.h>

#include "lib/stringinfo.h"
#include "nodes/pathnodes.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"

#include "agg/cost/card.h"
#include "agg/plan/int.h"
#include "agg/plan/part.h"
#include "agg/plan_id.h"
#include "agg/refuse.h"
#include "agg/scope/route.h"

typedef struct NormalRel
{
	const RelOptInfo *rel;
	double		cost;
} NormalRel;

static List *normal_rels;
static MemoryContext normal_cx;

static void
normal_rels_reset(void *arg)
{
	if (normal_cx == arg)
	{
		normal_rels = NIL;
		normal_cx = NULL;
	}
}

bool
sift_agg_path_is_agg(const Path *p)
{
	while (IsA(p, ProjectionPath) || IsA(p, GatherPath) || IsA(p, GatherMergePath))
		p = IsA(p, ProjectionPath) ? ((const ProjectionPath *) p)->subpath :
			IsA(p, GatherPath) ? ((const GatherPath *) p)->subpath :
			((const GatherMergePath *) p)->subpath;
	return IsA(p, CustomPath) && sift_is_agg_path((const CustomPath *) p);
}

static double
pathlist_normal_cost(const RelOptInfo *rel, double k)
{
	double		c = -1;

	foreach_ptr(Path, path, rel->pathlist)
	{
		const double at_k = k < 0 ? path->total_cost : path->startup_cost + (path->total_cost - path->startup_cost) * Min(1.0, k / Max(path->rows, 1.0));

		if (!sift_agg_path_is_agg(path) && (c < 0 || at_k < c))
			c = at_k;
	}
	return c;
}

void
sift_agg_note_normal(const RelOptInfo *rel)
{
	double		c;
	MemoryContext cx,
				old;
	NormalRel  *nr;

	if (!sift_agg_arms_noted())
		return;
	c = pathlist_normal_cost(rel, -1);
	if (c < 0)
		return;
	cx = GetMemoryChunkContext(unconstify(RelOptInfo *, rel));
	if (cx != normal_cx)
	{
		MemoryContextCallback *cb = MemoryContextAlloc(cx, sizeof(*cb));

		normal_rels = NIL;
		normal_cx = cx;
		*cb = (MemoryContextCallback) {.func = normal_rels_reset,.arg = cx};
		MemoryContextRegisterResetCallback(cx, cb);
	}
	foreach_ptr(NormalRel, x, normal_rels)
		if (x->rel == rel)
		{
			x->cost = Min(x->cost, c);
			return;
		}
	old = MemoryContextSwitchTo(cx);
	nr = palloc(sizeof(NormalRel));
	*nr = (NormalRel) {.rel = rel,.cost = c};
	normal_rels = lappend(normal_rels, nr);
	MemoryContextSwitchTo(old);
}

double
sift_agg_normal_cost(const RelOptInfo *rel, double k)
{
	double		c = pathlist_normal_cost(rel, k);

	if (c < 0 && k < 0 && sift_agg_arms_noted())
		foreach_ptr(NormalRel, x, normal_rels)
			if (x->rel == rel)
				return x->cost;
	return c;
}

/* the share of the granules the scan reads, priced as the path was without pricing the share of its route first, which the plan would keep */
static double
kept_share(const AggPlan *p, double join_rows)
{
	SiftAggScopeRoute *r = p->spec.route;
	const double share = r != NULL ? r->share : -1.0;
	const double kept = sift_agg_plan_read_share(p, join_rows);

	if (r != NULL)
		r->share = share;
	return kept;
}

/* why the route of the join keeps every granule: the share it priced, or why the plan took none */
static const char *
route_why(const AggPlan *p, double join_rows)
{
	const SiftAggScopeRoute *r = p->spec.route;

	if (r == NULL)
		return p->route_why;
	(void) sift_agg_scope_route_share_summary(p->ops, p->relid, r->summary_oid, r->ord, r->keys, r->member_col, Min(join_rows / Max(p->rel->rows, 1.0), 1.0));
	return sift_agg_scope_route_why();
}

void
sift_agg_arm_plan_note(const char *arm, const AggPlan *p, double scan, double groups, double join_rows)
{
	StringInfoData b;
	const char *why;

	if (!sift_agg_arms_noted())
		return;
	initStringInfo(&b);
	if (p->index != NULL && !p->is_table && p->part_leaves == NIL)
	{
		const SiftAggAggPrice price = sift_agg_agg_price(p->root, p->rel, p->index, &p->spec, groups);

		appendStringInfo(&b, "idx=%s, granules_est=%.0f, rows_in_units=%.0f, ", get_rel_name(p->index->indexoid), ceil(price.rows_in_units / Max(price.granule_rows, 1.0)),
						 price.rows_in_units);
	}
	if (p->spec.key_runs > 0)
		appendStringInfo(&b, "key_share=%.3f, ", p->spec.key_share);
	appendStringInfo(&b, "kept_share=%.3f", kept_share(p, join_rows));
	if ((why = route_why(p, join_rows)) != NULL)
		appendStringInfo(&b, ", scope_route rejected: %s", why);
	sift_agg_arm_cost_note(arm, scan, b.data);
	pfree(b.data);
}
