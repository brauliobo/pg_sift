/*
 * agg/exec.c - the executor node of Sift Aggregate: the scan of the index folds every row into the groups when the node is first asked for a tuple, then one tuple leaves for each group.
 */
#include "postgres.h"

#include "access/genam.h"
#include "access/parallel.h"
#include "access/table.h"
#include "common/hashfn.h"
#include "datatype/timestamp.h"
#include "commands/explain.h"
#include "lib/stringinfo.h"
#include "executor/nodeIndexscan.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "utils/timestamp.h"

#include "agg/engine.h"
#include "agg/cscan.h"
#include "agg/exec/int.h"
#include "agg/vexpr.h"
#include "agg/ext.h"
#include "agg/explain.h"
#include "agg/fuse/fuse.h"
#include "agg/fuse/keys.h"
#include "agg/gpu.h"
#include "agg/group/order.h"
#include "agg/group/topk.h"
#include "agg/sweep.h"
#include "agg/open_scan.h"
#include "agg/par/node.h"
#include "agg/part_prune.h"
#include "agg/star/first_row.h"
#include "agg/star/run.h"
#include "agg/qual/qual.h"
#include "agg/safety.h"
#include "agg/scan_src.h"
#include "agg/scope/marker.h"
#include "agg/scope/route.h"
#include "agg/stats.h"
#include "agg/topn/rows.h"
#include "agg/topn/topn.h"
#include "agg/topn/topk_run.h"
#include "core/maint/pacer.h"
#include "access/tableam.h"
#include "col/am.h"
#include "core/store/ops.h"
#include "core/cpu.h"
#include "core/errctx.h"
#include "core/memtrack.h"
#include "core/limits.h"
#include "core/visibility/visibility.h"

/* Arms of equal keys read the same rows: the keys of the scan and the quals on the keys of jsonb documents are constants, so their text tells them apart */
static uint64
scan_signature(const SiftAggSpec *spec)
{
	/* MEM[MEM-AGG-06]: scan_signature nodeToString buffer (the text of the index quals, freed after it is hashed; was left in the query context for every plan execution) */
	List	   *quals = list_make2(spec->indexqual, spec->jsonqual);
	char	   *text = nodeToString(quals);
	uint64		sig = DatumGetUInt64(hash_any_extended((const unsigned char *) text, strlen(text), 0));

	list_free(quals);
	pfree(text);
	return sig;
}

static void
open_index(SiftAggScanSrc *src, Oid indexoid)
{
	src->ops = sift_store_ops_for_oid(indexoid, false);
	src->index = index_open(indexoid, AccessShareLock);
	src->heap = table_open(src->index->rd_index->indrelid, AccessShareLock);
}

static void
open_table(SiftAggScanSrc *src, Oid tableoid)
{
	src->heap = table_open(tableoid, AccessShareLock);
	src->ops = sift_store_ops_require(tableoid, true);
}

/* The keys of an index source, or the compiled quals of a table: past require_formats, every source has its format */
static void
begin_source(SiftAggState *st, CustomScanState *node, EState *estate, SiftAggScanSrc *src)
{
	if (src->index != NULL)
	{
		sift_agg_qual_scankeys(&node->ss.ps, st->spec->jsonqual, src->index, st->spec->indexqual, 0, &src->keys, &src->nkeys, &src->rtkeys, &src->nrt);
		src->router = sift_agg_scope_router(src->spec);
	}
	else if (src->ops->zone != NULL)
		src->quals = src->ops->zone->compile_quals(src->heap, src->spec->indexqual, src->spec->jsonqual, estate->es_query_cxt);
}

/* A worker of a parallel node probes the lookup tables the leader read and published (agg/par/node.c): it starts no plan of them, which the leader alone may run (a CTE, a sub-select) */
static void
begin_star(SiftAggState *st, CustomScanState *node, EState *estate, int eflags)
{
	PlanState  *children[SIFT_STAR_MAX_DIMS] = {0};
	const bool	leader_reads = !(IsParallelWorker() && node->ss.ps.plan->parallel_aware && st->spec->par_strategy != 0);
	SiftAggFirstRow *first = leader_reads && st->spec->ext->empty_reads == SAGG_EMPTY_FIRST ? palloc0(sizeof(SiftAggFirstRow)) : NULL;

	for (int d = 0; d < st->spec->ext->ndims; d++)
	{
		Plan	   *plan = list_nth(((CustomScan *) node->ss.ps.plan)->custom_plans, d);

		SIFT_INVARIANT(d < SIFT_STAR_MAX_DIMS, "a star join has more dimensions than the planner allows");
		if (leader_reads)
			node->custom_ps = lappend(node->custom_ps, children[d] = ExecInitNode(plan, estate, eflags));
	}
	if (first != NULL)
		*first = (SiftAggFirstRow) {.ps = &node->ss.ps,.heap = st->sources[0].heap};
	st->star = sift_agg_star_begin(st->spec->ext, children, first, estate->es_query_cxt);
}

/* the relation whose columns the scan reads: the index, or the table */
static Relation
source_host(const SiftAggScanSrc *src)
{
	return src->index != NULL ? src->index : src->heap;
}

/* After the quarantine net of sift_agg_source_enter, which says why an index is out: an index with no format left service some other way (REINDEX CONCURRENTLY marks the replaced one invalid) */
static void
require_formats(const SiftAggState *st)
{
	for (int k = 0; k < st->nsources; k++)
		if (st->sources[k].ops == NULL)
			ereport(ERROR, (errcode(ERRCODE_T_R_SERIALIZATION_FAILURE),
							errmsg("sift index \"%s\" left service after the statement was planned; the statement must be planned again", RelationGetRelationName(source_host(&st->sources[k]))),
							errhint("Run the statement again: it is planned without the index.")));
}

/* the rows the arm reads come from a scan a cohort can share: of the index alone, of a star join, or of an unnest the format runs for several arms (SiftJsonbOps.unnest_arms) */
static bool
fusable_source(const SiftAggState *st)
{
	const SiftAggExt *x = st->spec->ext;

	if (x != NULL && x->unnest)
		return st->spec->nparts == 0 && !st->spec->is_table && st->sources[0].ops->jsonb != NULL && st->sources[0].ops->jsonb->unnest_arms != NULL;
	return (x == NULL || st->spec->nparts == 0) && (x == NULL || st->star != NULL);
}

static bool
agg_fusable(SiftAggState *st, uint8 *raise_mask)
{
	if (IsParallelWorker() || st->nsources == 0 || st->spec->part_finish || st->spec->tid_range || st->spec->scope_weights != NULL ||
		!sift_agg_fuse_arm_ok(st->spec, st->sources, st->nsources, &st->css.ss.ps, st->eflags, raise_mask) ||
		!fusable_source(st) ||
		st->spec->par_strategy != 0 || OidIsValid(st->spec->text_indexoid) || st->spec->rows || st->spec->topk != 0)
		return false;
	for (int k = 0; k < st->nsources; k++)
	{
		const SiftAggScanSrc *s = &st->sources[k];

		if (s->ops->zone == NULL || s->ops->zone->scan_arms == NULL ||
			(s->index == NULL && !s->ops->zone->table_json && agg_node_has_extern_param((Node *) s->spec->indexqual)))
			return false;
	}
	return true;
}

static void
begin_arm(SiftAggState *st, CustomScanState *node, EState *estate, int eflags)
{
	const SiftAggScanSrc *src = &st->sources[0];
	uint8		raise_mask = FUSE_RAISE_OTHER;

	if (!agg_fusable(st, &raise_mask))
		return;
	st->explain_only = (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0;
	st->arm = (SiftAggFuseArm) {.owner = st,.indexoid = st->spec->relid,.is_table = sift_agg_spec_part_is_table(st->spec, 0),
		.nparts = st->spec->nparts,.parts_sig = st->spec->nparts > 0 ? sift_agg_fuse_parts_sig(st->spec, st->nsources) : 0,
		.snap = estate->es_snapshot,.scan_sig = scan_signature(st->spec),
		.parallel = node->ss.ps.plan->parallel_aware,
		.param_exec = node->ss.ps.plan->extParam != NULL && !sift_agg_fuse_const_params(estate, node->ss.ps.plan),
		.unnest = st->spec->ext != NULL && st->spec->ext->unnest,
		.raise_mask = raise_mask};
	sift_agg_fuse_describe(&st->arm, source_host(src), src->index == NULL, src->spec);
	sift_agg_fuse_arm_add(estate, &st->arm);
}

/* The quals of a parallel scan are constants, parameters or stable expressions of the statement: each participant binds them once they hold their values (bind_params) */
static void
begin_par(SiftAggState *st, CustomScanState *node, EState *estate)
{
	st->par = sift_agg_par_node_begin(st->spec, node->ss.ss_ScanTupleSlot->tts_tupleDescriptor, st->sources, st->nsources, st->star, estate->es_snapshot, estate->es_query_cxt,
									 node->ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
}

static void
agg_begin(CustomScanState *node, EState *estate, int eflags)
{
	SiftAggState *st = (SiftAggState *) node;
	const CustomScan *plan = (const CustomScan *) node->ss.ps.plan;
	const Bitmapset *paths;

	st->eflags = eflags;
	SIFT_TEST_GATE(sift_test_par_gate && IsParallelWorker(), 10);
	st->spec = sift_agg_spec_unpack(plan->custom_private, estate->es_param_list_info);
	st->skip = ExecInitExpr((Expr *) st->spec->skip, &node->ss.ps);
	sift_agg_exec_begin(st->spec, &node->ss.ps);
	sift_agg_part_prune_exec(st->spec, &node->ss.ps, eflags);
	st->dict_shared0[0] = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS];
	st->dict_shared0[1] = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES];
	st->nsources = st->spec->parts_none ? 0 : Max(st->spec->nparts, 1);
	st->sources = palloc0(sizeof(SiftAggScanSrc) * Max(st->nsources, 1));
	for (int k = 0; k < st->nsources; k++)
		if (sift_agg_spec_part_is_table(st->spec, k))
			open_table(&st->sources[k], sift_agg_spec_part_oid(st->spec, k));
		else
			open_index(&st->sources[k], sift_agg_spec_part_oid(st->spec, k));
	if (!(eflags & EXEC_FLAG_EXPLAIN_ONLY))
		for (int k = 0; k < st->nsources; k++)
			sift_agg_source_enter(source_host(&st->sources[k]), st->sources[k].index == NULL, estate->es_snapshot);
	require_formats(st);
	paths = st->nsources > 0 && list_length(plan->custom_plans) > (st->spec->ext == NULL ? 0 : st->spec->ext->ndims) ? sift_agg_numeric_paths(st->spec) : NULL;
	if (paths != NULL && !(eflags & EXEC_FLAG_EXPLAIN_ONLY))
	{
		const SiftAggScanSrc *src = &st->sources[0];

		if (!src->ops->jsonb->paths_exact(source_host(src), src->index == NULL, paths))
		{
			exec_agg_use_postgres(st);
			return;
		}
	}
	sift_agg_marker_begin(st->spec, estate, eflags);
	sift_agg_scope_route_begin(st->spec, &node->ss.ps, eflags);
	for (int k = 0; k < st->nsources; k++)
	{
		st->sources[k].spec = sift_agg_spec_of_source(st->spec, k);
		begin_source(st, node, estate, &st->sources[k]);
	}
	if (paths != NULL && (eflags & EXEC_FLAG_EXPLAIN_ONLY) && st->spec->ext == NULL)
		exec_agg_use_postgres(st);
	if (sift_agg_ext_piped(st->spec->ext))
		begin_star(st, node, estate, eflags);
	if (st->star != NULL && st->nsources == 1)
		sift_agg_star_fact(st->star, st->spec, &(SiftAggFoundFact) {st->sources[0].ops, st->sources[0].heap, st->sources[0].index, estate->es_snapshot});
	st->path_avgs = st->fallback == NULL && st->nsources > 0 ? sift_agg_spec_path_avgs(st->spec) : 0;
	if (paths != NULL)
		return;
	begin_arm(st, node, estate, eflags);
	if (st->spec->par_strategy != 0)
		begin_par(st, node, estate);
}

static bool
agg_serve_projection(SiftAggState *st, Snapshot snap)
{
	SiftAggScanSrc *src = &st->sources[0];

	if (st->spec->nparts > 0 || st->spec->ext != NULL || OidIsValid(st->spec->text_indexoid))
		return false;
	ScanKey		keys = src->keys;
	int			nkeys = src->nkeys;

	if (src->ops->proj == NULL || (src->index == NULL && !src->ops->zone->quals_keys(src->quals, &keys, &nkeys)))
		return false;
	st->proj_ops = src->ops->proj;
	return st->proj_ops->serve(st->spec, src->heap, src->index, keys, nkeys, snap, st->gcx, &st->proj);
}

/* The groups of an arm, to be filled by the pass that serves it */
static SiftAggScanArm
arm_groups(SiftAggState *st, EState *estate)
{
	if (st->gcx == NULL)
		st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg groups");
	st->group = sift_agg_group_new(st->spec, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	st->ran = true;
	return (SiftAggScanArm) {.spec = st->spec,.group = st->group,.stats = &st->stats};
}

/* The dimensions of a star join of an arm, read for the pass: false when they need more than one pass or join no fact row (the arm then scans alone) */
static bool
star_fits_pass(SiftAggState *owner)
{
	if (owner->star == NULL)
		return true;
	if (sift_agg_star_open(owner->star, 0, 1) == SSO_SCAN && sift_agg_star_one_pass(owner->star))
		return true;
	sift_agg_star_close(owner->star);
	return false;
}

/* An arm of the cohort whose star join cannot share the pass: it leaves the cohort and scans alone, its groups ready when its node is asked */
static void
run_alone(SiftAggState *owner, EState *estate)
{
	if (owner->gcx == NULL)
		owner->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg groups");
	owner->ran = true;
	exec_agg_scan(owner, estate->es_snapshot);
}

/* The pass over, the dimensions of each arm are closed and its groups done */
static void
finish_arms(const SiftAggFuseCohort *c, const SiftAggScanArm *arms)
{
	for (int i = 0; i < c->narms; i++)
	{
		SiftAggState    *owner = c->arms[i]->owner;

		if (owner->star != NULL)
			exec_star_finish(owner);
		sift_agg_group_finish(arms[i].group);
	}
}

/* One pass of the unnests of the arms: an arm whose columns the shared read could not take read the index on its own, and leaves the cohort */
static void
run_fused_unnest(SiftAggState *st, SiftAggFuseCohort *c, EState *estate)
{
	const SiftAggScanSrc *src = &st->sources[0];
	SiftAggScanArm *arms = palloc(c->narms * sizeof(SiftAggScanArm));
	bool	   *alone = palloc_array(bool, c->narms);
	Bitmapset  *keep = NULL;

	for (int i = 0; i < c->narms; i++)
	{
		arms[i] = arm_groups(c->arms[i]->owner, estate);
		arms[i].star = ((SiftAggState *) c->arms[i]->owner)->star;
	}
	src->ops->jsonb->unnest_arms(c, arms, src->heap, src->index, estate->es_snapshot, alone);
	finish_arms(c, arms);
	for (int i = 0; i < c->narms; i++)
		if (!alone[i])
			keep = bms_add_member(keep, i);
	if (sift_agg_fuse_keep(c, keep))
		c->ran = true;
	bms_free(keep);
	pfree(alone);
}

static void bind_params(SiftAggState *st);

/* One pass for the arms of the cohort that this node leads: the groups of each are done when its node is asked */
static void
agg_run_fused(SiftAggState *st, SiftAggFuseCohort *c, EState *estate)
{
	SiftAggState **alone = palloc_array(SiftAggState *, c->narms);
	SiftAggScanArm *arms;
	int			nkeys,
				nalone = 0;
	Bitmapset  *keep = NULL;
	bool		fused;

	for (int i = 0; i < c->narms; i++)
	{
		SiftAggState *owner = c->arms[i]->owner;

		if (!star_fits_pass(owner) || !sift_agg_fuse_same_parts(st->spec, st->nsources, owner->spec, owner->nsources))
			alone[nalone++] = owner;
		else
			keep = bms_add_member(keep, i);
	}
	if (c->narms - nalone == 1)
		alone[nalone++] = c->arms[bms_singleton_member(keep)]->owner;
	fused = sift_agg_fuse_keep(c, keep);
	bms_free(keep);
	for (int i = 0; i < nalone; i++)
		run_alone(alone[i], estate);
	pfree(alone);
	if (!fused)
		return;
	if (st->spec->ext != NULL && st->spec->ext->unnest)
	{
		run_fused_unnest(st, c, estate);
		return;
	}
	arms = palloc(c->narms * sizeof(SiftAggScanArm));
	for (int i = 0; i < c->narms; i++)
	{
		SiftAggState *owner = c->arms[i]->owner;

		arms[i] = arm_groups(owner, estate);
		arms[i].star = owner->star;
	}
	for (int k = 0; k < st->nsources; k++)
	{
		const SiftAggScanSrc *src = &st->sources[k];
		ScanKey		keys;

		for (int i = 0; i < c->narms; i++)
			arms[i].spec = ((SiftAggState *) c->arms[i]->owner)->sources[k].spec;
		keys = sift_agg_fuse_prep_pass(c, arms, &st->css.ss.ps, st->spec->nparts > 0 ? estate->es_query_cxt : st->rcx, src, st->spec->nparts > 0, &nkeys);
		src->ops->zone->scan_arms(c, arms, src->heap, src->index, keys, nkeys, estate->es_snapshot);
	}
	finish_arms(c, arms);
	c->ran = true;
}

static bool
proj_stream_next(void *arg, Datum *values, bool *isnull)
{
	SiftAggState    *st = arg;

	return st->proj_ops->next(&st->proj, values, isnull);
}

/* one scan of the rows of a source, with the hits of the text query of the plan */
static void
scan_rows_with_text(SiftAggState *st, SiftAggScanSrc *src, Snapshot snap, SiftAggStarRun *star)
{
	SiftAggText *text = exec_text_begin(st);

	src->ops->order->scan_rows(src->spec, st->rows, st->group, star, src->heap, src->index, src->keys, src->nkeys, src->quals, snap, src->router, &st->stats,
							   text ? sift_agg_text_chunk : NULL, text, &src->keep);
	exec_text_end(text);
}

/* the rows of one source: once for each pass of the dimensions of a join (one when they all fit work_mem) */
static void
agg_scan_rows(SiftAggState *st, SiftAggScanSrc *src, Snapshot snap)
{
	SiftStarOpen open;
	uint32		pass = 0;

	if (st->star == NULL)
	{
		scan_rows_with_text(st, src, snap, NULL);
		return;
	}
	while ((open = sift_agg_star_open(st->star, pass++, 1)) != SSO_DONE)
	{
		MemoryContext pass_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg star pass");
		MemoryContext old = MemoryContextSwitchTo(pass_cx);

		if (open == SSO_SCAN)
			scan_rows_with_text(st, src, snap, st->star);
		MemoryContextSwitchTo(old);
		MemoryContextDelete(pass_cx);
	}
	exec_star_finish(st);
}

/* the aggregates of the whole set: the one row of the group the scan folded every row it kept into */
static void
agg_totals(SiftAggState *st)
{
	const int	n = st->spec->naggs;

	st->totals = MemoryContextAlloc(st->gcx, n * sizeof(Datum));
	st->totals_null = MemoryContextAlloc(st->gcx, n * sizeof(bool));
	sift_agg_group_finish(st->group);
	SIFT_INVARIANT(sift_agg_group_next(st->group, st->totals, st->totals_null), "the aggregates of the whole set of a row Top-N have no row");
}

static bool agg_parallel(const SiftAggState *st);

static void
agg_run_rows(SiftAggState *st, EState *estate)
{
	const int64 skip = sift_agg_offset_value(st->skip, st->css.ss.ps.ps_ExprContext);

	st->spec->skip_rows = st->spec->nparts == 0 ? (uint64) skip : 0;
	if (st->spec->topk_count != NIL)
		st->spec->topk = sift_agg_rows_given_k(st->spec->topk_count, st->css.ss.ps.ps_ExprContext);
	st->rows = sift_agg_rows_new(st->gcx, st->spec);
	if (st->spec->naggs > 0)
		st->group = sift_agg_rows_totals_new(st->gcx, st->spec);
	if (agg_parallel(st))
		sift_agg_par_node_rows(st->par, st->rows, &st->stats);
	for (int k = 0; k < st->nsources; k++)
	{
		SiftAggScanSrc   *src = &st->sources[k];

		sift_agg_rows_source(st->rows, k);
		src->keep.cx = estate->es_query_cxt;
		if (!agg_parallel(st))
			agg_scan_rows(st, src, estate->es_snapshot);
		if (!sift_agg_spec_rows_fetch(st->spec))
			continue;
		src->fetch = sift_table_index_fetch_begin(src->heap);
		src->fetch_slot = table_slot_create(src->heap, NULL);
	}
	sift_agg_rows_finish(st->rows);
	sift_agg_rows_skip(st->rows, skip - (int64) st->stats.rows_skipped);
	if (st->group != NULL)
		agg_totals(st);
}

/* the next winner of a row Top-N: its columns from the heap row at its address, in the partition it came from (fetched when the node gives a column of it), or from what the heap of winners and the scan kept of it */
static bool
agg_next_row(SiftAggState *st, TupleTableSlot *slot)
{
	const SiftAggSpec *spec = st->spec;
	ItemPointerData tid;
	bool		again = false,
				dead = false;
	uint32		source;
	uint64		addr;
	int			i = 0;
	const SiftAggScanSrc *src;

	if (!sift_agg_rows_next(st->rows, &source, &addr))
		return false;
	src = &st->sources[source];
	sift_f2_tid_set(&tid, addr);
	SIFT_INVARIANT(src->fetch == NULL || table_index_fetch_tuple(src->fetch, &tid, st->css.ss.ps.state->es_snapshot, src->fetch_slot, &again, &dead), "a row the scan kept is not in the heap");
	st->stats.global_order_fetches += src->fetch != NULL && st->stats.global_order_reads > 0;
	foreach_node(TargetEntry, te, ((CustomScan *) st->css.ss.ps.plan)->custom_scan_tlist)
	{
		const SiftAggRowOut *out = &spec->out[i];
		const AttrNumber attno = out->from != SAGG_OUT_HEAP ? 0 : sift_agg_spec_source_attno(spec, (int) source, ((Var *) te->expr)->varattno);

		if (out->from == SAGG_OUT_HEAP)
			slot->tts_values[i] = slot_getattr(src->fetch_slot, attno, &slot->tts_isnull[i]);
		else if (out->from == SAGG_OUT_KEY)
			slot->tts_values[i] = sift_agg_rows_key(st->rows, out->at, &slot->tts_isnull[i]);
		else
		{
			slot->tts_values[i] = st->totals[out->at];
			slot->tts_isnull[i] = st->totals_null[out->at];
		}
		i++;
	}
	return true;
}

static void
bind_group_bound(SiftAggState *st)
{
	if (!st->spec->rows && st->spec->topk_count != NIL)
	{
		const uint32 k = sift_agg_rows_given_k(st->spec->topk_count, st->css.ss.ps.ps_ExprContext);

		st->spec->topk = st->spec->par_strategy != 0 && k > (uint32) sift_limit(agg_topk_k, SIFT_TOPK_MAX_K) ? 0 : k;
	}
}

/*
 * The values of the parameters of the scan, read when they hold the ones of the run: the InitPlans of a Gather run after its nodes began and before its workers start, and a worker
 * receives them after its nodes began
 */
static void
bind_params(SiftAggState *st)
{
	ExprContext *ecx = st->css.ss.ps.ps_ExprContext;

	bind_group_bound(st);
	for (int k = 0; k < st->nsources; k++)
	{
		if (st->sources[k].nrt > 0)
			ExecIndexEvalRuntimeKeys(ecx, st->sources[k].rtkeys, st->sources[k].nrt);
		if (st->sources[k].index == NULL && st->sources[k].ops->zone != NULL)
			st->sources[k].ops->zone->bind_quals(st->sources[k].heap, st->sources[k].quals, ecx);
	}
}

static void
agg_run_scan(SiftAggState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	SiftAggFuseCohort *c;

	bind_params(st);
	st->ran = true;
	if (st->path_avgs && !exec_agg_path_avgs_ok(st, estate->es_snapshot))
	{
		sift_agg_fuse_detach(&st->arm);
		exec_agg_use_postgres(st);
		MemoryContextSwitchTo(old);
		return;
	}
	st->rcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg run");
	st->gcx = sift_mem_allocset_create(st->rcx, "sift agg groups");
	MemoryContextSwitchTo(st->rcx);
	if (st->spec->rows)
	{
		agg_run_rows(st, estate);
		MemoryContextSwitchTo(old);
		return;
	}
	if (agg_serve_projection(st, estate->es_snapshot))
		sift_agg_fuse_detach(&st->arm);
	else if (st->arm.owner != NULL && (c = sift_agg_fuse_lead(estate, &st->arm, false, st->explain_only)) != NULL)
		agg_run_fused(st, c, estate);
	else if ((st->sweep = sift_agg_order_sweep(st->spec, st->sources, st->nsources, estate->es_snapshot, &st->stats, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor)) == NULL)
		exec_agg_scan(st, estate->es_snapshot);
	if (st->spec->topk > 0)
	{
		PlanState  *ps = &st->css.ss.ps;
		TupleTableSlot *slot = st->css.ss.ss_ScanTupleSlot;

		st->topk = sift_agg_topk_run_new(st->gcx, st->spec, slot->tts_tupleDescriptor);
		if (st->proj.used)
			sift_agg_topk_run_stream(st->topk, proj_stream_next, st, ps->qual, ps->ps_ExprContext, slot);
		else
			sift_agg_topk_run_groups(st->topk, st->group, ps->qual, ps->ps_ExprContext, slot);
	}
	MemoryContextSwitchTo(old);
}

/* One run of the node in 16 feeds the foreground averages the maintenance pacer decides by (core/maint/pacer.h) */
static void
agg_run(SiftAggState *st, EState *estate)
{
	TimestampTz t0;
	const bool	sampled = sift_pacer_fg_sample_begin(&t0);

	agg_run_scan(st, estate);
	if (sampled)
		sift_pacer_record_foreground(GetCurrentTimestamp() - t0);
}

/* A parallel node with its shared block runs the participants' scan; a Gather that made no block (no worker could start) leaves the node to the serial run */
static bool
agg_parallel(const SiftAggState *st)
{
	return st->par != NULL && sift_agg_par_node_attached(st->par);
}

static bool
agg_group_next(void *arg, TupleTableSlot *slot)
{
	SiftAggState    *st = arg;

	if (agg_parallel(st))
		return sift_agg_par_node_next(st->par, slot->tts_values, slot->tts_isnull);
	if (st->proj.used)
		return st->proj_ops->next(&st->proj, slot->tts_values, slot->tts_isnull);
	while (!sift_agg_group_next(st->group, slot->tts_values, slot->tts_isnull))
		if (!exec_next_part(st))
			return false;
	return true;
}

static TupleTableSlot *
agg_next(ScanState *ss)
{
	SiftAggState    *st = (SiftAggState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!st->ran && (st->spec->rows || !agg_parallel(st)))
		agg_run(st, ss->ps.state);
	/* the groups of an arm are filled by the pass of the cohort's leader, and sorted when the node is first asked for one */
	if (st->spec->nord > 0 && st->order == NULL)
		st->order = sift_agg_order_run(st->gcx, st->spec, slot, st->sweep, agg_group_next, st);
	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (st->rows != NULL ? !agg_next_row(st, slot) :
		st->topk != NULL ? !sift_agg_topk_run_next(st->topk, slot->tts_values, slot->tts_isnull) :
		st->order != NULL ? !sift_agg_order_next(st->order, slot) : !agg_group_next(st, slot))
		return NULL;
	return ExecStoreVirtualTuple(slot);
}

static bool
agg_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
agg_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	SiftAggState *st = (SiftAggState *) node;
	TupleTableSlot *slot;

	if (st->path_avgs && !st->ran && !agg_parallel(st))
		agg_run(st, node->ss.ps.state);
	slot = st->fallback != NULL ? ExecProcNode(st->fallback) : ExecScan(&node->ss, agg_next, agg_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
agg_fetch_end(SiftAggState *st)
{
	for (int k = 0; k < st->nsources; k++)
	{
		SiftAggScanSrc   *src = &st->sources[k];

		if (src->fetch == NULL)
			continue;
		table_index_fetch_end(src->fetch);
		ExecDropSingleTupleTableSlot(src->fetch_slot);
		src->fetch = NULL;
		src->fetch_slot = NULL;
	}
}

/* the counters of sift.stats() a scan adds when it ends: the ones of its EXPLAIN ANALYZE */
static void
agg_fold_stats(const SiftAggState *st)
{
	SiftAggParSummary ps = {0};
	uint64		spills = 0,
				spill_bytes;
	uint32		dim_hits = 0,
				dim_built = 0;

	if (st->par != NULL)
		sift_agg_par_node_summary(st->par, &ps);
	if (!st->ran && !ps.ran)
		return;
	if (st->group != NULL)
		sift_agg_group_spill_stats(st->group, &spills, &spill_bytes);
	sift_stat_add(SIFT_STAT_GROUP_SPILLS, spills > 0);
	sift_stat_add(SIFT_STAT_SCANS, 1);
	sift_stat_add(SIFT_STAT_WORKERS, ps.workers);
	sift_stat_add(SIFT_STAT_UNITS, st->stats.grans + ps.grans_scanned);
	sift_stat_add(SIFT_STAT_UNITS_PREAGG, st->stats.grans_preagg + ps.grans_preagg);
	sift_stat_add(SIFT_STAT_UNITS_PRUNED_ZONE, st->stats.grans_pruned_zone + ps.grans_pruned_zone);
	sift_stat_add(SIFT_STAT_UNITS_PRUNED_SET, st->stats.grans_pruned_skip + ps.grans_pruned_skip);
	sift_stat_add(SIFT_STAT_UNITS_PRUNED_SEARCH, st->stats.grans_pruned_search);
	sift_stat_add(SIFT_STAT_ROWS_DECODED, st->stats.rows + ps.rows_scanned);
	sift_stat_add(SIFT_STAT_ROWS_VETTED, st->stats.heap_vet_rows + ps.heap_vet_rows);
	sift_stat_add(SIFT_STAT_ROWS_DIRTY, st->stats.dirty_rows + ps.dirty_rows);
	if (st->star != NULL)
		sift_agg_star_cache(st->star, &dim_hits, &dim_built);
	sift_stat_add(SIFT_STAT_LOOKUP_HITS, dim_hits);
	sift_stat_add(SIFT_STAT_LOOKUP_MISSES, dim_built);
}

/* The sorts the heaps of ORDER BY .. LIMIT moved to past work_mem end before their context goes */
static void
agg_heaps_end(const SiftAggState *st)
{
	if (st->topk != NULL)
		sift_agg_topk_run_end(st->topk);
	if (st->rows != NULL)
		sift_agg_rows_end(st->rows);
	if (st->order != NULL)
		sift_agg_order_end(st->order);
}

/* the end of a run: its parallel node, its sorts, fetches and GPU, its groups and the contexts of the run; the bytes the groups' context held */
static Size
agg_run_end(SiftAggState *st)
{
	Size		peak;

	if (st->par != NULL)
		sift_agg_par_node_end(st->par);
	agg_heaps_end(st);
	agg_fetch_end(st);
	sift_agg_gpu_end(&st->gpu);
	if (st->group != NULL)
		sift_agg_group_free(st->group);
	peak = st->gcx != NULL ? MemoryContextMemAllocated(st->gcx, true) : 0;
	if (st->gcx != NULL)
		MemoryContextDelete(st->gcx);
	if (st->rcx != NULL)
		MemoryContextDelete(st->rcx);
	st->gcx = st->rcx = NULL;
	st->group = NULL;
	return peak;
}

static void
agg_end(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	agg_fold_stats(st);
	/* MEM[MEM-AGG-06]: agg_end teardown (the heap the groups of the query peaked at goes back to the system: sift_mem_release_os with the bytes of the groups context; was never trimmed) */
	sift_mem_release_os(agg_run_end(st));
	sift_agg_fuse_detach(&st->arm);
	if (st->pg_fallback != NULL)
		ExecEndNode(st->pg_fallback);
	foreach_ptr(PlanState, child, node->custom_ps)
		ExecEndNode(child);
	for (int k = 0; k < st->nsources; k++)
	{
		if (st->sources[k].keep.state != NULL)
			st->sources[k].ops->order->rows_end(&st->sources[k].keep);
		table_close(st->sources[k].heap, AccessShareLock);
		if (st->sources[k].index != NULL)
			index_close(st->sources[k].index, AccessShareLock);
	}
}

static void
agg_rescan(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	if (st->path_avgs)
	{
		st->fallback = NULL;
		st->path_avgs_checked = false;
	}
	(void) agg_run_end(st);
	st->rows = NULL;
	st->gpu = (SiftAggGpu) {0};
	st->part_at = 0;
	st->ran = false;
	st->star_passes = 0;
	st->star_shared = 0;
	st->star_multipass = false;
	if (st->star != NULL)
		sift_agg_star_close(st->star);
	if (st->pg_fallback != NULL)
		sift_agg_rescan_child(&node->ss.ps, st->pg_fallback);
	st->proj = (SiftProjResult) {0};
	st->topk = NULL;
	st->order = NULL;
	st->sweep = NULL;
	st->stats = (SiftAggScanStats) {0};
	sift_agg_exec_reset(st->spec);
	st->arm.cohort = NULL;
	st->arm.detached = true;
	sift_cscan_rescan(node);
}

/* the groups the heaps of the top-N left out: the node's, or those of every participant of a parallel run */
static uint64
topk_dropped(const SiftAggState *st)
{
	SiftAggParSummary ps = {0};

	if (st->par != NULL)
		sift_agg_par_node_summary(st->par, &ps);
	return ps.ran ? ps.topk_dropped : st->topk != NULL ? sift_agg_topk_run_dropped(st->topk) : 0;
}

static void
agg_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	SiftAggState    *st = (SiftAggState *) node;
	SiftAggExplainStats ex = {0};
	uint32		dim_hits,
				dim_built;

	if (st->fallback != NULL && (es->analyze || !(st->eflags & EXEC_FLAG_EXPLAIN_ONLY)))
	{
		ExplainPropertyText("Aggregate Source", "PostgreSQL", es);
		return;
	}

	sift_agg_explain_index(es, sift_agg_spec_part_oid(st->spec, 0), sift_agg_spec_part_is_table(st->spec, 0));
	sift_agg_explain_parts(st->spec, es);
	if (st->nsources > 0)
		sift_agg_explain_reads(st->sources[0].spec, st->sources[0].heap, st->sources[0].index, es);
	if (st->spec->rows)
		sift_agg_rows_explain(es, st->spec);
	if (es->analyze && st->stats.global_order_reads > 0)
	{
		ExplainPropertyText("Read Order", "Global index order", es);
		sift_agg_topn_explain_fetches(es, st->stats.global_order_fetches);
	}
	if (es->analyze && st->stats.run_heads > 0)
		ExplainPropertyUInteger("Storage Units Answered From Ordered Run Heads", NULL, st->stats.run_heads, es);
	if (es->analyze && st->rows != NULL && sift_agg_rows_coded_out(st->rows) > 0)
		ExplainPropertyUInteger("Rows Skipped Using Encoded Sort Keys", NULL, sift_agg_rows_coded_out(st->rows), es);
	if (!st->spec->rows)
	{
		sift_agg_explain_group_keys(node, ancestors, sift_agg_spec_of_source(st->spec, 0), es);
		sift_agg_explain_sets(st->spec, es);
		if (st->spec->topk > 0)
			sift_agg_explain_topn_groups(st->spec, es);
		sift_agg_explain_pushed_aggs(node, ancestors, es);
		if (es->verbose && !st->star_multipass)
			sift_agg_explain_rows_counted(st->spec, es);
		if (es->analyze && (st->topk != NULL || (st->par != NULL && st->spec->topk > 0)))
			ExplainPropertyUInteger("Groups Dropped By Top-N", NULL, topk_dropped(st), es);
	}
	if (OidIsValid(st->spec->text_indexoid) && es->analyze)
	{
		ExplainPropertyInteger("Candidate Row Batches", NULL, st->stats.chunks, es);
		ExplainPropertyInteger("Candidate Tuple IDs", NULL, st->stats.bridge_tids, es);
		ExplainPropertyInteger("Candidate Rows Read", NULL, st->stats.bridge_rows, es);
	}
	if (es->analyze && ((st->spec->ext != NULL && st->spec->ext->unnest) || st->spec->jmembers != NIL || st->stats.heap_reread_rows > 0))
		ExplainPropertyUInteger("Rows Reread From Heap", NULL, st->stats.heap_reread_rows, es);
	sift_agg_fuse_explain(&st->arm, es);
	sift_agg_explain_proj(st->spec, &st->proj, es);
	if (st->group != NULL)
	{
		ex.group_mode = sift_agg_group_mode(st->group);
		ex.peak_mem_bytes = sift_agg_group_bytes(st->group);
		sift_agg_group_spill_stats(st->group, &ex.spill_count, &ex.spill_bytes);
	}
	sift_agg_explain_groups(st->spec, st->order, ex.spill_count, es);
	sift_agg_explain_dist_sweep(&st->stats, es);
	if (st->spec->ext != NULL && st->spec->ext->ndims > 0)
	{
		if (es->verbose)
			ExplainPropertyInteger("Lookup Relation Count", NULL, st->spec->ext->ndims, es);
		sift_agg_explain_lookup_joins(&st->css, st->spec->ext, st->par != NULL ? sift_agg_par_node_lookup_rows(st->par) : 0, es);
	}
	if (st->nsources > 0)
		sift_agg_explain_doc_reads(st->sources[0].spec, RelationGetDescr(source_host(&st->sources[0])), es);
	if (st->star_passes > 1)
		ExplainPropertyInteger("Lookup Passes", NULL, st->star_passes, es);
	if (st->star != NULL && sift_agg_star_key_filters(st->star) > 0)
		ExplainPropertyInteger("Join Key Filters", NULL, sift_agg_star_key_filters(st->star), es);
	if (st->star != NULL && sift_agg_star_cache(st->star, &dim_hits, &dim_built))
		ExplainPropertyText("Lookup Cache", psprintf("%u hit, %u built", dim_hits, dim_built), es);
	if (st->star_shared > 0)
		ExplainPropertyInteger("Shared Lookup Relations", NULL, st->star_shared, es);
	if (st->star != NULL)
		sift_agg_found_explain(sift_agg_star_found_stats(st->star), es);
	if (st->star != NULL && sift_agg_star_leaf_reads(st->star) > 0)
		ExplainPropertyInteger("Parent Index Leaf Reads", NULL, (int64) sift_agg_star_leaf_reads(st->star), es);
	sift_agg_gpu_explain(&st->gpu, es);
	sift_agg_explain_scan_stats(&st->stats, &ex);
	ex.dict_shared_hits = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS] - st->dict_shared0[0];
	ex.dict_shared_misses = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES] - st->dict_shared0[1];
	if (st->par != NULL)
	{
		sift_agg_par_node_explain(st->par, &ex);
		ex.par_strategy = sift_agg_explain_parallel_strategy(st->spec->par_strategy);
	}
	if (st->par != NULL)
		ExplainPropertyText("Parallel Strategy", sift_agg_explain_parallel_strategy(st->spec->par_strategy), es);
	if (es->verbose && st->spec->serial_because != NULL)
		ExplainPropertyText("Parallel Restriction", st->spec->serial_because, es);
	if (es->analyze)
		sift_agg_explain(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
}

static Size
agg_par_estimate(CustomScanState *node, ParallelContext *pcxt)
{
	SiftAggState *st = (SiftAggState *) node;

	bind_params(st);
	if (st->path_avgs)
		sift_agg_par_node_set_alone(st->par, !exec_agg_path_avgs_ok(st, node->ss.ps.state->es_snapshot));
	return sift_agg_par_node_estimate(st->par, pcxt);
}

static void
agg_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	sift_agg_par_node_initialize(((SiftAggState *) node)->par, pcxt, coordinate);
}

static void
agg_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	SiftAggState *st = (SiftAggState *) node;

	bind_params(st);
	if (st->path_avgs)
	{
		st->path_avgs_checked = false;
		sift_agg_par_node_set_alone(st->par, !exec_agg_path_avgs_ok(st, node->ss.ps.state->es_snapshot));
	}
	sift_agg_par_node_reinitialize(st->par, pcxt, coordinate);
}

static void
agg_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	SiftAggState *st = (SiftAggState *) node;

	bind_params(st);
	sift_agg_par_node_worker(st->par, coordinate);
}

static void
agg_shutdown(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	if (st->par != NULL)
		sift_agg_par_node_shutdown(st->par);
	if (st->pg_fallback != NULL)
		ExecShutdownNode(st->pg_fallback);
}

static const CustomExecMethods agg_exec_methods = {
	.CustomName = "Sift Aggregate",
	.BeginCustomScan = agg_begin,
	.ExecCustomScan = agg_exec,
	.EndCustomScan = agg_end,
	.ReScanCustomScan = agg_rescan,
	.ExplainCustomScan = agg_explain,
	.EstimateDSMCustomScan = agg_par_estimate,
	.InitializeDSMCustomScan = agg_par_initialize,
	.ReInitializeDSMCustomScan = agg_par_reinitialize,
	.InitializeWorkerCustomScan = agg_par_worker,
	.ShutdownCustomScan = agg_shutdown,
};

SIFT_CSCAN_CREATE_STATE(agg_create_state, SiftAggState, agg_exec_methods, NULL)

const CustomScanMethods sift_agg_plan_methods = {"Sift Aggregate", agg_create_state};
const CustomScanMethods sift_agg_ordered_plan_methods = {"Sift Ordered Scan", agg_create_state};
