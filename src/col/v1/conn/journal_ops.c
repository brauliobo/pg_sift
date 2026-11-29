#include "postgres.h"

#include "col/am/conn_route.h"
#include "col/v1/conn/conn.h"

extern PGDLLEXPORT Datum sift_col_connection_fill(PG_FUNCTION_ARGS);
extern const SiftColJournalOps sift_v1_journal_ops;

static SiftConnWhy
v1_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp)
{
	return sift_conn_take(heap, index, snap, stamp, NULL);
}

static bool
v1_state(Relation index, uint64 *lineage, uint64 *records)
{
	SiftConnGen gen;

	if (!sift_conn_gen(index, &gen))
		return false;
	*lineage = gen.lineage;
	*records = gen.records;
	return true;
}

static void
v1_alter(Relation heap, Relation index)
{
	sift_conn_alter(index);
}

static Datum
v1_fill(Relation index, FunctionCallInfo fcinfo)
{
	return sift_col_connection_fill(fcinfo);
}

const SiftColJournalOps sift_v1_journal_ops = {
	.on = sift_conn_journal_on,
	.take = v1_take,
	.vouches = sift_conn_vouches,
	.inserted_rows = sift_conn_inserted_rows,
	.changed = sift_conn_changed,
	.state = v1_state,
	.alter = v1_alter,
	.fill = v1_fill,
};
