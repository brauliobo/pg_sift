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
#include "agg/exec/int.h"
#include "agg/vexpr.h"
#include "agg/ext.h"
#include "agg/explain.h"
#include "agg/fuse/fuse.h"
#include "agg/fuse/keys.h"
#include "agg/gpu.h"
#include "agg/group/order.h"
#include "agg/sweep.h"
#include "agg/open_scan.h"
#include "agg/par/node.h"
#include "agg/part_prune.h"
#include "agg/star/run.h"
#include "agg/qual/qual.h"
#include "agg/scan_src.h"
#include "agg/scope/marker.h"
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
#include "core/visibility/visibility.h"

/* Arms of equal keys read the same rows: the keys of the scan are constants, so their text tells them apart */
static uint64
scan_signature(const SiftAggSpec *spec)
{
	/* MEM[MEM-AGG-06]: scan_signature nodeToString buffer (the text of the index quals, freed after it is hashed; was left in the query context for every plan execution) */
	char	   *text = nodeToString(spec->indexqual);
	uint64		sig = DatumGetUInt64(hash_any_extended((const unsigned char *) text, strlen(text), 0));

	pfree(text);
	return sig;
}

static void
begin_index(SiftAggState *st, CustomScanState *node, SiftAggScanSrc *src, Oid indexoid)
{
	src->ops = sift_store_ops_for_oid(indexoid, false);
	src->index = index_open(indexoid, AccessShareLock);
	src->heap = table_open(src->index->rd_index->indrelid, AccessShareLock);
	sift_v6_qual_scankeys(&node->ss.ps, st->spec->jsonqual, src->index, st->spec->indexqual, &src->keys, &src->nkeys, &src->rtkeys, &src->nrt);
}

static void
begin_table(EState *estate, SiftAggScanSrc *src, Oid tableoid)
{
	src->heap = table_open(tableoid, AccessShareLock);
	src->ops = sift_store_ops_for_oid(tableoid, true);
	if (src->ops->zone != NULL)
		src->quals = src->ops->zone->compile_quals(src->heap, src->spec->indexqual, src->spec->jsonqual, estate->es_query_cxt);
}

static void
begin_star(SiftAggState *st, CustomScanState *node, EState *estate, int eflags)
{
	PlanState  *children[SIFT_STAR_MAX_DIMS];
	int			d = 0;

	foreach_ptr(Plan, plan, ((CustomScan *) node->ss.ps.plan)->custom_plans)
	{
		SIFT_INVARIANT(d < SIFT_STAR_MAX_DIMS, "a star join has more dimensions than the planner allows");
		children[d++] = ExecInitNode(plan, estate, eflags);
		node->custom_ps = lappend(node->custom_ps, children[d - 1]);
	}
	st->star = sift_v6_star_begin(st->spec->ext, children, estate->es_query_cxt);
}

/* the relation whose columns the scan reads: the index, or the table */
static Relation
source_host(const SiftAggScanSrc *src)
{
	return src->index != NULL ? src->index : src->heap;
}

/* After the quarantine net of sift_v6_source_enter, which says why an index is out: an index with no format left service some other way (REINDEX CONCURRENTLY marks the replaced one invalid) */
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
		return st->sources[0].ops->jsonb != NULL && st->sources[0].ops->jsonb->unnest_arms != NULL;
	return x == NULL || st->star != NULL;
}

static bool
v6_fusable(const SiftAggState *st)
{
	return st->sources[0].ops->zone != NULL && st->spec->nparts == 0 && !st->spec->is_table && sift_v6_fuse_batch_quals_ok(st->spec) && fusable_source(st) &&
		st->spec->par_strategy == 0 && !OidIsValid(st->spec->text_indexoid) && !st->spec->rows && st->spec->topk == 0;
}

static void
begin_arm(SiftAggState *st, CustomScanState *node, EState *estate, int eflags)
{
	const SiftAggScanSrc *src = &st->sources[0];

	if (!v6_fusable(st))
		return;
	st->explain_only = (eflags & EXEC_FLAG_EXPLAIN_ONLY) != 0;
	st->arm = (SiftAggFuseArm) {.owner = st,.indexoid = st->spec->relid,.snap = estate->es_snapshot,.scan_sig = scan_signature(st->spec),
	.parallel = node->ss.ps.plan->parallel_aware || IsParallelWorker(),.param_exec = node->ss.ps.plan->extParam != NULL,.unnest = st->spec->ext != NULL && st->spec->ext->unnest};
	sift_v6_fuse_describe(&st->arm, src->index, st->spec);
	sift_v6_fuse_arm_add(estate, &st->arm);
}

/* The quals of a parallel scan are constants, parameters or stable expressions of the statement: the participants read the values the leader read when the scan began */
static void
begin_par(SiftAggState *st, CustomScanState *node, EState *estate)
{
	for (int k = 0; k < st->nsources; k++)
	{
		if (st->sources[k].nrt > 0)
			ExecIndexEvalRuntimeKeys(node->ss.ps.ps_ExprContext, st->sources[k].rtkeys, st->sources[k].nrt);
		if (st->sources[k].index == NULL)
			st->sources[k].ops->zone->bind_quals(st->sources[k].heap, st->sources[k].quals, node->ss.ps.ps_ExprContext);
	}
	st->par = sift_v6_par_node_begin(st->spec, node->ss.ss_ScanTupleSlot->tts_tupleDescriptor, st->sources, st->nsources, st->star, estate->es_snapshot, estate->es_query_cxt,
									 node->ss.ps.ps_ExprContext->ecxt_per_tuple_memory);
}

static void
v6_begin(CustomScanState *node, EState *estate, int eflags)
{
	SiftAggState    *st = (SiftAggState *) node;

	SIFT_TEST_GATE(sift_test_par_gate && IsParallelWorker(), 10);
	st->spec = sift_v6_spec_unpack(((CustomScan *) node->ss.ps.plan)->custom_private, estate->es_param_list_info);
	sift_v6_exec_begin(st->spec, &node->ss.ps);
	sift_v6_marker_begin(st->spec, estate, eflags);
	sift_v6_part_prune_exec(st->spec, &node->ss.ps, eflags);
	st->dict_shared0[0] = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS];
	st->dict_shared0[1] = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES];
	st->nsources = Max(st->spec->nparts, 1);
	st->sources = palloc0(sizeof(SiftAggScanSrc) * st->nsources);
	for (int k = 0; k < st->nsources; k++)
		st->sources[k].spec = sift_v6_spec_of_source(st->spec, k);
	for (int k = 0; k < st->nsources; k++)
		if (sift_v6_spec_part_is_table(st->spec, k))
			begin_table(estate, &st->sources[k], sift_v6_spec_part_oid(st->spec, k));
		else
			begin_index(st, node, &st->sources[k], sift_v6_spec_part_oid(st->spec, k));
	if (sift_v6_ext_piped(st->spec->ext))
		begin_star(st, node, estate, eflags);
	if (!(eflags & EXEC_FLAG_EXPLAIN_ONLY))
		for (int k = 0; k < st->nsources; k++)
			sift_v6_source_enter(st->sources[k].index != NULL ? st->sources[k].index : st->sources[k].heap, st->sources[k].index == NULL, estate->es_snapshot);
	require_formats(st);
	if (st->star != NULL && st->nsources == 1)
		sift_v6_star_fact(st->star, st->spec, &(SiftAggFoundFact) {st->sources[0].ops, st->sources[0].heap, st->sources[0].index, estate->es_snapshot});
	begin_arm(st, node, estate, eflags);
	if (st->spec->par_strategy != 0)
		begin_par(st, node, estate);
}

static bool
v6_serve_projection(SiftAggState *st, Snapshot snap)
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
		st->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg v6 groups");
	st->group = sift_v6_group_new(st->spec, st->gcx, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor);
	st->ran = true;
	return (SiftAggScanArm) {.spec = st->spec,.group = st->group,.stats = &st->stats};
}

/* The keys of the pass: those of the leader when every arm has them, else the rest of the quals with the lead key in the union of the values of the arms (each arm takes its own by its gate) */
static ScanKey
pass_keys(SiftAggState *st, const SiftAggFuseCohort *c, List *quals, int *nkeys)
{
	const SiftAggScanSrc *src = &st->sources[0];
	IndexRuntimeKeyInfo *rtkeys = NULL;
	ScanKey		keys;
	int			nrt = 0;

	if (c->same_keys)
		return (*nkeys = src->nkeys, src->keys);
	sift_v6_qual_scankeys(&st->css.ss.ps, st->spec->jsonqual, src->index, quals, &keys, nkeys, &rtkeys, &nrt);
	SIFT_INVARIANT(nrt == 0, "the quals of the aggregate scan are constants");
	return keys;
}

/* The dimensions of a star join of an arm, read for the pass: false when they need more than one pass or join no fact row (the arm then scans alone) */
static bool
star_fits_pass(SiftAggState *owner)
{
	if (owner->star == NULL)
		return true;
	if (sift_v6_star_open(owner->star, 0, 1) == SSO_SCAN && sift_v6_star_one_pass(owner->star))
		return true;
	sift_v6_star_close(owner->star);
	return false;
}

/* An arm of the cohort whose star join cannot share the pass: it leaves the cohort and scans alone, its groups ready when its node is asked */
static void
run_alone(SiftAggState *owner, EState *estate)
{
	sift_v6_fuse_detach(&owner->arm);
	if (owner->gcx == NULL)
		owner->gcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg v6 groups");
	owner->ran = true;
	exec_v6_scan(owner, estate->es_snapshot);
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
		sift_v6_group_finish(arms[i].group);
	}
}

/* One pass of the unnests of the arms: an arm whose columns the shared read could not take read the index on its own, and leaves the cohort */
static void
run_fused_unnest(SiftAggState *st, SiftAggFuseCohort *c, EState *estate)
{
	const SiftAggScanSrc *src = &st->sources[0];
	SiftAggScanArm *arms = palloc(c->narms * sizeof(SiftAggScanArm));
	bool		alone[SIFT_AGG_FUSE_MAX_ARMS];

	for (int i = 0; i < c->narms; i++)
	{
		arms[i] = arm_groups(c->arms[i]->owner, estate);
		arms[i].star = ((SiftAggState *) c->arms[i]->owner)->star;
	}
	src->ops->jsonb->unnest_arms(c, arms, src->heap, src->index, estate->es_snapshot, alone);
	finish_arms(c, arms);
	for (int i = c->narms - 1; i >= 0; i--)
		if (alone[i])
			sift_v6_fuse_detach(c->arms[i]);
}

/* One pass for the arms of the cohort that this node leads: the groups of each are done when its node is asked */
static void
v6_run_fused(SiftAggState *st, SiftAggFuseCohort *c, EState *estate)
{
	const SiftAggScanSrc *src = &st->sources[0];
	SiftAggState    *alone[SIFT_AGG_FUSE_MAX_ARMS];
	SiftAggScanArm *arms;
	List	   *common = NIL;
	List	   *quals;
	const int	narms = c->narms;
	int			nkeys,
				nalone = 0;
	ScanKey		keys;

	for (int i = 0; i < narms; i++)
		if (!star_fits_pass(c->arms[i]->owner))
			alone[nalone++] = c->arms[i]->owner;
	for (int i = 0; i < nalone; i++)
		run_alone(alone[i], estate);
	if (nalone == narms)
		return;
	if (st->spec->ext != NULL && st->spec->ext->unnest)
	{
		run_fused_unnest(st, c, estate);
		return;
	}
	quals = c->same_keys ? NIL : sift_v6_fuse_union_quals(c, src->index, &common);
	keys = pass_keys(st, c, quals, &nkeys);
	arms = palloc(c->narms * sizeof(SiftAggScanArm));
	for (int i = 0; i < c->narms; i++)
	{
		SiftAggState    *owner = c->arms[i]->owner;
		SiftAggSpec *pass_spec;
		struct SiftClause *gate;

		arms[i] = arm_groups(owner, estate);
		arms[i].star = owner->star;
		if (!c->same_keys && sift_v6_fuse_gate(estate->es_query_cxt, c->arms[i], common, owner->spec, &pass_spec, &gate))
		{
			arms[i].spec = pass_spec;
			arms[i].gate = gate;
		}
	}
	src->ops->zone->scan_arms(c, arms, src->heap, src->index, keys, nkeys, estate->es_snapshot);
	finish_arms(c, arms);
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

	src->ops->order->scan_rows(src->spec, st->rows, st->group, star, src->heap, src->index, src->keys, src->nkeys, src->quals, snap, &st->stats,
							   text ? sift_v6_text_chunk : NULL, text, &src->keep);
	exec_text_end(text);
}

/* the rows of one source: once for each pass of the dimensions of a join (one when they all fit work_mem) */
static void
v6_scan_rows(SiftAggState *st, SiftAggScanSrc *src, Snapshot snap)
{
	SiftStarOpen open;
	uint32		pass = 0;

	if (st->star == NULL)
	{
		scan_rows_with_text(st, src, snap, NULL);
		return;
	}
	while ((open = sift_v6_star_open(st->star, pass++, 1)) != SSO_DONE)
	{
		MemoryContext pass_cx = sift_mem_allocset_create(CurrentMemoryContext, "sift agg v6 star pass");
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
v6_totals(SiftAggState *st)
{
	const int	n = st->spec->naggs;

	st->totals = MemoryContextAlloc(st->gcx, n * sizeof(Datum));
	st->totals_null = MemoryContextAlloc(st->gcx, n * sizeof(bool));
	sift_v6_group_finish(st->group);
	SIFT_INVARIANT(sift_v6_group_next(st->group, st->totals, st->totals_null), "the aggregates of the whole set of a row Top-N have no row");
}

static void
v6_run_rows(SiftAggState *st, EState *estate)
{
	const int64 skip = sift_v6_offset_value(st->spec->skip, st->css.ss.ps.ps_ExprContext);

	st->spec->skip_rows = st->spec->nparts == 0 ? (uint64) skip : 0;
	if (st->spec->topk_count != NIL)
		st->spec->topk = sift_v6_rows_given_k(st->spec->topk_count, st->css.ss.ps.ps_ExprContext);
	st->rows = sift_v6_rows_new(st->gcx, st->spec);
	if (st->spec->naggs > 0)
		st->group = sift_v6_rows_totals_new(st->gcx, st->spec);
	for (int k = 0; k < st->nsources; k++)
	{
		SiftAggScanSrc   *src = &st->sources[k];

		sift_v6_rows_source(st->rows, k);
		src->keep.cx = estate->es_query_cxt;
		v6_scan_rows(st, src, estate->es_snapshot);
		if (!sift_v6_spec_rows_fetch(st->spec))
			continue;
		src->fetch = sift_table_index_fetch_begin(src->heap);
		src->fetch_slot = table_slot_create(src->heap, NULL);
	}
	sift_v6_rows_finish(st->rows);
	sift_v6_rows_skip(st->rows, skip - (int64) st->stats.rows_skipped);
	if (st->group != NULL)
		v6_totals(st);
}

/* the next winner of a row Top-N: its columns from the heap row at its address, in the partition it came from (fetched when the node gives a column of it), or from what the heap of winners and the scan kept of it */
static bool
v6_next_row(SiftAggState *st, TupleTableSlot *slot)
{
	const SiftAggSpec *spec = st->spec;
	ItemPointerData tid;
	bool		again = false,
				dead = false;
	uint32		source;
	uint64		addr;
	int			i = 0;
	const SiftAggScanSrc *src;

	if (!sift_v6_rows_next(st->rows, &source, &addr))
		return false;
	src = &st->sources[source];
	sift_f2_tid_set(&tid, addr);
	SIFT_INVARIANT(src->fetch == NULL || table_index_fetch_tuple(src->fetch, &tid, st->css.ss.ps.state->es_snapshot, src->fetch_slot, &again, &dead), "a row the scan kept is not in the heap");
	st->stats.global_order_fetches += src->fetch != NULL && st->stats.global_order_reads > 0;
	foreach_node(TargetEntry, te, ((CustomScan *) st->css.ss.ps.plan)->custom_scan_tlist)
	{
		const SiftAggRowOut *out = &spec->out[i];
		const AttrNumber attno = out->from != SAGG_OUT_HEAP ? 0 : sift_v6_spec_source_attno(spec, (int) source, ((Var *) te->expr)->varattno);

		if (out->from == SAGG_OUT_HEAP)
			slot->tts_values[i] = slot_getattr(src->fetch_slot, attno, &slot->tts_isnull[i]);
		else if (out->from == SAGG_OUT_KEY)
			slot->tts_values[i] = sift_v6_rows_key(st->rows, out->at, &slot->tts_isnull[i]);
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
v6_run_scan(SiftAggState *st, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(estate->es_query_cxt);
	SiftAggFuseCohort *c;

	for (int k = 0; k < st->nsources; k++)
	{
		if (st->sources[k].nrt > 0)
			ExecIndexEvalRuntimeKeys(st->css.ss.ps.ps_ExprContext, st->sources[k].rtkeys, st->sources[k].nrt);
		if (st->sources[k].index == NULL && st->sources[k].ops->zone != NULL)
			st->sources[k].ops->zone->bind_quals(st->sources[k].heap, st->sources[k].quals, st->css.ss.ps.ps_ExprContext);
	}
	st->rcx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg v6 run");
	st->gcx = sift_mem_allocset_create(st->rcx, "sift agg v6 groups");
	MemoryContextSwitchTo(st->rcx);
	st->ran = true;
	if (st->spec->rows)
	{
		v6_run_rows(st, estate);
		MemoryContextSwitchTo(old);
		return;
	}
	if (v6_serve_projection(st, estate->es_snapshot))
		sift_v6_fuse_detach(&st->arm);
	else if (v6_fusable(st) && (c = sift_v6_fuse_lead(estate, &st->arm, false, st->explain_only)) != NULL)
		v6_run_fused(st, c, estate);
	else if ((st->sweep = sift_v6_order_sweep(st->spec, st->sources, st->nsources, estate->es_snapshot, &st->stats, st->css.ss.ss_ScanTupleSlot->tts_tupleDescriptor)) == NULL)
		exec_v6_scan(st, estate->es_snapshot);
	if (st->spec->topk > 0)
	{
		PlanState  *ps = &st->css.ss.ps;
		TupleTableSlot *slot = st->css.ss.ss_ScanTupleSlot;

		st->topk = sift_v6_topk_run_new(st->gcx, st->spec, slot->tts_tupleDescriptor);
		if (st->proj.used)
			sift_v6_topk_run_stream(st->topk, proj_stream_next, st, ps->qual, ps->ps_ExprContext, slot);
		else
			sift_v6_topk_run_groups(st->topk, st->group, ps->qual, ps->ps_ExprContext, slot);
	}
	MemoryContextSwitchTo(old);
}

/* One run of the node in 16 feeds the foreground averages the maintenance pacer decides by (core/maint/pacer.h) */
static void
v6_run(SiftAggState *st, EState *estate)
{
	TimestampTz t0;
	const bool	sampled = sift_pacer_fg_sample_begin(&t0);

	v6_run_scan(st, estate);
	if (sampled)
		sift_pacer_record_foreground(GetCurrentTimestamp() - t0);
}

/* A parallel node with its shared block runs the participants' scan; a Gather that made no block (no worker could start) leaves the node to the serial run */
static bool
v6_parallel(const SiftAggState *st)
{
	return st->par != NULL && sift_v6_par_node_attached(st->par);
}

static bool
v6_group_next(void *arg, TupleTableSlot *slot)
{
	SiftAggState    *st = arg;

	if (v6_parallel(st))
		return sift_v6_par_node_next(st->par, slot->tts_values, slot->tts_isnull);
	if (st->proj.used)
		return st->proj_ops->next(&st->proj, slot->tts_values, slot->tts_isnull);
	while (!sift_v6_group_next(st->group, slot->tts_values, slot->tts_isnull))
		if (!exec_next_part(st))
			return false;
	return true;
}

static TupleTableSlot *
v6_next(ScanState *ss)
{
	SiftAggState    *st = (SiftAggState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;

	if (!v6_parallel(st) && !st->ran)
		v6_run(st, ss->ps.state);
	/* the groups of an arm are filled by the pass of the cohort's leader, and sorted when the node is first asked for one */
	if (st->spec->nord > 0 && st->order == NULL)
		st->order = sift_v6_order_run(st->gcx, st->spec, slot, st->sweep, v6_group_next, st);
	ExecClearTuple(slot);
	MemoryContextSwitchTo(ss->ps.ps_ExprContext->ecxt_per_tuple_memory);
	if (st->rows != NULL ? !v6_next_row(st, slot) :
		st->topk != NULL ? !sift_v6_topk_run_next(st->topk, slot->tts_values, slot->tts_isnull) :
		st->order != NULL ? !sift_v6_order_next(st->order, slot) : !v6_group_next(st, slot))
		return NULL;
	return ExecStoreVirtualTuple(slot);
}

static bool
v6_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
v6_exec(CustomScanState *node)
{
	MemoryContext old = CurrentMemoryContext;
	TupleTableSlot *slot = ExecScan(&node->ss, v6_next, v6_recheck);

	MemoryContextSwitchTo(old);
	return slot;
}

static void
v6_fetch_end(SiftAggState *st)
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
v6_fold_stats(const SiftAggState *st)
{
	SiftAggParSummary ps = {0};
	uint64		spills = 0,
				spill_bytes;
	uint32		dim_hits = 0,
				dim_built = 0;

	if (st->par != NULL)
		sift_v6_par_node_summary(st->par, &ps);
	if (!st->ran && !ps.ran)
		return;
	if (st->group != NULL)
		sift_v6_group_spill_stats(st->group, &spills, &spill_bytes);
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
	if (st->star != NULL)
		sift_v6_star_cache(st->star, &dim_hits, &dim_built);
	sift_stat_add(SIFT_STAT_LOOKUP_HITS, dim_hits);
	sift_stat_add(SIFT_STAT_LOOKUP_MISSES, dim_built);
}

/* The sorts the heaps of ORDER BY .. LIMIT moved to past work_mem end before their context goes */
static void
v6_heaps_end(const SiftAggState *st)
{
	if (st->topk != NULL)
		sift_v6_topk_run_end(st->topk);
	if (st->rows != NULL)
		sift_v6_rows_end(st->rows);
	if (st->order != NULL)
		sift_v6_order_end(st->order);
}

/* the end of a run: its parallel node, its sorts, fetches and GPU, its groups and the contexts of the run; the bytes the groups' context held */
static Size
v6_run_end(SiftAggState *st)
{
	Size		peak;

	if (st->par != NULL)
		sift_v6_par_node_end(st->par);
	v6_heaps_end(st);
	v6_fetch_end(st);
	sift_v6_gpu_end(&st->gpu);
	if (st->group != NULL)
		sift_v6_group_free(st->group);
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
v6_end(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	v6_fold_stats(st);
	/* MEM[MEM-AGG-06]: v6_end teardown (the heap the groups of the query peaked at goes back to the system: sift_mem_release_os with the bytes of the groups context; was never trimmed) */
	sift_mem_release_os(v6_run_end(st));
	sift_v6_fuse_detach(&st->arm);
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
v6_rescan(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	(void) v6_run_end(st);
	st->rows = NULL;
	st->gpu = (SiftAggGpu) {0};
	st->part_at = 0;
	st->ran = false;
	st->star_passes = 0;
	st->star_shared = 0;
	if (st->star != NULL)
		sift_v6_star_close(st->star);
	foreach_ptr(PlanState, child, node->custom_ps)
		if (node->ss.ps.chgParam != NULL)
			UpdateChangedParamSet(child, node->ss.ps.chgParam);
	st->proj = (SiftProjResult) {0};
	st->topk = NULL;
	st->order = NULL;
	st->sweep = NULL;
	st->stats = (SiftAggScanStats) {0};
	sift_v6_fuse_detach(&st->arm);
}

/* the groups the heaps of the top-N left out: the node's, or those of every participant of a parallel run */
static uint64
topk_dropped(const SiftAggState *st)
{
	SiftAggParSummary ps = {0};

	if (st->par != NULL)
		sift_v6_par_node_summary(st->par, &ps);
	return ps.ran ? ps.topk_dropped : st->topk != NULL ? sift_v6_topk_run_dropped(st->topk) : 0;
}

static void
v6_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	SiftAggState    *st = (SiftAggState *) node;
	SiftAggExplainStats ex = {.group_mode = "salted-ht"};
	uint32		dim_hits,
				dim_built;

	sift_v6_explain_index(es, RelationGetRelid(st->sources[0].index == NULL ? st->sources[0].heap : st->sources[0].index), st->sources[0].index == NULL);
	sift_v6_explain_parts(st->spec, es);
	sift_v6_explain_reads(st->sources[0].spec, st->sources[0].heap, st->sources[0].index, es);
	if (st->spec->rows)
		sift_v6_rows_explain(es, st->spec);
	if (es->analyze && st->stats.global_order_reads > 0)
	{
		ExplainPropertyBool("Global Order", true, es);
		sift_v6_topn_explain_fetches(es, st->stats.global_order_fetches);
	}
	if (es->analyze && st->stats.run_heads > 0)
		ExplainPropertyUInteger("Units Answered By Run Head", NULL, st->stats.run_heads, es);
	if (es->analyze && st->rows != NULL && sift_v6_rows_coded_out(st->rows) > 0)
		ExplainPropertyUInteger("Top-N Rows Left Out By Order Code", NULL, sift_v6_rows_coded_out(st->rows), es);
	if (!st->spec->rows)
	{
		sift_v6_explain_group_keys(node, ancestors, st->sources[0].spec, es);
		sift_v6_explain_sets(st->spec, es);
		if (st->spec->topk > 0)
			sift_v6_explain_topn_groups(st->spec, es);
		sift_v6_explain_pushed_aggs(node, ancestors, es);
		if (es->verbose)
			sift_v6_explain_rows_counted(st->spec, es);
		if (es->analyze && (st->topk != NULL || (st->par != NULL && st->spec->topk > 0)))
			ExplainPropertyUInteger("Groups Dropped By Top-N", NULL, topk_dropped(st), es);
	}
	if (OidIsValid(st->spec->text_indexoid) && es->analyze)
	{
		ExplainPropertyInteger("Bridge Chunks", NULL, st->stats.chunks, es);
		ExplainPropertyInteger("Bridge TIDs", NULL, st->stats.bridge_tids, es);
		ExplainPropertyInteger("Bridge Rows Read", NULL, st->stats.bridge_rows, es);
	}
	if (es->analyze && ((st->spec->ext != NULL && st->spec->ext->unnest) || st->spec->jmembers != NIL || st->stats.heap_reread_rows > 0))
		ExplainPropertyUInteger("Rows Read Again From The Heap", NULL, st->stats.heap_reread_rows, es);
	sift_v6_fuse_explain(&st->arm, es);
	sift_v6_explain_proj(&st->proj, es);
	if (st->group != NULL)
	{
		ex.group_mode = sift_v6_group_mode(st->group);
		ex.peak_mem_bytes = sift_v6_group_bytes(st->group);
		sift_v6_group_spill_stats(st->group, &ex.spill_count, &ex.spill_bytes);
	}
	sift_v6_explain_groups(st->spec, st->order, ex.spill_count, es);
	sift_v6_explain_dist_sweep(&st->stats, es);
	if (st->spec->ext != NULL && st->spec->ext->ndims > 0)
	{
		ExplainPropertyInteger("Star Dimensions", NULL, st->spec->ext->ndims, es);
		sift_v6_explain_lookup_joins(&st->css, st->spec->ext, st->par != NULL ? sift_v6_par_node_lookup_rows(st->par) : 0, es);
	}
	sift_v6_explain_doc_reads(st->sources[0].spec, RelationGetDescr(source_host(&st->sources[0])), es);
	if (st->star_passes > 1)
		ExplainPropertyInteger("Star Passes", NULL, st->star_passes, es);
	if (st->star != NULL && sift_v6_star_key_filters(st->star) > 0)
		ExplainPropertyInteger("Join Key Filters", NULL, sift_v6_star_key_filters(st->star), es);
	if (st->star != NULL && sift_v6_star_cache(st->star, &dim_hits, &dim_built))
		ExplainPropertyText("Dimension Cache", psprintf("%u hit, %u built", dim_hits, dim_built), es);
	if (st->star_shared > 0)
		ExplainPropertyInteger("Shared Dimensions", NULL, st->star_shared, es);
	if (st->star != NULL)
		sift_v6_found_explain(sift_v6_star_found_stats(st->star), es);
	if (st->star != NULL && sift_v6_star_leaf_reads(st->star) > 0)
		ExplainPropertyInteger("Parent Leaf Reads", NULL, (int64) sift_v6_star_leaf_reads(st->star), es);
	sift_v6_gpu_explain(&st->gpu, es);
	sift_v6_explain_scan_stats(&st->stats, &ex);
	ex.dict_shared_hits = sift_stat_v[SIFT_STAT_DICT_SHARED_HITS] - st->dict_shared0[0];
	ex.dict_shared_misses = sift_stat_v[SIFT_STAT_DICT_SHARED_MISSES] - st->dict_shared0[1];
	if (st->par != NULL)
		sift_v6_par_node_explain(st->par, &ex);
	if (st->par != NULL && !es->analyze)
		ExplainPropertyText("Parallel Strategy", ex.par_strategy, es);
	if (es->verbose && st->spec->serial_because != NULL)
		ExplainPropertyText("Serial Because", st->spec->serial_because, es);
	if (es->analyze)
		sift_agg_explain_v6(es, &ex, sift_simd_level_name(sift_cpu.active), 0, 0);
}

static Size
v6_par_estimate(CustomScanState *node, ParallelContext *pcxt)
{
	return sift_v6_par_node_estimate(((SiftAggState *) node)->par, pcxt);
}

static void
v6_par_initialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	sift_v6_par_node_initialize(((SiftAggState *) node)->par, pcxt, coordinate);
}

static void
v6_par_reinitialize(CustomScanState *node, ParallelContext *pcxt, void *coordinate)
{
	sift_v6_par_node_reinitialize(((SiftAggState *) node)->par, pcxt, coordinate);
}

static void
v6_par_worker(CustomScanState *node, shm_toc *toc, void *coordinate)
{
	sift_v6_par_node_worker(((SiftAggState *) node)->par, coordinate);
}

static void
v6_par_shutdown(CustomScanState *node)
{
	SiftAggState    *st = (SiftAggState *) node;

	if (st->par != NULL)
		sift_v6_par_node_shutdown(st->par);
}

static const CustomExecMethods v6_exec_methods = {
	.CustomName = "Sift Aggregate",
	.BeginCustomScan = v6_begin,
	.ExecCustomScan = v6_exec,
	.EndCustomScan = v6_end,
	.ReScanCustomScan = v6_rescan,
	.ExplainCustomScan = v6_explain,
	.EstimateDSMCustomScan = v6_par_estimate,
	.InitializeDSMCustomScan = v6_par_initialize,
	.ReInitializeDSMCustomScan = v6_par_reinitialize,
	.InitializeWorkerCustomScan = v6_par_worker,
	.ShutdownCustomScan = v6_par_shutdown,
};

static Node *
v6_create_state(CustomScan *cscan)
{
	SiftAggState    *st = (SiftAggState *) newNode(sizeof(SiftAggState), T_CustomScanState);

	st->css.methods = &v6_exec_methods;
	return (Node *) st;
}

const CustomScanMethods sift_agg_v6_plan_methods = {"Sift Aggregate", v6_create_state};
const CustomScanMethods sift_agg_v6_ordered_plan_methods = {"Sift Ordered Scan", v6_create_state};
