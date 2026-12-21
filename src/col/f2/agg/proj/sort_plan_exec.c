/*
 * col/f2/agg/proj/sort_plan_exec.c - execution node for Sift Projection Scan
 * (col/f2/agg/proj/sort_plan.h).
 */
/* check-memory: allow-allocs every array here follows the columns and quals of one statement, not the rows of the table */
#include "postgres.h"

#include "access/genam.h"
#include "access/stratnum.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_class_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "commands/explain.h"
#include "executor/executor.h"
#include "miscadmin.h"
#include "nodes/extensible.h"
#include "nodes/makefuncs.h"
#include "nodes/nodeFuncs.h"
#include "optimizer/appendinfo.h"
#include "optimizer/clauses.h"
#include "optimizer/cost.h"
#include "optimizer/optimizer.h"
#include "optimizer/pathnode.h"
#include "optimizer/paths.h"
#include "optimizer/restrictinfo.h"
#include "parser/parsetree.h"
#include "storage/bufmgr.h"
#include "utils/array.h"
#include "utils/builtins.h"
#include "utils/lsyscache.h"
#include "core/limits.h"
#include "core/steps.h"
#include "utils/uuid.h"
#include "utils/rel.h"
#include "utils/tuplesort.h"

#include "agg/cscan.h"
#include "agg/plan_id.h"
#include "agg/plan/index_advice.h"
#include "agg/refuse.h"
#include "agg/safety.h"
#include "agg/vet.h"
#include "col/f2/agg/proj/sort_ios.h"
#include "col/f2/agg/proj/ctx.h"
#include "col/f2/agg/proj/key.h"
#include "col/f2/agg/proj/plan_am.h"
#include "col/f2/agg/proj/sort_exec.h"
#include "col/f2/agg/proj/sort_limit.h"
#include "col/f2/agg/proj/sort_plan.h"
#include "col/am.h"
#include "col/am/format_ops.h"
#include "col/col.h"
#include "col/f2/f2.h"
#include "col/f2/meta.h"
#include "agg/join/join.h"
#include "agg/scan_src.h"
#include "core/catalog.h"
#include "core/compat.h"
#include "core/horizon.h"
#include "core/memtrack.h"
#include "core/opclass.h"
#include "core/store/ops.h"
#include "table/dispatch.h"
#include "table/f2/cost_hook.h"
#include "table/f2/slot.h"
#include "col/f2/agg/proj/sort_plan_internal.h"

typedef struct ProjSortState
{
	CustomScanState css;
	SortSpec   *spec;
	Relation	index;
	Relation    derived;
	bool        guard;
	SiftF2Store *store;
	SiftAggProjHost host;
	MemoryContext cx;
	SiftAggSortScan *scan;
	Tuplesortstate *sort;
	TupleTableSlot *vet_slot;
	SiftProjVetCache vet_cache;
	IndexFetchTableData *fetch;	/* the relation's index fetch: on a sift_col the heap's, which follows a HOT chain from the root the projection holds; on a sift_table the lazy one, which decodes only the columns the statement reads */
	TupleTableSlot *sort_slot;
	Buffer		vmbuf;			/* ios: the page of the relation's visibility map in hand */
	int64		nfetch;			/* ios: the rows the relation had to give because their page is not all visible */
	TableScanDesc rel_scan;		/* no projection serves a statement with no ORDER BY: the relation is scanned and the quals of the node keep its rows */
	bool		began;
} ProjSortState;

static Relation
owner_of(const ProjSortState *st)
{
	return st->index != NULL ? st->index : st->css.ss.ss_currentRelation;
}

/* The version of the row at tid that the statement's snapshot sees, in slot: a sift_col row is found from the address of its index entry, the root of its HOT chain */
static bool
fetch_visible(ProjSortState *st, uint64 tid, TupleTableSlot *slot)
{
	return sift_agg_vet_fetch_tid(st->fetch, st->css.ss.ps.state->es_snapshot, slot, tid);
}

/* The row of vet_slot in the kind of slot the quals and the target list of the node were compiled for: a statement that reads cells only has a virtual slot of its own, which the relation's tuple is copied to */
static TupleTableSlot *
scan_slot_of_vet(ProjSortState *st)
{
	TupleTableSlot *scan = st->css.ss.ss_ScanTupleSlot;

	return scan->tts_ops == st->vet_slot->tts_ops ? st->vet_slot : ExecCopySlot(scan, st->vet_slot);
}

/* The version of the row at tid the snapshot sees, in the slot of the scan */
static bool
fetch_row(ProjSortState *st, uint64 tid, TupleTableSlot *slot)
{
	if (sift_proj_vet_cache_take(&st->vet_cache, tid, slot))
	{
		st->nfetch += st->spec->ios;
		return true;
	}
	if (!st->spec->ios)
		return fetch_visible(st, tid, slot);
	st->nfetch++;
	if (!fetch_visible(st, tid, st->vet_slot))
		return false;
	ExecCopySlot(slot, st->vet_slot);
	return true;
}

/* Whether the row at tid is visible and, when quals, the statement's quals hold on it: the row of a cell the projection could not judge */
static bool
vet_row(void *arg, SiftVisF2Guard *guard, uint64 tid, bool quals)
{
	ProjSortState  *st = arg;
	ExprContext *econtext = st->css.ss.ps.ps_ExprContext;
	bool		ok = true;

	if (!quals && st->index != NULL && sift_agg_sort_ios_answers(guard, st->css.ss.ps.state->es_snapshot, st->css.ss.ss_currentRelation, tid, &st->vmbuf))
		return true;
	if (!fetch_visible(st, tid, st->vet_slot))
		return false;
	if (quals)
	{
		econtext->ecxt_scantuple = scan_slot_of_vet(st);
		ok = ExecQual(st->css.ss.ps.qual, econtext);
		ResetExprContext(econtext);
	}
	if (ok)
		sift_proj_vet_cache_put(&st->vet_cache, st->cx, tid, st->vet_slot);
	return ok;
}

/* No projection serves the statement: the relation's rows that satisfy its quals, the first limit of them in the order of the statement (all of them, as they come, when it has no order) */
static void
sort_relation(ProjSortState *st)
{
	const SortSpec *s = st->spec;
	Relation	heap = st->css.ss.ss_currentRelation;
	TupleDesc	td = RelationGetDescr(heap);
	TableScanDesc scan = sift_table_beginscan(heap, st->css.ss.ps.state->es_snapshot, 0, NULL);
	ExprContext *econtext = st->css.ss.ps.ps_ExprContext;
	MemoryContext old;

	if (s->norder == 0)
	{
		st->rel_scan = scan;
		return;
	}
	old = MemoryContextSwitchTo(st->cx);
	st->sort = tuplesort_begin_heap(td, s->norder, (AttrNumber *) s->heap_att, (Oid *) s->sortop, (Oid *) s->collid, (bool *) s->nulls_first, work_mem, NULL, TUPLESORT_ALLOWBOUNDED);
	st->sort_slot = MakeSingleTupleTableSlot(td, &TTSOpsMinimalTuple);
	MemoryContextSwitchTo(old);
	if (s->limit > 0)
		tuplesort_set_bound(st->sort, s->limit);
	while (table_scan_getnextslot(scan, ForwardScanDirection, st->vet_slot))
	{
		CHECK_FOR_INTERRUPTS();
		econtext->ecxt_scantuple = scan_slot_of_vet(st);
		if (ExecQual(st->css.ss.ps.qual, econtext))
			tuplesort_puttupleslot(st->sort, st->vet_slot);
		ResetExprContext(econtext);
	}
	table_endscan(scan);
	tuplesort_performsort(st->sort);
}

/* The keys and the bound are read from the parameters when each scan begins: a rescan has those of the outer row */
static void
sort_begin_scan(ProjSortState *st)
{
	SortSpec   *s = st->spec;
	SiftProjPred *preds;
	SiftAggProjQuery q;
	MemoryContext old;

	st->began = true;
	sift_agg_source_enter(owner_of(st), st->index == NULL, st->css.ss.ps.state->es_snapshot);
	st->cx = sift_mem_allocset_create(st->css.ss.ps.state->es_query_cxt, "sift proj sort scan");
	old = MemoryContextSwitchTo(st->cx);
	sift_agg_proj_sort_keys(s, s->key_list, st->css.ss.ps.ps_ExprContext);
	s->limit = s->null_arg ? 0 : sift_agg_sort_exec_limit(s->limit_expr, s->offset_expr, st->css.ss.ps.ps_ExprContext);
	if (s->limit == 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	st->vet_slot = table_slot_create(st->css.ss.ss_currentRelation, NULL);
	st->fetch = sift_table_index_fetch_begin(st->css.ss.ss_currentRelation);
	st->host = (SiftAggProjHost) {.derived = st->derived,.rel = owner_of(st),.store = st->store,.heap = st->index != NULL ? st->css.ss.ss_currentRelation : NULL,
		.snap = st->css.ss.ps.state->es_snapshot,.keys = s->key,.nkeys = s->nkeys,.npreds = s->nkeys};
	st->guard = st->derived != NULL && sift_horizon_read_guard(st->derived);
	if (sift_agg_proj_preds_of_keys(st->store, RelationGetDescr(owner_of(st)), s->key, s->nkeys, &preds, st->cx))
	{
		st->host.preds = preds;
		q = sift_agg_proj_sort_query(s, st->store, preds);
		st->scan = sift_agg_proj_sort_begin(&st->host, &q, vet_row, st, s->residual, st->cx);
	}
	if (st->scan == NULL)
		sort_relation(st);
	MemoryContextSwitchTo(old);
}

static inline void
sift_drop_slot(TupleTableSlot **slot)
{
	if (*slot != NULL)
	{
		ExecDropSingleTupleTableSlot(*slot);
		*slot = NULL;
	}
}

static void
sort_end_scan(ProjSortState *st)
{
	if (st->scan != NULL)
	{
		sift_agg_proj_sort_end(st->scan);
		st->scan = NULL;
	}
	if (st->sort != NULL)
	{
		tuplesort_end(st->sort);
		st->sort = NULL;
	}
	if (st->rel_scan != NULL)
	{
		table_endscan(st->rel_scan);
		st->rel_scan = NULL;
	}
	if (st->fetch != NULL)
	{
		table_index_fetch_end(st->fetch);
		st->fetch = NULL;
	}
	if (BufferIsValid(st->vmbuf))
	{
		ReleaseBuffer(st->vmbuf);
		st->vmbuf = InvalidBuffer;
	}
	sift_proj_vet_cache_end(&st->vet_cache);
	sift_drop_slot(&st->vet_slot);
	sift_drop_slot(&st->sort_slot);
	if (st->cx != NULL)
	{
		MemoryContextDelete(st->cx);
		st->cx = NULL;
	}
	st->nfetch = 0;
	sift_horizon_read_unguard(st->derived, st->guard);
	st->guard = false;
	st->began = false;
}

static TupleTableSlot *
sort_next(ScanState *ss)
{
	ProjSortState  *st = (ProjSortState *) ss;
	TupleTableSlot *slot = ss->ss_ScanTupleSlot;
	uint64		tid;
	const SiftCell *row;

	if (!st->began)
		sort_begin_scan(st);
	ExecClearTuple(slot);
	if (st->spec->limit == 0)
		return NULL;
	if (st->rel_scan != NULL)
		return table_scan_getnextslot(st->rel_scan, ForwardScanDirection, st->vet_slot) ? ExecCopySlot(slot, st->vet_slot) : NULL;
	if (st->sort != NULL)
		return tuplesort_gettupleslot(st->sort, true, false, st->sort_slot, NULL) ? ExecCopySlot(slot, st->sort_slot) : NULL;
	while (sift_agg_proj_sort_next(st->scan, &tid, &row))
	{
		if (st->spec->ios && sift_agg_proj_sort_cells_current(st->scan) &&
			(st->index == NULL || sift_agg_sort_ios_answers(sift_agg_proj_sort_guard(st->scan), ss->ps.state->es_snapshot, ss->ss_currentRelation, tid, &st->vmbuf)) &&
			sift_agg_sort_ios_fill(slot, &st->spec->iosc, st->store, row, ss->ps.ps_ExprContext->ecxt_per_tuple_memory))
			return slot;
		if (fetch_row(st, tid, slot))
			return slot;
	}
	return NULL;
}

static bool
sort_recheck(ScanState *ss, TupleTableSlot *slot)
{
	return true;
}

static void
sort_begin(CustomScanState *node, EState *estate, int eflags)
{
	ProjSortState  *st = (ProjSortState *) node;

	st->spec = sift_agg_proj_sort_unpack(((CustomScan *) node->ss.ps.plan)->custom_private);
	if (!st->spec->table)
		st->index = index_open(st->spec->indexoid, AccessShareLock);
	if (OidIsValid(st->spec->derivedoid))
		st->derived = index_open(st->spec->derivedoid, AccessShareLock);
	st->store = sift_f2_store_open(owner_of(st));
}

static TupleTableSlot *
sort_exec(CustomScanState *node)
{
	return ExecScan(&node->ss, sort_next, sort_recheck);
}

static void
sort_end(CustomScanState *node)
{
	ProjSortState  *st = (ProjSortState *) node;

	sort_end_scan(st);
	if (st->derived != NULL)
		index_close(st->derived, AccessShareLock);
	if (st->index != NULL)
		index_close(st->index, AccessShareLock);
}

static void
sort_rescan(CustomScanState *node)
{
	sort_end_scan((ProjSortState *) node);
	sift_cscan_rescan(node);
}

static void
sort_explain(CustomScanState *node, List *ancestors, ExplainState *es)
{
	ProjSortState *st = (ProjSortState *) node;
	SiftAggSortStats stats = st->scan != NULL ? sift_agg_proj_sort_stats(st->scan) : (SiftAggSortStats) {0};

	if (st->derived != NULL)
		sift_agg_proj_am_explain(st->derived, es, es->analyze ? stats.nparts : -1);
	ExplainPropertyText("Projection", st->scan != NULL ? sift_agg_proj_sort_name(st->scan) : st->spec->proj, es);
	if (st->spec->ios)
		ExplainPropertyBool("Index Only", true, es);
	if (es->analyze && st->began)
	{
		ExplainPropertyText("Source", st->scan != NULL ? "Ordered projection" : st->spec->limit == 0 ? "None" : "Base relation with bounded sort", es);
		if (st->spec->ios && st->scan != NULL)
			ExplainPropertyInteger("Heap Fetches", NULL, st->nfetch, es);
		ExplainPropertyInteger("Projection Parts Sought", NULL, stats.nseeked, es);
		ExplainPropertyInteger("Projection Granules Skipped", NULL, stats.granules_skipped, es);
		ExplainPropertyInteger("Projection Granules Read", NULL, stats.granules_read, es);
		ExplainPropertyInteger("Base Parts Read", NULL, stats.nbase, es);
		ExplainPropertyInteger("Base Rows Read", NULL, stats.nrest_rows, es);
	}
}

static const CustomExecMethods sort_exec_methods = {
	.CustomName = "Sift Projection Scan",
	.BeginCustomScan = sort_begin,
	.ExecCustomScan = sort_exec,
	.EndCustomScan = sort_end,
	.ReScanCustomScan = sort_rescan,
	.ExplainCustomScan = sort_explain,
};

SIFT_CSCAN_CREATE_STATE(sort_create_state, ProjSortState, sort_exec_methods,
						sift_agg_proj_sort_is_ios(cscan->custom_private) ? &TTSOpsVirtual : sift_agg_proj_sort_on_table(cscan->custom_private) ? sift_f2_slot_ops() : &TTSOpsBufferHeapTuple)

const CustomPathMethods sift_agg_proj_sort_path_methods = {"Sift Projection Scan", sift_agg_proj_sort_plan_path, NULL};
const CustomScanMethods sift_agg_proj_sort_plan_methods = {"Sift Projection Scan", sort_create_state};

