/*
 * agg/topn/win_batch.c - bounded block-ordered heap fetch batching for Top-N winners and
 * late resolution of wide dimension row refs (SAGG_OUT_DIM_HEAP).
 */
/* check-memory: allow-allocs bounded by SIFT_WIN_BATCH_CAP (256) rows per resettable batch context */
#include "postgres.h"

#include "access/heapam.h"
#include "access/htup_details.h"
#include "access/table.h"
#include "access/tableam.h"
#include "executor/executor.h"
#include "executor/tuptable.h"
#include "nodes/nodeFuncs.h"
#include "storage/bufmgr.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/memutils.h"
#include "utils/snapmgr.h"

#include "agg/ext.h"
#include "agg/topn/win_batch.h"
#include "core/compat.h"
#include "core/memtrack.h"
#include "core/scan_types.h"

typedef struct WinOrd
{
	uint32		src;
	uint64		tid;
	int			pos;
} WinOrd;

static int
win_ord_cmp(const void *a, const void *b)
{
	const WinOrd *x = a,
			   *y = b;

	if (x->src != y->src)
		return x->src < y->src ? -1 : 1;
	if (x->tid != y->tid)
		return x->tid < y->tid ? -1 : 1;
	return x->pos - y->pos;
}

void
sift_topn_win_batch_init(SiftTopNWinBatch *b, MemoryContext parent)
{
	memset(b, 0, sizeof(*b));
	b->mcx = sift_mem_allocset_create(parent, "sift topn win batch");
}

void
sift_topn_win_batch_reset(SiftTopNWinBatch *b)
{
	if (b->mcx != NULL)
		MemoryContextReset(b->mcx);
	b->count = 0;
	b->at = 0;
	b->eof = false;
}

void
sift_topn_win_batch_end(SiftTopNWinBatch *b)
{
	if (b->min_slot != NULL)
		ExecDropSingleTupleTableSlot(b->min_slot);
	if (b->mcx != NULL)
		MemoryContextDelete(b->mcx);
	memset(b, 0, sizeof(*b));
}

bool
sift_topn_win_batch_next(SiftTopNWinBatch *b, SiftTournament *tourn, const SiftAggTopNSource *src,
						 const AttrNumber *attnos, int nattrs, Oid indexoid, TupleTableSlot *slot)
{
	if (b->at >= b->count)
	{
		SiftTopNWinRow wins[SIFT_WIN_BATCH_CAP];
		WinOrd		ord[SIFT_WIN_BATCH_CAP];
		MemoryContext old;
		int			n = 0;

		if (b->eof)
			return false;
		MemoryContextReset(b->mcx);
		b->count = 0;
		b->at = 0;
		while (n < SIFT_WIN_BATCH_CAP && sift_tourn_next(tourn, &wins[n]))
		{
			ord[n] = (WinOrd) {.src = 0,.tid = wins[n].tid,.pos = n};
			n++;
		}
		if (n < SIFT_WIN_BATCH_CAP)
			b->eof = true;
		if (n == 0)
			return false;
		if (n == 1)
		{
			const bool	fetched = src->fetch(src->src, &wins[0], attnos, nattrs, slot->tts_values, slot->tts_isnull);

			SIFT_INVARIANT(fetched, "a winner of the Top-N scan of index %u has no row", indexoid);
			ExecStoreVirtualTuple(slot);
			return true;
		}
		if (b->min_slot == NULL)
		{
			MemoryContext parent = MemoryContextGetParent(b->mcx);
			MemoryContext oldp = MemoryContextSwitchTo(parent);

			b->min_slot = MakeSingleTupleTableSlot(slot->tts_tupleDescriptor, &TTSOpsMinimalTuple);
			MemoryContextSwitchTo(oldp);
		}
		qsort(ord, (size_t) n, sizeof(WinOrd), win_ord_cmp);
		old = MemoryContextSwitchTo(b->mcx);
		for (int i = 0; i < n; i++)
		{
			const int	p = ord[i].pos;
			bool		fetched;

			ExecClearTuple(slot);
			fetched = src->fetch(src->src, &wins[p], attnos, nattrs, slot->tts_values, slot->tts_isnull);
			SIFT_INVARIANT(fetched, "a winner of the Top-N scan of index %u has no row", indexoid);
			ExecStoreVirtualTuple(slot);
			b->tups[p] = ExecCopySlotMinimalTuple(slot);
		}
		MemoryContextSwitchTo(old);
		b->count = n;
	}
	ExecStoreMinimalTuple(b->tups[b->at++], b->min_slot, false);
	ExecCopySlot(slot, b->min_slot);
	return true;
}

typedef struct DimFetchState
{
	Relation	heap;
	TupleTableSlot *slot;
	int			key_idx;		/* spec->key index carrying packed ctid */
} DimFetchState;

struct SiftAggRowBatch
{
	MemoryContext mcx;
	int			nout;
	bool		has_fact_heap;
	bool		has_dim_heap;
	int16	   *typlen;
	bool	   *typbyval;
	AttrNumber *attno;
	int		   *dim_of_out;		/* for SAGG_OUT_DIM_HEAP: dim index, else -1 */
	DimFetchState dims[SIFT_STAR_MAX_DIMS];
	int			ndims;
	Datum	  **vals;
	bool	  **nulls;
	int			count;
	int			at;
	bool		eof;
};

SiftAggRowBatch *
sift_agg_row_batch_new(MemoryContext parent, const SiftAggSpec *spec, const List *tlist, EState *estate)
{
	MemoryContext old = MemoryContextSwitchTo(parent);
	SiftAggRowBatch *b = palloc0(sizeof(SiftAggRowBatch));
	int			i = 0;

	b->mcx = sift_mem_allocset_create(parent, "sift agg row batch");
	b->nout = spec->nout;
	b->typlen = palloc_array(int16, Max(spec->nout, 1));
	b->typbyval = palloc_array(bool, Max(spec->nout, 1));
	b->attno = palloc0_array(AttrNumber, Max(spec->nout, 1));
	b->dim_of_out = palloc_array(int, Max(spec->nout, 1));
	b->vals = palloc_array(Datum *, SIFT_WIN_BATCH_CAP);
	b->nulls = palloc_array(bool *, SIFT_WIN_BATCH_CAP);
	b->ndims = spec->ext != NULL ? spec->ext->ndims : 0;
	for (int d = 0; d < SIFT_STAR_MAX_DIMS; d++)
		b->dims[d].key_idx = -1;
	foreach_node(TargetEntry, te, tlist)
	{
		const SiftAggRowOut *out = &spec->out[i];

		get_typlenbyval(exprType((Node *) te->expr), &b->typlen[i], &b->typbyval[i]);
		b->dim_of_out[i] = -1;
		if (out->from == SAGG_OUT_HEAP)
		{
			b->has_fact_heap = true;
			b->attno[i] = ((Var *) te->expr)->varattno;
		}
		else if (out->from == SAGG_OUT_DIM_HEAP)
		{
			const Var  *v = (const Var *) te->expr;
			const int	d = spec->key[out->at].dim;

			b->has_dim_heap = true;
			b->attno[i] = v->varattno;
			b->dim_of_out[i] = d;
			if (b->dims[d].heap == NULL)
			{
				const Oid	relid = exec_rt_fetch(v->varno, estate)->relid;

				b->dims[d].heap = table_open(relid, AccessShareLock);
				b->dims[d].slot = table_slot_create(b->dims[d].heap, NULL);
				b->dims[d].key_idx = out->at;
			}
		}
		i++;
	}
	MemoryContextSwitchTo(old);
	return b;
}

void
sift_agg_row_batch_end(SiftAggRowBatch *b)
{
	if (b == NULL)
		return;
	for (int d = 0; d < b->ndims; d++)
	{
		if (b->dims[d].slot != NULL)
			ExecDropSingleTupleTableSlot(b->dims[d].slot);
		if (b->dims[d].heap != NULL)
			table_close(b->dims[d].heap, NoLock);
	}
	if (b->mcx != NULL)
		MemoryContextDelete(b->mcx);
	pfree(b);
}

static void
fill_dim_batch(SiftAggRowBatch *b, int d, int n, const uint64 *tids, const bool *nulls, Snapshot snap)
{
	WinOrd		dord[SIFT_WIN_BATCH_CAP];
	int			dn = 0;
	uint64		last_tid = UINT64_MAX;
	Relation	heap = b->dims[d].heap;
	const bool	is_heap = heap->rd_tableam == GetHeapamTableAmRoutine();
	Buffer		buf = InvalidBuffer;
	BlockNumber cur_blk = InvalidBlockNumber;
	HeapTupleData htup;

	for (int p = 0; p < n; p++)
		if (!nulls[p] && dn < SIFT_WIN_BATCH_CAP)
			dord[dn++] = (WinOrd) {.src = 0,.tid = tids[p],.pos = p};
	qsort(dord, (size_t) dn, sizeof(WinOrd), win_ord_cmp);
	for (int k = 0; k < dn; k++)
	{
		const int	p = dord[k].pos;

		if (dord[k].tid != last_tid)
		{
			ItemPointerData tid;

			sift_f2_tid_set(&tid, dord[k].tid);
			if (is_heap)
			{
				const BlockNumber blk = ItemPointerGetBlockNumber(&tid);
				const OffsetNumber off = ItemPointerGetOffsetNumber(&tid);
				Page		page;
				bool		valid = false;

				/* Pin each heap block once across sorted winners; fetch exact ctid (including HOT child versions). */
				if (blk != cur_blk)
				{
					ExecClearTuple(b->dims[d].slot);
					buf = ReleaseAndReadBuffer(buf, heap, blk);
					cur_blk = blk;
				}
				LockBuffer(buf, BUFFER_LOCK_SHARE);
				page = BufferGetPage(buf);
				if (off >= FirstOffsetNumber && off <= PageGetMaxOffsetNumber(page))
				{
					ItemId		lp = PageGetItemId(page, off);

					if (ItemIdIsNormal(lp))
					{
						htup.t_self = tid;
						htup.t_tableOid = RelationGetRelid(heap);
						htup.t_data = (HeapTupleHeader) PageGetItem(page, lp);
						htup.t_len = ItemIdGetLength(lp);
						valid = HeapTupleSatisfiesVisibility(&htup, snap, buf);
					}
				}
				LockBuffer(buf, BUFFER_LOCK_UNLOCK);
				SIFT_INVARIANT(valid, "a dimension row the scan kept is not in the heap");
				ExecStoreBufferHeapTuple(&htup, b->dims[d].slot, buf);
			}
			else
			{
				SIFT_INVARIANT(table_tuple_fetch_row_version(heap, &tid, snap, b->dims[d].slot),
							   "a dimension row the scan kept is not in the heap");
			}
			last_tid = dord[k].tid;
		}
		for (int i = 0; i < b->nout; i++)
			if (b->dim_of_out[i] == d)
			{
				bool		isnull;
				const Datum v = slot_getattr(b->dims[d].slot, b->attno[i], &isnull);

				b->nulls[p][i] = isnull;
				b->vals[p][i] = isnull ? (Datum) 0 : datumCopy(v, b->typbyval[i], b->typlen[i]);
			}
	}
	if (BufferIsValid(buf))
	{
		ExecClearTuple(b->dims[d].slot);
		ReleaseBuffer(buf);
	}
}

static void
fill_batch(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
		   SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null, Snapshot snap, SiftAggScanStats *stats)
{
	WinOrd		fact_ord[SIFT_WIN_BATCH_CAP];
	uint64		dim_tids[SIFT_STAR_MAX_DIMS][SIFT_WIN_BATCH_CAP];
	bool		dim_nulls[SIFT_STAR_MAX_DIMS][SIFT_WIN_BATCH_CAP];
	MemoryContext old;
	int			n = 0;

	MemoryContextReset(b->mcx);
	b->count = 0;
	b->at = 0;
	old = MemoryContextSwitchTo(b->mcx);
	while (n < SIFT_WIN_BATCH_CAP)
	{
		uint32		source;
		uint64		addr;

		if (!sift_agg_rows_next(rows, &source, &addr))
		{
			b->eof = true;
			break;
		}
		fact_ord[n] = (WinOrd) {.src = source,.tid = addr,.pos = n};
		b->vals[n] = palloc_array(Datum, Max(b->nout, 1));
		b->nulls[n] = palloc_array(bool, Max(b->nout, 1));
		for (int i = 0; i < b->nout; i++)
		{
			const SiftAggRowOut *out = &spec->out[i];

			if (out->from == SAGG_OUT_KEY)
			{
				bool		isnull;
				const Datum d = sift_agg_rows_key(rows, out->at, &isnull);

				b->nulls[n][i] = isnull;
				b->vals[n][i] = isnull ? (Datum) 0 : datumCopy(d, b->typbyval[i], b->typlen[i]);
			}
			else if (out->from == SAGG_OUT_TOTAL)
			{
				b->vals[n][i] = totals[out->at];
				b->nulls[n][i] = totals_null[out->at];
			}
			else
			{
				b->vals[n][i] = (Datum) 0;
				b->nulls[n][i] = true;
			}
		}
		for (int d = 0; d < b->ndims; d++)
			if (b->dims[d].heap != NULL)
			{
				bool		isnull;
				const Datum v = sift_agg_rows_key(rows, b->dims[d].key_idx, &isnull);

				dim_nulls[d][n] = isnull;
				dim_tids[d][n] = isnull ? 0 : (uint64) DatumGetInt64(v);
			}
		n++;
	}
	if (n == 0)
	{
		MemoryContextSwitchTo(old);
		return;
	}
	if (b->has_fact_heap)
	{
		qsort(fact_ord, (size_t) n, sizeof(WinOrd), win_ord_cmp);
		for (int k = 0; k < n; k++)
		{
			const int	p = fact_ord[k].pos;
			const uint32 source = fact_ord[k].src;
			const SiftAggScanSrc *src = &sources[source];
			ItemPointerData tid;
			bool		again = false,
						dead = false;

			sift_f2_tid_set(&tid, fact_ord[k].tid);
			SIFT_INVARIANT(src->fetch == NULL || table_index_fetch_tuple(src->fetch, &tid, snap, src->fetch_slot, &again, &dead),
						   "a row the scan kept is not in the heap");
			stats->global_order_fetches += src->fetch != NULL && stats->global_order_reads > 0;
			for (int i = 0; i < b->nout; i++)
				if (spec->out[i].from == SAGG_OUT_HEAP)
				{
					const AttrNumber att = sift_agg_spec_source_attno(spec, (int) source, b->attno[i]);
					bool		isnull;
					const Datum v = slot_getattr(src->fetch_slot, att, &isnull);

					b->nulls[p][i] = isnull;
					b->vals[p][i] = isnull ? (Datum) 0 : datumCopy(v, b->typbyval[i], b->typlen[i]);
				}
		}
	}
	for (int d = 0; b->has_dim_heap && d < b->ndims; d++)
		if (b->dims[d].heap != NULL)
			fill_dim_batch(b, d, n, dim_tids[d], dim_nulls[d], snap);
	MemoryContextSwitchTo(old);
	b->count = n;
}

bool
sift_agg_row_batch_next(SiftAggRowBatch *b, SiftAggRows *rows, const SiftAggSpec *spec,
						SiftAggScanSrc *sources, const Datum *totals, const bool *totals_null,
						const List *tlist, Snapshot snap, SiftAggScanStats *stats, TupleTableSlot *slot)
{
	(void) tlist;
	if (b->at >= b->count)
	{
		if (b->eof)
			return false;
		fill_batch(b, rows, spec, sources, totals, totals_null, snap, stats);
		if (b->count == 0)
			return false;
	}
	memcpy(slot->tts_values, b->vals[b->at], (size_t) b->nout * sizeof(Datum));
	memcpy(slot->tts_isnull, b->nulls[b->at], (size_t) b->nout * sizeof(bool));
	b->at++;
	return true;
}
