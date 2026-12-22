#include "postgres.h"

#include "access/xact.h"
#include "access/xlog.h"
#include "replication/syncrep.h"
#include "replication/walsender.h"
#include "replication/walsender_private.h"

#include "core/maint/maint.h"
#include "core/wal_conflict.h"

#ifdef SIFT_TESTING
bool		sift_test_cut_with_standby;
#endif

bool
sift_standby_sender_active(const WalSnd *w)
{
	return w->pid != 0 && w->kind == REPLICATION_KIND_PHYSICAL &&
		(w->state == WALSNDSTATE_CATCHUP || w->state == WALSNDSTATE_STREAMING);
}

/* Receive-only streams report write/flush without replay and cannot serve standby queries. */
static bool
sender_replays_wal(XLogRecPtr apply, XLogRecPtr received)
{
	return !(XLogRecPtrIsInvalid(apply) && !XLogRecPtrIsInvalid(received));
}

static bool
standby_scan(bool sync_only, uint64 *lag_bytes, XLogRecPtr *replay_floor)
{
	XLogRecPtr	insert = lag_bytes != NULL ? GetXLogInsertRecPtr() : InvalidXLogRecPtr;
	XLogRecPtr	floor = PG_UINT64_MAX;
	bool		found = false;

	if (lag_bytes != NULL)
		*lag_bytes = 0;
	if (replay_floor != NULL)
		*replay_floor = PG_UINT64_MAX;
#ifdef SIFT_TESTING
	if (sift_test_cut_with_standby)
		return false;
#endif
	if (sync_only && !SyncRepRequested())
		return false;
	for (int i = 0; i < max_wal_senders; i++)
	{
		WalSnd	   *w = &WalSndCtl->walsnds[i];
		bool		streams;
		int			sync_priority;
		XLogRecPtr	apply,
					received;

		SpinLockAcquire(&w->mutex);
		streams = sift_standby_sender_active(w);
		sync_priority = w->sync_standby_priority;
		apply = w->apply;
		received = Max(w->write, w->flush);
		SpinLockRelease(&w->mutex);
		if (!streams || (sync_only && sync_priority <= 0))
			continue;
		if (!sender_replays_wal(apply, received))
			continue;
		found = true;
		if (lag_bytes == NULL && replay_floor == NULL)
			return true;
		floor = Min(floor, apply);
		if (lag_bytes != NULL && !XLogRecPtrIsInvalid(apply) && apply < insert)
			*lag_bytes = Max(*lag_bytes, insert - apply);
	}
	if (replay_floor != NULL)
		*replay_floor = floor;
	return found;
}

bool
sift_maint_standby_info(uint64 *lag_bytes, XLogRecPtr *replay_floor)
{
	return standby_scan(false, lag_bytes, replay_floor);
}

bool
sift_maint_sync_standby_lag(uint64 *lag_bytes)
{
	return standby_scan(true, lag_bytes, NULL);
}

bool
sift_maint_standby_blocks_tail(void)
{
	uint64		lag;

	return sift_standby_conflicts && sift_maint_standby_info(&lag, NULL) && lag >= SIFT_STANDBY_DEFER_LAG;
}
