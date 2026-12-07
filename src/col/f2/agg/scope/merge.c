#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "catalog/pg_operator_d.h"
#include "catalog/pg_type_d.h"
#include "executor/tuptable.h"
#include "utils/datum.h"
#include "utils/lsyscache.h"
#include "utils/tuplesort.h"
#include "utils/typcache.h"

#include "col/f2/agg/scope/int.h"
#include "core/compat.h"
#include "core/memtrack.h"

/* check-memory: allow-allocs bounded by work_mem before spilling to tuplesort */
typedef struct ScopeCubeRow
{
	Datum		key;
	int32		month;
	uint64		count;
	int64		nkeys;
	SiftScopeLeafAgg leaf[FLEXIBLE_ARRAY_MEMBER];
} ScopeCubeRow;

struct SiftScopeMerge
{
	MemoryContext cx;
	List	   *rows;
	Size		bytes;
	Size		budget;
	FmgrInfo   *compare;
	Oid			key_lt;
	int16		key_len;
	bool		key_byval;
	SiftScopeShape shape;
	const ScopeSpec *spec;
	Tuplesortstate *sort;
	TupleDesc	desc;
	TupleTableSlot *put;
	TupleTableSlot *get;
};

SiftScopeMerge *
sift_scope_merge_begin(const ScopeSpec *spec)
{
	SiftScopeMerge *merge = palloc0(sizeof(*merge));

	merge->cx = sift_mem_allocset_create(CurrentMemoryContext, "sift scope merge");
	merge->budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	merge->spec = spec;
	if (spec->by_key)
	{
		TypeCacheEntry *tc = lookup_type_cache(spec->key_type, TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR);

		merge->compare = &tc->cmp_proc_finfo;
		merge->key_lt = tc->lt_opr;
		get_typlenbyval(spec->key_type, &merge->key_len, &merge->key_byval);
	}
	for (int i = 0; i < spec->naggs; i++)
	{
		const SiftAggCall *agg = &spec->agg[i];

		if (agg->kind != SAGG_COUNT_STAR)
			merge->shape.nmeas = Max(merge->shape.nmeas, agg->arg.attno + 1);
	}
	return merge;
}

typedef struct ScopeCubePayHdr
{
	uint64		count;
	int64		nkeys;
} ScopeCubePayHdr;

static void
merge_sort_put(SiftScopeMerge *merge, Datum key, int32 month, uint64 count, int64 nkeys, const SiftScopeLeafAgg *leaf)
{
	const Size	lbytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	const Size	pay_len = VARHDRSZ + sizeof(ScopeCubePayHdr) + lbytes;
	bytea	   *pay = MemoryContextAlloc(merge->cx, pay_len);
	ScopeCubePayHdr hdr = {.count = count,.nkeys = nkeys};
	TupleTableSlot *s = merge->put;
	int			c = 0;

	SET_VARSIZE(pay, pay_len);
	memcpy(VARDATA(pay), &hdr, sizeof(hdr));
	if (lbytes > 0)
		memcpy(VARDATA(pay) + sizeof(hdr), leaf, lbytes);
	ExecClearTuple(s);
	if (merge->spec->by_key)
	{
		s->tts_values[c] = key;
		s->tts_isnull[c++] = false;
	}
	s->tts_values[c] = Int32GetDatum(month);
	s->tts_isnull[c++] = false;
	s->tts_values[c] = PointerGetDatum(pay);
	s->tts_isnull[c] = false;
	ExecStoreVirtualTuple(s);
	tuplesort_puttupleslot(merge->sort, s);
	pfree(pay);
}

static void
merge_sort_begin(SiftScopeMerge *merge)
{
	const bool	by_key = merge->spec->by_key;
	const int	ncols = by_key ? 3 : 2;
	const int	nkeys = by_key ? 2 : 1;
	AttrNumber	cols[2] = {1, 2};
	Oid			ops[2];
	Oid			coll[2] = {InvalidOid, InvalidOid};
	bool		nulls_first[2] = {false, false};
	MemoryContext old = MemoryContextSwitchTo(merge->cx);
	int			c = 0;

	merge->desc = CreateTemplateTupleDesc(ncols);
	if (by_key)
	{
		TupleDescInitEntry(merge->desc, ++c, "key", merge->spec->key_type, -1, 0);
		ops[0] = merge->key_lt;
		coll[0] = C_COLLATION_OID;
		ops[1] = Int4LessOperator;
	}
	else
		ops[0] = Int4LessOperator;
	TupleDescInitEntry(merge->desc, ++c, "month", INT4OID, -1, 0);
	TupleDescInitEntry(merge->desc, ++c, "state", BYTEAOID, -1, 0);
	sift_tupdesc_finalize(merge->desc);
	merge->sort = tuplesort_begin_heap(merge->desc, nkeys, cols, ops, coll, nulls_first, Max(work_mem / 2, 64), NULL, TUPLESORT_NONE);
	merge->put = MakeSingleTupleTableSlot(merge->desc, &TTSOpsVirtual);
	merge->get = MakeSingleTupleTableSlot(merge->desc, &TTSOpsMinimalTuple);
	foreach_ptr(ScopeCubeRow, row, merge->rows)
		merge_sort_put(merge, row->key, row->month, row->count, row->nkeys, row->leaf);
	list_free_deep(merge->rows);
	merge->rows = NIL;
	MemoryContextSwitchTo(old);
}

void
sift_scope_merge_add(SiftScopeMerge *merge, Datum key, int32 month, const ScopeSpec *spec, const SiftScopeCubeAcc *cube)
{
	const Size	bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	SiftScopeLeafAgg leaf[SIFT_SCOPE_LAYOUT_MEAS];

	if (cube->row_count == 0)
		return;
	if (bytes > 0)
		memset(leaf, 0, bytes);
	for (int i = 0; i < spec->naggs; i++)
		if (spec->agg[i].kind != SAGG_COUNT_STAR)
		{
			const int	att = spec->agg[i].arg.attno;
			const SiftScopeLeafAgg *l = &cube->leaf[att];

			leaf[att] = *l;
			if (l->zflags & SIFT_SLA_FLOAT)
				merge->shape.float_meas |= UINT32_C(1) << att;
		}
	if (merge->sort != NULL)
	{
		merge_sort_put(merge, key, month, cube->row_count, 1, leaf);
		return;
	}
	{
		MemoryContext old = MemoryContextSwitchTo(merge->cx);
		ScopeCubeRow *row = palloc0(offsetof(ScopeCubeRow, leaf) + bytes);
		Size		ksize = 0;

		if (merge->spec->by_key && !merge->key_byval)
		{
			row->key = datumCopy(key, false, merge->key_len);
			ksize = datumGetSize(row->key, false, merge->key_len);
		}
		else
			row->key = key;
		row->month = month;
		row->count = cube->row_count;
		row->nkeys = 1;
		if (bytes > 0)
			memcpy(row->leaf, leaf, bytes);
		merge->rows = lappend(merge->rows, row);
		merge->bytes += offsetof(ScopeCubeRow, leaf) + bytes + ksize + sizeof(ListCell);
		MemoryContextSwitchTo(old);
	}
	if (merge->bytes > merge->budget)
		merge_sort_begin(merge);
}

static int
compare_rows(const ScopeCubeRow *a, const ScopeCubeRow *b, const SiftScopeMerge *merge)
{
	const int32 key = merge->compare == NULL ? 0 : DatumGetInt32(FunctionCall2Coll(merge->compare, C_COLLATION_OID, a->key, b->key));

	return key != 0 ? key : (a->month > b->month) - (a->month < b->month);
}

static int
compare_ptrs(const void *a, const void *b, void *arg)
{
	return compare_rows(*(ScopeCubeRow *const *) a, *(ScopeCubeRow *const *) b, arg);
}

static void
decode_sort_row(const SiftScopeMerge *merge, Datum *key, int32 *month, uint64 *count, int64 *nkeys, SiftScopeLeafAgg *leaf)
{
	bool		isnull;
	int			c = 0;
	bytea	   *pay;
	ScopeCubePayHdr hdr;
	const Size	lbytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);

	*key = merge->spec->by_key ? slot_getattr(merge->get, ++c, &isnull) : (Datum) 0;
	*month = DatumGetInt32(slot_getattr(merge->get, ++c, &isnull));
	pay = DatumGetByteaPP(slot_getattr(merge->get, ++c, &isnull));
	memcpy(&hdr, VARDATA_ANY(pay), sizeof(hdr));
	*count = hdr.count;
	*nkeys = hdr.nkeys;
	if (lbytes > 0)
		memcpy(leaf, VARDATA_ANY(pay) + sizeof(hdr), lbytes);
}

static void
emit_sorted(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg, int64 *nkeys_out)
{
	const Size	bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	Datum		cur_key = 0;
	int32		cur_month = 0;
	SiftScopeCubeAcc cube = {0};
	int64		cur_nkeys = 0;
	bool		have = false;
	MemoryContext grp_cx = sift_mem_allocset_create(merge->cx, "sift scope merge grp");

	tuplesort_performsort(merge->sort);
	while (tuplesort_gettupleslot(merge->sort, true, false, merge->get, NULL))
	{
		Datum		k;
		int32		m;
		uint64		cnt;
		int64		nk;
		SiftScopeLeafAgg leaf[SIFT_SCOPE_LAYOUT_MEAS];
		MemoryContext old;
		bool		same;

		decode_sort_row(merge, &k, &m, &cnt, &nk, leaf);
		same = have && cur_month == m &&
			(merge->compare == NULL || DatumGetInt32(FunctionCall2Coll(merge->compare, C_COLLATION_OID, cur_key, k)) == 0);
		if (same)
		{
			SiftScopeCubeAcc next = {.shape = merge->shape,.row_count = cnt};

			cur_nkeys += nk;
			if (bytes > 0)
				memcpy(next.leaf, leaf, bytes);
			sift_scube_merge(&cube, &next, NULL);
			continue;
		}
		if (have)
		{
			if (nkeys_out != NULL)
				*nkeys_out = cur_nkeys;
			emit(arg, cur_key, cur_month, &cube);
			MemoryContextReset(grp_cx);
		}
		if (merge->spec->by_key && !merge->key_byval)
		{
			old = MemoryContextSwitchTo(grp_cx);
			cur_key = datumCopy(k, false, merge->key_len);
			MemoryContextSwitchTo(old);
		}
		else
			cur_key = k;
		cur_month = m;
		cur_nkeys = nk;
		cube = (SiftScopeCubeAcc) {.shape = merge->shape,.row_count = cnt};
		if (bytes > 0)
			memcpy(cube.leaf, leaf, bytes);
		have = true;
	}
	if (have)
	{
		if (nkeys_out != NULL)
			*nkeys_out = cur_nkeys;
		emit(arg, cur_key, cur_month, &cube);
	}
	tuplesort_end(merge->sort);
	ExecDropSingleTupleTableSlot(merge->put);
	ExecDropSingleTupleTableSlot(merge->get);
	FreeTupleDesc(merge->desc);
}

void
sift_scope_merge_emit_counted(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg, int64 *nkeys_out)
{
	const int	n = list_length(merge->rows);
	const Size	bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	ScopeCubeRow **rows;

	if (merge->sort != NULL)
	{
		emit_sorted(merge, emit, arg, nkeys_out);
		MemoryContextDelete(merge->cx);
		return;
	}
	if (n == 0)
	{
		MemoryContextDelete(merge->cx);
		return;
	}
	rows = palloc(sizeof(*rows) * n);
	foreach_ptr(ScopeCubeRow, row, merge->rows)
		rows[foreach_current_index(row)] = row;

	qsort_arg(rows, n, sizeof(*rows), compare_ptrs, merge);
	for (int at = 0; at < n;)
	{
		const ScopeCubeRow *first = rows[at++];
		SiftScopeCubeAcc cube = {.shape = merge->shape,.row_count = first->count};
		int64		nkeys = first->nkeys;

		memcpy(cube.leaf, first->leaf, bytes);
		while (at < n && compare_rows(first, rows[at], merge) == 0)
		{
			const ScopeCubeRow *row = rows[at++];
			SiftScopeCubeAcc next = {.shape = merge->shape,.row_count = row->count};

			nkeys += row->nkeys;
			memcpy(next.leaf, row->leaf, bytes);
			sift_scube_merge(&cube, &next, NULL);
		}
		if (nkeys_out != NULL)
			*nkeys_out = nkeys;
		emit(arg, first->key, first->month, &cube);
	}
	pfree(rows);
	MemoryContextDelete(merge->cx);
}

void
sift_scope_merge_free(SiftScopeMerge *merge)
{
	if (merge == NULL)
		return;
	if (merge->sort != NULL)
	{
		tuplesort_end(merge->sort);
		ExecDropSingleTupleTableSlot(merge->put);
		ExecDropSingleTupleTableSlot(merge->get);
		FreeTupleDesc(merge->desc);
	}
	MemoryContextDelete(merge->cx);
}

void
sift_scope_merge_emit(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg)
{
	sift_scope_merge_emit_counted(merge, emit, arg, NULL);
}
