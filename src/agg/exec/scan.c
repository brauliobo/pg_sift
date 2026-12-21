/*
 * agg/exec/scan.c - the scan of the sources of the executor node of Sift Aggregate (agg/exec.c) into its groups: the index, each live partition, the fact table of a star join or of an unnest.
 */
#include "postgres.h"

#include <math.h>

#include "catalog/pg_type_d.h"
#include "executor/executor.h"

#include "agg/plan_id.h"
#include "agg/exec/int.h"
#include "agg/open_scan.h"
#include "agg/qual/qual.h"
#include "agg/scope/route.h"
#include "agg/unnest/cells_two.h"
#include "core/memtrack.h"

/* The hits of the text query of the plan, NULL without one: opened for one scan of the index and closed with it (each pass of a star join reads them again) */
SiftAggText *
exec_text_begin(const SiftAggState *st)
{
	return OidIsValid(st->spec->text_indexoid) ? sift_agg_text_open(st->spec, st->sources[0].heap, st->css.ss.ps.state->es_snapshot, CurrentMemoryContext) : NULL;
}

void
exec_text_end(SiftAggText *text)
{
	if (text != NULL)
		sift_agg_text_close(text);
}

static void
scan_with_text(SiftAggState *st, const SiftAggScanSrc *src, Snapshot snap, SiftAggStarRun *star)
{
	SiftAggText *text = exec_text_begin(st);

	src->ops->zone->scan_run(src->spec, st->group, src->heap, src->index, src->keys, src->nkeys, snap, st->gpu.skip, st->gpu.nskip, src->router, &st->stats, star,
						 text ? sift_agg_text_chunk : NULL, text);
	exec_text_end(text);
}

static void
scan_table_with_text(SiftAggState *st, const SiftAggScanSrc *src, Snapshot snap, SiftAggStarRun *star)
{
	SiftAggText *text = exec_text_begin(st);

	src->ops->zone->scan_table(src->spec, st->group, src->heap, src->quals, snap, st->gpu.skip, st->gpu.nskip, &st->stats, star,
							   text ? sift_agg_text_chunk : NULL, text);
	exec_text_end(text);
}

/* The unnest of an array column: the elements the index or the table keeps */
static void
agg_scan_unnest(SiftAggState *st, const SiftAggScanSrc *src, ScanKey keys, int nkeys, Snapshot snap)
{
	src->ops->jsonb->unnest_run(src->spec, st->group, src->heap, src->index, keys, nkeys, snap, src->router, &st->stats, st->star);
}

/* The counts of the dimensions EXPLAIN shows, kept before their tables are freed */
void
exec_star_finish(SiftAggState *st)
{
	st->star_passes = sift_agg_star_passes(st->star);
	st->star_shared = sift_agg_star_shared(st->star);
	sift_agg_star_close(st->star);
}

static bool
has_count_rows(const SiftAggSpec *spec)
{
	bool		found = false;

	for (int j = 0; j < spec->naggs && !found; j++)
		found = spec->agg[j].kind == SAGG_COUNT_ROWS;
	return found;
}

static SiftAggSpec *
rewrite_count_rows_spec(const SiftAggSpec *src, MemoryContext cx)
{
	SiftAggSpec *copy = MemoryContextAlloc(cx, sizeof(SiftAggSpec));
	SiftAggCall *aggs = MemoryContextAlloc(cx, Max(src->naggs, 1) * sizeof(SiftAggCall));

	*copy = *src;
	memcpy(aggs, src->agg, Max(src->naggs, 1) * sizeof(SiftAggCall));
	for (int j = 0; j < copy->naggs; j++)
		if (aggs[j].kind == SAGG_COUNT_ROWS)
			aggs[j].kind = SAGG_COUNT_DISTINCT;
	copy->agg = aggs;
	return copy;
}

/* One scan of a source of the node (a partition of a partitioned table is one each) in a context of its own: what the scan sets up leaves with it, not with the groups */
static void
agg_scan_source(SiftAggState *st, const SiftAggScanSrc *src, Snapshot snap, bool count_distinct)
{
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg source");
	MemoryContext old = MemoryContextSwitchTo(cx);
	const bool	unnest = st->spec->ext != NULL && st->spec->ext->unnest;
	SiftAggScanSrc pass = *src;
	SiftAggSpec *spec;

	if (st->gpu.cpu_rows != NULL || (count_distinct && has_count_rows(src->spec)))
	{
		spec = count_distinct ? rewrite_count_rows_spec(src->spec, cx) : memcpy(palloc(sizeof(*spec)), src->spec, sizeof(*spec));
		if (st->gpu.cpu_rows != NULL)
			spec->cpu_rows = st->gpu.cpu_rows;
		pass.spec = spec;
	}
	if (st->star != NULL && src->index != NULL)
		pass.keys = sift_agg_star_scan_keys(st->star, src->index, src->keys, unnest ? 0 : src->nkeys, src->ops->zone->in_keys_max, &pass.nkeys);
	else if (unnest)
		pass.nkeys = 0;
	if (unnest)
		agg_scan_unnest(st, &pass, pass.keys, pass.nkeys, snap);
	else if (src->ops->zone == NULL)
		sift_agg_open_scan_run(pass.spec, st->group, src->ops, st->css.ss.ps.state, src->heap, src->index, &st->stats);
	else if (src->index == NULL)
		scan_table_with_text(st, &pass, snap, st->star);
	else
		scan_with_text(st, &pass, snap, st->star);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
}

/* Even before dividing each squared deviation by N * (N - 1), inputs bounded
 * by 2^400 and a count bounded by 2^63 leave room for every square and their
 * sum in float8. The store can bound every filtered subset by its zones. */
static bool
filtered_path_avg_safe(const SiftAggScanSrc *src, Snapshot snap, int path_avgs)
{
	const SiftAggSpec *spec = src->spec;
	MemoryContext cx = sift_mem_allocset_create(CurrentMemoryContext, "sift avg bounds");
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggSpec *probe = palloc(sizeof(*probe));
	SiftAggCall *aggs = palloc(2 * path_avgs * sizeof(*aggs));
	SiftAggScanStats stats = {0};
	SiftAggGroup *group;
	Datum	   *values;
	bool	   *nulls;
	bool		safe = true;
	int			n = 0;

	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_path_avg_needs_check(&spec->agg[j]))
		{
			const SiftAggCall *a = &spec->agg[j];

			aggs[n++] = (SiftAggCall) {.kind = SAGG_MIN,.arg = a->arg,.restype = FLOAT8OID,.fclause = a->fclause};
			aggs[n++] = (SiftAggCall) {.kind = SAGG_MAX,.arg = a->arg,.restype = FLOAT8OID,.fclause = a->fclause};
		}
	*probe = *spec;
	probe->agg = aggs;
	probe->naggs = n;
	probe->nkeys = probe->nbins = probe->nsets = probe->ntopk = probe->nord = probe->topk = probe->lock_k = 0;
	probe->par_strategy = probe->par_workers = 0;
	probe->constant_groups = probe->affine = false;
	probe->nfuncs = 0;
	probe->genref = NIL;
	values = palloc(n * sizeof(*values));
	nulls = palloc(n * sizeof(*nulls));
	group = sift_agg_group_new(probe, cx, NULL);
	if (src->index == NULL)
		src->ops->zone->scan_table(probe, group, src->heap, src->quals, snap, NULL, 0, &stats, NULL, NULL, NULL);
	else
		src->ops->zone->scan_run(probe, group, src->heap, src->index, src->keys, src->nkeys, snap, NULL, 0,
							 src->router, &stats, NULL, NULL, NULL);
	sift_agg_group_finish(group);
	SIFT_INVARIANT(sift_agg_group_next(group, values, nulls), "the average bounds have no row");
	for (int j = 0; j < n; j++)
		safe &= nulls[j] || fabs(DatumGetFloat8(values[j])) <= 0x1p400;
	sift_agg_group_free(group);
	MemoryContextSwitchTo(old);
	MemoryContextDelete(cx);
	return safe;
}

static bool
path_avg_source_safe(const SiftAggScanSrc *src, Snapshot snap, int path_avgs)
{
	const bool	is_table = src->index == NULL;
	const SiftAggSpec *spec = src->spec;
	Bitmapset  *paths = NULL;
	bool		bounded;

	for (int j = 0; j < spec->naggs; j++)
		if (sift_agg_path_avg_needs_check(&spec->agg[j]))
			paths = bms_add_member(paths, spec->agg[j].arg.jleaf - 1);
	bounded = src->ops->jsonb->float8_paths_bounded(is_table ? src->heap : src->index, is_table, paths, 0x1p400);
	bms_free(paths);
	return bounded || (spec->ext == NULL && filtered_path_avg_safe(src, snap, path_avgs));
}

bool
exec_agg_path_avgs_ok(SiftAggState *st, Snapshot snap)
{
	if (!st->path_avgs_checked)
	{
		bool		safe = true;

		for (int k = 0; safe && k < st->nsources; k++)
			safe = path_avg_source_safe(&st->sources[k], snap, st->path_avgs);
		st->path_avgs_unsafe = !safe;
		st->path_avgs_checked = true;
	}
	return !st->path_avgs_unsafe;
}

void
exec_agg_use_postgres(SiftAggState *st)
{
	CustomScanState *node = &st->css;
	const CustomScan *plan = (const CustomScan *) node->ss.ps.plan;

	if (st->par != NULL || st->spec->ext != NULL)
	{
		if (st->pg_fallback == NULL)
			st->pg_fallback = ExecInitNode(llast(plan->custom_plans), node->ss.ps.state, st->eflags);
		st->fallback = st->pg_fallback;
		return;
	}
	if (node->custom_ps == NIL)
		node->custom_ps = list_make1(ExecInitNode(llast(plan->custom_plans), node->ss.ps.state, st->eflags));
	st->fallback = linitial(node->custom_ps);
}

/* The scans of the fact table of a join or an unnest: once for each pass of the dimensions of a star join (one when they all fit work_mem), each pass reading every source */
static void
agg_scan_ext(SiftAggState *st, Snapshot snap, SiftStarOpen pass0, bool count_distinct)
{
	SiftStarOpen open = pass0;
	uint32		pass = 1;

	if (st->spec->ext->unnest && st->star == NULL)
	{
		for (int k = 0; k < st->nsources; k++)
			agg_scan_source(st, &st->sources[k], snap, false);
		return;
	}
	while (open != SSO_DONE)
	{
		for (int k = 0; open == SSO_SCAN && k < st->nsources; k++)
			agg_scan_source(st, &st->sources[k], snap, count_distinct);
		open = sift_agg_star_open(st->star, pass++, st->nsources);
	}
	exec_star_finish(st);
}

void
exec_agg_scan(SiftAggState *st, Snapshot snap)
{
	TupleDesc	desc = st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor;
	const SiftAggSpec *spec = st->spec;
	SiftStarOpen pass0 = SSO_DONE;

	if (spec->ext != NULL && st->star != NULL)
	{
		const int	defer = sift_agg_two_dim_deferred(spec, st->sources != NULL ? st->nsources : 0);

		if (st->star_preopened)
		{
			st->star_preopened = false;
			pass0 = SSO_SCAN;
		}
		else
		{
			pass0 = defer >= 0
				? sift_agg_star_open_deferred(st->star, st->sources != NULL ? st->nsources : 1, defer)
				: sift_agg_star_open(st->star, 0, st->nsources);
		}
		if (pass0 == SSO_SCAN)
			sift_agg_scope_route_bind_star(st->spec, st->sources, st->nsources, st->star, snap, st->css.ss.ps.state->es_query_cxt);
		else
			sift_agg_scope_route_clear_star(st->spec, st->sources, st->nsources);
		if (pass0 != SSO_DONE && !sift_agg_star_one_pass(st->star))
		{
			st->star_multipass = true;
			if (has_count_rows(spec))
				spec = rewrite_count_rows_spec(spec, st->gcx);
		}
	}
	if (spec->nparts == 0 && spec->ext == NULL && !OidIsValid(spec->text_indexoid))
		st->group = sift_agg_gpu_agg(spec, st->sources[0].heap, st->sources[0].index, snap, st->css.ss.ps.plan->plan_rows, st->css.ss.ps.qual != NULL, st->gcx, desc, &st->gpu);
	if (spec->part_finish)
		st->pcx = sift_mem_allocset_create(st->gcx, "sift agg partition groups");
	if (st->group == NULL)
		st->group = sift_agg_group_new(spec, spec->part_finish ? st->pcx : st->gcx, desc);
	sift_agg_group_set_budget(st->group, st->exec_budget);
	if (spec->ext != NULL)
		agg_scan_ext(st, snap, pass0, spec != st->spec);
	else if (spec->part_finish || st->gpu.nskip > 0 || st->gpu.cpu_rows != NULL || !sift_agg_dist_sweep(&st->group, st->gcx, spec, st->sources, st->nsources, snap, &st->stats, desc))
		for (int k = 0; k < (spec->part_finish ? Min(1, st->nsources) : st->nsources); k++)
			agg_scan_source(st, &st->sources[k], snap, false);
	sift_agg_group_finish(st->group);
}

/* The groups of the next partition once those of the last were given: none of its rows is in another partition (SiftAggSpec.part_finish) */
bool
exec_next_part(SiftAggState *st)
{
	MemoryContext old;

	if (!st->spec->part_finish || ++st->part_at >= st->nsources)
		return false;
	old = MemoryContextSwitchTo(st->rcx);
	sift_agg_group_free(st->group);
	MemoryContextReset(st->pcx);
	st->group = sift_agg_group_new(st->spec, st->pcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	sift_agg_group_set_budget(st->group, st->exec_budget);
	agg_scan_source(st, &st->sources[st->part_at], st->css.ss.ps.state->es_snapshot, false);
	sift_agg_group_finish(st->group);
	MemoryContextSwitchTo(old);
	return true;
}

void
exec_agg_enter_sources(SiftAggState *st, EState *estate)
{
	if (st->source_entered)
		return;
	st->source_entered = true;
	for (int k = 0; k < st->nsources; k++)
	{
		const SiftAggScanSrc *src = &st->sources[k];

		sift_agg_source_enter(src->index != NULL ? src->index : src->heap, src->index == NULL, estate->es_snapshot);
	}
}

void
sift_agg_exec_detach_bypassed(PlanState *ps)
{
	while (ps != NULL && IsA(ps, SubqueryScanState))
		ps = ((SubqueryScanState *) ps)->subplan;
	if (ps != NULL && IsA(ps, NestLoopState))
	{
		PlanState  *outer = outerPlanState(ps);

		if (outer != NULL && IsA(outer, CustomScanState) &&
			sift_has_agg_spec((const CustomScan *) outer->plan))
			((SiftAggState *) outer)->arm.detached = true;
	}
}

void
exec_agg_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SiftAggState *st = (SiftAggState *) node;

	sift_agg_par_node_initialize(st->par, pcxt, coordinate);
	if (st->par != NULL && sift_agg_par_node_attached(st->par))
		sift_agg_fuse_detach(&st->arm);
}

void
exec_agg_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SiftAggState *st = (SiftAggState *) node;

	exec_agg_bind_params(st);
	if (st->path_avgs)
	{
		st->path_avgs_checked = false;
		sift_agg_par_node_set_alone(st->par, !exec_agg_path_avgs_ok(st, node->ss.ps.state->es_snapshot));
	}
	sift_agg_par_node_reinitialize(st->par, pcxt, coordinate);
	if (st->par != NULL && sift_agg_par_node_attached(st->par))
		sift_agg_fuse_detach(&st->arm);
}

void
exec_agg_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	SiftAggState *st = (SiftAggState *) node;

	exec_agg_bind_params(st);
	sift_agg_par_node_worker(st->par, coordinate);
	if (st->par != NULL && sift_agg_par_node_attached(st->par))
		sift_agg_fuse_detach(&st->arm);
}

void
exec_agg_shutdown(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	if (st->par != NULL)
		sift_agg_par_node_shutdown(st->par);
	if (st->pg_fallback != NULL)
		ExecShutdownNode(st->pg_fallback);
}
