#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"
#include "col/f2/gbuf/gbuf.h"
#include "core/steps.h"

extern uint64 sift_f2s3_loc_oldest_rs(void *ctx);
extern bool sift_f2s3_loc_evict_one_rs(void *ctx);
static const SiftCacheKind loc_tid_index_kind = {"f2_tid_indexes", sift_f2s3_loc_oldest_rs,
												 sift_f2s3_loc_evict_one_rs, NULL};

SiftStatus
sift_f2s3_slab_gate_reread_try(SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SIFT_F2_GATE(SIFT_F2_GATE_SLAB_REREAD);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_slab_visit_keep(void)
{
	sift_phase_visit(sift_resource_id(core_cache_eviction, keep_rows_visits, count));
}

void
sift_f2s3_par_visit_window(void)
{
	sift_phase_visit(sift_resource_id(agg_parallel_stream, f2_plan_window_visits, count));
}

void
sift_f2s3_loc_register_cache(void)
{
	sift_cache_register(&loc_tid_index_kind);
	f2_gbuf_register_invalidation();
}

void
sift_f2s3_loc_rel_meta(Relation rel, Oid *relid, uint32 *relhash, bool *is_index)
{
	*relid = RelationGetRelid(rel);
	*relhash = sift_f2_rel_hash(rel);
	*is_index = rel->rd_rel->relkind == RELKIND_INDEX;
}

Size
sift_f2s3_loc_tid_limit(void)
{
	return sift_limit_or(tid_index_max, 64);
}

void
sift_f2s3_loc_pin_uncache_if_over(SiftF2PartPin *pin)
{
	if (!pin->uncached)
	{
		sift_cache_resync_context(pin->cx);
		if (!sift_cache_commit())
			sift_f2_pin_uncache(pin);
	}
}

SiftStatus
sift_f2s3_loc_packed_call_try(SiftF2PackedHit packed_fn, SiftF2PartPin *pin,
							  const SiftPartitionEntry *entry, const SiftTidHashHit *hits,
							  int nhits, void *arg, bool *taken_out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*taken_out = packed_fn(pin, entry, hits, nhits, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftF2GranuleLoader
sift_f2s3_loc_gbuf_load_fn(void)
{
	return sift_f2_gbuf_load;
}

void
sift_f2s3_loc_visit_build(void)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, tid_index_build_visits, count));
#ifdef SIFT_TESTING
	if (sift_test_phase_gate)
		elog(DEBUG1, "sift locate index build");
#endif
}

bool
sift_f2s3_loc_stress(void)
{
#ifdef SIFT_TESTING
	return sift_cache_stress;
#else
	return false;
#endif
}

SiftStatus
f2e_loc_rel(Relation rel, SiftF2Rel **metadata, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*metadata = sift_f2_rel(rel);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_load(Relation rel, SiftF2Store *store, SiftF2PartPin *pin, uint32 granule,
			 SiftF2GranuleLoader loader, SiftF2GranuleBuf **buffer, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*buffer = loader(rel, store, pin, granule);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_visit(SiftF2GranuleBuf *buffer, const SiftPartitionEntry *entry,
			  const SiftPartTailView *tail, void *arg, SiftF2GranuleVisit visit, bool *stop,
			  SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*stop = visit(buffer, entry, tail, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_accept(const SiftF2GranuleBuf *buffer, const SiftPartitionEntry *entry, int row, void *arg,
			   SiftF2RowAccept accept, bool *accepted, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*accepted = accept(buffer, entry, row, arg);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_appends(Relation rel, uint32 part_id, bool *recovery, uint64 *appends, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*recovery = RecoveryInProgress();
		*appends = *recovery ? 0 : sift_part_appends(&rel->rd_locator, part_id);
	}
	SIFT_HOST_CATCH();
	return status;
}

#ifdef SIFT_TESTING
#include "executor/instrument.h"
#include "pgstat.h"

typedef struct LocateUsage
{
	int64 blocks, hits, reads, dirtied, written, temp_read, temp_written;
	uint64 wal;
} LocateUsage;

SiftStatus
f2e_loc_usage(Relation rel, LocateUsage *out, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*out = (LocateUsage) {
			pgstat_should_count_relation(rel) ? rel->pgstat_info->counts.blocks_fetched : -1,
			pgBufferUsage.shared_blks_hit, pgBufferUsage.shared_blks_read, pgBufferUsage.shared_blks_dirtied,
			pgBufferUsage.shared_blks_written, pgBufferUsage.temp_blks_read, pgBufferUsage.temp_blks_written,
			pgWalUsage.wal_bytes
		};
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_report(Relation rel, const LocateUsage *u, bool found, int requests, uint64 parts, uint64 granules,
			   uint64 sleeps, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		int64 blocks = u->blocks < 0 ? -1 : rel->pgstat_info->counts.blocks_fetched - u->blocks;

		elog(DEBUG1, "sift locate work: attempts=%d retries=%d parts=" UINT64_FORMAT, requests, requests - 1, parts);
		elog(DEBUG1, "sift locate: found=%d tid_requests=%d granules=" UINT64_FORMAT " blocks=" INT64_FORMAT
			 " sleeps=" UINT64_FORMAT " hits=" INT64_FORMAT " reads=" INT64_FORMAT " dirtied=" INT64_FORMAT
			 " written=" INT64_FORMAT " temp_read=" INT64_FORMAT " temp_written=" INT64_FORMAT " wal=" UINT64_FORMAT,
			 found, requests, granules, blocks, sleeps, pgBufferUsage.shared_blks_hit - u->hits,
			 pgBufferUsage.shared_blks_read - u->reads, pgBufferUsage.shared_blks_dirtied - u->dirtied,
			 pgBufferUsage.shared_blks_written - u->written, (pgBufferUsage.temp_blks_read - u->temp_read) * BLCKSZ,
			 (pgBufferUsage.temp_blks_written - u->temp_written) * BLCKSZ, pgWalUsage.wal_bytes - u->wal);
	}
	SIFT_HOST_CATCH();
	return status;
}
#endif

SiftStatus
f2e_loc_begin(Relation rel, bool *guarded, bool *is_index, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_phase_visit(sift_resource_id(col_tid_locate, locate_guarded_visits, count));
		*guarded = sift_horizon_read_guard(rel);
		*is_index = rel->rd_rel->relkind == RELKIND_INDEX;
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_loc_plan(Relation rel, MemoryContext pins, bool retry, const SiftPlanSnapshot **plan,
			 SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SIFT_STEP(LOCATE_RETRY);
		*plan = sift_plan_cache_get(rel, pins);
		if (retry)
		{
#ifdef SIFT_TESTING
			elog(DEBUG1, "sift locate restart");
#endif
			SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_AGAIN);
		}
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_loc_packed(SiftF2PackedTry *packed, uint64 version, SiftF2PackedHit *hit, void **arg)
{
	packed->manifest_ver = version;
	*hit = packed->hit;
	*arg = packed->arg;
}

void
f2e_loc_found(const SiftF2PackedTry *packed, bool *found)
{
	*found = packed->found;
}

void
f2e_loc_candidates(void)
{
	sift_phase_visit(sift_resource_id(col_tid_locate, visit_candidates_visits, count));
}

SiftStatus
f2e_loc_finish(Relation rel, const SiftPlanSnapshot *plan, const SiftStructRead *read,
			   SiftF2Loc *loc, SiftF2LocateRemap remap, SiftF2RowCheck check, void *arg, uint64 tid,
			   int attempt, bool found, bool published, bool *result, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*result = found;
		if (!found && remap)
		{
			*result = remap(plan, read, tid, loc, arg);
			if (!attempt && !published)
				SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_MISS);
		}
		if (*result && check)
		{
			loc->captured_version = plan->manifest_version;
			check(rel, tid, loc, arg);
			loc->captured_version = 0;
		}
		if (!attempt && published)
			SIFT_F2_GATE(SIFT_F2_GATE_LOCATE_PUBLISHED);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_slab_info(const SiftF2Store *store, const SiftPartSpec **spec, Snapshot *snapshot,
			  bool *recovery, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*spec = &store->spec;
		*snapshot = ActiveSnapshotSet() ? GetActiveSnapshot() : GetTransactionSnapshot();
		*recovery = RecoveryInProgress();
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_slab_visible(Snapshot snap, const TransactionId *xmin, const CommandId *cmin, uint8 *visible,
				 int rows, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftXidCache cache;
		sift_xid_cache_init(&cache, snap);
		for (int i = 0; i < rows; i++)
			visible[i] = sift_vis_inserted_cached(&cache, xmin[i], cmin[i]);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_slab_part(Relation rel, const SiftPartSpec *spec, SiftRowBuf *buffer, SiftPartDesc *desc,
			  uint32 part_id, SiftPart **part, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		SiftColIn *cols = palloc(Max(spec->ncols, 1) * sizeof(*cols));
		SiftRows rows = sift_rowbuf_rows(buffer, cols, spec);
		*part = sift_part_rows_in_memory(rel, part_id, SIFT_TIER_HOT_L0, &rows, desc);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_slab_plan(Relation rel, MemoryContext cx, SiftPlanPartMatch match, void *arg,
			  const SiftPlanSnapshot **plan, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*plan = match ? sift_plan_hydrated_get_matching(rel, cx, match, arg)
					  : sift_plan_hydrated_get(rel, cx);
	}
	SIFT_HOST_CATCH();
	return status;
}
