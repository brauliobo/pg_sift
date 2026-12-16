/*
 * agg/topn/node.c - the node of Sift Top-N (agg/topn/topn.h): a run reads the units the format opens through the tournament (agg/topn/tourn.h), or sorts the rows the source gives in a tuplesort
 * bounded by offset + limit, computing an expression key (a member of a jsonb document, or a cast of it) with PostgreSQL's own expression on every row the WHERE keeps; then it gives the
 * winners' columns in order.
 */
#include "postgres.h"
#include "core/bounds.h"

#include "access/genam.h"
#include "access/table.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "common/int.h"
#include "executor/executor.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/optimizer.h"
#include "utils/lsyscache.h"
#include "utils/rel.h"
#include "agg/test_gucs.h"

#include "agg/agg.h"
#include "agg/cscan.h"
#include "core/compat.h"
#include "agg/source_rel.h"
#include "agg/gpu.h"
#include "agg/explain.h"
#include "agg/topn/rows.h"
#include "agg/order/bsort.h"
#include "agg/topn/topn.h"
#include "agg/topn/win_batch.h"
#include "core/errctx.h"
#include "core/explain.h"
#include "core/progress.h"
#include "core/memtrack.h"
#include "core/phase.h"

/* offset + limit for the tournament; false when a run must sort the rows it is given: LIMIT ALL, WITH TIES, a sum past SIFT_TOURN_MAX_K */
static bool
tournament_rows(const ParamListInfo params, const SiftAggTopNSpec *spec, uint64 *rows)
{
	int64		limit,
				offset = 0,
				sum;

	if (!sift_agg_topn_count_value(params, spec->limit, &limit))
		return false;
	sift_agg_topn_count_value(params, spec->offset, &offset);
	if (limit < 0 || offset < 0 || pg_add_s64_overflow(limit, offset, &sum) || sum > SIFT_TOURN_MAX_K)
		return false;
	*rows = limit == 0 ? 0 : (uint64) sum;
	return sift_tourn_fits(*rows, (uint64) work_mem * 1024 / 4);
}

static SiftTournament *
topn_tournament(MemoryContext cxt, const SiftAggTopNSpec *spec, SiftAggTopNSource *src)
{
	SiftTournSpec ts = {.nkeys = (uint8) spec->nkeys,.offset = 0,.limit = spec->rows,.with_ties = spec->with_ties};
	SiftTournament *t;

	for (int i = 0; i < spec->nkeys; i++)
		ts.keys[i] = spec->order[i];
	t = sift_tourn_create(cxt, &ts, (uint64) work_mem * 1024 / 4, NULL);
	if (spec->rows != 0)
	{
		src->seed(src->src, t);
		sift_tourn_run(t, &src->ops, src->src);
	}
	sift_tourn_finish(t);
	return t;
}

typedef struct TopNState
{
	CustomScanState css;
	SiftAggTopNSpec *spec;
	AttrNumber *attnos;
	int			nattrs;
	List	   *quals;
	MemoryContext cx;
	SiftAggTopNSource src;
	SiftTournament *tourn;
	SiftTopNWinBatch win_batch;
	struct ProgressRow *resources;
	SiftAggSource *sort_src;
	TupleTableSlot *sort_in;
	AttrNumber *payload;
	int			npayload;
	int		   *payload_pos;
	Datum	   *payload_values;
	bool	   *payload_nulls;
	int64		skip;			/* the OFFSET rows the node passes over */
	ExprState  *offset;			/* the OFFSET the node skips itself (skips_offset), evaluated at each run */
	SiftAggGpu	gpu;
	bool		ran;
	SiftBlockSort *sort;		/* the run that sorted its rows */
	TupleTableSlot *sorted;
	int64		ties_at;		/* WITH TIES: offset + limit, the rows given before only ties of the last follow (-1: no ties) */
	int64		given;
	TupleTableSlot *last;		/* WITH TIES: the last row given */
	TupleTableSlot *row;		/* the columns the sort run fetches of a row for its keys */
	AttrNumber *row_att;
	int			nrow;
	int			key_from[SIFT_TOURN_MAX_KEYS];	/* of a column key, its place in row */
	ExprState  *key_state[SIFT_TOURN_MAX_KEYS];	/* of an expression key (SiftAggTopNSpec.keyexpr), over row */
	ExprContext *keycx;
	int		   *keycol;
	FmgrInfo	eq[SIFT_TOURN_MAX_KEYS];
} TopNState;

static void
topn_begin(CustomScanState *node, EState *estate, int eflags)
{
	TopNState  *st = (TopNState *) node;
	const CustomScan *cs = (CustomScan *) node->ss.ps.plan;
	List	   *tlist = lsecond(cs->custom_private);
	sift_agg_test_wait();

	st->spec = sift_agg_topn_spec_unpack(linitial(cs->custom_private));
	st->quals = lthird(cs->custom_private);
	st->offset = st->spec->skips_offset ? ExecInitExpr((Expr *) st->spec->offset, &node->ss.ps) : NULL;
	st->nattrs = list_length(tlist);
	st->attnos = palloc(st->nattrs * sizeof(AttrNumber));
	foreach_node(TargetEntry, te, tlist)
		st->attnos[foreach_current_index(te)] = ((Var *) te->expr)->varattno;
}

static void
topn_release(TopNState *st)
{
	if (st->tourn != NULL)
		sift_tourn_free(st->tourn);
	sift_topn_win_batch_end(&st->win_batch);
	if (st->keycx != NULL)
	{
		FreeExprContext(st->keycx, true);
		st->keycx = NULL;
	}
	if (st->sort != NULL)
	{
		sift_bsort_end(st->sort);
		ExecDropSingleTupleTableSlot(st->sort_in);
		ExecDropSingleTupleTableSlot(st->sorted);
		ExecDropSingleTupleTableSlot(st->last);
		ExecDropSingleTupleTableSlot(st->row);
		st->sort_src->close(st->sort_src);
	}
	else if (st->row != NULL)
		ExecDropSingleTupleTableSlot(st->row);
	st->last = NULL;
	st->row = NULL;
	st->sort = NULL;
	st->sorted = NULL;
	sift_agg_gpu_end(&st->gpu);
	st->gpu = (SiftAggGpu) {0};
	if (st->src.close != NULL)
		st->src.close(st->src.src);
	if (st->cx != NULL)
		MemoryContextDelete(st->cx);
	st->tourn = NULL;
	st->resources = NULL;
	st->src = (SiftAggTopNSource) {0};
	st->cx = NULL;
	st->ran = false;
	st->npayload = 0;
}

/* the place in the row of the sort run of the column a Var of an expression key reads, added when it is not there yet */
static int
row_place(TopNState *st, const Var *v, Oid *typ, int32 *mod, Oid *coll)
{
	int			i = 0;

	while (i < st->nrow && st->row_att[i] != v->varattno)
		i++;
	if (i == st->nrow)
	{
		st->row_att[st->nrow++] = v->varattno;
		typ[i] = v->vartype;
		mod[i] = v->vartypmod;
		coll[i] = v->varcollid;
	}
	return i;
}

typedef struct RowVars
{
	TopNState  *st;
	Oid		   *typ;
	int32	   *mod;
	Oid		   *coll;
} RowVars;

static Node *
row_var_mutator(Node *n, RowVars *rv)
{
	if (n != NULL && IsA(n, Var))
	{
		Var		   *v = (Var *) copyObject(n);

		v->varattno = (AttrNumber) (row_place(rv->st, v, rv->typ, rv->mod, rv->coll) + 1);
		return (Node *) v;
	}
	return expression_tree_mutator(n, row_var_mutator, rv);
}

/* The row the sort run fetches for its keys: the column keys (their attributes of the table in key_att, 0 for an expression), then the columns the expression keys read, which they read
 * by their place in it */
static void
key_row_init(TopNState *st, EState *estate, const SiftAggInput *in, AttrNumber *key_att)
{
	const SiftAggTopNSpec *spec = st->spec;
	int			most = spec->nkeys;
	RowVars		rv = {.st = st};
	TupleDesc	desc;

	for (int k = 0; k < spec->nkeys; k++)
		most += list_length(pull_var_clause(spec->keyexpr[k], 0));
	rv.typ = palloc_array(Oid, most);
	rv.mod = palloc_array(int32, most);
	rv.coll = palloc_array(Oid, most);
	st->row_att = palloc_array(AttrNumber, most);
	st->nrow = 0;
	for (int k = 0; k < spec->nkeys; k++)
	{
		key_att[k] = spec->keyexpr[k] != NULL ? InvalidAttrNumber : (AttrNumber) sift_agg_input_attno(in, spec->key[k].attno);
		if (key_att[k] == InvalidAttrNumber)
			continue;
		st->key_from[k] = st->nrow;
		rv.typ[st->nrow] = spec->key[k].typid;
		rv.mod[st->nrow] = -1;
		rv.coll[st->nrow] = spec->collation[k];
		st->row_att[st->nrow++] = key_att[k];
	}
	for (int k = 0; k < spec->nkeys; k++)
		st->key_state[k] = spec->keyexpr[k] == NULL ? NULL : ExecInitExpr((Expr *) row_var_mutator(spec->keyexpr[k], &rv), NULL);
	desc = CreateTemplateTupleDesc(st->nrow);
	for (int i = 0; i < st->nrow; i++)
	{
		TupleDescInitEntry(desc, (AttrNumber) (i + 1), NULL, rv.typ[i], rv.mod[i], 0);
		TupleDescInitEntryCollation(desc, (AttrNumber) (i + 1), rv.coll[i]);
	}
	sift_tupdesc_finalize(desc);
	st->row = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	st->keycx = CreateExprContext(estate);
	st->keycx->ecxt_scantuple = st->row;
}

/* The sort keys of the row of the tag into the input of the sort: its columns, and what PostgreSQL computes of them for an expression key, on every row the WHERE keeps as its own sort does
 * (a cast that raises for one of them raises here); false: the row is not visible */
static bool
row_keys(TopNState *st, uint64 tag, TupleTableSlot *input)
{
	TupleTableSlot *row = st->row;

	ExecClearTuple(row);
	if (!st->sort_src->fetch(st->sort_src, tag, st->row_att, st->nrow, row->tts_values, row->tts_isnull))
		return false;
	ExecStoreVirtualTuple(row);
	ResetExprContext(st->keycx);
	for (int k = 0; k < st->spec->nkeys; k++)
		if (st->key_state[k] == NULL)
		{
			input->tts_values[k] = row->tts_values[st->key_from[k]];
			input->tts_isnull[k] = row->tts_isnull[st->key_from[k]];
		}
		else
			input->tts_values[k] = ExecEvalExprSwitchContext(st->key_state[k], st->keycx, &input->tts_isnull[k]);
	return true;
}

static void
topn_sort_rows(TopNState *st, EState *estate, const SiftAggInput *in, const SiftAggVexpr *quals)
{
	const SiftAggTopNSpec *spec = st->spec;
	TupleDesc	desc;
	AttrNumber	keys[SIFT_TOURN_MAX_KEYS],
				key_att[SIFT_TOURN_MAX_KEYS];
	bool		nullsfirst[SIFT_TOURN_MAX_KEYS];
	SiftAggBatch b;
	int64		limit,
				offset = 0,
				bound;
	MemoryContext old = MemoryContextSwitchTo(st->cx);

	st->sort_src = sift_agg_rel_open(estate, in, quals, false);
	st->payload = palloc_array(AttrNumber, st->nattrs);
	st->payload_pos = palloc_array(int, st->nattrs);
	st->payload_values = palloc_array(Datum, st->nattrs);
	st->payload_nulls = palloc_array(bool, st->nattrs);
	st->keycol = palloc_array(int, st->nattrs);
	key_row_init(st, estate, in, key_att);
	for (int k = 0; k < spec->nkeys; k++)
	{
		keys[k] = k + 1;
		nullsfirst[k] = spec->order[k].nulls_first;
		fmgr_info(get_opcode(get_equality_op_for_ordering_op(spec->sortop[k], NULL)), &st->eq[k]);
	}
	for (int i = 0; i < st->nattrs; i++)
	{
		int			k = 0;

		while (k < spec->nkeys && st->attnos[i] != key_att[k])
			k++;
		st->keycol[i] = k + 1;
		if (k == spec->nkeys)
		{
			st->payload[st->npayload] = st->attnos[i];
			st->payload_pos[st->npayload++] = i;
		}
	}
	desc = CreateTemplateTupleDesc(spec->nkeys + (st->npayload > 0));
	for (int k = 0; k < spec->nkeys; k++)
		TupleDescInitEntry(desc, keys[k], NULL, spec->key[k].typid, -1, 0);
	if (st->npayload > 0)
		TupleDescInitEntry(desc, spec->nkeys + 1, NULL, INT8OID, -1, 0);
	sift_tupdesc_finalize(desc);
	st->sort = sift_bsort_begin_tuple(st->cx, desc, spec->nkeys, keys, (Oid *) spec->sortop, (Oid *) spec->collation, nullsfirst,
                                            (uint64) work_mem * 1024, -1, false);
	st->sort_in = MakeSingleTupleTableSlot(desc, &TTSOpsVirtual);
	st->sorted = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	st->last = MakeSingleTupleTableSlot(desc, &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(old);
	sift_agg_topn_count_value(estate->es_param_list_info, spec->offset, &offset);
	st->ties_at = -1;
	if (sift_agg_topn_count_value(estate->es_param_list_info, spec->limit, &limit) && !pg_add_s64_overflow(limit, offset, &bound))
	{
		if (spec->with_ties)
			st->ties_at = limit == 0 ? 0 : bound;
		else if (bound >= 0 && bound <= INT_MAX)
			sift_bsort_set_bound(st->sort, bound);
	}
	while (st->sort_src->next(st->sort_src, &b))
	{
		TupleTableSlot *input = st->sort_in;

		CHECK_FOR_INTERRUPTS();
		for (int w = 0; w < (b.n + 63) / 64; w++)
			for (uint64 bits = b.mask != NULL ? b.mask[w] : ~UINT64CONST(0); bits != 0; bits &= bits - 1)
			{
				const int	r = w * 64 + __builtin_ctzll(bits);

				if (r >= b.n)
					break;
				ExecClearTuple(input);
				if (!row_keys(st, b.tag[r], input))
					continue;
				if (st->npayload > 0)
				{
					input->tts_values[spec->nkeys] = Int64GetDatum((int64) b.tag[r]);
					input->tts_isnull[spec->nkeys] = false;
				}
				sift_bsort_put_slot(st->sort, ExecStoreVirtualTuple(input));
			}
	}
	sift_bsort_finish(st->sort);
}

/* the row of the sort ties with the last row given: equal in every sort key, NULL equal to NULL */
static bool
topn_tie(TopNState *st)
{
	int			k = 0;

	for (; k < st->spec->nkeys; k++)
	{
		bool		null_a,
					null_b;
		const Datum a = slot_getattr(st->last, k + 1, &null_a),
					b = slot_getattr(st->sorted, k + 1, &null_b);

		if (null_a != null_b || (!null_a && !DatumGetBool(FunctionCall2Coll(&st->eq[k], st->spec->collation[k], a, b))))
			break;
	}
	return k == st->spec->nkeys;
}

/* the next row of the sort; WITH TIES, past offset + limit rows only those that tie with the last one given */
static TupleTableSlot *
topn_sorted_next(TopNState *st, TupleTableSlot *slot)
{
	const int	nkeys = st->spec->nkeys;
	bool		isnull;

	if (st->ties_at == 0 || !sift_bsort_get_slot(st->sort, true, st->sorted) ||
		(st->ties_at >= 0 && st->given >= st->ties_at && !topn_tie(st)))
		return NULL;
	if (++st->given == st->ties_at)
		ExecCopySlot(st->last, st->sorted);
	if (st->npayload > 0)
	{
		const uint64 tag = (uint64) DatumGetInt64(slot_getattr(st->sorted, nkeys + 1, &isnull));
		SiftAggSource *src = st->sort_src;
		const bool	fetched = src->fetch(src, tag, st->payload, st->npayload, st->payload_values, st->payload_nulls);

		SIFT_INVARIANT(fetched, "a row of the Top-N sort could not be fetched");
		for (int i = 0; i < st->npayload; i++)
		{
			slot->tts_values[st->payload_pos[i]] = st->payload_values[i];
			slot->tts_isnull[st->payload_pos[i]] = st->payload_nulls[i];
		}
	}
	for (int i = 0; i < st->nattrs; i++)
		if (st->keycol[i] <= nkeys)
			slot->tts_values[i] = slot_getattr(st->sorted, st->keycol[i], &slot->tts_isnull[i]);
	return ExecStoreVirtualTuple(slot);
}

/* ORDER BY one key LIMIT n that the order of the parts cannot answer early: the device takes the best rows of the parts it reads, and the tournament the rest */
static void
topn_device(TopNState *st, EState *estate, Relation index, SiftAggInput *in)
{
	SiftAggTopNDevice dev;
	Relation	heap;
	bool		taken;

	if (st->spec->is_table || st->spec->with_ties || st->src.device == NULL || st->spec->nkeys != 1)
		return;
	heap = table_open(index->rd_index->indrelid, AccessShareLock);
	taken = sift_agg_gpu_topn(st->spec, in, st->quals, heap, index, estate->es_snapshot, sift_agg_topn_leading_key_ordered(st->spec), st->cx, &st->gpu, &dev);
	table_close(heap, NoLock);
	if (taken)
		st->src.device(st->src.src, &dev);
}

/* the first row the node returns, past the rows it skips */
static void
topn_rewind(TopNState *st)
{
	st->given = st->skip;
	if (st->sort != NULL)
		sift_bsort_skip(st->sort, st->skip);
	else
	{
		sift_topn_win_batch_reset(&st->win_batch);
		sift_tourn_rewind(st->tourn, (uint64) st->skip);
	}
}

static void
topn_run(TopNState *st, EState *estate)
{
	sift_phase_visit(sift_resource_id(agg_topn_execute, topn_run_visits, count));
	SiftAggInput in;
	SiftAggVexpr quals;
	bool		compiled,
				opened;
	bool		(*topn_open) (EState *estate, const SiftAggTopNSpec *spec, const SiftAggInput *in, const SiftAggVexpr *quals, List *clauses, SiftAggTopNSource *dst);
	Relation	source = sift_agg_source_open(st->spec->indexoid, st->spec->is_table, AccessShareLock, &in);
	const SiftOrderOps *order = st->spec->is_table ? NULL : sift_store_order_ops(st->spec->indexoid, false);

	st->spec->skip = (uint64) (st->skip = sift_agg_offset_value(st->offset, st->css.ss.ps.ps_ExprContext));
	sift_agg_source_enter(source, st->spec->is_table, estate->es_snapshot);
	st->cx = sift_mem_allocset_create(estate->es_query_cxt, "sift agg topn");
	sift_agg_input_bind(&in, estate);
	compiled = sift_agg_vexpr_quals(st->cx, st->quals, st->spec->rti, estate->es_param_list_info, &in, &quals);
	SIFT_INVARIANT(compiled, "the quals of the Top-N scan of relation %u are not compiled", st->spec->indexoid);
	st->ran = true;
	topn_open = !sift_agg_topn_tournament_keys_ok(st->spec) ? NULL : st->spec->is_table ? sift_agg_topn_table_open : order != NULL ? order->topn_open : NULL;
	opened = topn_open != NULL && tournament_rows(estate->es_param_list_info, st->spec, &st->spec->rows) &&
		topn_open(estate, st->spec, &in, st->quals == NIL ? NULL : &quals, st->quals, &st->src);
	if (!opened)
	{
		sift_agg_source_close(source, st->spec->is_table, NoLock);
		topn_sort_rows(st, estate, &in, st->quals == NIL ? NULL : &quals);
		topn_rewind(st);
		return;
	}
	topn_device(st, estate, source, &in);
	bool		report = st->src.unsorted_f2 && st->gpu.run == NULL;

	if (report)
	{
		SiftPhaseInputs inputs = sift_phase_inputs();

		inputs.limit_rows = sift_bound_value(st->spec->rows);
		inputs.offset_rows = sift_bound_value(0);
		sift_progress_enter(source, SIFT_PHASE_agg_topn_f2_expand, &inputs);
	}
	sift_agg_source_close(source, st->spec->is_table, NoLock);
	st->tourn = topn_tournament(st->cx, st->spec, &st->src);
	sift_topn_win_batch_init(&st->win_batch, st->cx);
	if (report)
	{
		sift_progress_value(sift_resource_id(agg_topn_f2_expand, frontier_tokens, tokens), 0);
		st->resources = sift_progress_finish(estate->es_instrument ? st->cx : NULL);
	}
	st->skip -= (int64) st->src.skipped;
	topn_rewind(st);
}

static TupleTableSlot *
topn_next(ScanState *ss)
{
	TopNState  *st = (TopNState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;
	SiftErrCtx	ctx;

	if (!st->ran)
	{
		sift_errctx_push(&ctx, st->spec->indexoid);
		topn_run(st, ss->ps.state);
		sift_errctx_pop(&ctx);
	}
	ExecClearTuple(slot);
	if (st->sort != NULL)
		return topn_sorted_next(st, slot);
	if (!sift_topn_win_batch_next(&st->win_batch, st->tourn, &st->src, st->attnos, st->nattrs, st->spec->indexoid, slot))
		return NULL;
	return slot;
}

static bool
topn_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static TupleTableSlot *
topn_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, topn_next, topn_recheck);
}

static void
topn_end(CustomScanState *node)
{
	topn_release((TopNState *) node);
}

/* a scan again with the same parameters gives the same rows: the winners are kept; other parameters make another tournament */
static void
topn_rescan(CustomScanState *node)
{
	TopNState  *st = (TopNState *) node;

	if (node->ss.ps.chgParam != NULL)
		topn_release(st);
	if (st->sort != NULL)
		sift_bsort_rescan(st->sort);
	if (st->ran)
		topn_rewind(st);
	sift_cscan_rescan(node);
}

void
sift_agg_topn_explain_fetches(ExplainState *es, uint64 n)
{
	SiftExplainLine ln;

	sift_explain_begin(&ln, es, "Ordered Read");
	sift_explain_int(&ln, "Heap Fetches", NULL, "heap fetches", (int64) n, SIFT_XI_KEEP);
	sift_explain_end(&ln);
}

static void
topn_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	TopNState  *st = (TopNState *) node;

	sift_agg_explain_index(es, st->spec->indexoid, st->spec->is_table);
	sift_agg_topn_explain(es, st->spec->desc, sift_agg_topn_bound(st->spec->limit, st->spec->offset), false, st->spec->with_ties);
	if (es->verbose && st->spec->serial_because != NULL)
		ExplainPropertyText("Parallel Restriction", st->spec->serial_because, es);
	sift_agg_gpu_explain(&st->gpu, es);
	if (st->resources || (!es->analyze && !st->spec->is_table))
		sift_progress_explain(es, SIFT_PHASE_agg_topn_f2_expand, st->resources);
	if (st->tourn != NULL && st->src.global_order)
		ExplainPropertyText("Read Order", "Global index order", es);
	if (es->analyze && st->src.fetches != NULL)
		sift_agg_topn_explain_fetches(es, st->src.fetches(st->src.src));
	if (st->tourn != NULL)
	{
		const SiftTournStats *ts = sift_tourn_stats(st->tourn);
		const SiftAggSkipStats none = {0}, *skips = st->src.skips != NULL ? st->src.skips : &none;

		if (es->verbose && ts->frontier_capacity)
		{
			if (ts->unsorted_granules)
				sift_explain_resource(es, SIFT_RESOURCE_agg_topn_f2_expand_frontier_tokens);
			sift_agg_explain_count(es, "Frontier Tokens", ts->frontier_tokens);
			sift_agg_explain_count(es, "Frontier Capacity", ts->frontier_capacity);
			sift_agg_explain_count(es, "Frontier Pushes", ts->frontier_pushes);
			sift_agg_explain_count(es, "Frontier Pops", ts->frontier_pops);
			sift_agg_explain_count(es, "Frontier Comparisons", ts->frontier_comparisons);
			sift_agg_explain_count(es, "Frontier Bytes", ts->frontier_bytes);
			sift_agg_explain_count(es, "Source Metadata Bytes", ts->source_bytes);
			sift_agg_explain_count(es, "Source Live Bytes", ts->source_live);
			sift_agg_explain_count(es, "Tie Buffer Bytes", ts->tie_bytes);
			sift_agg_explain_count(es, "Unsorted Granules", ts->unsorted_granules);
			sift_agg_explain_count(es, "Key Rows", ts->key_rows);
			if (ts->simd_pruned_rows > 0)
				sift_agg_explain_count(es, "Top-N SIMD Pruned Rows", ts->simd_pruned_rows);
			if (ts->secondary_rows_decoded > 0)
				sift_agg_explain_count(es, "Secondary Key Rows Decoded", ts->secondary_rows_decoded);
		}
		sift_agg_explain_count(es, "Top-N Candidate Rows", (int64) st->spec->rows);
		sift_agg_explain_count(es, "Partitions Skipped", (int64) (ts->partitions_pruned + skips->partitions));
		sift_agg_explain_count(es, "Storage Parts Skipped", (int64) (ts->parts_pruned + skips->parts));
		sift_agg_explain_count(es, "Granules Scanned", (int64) ts->granules_scanned);
		sift_agg_explain_count(es, "Granules Pruned", (int64) (ts->granules_pruned + skips->granules));
	}
}

static const CustomExecMethods topn_exec_methods = {
	.CustomName = "Sift Top-N", .BeginCustomScan = topn_begin, .ExecCustomScan = topn_exec,
	.EndCustomScan = topn_end, .ReScanCustomScan = topn_rescan, .ExplainCustomScan = topn_explain,
};

SIFT_CSCAN_CREATE_STATE(topn_create_state, TopNState, topn_exec_methods, NULL)

const CustomScanMethods sift_agg_topn_plan_methods = {"Sift Top-N", topn_create_state};
