/*
 * col/f2/tail_test.c - a standby reads a partition tail from a snapshot taken before a split or merge.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "col/f2/test_int.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/tail.h"

PG_FUNCTION_INFO_V1(sift_test_f2_tail_snapshot);
PG_FUNCTION_INFO_V1(sift_test_f2_tail_read);

/* (index, part_id) -> the manifest entry of that partition, when it has a tail page */
Datum
sift_test_f2_tail_snapshot(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	SiftManifestRead mr = sift_manifest_read_range(rel, NULL, NULL);
	uint64		part = PG_GETARG_INT64(1);
	bytea	   *raw = NULL;

	for (int i = 0; i < mr.n; i++)
		if (mr.entries[i].part_id == part && BlockNumberIsValid(sift_partentry_disk_tail_blk(&mr.entries[i])))
		{
			raw = palloc(VARHDRSZ + sizeof(SiftPartitionEntry));
			SET_VARSIZE(raw, VARHDRSZ + sizeof(SiftPartitionEntry));
			memcpy(VARDATA(raw), &mr.entries[i], sizeof(SiftPartitionEntry));
			break;
		}
	pfree(mr.entries);
	relation_close(rel, AccessShareLock);
	if (raw == NULL)
		PG_RETURN_NULL();
	PG_RETURN_BYTEA_P(raw);
}

/* (index, snapshot) -> whether the tail still names a pending-delete head */
Datum
sift_test_f2_tail_read(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	bytea	   *raw = PG_GETARG_BYTEA_PP(1);
	SiftPartitionEntry entry;
	SiftPartTailView view;

	SIFT_INVARIANT(VARSIZE_ANY_EXHDR(raw) == sizeof(entry), "invalid test partition snapshot");
	memcpy(&entry, VARDATA_ANY(raw), sizeof(entry));
	sift_standby_recycled_attach();
	sift_part_tail_read(rel, &entry, &view);
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(BlockNumberIsValid(view.pd_head));
}

#endif
