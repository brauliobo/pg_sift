#include "postgres.h"

#include "access/xlog.h"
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

bool
sift_maint_standby_info(uint64 *lag_bytes, XLogRecPtr *replay_floor)
{
	XLogRecPtr	insert = lag_bytes != NULL ? GetXLogInsertRecPtr() : InvalidXLogRecPtr;
	XLogRecPtr	floor = PG_UINT64_MAX;
	bool		any = false;

	if (lag_bytes != NULL)
		*lag_bytes = 0;
	if (replay_floor != NULL)
		*replay_floor = PG_UINT64_MAX;
#ifdef SIFT_TESTING
	if (sift_test_cut_with_standby)
		return false;
#endif
	for (int i = 0; i < max_wal_senders; i++)
	{
		WalSnd	   *w = &WalSndCtl->walsnds[i];
		bool		streams;
		XLogRecPtr	apply,
					received;

		SpinLockAcquire(&w->mutex);
		streams = sift_standby_sender_active(w);
		apply = w->apply;
		received = Max(w->write, w->flush);
		SpinLockRelease(&w->mutex);
		if (!streams)
			continue;
		/* Receive-only streams report write/flush without replay and cannot serve standby queries. */
		if (XLogRecPtrIsInvalid(apply) && !XLogRecPtrIsInvalid(received))
			continue;
		any = true;
		floor = Min(floor, apply);
		if (lag_bytes != NULL && !XLogRecPtrIsInvalid(apply) && apply < insert)
			*lag_bytes = Max(*lag_bytes, insert - apply);
		else if (lag_bytes == NULL && replay_floor == NULL)
			return true;
	}
	if (replay_floor != NULL)
		*replay_floor = floor;
	return any;
}

bool
sift_maint_standby_lag(uint64 *lag_bytes)
{
	return sift_maint_standby_info(lag_bytes, NULL);
}

bool
sift_maint_standby_blocks_tail(void)
{
	return sift_standby_conflicts && sift_maint_standby_streams();
}
