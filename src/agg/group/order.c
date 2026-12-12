/*
 * agg/group/order.c - the groups of the node in the order of SiftAggSpec.ord (agg/group/order.h). The node's tuple is sorted as it is, with one more column for each item that sorts by an
 * expression of its key (a COALESCE of it, a flag): that column is the expression on the node's tuple, and the tuple leaves without it.
 */
#include "postgres.h"

#include "access/tupdesc.h"
#include "catalog/pg_statistic.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/nodeFuncs.h"
#include "nodes/primnodes.h"
#include "utils/memutils.h"
#include "utils/rel.h"
#include "utils/syscache.h"
#include "utils/lsyscache.h"

#include "agg/group/order.h"
#include "agg/order/bsort.h"
#include "agg/scan_src.h"
#include "agg/sweep.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/limits.h"

struct SiftAggOrder
{
	MemoryContext cx;
	const SiftAggSpec *spec;
	TupleDesc	desc;			/* the tuple the sort takes */
	SiftAggSweep *sweep;			/* the groups come as the bands of a sweep, each sorted by itself (NULL: one sort of them all) */
	uint32		batches;		/* the bands sorted */
	uint64		spills;			/* the spills of their group tables */
	SiftBlockSort *sort;
	TupleTableSlot *in;			/* the node's tuple and the expressions of the keys, as the sort takes it */
	TupleTableSlot *out;		/* ... and as it gives it back */
	int			natts;			/* the columns of the node's tuple */
	ExprState  *expr[SIFT_AGG_MAX_TOPK_ITEMS];	/* of each item that sorts by an expression of its key, that expression on the node's tuple */
	ExprContext *econtext;
	uint64		groups;
};

static const Expr *
expr_of(const SiftAggSpec *spec, int i)
{
	return spec->ord_expr != NIL ? list_nth(spec->ord_expr, i) : NULL;
}

/* The node's columns, then one for each item that sorts by an expression of its key */
static TupleDesc
sort_desc(const SiftAggSpec *spec, TupleDesc node)
{
	int			nexpr = 0;
	TupleDesc	d;

	for (int i = 0; i < spec->nord; i++)
		nexpr += expr_of(spec, i) != NULL;
	d = CreateTemplateTupleDesc(node->natts + nexpr);
	for (int a = 0; a < node->natts; a++)
		TupleDescCopyEntry(d, a + 1, node, a + 1);
	for (int i = 0, a = node->natts; i < spec->nord; i++)
	{
		const Node *e = (const Node *) expr_of(spec, i);

		if (e == NULL)
			continue;
		TupleDescInitEntry(d, ++a, NULL, exprType(e), exprTypmod(e), 0);
		TupleDescInitEntryCollation(d, a, exprCollation(e));
	}
	sift_tupdesc_finalize(d);
	return d;
}

static void
sort_begin(SiftAggOrder *o, const SiftAggSpec *spec, TupleDesc desc)
{
	AttrNumber	att[SIFT_AGG_MAX_TOPK_ITEMS];
	Oid			op[SIFT_AGG_MAX_TOPK_ITEMS],
				coll[SIFT_AGG_MAX_TOPK_ITEMS];
	bool		nulls_first[SIFT_AGG_MAX_TOPK_ITEMS];
	uint64		budget = Min((uint64) work_mem * 1024, (uint64) sift_limit(bsort_bytes, MaxAllocSize / 4));

	for (int i = 0, extra = o->natts; i < spec->nord; i++)
	{
		att[i] = expr_of(spec, i) != NULL ? ++extra : spec->ord[i].pos + 1;
		op[i] = spec->ord[i].sortop;
		coll[i] = spec->ord[i].collid;
		nulls_first[i] = spec->ord[i].nulls_first;
	}
	o->sort = sift_bsort_begin_tuple(o->cx, desc, spec->nord, att, op, coll, nulls_first, budget, -1, false);
}

/* The node's tuple in slot, and the expressions of the keys on it, into the sort */
static void
sort_put(SiftAggOrder *o, const SiftAggSpec *spec, const TupleTableSlot *slot)
{
	TupleTableSlot *in = o->in;

	ExecClearTuple(in);
	memcpy(in->tts_values, slot->tts_values, o->natts * sizeof(Datum));
	memcpy(in->tts_isnull, slot->tts_isnull, o->natts * sizeof(bool));
	memset(in->tts_isnull + o->natts, true, (o->desc->natts - o->natts) * sizeof(bool));
	ExecStoreVirtualTuple(in);
	o->econtext->ecxt_scantuple = in;
	for (int i = 0, a = o->natts; i < spec->nord; i++)
		if (o->expr[i] != NULL)
		{
			in->tts_values[a] = ExecEvalExpr(o->expr[i], o->econtext, &in->tts_isnull[a]);
			a++;
		}
	sift_bsort_put_slot(o->sort, in);
	ResetExprContext(o->econtext);
	o->groups++;
}

/* Every group next gives into a new sort, done (the sorts of the bands of a sweep follow one another) */
static void
sort_groups(SiftAggOrder *o, TupleTableSlot *slot, SiftAggGroupNext next, void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(o->cx);
	/* MEM[MEM-AGG-25]: agg transient contexts: the group order's per-group scratch (the by-reference values of one group the node makes before the sort copies them; reset after every group) */
	MemoryContext row = sift_mem_allocset_create(o->cx, "sift agg group order row");

	sort_begin(o, o->spec, o->desc);
	MemoryContextSwitchTo(row);
	while (next(arg, slot))
	{
		sort_put(o, o->spec, slot);
		MemoryContextReset(row);
	}
	MemoryContextSwitchTo(o->cx);
	MemoryContextDelete(row);
	sift_bsort_finish(o->sort);
	MemoryContextSwitchTo(old);
}

SiftAggOrder *
sift_agg_order_run(MemoryContext cx, const SiftAggSpec *spec, TupleTableSlot *slot, SiftAggSweep *sweep, SiftAggGroupNext next, void *arg)
{
	MemoryContext old = MemoryContextSwitchTo(cx);
	SiftAggOrder *o = palloc0(sizeof(SiftAggOrder));

	o->cx = cx;
	o->spec = spec;
	o->sweep = sweep;
	o->natts = slot->tts_tupleDescriptor->natts;
	o->desc = sort_desc(spec, slot->tts_tupleDescriptor);
	o->in = MakeSingleTupleTableSlot(o->desc, &TTSOpsVirtual);
	o->out = MakeSingleTupleTableSlot(o->desc, &TTSOpsMinimalTuple);
	o->econtext = CreateStandaloneExprContext();
	for (int i = 0; i < spec->nord; i++)
		o->expr[i] = expr_of(spec, i) != NULL ? ExecInitExpr((Expr *) expr_of(spec, i), NULL) : NULL;
	MemoryContextSwitchTo(old);
	if (sweep == NULL)
		sort_groups(o, slot, next, arg);
	return o;
}

static bool
band_next(void *arg, TupleTableSlot *slot)
{
	return sift_agg_group_next(arg, slot->tts_values, slot->tts_isnull);
}

/* The groups of the next band of the sweep, sorted: every group of a band sorts before those of the next. False after the last band */
static bool
next_band(SiftAggOrder *o, TupleTableSlot *slot)
{
	SiftAggGroup *g = sift_agg_sweep_next(o->sweep);

	if (g == NULL)
		return false;
	if (o->sort != NULL)
		sift_bsort_end(o->sort);
	sort_groups(o, slot, band_next, g);
	sift_agg_sweep_done(o->sweep, g);
	o->batches++;
	o->spills = sift_agg_sweep_spills(o->sweep);
	return true;
}

bool
sift_agg_order_next(SiftAggOrder *o, TupleTableSlot *slot)
{
	while (o->sort == NULL || !sift_bsort_get_slot(o->sort, true, o->out))
		if (o->sweep == NULL || !next_band(o, slot))
			return false;
	slot_getsomeattrs(o->out, o->natts);
	memcpy(slot->tts_values, o->out->tts_values, o->natts * sizeof(Datum));
	memcpy(slot->tts_isnull, o->out->tts_isnull, o->natts * sizeof(bool));
	return true;
}

void
sift_agg_order_end(SiftAggOrder *o)
{
	if (o->sort != NULL)
		sift_bsort_end(o->sort);
	if (o->sweep != NULL)
		sift_agg_sweep_end(o->sweep);
	ExecDropSingleTupleTableSlot(o->in);
	ExecDropSingleTupleTableSlot(o->out);
	FreeExprContext(o->econtext, true);
}

/*
 * The rows of a value of the column, as the statistics of its table say: max_rows those of its most common value, and whether most rows have a value of their own (a key of it groups the rows
 * one by one, and is no key the sweep reads)
 */
static bool
column_spread(const SiftAggScanSrc *src, AttrNumber attno, double *max_rows)
{
	const AttrNumber hatt = src->index->rd_index->indkey.values[attno - 1];
	HeapTuple	tp = SearchSysCache3(STATRELATTINH, ObjectIdGetDatum(RelationGetRelid(src->heap)), Int16GetDatum(hatt), BoolGetDatum(false));
	const double rows = src->heap->rd_rel->reltuples;
	AttStatsSlot mcv;
	float4		nd;

	*max_rows = 0;
	if (!HeapTupleIsValid(tp))
		return true;
	nd = ((Form_pg_statistic) GETSTRUCT(tp))->stadistinct;
	if (get_attstatsslot(&mcv, tp, STATISTIC_KIND_MCV, InvalidOid, ATTSTATSSLOT_NUMBERS))
	{
		*max_rows = mcv.nnumbers > 0 ? mcv.numbers[0] * rows : 0;
		free_attstatsslot(&mcv);
	}
	ReleaseSysCache(tp);
	return !(nd < -0.5f || (nd > 0 && nd * 2.0 >= rows));
}

/* The sweep of the groups in the order of the first order key, when it is a key of a column or a bin of one and the groups the planner expects do not fit hash memory */
SiftAggSweep *
sift_agg_order_sweep(const SiftAggSpec *spec, const SiftAggScanSrc *src, int nsources, Snapshot snap, SiftAggScanStats *stats, TupleDesc desc)
{
	const SiftAggTopKItem *first = &spec->ord[0];
	SiftAggSweepLead lead;
	bool		reverse = false;

	if (spec->nord == 0 || nsources != 1 || src->index == NULL || spec->ext != NULL || OidIsValid(spec->text_indexoid) || spec->nsets > 0 || first->pos >= spec->nkeys ||
		expr_of(spec, 0) != NULL || (double) spec->groups_est * SWEEP_GROUP_BYTES <= (double) get_hash_memory_limit() ||
		!sift_agg_sweep_lead_col(spec, &spec->key[first->pos], first->pos, &lead))
		return NULL;
	if (lead.bin == NULL && !column_spread(src, lead.attno, &lead.value_rows))
		return NULL;
	get_equality_op_for_ordering_op(first->sortop, &reverse);
	lead.desc = reverse;
	lead.nulls_first = first->nulls_first;
	return sift_agg_sweep_begin(spec, src, snap, stats, desc, &lead);
}

void
sift_agg_explain_groups(const SiftAggSpec *spec, const SiftAggOrder *o, uint64 spills, ExplainState *es)
{
	StringInfoData line;

	if (o == NULL || !es->analyze)
		return;
	spills = o->sweep != NULL ? o->spills : spills;
	if (es->format != EXPLAIN_FORMAT_TEXT)
	{
		if (o->sweep == NULL && sift_bsort_spilled(o->sort))
		{
			const SiftBsStats *st = sift_bsort_stats(o->sort);

			ExplainPropertyUInteger("Sort Initial Runs", NULL, st->initial_runs, es);
			ExplainPropertyUInteger("Sort Peak Headers", NULL, st->peak_headers, es);
			ExplainPropertyUInteger("Sort Fan-in", NULL, st->fan, es);
			ExplainPropertyUInteger("Sort Budget", NULL, st->budget, es);
			ExplainPropertyUInteger("Sort Peak Bytes", NULL, st->peak_bytes, es);
			ExplainPropertyUInteger("Sort Input Buffer", NULL, st->input_buffer, es);
			ExplainPropertyUInteger("Sort Run Comparisons", NULL, st->run_comparisons, es);
			ExplainPropertyUInteger("Sort Merge Comparisons", NULL, st->merge_comparisons, es);
			ExplainPropertyUInteger("Sort Merge Rows", NULL, st->merge_rows, es);
			ExplainPropertyUInteger("Sort Run Bytes", NULL, st->run_bytes, es);
			ExplainPropertyUInteger("Sort Bytes Written", NULL, st->written, es);
			ExplainPropertyUInteger("Sort Bytes Read", NULL, st->read, es);
		}
		ExplainPropertyUInteger("Groups Sorted", NULL, o->groups, es);
		ExplainPropertyInteger("Group Sort Key Count", NULL, spec->nord, es);
		ExplainPropertyUInteger("Group Output Batches", NULL, o->batches, es);
		ExplainPropertyUInteger("Group Hash Table Spills", NULL, spills, es);
		return;
	}
	initStringInfo(&line);
	appendStringInfo(&line, UINT64_FORMAT " groups (%d order keys)", o->groups, spec->nord);
	if (o->batches > 0)
		appendStringInfo(&line, ", %u group stream batches", o->batches);
	if (spills > 0)
		appendStringInfo(&line, ", " UINT64_FORMAT " group table spills", spills);
	ExplainPropertyText("Group Order", line.data, es);
}
