#include "postgres.h"
#include "core/bounds.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/executor.h"
#include "funcapi.h"
#include "miscadmin.h"
#include "parser/parse_oper.h"
#include "utils/builtins.h"
#include "utils/memutils.h"
#include "utils/tuplesort.h"

#include "bm25/facet/f2_facet.h"
#include "bm25/facet/reduce.h"
#include "core/cmp.h"
#include "core/limits.h"
#include "core/sift.h"
#include "core/memtrack.h"
#include "core/spool.h"
#include "core/spill_gate.h"

typedef struct FacetOutput
{
	Tuplesortstate *sort;
	SiftSpool  *pending;
	TupleTableSlot *slot;
} FacetOutput;

struct SiftFacetReduce
{
	ReturnSetInfo *rsinfo;
	FacetOutput input;
	int64		lim;
	int			kb;
	bool		partial;
};

static void
put_result(FacetOutput *out, const char *term, int len, int64 count)
{
	TupleTableSlot *slot = out->slot;
	text	   *value;

	if (out->pending)
	{
		Assert(term != NULL);
		sift_spool_write(out->pending, &count, sizeof(count));
		sift_spool_write(out->pending, &len, sizeof(len));
		sift_spool_write(out->pending, term, len);
		return;
	}
	value = term ? cstring_to_text_with_len(term, len) : NULL;
	slot->tts_values[0] = PointerGetDatum(value);
	slot->tts_values[1] = Int64GetDatum(count);
	slot->tts_isnull[0] = term == NULL;
	slot->tts_isnull[1] = false;
	ExecStoreVirtualTuple(slot);
	tuplesort_puttupleslot(out->sort, slot);
	ExecClearTuple(slot);
	if (value)
		pfree(value);
}

static void
load_pending(FacetOutput *out)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, load_pending_visits, count));
	SiftSpool  *sp = out->pending;

	SIFT_FACET_ADD(handoff_bytes, sift_spool_len(sp));
	out->pending = NULL;
	sift_spool_rewind(sp);
	for (uint64 left = sift_spool_len(sp); left > 0;)
	{
		int64		count;
		int			len;
		char		term[SIFT_MAX_TERM_BYTES];

		CHECK_FOR_INTERRUPTS();
		sift_spool_read(sp, &count, sizeof(count));
		sift_spool_read(sp, &len, sizeof(len));
		sift_spool_read(sp, term, len);
		put_result(out, term, len, count);
		left -= sizeof(count) + sizeof(len) + len;
	}
	sift_spool_close(sp);
}

static void
begin_sort(SiftFacetReduce *r, FacetOutput *out, bool partial, int other_kb)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, begin_sort_visits, count));
	AttrNumber	cols[] = {2, 1};
	Oid			ops[] = {InvalidOid, TextLessOperator},
				colls[] = {InvalidOid, C_COLLATION_OID};
	bool		nf[] = {false, false};
	int			first = partial ? 1 : 0;
	bool		bounded = !partial && r->lim > 0;

	if (other_kb + r->kb > work_mem)
	{
		out->pending = sift_spool_budget(0);
		return;
	}
	if (!partial)
		get_sort_group_operators(INT8OID, false, false, true, NULL, NULL, &ops[0], NULL);
	out->sort = tuplesort_begin_heap(r->rsinfo->setDesc, 2 - first, cols + first, ops + first,
								colls + first, nf + first, r->kb, NULL,
								bounded ? TUPLESORT_ALLOWBOUNDED : TUPLESORT_NONE);
	if (bounded)
		tuplesort_set_bound(out->sort, r->lim);
	if (out->pending)
		load_pending(out);
#ifdef SIFT_TESTING
	sift_facet_stats.sort_kb = Max(sift_facet_stats.sort_kb, (uint64) (r->kb + other_kb));
#endif
}

SiftFacetReduce *
sift_facet_begin(MemoryContext owner, ReturnSetInfo *rsinfo, int64 lim, bool partial, int source_kb)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, facet_begin_visits, count));
	MemoryContext old = MemoryContextSwitchTo(owner);
	SiftFacetReduce *r = palloc0(sizeof(*r));

	r->rsinfo = rsinfo;
	r->lim = lim;
	r->partial = partial;
	r->kb = sift_mem_sort_kb(Min(work_mem / 4, sift_limit_or(bm25_facet_sort_kb, work_mem / 4)));
	r->input.slot = MakeSingleTupleTableSlot(rsinfo->setDesc, &TTSOpsVirtual);
	begin_sort(r, &r->input, partial, source_kb);
	MemoryContextSwitchTo(old);
	return r;
}

void
sift_facet_put(SiftFacetReduce *r, const char *term, int len, int64 count)
{
	SIFT_FACET_ADD(partials, r->partial);
	SIFT_FACET_ADD(emitted, !r->partial);
	put_result(&r->input, term, len, count);
}

static void
perform_sort(Tuplesortstate *sort, bool partial)
{
	tuplesort_performsort(sort);
#ifdef SIFT_TESTING
	{
		TuplesortInstrumentation stats;

		tuplesort_get_stats(sort, &stats);
		if (stats.spaceType == SORT_SPACE_TYPE_DISK)
		{
			if (partial)
			{
				SIFT_FACET_ADD(partial_disk_kb, stats.spaceUsed);
				SIFT_SPILL_GATE(SIFT_TEST_PHASE_FACET_SPILL);
			}
			else
				SIFT_FACET_ADD(final_disk_kb, stats.spaceUsed);
		}
	}
#endif
}

static void
fold(SiftFacetReduce *r, TupleTableSlot *slot)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, fold_visits, count));
	FacetOutput result = {.slot = r->input.slot, .pending = sift_spool_budget(4096)};
	char		term[SIFT_MAX_TERM_BYTES];
	int			len = 0;
	int64		sum = 0;

	perform_sort(r->input.sort, true);
	while (tuplesort_gettupleslot(r->input.sort, true, false, slot, NULL))
	{
		bool		isnull;
		Datum		value = slot_getattr(slot, 1, &isnull);
		text	   *t = DatumGetTextPP(value);
		int			size = VARSIZE_ANY_EXHDR(t);
		int64		count = DatumGetInt64(slot_getattr(slot, 2, &isnull));

		CHECK_FOR_INTERRUPTS();
		SIFT_FACET_ADD(visits, 1);
		SIFT_FACET_ADD(comparisons, sum > 0);
		if (!sum || sift_term_cmp(term, len, VARDATA_ANY(t), size))
		{
			if (sum)
				put_result(&result, term, len, sum);
			Assert(size <= SIFT_MAX_TERM_BYTES);
			memcpy(term, VARDATA_ANY(t), size);
			len = size;
			sum = 0;
			SIFT_FACET_ADD(emitted, 1);
		}
		sum += count;
		if ((Pointer) t != DatumGetPointer(value))
			pfree(t);
	}
	if (sum)
		put_result(&result, term, len, sum);
	ExecClearTuple(slot);
	tuplesort_end(r->input.sort);
	r->input = result;
	begin_sort(r, &r->input, false, 0);
}

void
sift_facet_finish(SiftFacetReduce *r, int64 missing)
{
	sift_phase_visit(sift_resource_id(bm25_facet_reduce, facet_finish_visits, count));
	TupleTableSlot *out = MakeSingleTupleTableSlot(r->rsinfo->setDesc, &TTSOpsMinimalTuple);

	if (r->input.pending)
		begin_sort(r, &r->input, r->partial, 0);
	if (r->partial)
		fold(r, out);
	if (missing > 0)
	{
		SIFT_FACET_ADD(nulls, 1);
		put_result(&r->input, NULL, 0, missing);
	}
	perform_sort(r->input.sort, false);
	for (int64 i = 0; (r->lim < 0 || i < r->lim) && tuplesort_gettupleslot(r->input.sort, true, false, out, NULL); i++)
	{
		CHECK_FOR_INTERRUPTS();
		tuplestore_puttupleslot(r->rsinfo->setResult, out);
	}
	ExecDropSingleTupleTableSlot(out);
	ExecDropSingleTupleTableSlot(r->input.slot);
	tuplesort_end(r->input.sort);
}
