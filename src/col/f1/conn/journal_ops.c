#include "postgres.h"

#include "funcapi.h"

#include "col/am/conn_route.h"
#include "col/f1/am.h"
#include "col/f1/conn/conn.h"

extern const SiftColJournalOps sift_f1_journal_ops;

static SiftConnWhy
f1_take(Relation heap, Relation index, Snapshot snap, SiftConnStamp *stamp)
{
	return sift_conn_take(heap, index, snap, stamp, NULL);
}

static bool
f1_state(Relation index, uint64 *lineage, uint64 *records)
{
	SiftConnGen gen;

	if (!sift_conn_gen(index, &gen))
		return false;
	*lineage = gen.lineage;
	*records = gen.records;
	return true;
}

static void
f1_alter(Relation heap, Relation index)
{
	sift_conn_alter(index);
}

/* For each connection of the child index, the segments of the index and those that hold the found flags under a stamp, read from the stamps of the segments, which are in their schemas */
static Datum
f1_fill(Relation index, FunctionCallInfo fcinfo)
{
	ReturnSetInfo *rsi = (ReturnSetInfo *) fcinfo->resultinfo;
	SiftConnSpecs *specs;
	int64		segments = 0,
				filled[SIFT_CONN_MAX_CONNECTIONS] = {0};

	InitMaterializedSRF(fcinfo, 0);
	specs = sift_conn_specs(index);
	if (specs != NULL && specs->n > 0)
	{
		SiftDirSnapshot *snap = sift_dir_read(index);

		for (int i = 0; i < snap->nsegs; i++)
		{
			SiftColSegment *seg;

			if (snap->segs[i].kind != SIFT_SEG_IMMUTABLE || (snap->segs[i].flags & SIFT_SEG_UNIT))
				continue;
			seg = sift_cseg_open(index, &snap->segs[i], CurrentMemoryContext);
			segments++;
			for (int c = 0; c < specs->n && c < seg->nconn; c++)
				filled[c] += seg->conn[c].lineage != 0;
			sift_cseg_close(seg);
		}
	}
	for (int c = 0; specs != NULL && c < specs->n; c++)
	{
		Datum		v[3] = {Int32GetDatum(c + 1), Int64GetDatum(segments), Int64GetDatum(filled[c])};
		bool		nulls[3] = {false};

		tuplestore_putvalues(rsi->setResult, rsi->setDesc, v, nulls);
	}
	return (Datum) 0;
}

const SiftColJournalOps sift_f1_journal_ops = {
	.on = sift_conn_journal_on,
	.take = f1_take,
	.vouches = sift_conn_vouches,
	.inserted_rows = sift_conn_inserted_rows,
	.changed = sift_conn_changed,
	.state = f1_state,
	.alter = f1_alter,
	.fill = f1_fill,
};
