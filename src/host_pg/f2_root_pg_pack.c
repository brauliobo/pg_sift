#pragma GCC diagnostic ignored "-Wmissing-prototypes"
#include "host_pg/f2_root_pg_storage.h"

SiftStatus
f2e_pack_begin(Relation rel, bool split, SiftUncommittedGuard **guard, bool *locked,
			   SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*guard = palloc(sizeof(**guard));
		sift_uncommitted_guard_init(*guard, rel);
		sift_phase_visit(sift_resource_id(col_pack_publish, swap_to_slots_visits, count));
		*locked = split && ConditionalLockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_pack_lock(Relation rel, uint64 group, bool change, bool *acquired, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		*acquired = sift_part_lock_acquire(
			rel, group, change ? SIFT_PART_CHANGE : SIFT_PART_COMPACT, ExclusiveLock, !change);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
f2e_pack_track(SiftUncommittedGuard *guard, BlockNumber block, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_phase_visit(sift_resource_id(col_pack_publish, write_bins_visits, count));
		sift_uncommitted_guard_track_blocks(guard, &block, 1);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
f2e_pack_unlock(Relation rel, uint64 group, bool change)
{
	sift_part_lock_release(rel, group, change ? SIFT_PART_CHANGE : SIFT_PART_COMPACT,
						   ExclusiveLock);
}

void
f2e_pack_split_unlock(Relation rel)
{
	UnlockPage(rel, SIFT_F2_SPLIT_LOCK_BLKNO, ExclusiveLock);
}

void
f2e_pack_end(SiftUncommittedGuard *guard, bool committed)
{
	if (committed)
		sift_uncommitted_guard_disarm(guard);
	else
		sift_uncommitted_guard_abort_quiet(guard);
	pfree(guard);
}

SiftStatus
f2e_pack_publish(Relation rel, uint64 updated, uint64 retired, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		sift_derived_request_for_base(rel);
		SIFT_COMPACT_NOTE_PACK(updated, retired);
	}
	SIFT_HOST_CATCH();
	return status;
}

SiftStatus
sift_f2s3_pack_stage_pace_try(int first, int nbins, bool after_bins, SiftErrBuf *err)
{
	SiftStatus status;
	SIFT_HOST_TRY(err, status)
	{
		if (after_bins)
			sift_f2_pace_pay();
		else
			sift_maint_stage(SIFT_PHASE_PACK_TAILS, first, nbins);
	}
	SIFT_HOST_CATCH();
	return status;
}

void
sift_f2s3_pack_visit(int tag)
{
	sift_phase_visit(tag == 0 ? sift_resource_id(col_pack_publish, pack_batch_visits, count)
							  : sift_resource_id(col_pack_publish, pack_bins_visits, count));
}
