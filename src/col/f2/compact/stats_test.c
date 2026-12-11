/*
 * col/f2/compact/stats_test.c - test-only totals of the compactions this backend committed through VACUUM, sift.maintain() and sift.merge() (the SiftCompactResult of each,
 * compact.h SIFT_COMPACT_NOTE), and of the tiny parts sift_compact_pack_tails moved into shared pages with the pages that gave back.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "funcapi.h"
#include "miscadmin.h"
#include "storage/lock.h"

#include "col/f2/test_int.h"
#include "core/extent.h"
#include "core/f2/manifest/manifest.h"
#include "core/part_lock.h"

typedef struct CompactTotals
{
	int64		calls;
	int64		join_calls;
	int64		rewrite_calls;
	int64		deferred;
	int64		granules_copied;
	int64		granules_written;
	int64		rows_in;
	int64		rows_out;
	int64		dead_dropped;
	int64		frozen;
	int64		bytes_out;
	int64		dict_cols_remapped;
	int64		pack_parts_packed;
	int64		pack_pages_freed;
} CompactTotals;

static CompactTotals totals;

void
sift_compact_note(const SiftCompactResult *res, bool join_only, bool done)
{
	if (!done)
	{
		totals.deferred++;
		return;
	}
	totals.calls++;
	totals.join_calls += join_only;
	totals.rewrite_calls += !join_only;
	totals.granules_copied += res->granules_copied;
	totals.granules_written += res->granules_written;
	totals.rows_in += res->rows_in;
	totals.rows_out += res->rows_out;
	totals.dead_dropped += res->dead_dropped;
	totals.frozen += res->frozen;
	totals.bytes_out += res->bytes_out;
	totals.dict_cols_remapped += res->dict_cols_remapped;
}

/* parts moved into one new shared page, freed the header blocks they left */
void
sift_compact_note_pack(int parts, const SiftExtent *freed, int nfreed)
{
	int64		pages = 0;

	for (int i = 0; i < nfreed; i++)
		pages += freed[i].nblocks;
	totals.pack_parts_packed += parts;
	totals.pack_pages_freed += pages - (parts > 0);
}

PG_FUNCTION_INFO_V1(sift_test_f2_compact_stats);

/* (reset): the totals since the last reset (granules_reencoded: written but not copied), which a true reset starts again after reading */
Datum
sift_test_f2_compact_stats(PG_FUNCTION_ARGS)
{
	const CompactTotals *t = &totals;
	int64		v[15] = {t->calls, t->join_calls, t->rewrite_calls, t->deferred, t->granules_copied, t->granules_written - t->granules_copied, t->rows_in, t->rows_out,
		t->dead_dropped, t->frozen, t->bytes_out, t->dict_cols_remapped, t->pack_parts_packed, t->pack_pages_freed, t->granules_written};
	Datum		d[15];
	bool		nulls[15] = {false};
	TupleDesc	desc;

	SIFT_INVARIANT(get_call_result_type(fcinfo, NULL, &desc) == TYPEFUNC_COMPOSITE, "return type must be a row type");
	for (int i = 0; i < 15; i++)
		d[i] = Int64GetDatum(v[i]);
	if (PG_GETARG_BOOL(0))
		totals = (CompactTotals) {0};
	PG_RETURN_DATUM(HeapTupleGetDatum(heap_form_tuple(desc, d, nulls)));
}

void
f2t_check_compact_locks(Relation rel, uint64 part_id)
{
	LockRelId id = rel->rd_lockInfo.lockRelId;
	LOCKTAG		tag;

	SET_LOCKTAG_PAGE(tag, id.dbId, id.relId, SIFT_F2_SPLIT_LOCK_BLKNO);
	if (LockHeldByMe(&tag, ExclusiveLock, false) ||
		sift_part_lock_mode_held(rel, part_id, SIFT_PART_COMPACT, ExclusiveLock) ||
		sift_part_lock_mode_held(rel, part_id, SIFT_PART_CHANGE, ExclusiveLock))
		elog(ERROR, "compaction left a heavyweight lock held");
}

PG_FUNCTION_INFO_V1(sift_test_f2_partition_lock);

Datum
sift_test_f2_partition_lock(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_col_index(fcinfo, AccessShareLock);
	uint64		part_id = PG_GETARG_INT64(1);
	uint64		second = PG_GETARG_INT64(2);

	if (second == 0)
		sift_part_lock_acquire(rel, part_id, SIFT_PART_CHANGE, ShareLock, false);
	else
		sift_manifest_lock_pair(rel, part_id, second, true);
	relation_close(rel, NoLock);
	PG_RETURN_BOOL(true);
}

PG_FUNCTION_INFO_V1(sift_test_f2_partition_lock_tag);

Datum
sift_test_f2_partition_lock_tag(PG_FUNCTION_ARGS)
{
	LockRelId	id = {.dbId = MyDatabaseId, .relId = PG_GETARG_OID(0)};
	LOCKTAG		tag = sift_part_lock_tag(id, PG_GETARG_INT64(1), SIFT_PART_CHANGE);

	LockAcquire(&tag, ExclusiveLock, false, false);
	PG_RETURN_VOID();
}

#endif							/* SIFT_TESTING */
