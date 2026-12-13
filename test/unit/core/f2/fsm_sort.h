#include "core/f2/fsm/sort.h"
#include "core/spool.c"

struct Tuplesortstate
{
	int64		values[4096];
	int			n, pos;
};

int sift_mem_maint_kb(void) { return 1024; }
Size sift_mem_budget_bytes(SiftBudgetClass cls, int participants, int operators) { return 1024 * 1024 / operators; }

Tuplesortstate *
tuplesort_begin_datum(Oid type, Oid op, Oid coll, bool nulls_first, int kb, SortCoordinate coord, int options)
{
	SIFT_CHECK(type == INT8OID && op == Int8LessOperator);
	return palloc0(sizeof(Tuplesortstate));
}

void
tuplesort_putdatum(Tuplesortstate *state, Datum d, bool isnull)
{
	SIFT_CHECK(!isnull && state->n < lengthof(state->values));
	state->values[state->n++] = DatumGetInt64(d);
}

static int
sort_int64(const void *a, const void *b)
{
	int64		x = *(const int64 *) a, y = *(const int64 *) b;

	return (x > y) - (x < y);
}

void tuplesort_performsort(Tuplesortstate *s) { qsort(s->values, s->n, sizeof(int64), sort_int64); }
void tuplesort_rescan(Tuplesortstate *s) { s->pos = 0; }
void tuplesort_end(Tuplesortstate *s) { pfree(s); }

bool
tuplesort_getdatum(Tuplesortstate *s, bool forward, bool copy, Datum *d, bool *isnull, Datum *abbrev)
{
	if (s->pos == s->n)
		return false;
	*d = Int64GetDatum(s->values[s->pos++]);
	*isnull = false;
	return true;
}
