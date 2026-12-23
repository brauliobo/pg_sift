#include "postgres.h"
#include "core/bounds.h"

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
	uint32		ndset[2];
	bool		dset_overflow[2];
	int64	   *dset_ids[2];
	SiftScopeLeafAgg leaf[FLEXIBLE_ARRAY_MEMBER];
} ScopeCubeRow;

struct SiftScopeMerge
{
	MemoryContext cx;
	List	   *rows;
	MemoryContext buffer;
	Size		budget;
	FmgrInfo   *compare;
	Oid			key_lt;
	int16		key_len;
	bool		key_byval;
	bool		has_key;
	int			dset1_meas;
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
	merge->buffer = sift_mem_allocset_create(merge->cx, "sift scope buffered rows");
	merge->budget = sift_mem_budget_bytes(SIFT_BUDGET_WORK_MEM, 1, 2);
	merge->spec = spec;
	merge->has_key = spec->by_key || spec->by_member;
	merge->dset1_meas = -1;
	if (merge->has_key)
	{
		const Oid	kt = spec->by_member ? INT8OID : spec->key_type;
		TypeCacheEntry *tc = lookup_type_cache(kt, TYPECACHE_CMP_PROC_FINFO | TYPECACHE_LT_OPR);

		merge->compare = &tc->cmp_proc_finfo;
		merge->key_lt = tc->lt_opr;
		get_typlenbyval(kt, &merge->key_len, &merge->key_byval);
	}
	for (int i = 0; i < spec->naggs; i++)
	{
		const SiftAggCall *agg = &spec->agg[i];

		if (agg->kind == SAGG_COUNT_DISTINCT)
		{
			if (!spec->by_member)
				merge->shape.ndsets = Max(merge->shape.ndsets, agg->fclause == SCOPE_FCLAUSE_DIST_NOTNULL ? 2 : 1);
			if (agg->fclause == SCOPE_FCLAUSE_DIST_NOTNULL && !(i < 32 && ((spec->map_agg_mask >> i) & 1U)))
			{
				merge->shape.nmeas = Max(merge->shape.nmeas, agg->arg.attno + 1);
				if (merge->dset1_meas == -1)
					merge->dset1_meas = agg->arg.attno;
				else if (merge->dset1_meas != agg->arg.attno)
					merge->dset1_meas = -2;
			}
		}
		else if (agg->kind != SAGG_COUNT_STAR && !(i < 32 && ((spec->map_agg_mask >> i) & 1U)))
			merge->shape.nmeas = Max(merge->shape.nmeas, agg->arg.attno + 1);
	}
	if (spec->map_each)
	{
		for (int s = 0; s < spec->nmap_active; s++)
			merge->shape.nmeas = Max(merge->shape.nmeas, (uint16) (spec->map_slots[s] + 1));
		if (spec->nmap_active == 1)
			merge->dset1_meas = spec->map_slots[0];
		else if (spec->nmap_active > 1)
			merge->dset1_meas = -2;
	}
	return merge;
}

int
sift_scope_merge_dset1_meas(const SiftScopeMerge *merge)
{
	return merge->dset1_meas;
}

typedef struct ScopeCubePayHdr
{
	uint64		count;
	int64		nkeys;
	uint32		ndset[2];
	bool		dset_overflow[2];
} ScopeCubePayHdr;

static void
merge_sort_put(SiftScopeMerge *merge, Datum key, int32 month, uint64 count, int64 nkeys,
			   const uint32 ndset[2], const bool dset_overflow[2], int64 *const dset_ids[2], const SiftScopeLeafAgg *leaf)
{
	const Size	lbytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	const Size	d0bytes = (Size) ndset[0] * sizeof(int64);
	const Size	d1bytes = (Size) ndset[1] * sizeof(int64);
	const Size	pay_len = VARHDRSZ + sizeof(ScopeCubePayHdr) + lbytes + d0bytes + d1bytes;
	bytea	   *pay = MemoryContextAlloc(merge->cx, pay_len);
	ScopeCubePayHdr hdr = {.count = count,.nkeys = nkeys,.ndset = {ndset[0], ndset[1]},.dset_overflow = {dset_overflow[0], dset_overflow[1]}};
	TupleTableSlot *s = merge->put;
	int			c = 0;

	SET_VARSIZE(pay, pay_len);
	memcpy(VARDATA(pay), &hdr, sizeof(hdr));
	if (lbytes > 0)
		memcpy(VARDATA(pay) + sizeof(hdr), leaf, lbytes);
	if (d0bytes > 0)
		memcpy(VARDATA(pay) + sizeof(hdr) + lbytes, dset_ids[0], d0bytes);
	if (d1bytes > 0)
		memcpy(VARDATA(pay) + sizeof(hdr) + lbytes + d0bytes, dset_ids[1], d1bytes);
	ExecClearTuple(s);
	if (merge->has_key)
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
	sift_phase_visit(sift_resource_id(agg_scope_buffer, merge_sort_begin_visits, count));
	const bool	by_key = merge->has_key;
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
		TupleDescInitEntry(merge->desc, ++c, "key", merge->spec->by_member ? INT8OID : merge->spec->key_type, -1, 0);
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
		merge_sort_put(merge, row->key, row->month, row->count, row->nkeys, row->ndset, row->dset_overflow, row->dset_ids, row->leaf);
	MemoryContextReset(merge->buffer);
	merge->rows = NIL;
	MemoryContextSwitchTo(old);
}

static void
take_dset(const SiftScopeCubeAcc *cube, uint32 src_d, uint32 *ndset, bool *ovf, int64 **ids_out)
{
	if (src_d >= cube->shape.ndsets || (cube->dset[src_d] != NULL && cube->dset[src_d]->overflow))
		*ovf = true;
	else if (cube->dset[src_d] != NULL)
	{
		uint32		n = cube->dset[src_d]->n;

		*ids_out = cube->dset[src_d]->ids;
		if (cube->dset[src_d]->sorted != n)
		{
			n = sift_scube_distinct(cube, src_d);
			*ids_out = cube->dset[src_d]->ids;
		}
		*ndset = n;
	}
}

void
sift_scope_merge_add(SiftScopeMerge *merge, Datum key, int32 month, const ScopeSpec *spec, int dset_filter_meas, const SiftScopeCubeAcc *cube)
{
	const Size	bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	SiftScopeLeafAgg leaf[SIFT_SCOPE_LAYOUT_MEAS];
	uint32		ndset[2] = {0, 0};
	bool		dset_overflow[2] = {false, false};
	int64	   *dset_ids[2] = {NULL, NULL};

	if (cube->row_count == 0)
		return;
	if (merge->shape.ndsets > 0)
		take_dset(cube, 0, &ndset[0], &dset_overflow[0], &dset_ids[0]);
	if (merge->shape.ndsets >= 2)
	{
		if (merge->dset1_meas >= 0 && cube->shape.ndsets >= 2 && dset_filter_meas == merge->dset1_meas)
			take_dset(cube, 1, &ndset[1], &dset_overflow[1], &dset_ids[1]);
		else if (merge->dset1_meas >= 0 && merge->dset1_meas < cube->shape.nmeas &&
				 !(cube->leaf[merge->dset1_meas].zflags & SIFT_SLA_SKIP) &&
				 cube->leaf[merge->dset1_meas].nnull == 0 && cube->shape.ndsets >= 1)
			take_dset(cube, 0, &ndset[1], &dset_overflow[1], &dset_ids[1]);
		else
			dset_overflow[1] = true;
	}
	if (bytes > 0)
		memset(leaf, 0, bytes);
	for (int i = 0; i < spec->naggs; i++)
		if (!(i < 32 && ((spec->map_agg_mask >> i) & 1U)) && spec->agg[i].kind != SAGG_COUNT_STAR &&
			(spec->agg[i].kind != SAGG_COUNT_DISTINCT || spec->agg[i].fclause == SCOPE_FCLAUSE_DIST_NOTNULL))
		{
			const int	att = spec->agg[i].arg.attno;
			const SiftScopeLeafAgg *l = &cube->leaf[att];

			leaf[att] = *l;
			if (l->zflags & SIFT_SLA_FLOAT)
				sift_mm_set(&merge->shape.float_meas, (uint32) att);
		}
	if (spec->map_each)
	{
		for (int s = 0; s < spec->nmap_active; s++)
		{
			const int	att = spec->map_slots[s];
			const SiftScopeLeafAgg *l = &cube->leaf[att];

			leaf[att] = *l;
			if (l->zflags & SIFT_SLA_FLOAT)
				sift_mm_set(&merge->shape.float_meas, (uint32) att);
		}
	}
	if (merge->sort != NULL)
	{
		merge_sort_put(merge, key, month, cube->row_count, 1, ndset, dset_overflow, dset_ids, leaf);
		return;
	}
	{
		MemoryContext old = MemoryContextSwitchTo(merge->buffer);
		ScopeCubeRow *row = palloc0(offsetof(ScopeCubeRow, leaf) + bytes);

		row->key = merge->has_key && !merge->key_byval ? datumCopy(key, false, merge->key_len) : key;
		row->month = month;
		row->count = cube->row_count;
		row->nkeys = 1;
		for (int d = 0; d < 2; d++)
		{
			row->ndset[d] = ndset[d];
			row->dset_overflow[d] = dset_overflow[d];
			if (ndset[d] > 0)
				row->dset_ids[d] = memcpy(palloc((Size) ndset[d] * sizeof(int64)), dset_ids[d], (Size) ndset[d] * sizeof(int64));
		}
		if (bytes > 0)
			memcpy(row->leaf, leaf, bytes);
		merge->rows = lappend(merge->rows, row);
		MemoryContextSwitchTo(old);
	}
	if (MemoryContextMemAllocated(merge->buffer, false) > merge->budget)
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
decode_sort_row(const SiftScopeMerge *merge, Datum *key, int32 *month, uint64 *count, int64 *nkeys, SiftScopeLeafAgg *leaf, SiftScopeCubeAcc *dst)
{
	bool		isnull;
	int			c = 0;
	bytea	   *pay;
	ScopeCubePayHdr hdr;
	const Size	lbytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	Size		doff = sizeof(hdr) + lbytes;

	*key = merge->has_key ? slot_getattr(merge->get, ++c, &isnull) : (Datum) 0;
	*month = DatumGetInt32(slot_getattr(merge->get, ++c, &isnull));
	pay = DatumGetByteaPP(slot_getattr(merge->get, ++c, &isnull));
	memcpy(&hdr, VARDATA_ANY(pay), sizeof(hdr));
	*count = hdr.count;
	*nkeys = hdr.nkeys;
	if (lbytes > 0)
		memcpy(leaf, VARDATA_ANY(pay) + sizeof(hdr), lbytes);
	for (uint32 d = 0; d < merge->shape.ndsets; d++)
	{
		if (hdr.dset_overflow[d])
			sift_scube_dset_append(dst, d, NULL, 1);
		else if (hdr.ndset[d] > 0)
		{
			int64	   *tmp = palloc((Size) hdr.ndset[d] * sizeof(int64));

			memcpy(tmp, VARDATA_ANY(pay) + doff, (Size) hdr.ndset[d] * sizeof(int64));
			sift_scube_dset_append(dst, d, tmp, hdr.ndset[d]);
			pfree(tmp);
		}
		doff += (Size) hdr.ndset[d] * sizeof(int64);
	}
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
		SiftScopeCubeAcc row_cube;
		MemoryContext old;
		bool		same;

		sift_scube_init(&row_cube, merge->shape);
		decode_sort_row(merge, &k, &m, &cnt, &nk, leaf, &row_cube);
		same = have && cur_month == m &&
			(merge->compare == NULL || DatumGetInt32(FunctionCall2Coll(merge->compare, C_COLLATION_OID, cur_key, k)) == 0);
		if (same)
		{
			cur_nkeys += nk;
			row_cube.row_count = cnt;
			if (bytes > 0)
				memcpy(row_cube.leaf, leaf, bytes);
			sift_scube_merge(&cube, &row_cube, NULL);
			sift_scube_free(&row_cube);
			continue;
		}
		if (have)
		{
			if (nkeys_out != NULL)
				*nkeys_out = cur_nkeys;
			emit(arg, cur_key, cur_month, &cube);
			sift_scube_free(&cube);
			MemoryContextReset(grp_cx);
		}
		if (merge->has_key && !merge->key_byval)
		{
			old = MemoryContextSwitchTo(grp_cx);
			cur_key = datumCopy(k, false, merge->key_len);
			MemoryContextSwitchTo(old);
		}
		else
			cur_key = k;
		cur_month = m;
		cur_nkeys = nk;
		cube = row_cube;
		cube.row_count = cnt;
		if (bytes > 0)
			memcpy(cube.leaf, leaf, bytes);
		have = true;
	}
	if (have)
	{
		if (nkeys_out != NULL)
			*nkeys_out = cur_nkeys;
		emit(arg, cur_key, cur_month, &cube);
		sift_scube_free(&cube);
	}
	tuplesort_end(merge->sort);
	ExecDropSingleTupleTableSlot(merge->put);
	ExecDropSingleTupleTableSlot(merge->get);
	FreeTupleDesc(merge->desc);
}

static void
row_fill_dset(SiftScopeCubeAcc *dst, const ScopeCubeRow *r)
{
	for (uint32 d = 0; d < dst->shape.ndsets; d++)
	{
		if (r->dset_overflow[d])
			sift_scube_dset_append(dst, d, NULL, 1);
		else if (r->ndset[d] > 0)
			sift_scube_dset_append(dst, d, r->dset_ids[d], r->ndset[d]);
	}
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
		SiftScopeCubeAcc cube;
		int64		nkeys = first->nkeys;

		sift_scube_init(&cube, merge->shape);
		cube.row_count = first->count;
		memcpy(cube.leaf, first->leaf, bytes);
		row_fill_dset(&cube, first);
		while (at < n && compare_rows(first, rows[at], merge) == 0)
		{
			const ScopeCubeRow *row = rows[at++];
			SiftScopeCubeAcc next;

			sift_scube_init(&next, merge->shape);
			next.row_count = row->count;
			nkeys += row->nkeys;
			memcpy(next.leaf, row->leaf, bytes);
			row_fill_dset(&next, row);
			sift_scube_merge(&cube, &next, NULL);
			sift_scube_free(&next);
		}
		if (nkeys_out != NULL)
			*nkeys_out = nkeys;
		emit(arg, first->key, first->month, &cube);
		sift_scube_free(&cube);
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
