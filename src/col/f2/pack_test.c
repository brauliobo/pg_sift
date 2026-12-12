#include "postgres.h"

#ifdef SIFT_TESTING
#include "executor/instrument.h"
#include "miscadmin.h"

#include "col/f2/test_int.h"
#include "col/f2/tier/host.h"
#include "core/f2/fsm/int.h"
#include "core/f2/manifest/batch.h"
#include "core/f2/manifest/int.h"
#include "core/f2/manifest/owners.h"
#include "core/f2/manifest/source.h"

PG_FUNCTION_INFO_V1(sift_test_f2_pack_drain);
PG_FUNCTION_INFO_V1(sift_test_f2_pack_pending);
PG_FUNCTION_INFO_V1(sift_test_f2_pack_stats);
PG_FUNCTION_INFO_V1(sift_test_f2_pack_rehome);

Datum
sift_test_f2_pack_rehome(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessExclusiveLock);
	uint64		cursor = 0;
	int			moved;
	int64		total = 0;

	while (!sift_manifest_rehome_owners(rel, SIFT_FIRST_SLAB_BLKNO, &cursor, &moved))
	{
		SIFT_INVARIANT(moved > 0 && moved <= SIFT_OWNER_HEIGHT + 1, "rehome replaces one owner path");
		total += moved;
	}
	index_close(rel, NoLock);
	PG_RETURN_INT64(total);
}

static void
drain_parts(Relation rel, SiftManifestBatch *batch, const SiftPartitionEntry *e, uint64 version)
{
	SiftStructRead read;
	SiftSourceCursor cursor;
	SiftSourcePage page;
	SiftPartDesc keep = {0};

	sift_struct_read_lock(rel, &read);
	PG_TRY();
	{
		SIFT_INVARIANT(sift_mf_recheck_version(&read) == version, "the fixture still has the captured list");
		sift_source_begin(&cursor, e);
		while (sift_source_next(rel, e, &cursor, &page))
		{
			uint64		gens[lengthof(page.parts)];
			int			n = 0;
			SiftExtent *ext;
			int			next;

			for (uint32 i = 0; i < page.n; i++)
			{
				const SiftPartDesc *d = &page.parts[i];

				SIFT_INVARIANT(d->dv_blk == InvalidBlockNumber, "the packing fixture has no deletes");
				sift_manifest_batch_expect(batch, d, 0);
				if (d->flags & SIFT_PART_FLAG_PACKED_SLOT)
					continue;
				if (!keep.part_gen)
					keep = *d;
				else
					gens[n++] = d->part_gen;
			}
			next = sift_tier_release_extents(rel, 1, page.parts, page.n, gens, n, true, &ext);
			if (next)
			{
				sift_manifest_batch_retire(batch, ext, next);
				pfree(ext);
			}
		}
		sift_source_close(&cursor);
	}
	PG_FINALLY();
	{
		sift_struct_read_end(&read);
	}
	PG_END_TRY();
	SIFT_INVARIANT(keep.part_gen != 0, "the replacement retains one unpacked part");
	sift_manifest_batch_put(batch, &keep);
}

Datum
sift_test_f2_pack_drain(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, RowExclusiveLock);
	SiftPartitionEntry e;
	uint64		version;
	SiftManifestBatch *batch;
	volatile bool committed = false;

	SIFT_INVARIANT(sift_manifest_find_entry_ver(rel, 1, sift_mf_zero_bound, &e, &version), "the packed test partition exists");
	sift_manifest_require_owners(rel);
	batch = sift_manifest_batch_begin(rel, &e, version, 0);
	PG_TRY();
	{
		drain_parts(rel, batch, &e, version);
		sift_manifest_batch_publish(batch, &committed);
	}
	PG_FINALLY();
	{
		sift_manifest_batch_end(batch);
	}
	PG_END_TRY();
	index_close(rel, NoLock);
	PG_RETURN_BOOL(committed);
}

Datum
sift_test_f2_pack_pending(PG_FUNCTION_ARGS)
{
	Relation	rel = f2t_open_index(fcinfo, AccessShareLock);
	BlockNumber blk = PG_GETARG_INT64(1);
	uint32		holdoff = InterruptHoldoffCount;
	Buffer		root = sift_fsm_share_root(rel);
	ExtVec		queue = {0}, pages = {0};
	int			count = 0;

	PG_TRY();
	{
		sift_fsm_walk_list(rel, FSMM(BufferGetPage(root))->quarantine_head, SIFT_FSM_CLASS_QUEUE, &queue, &pages);
	}
	PG_FINALLY();
	{
		sift_xlog_catch_release(&(SiftXlog) {0}, holdoff, root);
	}
	PG_END_TRY();
	for (Size i = 0; i < queue.n; i++)
		count += blk >= queue.v[i].start && blk - queue.v[i].start < queue.v[i].nblocks;
	index_close(rel, NoLock);
	PG_RETURN_INT32(count);
}

Datum
sift_test_f2_pack_stats(PG_FUNCTION_ARGS)
{
	Datum		v[] = {
		Int64GetDatum(sift_owner_stats.probes),
		Int64GetDatum(sift_owner_stats.checks),
		Int64GetDatum(sift_owner_stats.reads),
		Int64GetDatum(sift_owner_stats.writes),
		Int64GetDatum(sift_owner_stats.staged),
		Int64GetDatum(sift_owner_stats.retired),
		Int64GetDatum(sift_owner_stats.conflicts),
		Int64GetDatum(sift_owner_stats.publications),
		Int64GetDatum(sift_owner_stats.list_pages),
		Int64GetDatum(sift_owner_stats.descriptors),
		Int64GetDatum(sift_owner_stats.locked_pages),
		Int64GetDatum(sift_owner_stats.spill_read),
		Int64GetDatum(sift_owner_stats.spill_written),
		Int64GetDatum(sift_owner_stats.alloc_pages),
		Int64GetDatum(sift_owner_stats.alloc_wal),
		Int64GetDatum(sift_owner_stats.queue_pages),
		Int64GetDatum(sift_owner_stats.queue_wal),
		Int64GetDatum(sift_owner_stats.node_wal),
		Int64GetDatum(sift_owner_stats.peak),
		Int64GetDatum(pgBufferUsage.shared_blks_hit),
		Int64GetDatum(pgBufferUsage.shared_blks_read),
		Int64GetDatum(pgBufferUsage.shared_blks_dirtied),
		Int64GetDatum(pgBufferUsage.shared_blks_written),
		Int64GetDatum(pgWalUsage.wal_bytes),
		Int64GetDatum(pgBufferUsage.temp_blks_read),
		Int64GetDatum(pgBufferUsage.temp_blks_written)
	};
	bool		nulls[lengthof(v)] = {0};

	return f2t_record_result(fcinfo, v, nulls);
}

#endif
