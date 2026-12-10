/*
 * col/f2/order.c - key_order = 'auto' of an index of format major 2: CREATE INDEX and REINDEX read a sample of the rows and write the order they choose to the option as
 * 'auto: entity[, time]', so that every later rebuild keeps it. A scope supplies its member and time columns before sampling, also when key_order is unset. The entity is a column the rows belong to (a foreign key or a column named *_id first) that is not unique and has
 * at least F2_AUTO_ROWS_PER_ENTITY rows per value; the time is the first date or timestamp column with more than one value. A table with fewer than F2_AUTO_MIN_SAMPLE rows leaves the
 * option as 'auto' and the index unkeyed (the function says it was deferred), unless the catalog alone names a foreign key and a time column.
 */
#include "postgres.h"

#include <math.h>

#include "access/htup_details.h"
#include "miscadmin.h"
#include "access/table.h"
#include "access/tableam.h"
#include "catalog/pg_type_d.h"
#include "utils/date.h"
#include "utils/lsyscache.h"
#include "utils/snapmgr.h"

#include "col/am.h"
#include "col/f2/f2.h"
#include "core/compat.h"
#include "core/f2/meta.h"

#define F2_AUTO_SAMPLE				4096
#define F2_AUTO_MIN_SAMPLE			64
#define F2_AUTO_ROWS_PER_ENTITY		4.0
#define F2_AUTO_SLOTS				(2 * F2_AUTO_SAMPLE)

typedef struct AutoCand
{
	AttrNumber	hatt;
	bool		time;
	bool		entity;
	bool		fk;
	bool		unique;
	uint32		nn;
	uint32		ndv;
	int64	   *seen;
	bool	   *used;
} AutoCand;

static bool
is_time_type(Oid type)
{
	return type == DATEOID || type == TIMESTAMPOID || type == TIMESTAMPTZOID;
}

static bool
key_type(Oid type)
{
	return type == INT2OID || type == INT4OID || type == INT8OID || is_time_type(type);
}

static int64
key_value(Oid type, Datum d)
{
	switch (type)
	{
		case INT2OID:
			return DatumGetInt16(d);
		case INT4OID:
			return DatumGetInt32(d);
		case DATEOID:
			return DatumGetDateADT(d);
		default:
			return DatumGetInt64(d);
	}
}

static bool
ends_in_id(const char *name)
{
	size_t		n = strlen(name);

	return n > 3 && strcmp(name + n - 3, "_id") == 0;
}

static AutoCand *
candidates(Relation heap, Relation index, int *n)
{
	int			natts = IndexRelationGetNumberOfKeyAttributes(index);
	AutoCand   *c = palloc0(natts * sizeof(AutoCand));

	*n = 0;
	for (int i = 0; i < natts; i++)
	{
		Form_pg_attribute att = TupleDescAttr(RelationGetDescr(index), i);
		AttrNumber	hatt = index->rd_index->indkey.values[i];
		AutoCand   *a = &c[*n];

		if (hatt == 0 || !key_type(att->atttypid) || strchr(NameStr(att->attname), ',') != NULL)
			continue;
		a->hatt = hatt;
		a->time = is_time_type(att->atttypid);
		a->fk = sift_attr_is_fk(heap, hatt);
		a->entity = a->fk || ends_in_id(NameStr(att->attname));
		a->unique = sift_attr_is_unique(heap, hatt);
		(*n)++;
	}
	return c;
}

static void
note(AutoCand *a, int64 v)
{
	uint32		h = (uint32) (((uint64) v * UINT64CONST(0x9E3779B97F4A7C15)) >> 40) % F2_AUTO_SLOTS;

	a->nn++;
	if (a->seen == NULL)
	{
		a->seen = palloc(F2_AUTO_SLOTS * sizeof(int64));
		a->used = palloc0(F2_AUTO_SLOTS);
	}
	while (a->used[h] && a->seen[h] != v)
		h = (h + 1) % F2_AUTO_SLOTS;
	if (!a->used[h])
	{
		a->used[h] = true;
		a->seen[h] = v;
		a->ndv++;
	}
}

void
sift_col_sample_visit(Relation heap, const SiftColSample *sample, SiftColSampleVisit visit, void *arg)
{
	TupleTableSlot *slot;
	int			ranges = sample->nranges;

	if (sample->rows != NULL)
	{
		slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
		for (int i = 0; i < sample->nrows; i++)
		{
			ExecStoreHeapTuple(sample->rows[i].tuple, slot, false);
			visit(slot, sample->rows[i].range, arg);
		}
	}
	else
	{
		Snapshot snap = RegisterSnapshot(GetTransactionSnapshot());
		int		seen = 0,
				quota = (sample->capacity + ranges - 1) / ranges;

		slot = table_slot_create(heap, NULL);
		for (int i = 0; i < ranges && seen < sample->capacity; i++)
		{
			BlockNumber start = (uint64) i * sample->pages / ranges;
			BlockNumber end = (uint64) (i + 1) * sample->pages / ranges;
			BlockNumber budget = (uint64) (i + 1) * sample->page_budget / ranges - (uint64) i * sample->page_budget / ranges;
			BlockNumber len = Min(Min(end - start, budget), Max(1, ceil((double) sample->capacity * sample->pages / (ranges * Max(1.0, sample->tuples)))));
			ItemPointerData lo, hi;
			TableScanDesc scan;
			int			limit = Min(sample->capacity, seen + quota);

			ItemPointerSet(&lo, start, FirstOffsetNumber);
			ItemPointerSet(&hi, start + len - 1, MaxOffsetNumber);
			scan = sift_table_beginscan_tidrange(heap, snap, &lo, &hi);
			while (seen < limit && table_scan_getnextslot_tidrange(scan, ForwardScanDirection, slot))
				seen += visit(slot, i, arg);
			table_endscan(scan);
		}
		UnregisterSnapshot(snap);
	}
	ExecDropSingleTupleTableSlot(slot);
}

typedef struct SampleCopy
{
	SiftColSample *sample;
	SiftColSampleRow *rows;
	Size		per_range;
	Size		used;
	int			range;
} SampleCopy;

static bool
copy_sample_row(TupleTableSlot *slot, int range, void *arg)
{
	SampleCopy *copy = arg;
	bool		free_tuple;
	HeapTuple	tuple = ExecFetchSlotHeapTuple(slot, false, &free_tuple);
	Size		bytes = HEAPTUPLESIZE + tuple->t_len;

	if (copy->range != range)
	{
		copy->range = range;
		copy->used = 0;
	}
	if (copy->used + bytes <= copy->per_range)
	{
		copy->rows[copy->sample->nrows++] = (SiftColSampleRow) {heap_copytuple(tuple), range};
		copy->used += bytes;
	}
	if (free_tuple)
		heap_freetuple(tuple);
	return true;
}

void
sift_col_sample_collect(Relation heap, SiftColSample *sample, Size budget)
{
	SampleCopy copy = {.sample = sample,.rows = palloc_array(SiftColSampleRow, sample->capacity)};

	if (sample->nranges > 0)
	{
		copy.per_range = Max((Size) BLCKSZ, budget / sample->nranges);
		sift_col_sample_visit(heap, sample, copy_sample_row, &copy);
	}
	sample->rows = copy.rows;
}

static uint32
sample_order(Relation heap, const SiftColSample *sample, AutoCand *c, int n)
{
	TupleTableSlot *slot = MakeSingleTupleTableSlot(RelationGetDescr(heap), &TTSOpsHeapTuple);
	uint32		rows = Min(sample->nrows, F2_AUTO_SAMPLE);

	for (uint32 r = 0; r < rows; r++)
	{
		ExecStoreHeapTuple(sample->rows[(uint64) r * sample->nrows / rows].tuple, slot, false);
		for (int i = 0; i < n; i++)
		{
			bool		isnull;
			Datum		d = slot_getattr(slot, c[i].hatt, &isnull);

			if (!isnull)
				note(&c[i], key_value(TupleDescAttr(RelationGetDescr(heap), c[i].hatt - 1)->atttypid, d));
		}
	}
	ExecDropSingleTupleTableSlot(slot);
	return rows;
}

static int
pick_entity(const AutoCand *c, int n, uint32 rows, bool catalog_only)
{
	int			best = -1;
	double		score,
				top = -1;

	for (int i = 0; i < n; i++)
	{
		if (c[i].time || c[i].unique)
			continue;
		if (catalog_only)
			score = c[i].fk ? 1 : -1;
		else if (c[i].nn >= rows / 2 && c[i].ndv >= 2 && (double) c[i].nn / c[i].ndv >= F2_AUTO_ROWS_PER_ENTITY)
			score = (c[i].entity ? 1000000.0 : 0.0) + c[i].ndv;
		else
			score = -1;
		if (score > top)
		{
			top = score;
			best = i;
		}
	}
	return top >= 0 ? best : -1;
}

static int
pick_time(const AutoCand *c, int n, uint32 rows, bool catalog_only)
{
	for (int i = 0; i < n; i++)
		if (c[i].time && (catalog_only || (c[i].nn >= rows / 2 && c[i].ndv >= 2)))
			return i;
	return -1;
}

static bool
resolve_key_order(Relation heap, Relation index, const SiftColSample *sample)
{
	int			n;
	AutoCand   *c;
	uint32		rows;
	bool		catalog_only;
	int			entity,
				time;
	StringInfoData v;
	const char *option = sift_col_options_key_order(index);
	bool		pending = sift_col_key_order_auto_pending(index);
	const char *scope_order;

	if (*option != '\0' && !pending)
		return false;
	scope_order = sift_f2_scope_key_order(index, sift_col_rel(index));
	if (scope_order != NULL)
	{
		sift_col_set_option(index, "key_order", psprintf("auto: %s", scope_order));
		return false;
	}
	if (!pending)
		return false;
	c = candidates(heap, index, &n);
	rows = sample_order(heap, sample, c, n);
	catalog_only = rows < F2_AUTO_MIN_SAMPLE;
	entity = pick_entity(c, n, rows, catalog_only);
	time = pick_time(c, n, rows, catalog_only);
	if (catalog_only && (entity < 0 || time < 0))
		return true;
	if (entity < 0 && time < 0)
		return false;
	initStringInfo(&v);
	if (entity >= 0)
		appendStringInfoString(&v, get_attname(RelationGetRelid(heap), c[entity].hatt, false));
	if (time >= 0)
		appendStringInfo(&v, "%s%s", v.len ? ", " : "", get_attname(RelationGetRelid(heap), c[time].hatt, false));
	sift_col_set_option(index, "key_order", psprintf("auto: %s", v.data));
	return false;
}


uint32
sift_f2_resolve_auto(Relation heap, Relation index, const SiftColSample *sample)
{
	bool		deferred;

	if (!IsBinaryUpgrade && strcmp(sift_col_options_row_key(index), "auto") == 0 && sift_col_track_deaf(heap) != NULL)
		sift_col_set_option(index, "track_changes", "off");
	if (sift_col_paths_redecide(index))
		sift_col_auto_paths(heap, index, sample);
	deferred = resolve_key_order(heap, index, sample);
	return deferred || sift_col_rel(index)->paths_pending ? SIFT_META_FLAG_AUTO_PENDING : 0;
}
