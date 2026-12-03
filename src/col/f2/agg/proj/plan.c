/*
 * col/f2/agg/proj/plan.c - Exposes READY SIFT_PROJ_AGG projections directly to the
 * PostgreSQL planner cost model via create_upper_paths_hook, computing projection-scaled
 * CustomPath costs BEFORE calling add_path() without modifying src/agg/.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/relation.h"
#include "access/table.h"
#include "nodes/extensible.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/planner.h"
#include "utils/snapmgr.h"

#include "agg/engine.h"
#include "col/f2/agg/proj/plan.h"
#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/exec.h"
#include "col/f2/agg/proj/key.h"
#include "col/f2/agg/proj/pred.h"
#include "col/f2/proj/proj.h"
#include "col/f2/store/store.h"
#include "core/memtrack.h"

static create_upper_paths_hook_type prev_upper_paths_hook = NULL;

/* Compute projection cost ratio for a Sift Aggregate CustomPath; returns false if no cheaper projection applies. */
static bool
proj_agg_cost_ratio(const CustomPath *cp, double *ratio_out)
{
	SiftAggSpec *spec;
	Relation	rel = NULL;
	Relation	heap = NULL;
	SiftF2Store *store;
	MemoryContext cx,
				old;
	SiftAggProjHost h = {0};
	SiftAggProjQuery q;
	SiftAggProjCtx c;
	SiftAggProjChoice ch;
	SiftProjSpecPred spreds[SAGG_P_MAX];
	int			nspreds = 0;
	bool		found = false;

	if (cp->methods == NULL || cp->methods->CustomName == NULL ||
		strcmp(cp->methods->CustomName, "Sift Aggregate") != 0 ||
		cp->custom_private == NIL || !ActiveSnapshotSet())
		return false;
	cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg proj plan");
	old = MemoryContextSwitchTo(cx);
	spec = sift_agg_spec_unpack(linitial(cp->custom_private), NULL);
	if (spec == NULL || spec->proj != NULL || spec->rows || spec->nparts > 0 || spec->ext != NULL || !OidIsValid(spec->relid))
		goto done;
	rel = spec->is_table ? table_open(spec->relid, AccessShareLock) : index_open(spec->relid, AccessShareLock);
	if (!sift_proj_relation_has(rel))
		goto done;
	if (!spec->is_table)
		heap = table_open(rel->rd_index->indrelid, AccessShareLock);
	store = sift_f2_store_open(rel);
	if (spec->indexqual != NIL &&
		!sift_agg_proj_preds_of_quals(store, rel, spec->indexqual, spreds, SAGG_P_MAX, &nspreds, cx))
		goto done;
	h.rel = rel;
	h.heap = heap;
	h.store = store;
	h.snap = GetActiveSnapshot();
	h.preds = nspreds > 0 ? sift_proj_compile_preds(cx, spreds, nspreds) : NULL;
	h.npreds = nspreds;
	if (!sift_agg_proj_query_of(&h, spec, &q) || !sift_agg_proj_ctx_open_ro(&c, &h, SIFT_PROJ_AGG))
		goto done;
	ch = sift_agg_proj_ctx_choose(&c, &q);
	if (ch.cand >= 0 && ch.base_cost > 0.0 && ch.cost < ch.base_cost)
	{
		double		ratio = ch.cost / ch.base_cost;

		if (ratio < 0.01)
			ratio = 0.01;
		else if (ratio > 0.99)
			ratio = 0.99;
		*ratio_out = ratio;
		found = true;
	}
done:
	if (heap != NULL)
		table_close(heap, NoLock);
	if (rel != NULL)
	{
		if (spec->is_table)
			table_close(rel, NoLock);
		else
			index_close(rel, NoLock);
	}
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return found;
}

static void
agg_proj_upper_paths(PlannerInfo *root, UpperRelationKind stage, RelOptInfo *input_rel, RelOptInfo *output_rel, void *extra)
{
	List	   *new_paths = NIL;

	if (prev_upper_paths_hook != NULL)
		prev_upper_paths_hook(root, stage, input_rel, output_rel, extra);
	if (stage != UPPERREL_GROUP_AGG || output_rel == NULL || output_rel->pathlist == NIL)
		return;
	foreach_ptr(Path, path, output_rel->pathlist)
	{
		double		ratio = 1.0;

		if (IsA(path, CustomPath) && proj_agg_cost_ratio((const CustomPath *) path, &ratio))
		{
			CustomPath *src = (CustomPath *) path;
			CustomPath *ncp = makeNode(CustomPath);

			*ncp = *src;
			/* Compute startup_cost and total_cost BEFORE add_path(); never mutate an already-added path in place */
			ncp->path.startup_cost = src->path.startup_cost * ratio;
			ncp->path.total_cost = Max(ncp->path.startup_cost, src->path.total_cost * ratio);
			new_paths = lappend(new_paths, ncp);
		}
	}
	if (new_paths != NIL)
	{
		foreach_ptr(Path, np, new_paths)
			add_path(output_rel, np);
		list_free(new_paths);
		if (output_rel->cheapest_total_path != NULL)
			set_cheapest(output_rel);
	}
}

void
sift_agg_proj_agg_plan_init(void)
{
	prev_upper_paths_hook = create_upper_paths_hook;
	create_upper_paths_hook = agg_proj_upper_paths;
}
