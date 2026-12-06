#include "postgres.h"

#include "catalog/pg_collation_d.h"
#include "utils/typcache.h"

#include "col/f2/agg/scope/int.h"

/* check-memory: allow-allocs one aggregate state per key and month emitted by a partition */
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
	List	   *rows;
	FmgrInfo   *compare;
	SiftScopeShape shape;
	const ScopeSpec *spec;
};

SiftScopeMerge *
sift_scope_merge_begin(const ScopeSpec *spec)
{
	SiftScopeMerge *merge = palloc0(sizeof(*merge));

	merge->spec = spec;
	if (spec->by_key)
		merge->compare = &lookup_type_cache(spec->key_type, TYPECACHE_CMP_PROC_FINFO)->cmp_proc_finfo;
	for (int i = 0; i < spec->naggs; i++)
	{
		const SiftAggCall *agg = &spec->agg[i];

		if (agg->kind != SAGG_COUNT_STAR)
			merge->shape.nmeas = Max(merge->shape.nmeas, agg->arg.attno + 1);
	}
	return merge;
}

void
sift_scope_merge_add(SiftScopeMerge *merge, Datum key, int32 month, const ScopeSpec *spec, const SiftScopeCubeAcc *cube)
{
	const Size bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	ScopeCubeRow *row;

	if (cube->row_count == 0)
		return;
	row = palloc0(offsetof(ScopeCubeRow, leaf) + bytes);
	row->key = key;
	row->month = month;
	row->count = cube->row_count;
	row->nkeys = 1;
	for (int i = 0; i < spec->naggs; i++)
		if (spec->agg[i].kind != SAGG_COUNT_STAR)
		{
			const SiftScopeLeafAgg *l = &cube->leaf[spec->agg[i].arg.attno];

			row->leaf[merge->spec->agg[i].arg.attno] = *l;
			if (l->zflags & SIFT_SLA_FLOAT)
				merge->shape.float_meas |= UINT32_C(1) << merge->spec->agg[i].arg.attno;
		}
	merge->rows = lappend(merge->rows, row);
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

void
sift_scope_merge_emit_counted(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg, int64 *nkeys_out)
{
	const int n = list_length(merge->rows);
	const Size bytes = merge->shape.nmeas * sizeof(SiftScopeLeafAgg);
	ScopeCubeRow **rows;

	if (n == 0)
		return;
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
}

void
sift_scope_merge_emit(SiftScopeMerge *merge, SiftScopeEmit emit, void *arg)
{
	sift_scope_merge_emit_counted(merge, emit, arg, NULL);
}
