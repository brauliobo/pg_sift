/*
 * col/f2/tail_test.c - a standby reads a partition tail from a snapshot taken before a split or merge.
 */
#include "postgres.h"

#ifdef SIFT_TESTING

#include "utils/builtins.h"

#include "col/f2/tail_int.h"
#include "col/f2/test_int.h"
#include "core/f2/manifest/manifest.h"
#include "core/f2/manifest/tail.h"

PG_FUNCTION_INFO_V1(sift_test_f2_tail_snapshot);
PG_FUNCTION_INFO_V1(sift_test_f2_tail_read);

/* (index, part_id) -> the manifest entry of that partition, when it has a tail page, and the manifest version it was read at */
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
			raw = palloc(VARHDRSZ + sizeof(SiftPartitionEntry) + sizeof(uint64));
			SET_VARSIZE(raw, VARHDRSZ + sizeof(SiftPartitionEntry) + sizeof(uint64));
			memcpy(VARDATA(raw), &mr.entries[i], sizeof(SiftPartitionEntry));
			memcpy(VARDATA(raw) + sizeof(SiftPartitionEntry), &mr.version, sizeof(uint64));
			break;
		}
	pfree(mr.entries);
	relation_close(rel, AccessShareLock);
	if (raw == NULL)
		PG_RETURN_NULL();
	PG_RETURN_BYTEA_P(raw);
}

/* (index, snapshot, at_version) -> whether the tail still names a pending-delete head; at_version reads the tail the snapshot named, as a scan of that manifest version */
Datum
sift_test_f2_tail_read(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	bytea	   *raw = PG_GETARG_BYTEA_PP(1);
	SiftPartitionEntry entry;
	uint64		version;
	SiftPartTailView view;

	SIFT_INVARIANT(VARSIZE_ANY_EXHDR(raw) == sizeof(entry) + sizeof(version), "invalid test partition snapshot");
	memcpy(&entry, VARDATA_ANY(raw), sizeof(entry));
	memcpy(&version, VARDATA_ANY(raw) + sizeof(entry), sizeof(version));
	sift_standby_recycled_attach();
	if (PG_GETARG_BOOL(2))
		sift_part_tail_read_ver(rel, &entry, version, &view);
	else
		sift_part_tail_read(rel, &entry, &view);
	relation_close(rel, AccessShareLock);
	PG_RETURN_BOOL(BlockNumberIsValid(view.pd_head));
}

PG_FUNCTION_INFO_V1(sift_test_f2_rehome_stats);
Datum
sift_test_f2_rehome_stats(PG_FUNCTION_ARGS)
{
	const SiftRehomeStats *s = &sift_rehome_stats;
	Datum		v[] = {Int64GetDatum(s->requests), Int64GetDatum(s->windows), Int64GetDatum(s->holders), Int64GetDatum(s->peak_holders),
		Int64GetDatum(s->pages), Int64GetDatum(s->peak_pages), Int64GetDatum(s->peak_bytes), Int64GetDatum(s->peak_writes),
		Int64GetDatum(s->changes), Int64GetDatum(s->advances), Int64GetDatum(s->before), Int64GetDatum(s->after),
		Int64GetDatum(s->moved), CStringGetTextDatum(s->reason ? s->reason : "idle"), Int64GetDatum(s->cut), Int64GetDatum(s->used), Int64GetDatum(s->reusable),
		Int64GetDatum(s->key_advances), Int64GetDatum(s->offset_advances), Int64GetDatum(s->checkpoints), Int64GetDatum(s->checkpoint_pages),
		Int64GetDatum(s->hits), Int64GetDatum(s->reads), Int64GetDatum(s->dirtied), Int64GetDatum(s->written), Int64GetDatum(s->wal),
		Int64GetDatum(s->temp_read), Int64GetDatum(s->temp_written)};
	bool		nulls[lengthof(v)] = {0};

	return f2t_record_result(fcinfo, v, nulls);
}
#endif
